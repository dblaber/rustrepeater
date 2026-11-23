//! TOML configuration (subset of PLAN.md §3 sketch — single radio/slot for
//! Phase 1; extra keys are rejected to catch typos early).

use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub device: Device,
    pub radio: Radio,
    /// Primary slot (Phase-1 shape; also the first slot when `[[slots]]`
    /// is empty).
    pub slot: Slot,
    /// Additional scanned slots (Phase 2). Round-robin after the primary.
    #[serde(default)]
    pub slots: Vec<Slot>,
    #[serde(default)]
    pub duty: Duty,
    #[serde(default)]
    pub relay: Relay,
    /// Optional channel used by `tx-test` (kept in local, gitignored configs
    /// when it carries a PSK).
    #[serde(default)]
    pub channel: Option<Channel>,
    /// MeshCore group channels to decrypt in monitor output (RX only).
    #[serde(default)]
    pub mc_channels: Vec<McChannel>,
    /// Companion socket (disabled when absent).
    #[serde(default)]
    pub server: ServerConf,
    /// State persistence (disabled when absent).
    #[serde(default)]
    pub state: StateConf,
}

/// State persistence config: `path` absent → disabled.
#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct StateConf {
    pub path: Option<String>,
}

/// Companion socket config: `port` absent → server disabled.
#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConf {
    pub port: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McChannel {
    pub name: String,
    /// Group secret as base64 (16 or 32 bytes).
    pub secret_b64: String,
}

impl McChannel {
    pub fn secret(&self) -> anyhow::Result<Vec<u8>> {
        use base64::Engine as _;
        let k = base64::engine::general_purpose::STANDARD
            .decode(self.secret_b64.trim())
            .map_err(|e| anyhow::anyhow!("mc_channels[{}].secret_b64: {e}", self.name))?;
        if k.len() != 16 && k.len() != 32 {
            anyhow::bail!("mc_channels secret must decode to 16 or 32 bytes");
        }
        Ok(k)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// Channel name; XOR-hashed with the PSK to stamp the radio header.
    pub name: String,
    /// PSK as base64 (16 or 32 bytes).
    pub psk_b64: String,
}

impl Channel {
    pub fn psk(&self) -> anyhow::Result<Vec<u8>> {
        use base64::Engine as _;
        let k = base64::engine::general_purpose::STANDARD
            .decode(self.psk_b64.trim())
            .map_err(|e| anyhow::anyhow!("channel.psk_b64: {e}"))?;
        if k.len() != 16 && k.len() != 32 {
            anyhow::bail!("channel.psk_b64 must decode to 16 or 32 bytes");
        }
        Ok(k)
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Device {
    pub name: String,
    /// Own node id as hex string ("0x12345678"); stamps relay_node on
    /// forwarded packets. Optional in Phase 1.
    pub node_id: Option<String>,
}

impl Default for Device {
    fn default() -> Self {
        Self {
            name: "rustrepeater".into(),
            node_id: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Radio {
    /// "ch341" (only backend so far).
    pub backend: String,
    #[serde(default)]
    pub usb: Usb,
    #[serde(default)]
    pub pins: Pins,
    #[serde(default = "default_power")]
    pub tx_power_dbm: u8,
    /// SetModulationParams SF byte offset. Keep 0: the "runs one SF low"
    /// theory was disproven against a meshtasticd wire trace (§1.3-13) —
    /// RadioLib writes the true SF and is heard fine.
    #[serde(default)]
    pub sf_bias: i8,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Usb {
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub bus: Option<u8>,
    pub address: Option<u8>,
}

impl Default for Usb {
    fn default() -> Self {
        Self {
            vid: Some(0x1A86),
            pid: Some(0x5512),
            bus: None,
            address: None,
        }
    }
}

/// CH341 GPIO numbers (MeshToad wiring).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pins {
    pub cs: u8,
    pub reset: u8,
    pub busy: u8,
    pub irq: u8,
    pub rxen: u8,
}

impl Default for Pins {
    fn default() -> Self {
        Self {
            cs: 0,
            reset: 2,
            busy: 4,
            irq: 6,
            rxen: 1,
        }
    }
}

fn default_power() -> u8 {
    22
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    #[serde(default)]
    pub name: String,
    /// "meshtastic" (Phase 1) | "meshcore" (Phase 2).
    pub protocol: String,
    pub freq_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    pub cr: u8,
    #[serde(default = "default_preamble")]
    pub preamble: u16,
    /// LoRa sync word: Meshtastic public 0x344, private 0x142.
    #[serde(default = "default_sync_word")]
    pub sync_word: u16,
    /// LDRO policy: "auto" (default), "on", "off". MeshCore slots default
    /// to "off" (RadioLib nets never set LDRO; bench-verified SF11/62.5k).
    #[serde(default)]
    pub ldro: Option<String>,
    /// RX dwell before switching to the next slot (Phase 2 scan loop).
    #[serde(default = "default_dwell_ms")]
    pub dwell_ms: u64,
}

impl Slot {
    /// Effective LDRO for this slot: explicit setting, else protocol
    /// default (meshcore = off, meshtastic = auto).
    pub fn ldro(&self) -> Option<bool> {
        match self.ldro.as_deref() {
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some("auto") | None => {
                if self.protocol == "meshcore" {
                    Some(false)
                } else {
                    None
                }
            }
            Some(other) => {
                eprintln!("slot {:?}: unknown ldro {other:?} (auto|on|off)", self.name);
                None
            }
        }
    }
}

fn default_dwell_ms() -> u64 {
    1500
}

fn default_preamble() -> u16 {
    16
}

fn default_sync_word() -> u16 {
    0x344
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Duty {
    pub window_s: u64,
    pub budget_pct: u8,
}

impl Default for Duty {
    fn default() -> Self {
        Self {
            window_s: 3600,
            budget_pct: 30,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Relay {
    /// Delay before retransmitting a relayed packet (collision spread).
    pub backoff_ms: u64,
    pub seen_ttl_s: u64,
    pub seen_capacity: usize,
    /// RX re-arm timeout; USB IRQ polling makes long continuous RX risky.
    pub rx_timeout_s: u64,
    pub queue_depth: usize,
}

impl Default for Relay {
    fn default() -> Self {
        Self {
            backoff_ms: 200,
            seen_ttl_s: 600,
            seen_capacity: 160,
            rx_timeout_s: 10,
            queue_depth: 16,
        }
    }
}

impl Duty {
    pub fn budget(&self) -> (Duration, u8) {
        (Duration::from_secs(self.window_s), self.budget_pct)
    }
}

impl Config {
    /// Board bring-up parameters for `rr-radio` (verified sequence lives
    /// there, not here).
    /// SlotSpec for any configured slot (primary slot = scan_plan()[0]).
    pub fn slot_spec(s: &Slot) -> rr_radio::SlotSpec {
        rr_radio::SlotSpec {
            freq_hz: s.freq_hz,
            bw_khz: s.bw_khz,
            sf: s.sf,
            cr: s.cr,
            preamble: s.preamble,
            sync_word: s.sync_word,
            ldro: s.ldro(),
        }
    }

    /// RadioSpec for any configured slot (primary slot = scan_plan()[0]).
    pub fn slot_radio_spec(&self, s: &Slot) -> rr_radio::RadioSpec {
        rr_radio::RadioSpec {
            usb: rr_radio::UsbMatch {
                vid: self.radio.usb.vid,
                pid: self.radio.usb.pid,
                bus: self.radio.usb.bus,
                address: self.radio.usb.address,
            },
            pins: rr_radio::Pins {
                cs: self.radio.pins.cs,
                reset: self.radio.pins.reset,
                busy: self.radio.pins.busy,
                irq: self.radio.pins.irq,
                rxen: self.radio.pins.rxen,
            },
            tx_power_dbm: self.radio.tx_power_dbm,
            sf_bias: self.radio.sf_bias,
            slot: Self::slot_spec(s),
        }
    }

    /// Primary slot's RadioSpec (same as `slot_radio_spec(scan_plan()[0])`).
    pub fn radio_spec(&self) -> rr_radio::RadioSpec {
        self.slot_radio_spec(&self.slot)
    }

    pub fn node_id(&self) -> Option<u32> {
        self.device.node_id.as_deref().map(|s| {
            u32::from_str_radix(
                s.trim().trim_start_matches("0x").trim_start_matches("X"),
                16,
            )
            .unwrap_or(0)
        })
    }

    /// Effective scan order: primary `[slot]` first, then `[[slots]]`.
    pub fn scan_plan(&self) -> Vec<&Slot> {
        std::iter::once(&self.slot)
            .chain(self.slots.iter())
            .collect()
    }
}

pub fn load(path: &std::path::Path) -> anyhow::Result<Config> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
    let cfg: Config = toml::from_str(&text)?;
    if cfg.radio.backend != "ch341" {
        anyhow::bail!(
            "backend {:?} not implemented (only ch341)",
            cfg.radio.backend
        );
    }
    for s in cfg.scan_plan() {
        match s.protocol.as_str() {
            "meshtastic" | "meshcore" => {}
            other => anyhow::bail!("slot {:?}: unknown protocol {other:?}", s.name),
        }
    }
    Ok(cfg)
}
