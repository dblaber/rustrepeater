//! Shared CLI plumbing: tiny flag parser, per-protocol slot presets, PSK/
//! secret decoding. One-shot philosophy: no config file, live-confirmed
//! presets per airframe, runs and dies.

use std::collections::HashMap;

use anyhow::{Context, Result};
use base64::Engine as _;
use rr_radio::{Pins, RadioSpec, SlotSpec, UsbMatch};

/// Firmware default PSK for the primary channel: bytes 0x01..=0x10.
pub const DEFAULT_PSK_B64: &str = "AQIDBAUGBwgJCgsMDQ4PEA==";

/// Flags every subcommand understands (slot = preset + these overrides).
pub const RADIO_FLAGS: &[&str] = &[
    "--freq",
    "--sf",
    "--bw",
    "--cr",
    "--ldro",
    "--preamble",
    "--sync-word",
    "--usb",
];

/// Which airframe's preset fills in whatever the user did not override.
/// Both presets are live-confirmed on this bench (AGENTS facts 9, 14, 16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Meshtastic,
    MeshCore,
}

impl Proto {
    pub fn parse(s: &str) -> Result<Proto> {
        match s.trim().to_ascii_lowercase().as_str() {
            "meshtastic" | "mt" => Ok(Proto::Meshtastic),
            "meshcore" | "mc" => Ok(Proto::MeshCore),
            other => anyhow::bail!("--protocol: unknown {other:?} (meshtastic|meshcore)"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Proto::Meshtastic => "meshtastic",
            Proto::MeshCore => "meshcore",
        }
    }

    /// MT: US LongFast. MC: local MeshCore net (sync 0x1424, LDRO auto ⇒ ON
    /// at SF11/62.5k). LDRO stays `None` = auto in both presets.
    pub fn preset(self) -> SlotSpec {
        match self {
            Proto::Meshtastic => SlotSpec {
                freq_hz: 906_875_000,
                bw_khz: 250,
                sf: 11,
                cr: 5,
                preamble: 16,
                sync_word: 0x24B4, // sync byte 0x2B
                ldro: None,
            },
            Proto::MeshCore => SlotSpec {
                freq_hz: 910_525_000,
                bw_khz: 62,
                sf: 11,
                cr: 5,
                preamble: 16,      // preambleLengthForSF(SF>8)
                sync_word: 0x1424, // sync byte 0x12 (RadioLib private)
                ldro: None,
            },
        }
    }
}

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

pub fn parse_hex_u16(s: &str) -> Result<u16> {
    u16::from_str_radix(s.trim().trim_start_matches("0x"), 16).with_context(|| format!("{s:?}"))
}

/// Hex (preferred, unambiguous) or base64 key material → 16/32 bytes.
fn decode_key(material: &str) -> Option<Vec<u8>> {
    let m = material.trim().trim_start_matches("0x");
    let from_hex = if !m.is_empty() && m.len().is_multiple_of(2) {
        (0..m.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&m[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .ok()
    } else {
        None
    };
    let raw = match from_hex {
        Some(v) => v,
        None => base64::engine::general_purpose::STANDARD.decode(m).ok()?,
    };
    (raw.len() == 16 || raw.len() == 32).then_some(raw)
}

/// Parse `name=<hex-or-b64>` (name optional) into (name, 16/32-byte key).
/// A padded base64 secret with no `name=` prefix still contains `=`, so the
/// `name=` split is only trusted when both halves decode.
pub fn parse_channel_secret(s: &str) -> Result<(String, Vec<u8>)> {
    let s = s.trim();
    if let Some((name, material)) = s.split_once('=') {
        if !name.is_empty() {
            if let Some(key) = decode_key(material) {
                return Ok((name.to_string(), key));
            }
        }
    }
    decode_key(s)
        .map(|key| ("mc".to_string(), key))
        .context("secret: not 16/32 bytes of hex or base64 (use name=<hex|b64>)")
}

/// `--mc-secret` accepts a comma-separated list so several group channels
/// can be armed in one run (base64 never contains a comma).
pub fn parse_channel_secrets(s: &str) -> Result<Vec<(String, Vec<u8>)>> {
    s.split(',')
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(parse_channel_secret)
        .collect()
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

/// Slot = the protocol preset with every provided flag overriding it.
pub fn radio_spec(args: &Args, proto: Proto) -> Result<RadioSpec> {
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
    let mut slot = proto.preset();
    if let Some(v) = args.flag("--freq") {
        slot.freq_hz = v.trim().parse().context("--freq: Hz")?;
    }
    if let Some(v) = args.flag("--bw") {
        slot.bw_khz = v.trim().parse().context("--bw: kHz")?;
    }
    if let Some(v) = args.flag("--sf") {
        slot.sf = v.trim().parse().context("--sf")?;
    }
    if let Some(v) = args.flag("--cr") {
        slot.cr = v.trim().parse().context("--cr")?;
    }
    if let Some(v) = args.flag("--preamble") {
        slot.preamble = v.trim().parse().context("--preamble")?;
    }
    if let Some(v) = args.flag("--sync-word") {
        slot.sync_word = parse_hex_u16(&v).context("--sync-word: bad hex")?;
    }
    slot.ldro = match args
        .flag("--ldro")
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("on") | Some("1") | Some("true") => Some(true),
        Some("off") | Some("0") | Some("false") => Some(false),
        Some("auto") | None => None,
        Some(other) => anyhow::bail!("--ldro: want on|off|auto, got {other:?}"),
    };
    Ok(RadioSpec {
        usb,
        pins: Pins::default(),
        tx_power_dbm: 22,
        sf_bias: 0,
        slot,
    })
}

pub fn packet_id() -> u32 {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u32)
        .unwrap_or(42))
    .swap_bytes()
}
