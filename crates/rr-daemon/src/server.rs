//! Companion socket: newline-JSON request/response over TCP (localhost).
//!
//! PLAN §4 Phase 2 "yayrf CLI over local socket": the daemon serves
//! `status`/`packets` and queues one-shot `send` requests that the scan
//! loop executes between dwells (the radio is owned by the engine).
//! Line-JSON keeps it debuggable with netcat and trivially testable.

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOG_CAP: usize = 200;

/// One captured event (RX line, TX line, state change).
///
/// `seq` is a monotonic cursor (1-based, never reused), which is what lets a
/// poller ask for "everything after what I already have" across a ring wrap —
/// the WebUI's `/api/packets?since=` and its live stream both key off it. It is
/// `serde(default)` so a state file written before it existed still loads.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogEvent {
    #[serde(default)]
    pub seq: u64,
    pub ts: u64,
    pub kind: String,
    pub line: String,
}

/// One queued one-shot TX from the socket.
#[derive(Debug, Clone)]
pub struct TxRequest {
    pub protocol: String,
    pub text: String,
}

/// What a slot's air has sounded like since the run started: how many frames
/// carried a measured RSSI/SNR, the spread, and a coarse histogram.
///
/// This is the dashboard's chart data, and it is deliberately *passive*: a
/// dedicated noise sweep would need the radio, and the radio belongs to the
/// scan loop (which is why `tx` requests are parked rather than executed here).
/// The numbers are therefore "what arriving frames measured", not "what the
/// channel floor is when nothing is transmitting" — a distinction worth keeping
/// in the type, because the two answer different questions.
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct SignalView {
    /// Frames that came with a readable `GetPacketStatus` (AGENTS §1.3-16: that
    /// read does fail on this bridge, and a failed read is not a 0 dBm sample).
    pub samples: u32,
    pub rssi_last: Option<i8>,
    pub rssi_min: Option<i8>,
    pub rssi_max: Option<i8>,
    /// SNR in dB. The chip reports quarter-dB; this is already divided.
    pub snr_last: Option<f32>,
    pub snr_min: Option<f32>,
    pub snr_max: Option<f32>,
    /// RSSI histogram in 4 dB buckets from −124 dBm: `rssi_hist[i]` counts samples in
    /// `[-124 + 4i, -120 + 4i)`, clamped, so `rssi_hist[15]` is "−64 dBm or louder".
    pub rssi_hist: [u32; HIST_BUCKETS],
}

/// RSSI histogram resolution, dB per bucket, and its floor.
pub const HIST_DB: i16 = 4;
pub const HIST_FLOOR_DBM: i16 = -124;
pub const HIST_BUCKETS: usize = 16;

impl SignalView {
    /// Record one frame's measurements. A `None` (failed status read) is
    /// skipped rather than recorded as zero — the same rule as the log lines,
    /// which print `?` for it.
    pub fn note(&mut self, rssi: Option<i8>, snr4: Option<i8>) {
        if let Some(r) = rssi {
            self.samples += 1;
            self.rssi_last = Some(r);
            self.rssi_min = Some(self.rssi_min.map_or(r, |m| m.min(r)));
            self.rssi_max = Some(self.rssi_max.map_or(r, |m| m.max(r)));
            let i = (i16::from(r) - HIST_FLOOR_DBM) / HIST_DB;
            let i = i.clamp(0, HIST_BUCKETS as i16 - 1) as usize;
            self.rssi_hist[i] += 1;
        }
        if let Some(s) = snr4 {
            let db = f32::from(s) / 4.0;
            self.snr_last = Some(db);
            self.snr_min = Some(self.snr_min.map_or(db, |m| m.min(db)));
            self.snr_max = Some(self.snr_max.map_or(db, |m| m.max(db)));
        }
    }
}

/// Slot view for `status` (serde-free snapshot; rendered as JSON). Counters
/// are refreshed by the engine after every RX/TX event and on its 30 s
/// report, so `ctl status` shows what each slot has actually been doing.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SlotRow {
    pub name: String,
    pub protocol: String,
    pub freq_hz: u32,
    pub sf: u8,
    pub bw_khz: u32,
    pub cr: u8,
    pub ldro: String,
    /// The sync word actually written to 0x0740, so `status` states what the slot
    /// can receive. A slot on a foreign sync word reports rx=0 with no error at
    /// all, which is why "heard nothing" is only evidence once the armed sync
    /// word is on the same line as the counter (AGENTS fact 30).
    pub sync_word: u16,
    /// Preamble symbols in use (derived from the airframe/SF when unset).
    pub preamble: u16,
    pub dwell_ms: u64,
    pub rx: u64,
    pub tx: u64,
    pub tx_ms: u64,
    /// Currently dwelling in this slot's RX (multi-slot scan only).
    pub active: bool,
    pub duty_used_ms: u64,
    pub duty_budget_ms: u64,
    /// RSSI/SNR of what this slot has heard (chart data; see [`SignalView`]).
    pub signal: SignalView,
}

/// Stats mirror for `status` (engine's `Stats` counters).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StatsView {
    pub rx: u64,
    pub mc_raw: u64,
    pub mc_dup: u64,
    pub mc_fwd: u64,
    pub dup: u64,
    pub skip: u64,
    pub relayed: u64,
    pub tx_err: u64,
    pub crc_err: u64,
    pub budget_drops: u64,
    pub slot_switches: u64,
    pub neighbours: u64,
    /// Multi-radio fabric only: frames offered to the bridge, and shifts from
    /// another radio that this radio transmitted (or dropped for duty budget).
    pub bridge_offer: u64,
    pub bridge_tx: u64,
    pub bridge_drop: u64,
}

/// State shared between the engine scan loop and the socket server.
#[derive(Debug, Default)]
pub struct Shared {
    pub started: u64,
    /// Which radio this view belongs to (`[radio] name`), so a fabric's
    /// per-radio sockets are tellable apart in `ctl status`.
    pub radio: String,
    slots: Mutex<Vec<SlotRow>>,
    log: Mutex<VecDeque<LogEvent>>,
    stats: Mutex<StatsView>,
    neighbours: Mutex<Vec<crate::neighbours::Neighbour>>,
    duty_total: Mutex<(u64, u64)>,
    tx_req: Mutex<Option<TxRequest>>,
    events: AtomicU64,
    /// Live fan-out for streaming subscribers (`/api/events`). Attached once by
    /// the web server; `push` sends to it *after* taking the log lock, so a
    /// slow or absent subscriber can never block the scan loop (`send` is
    /// non-blocking and its error — no subscriber, or a lagged one that will
    /// resync by cursor — is not this thread's problem).
    live: OnceLock<tokio::sync::broadcast::Sender<LogEvent>>,
    /// `monitor` (RX-only) or `run`. `ctl status` and the API state it, because
    /// a monitor that silently transmitted is a bug this project has already
    /// had once (see AGENTS "Commands").
    monitor: AtomicBool,
    /// When set, [`crate::engine::emit`] skips its `println!` because the
    /// caller (the offline replay harness) prints the captured lines itself.
    quiet: AtomicBool,
    /// Set by `shutdown`; the scan loop leaves at the top of its next
    /// iteration. A handle, not a thread signal: the loop owns the radio and
    /// must not be interrupted mid-command.
    stop: crate::engine::Stop,
}

impl Shared {
    pub fn new(radio: &str, slots: Vec<SlotRow>) -> Self {
        Self::with_stop(radio, slots, crate::engine::Stop::default())
    }

    /// As [`Shared::new`], wired to a stop handle the scan loop is watching —
    /// that is what makes `shutdown` end a run instead of just replying.
    pub fn with_stop(radio: &str, slots: Vec<SlotRow>, stop: crate::engine::Stop) -> Self {
        Self {
            started: unix_now(),
            radio: radio.to_string(),
            slots: Mutex::new(slots),
            stop,
            ..Self::default()
        }
    }

    /// Ask the scan loop to finish its iteration and return.
    pub fn request_stop(&self) {
        self.stop.request();
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.requested()
    }

    pub fn push(&self, kind: &str, line: &str) {
        let seq = self.events.fetch_add(1, Ordering::Relaxed) + 1;
        let ev = LogEvent {
            seq,
            ts: unix_now(),
            kind: kind.to_string(),
            line: line.to_string(),
        };
        {
            let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
            log.push_back(ev.clone());
            if log.len() > LOG_CAP {
                log.pop_front();
            }
        }
        if let Some(tx) = self.live.get() {
            // Non-blocking by construction; a full/lagged channel is the
            // subscriber's problem, and it recovers by re-reading with `since`.
            let _ = tx.send(ev);
        }
    }

    /// Put a persisted event tail back into the ring at startup.
    ///
    /// Two things have to survive a restart: the rows themselves (a dashboard
    /// that reconnects should not see an empty log) and the numbering — `seq` is
    /// a client's cursor, so a run that restarted the count at 1 would make every
    /// `since=` poll silently wrong. A state file written before `seq` existed has
    /// zeros in it; those get numbers rather than being dropped, oldest first.
    pub fn restore_log(&self, events: Vec<LogEvent>) {
        let mut next = self.events.load(Ordering::Relaxed);
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        for mut ev in events {
            if ev.seq == 0 {
                next += 1;
                ev.seq = next;
            } else {
                next = next.max(ev.seq);
            }
            log.push_back(ev);
        }
        while log.len() > LOG_CAP {
            log.pop_front();
        }
        drop(log);
        self.events.fetch_max(next, Ordering::Relaxed);
    }

    /// Attach the live fan-out (called once, by the web server). Returns the
    /// receiver for the caller's own first subscription so a client that
    /// connects at startup does not miss the events between attach and upgrade.
    pub fn attach_live(
        &self,
        capacity: usize,
    ) -> Result<tokio::sync::broadcast::Receiver<LogEvent>, ()> {
        let tx = tokio::sync::broadcast::Sender::new(capacity.max(1));
        if self.live.set(tx.clone()).is_err() {
            return Err(());
        }
        Ok(tx.subscribe())
    }

    /// A new live subscription, or `None` when no web server is attached.
    pub fn subscribe(&self) -> Option<tokio::sync::broadcast::Receiver<LogEvent>> {
        self.live.get().map(|tx| tx.subscribe())
    }

    pub fn set_monitor(&self, monitor: bool) {
        self.monitor.store(monitor, Ordering::Relaxed);
    }

    pub fn is_monitor(&self) -> bool {
        self.monitor.load(Ordering::Relaxed)
    }

    /// Events with `seq > since`, oldest first, at most `n` — the cursor a
    /// poller or a reconnecting websocket uses to catch up after a gap. The
    /// ring may have wrapped past `since`; `truncated` says so instead of
    /// letting the client believe it received a contiguous stream.
    pub fn events_after(&self, since: u64, n: usize, kind: Option<&str>) -> (Vec<LogEvent>, bool) {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let oldest = log.front().map(|e| e.seq).unwrap_or(0);
        let rows: Vec<LogEvent> = log
            .iter()
            .filter(|e| e.seq > since && kind.is_none_or(|k| e.kind == k))
            .take(n)
            .cloned()
            .collect();
        let truncated = since + 1 < oldest;
        (rows, truncated)
    }

    pub fn push_tx(&self, kind: &str, line: &str) {
        self.push(kind, line);
    }

    pub fn set_stats(&self, s: StatsView) {
        *self.stats.lock().unwrap_or_else(|p| p.into_inner()) = s;
    }

    pub fn stats(&self) -> StatsView {
        self.stats.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_slots(&self, rows: Vec<SlotRow>) {
        *self.slots.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn slots(&self) -> Vec<SlotRow> {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_neighbours(&self, rows: Vec<crate::neighbours::Neighbour>) {
        *self.neighbours.lock().unwrap_or_else(|p| p.into_inner()) = rows;
    }

    pub fn neighbours(&self) -> Vec<crate::neighbours::Neighbour> {
        self.neighbours
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Radio-wide TX airtime: used / budget, ms.
    pub fn set_duty_total(&self, used_ms: u64, budget_ms: u64) {
        *self.duty_total.lock().unwrap_or_else(|p| p.into_inner()) = (used_ms, budget_ms);
    }

    pub fn duty_total(&self) -> (u64, u64) {
        *self.duty_total.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Monotonic count of events ever pushed: lets a caller ask for
    /// "everything since I last looked" even after the ring wraps.
    pub fn event_count(&self) -> u64 {
        self.events.load(Ordering::Relaxed)
    }

    /// Last `n` events, oldest first.
    pub fn log_tail(&self, n: usize) -> Vec<LogEvent> {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        let skip = log.len().saturating_sub(n);
        log.iter().skip(skip).cloned().collect()
    }

    /// Last `n` events, oldest first (for state persistence).
    pub fn log_snapshot(&self, n: usize) -> Vec<LogEvent> {
        let log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        log.iter()
            .rev()
            .take(n)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    /// Suppress the engine's own `println!`: the offline replay harness
    /// prints the captured lines itself, so nothing appears twice.
    pub fn set_quiet(&self, quiet: bool) {
        self.quiet.store(quiet, Ordering::Relaxed);
    }

    pub fn is_quiet(&self) -> bool {
        self.quiet.load(Ordering::Relaxed)
    }

    pub fn park_tx(&self, req: TxRequest) {
        *self.tx_req.lock().unwrap_or_else(|p| p.into_inner()) = Some(req);
    }

    pub fn take_tx(&self) -> Option<TxRequest> {
        self.tx_req.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Bind localhost and serve in a background thread.
pub fn start(port: u16, shared: Arc<Shared>) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("binding companion socket 127.0.0.1:{port}"))?;
    println!("companion socket: 127.0.0.1:{port} (newline-JSON)");
    std::thread::spawn(move || {
        if let Err(e) = spawn_on(listener, shared) {
            eprintln!("companion socket stopped: {e}");
        }
    });
    Ok(())
}

/// Serve on an existing listener (testable: ephemeral port).
pub fn spawn_on(listener: TcpListener, shared: Arc<Shared>) -> Result<()> {
    loop {
        let Ok((stream, _)) = listener.accept() else {
            continue;
        };
        let shared = shared.clone();
        thread::spawn(move || serve_stream(stream, shared));
    }
}

/// Serve one connection; each request is one JSON line, one reply line.
fn serve_stream(stream: TcpStream, shared: Arc<Shared>) {
    let mut reader = BufReader::new(stream.try_clone().expect("stream clone"));
    let mut writer = stream;
    loop {
        let mut line = String::new();
        let Ok(0..) = reader.read_line(&mut line) else {
            break;
        };
        if line.is_empty() || line.trim() == "quit" {
            break;
        }
        let req: Value = match serde_json::from_str(line.trim()) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(
                    writer,
                    "{}",
                    json!({"ok": false, "error": format!("bad json: {e}")})
                );
                continue;
            }
        };
        let resp = dispatch(&shared, req);
        let _ = writeln!(writer, "{resp}");
    }
}

/// Pure request dispatch (unit-testable without hardware).
pub fn dispatch(shared: &Shared, req: Value) -> Value {
    let cmd = req.get("cmd").and_then(Value::as_str).unwrap_or("");
    match cmd {
        "ping" => {
            json!({"ok": true, "data": {"pong": true, "uptime_s": unix_now().saturating_sub(shared.started)}})
        }
        "status" => {
            let (duty_used_ms, duty_budget_ms) = shared.duty_total();
            json!({
                "ok": true,
                "data": {
                    "version": env!("CARGO_PKG_VERSION"),
                    "radio": shared.radio,
                    "monitor": shared.is_monitor(),
                    "started": shared.started,
                    "events": shared.event_count(),
                    "stats": shared.stats(),
                    "slots": shared.slots(),
                    "duty": {
                        "used_ms": duty_used_ms,
                        "budget_ms": duty_budget_ms,
                    },
                }
            })
        }
        "packets" => {
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(20) as usize;
            let kind = req.get("kind").and_then(Value::as_str);
            // Two ways to read the ring: newest-first (a human asking "what just
            // happened"), or by cursor (a poller/stream that must not miss or
            // double-count an event across a wrap).
            if let Some(since) = req.get("since").and_then(Value::as_u64) {
                let (events, truncated) = shared.events_after(since, n, kind);
                let cursor = events.last().map(|e| e.seq).unwrap_or(since);
                return json!({"ok": true, "data": {"events": events, "cursor": cursor, "truncated": truncated}});
            }
            let log = shared.log.lock().unwrap_or_else(|p| p.into_inner());
            let events: Vec<_> = log
                .iter()
                .rev()
                .filter(|e| kind.is_none_or(|k| e.kind == k))
                .take(n)
                .cloned()
                .collect();
            // `cursor` even without `since`: a dashboard's first call is
            // "give me the last page", and the number it needs from that page
            // is where to start the live stream without a gap or a repeat.
            json!({"ok": true, "data": {"events": events, "cursor": shared.event_count()}})
        }
        "nodes" => {
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(50) as usize;
            let rows: Vec<_> = shared.neighbours().into_iter().take(n).collect();
            json!({"ok": true, "data": {"count": rows.len(), "nodes": rows}})
        }
        "send" => {
            if shared.is_monitor() {
                // Say no here, where the caller can see why, rather than
                // parking a request the scan loop throws away. `code` is what
                // the HTTP layer maps to a status code (409, not 400).
                return json!({"ok": false, "code": "monitor",
                              "error": "this is a monitor run (RX only): TX refused"});
            }
            let text = req.get("text").and_then(Value::as_str).unwrap_or("");
            if text.is_empty() {
                return json!({"ok": false, "error": "send: text required"});
            }
            let protocol = req
                .get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("meshtastic");
            if protocol != "meshtastic" && protocol != "meshcore" {
                return json!({"ok": false, "error": format!("send: unknown protocol {protocol:?}")});
            }
            shared.park_tx(TxRequest {
                protocol: protocol.to_string(),
                text: text.to_string(),
            });
            json!({"ok": true, "data": {"queued": true}})
        }
        "shutdown" => {
            // Answer first, then stop: a client that gets no reply cannot tell
            // a refused command from a daemon that just exited.
            shared.request_stop();
            json!({"ok": true, "data": {"stopping": true, "radio": shared.radio}})
        }
        _ => {
            json!({"ok": false, "error": format!(
                "unknown cmd {cmd:?} (ping|status|packets|nodes|send|shutdown)")})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, protocol: &str) -> SlotRow {
        SlotRow {
            name: name.into(),
            protocol: protocol.into(),
            freq_hz: 906_875_000,
            sf: 11,
            bw_khz: 250,
            cr: 5,
            ldro: "auto".into(),
            sync_word: 0x24B4,
            preamble: 16,
            dwell_ms: 1500,
            rx: 0,
            tx: 0,
            tx_ms: 0,
            active: false,
            duty_used_ms: 0,
            duty_budget_ms: 0,
            signal: Default::default(),
        }
    }

    fn shared() -> Shared {
        let s = Shared::new("a", vec![row("longfast", "meshtastic")]);
        s.push("rx-mt", "  rx from=AABBCCDD len=42");
        s.set_stats(StatsView {
            rx: 7,
            slot_switches: 3,
            ..StatsView::default()
        });
        s.set_slots(vec![SlotRow {
            rx: 7,
            tx: 2,
            tx_ms: 1937,
            active: true,
            duty_used_ms: 1937,
            duty_budget_ms: 1_080_000,
            ..row("longfast", "meshtastic")
        }]);
        s.set_duty_total(1937, 1_080_000);
        s
    }

    #[test]
    fn shutdown_asks_the_scan_loop_to_leave() {
        // A daemon that only answered `shutdown` would look stopped while the
        // loop kept the radio, so the flag has to be the observable effect.
        let s = Shared::with_stop("a", Vec::new(), crate::engine::Stop::default());
        assert!(!s.stop_requested());
        let v = dispatch(&s, json!({"cmd": "shutdown"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["stopping"], true);
        assert!(s.stop_requested());
    }

    #[test]
    fn status_shape() {
        let v = dispatch(&shared(), json!({"cmd": "status"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["slots"][0]["name"], "longfast");
        assert_eq!(v["data"]["stats"]["rx"], 7);
        assert_eq!(v["data"]["slots"][0]["tx_ms"], 1937);
        assert_eq!(v["data"]["slots"][0]["active"], true);
        assert_eq!(v["data"]["duty"]["used_ms"], 1937);
    }

    #[test]
    fn nodes_lists_neighbours_newest_first() {
        let s = shared();
        let node = |id: &str, ts: u64| crate::neighbours::Neighbour {
            id: id.into(),
            proto: "meshcore".into(),
            name: Some("rep".into()),
            kind: Some("repeater".into()),
            heard: 1,
            last_seen: ts,
            rssi: Some(-70),
            snr4: Some(20),
            lat: None,
            lon: None,
        };
        s.set_neighbours(vec![node("mc:b", 200), node("mc:a", 100)]);
        let v = dispatch(&s, json!({"cmd": "nodes", "n": 5}));
        assert_eq!(v["data"]["count"], 2);
        assert_eq!(v["data"]["nodes"][0]["id"], "mc:b");
        assert_eq!(v["data"]["nodes"][0]["name"], "rep");
    }

    #[test]
    fn packets_returns_recent_first() {
        let s = shared();
        s.push("rx-mc", "  mc ADVERT flood");
        let v = dispatch(&s, json!({"cmd": "packets", "n": 5}));
        let first = v["data"]["events"][0]["line"].as_str().unwrap();
        assert!(first.contains("mc ADVERT"));
    }

    #[test]
    fn ping_and_unknown() {
        let v = dispatch(&shared(), json!({"cmd": "ping"}));
        assert_eq!(v["data"]["pong"], true);
        let v = dispatch(&shared(), json!({"cmd": "wat"}));
        assert_eq!(v["ok"], false);
    }

    #[test]
    fn send_parks_request_between_engine_and_socket() {
        let s = shared();
        let v = dispatch(
            &s,
            json!({"cmd": "send", "text": "hi", "protocol": "meshcore"}),
        );
        assert_eq!(v["data"]["queued"], true);
        let req = s.take_tx().expect("parked");
        assert_eq!(req.protocol, "meshcore");
        assert_eq!(req.text, "hi");
        assert!(s.take_tx().is_none(), "take clears");
        let v = dispatch(&s, json!({"cmd": "send", "text": "hi", "protocol": "lora"}));
        assert_eq!(v["ok"], false);
        let v = dispatch(&s, json!({"cmd": "send"}));
        assert_eq!(v["ok"], false);
    }

    #[test]
    fn signal_view_records_a_spread_and_a_failed_read_is_not_a_sample() {
        let mut s = SignalView::default();
        // A failed GetPacketStatus read (AGENTS §1.3-16) must not become 0 dBm.
        s.note(None, None);
        assert_eq!(s.samples, 0);
        assert_eq!(s.rssi_last, None);
        s.note(Some(-70), Some(48)); // +12.00 dB
        s.note(Some(-102), Some(-12)); // -3.00 dB
        assert_eq!(s.samples, 2);
        assert_eq!(
            (s.rssi_min, s.rssi_max, s.rssi_last),
            (Some(-102), Some(-70), Some(-102))
        );
        assert_eq!((s.snr_min, s.snr_max), (Some(-3.0), Some(12.0)));
        // -102 dBm → bucket (-102 + 124)/4 = 5; -70 → 13.
        assert_eq!(s.rssi_hist[5], 1);
        assert_eq!(s.rssi_hist[13], 1);
        assert_eq!(s.rssi_hist.iter().sum::<u32>(), 2);
        // Clamped, never out of bounds.
        s.note(Some(-128), None);
        s.note(Some(-20), None);
        assert_eq!(s.rssi_hist[0], 1);
        assert_eq!(s.rssi_hist[HIST_BUCKETS - 1], 1);
    }

    #[test]
    fn events_after_walks_the_cursor_and_says_when_it_wrapped() {
        let s = shared(); // one event already pushed by the fixture
        for i in 0..3 {
            s.push("rx-mt", &format!("later {i}"));
        }
        let all = s.event_count();
        let (rows, truncated) = s.events_after(0, 50, None);
        assert_eq!(rows.len(), 4);
        assert!(!truncated, "nothing was dropped");
        assert_eq!(rows[0].seq, 1);
        assert_eq!(rows.last().unwrap().seq, all);
        // A cursor in the middle resumes exactly there, oldest first.
        let (rows, _) = s.events_after(rows[1].seq, 50, None);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].line.contains("later 1"));
        // Kind filter, and a cap that leaves the rest for the next poll.
        let (rows, _) = s.events_after(0, 2, Some("rx-mc"));
        assert!(rows.is_empty());
        let (rows, _) = s.events_after(0, 2, Some("rx-mt"));
        assert_eq!(rows.len(), 2);
        // A cursor the ring has already evicted is reported, not hidden.
        let small = Shared::new("a", Vec::new());
        for i in 0..(LOG_CAP as u64 + 5) {
            small.push("rx-mt", &format!("e{i}"));
        }
        let (rows, truncated) = small.events_after(1, 50, None);
        assert!(
            truncated,
            "events 2..=5 are gone from a {LOG_CAP}-event ring"
        );
        assert_eq!(rows.first().unwrap().seq, 6);
    }

    #[test]
    fn a_restored_tail_keeps_the_rows_and_the_cursor() {
        // A restart must not show an empty log, and must not restart numbering:
        // `since=` is a client's cursor, and a renumbered ring makes a poller
        // silently re-read or skip events.
        let s = Shared::new("a", Vec::new());
        s.restore_log(vec![
            LogEvent {
                seq: 41,
                ts: 10,
                kind: "rx-mt".into(),
                line: "old 1".into(),
            },
            LogEvent {
                seq: 42,
                ts: 11,
                kind: "rx-mc".into(),
                line: "old 2".into(),
            },
        ]);
        assert_eq!(s.event_count(), 42);
        let (rows, truncated) = s.events_after(41, 50, None);
        assert!(!truncated);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].line, "old 2");
        s.push("rx-mt", "  rx new");
        let (rows, _) = s.events_after(42, 50, None);
        assert_eq!(rows.len(), 1, "the next event continues the sequence");
        assert_eq!(rows[0].seq, 43);

        // A state file from before `seq` existed carries zeros: number them,
        // oldest first, instead of dropping history.
        let s = Shared::new("a", Vec::new());
        s.restore_log(vec![
            LogEvent {
                seq: 0,
                ts: 1,
                kind: "rx-mt".into(),
                line: "legacy 1".into(),
            },
            LogEvent {
                seq: 0,
                ts: 2,
                kind: "rx-mt".into(),
                line: "legacy 2".into(),
            },
        ]);
        let (rows, _) = s.events_after(0, 50, None);
        assert_eq!(
            rows.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2],
            "legacy rows get a cursor and stay in order"
        );
        assert_eq!(rows[0].line, "legacy 1");
    }

    #[test]
    fn live_fan_out_reaches_a_subscriber_and_absence_is_not_an_error() {
        use futures_util::FutureExt;
        let s = Shared::new("a", Vec::new());
        assert!(s.subscribe().is_none(), "no web server attached: no stream");
        let mut rx = s.attach_live(8).expect("first attach");
        assert!(s.attach_live(8).is_err(), "one fan-out per run");
        s.push("rx-mt", "  rx hello");
        let ev = rx.recv().now_or_never().expect("delivered").expect("recv");
        assert_eq!(ev.seq, 1);
        assert!(ev.line.contains("hello"));
    }

    #[test]
    fn socket_roundtrip() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(shared());
        let h = thread::spawn(move || spawn_on(listener, shared).ok());
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writeln!(stream, "{}", json!({"cmd": "status"})).unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(v["data"]["slots"][0]["protocol"], "meshtastic");
        drop(h); // the accept loop runs forever; detach the test thread
    }
}
