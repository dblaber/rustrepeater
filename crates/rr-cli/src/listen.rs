//! rr-cli listen: one-shot RX for debugging arbitrary slot parameters.
//! Prints each decoded frame, exits after --seconds or --count.
//!
//! Future (multi-slot phases): repeatable `--slot` entries with round-robin
//! dwell across MT/MC parameters; today this is deliberately a single slot.

use anyhow::{Context, Result};
use std::time::{Duration, Instant};

use rr_meshtastic::{crypto, RadioHeader, HEADER_LEN};
use rr_radio::{enter_rx, open_radio};
use rr_sx1262::{Sx1262, IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT};

use crate::args::{self, parse_hex_u32, RADIO_FLAGS};

const VALUELESS: &[&str] = &["--raw", "--debug-phy", "--no-decrypt"];
const WITH_VALUE: &[&str] = &[
    "--seconds",
    "--count",
    "--channel",
    "--psk",
    "--from",
    "--protocol",
    "--mc-secret",
    "--sync-word",
    "--preamble",
];

const USAGE: &str = "\
usage: rr-cli listen [flags]
  --protocol <p>     meshtastic | meshcore       (default: meshtastic)
  --preamble <n>     preamble chips             (meshcore default: 16)
  --seconds <n>      listen duration             (default: 30)
  --count <n>        exit after N shown frames   (default: 0 = no early exit)
  --channel <name>   channel name for the hash   (default: LongFast)
  --psk <base64>     16 or 32 byte PSK           (default: firmware default)
  --mc-secret <s>    MeshCore group secret, hex or b64 (name= prefix ok)
  --no-decrypt       skip channel decryption
  --from <hex>       only show frames from this node (meshtastic only)
  --raw              hex-dump every frame
  --debug-phy        also print phy-err (CRC/header) frames, not just count
  --freq <hz> --sf <n> --bw <khz> --cr <n>       (default MT: 906875000/11/250/5,
                                                 default MC: 910525000/11/62/5, LDRO auto)
  --sync-word <hex>  sync register 0x0740 value  (MC default: 0x1424; MT: 0x24B4)
  --usb <bus:addr>   pin the CH341 instead of auto-scanning";

enum Dec {
    Mt {
        hash: u8,
        psk: Vec<u8>,
    },
    Mc {
        name: String,
        secret: Vec<u8>,
        hashes: [u8; 2],
    },
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn show_mc(frame: &[u8], dec: Option<&Dec>, rssi: i8, snr: f64) {
    match rr_meshcore::Frame::parse(frame) {
        Some(f) => {
            let route = if f.is_flood() { "flood" } else { "direct" };
            println!(
                "  mc {} {route} hops={} ver={} len={} rssi={rssi} snr={snr:.2}",
                f.type_name(),
                f.path_hops(),
                f.payload_ver(),
                frame.len(),
            );
            if f.payload_type() == rr_meshcore::PT_GRP_TXT {
                if let (
                    Some(&hb),
                    Some(Dec::Mc {
                        name,
                        secret,
                        hashes,
                    }),
                ) = (f.payload.first(), dec)
                {
                    if hashes.contains(&hb) {
                        if let Some(msg) =
                            rr_meshcore::channel::decrypt_group_txt(secret, f.payload)
                        {
                            println!(
                                "    dec [{}] {:?} (mac={}, ts={})",
                                name,
                                msg.text.trim_end(),
                                if msg.mac_ok { "ok" } else { "bad" },
                                msg.timestamp
                            );
                        }
                    }
                }
            }
        }
        None => println!("  mc {} B unparseable rssi={rssi}", frame.len()),
    }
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
    let snr = f64::from(snr4) / 4.0;
    if matches!(dec, Some(Dec::Mc { .. })) {
        if raw {
            println!("    {}", hex(&frame));
        }
        show_mc(&frame, dec, rssi, snr);
        return true;
    }
    let Some(h) = RadioHeader::decode(&frame) else {
        println!(
            "  rx {} B rssi={rssi} snr={snr:.2} (no header)",
            frame.len()
        );
        return true;
    };
    println!(
        "  rx from={:08X} to={:08X} id={:08X} hop={}/{} ch={:02X} len={} rssi={} snr={snr:.2}",
        h.from,
        h.to,
        h.id,
        h.hop_limit,
        h.hop_start,
        h.channel_hash,
        frame.len(),
        rssi,
    );
    if raw {
        println!("    {}", hex(&frame));
    }
    if let Some(Dec::Mt { hash, psk }) = dec {
        if h.channel_hash == *hash && frame.len() > HEADER_LEN {
            let plain = crypto::encrypt_channel(psk, h.from, h.id, &frame[HEADER_LEN..]);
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

pub fn run() -> Result<()> {
    let mut with_value: Vec<&str> = WITH_VALUE.to_vec();
    with_value.extend(RADIO_FLAGS);
    let a = args::parse(VALUELESS, &with_value, USAGE)?;

    let seconds: u64 = a
        .flag("--seconds")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(30);
    let count: u64 = a
        .flag("--count")
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(0);
    let raw = a.has("--raw");
    let debug_phy = a.has("--debug-phy");
    let from_filter = a.flag("--from").map(|s| parse_hex_u32(&s)).transpose()?;

    let protocol = a.flag("--protocol").unwrap_or_else(|| "meshtastic".into());
    let is_mc = match protocol.as_str() {
        "meshtastic" | "mt" => false,
        "meshcore" | "mc" => true,
        other => anyhow::bail!("--protocol: unknown {other:?} (meshtastic|meshcore)"),
    };

    let dec = if a.has("--no-decrypt") {
        None
    } else if is_mc {
        match a.flag("--mc-secret") {
            Some(s) => {
                let (name, secret) = args::parse_channel_secret(&s)?;
                let (a16, full) = rr_meshcore::channel::channel_hash_variants(&secret);
                println!("mc channel {name:?} hash={a16:02X} — decryption armed");
                Some(Dec::Mc {
                    name: name.to_string(),
                    hashes: [a16, full.unwrap_or(a16)],
                    secret,
                })
            }
            None => None,
        }
    } else {
        let psk = args::psk_from(&a.flags)?;
        let channel = a.flag("--channel").unwrap_or_else(|| "LongFast".into());
        let hash = crypto::channel_hash(channel.as_bytes(), &psk);
        println!("channel {channel:?} hash={hash:02X} — decryption armed");
        Some(Dec::Mt { hash, psk })
    };

    let mut spec = args::radio_spec(&a)?;
    if is_mc {
        if a.flag("--freq").is_none() {
            spec.slot.freq_hz = 910_525_000;
        }
        if a.flag("--sf").is_none() {
            spec.slot.sf = 11;
        }
        if a.flag("--bw").is_none() {
            spec.slot.bw_khz = 62;
        }
        if a.flag("--cr").is_none() {
            spec.slot.cr = 5;
        }
        if a.flag("--preamble").is_none() {
            // MeshCore/RadioLib: preambleLengthForSF(SF>8) = 16 symbols.
            spec.slot.preamble = 16;
        }
        if a.flag("--sync-word").is_none() {
            // Stock MeshCore uses the private sync byte 0x12 -> 0x1424.
            spec.slot.sync_word = 0x1424;
        }
        // LDRO stays auto (None): RadioLib enables it at SF11/62.5k.
    }
    if let Some(sw) = a.flag("--sync-word") {
        spec.slot.sync_word = u16::from_str_radix(sw.trim().trim_start_matches("0x"), 16)
            .context("--sync-word: bad hex")?;
    }

    let mut radio = open_radio(&spec)?;
    enter_rx(&mut radio, spec.pins.rxen, u32::MAX)?;
    println!(
        "listening {} MHz SF{}/{}k CR{} sync={:#05X} for {seconds}s{}",
        spec.slot.freq_hz,
        spec.slot.sf,
        spec.slot.bw_khz,
        spec.slot.cr,
        spec.slot.sync_word,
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
                let keep = is_mc
                    || from_filter.is_none_or(|f| {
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
