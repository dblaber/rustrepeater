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

/// Slot view for `status` (serde-free snapshot; rendered as JSON).
#[derive(Debug, Clone, serde::Serialize)]
pub struct SlotRow {
    pub name: String,
    pub protocol: String,
    pub freq_hz: u32,
    pub sf: u8,
    pub bw_khz: u32,
    pub cr: u8,
    pub ldro: String,
    pub dwell_ms: u64,
}

/// Stats mirror for `status` (engine's `Stats` counters).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct StatsView {
    pub rx: u64,
    pub mc_raw: u64,
    pub mc_dup: u64,
    pub dup: u64,
    pub skip: u64,
    pub relayed: u64,
    pub tx_err: u64,
    pub crc_err: u64,
    pub slot_switches: u64,
}

/// State shared between the engine scan loop and the socket server.
#[derive(Debug, Default)]
pub struct Shared {
    pub started: u64,
    pub slots: Vec<SlotRow>,
    log: Mutex<VecDeque<LogEvent>>,
    stats: Mutex<StatsView>,
    tx_req: Mutex<Option<TxRequest>>,
}

impl Shared {
    pub fn new(slots: Vec<SlotRow>) -> Self {
        Self {
            started: unix_now(),
            slots,
            ..Self::default()
        }
    }

    pub fn push(&self, kind: &str, line: &str) {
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
            let st = shared
                .stats
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            json!({
                "ok": true,
                "data": {
                    "version": env!("CARGO_PKG_VERSION"),
                    "started": shared.started,
                    "stats": st,
                    "slots": shared.slots,
                }
            })
        }
        "packets" => {
            let n = req.get("n").and_then(Value::as_u64).unwrap_or(20) as usize;
            let log = shared.log.lock().unwrap_or_else(|p| p.into_inner());
            let events: Vec<_> = log.iter().rev().take(n).cloned().collect();
            json!({"ok": true, "data": {"events": events}})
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
        _ => {
            json!({"ok": false, "error": format!("unknown cmd {cmd:?} (ping|status|packets|send)")})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        let s = Shared::new(vec![SlotRow {
            name: "longfast".into(),
            protocol: "meshtastic".into(),
            freq_hz: 906_875_000,
            sf: 11,
            bw_khz: 250,
            cr: 5,
            ldro: "auto".into(),
            dwell_ms: 1500,
        }]);
        s.push("rx-mt", "  rx from=AABBCCDD len=42");
        s.set_stats(StatsView {
            rx: 7,
            slot_switches: 3,
            ..StatsView::default()
        });
        s
    }

    #[test]
    fn status_shape() {
        let v = dispatch(&shared(), json!({"cmd": "status"}));
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["slots"][0]["name"], "longfast");
        assert_eq!(v["data"]["stats"]["rx"], 7);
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
