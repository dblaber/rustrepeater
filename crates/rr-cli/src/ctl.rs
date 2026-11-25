//! rr-cli ctl: one-shot client for the daemon's companion socket
//! (newline-JSON, 127.0.0.1, default port 7789).

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

const WITH_VALUE: &[&str] = &["--port", "--protocol", "--n"];
const USAGE: &str = "\
usage: rr-cli ctl <cmd> [flags]
  commands:
    status                 slots (counters + duty) + stats + version
    packets [--n <n>]      last N engine events (default 20)
    nodes [--n <n>]        neighbour table: nodes heard (MT) + adverts (MC)
    send <text...>         queue a one-shot TX (executed between dwells)
                           [--protocol meshtastic|meshcore, default meshtastic]
    shutdown               ask the daemon to finish its iteration and exit
                           (state flushed; with a fabric, every radio stops)
  --port <n>              companion socket port               (default: 7789)";

fn ask(port: u16, req: &Value) -> Result<Value> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).context(
        "connecting to companion socket (is the daemon running with [server] port set?)",
    )?;
    writeln!(stream, "{req}").context("write")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).context("read")?;
    serde_json::from_str(line.trim()).context("reply not JSON")
}

pub fn run() -> Result<()> {
    let mut with_value: Vec<&str> = WITH_VALUE.to_vec();
    with_value.extend(crate::args::RADIO_FLAGS);
    let a = crate::args::parse(&[], &with_value, USAGE)?;
    let port: u16 = a
        .flag("--port")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(7789);
    let cmd = a
        .positional
        .first()
        .cloned()
        .context(format!("missing command\n{USAGE}"))?;
    let req = match cmd.as_str() {
        "status" => json!({"cmd": "status"}),
        "packets" => {
            let n: usize = a.flag("--n").map(|s| s.parse()).transpose()?.unwrap_or(20);
            json!({"cmd": "packets", "n": n})
        }
        "nodes" => {
            let n: usize = a.flag("--n").map(|s| s.parse()).transpose()?.unwrap_or(50);
            json!({"cmd": "nodes", "n": n})
        }
        "send" => {
            let text = a.positional[1..].join(" ");
            if text.is_empty() {
                anyhow::bail!("send: text required\n{USAGE}");
            }
            let mut req = json!({"cmd": "send", "text": text});
            if let Some(p) = a.flag("--protocol") {
                req["protocol"] = json!(p);
            }
            req
        }
        "shutdown" => json!({"cmd": "shutdown"}),
        other => {
            anyhow::bail!("unknown command {other:?} (status|packets|nodes|send|shutdown)\n{USAGE}")
        }
    };
    let resp = ask(port, &req)?;
    let pretty = serde_json::to_string_pretty(&resp)?;
    println!("{pretty}");
    if resp.get("ok") == Some(&json!(false)) {
        std::process::exit(1);
    }
    Ok(())
}
