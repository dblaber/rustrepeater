//! rr-cli mc-send: transmit one MeshCore group-channel frame and exit.
//!
//! Group texts carry no sender identity (unverified channel messages),
//! so anyone holding the channel secret can originate one — same trust
//! model as the firmware. Flood-routed, payload ver 1, empty path.
//!
//! MeshCore *relay* TX stays deliberately off in the daemon (flood-forward
//! risk on live nets); this one-shot command is the audited way to put an
//! MC frame on the air from the bench.

use anyhow::{Context, Result};
use rr_meshcore::{build_flood_frame, channel};
use rr_radio::{airtime_of, open_radio, slot_line, tx_frame};

use crate::args::{self, Proto, RADIO_FLAGS};

const VALUELESS: &[&str] = &["--debug-hex"];
const WITH_VALUE: &[&str] = &["--mc-secret", "--mc-name", "--count", "--gap-ms"];

const USAGE: &str = "\
usage: rr-cli mc-send [flags] <text...>
  --mc-secret <s>    group secret b64 or hex, `name=` prefix optional (required)
  --mc-name <name>   sender name shown in the message (default: rustrepeater)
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
  --debug-hex        print the on-air frame";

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

    for i in 0..count {
        let payload = channel::build_group_txt(&secret, &sender, &text, now + i);
        let frame = build_flood_frame(rr_meshcore::PT_GRP_TXT, &payload);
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
        if i + 1 < count {
            std::thread::sleep(gap);
        }
    }
    println!("[OK] sent {count} frame(s) — confirm on an MC device on channel {chan_name:?}");
    Ok(())
}
