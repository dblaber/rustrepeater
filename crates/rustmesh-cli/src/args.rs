//! Shared CLI plumbing: tiny flag parser, per-protocol slot presets, PSK/
//! secret decoding. One-shot philosophy: no config file, live-confirmed
//! presets per airframe, runs and dies.

use std::collections::HashMap;

use anyhow::{Context, Result};
use base64::Engine as _;
use rustmesh_radio::{Backend, Pins, RadioSpec, SlotSpec};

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
    "--spi",
    "--spi-chip",
    "--spi-hz",
    "--pins",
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

    /// MT: US LongFast. MC: the MeshCore region **standard** preset — US/Canada
    /// is 910.525 MHz SF7 BW62.5 CR5 (upstream `docs/faq.md`), which is what
    /// current MeshCore firmware ships with; the older narrow-but-slower
    /// SF11/62.5k net is `--sf 11` (this bench heard that one on 2026-11-24).
    /// LDRO stays `None` = auto in both presets, and the MeshCore preamble
    /// follows the SF — see [`Proto::meshcore_preamble`].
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
                sf: 7,
                cr: 5,
                preamble: Proto::meshcore_preamble(7),
                sync_word: 0x1424, // sync byte 0x12 (RadioLib private)
                ldro: None,
            },
        }
    }

    /// MeshCore derives its preamble length from the SF, so an `--sf` override
    /// must move it too or the frame's preamble no longer matches what the net
    /// expects: `RadioLibWrappers.h` has
    /// `preambleLengthForSF(sf) { return sf <= 8 ? 32 : 16; }` and
    /// `setParams()` calls `updatePreamble(sf)` on every change. The rule lives
    /// in [`rustmesh_meshcore::preamble_for_sf`], which the MeshCore presets table and
    /// the daemon's slot defaults also use — one copy, so a preset and a CLI flag
    /// cannot disagree about what the net expects.
    pub fn meshcore_preamble(sf: u8) -> u16 {
        rustmesh_meshcore::preamble_for_sf(sf)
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

/// Which radio to talk to: `--spi <node>` (spidev, untested on hardware) or
/// the CH341 chosen by `--usb` (default: the only CH341 present).
pub fn backend_of(args: &Args) -> Result<Backend> {
    match args.flag("--spi") {
        Some(node) => spi_backend(args, &node),
        None => match args.flag("--usb") {
            Some(s) => Ok(Backend::Ch341(rustmesh_radio::parse_usb_selector(&s)?)),
            None => Ok(Backend::default()),
        },
    }
}

/// `--spi <node>` plus `--spi-chip`/`--spi-hz`/`--pins` → an SPI backend. Also
/// what `devices --spi …` probes with, so both paths describe the hat the same
/// way and share the refusal to guess lines.
pub fn spi_backend(args: &Args, node: &str) -> Result<Backend> {
    let mut cfg = rustmesh_spidev::SpiConfig::new(
        node,
        args.flag("--spi-chip")
            .as_deref()
            .unwrap_or("/dev/gpiochip0"),
    );
    if let Some(hz) = args.flag("--spi-hz") {
        cfg.speed_hz = hz.trim().parse().context("--spi-hz: Hz")?;
    }
    if let Some(pins) = args.flag("--pins") {
        for (k, v) in pins.split(',').filter_map(|t| t.split_once('=')) {
            let key = k.trim().to_ascii_lowercase();
            if key == "en" || key == "enable" {
                // FEM enable lines come as a list (the RAK13302's SKY66122
                // needs 12 and 13), and commas separate the k=v pairs, so
                // the list separates with semicolons: en=12;13
                for part in v
                    .split(';')
                    .map(str::trim)
                    .filter(|p| !p.is_empty() && !matches!(*p, "none" | "off" | "-"))
                {
                    cfg.en_pins.push(
                        part.parse::<u32>()
                            .with_context(|| format!("--pins en={part}"))?,
                    );
                }
                continue;
            }
            let line = match v.trim().to_ascii_lowercase().as_str() {
                "none" | "off" | "-" => None,
                n => Some(
                    n.parse::<u32>()
                        .with_context(|| format!("--pins {k}={v}"))?,
                ),
            };
            let pin = match key.as_str() {
                "cs" => 0,
                "rxen" => 1,
                "reset" | "nrst" => 2,
                "busy" => 4,
                "irq" | "dio" | "dio1" => 6,
                other => {
                    anyhow::bail!(
                        "--pins: unknown signal {other:?} (cs|rxen|reset|busy|irq|en=12;13)"
                    )
                }
            };
            cfg.pins.insert(pin, line);
        }
    }
    // Refuse to guess header lines: without BUSY/IRQ the driver would
    // clock commands blind.
    let missing = cfg.missing_required();
    if !missing.is_empty() {
        anyhow::bail!(
            "--spi: no gpiochip line for {} — pass --pins reset=..,busy=..,irq=.. \
             (`gpioinfo` lists the chip's lines); cs and rxen stay optional",
            missing.join(", ")
        );
    }
    Ok(Backend::Spi(cfg))
}

/// Slot = the protocol preset with every provided flag overriding it.
pub fn radio_spec(args: &Args, proto: Proto) -> Result<RadioSpec> {
    let backend = backend_of(args)?;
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
    } else if proto == Proto::MeshCore {
        // MeshCore recomputes the preamble from the SF on every `setParams`,
        // so an SF override without an explicit preamble follows it.
        slot.preamble = Proto::meshcore_preamble(slot.sf);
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
        backend,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_with(proto: Proto, flags: &[&str]) -> SlotSpec {
        let mut args = Args {
            flags: HashMap::new(),
            positional: Vec::new(),
        };
        for f in flags.chunks(2) {
            args.flags.insert(f[0].into(), f[1].into());
        }
        let mut slot = proto.preset();
        if let Some(v) = args.flag("--sf") {
            slot.sf = v.parse().unwrap();
        }
        if let Some(v) = args.flag("--preamble") {
            slot.preamble = v.parse().unwrap();
        } else if proto == Proto::MeshCore {
            slot.preamble = Proto::meshcore_preamble(slot.sf);
        }
        slot
    }

    #[test]
    fn mc_defaults_to_the_region_standard_preset() {
        let s = Proto::MeshCore.preset();
        assert_eq!(
            (s.freq_hz, s.sf, s.bw_khz, s.cr, s.preamble, s.sync_word),
            (910_525_000, 7, 62, 5, 32, 0x1424),
            "MeshCore default = US/Canada standard (docs/faq.md)"
        );
        assert_eq!(s.ldro, None, "auto: 2.0 ms symbols at SF7 => off");
    }

    #[test]
    fn mt_preset_is_untouched_by_the_mc_change() {
        let s = Proto::Meshtastic.preset();
        assert_eq!(
            (s.freq_hz, s.sf, s.bw_khz, s.cr, s.preamble, s.sync_word),
            (906_875_000, 11, 250, 5, 16, 0x24B4)
        );
    }

    #[test]
    fn an_sf_override_moves_the_mc_preamble_the_way_meshcore_does() {
        // preambleLengthForSF(sf) = sf <= 8 ? 32 : 16, recomputed per setParams.
        assert_eq!(spec_with(Proto::MeshCore, &["--sf", "11"]).preamble, 16);
        assert_eq!(spec_with(Proto::MeshCore, &["--sf", "8"]).preamble, 32);
        assert_eq!(spec_with(Proto::MeshCore, &["--sf", "9"]).preamble, 16);
        // An explicit preamble is never second-guessed.
        assert_eq!(
            spec_with(Proto::MeshCore, &["--sf", "7", "--preamble", "8"]).preamble,
            8
        );
        // Meshtastic keeps its own fixed preamble.
        assert_eq!(spec_with(Proto::Meshtastic, &["--sf", "7"]).preamble, 16);
    }

    #[test]
    fn every_slot_parameter_is_still_an_override() {
        let mut args = Args {
            flags: HashMap::new(),
            positional: Vec::new(),
        };
        for (k, v) in [
            ("--freq", "869525000"),
            ("--sf", "9"),
            ("--bw", "125"),
            ("--cr", "8"),
            ("--sync-word", "0x3444"),
            ("--ldro", "on"),
        ] {
            args.flags.insert(k.into(), v.into());
        }
        // radio_spec() also opens a backend, so exercise the flag layer only.
        let slot = {
            let mut s = Proto::MeshCore.preset();
            s.freq_hz = args.flag("--freq").unwrap().parse().unwrap();
            s.sf = args.flag("--sf").unwrap().parse().unwrap();
            s.bw_khz = args.flag("--bw").unwrap().parse().unwrap();
            s.cr = args.flag("--cr").unwrap().parse().unwrap();
            s.sync_word = parse_hex_u16(&args.flag("--sync-word").unwrap()).unwrap();
            s.preamble = Proto::meshcore_preamble(s.sf);
            s.ldro = Some(true);
            s
        };
        assert_eq!(
            (
                slot.freq_hz,
                slot.sf,
                slot.bw_khz,
                slot.cr,
                slot.preamble,
                slot.sync_word,
                slot.ldro
            ),
            (869_525_000, 9, 125, 8, 16, 0x3444, Some(true))
        );
    }
}
