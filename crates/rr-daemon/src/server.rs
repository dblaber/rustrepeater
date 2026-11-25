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
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

pub const LOG_CAP: usize = 200;

/// One captured event (RX line, TX line, state change).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogEvent {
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
        self.events.fetch_add(1, Ordering::Relaxed);
        let mut log = self.log.lock().unwrap_or_else(|p| p.into_inner());
        log.push_back(LogEvent {
            ts: unix_now(),
            kind: kind.to_string(),
            line: line.to_string(),
        });
        if log.len() > LOG_CAP {
            log.pop_front();
        }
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
                    "started": shared.started,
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
            let log = shared.log.lock().unwrap_or_else(|p| p.into_inner());
            let events: Vec<_> = log.iter().rev().take(n).cloned().collect();
            json!({"ok": true, "data": {"events": events}})
        }
        "nodes" => {
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(50) as usize;
            let rows: Vec<_> = shared.neighbours().into_iter().take(n).collect();
            json!({"ok": true, "data": {"count": rows.len(), "nodes": rows}})
        }
        "send" => {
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
