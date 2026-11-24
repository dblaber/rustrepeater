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
    /// MeshCore flood forwarding (opt-IN; off by default — see `McRelay`).
    #[serde(default)]
    pub mc_relay: McRelay,
    /// Companion socket (disabled when absent).
    #[serde(default)]
    pub server: ServerConf,
    /// State persistence (disabled when absent).
    #[serde(default)]
    pub state: StateConf,
    /// Neighbour table (nodes heard; MC adverts + MT headers).
    #[serde(default)]
    pub neighbours: Neighbours,
}

/// Neighbour table sizing: bounded by `capacity`, TTL-pruned by `ttl_s`.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Neighbours {
    pub capacity: usize,
    pub ttl_s: u64,
}

impl Default for Neighbours {
    fn default() -> Self {
        Self {
            capacity: 256,
            ttl_s: 86_400,
        }
    }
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

/// MeshCore flood forwarding — **opt-in**, default off.
///
/// MeshCore is flood-routed, so a repeater that retransmits everything it
/// hears can storm a live net. This relay therefore only forwards to MC
/// slots *other* than the one a frame arrived on (a single MC slot is a
/// no-op), charges the egress slot's airtime budget, and drops frames whose
/// flood path already contains our own hash (armed when `path_hash` is
/// configured). We retransmit the frame verbatim: appending a real MeshCore
/// path entry needs the forwarding node's identity key, which this project
/// does not implement.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McRelay {
    pub enabled: bool,
    /// Stop forwarding once a frame's path has this many hops.
    pub max_hops: usize,
    /// Also forward `ADVERT` floods (they storm harder than chat traffic).
    pub adverts: bool,
    /// Our 3-byte MeshCore path hash (hex, e.g. "0x1A2B3C") for the
    /// loop-guard. Without it only the packet-hash seen-ring guards loops.
    pub path_hash: Option<String>,
}

impl Default for McRelay {
    fn default() -> Self {
        Self {
            enabled: false,
            max_hops: 3,
            adverts: false,
            path_hash: None,
        }
    }
}

impl McRelay {
    /// Parsed [`Self::path_hash`]; `None` when unset or malformed.
    pub fn parsed_path_hash(&self) -> Option<[u8; 3]> {
        let s = self.path_hash.as_deref()?.trim().trim_start_matches("0x");
        let b = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        if b.len() != 3 {
            return None;
        }
        Some([b[0], b[1], b[2]])
    }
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
    /// LoRa sync-word register value (0x0740, two bytes).
    /// Meshtastic = 0x24B4 (sync byte 0x2B); MeshCore = 0x1424 (byte 0x12).
    #[serde(default = "default_sync_word")]
    pub sync_word: u16,
    /// LDRO policy: "auto" (default), "on", "off". MeshCore/RadioLib uses
    /// auto LDRO: SF11/62.5k has 32.8 ms symbols, so LDRO is ON on air.
    #[serde(default)]
    pub ldro: Option<String>,
    /// RX dwell before switching to the next slot (Phase 2 scan loop).
    #[serde(default = "default_dwell_ms")]
    pub dwell_ms: u64,
    /// TX airtime budget for this slot as a % of `[duty] window_s`.
    /// Defaults to `[duty] budget_pct`; the radio-wide total is enforced on
    /// top of it (see `rr_core::airtime::SlotBudgets`).
    #[serde(default)]
    pub duty_pct: Option<u8>,
}

impl Slot {
    /// Effective LDRO for this slot: explicit setting, else auto
    /// (RadioLib/MeshCore enables LDRO automatically when symbols ≥16 ms).
    pub fn ldro(&self) -> Option<bool> {
        match self.ldro.as_deref() {
            Some("on") => Some(true),
            Some("off") => Some(false),
            Some("auto") | None => None,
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
    // Meshtastic firmware sync byte 0x2B -> 0x0740 = 0x24B4.
    0x24B4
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

    /// TX duty percentage for one slot (`[duty] budget_pct` unless the slot
    /// overrides it with its own `duty_pct`).
    pub fn duty_pct_for(&self, s: &Slot) -> u8 {
        s.duty_pct.unwrap_or(self.duty.budget_pct)
    }

    /// Scan-plan indices of MeshCore slots other than `ingress` — the only
    /// places `[mc_relay]` will forward a heard flood frame to (never back
    /// out of the slot it came in on, which is what storms a live net).
    pub fn mc_egress_slots(&self, ingress: usize) -> Vec<usize> {
        self.scan_plan()
            .iter()
            .enumerate()
            .filter(|(i, s)| *i != ingress && s.protocol == "meshcore")
            .map(|(i, _)| i)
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
