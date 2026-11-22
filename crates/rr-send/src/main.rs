//! rr-send: transmit one Meshtastic frame and exit. Everything is CLI
//! flags — no config file. Defaults are US LongFast + the firmware default
//! channel PSK, so `rr-send "hello"` works out of the box on the bench.

use std::collections::HashMap;

use anyhow::{Context, Result};
use base64::Engine as _;
use rr_meshtastic::{crypto, RadioHeader, BROADCAST};
use rr_radio::{airtime_of, open_radio, tx_frame, Pins, RadioSpec, SlotSpec, UsbMatch};

const USAGE: &str = "\
usage: rr-send [flags] <text...>
  --channel <name>   channel name for the hash   (default: LongFast)
  --psk <base64>     16 or 32 byte PSK           (default: firmware default)
  --to <hex>         destination node            (default: broadcast)
  --node <hex>       sender node id              (default: 0xf00d1a2b)
  --hop-limit <n>    0..7                        (default: 3)
  --portnum <n>      Data proto portnum          (default: 1 = TEXT)
  --freq <hz> --sf <n> --bw <khz> --cr <n>       (default: 906875000/11/250/5)
  --usb <bus:addr>   pin the CH341 instead of auto-scanning
  --debug-hex        print the on-air frame";

const VALUELESS: &[&str] = &["--debug-hex"];
const WITH_VALUE: &[&str] = &[
    "--channel",
    "--psk",
    "--to",
    "--node",
    "--hop-limit",
    "--portnum",
    "--freq",
    "--sf",
    "--bw",
    "--cr",
    "--usb",
];

fn parse_hex_u32(s: &str) -> Result<u32> {
    u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).with_context(|| format!("{s:?}"))
}

fn parse_args() -> Result<(HashMap<String, String>, String)> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut flags = HashMap::new();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        if a == "-h" || a == "--help" {
            println!("{USAGE}");
            std::process::exit(0);
        }
        if VALUELESS.contains(&a.as_str()) {
            flags.insert(a.clone(), String::new());
            i += 1;
        } else if WITH_VALUE.contains(&a.as_str()) {
            let v = argv
                .get(i + 1)
                .with_context(|| format!("{a} needs a value"))?;
            flags.insert(a.clone(), v.clone());
            i += 2;
        } else if a.starts_with('-') {
            anyhow::bail!("unknown flag {a}\n{USAGE}");
        } else {
            positional.push(a.clone());
            i += 1;
        }
    }
    let text = positional.join(" ");
    if text.is_empty() {
        anyhow::bail!("nothing to send — pass the message text\n{USAGE}");
    }
    Ok((flags, text))
}

fn main() -> Result<()> {
    let (flags, text) = parse_args()?;
    let flag = |k: &str| flags.get(k).cloned();

    // Firmware default PSK for the primary channel: bytes 0x01..=0x10.
    let psk_b64 = flag("--psk").unwrap_or_else(|| "AQIDBAUGBwgJCgsMDQ4PEA==".into());
    let psk = base64::engine::general_purpose::STANDARD
        .decode(psk_b64.trim())
        .context("--psk: bad base64")?;
    if psk.len() != 16 && psk.len() != 32 {
        anyhow::bail!("--psk must decode to 16 or 32 bytes");
    }
    let channel = flag("--channel").unwrap_or_else(|| "LongFast".into());
    let to = flag("--to")
        .map(|s| parse_hex_u32(&s))
        .transpose()?
        .unwrap_or(BROADCAST);
    let node = flag("--node")
        .map(|s| parse_hex_u32(&s))
        .transpose()?
        .unwrap_or(0xF00D_1A2B);
    let hop: u8 = flag("--hop-limit")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(3);
    if hop > 7 {
        anyhow::bail!("--hop-limit must be 0..7");
    }
    let portnum: u16 = flag("--portnum")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(1);

    let usb = match flag("--usb") {
        Some(s) => {
            let (b, a) = s.split_once(':').context("--usb wants bus:addr")?;
            UsbMatch {
                vid: None,
                pid: None,
                bus: Some(b.parse().context("--usb bus")?),
                address: Some(a.parse().context("--usb addr")?),
            }
        }
        None => UsbMatch::default(),
    };
    let spec = RadioSpec {
        usb,
        pins: Pins::default(),
        tx_power_dbm: 22,
        sf_bias: 0,
        slot: SlotSpec {
            freq_hz: flag("--freq")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(906_875_000),
            bw_khz: flag("--bw").map(|s| s.parse()).transpose()?.unwrap_or(250),
            sf: flag("--sf").map(|s| s.parse()).transpose()?.unwrap_or(11),
            cr: flag("--cr").map(|s| s.parse()).transpose()?.unwrap_or(5),
            preamble: 16,
            sync_word: 0x344,
        },
    };

    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes();
    let plain = crypto::data_packet(portnum, text.as_bytes());
    let payload = crypto::encrypt_channel(&psk, node, id, &plain);
    let h = RadioHeader {
        to,
        from: node,
        id,
        hop_limit: hop,
        hop_start: hop,
        channel_hash: crypto::channel_hash(channel.as_bytes(), &psk),
        next_hop: 0,
        relay_node: node as u8,
    };
    let mut frame = h.encode().to_vec();
    frame.extend_from_slice(&payload);

    let airtime = airtime_of(&spec, frame.len());
    println!(
        "tx from={node:08X} to={to:08X} ch={channel:?} hash={:02X} id={id:08X} len={} airtime={airtime:?}",
        h.channel_hash,
        frame.len()
    );
    if flags.contains_key("--debug-hex") {
        println!(
            "frame: {}",
            frame.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
    }
    let mut radio = open_radio(&spec)?;
    tx_frame(&mut radio, spec.pins.irq, spec.pins.rxen, &frame, airtime)?;
    println!("[OK] frame transmitted");
    Ok(())
}
