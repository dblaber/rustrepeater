//! rr-cli mc-send: transmit one MeshCore group-channel frame and exit.
//!
//! Group texts carry no sender identity (unverified channel messages),
//! so anyone holding the channel secret can originate one — same trust
//! model as the firmware. Flood-routed, payload ver 1, empty path.

use anyhow::{Context, Result};
use base64::Engine as _;
use rr_meshcore::{build_flood_frame, channel};
use rr_radio::{airtime_of, open_radio, tx_frame, RadioSpec, SlotSpec};

use crate::args::{self, RADIO_FLAGS};

const VALUELESS: &[&str] = &["--debug-hex"];
const WITH_VALUE: &[&str] = &[
    "--mc-secret",
    "--mc-name",
    "--count",
    "--gap-ms",
    "--sync-word",
    "--preamble",
];

const USAGE: &str = "\
usage: rr-cli mc-send [flags] <text...>
  --mc-secret <s>    group secret b64 (or hex), optional name= prefix (required)
  --mc-name <name>   sender name shown in the message (default: rustrepeater)
  --count <n>        frames to send, unique timestamps (default: 2)
  --gap-ms <n>       gap between frames                  (default: 500)
  --freq <hz> --sf <n> --bw <khz> --cr <n>               (default: 910525000/7/62/5)
  --sync-word <hex>  LoRa sync word            (default: 0x344; SX127x nets: 0x34)
  --preamble <n>     preamble chips            (default: 32 — MC SF<=8 value)
  --usb <bus:addr>   pin the CH341 instead of auto-scanning
  --debug-hex        print the on-air frame";

fn parse_secret(s: &str) -> Result<(String, Vec<u8>)> {
    let (name, mat) = s.split_once('=').unwrap_or(("mc", s));
    let raw = match base64::engine::general_purpose::STANDARD.decode(mat.trim()) {
        Ok(v) => v,
        Err(_) => {
            let h = mat.trim().trim_start_matches("0x");
            (0..h.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&h[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()
                .context("--mc-secret: not b64 or hex")?
        }
    };
    if raw.len() != 16 && raw.len() != 32 {
        anyhow::bail!("--mc-secret must decode to 16 or 32 bytes");
    }
    Ok((name.to_string(), raw))
}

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
        .context("--mc-secret is required\n{USAGE}")?;
    let (_chan_name, secret) = parse_secret(&secret_s)?;
    let sender = a.flag("--mc-name").unwrap_or_else(|| "rustrepeater".into());

    let spec = RadioSpec {
        slot: SlotSpec {
            freq_hz: a
                .flag("--freq")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(910_525_000),
            bw_khz: a.flag("--bw").map(|s| s.parse()).transpose()?.unwrap_or(62),
            sf: a.flag("--sf").map(|s| s.parse()).transpose()?.unwrap_or(7),
            cr: a.flag("--cr").map(|s| s.parse()).transpose()?.unwrap_or(5),
            preamble: a
                .flag("--preamble")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(32),
            sync_word: a
                .flag("--sync-word")
                .map(|s| u16::from_str_radix(s.trim().trim_start_matches("0x"), 16))
                .transpose()?
                .unwrap_or(0x344),
        },
        ..args::radio_spec(&a)?
    };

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

    for i in 0..count {
        let payload = channel::build_group_txt(&secret, &sender, &text, now + i);
        let frame = build_flood_frame(rr_meshcore::PT_GRP_TXT, &payload);
        let airtime = airtime_of(&spec, frame.len());
        println!(
            "tx GRP_TXT ch hash={:02X} ts={} len={} airtime={airtime:?} slot={} MHz SF{}/{}k CR{} sync={:#05X}",
            payload[0],
            now + i,
            frame.len(),
            spec.slot.freq_hz,
            spec.slot.sf,
            spec.slot.bw_khz,
            spec.slot.cr,
            spec.slot.sync_word,
        );
        if a.has("--debug-hex") {
            println!(
                "  {}",
                frame.iter().map(|x| format!("{x:02x}")).collect::<String>()
            );
        }
        tx_frame(&mut radio, irq_pin, rxen_pin, &frame, airtime).context("tx")?;
        if i + 1 < count {
            std::thread::sleep(gap);
        }
    }
    println!("[OK] sent {count} frame(s) — confirm on an MC device on channel {_chan_name:?}");
    Ok(())
}
