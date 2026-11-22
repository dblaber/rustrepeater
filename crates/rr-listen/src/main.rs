//! rr-listen: one-shot RX for debugging arbitrary slot parameters —
//! everything via CLI flags, no config file. Listens for `--seconds`,
//! prints each decoded frame, exits. Defaults are US LongFast + the
//! firmware default channel PSK, so `rr-listen` alone decodes public
//! LongFast traffic on the bench.
//!
//! Future (multi-slot phases): repeatable `--slot` entries with round-robin
//! dwell across MT/MC parameters; today this is deliberately a single slot.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;
use rr_meshtastic::{crypto, RadioHeader, HEADER_LEN};
use rr_radio::{enter_rx, open_radio, Pins, RadioSpec, SlotSpec, UsbMatch};
use rr_sx1262::{Sx1262, IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT};

const USAGE: &str = "\
usage: rr-listen [flags]
  --seconds <n>      listen duration             (default: 30)
  --count <n>        exit after N shown frames   (default: 0 = no early exit)
  --channel <name>   channel name for the hash   (default: LongFast)
  --psk <base64>     16 or 32 byte PSK           (default: firmware default)
  --no-decrypt       skip channel decryption
  --from <hex>       only show frames from this node
  --raw              hex-dump every frame
  --debug-phy        also print phy-err (CRC/header) frames, not just count
  --freq <hz> --sf <n> --bw <khz> --cr <n>       (default: 906875000/11/250/5)
  --usb <bus:addr>   pin the CH341 instead of auto-scanning";

const VALUELESS: &[&str] = &["--raw", "--debug-phy", "--no-decrypt"];
const WITH_VALUE: &[&str] = &[
    "--seconds",
    "--count",
    "--channel",
    "--psk",
    "--from",
    "--freq",
    "--sf",
    "--bw",
    "--cr",
    "--usb",
];

fn parse_hex_u32(s: &str) -> Result<u32> {
    u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).with_context(|| format!("{s:?}"))
}

fn parse_args() -> Result<HashMap<String, String>> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut flags = HashMap::new();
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
        } else {
            anyhow::bail!("unknown argument {a}\n{USAGE}");
        }
    }
    Ok(flags)
}

struct Dec {
    hash: u8,
    psk: Vec<u8>,
}

fn show_frame(radio: &mut Sx1262<rr_radio::Ch341Bus>, dec: Option<&Dec>, raw: bool) -> bool {
    let (len, offset) = radio.rx_buffer_status().unwrap_or((0, 0));
    if len == 0 {
        return false;
    }
    let Ok(frame) = radio.read_buffer(offset, len as usize) else {
        return false;
    };
    let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
    let Some(h) = RadioHeader::decode(&frame) else {
        println!(
            "  rx {} B rssi={rssi} snr={:.2} (no header)",
            frame.len(),
            f64::from(snr4) / 4.0
        );
        return true;
    };
    println!(
        "  rx from={:08X} to={:08X} id={:08X} hop={}/{} ch={:02X} len={} rssi={} snr={:.2}",
        h.from,
        h.to,
        h.id,
        h.hop_limit,
        h.hop_start,
        h.channel_hash,
        frame.len(),
        rssi,
        f64::from(snr4) / 4.0,
    );
    if raw {
        println!(
            "    {}",
            frame.iter().map(|b| format!("{b:02x}")).collect::<String>()
        );
    }
    if let Some(d) = dec {
        if h.channel_hash == d.hash && frame.len() > HEADER_LEN {
            let plain = crypto::encrypt_channel(&d.psk, h.from, h.id, &frame[HEADER_LEN..]);
            if let Some((portnum, payload)) = crypto::data_decode(&plain) {
                let text = String::from_utf8_lossy(&payload);
                let shown = if text
                    .chars()
                    .all(|c| c.is_ascii_graphic() || c.is_whitespace())
                {
                    format!("{:?}", text.trim_end())
                } else {
                    format!("{}B {}", payload.len(), hex(&payload))
                };
                println!("    dec portnum={portnum} {shown}");
            }
        }
    }
    true
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() -> Result<()> {
    let flags = parse_args()?;
    let flag = |k: &str| flags.get(k).cloned();

    let seconds: u64 = flag("--seconds")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(30);
    let count: u64 = flag("--count").map(|s| s.parse()).transpose()?.unwrap_or(0);
    let raw = flags.contains_key("--raw");
    let debug_phy = flags.contains_key("--debug-phy");
    let from_filter = flag("--from").map(|s| parse_hex_u32(&s)).transpose()?;

    let dec = if flags.contains_key("--no-decrypt") {
        None
    } else {
        // Firmware default PSK for the primary channel: bytes 0x01..=0x10.
        let psk_b64 = flag("--psk").unwrap_or_else(|| "AQIDBAUGBwgJCgsMDQ4PEA==".into());
        let psk = base64::engine::general_purpose::STANDARD
            .decode(psk_b64.trim())
            .context("--psk: bad base64")?;
        if psk.len() != 16 && psk.len() != 32 {
            anyhow::bail!("--psk must decode to 16 or 32 bytes");
        }
        let channel = flag("--channel").unwrap_or_else(|| "LongFast".into());
        let hash = crypto::channel_hash(channel.as_bytes(), &psk);
        println!("channel {channel:?} hash={hash:02X} — decryption armed");
        Some(Dec { hash, psk })
    };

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

    let mut radio = open_radio(&spec)?;
    enter_rx(&mut radio, spec.pins.rxen, u32::MAX).context("enter RX")?;
    println!(
        "listening {} MHz SF{}/{}k CR{} for {seconds}s{}",
        spec.slot.freq_hz,
        spec.slot.sf,
        spec.slot.bw_khz,
        spec.slot.cr,
        from_filter.map_or(String::new(), |f| format!(" — only from {f:08X}")),
    );

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let (mut rx, mut shown, mut crc_err) = (0u64, 0u64, 0u64);
    while Instant::now() < deadline {
        let irq = match radio.irq_status() {
            Ok(v) => v,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        if irq & IRQ_TIMEOUT != 0 {
            radio.clear_irq(IRQ_TIMEOUT).ok();
        }
        if irq & (IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0 {
            radio.standby_rc().ok();
            radio.clear_irq(IRQ_ALL).ok();
            if irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0 {
                crc_err += 1;
                if debug_phy {
                    let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
                    println!(
                        "  phy-err irq={irq:#06X} rssi={rssi} snr={:.2}",
                        f64::from(snr4) / 4.0
                    );
                }
            } else {
                rx += 1;
                let keep = from_filter.is_none_or(|f| {
                    radio
                        .rx_buffer_status()
                        .ok()
                        .filter(|(len, _)| *len > 0)
                        .and_then(|(len, off)| radio.read_buffer(off, len as usize).ok())
                        .and_then(|fr| RadioHeader::decode(&fr).map(|h| h.from == f))
                        .unwrap_or(false)
                });
                if keep && show_frame(&mut radio, dec.as_ref(), raw) {
                    shown += 1;
                }
            }
            enter_rx(&mut radio, spec.pins.rxen, u32::MAX).ok();
            if count > 0 && shown >= count {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("[OK] {seconds}s done: rx={rx} shown={shown} phy-err={crc_err}");
    Ok(())
}
