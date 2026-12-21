//! rmesh ctl: one-shot client for the daemon's companion socket
//! (newline-JSON, 127.0.0.1, default port 7789).

use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;

const WITH_VALUE: &[&str] = &["--port", "--protocol", "--n", "--minutes"];
const USAGE: &str = "\
usage: rmesh ctl <cmd> [flags]
  commands:
    status                 slots (counters + duty) + stats + version
    packets [--n <n>]      last N engine events (default 20)
    nodes [--n <n>]        neighbour table: nodes heard (MT) + adverts (MC)
                           [--table] a column view instead of JSON
    send <text...>         queue a one-shot TX (executed between dwells)
                           [--protocol meshtastic|meshcore, default meshtastic]
    restart                ask the daemon to restart itself on the file on disk
                           (cooperative stop, then re-exec with the same argv;
                           a fabric run refuses it — stop and start it instead)
    scan-start [--minutes n]
                           stop relaying and walk the [survey] grid for n minutes
                           (default 20; the run re-execs as a survey run and comes
                           back to the mode it stopped when the window closes).
                           A run whose file has no [survey] refuses — the
                           dashboard's Start a scan writes one, the CLI does not
    scan-stop              close the scan window now; relaying resumes
    advert                 send the identity frame now, not on its timer
                           [--protocol meshcore|meshtastic|both; default both]
                           [--local  MeshCore only: the zero-hop advert
                           (advert.zerohop) — what gives a nearby app a Direct
                           contact; never moves the flood schedule]
  --port <n>              companion socket port               (default: 7789)
  --minutes <n>           scan-start window, 1-1440 minutes";

/// `ctl nodes --table`: the neighbour table as the question it answers — *who is
/// out there, and did I hear them myself?*
///
/// JSON stays the default because `ctl` is a scripting surface and the socket
/// reply is the contract. But a person reading a terminal wants columns, and the
/// columns here are read **out of the reply**: a daemon that has not grown
/// `short_name` or `via` yet prints `-` in that column instead of a guess, so
/// the same build shows the new facts the day the daemon starts answering them
/// and never claims one it did not receive.
/// One neighbour row's columns. A macro because a format string has to be a
/// literal, and the header and the rows must not be able to disagree about the
/// widths — a header sitting over the wrong column is worse than no header.
macro_rules! row {
    ($($col:expr),* $(,)?) => {
        format!(
            "{:<10} {:<11} {:<20} {:<7} {:<9} {:>5} {:<7} {:>4} {:>5} {:>6} {:<9} {:>7}",
            $($col),*
        )
    };
}

fn print_nodes(data: &Value) {
    let rows = data.get("nodes").and_then(Value::as_array);
    let rows: &[Value] = rows.map(Vec::as_slice).unwrap_or(&[]);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    println!(
        "{}",
        row!(
            "NODE", "PROTO", "NAME", "SHORT", "KIND", "HEARD", "DIRECT", "HOPS", "RSSI", "SNR",
            "VIA", "AGE"
        )
    );
    for r in rows {
        println!("{}", node_line(r, now));
    }
    println!(
        "\n{} node(s). NAME is what a node announced (a Meshtastic `User` or a MeshCore \
         advert) — a claim, not a verified identity. DIRECT is this antenna's view of the \
         **last** frame: `now` = no relay in front of it, `before` = heard direct once, \
         `never` = only ever through someone. VIA is the relay bytes our own frames arrived \
         with; who they belong to is a candidate list, not an answer.",
        rows.len()
    );
}

/// One neighbour row, every field read out of the reply. A field the daemon did
/// not answer is `-` — or `?` where the absence is itself a state: a hop count we
/// could not read is not zero hops, and printing `0` there would claim a direct
/// hear the daemon never reported.
fn node_line(r: &Value, now: i64) -> String {
    let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("-").to_string();
    let opt = |k: &str| r.get(k).and_then(Value::as_i64);
    let shown = |k: &str| opt(k).map(|v| v.to_string()).unwrap_or_else(|| "-".into());
    let node = s("id").rsplit(':').next().unwrap_or("-").to_string();
    let name = s("name");
    let name = if name.chars().count() > 20 {
        format!("{}…", name.chars().take(19).collect::<String>())
    } else {
        name
    };
    // `hops` and `direct_seen` are printed next to the word derived from them,
    // so the column is checkable rather than trusted.
    let hops = opt("hops");
    let direct = match (hops, opt("direct_seen")) {
        (Some(0), _) => "now",
        (_, Some(0)) => "never",
        (_, Some(_)) => "before",
        // A relayed last frame with no `direct_seen` beside it is not evidence of
        // "never" — all we know is this one came through someone.
        _ => "?",
    };
    let via = match r.get("via").and_then(Value::as_array) {
        Some(v) if !v.is_empty() => v
            .iter()
            .filter_map(|b| b.as_u64())
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(","),
        _ => "-".into(),
    };
    row!(
        node,
        s("proto"),
        name,
        s("short_name"),
        s("kind"),
        shown("heard"),
        direct,
        hops.map(|h| h.to_string()).unwrap_or_else(|| "?".into()),
        shown("rssi"),
        opt("snr4")
            .map(|v| format!("{:.2}", v as f64 / 4.0))
            .unwrap_or_else(|| "-".into()),
        via,
        age(opt("last_seen"), now),
    )
}

/// `last_seen` is a unix epoch; a terminal wants "4 m", not a number to subtract.
fn age(last_seen: Option<i64>, now: i64) -> String {
    let Some(ts) = last_seen else {
        return "-".into();
    };
    // Clamped once, and every arm reads the clamp: a board whose clock jumped
    // ahead of the daemon's has a negative age, and printing `-500s` under a
    // heading of AGE would be a number nobody can use.
    let d = (now - ts).max(0);
    match d {
        0..=59 => format!("{d}s"),
        60..=3_599 => format!("{}m", d / 60),
        3_600..=86_399 => format!("{}h", d / 3_600),
        _ => format!("{}d", d / 86_400),
    }
}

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
    let a = crate::args::parse(&["--table", "--local"], &with_value, USAGE)?;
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
            // A channel NAME, never a hash or a key: the daemon resolves it
            // against the rows its own scan loop armed and refuses a name it
            // does not hold a key for, so this tool cannot guess its way onto
            // an air it was not given.
            if let Some(c) = a.flag("--channel") {
                req["channel"] = json!(c);
            }
            req
        }
        // The on-demand identity broadcast: the same parked request the
        // dashboard's "Send advert now" posts, so a CLI and a page cannot ask
        // the loop for two different things. `--local` is the zero-hop form
        // (`advert.zerohop`); the daemon is the authority on whether the pair of
        // flags makes sense, so this tool just carries what it was given.
        "advert" => {
            let mut req = json!({"cmd": "advert"});
            if let Some(p) = a.flag("--protocol") {
                req["protocol"] = json!(p);
            }
            if a.has("--local") {
                req["local"] = json!(true);
            }
            req
        }
        "restart" => json!({"cmd": "restart"}),
        "shutdown" => json!({"cmd": "shutdown"}),
        // The same parked request the dashboard parks (`POST /api/scan/start`),
        // which is why the refusals are worded identically from either side.
        // Deliberately *not* a config writer: writing a grid is a file change,
        // and the file is the operator's, not this tool's.
        "scan-start" => {
            let mins: u64 = a
                .flag("--minutes")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(20);
            json!({"cmd": "scan", "action": "start", "minutes": mins})
        }
        "scan-stop" => json!({"cmd": "scan", "action": "stop"}),
        other => {
            anyhow::bail!(
                "unknown command {other:?} \
                 (status|packets|nodes|send|advert|restart|shutdown|scan-start|scan-stop)\n{USAGE}"
            )
        }
    };
    let resp = ask(port, &req)?;
    // `--table` is a `nodes` thing; on any other command it is ignored rather
    // than guessed at, and a refusal is printed as JSON even here, because an
    // empty table would read as "no neighbours" instead of "the daemon said no".
    if cmd == "nodes" && a.has("--table") && resp.get("ok") != Some(&json!(false)) {
        print_nodes(resp.get("data").unwrap_or(&Value::Null));
    } else {
        let pretty = serde_json::to_string_pretty(&resp)?;
        println!("{pretty}");
    }
    if resp.get("ok") == Some(&json!(false)) {
        std::process::exit(1);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_795_600_000;

    /// A row in the shape the companion socket answers today, plus the two the
    /// neighbour store adds (`short_name`, `via`). The renderer only ever *reads*
    /// fields, so this is also the proof that an older daemon still renders: the
    /// columns it has no answer for come out `-`/`?`, never inferred.
    #[test]
    fn a_row_prints_what_the_daemon_answered_and_nothing_it_did_not() {
        let full = json!({
            "id": "mc:b40142", "proto": "meshcore", "name": "Corruptedstack Rep",
            "short_name": "CSREP", "kind": "repeater", "heard": 12,
            "last_seen": NOW - 90, "rssi": -72, "snr4": 34,
            "hops": 1, "direct_seen": 0, "via": [180, 53],
        });
        let line = node_line(&full, NOW);
        assert!(line.contains("b40142"), "{line}");
        assert!(line.contains("CSREP"), "the short name: {line}");
        assert!(line.contains("repeater"), "{line}");
        assert!(line.contains("b4,35"), "relay bytes as hex: {line}");
        assert!(line.contains("never"), "relayed only: {line}");
        assert!(line.contains("-72"), "{line}");
        assert!(line.contains("8.50"), "SNR in dB, not quarter-dB: {line}");
        assert!(line.contains("1m"), "age, not an epoch: {line}");

        // The pre-wiring shape: no name, no hop pair, no signal. Every unknown
        // is a dash, and a hop count we could not read is `?` — `0` there would
        // claim a direct hear the daemon never reported.
        let old = json!({
            "id": "mt:00f00d1a", "proto": "meshtastic", "name": null, "kind": null,
            "heard": 3, "last_seen": NOW - 5, "rssi": null, "snr4": null, "hops": null,
        });
        let line = node_line(&old, NOW);
        let cols: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(
            cols,
            [
                "00f00d1a",
                "meshtastic",
                "-",
                "-",
                "-",
                "3",
                "?",
                "?",
                "-",
                "-",
                "-",
                "5s"
            ]
        );

        // Zero relays on the last frame is the one state called `now`, and it
        // wins over `direct_seen` because it is the newer fact.
        let direct =
            json!({"id": "mt:000000a1", "proto": "meshtastic", "hops": 0, "direct_seen": 9});
        assert!(node_line(&direct, NOW).contains("now"));
    }

    /// A long name is cut, not wrapped: a row that wraps loses the column grid
    /// for every row under it, which is the whole point of `--table`.
    #[test]
    fn a_long_name_is_cut_to_the_column() {
        let row = json!({"id": "mt:11223344", "name": "Antenna-site-on-the-north-ridge"});
        let line = node_line(&row, NOW);
        let name: String = line.split_whitespace().nth(2).unwrap().to_string();
        assert!(name.ends_with('…'), "{name}");
        assert_eq!(name.chars().count(), 20, "{name}");
    }

    #[test]
    fn an_age_is_said_the_way_a_person_reads_it() {
        assert_eq!(age(Some(NOW), NOW), "0s");
        assert_eq!(age(Some(NOW - 59), NOW), "59s");
        assert_eq!(age(Some(NOW - 60), NOW), "1m");
        assert_eq!(age(Some(NOW - 7_200), NOW), "2h");
        assert_eq!(age(Some(NOW - 172_800), NOW), "2d");
        // A clock ahead of the daemon's (an NTP jump, a board without one) is
        // `0s`, not a negative age.
        assert_eq!(age(Some(NOW + 500), NOW), "0s");
        assert_eq!(age(None, NOW), "-");
    }
}
