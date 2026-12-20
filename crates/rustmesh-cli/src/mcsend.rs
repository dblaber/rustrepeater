//! rmesh mc-send: transmit one MeshCore group-channel frame and exit.
//!
//! Group texts carry no sender *address* in the frame (unverified channel
//! messages), so anyone holding the channel secret can originate one — same
//! trust model as the firmware. But the message *plaintext* embeds a sender
//! name (`"<sender>: <text>"`, firmware's `sendGroupMessage`,
//! `BaseChatMesh.cpp:523`) and every client holding the channel key displays
//! it — so `--mc-name` is not a formality: whatever it holds is the name peers
//! see attached to the message. Flood-routed, payload ver 1, empty path.
//!
//! MeshCore *relay* TX stays deliberately off in the daemon (flood-forward
//! risk on live nets); this one-shot command is the audited way to put an
//! MC frame on the air from the bench.

use anyhow::{Context, Result};
use rustmesh_meshcore::{build_flood_frame, channel};
use rustmesh_radio::{airtime_of, open_radio, slot_line, tx_frame};

use crate::args::{self, Proto, RADIO_FLAGS};
use crate::echo;

const VALUELESS: &[&str] = &["--debug-hex", "--no-echo"];
const WITH_VALUE: &[&str] = &[
    "--mc-secret",
    "--mc-name",
    "--count",
    "--gap-ms",
    "--echo-seconds",
];

const USAGE: &str = "\
usage: rmesh mc-send [flags] <text...>
  --mc-secret <s>    group secret b64 or hex, `name=` prefix optional (required)
  --mc-name <name>   sender name every recipient sees, embedded in the message
                     (default: rustrepeater — the software's own name, so pass
                     the name you want peers to see attached to it)
  --count <n>        frames to send, unique timestamps (default: 2)
  --gap-ms <n>       gap between frames                  (default: 500)
  --freq <hz> --sf <n> --bw <khz> --cr <n>       (default: 910525000/7/62/5,
                                                   the MeshCore US/Canada standard preset)
  --preamble <n>     preamble symbols            (default: MeshCore's own rule for --sf:
                                                  32 at SF<=8, 16 above; SF11 => 16)
  --sync-word <hex>  sync register 0x0740 value  (default: 0x1424 = MC byte 0x12)
  --ldro <on|off|auto>                           (default: auto = symbols >= 16 ms, so off
                                                  at SF7/62.5k, on at SF11/62.5k)
  --usb <sel>        which radio: 3:7 | port=3-2.4 | serial=ABC (see `devices`)
  --spi <node>       use an SBC SPI radio instead (/dev/spidev0.0)
  --debug-hex        print the on-air frame
  --echo-seconds <n> listen this long after TX for our own frame and
                     live traffic (default: 5; 0 or --no-echo skips it)";

pub fn run() -> Result<()> {
    let mut with_value: Vec<&str> = WITH_VALUE.to_vec();
    with_value.extend(RADIO_FLAGS);
    let a = args::parse(VALUELESS, &with_value, USAGE)?;
    let text = a.positional.join(" ");
    if text.is_empty() {
        anyhow::bail!("nothing to send — pass the message text\n{USAGE}");
    }
    let secret_s = a
        .flag("--mc-secret")
        .with_context(|| format!("--mc-secret is required\n{USAGE}"))?;
    let (chan_name, secret) = args::parse_channel_secret(&secret_s)?;
    let sender = a.flag("--mc-name").unwrap_or_else(|| "rustrepeater".into());

    let spec = args::radio_spec(&a, Proto::MeshCore)?;

    let count: u32 = a
        .flag("--count")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(2);
    let gap = std::time::Duration::from_millis(
        a.flag("--gap-ms")
            .map(|s| s.parse())
            .transpose()?
            .unwrap_or(500u64),
    );

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs() as u32;

    let mut radio = open_radio(&spec)?;
    let irq_pin = spec.pins.irq;
    let rxen_pin = spec.pins.rxen;
    println!("tx MC ch {chan_name:?} — slot {}", slot_line(&spec));

    let mut sent: Vec<u8> = Vec::new();
    for i in 0..count {
        let payload = channel::build_group_txt(&secret, &sender, &text, now + i);
        let frame = build_flood_frame(rustmesh_meshcore::PT_GRP_TXT, &payload);
        let airtime = airtime_of(&spec, frame.len());
        println!(
            "  GRP_TXT hash={:02X} ts={} len={} airtime={airtime:?}",
            payload[0],
            now + i,
            frame.len(),
        );
        if a.has("--debug-hex") {
            println!(
                "    {}",
                frame.iter().map(|x| format!("{x:02x}")).collect::<String>()
            );
        }
        tx_frame(&mut radio, irq_pin, rxen_pin, &frame, airtime).context("tx")?;
        sent = frame;
        if i + 1 < count {
            std::thread::sleep(gap);
        }
    }
    println!("[OK] sent {count} frame(s) — confirm on an MC device on channel {chan_name:?}");

    // Listening after TX is the one MC test this bench can pass with no peer:
    // hearing our own frame back means the slot parameters, the sync word and
    // the RX decode path all agree. The same window also shows whatever the
    // net sends while we are here, so it doubles as a short RX check.
    let secs = echo::seconds(&a)?;
    if secs > 0 {
        let (a16, full) = channel::channel_hash_variants(&secret);
        let hashes = [a16, full.unwrap_or(a16)];
        println!("listening {secs}s for our own frame (or a relay of it) and live MC traffic…");
        let (seen, matched) = echo::after_tx(&mut radio, rxen_pin, secs, |frame, rssi, snr| {
            show(frame, rssi, snr, &chan_name, &secret, hashes);
            frame == sent
        })?;
        if matched {
            println!("[PASS] our frame heard again — TX and RX agree on this slot");
        } else {
            println!(
                "[INFO] nothing heard in {secs}s ({seen} other frame(s)) — normal if the \
                 antenna radiates into free space and the net is quiet; send from an \
                 MC device during this window to test RX"
            );
        }
    }
    Ok(())
}

/// One-line MeshCore decode, same shape as `mc-listen`, so an echo and live
/// traffic read identically.
fn show(frame: &[u8], rssi: i8, snr: f64, chan: &str, secret: &[u8], hashes: [u8; 2]) {
    let Some(f) = rustmesh_meshcore::Frame::parse(frame) else {
        println!(
            "  rx {} B unparseable rssi={rssi} snr={snr:.2}",
            frame.len()
        );
        return;
    };
    println!(
        "  mc {} {} hops={} ver={} len={} rssi={rssi} snr={snr:.2}",
        f.type_name(),
        if f.is_flood() { "flood" } else { "direct" },
        f.path_hops(),
        f.payload_ver(),
        frame.len(),
    );
    if f.payload_type() != rustmesh_meshcore::PT_GRP_TXT {
        return;
    }
    let Some(&hb) = f.payload.first() else { return };
    if !hashes.contains(&hb) {
        println!("    payload hash {hb:02X} is not channel {chan:?} — not decrypting");
        return;
    }
    match channel::decrypt_group_txt(secret, f.payload) {
        Some(msg) => println!(
            "    dec [{chan}] {:?} (mac={}, ts={})",
            msg.text.trim_end(),
            if msg.mac_ok { "ok" } else { "bad" },
            msg.timestamp
        ),
        None => println!("    hash {hb:02X} matched {chan:?} but the payload did not decrypt"),
    }
}
