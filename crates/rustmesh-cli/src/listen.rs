//! rmesh listen / mt-listen / mc-listen: one-shot RX dump for slot debugging.
//! Prints each decoded frame, exits after `--seconds` or `--count`.
//!
//! `--protocol meshtastic|meshcore` picks the airframe preset (aliases
//! `mt-listen` / `mc-listen`); every slot flag still overrides it.
//!
//! Future (multi-slot phases): repeatable `--slot` entries with round-robin
//! dwell across MT/MC parameters — the daemon's engine already does this.

use anyhow::Result;
use std::time::{Duration, Instant};

use rustmesh_meshtastic::{crypto, RadioHeader, HEADER_LEN};
use rustmesh_radio::{enter_rx, open_radio, slot_line};
use rustmesh_sx1262::{IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT};

use crate::args::{self, parse_hex_u32, Proto, RADIO_FLAGS};

const VALUELESS: &[&str] = &["--raw", "--debug-phy", "--no-decrypt"];
const WITH_VALUE: &[&str] = &[
    "--seconds",
    "--count",
    "--channel",
    "--psk",
    "--from",
    "--protocol",
    "--mc-secret",
];

const USAGE: &str = "\
usage: rmesh listen [flags]     (aliases: rmesh mt-listen, rmesh mc-listen)
  --protocol <p>     meshtastic|mt | meshcore|mc   (default: meshtastic)
  --seconds <n>      listen duration             (default: 30)
  --count <n>        exit after N shown frames   (default: 0 = no early exit)
  --channel <name>   MT channel name for the hash (default: LongFast)
  --psk <b64>        MT 16/32-byte PSK            (default: firmware default)
  --mc-secret <s>    MC group secret(s) hex or b64, `name=` prefix ok,
                     comma-separated to arm several channels
  --no-decrypt       skip channel decryption
  --from <hex>       only show frames from this node (meshtastic only)
  --raw              hex-dump every frame
  --debug-phy        also print phy-err (CRC/header) frames, not just count
  --freq <hz> --sf <n> --bw <khz> --cr <n>        (default MT: 906875000/11/250/5,
                                                  default MC: 910525000/7/62/5 — the
                                                  MeshCore US/Canada standard preset)
  --preamble <n>     preamble symbols            (default: 16 MT; MC follows its own
                                                  rule for --sf: 32 at SF<=8, else 16)
  --sync-word <hex>  sync register 0x0740 value  (default MT 0x24B4, MC 0x1424)
  --ldro <on|off|auto>                            (default: auto = symbols ≥16 ms)
  --usb <sel>        which radio: 3:7 | port=3-2.4 | serial=ABC (see `devices`)
  --spi <node>       use an SBC SPI radio instead (/dev/spidev0.0)
  --spi-chip <path>  gpiochip for a --spi radio   (default: /dev/gpiochip0)
  --spi-hz <n>       SPI clock for a --spi radio  (default: 1000000)
  --pins <list>      --spi pin map, e.g. reset=22,busy=17,irq=27,cs=none,rxen=none
                     (FEM enables: en=12;13 — semicolon-separated, see `devices`)";

struct McChan {
    name: String,
    secret: Vec<u8>,
    hashes: [u8; 2],
}

enum Dec {
    Mt { hash: u8, psk: Vec<u8> },
    Mc { chans: Vec<McChan> },
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn show_mc(frame: &[u8], dec: Option<&Dec>, rssi: i8, snr: f64) {
    let Some(f) = rustmesh_meshcore::Frame::parse(frame) else {
        println!("  mc {} B unparseable rssi={rssi}", frame.len());
        return;
    };
    let route = if f.is_flood() { "flood" } else { "direct" };
    println!(
        "  mc {} {route} hops={} ver={} len={} rssi={rssi} snr={snr:.2}",
        f.type_name(),
        f.path_hops(),
        f.payload_ver(),
        frame.len(),
    );
    let Some(Dec::Mc { chans }) = dec else {
        return;
    };
    match f.payload_type() {
        rustmesh_meshcore::PT_GRP_TXT => {
            if let Some(&hb) = f.payload.first() {
                if let Some(mc) = chans.iter().find(|c| c.hashes.contains(&hb)) {
                    if let Some(msg) =
                        rustmesh_meshcore::channel::decrypt_group_txt(&mc.secret, f.payload)
                    {
                        println!(
                            "    dec [{}] {:?} (mac={}, ts={})",
                            mc.name,
                            msg.text.trim_end(),
                            if msg.mac_ok { "ok" } else { "bad" },
                            msg.timestamp
                        );
                    }
                }
            }
        }
        rustmesh_meshcore::PT_ADVERT => {
            if let Some(a) = rustmesh_meshcore::relay::parse_advert(f.payload) {
                println!(
                    "    adv {} node={} name={:?} lat={:?} lon={:?} ts={}",
                    rustmesh_meshcore::relay::adv_type_name(a.adv_type),
                    a.node_id(),
                    a.name.as_deref(),
                    a.lat,
                    a.lon,
                    a.timestamp
                );
            }
        }
        _ => {}
    }
}

fn show_frame(radio: &mut rustmesh_radio::Radio, dec: Option<&Dec>, raw: bool) -> bool {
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
                // Hex only for bytes no terminal can show. Meshtastic payloads
                // are routinely UTF-8 with emoji (the bot reply that proved our
                // TX was decoded is `@!f00d1a2b 🏓PONG`), and the old rule —
                // "all ASCII or dump hex" — turned every such message into a
                // wall of hex, which reads like a decode failure.
                let printable = payload
                    .iter()
                    .all(|b| !b.is_ascii_control() || b.is_ascii_whitespace());
                let shown = if printable {
                    format!("{:?}", String::from_utf8_lossy(&payload).trim_end())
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
    run_with(Proto::Meshtastic)
}

/// `default` is only the fallback: an explicit `--protocol` still wins.
pub fn run_with(default: Proto) -> Result<()> {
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

    let proto = match a.flag("--protocol") {
        Some(p) => Proto::parse(&p)?,
        None => default,
    };
    let is_mc = proto == Proto::MeshCore;

    let dec = if a.has("--no-decrypt") {
        None
    } else if is_mc {
        match a.flag("--mc-secret") {
            Some(s) => {
                let chans = args::parse_channel_secrets(&s)?
                    .into_iter()
                    .map(|(name, secret)| {
                        let (a16, full) =
                            rustmesh_meshcore::channel::channel_hash_variants(&secret);
                        println!("mc channel {name:?} hash={a16:02X} — decryption armed");
                        Ok(McChan {
                            name,
                            hashes: [a16, full.unwrap_or(a16)],
                            secret,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                if chans.is_empty() {
                    anyhow::bail!("--mc-secret: no channel given");
                }
                Some(Dec::Mc { chans })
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

    let spec = args::radio_spec(&a, proto)?;
    let mut radio = open_radio(&spec)?;
    enter_rx(&mut radio, spec.pins.rxen, u32::MAX)?;
    println!(
        "listening {} [{}] for {seconds}s{}",
        slot_line(&spec),
        proto.as_str(),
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
