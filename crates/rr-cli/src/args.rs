//! Shared CLI plumbing: tiny flag parser, radio-slot flag mapping, PSK
//! decoding. One-shot philosophy: no config file, sane LongFast defaults,
//! runs and dies.

use std::collections::HashMap;

use anyhow::{Context, Result};
use base64::Engine as _;
use rr_radio::{Pins, RadioSpec, SlotSpec, UsbMatch};

/// Firmware default PSK for the primary channel: bytes 0x01..=0x10.
pub const DEFAULT_PSK_B64: &str = "AQIDBAUGBwgJCgsMDQ4PEA==";

pub const RADIO_FLAGS: &[&str] = &["--freq", "--sf", "--bw", "--cr", "--ldro", "--usb"];

pub struct Args {
    pub flags: HashMap<String, String>,
    pub positional: Vec<String>,
}

impl Args {
    pub fn flag(&self, k: &str) -> Option<String> {
        self.flags.get(k).cloned()
    }
    pub fn has(&self, k: &str) -> bool {
        self.flags.contains_key(k)
    }
}

pub fn parse(valueless: &[&str], with_value: &[&str], usage: &str) -> Result<Args> {
    let argv: Vec<String> = std::env::args().skip(2).collect();
    let mut flags = HashMap::new();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let a = &argv[i];
        if a == "-h" || a == "--help" {
            println!("{usage}");
            std::process::exit(0);
        }
        if valueless.contains(&a.as_str()) {
            flags.insert(a.clone(), String::new());
            i += 1;
        } else if with_value.contains(&a.as_str()) {
            let v = argv
                .get(i + 1)
                .with_context(|| format!("{a} needs a value"))?;
            flags.insert(a.clone(), v.clone());
            i += 2;
        } else if a.starts_with('-') {
            anyhow::bail!("unknown flag {a}\n{usage}");
        } else {
            positional.push(a.clone());
            i += 1;
        }
    }
    Ok(Args { flags, positional })
}

pub fn parse_hex_u32(s: &str) -> Result<u32> {
    u32::from_str_radix(s.trim().trim_start_matches("0x"), 16).with_context(|| format!("{s:?}"))
}

/// Parse `name=<hex-or-b64>` (name optional) into (name, 16/32-byte key).
/// Hex is tried first: hex strings are valid base64 alphabet, and only the
/// correct interpretation yields 16/32 bytes.
pub fn parse_channel_secret(s: &str) -> Result<(String, Vec<u8>)> {
    let (name, mat) = s.split_once('=').unwrap_or(("mc", s));
    let mat = mat.trim().trim_start_matches("0x");
    let from_hex = if mat.len() % 2 == 0 {
        (0..mat.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&mat[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .ok()
            .filter(|v| v.len() == 16 || v.len() == 32)
    } else {
        None
    };
    let raw = match from_hex {
        Some(v) => v,
        None => base64::engine::general_purpose::STANDARD
            .decode(mat)
            .context("secret: not b64 or hex")?,
    };
    if raw.len() != 16 && raw.len() != 32 {
        anyhow::bail!("secret must decode to 16 or 32 bytes");
    }
    Ok((name.to_string(), raw))
}

pub fn psk_from(flags: &HashMap<String, String>) -> Result<Vec<u8>> {
    let b64 = flags
        .get("--psk")
        .cloned()
        .unwrap_or_else(|| DEFAULT_PSK_B64.into());
    let psk = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .context("--psk: bad base64")?;
    if psk.len() != 16 && psk.len() != 32 {
        anyhow::bail!("--psk must decode to 16 or 32 bytes");
    }
    Ok(psk)
}

/// Slot parameters with US LongFast defaults (AGENTS.md fact 9).
pub fn radio_spec(args: &Args) -> Result<RadioSpec> {
    let usb = match args.flag("--usb") {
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
    Ok(RadioSpec {
        usb,
        pins: Pins::default(),
        tx_power_dbm: 22,
        sf_bias: 0,
        slot: SlotSpec {
            freq_hz: args
                .flag("--freq")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(906_875_000),
            bw_khz: args
                .flag("--bw")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(250),
            sf: args
                .flag("--sf")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(11),
            cr: args
                .flag("--cr")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(5),
            preamble: 16,
            // Meshtastic firmware sync byte 0x2B -> 0x0740 = 0x24B4.
            sync_word: 0x24B4,
            ldro: match args
                .flag("--ldro")
                .map(|s| s.to_ascii_lowercase())
                .as_deref()
            {
                Some("on") | Some("1") | Some("true") => Some(true),
                Some("off") | Some("0") | Some("false") => Some(false),
                Some("auto") | None => None,
                Some(other) => {
                    anyhow::bail!("--ldro: want on|off|auto, got {other:?}");
                }
            },
        },
    })
}

pub fn packet_id() -> u32 {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes()
}
