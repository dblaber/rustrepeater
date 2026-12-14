//! MeshToad board layer: CH341->LoraBus adapter, verified bring-up
//! sequence, RX/TX entry helpers. Mirrors the meshtasticd/RadioLib wire
//! trace byte-for-byte (PLAN §1.3-15/16); do not "clean up" the raw_cmd
//! calls — this exact sequence is the only one proven mesh-audible on this
//! bench. Config-agnostic: callers hand in a [`RadioSpec`].

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rustmesh_airtime::{airtime_ms, AirtimeParams};
use rustmesh_ch341::{Ch341, Pin, Selector};
use rustmesh_sx1262::{BusError, LoRaParams, LoraBus, Sx1262, IRQ_ALL};

pub mod probe;

pub use probe::{discover, probe, probe_adapter, probe_with, DeviceQuery, ProbeReport};
/// Re-exported so a listing (rmesh/daemon `devices`) does not need to depend
/// on the transport crate just to print an adapter.
pub use rustmesh_ch341::{DeviceInfo, DEFAULT_PID, DEFAULT_VID};
/// Re-exported so `[radio] backend = "sim"` can be built from the config without
/// the daemon depending on the harness crate directly.
pub use rustmesh_sim::{SimBus, SimConfig};

pub struct Ch341Bus {
    dev: Ch341,
}

impl LoraBus for Ch341Bus {
    fn delay_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn gpio_dir(&mut self, pin: Pin, output: bool) -> Result<(), BusError> {
        self.dev.gpio_set_dir(pin, output).map_err(bus_err)
    }
    fn gpio_write(&mut self, pin: Pin, value: bool) -> Result<(), BusError> {
        self.dev.gpio_set(pin, value).map_err(bus_err)
    }
    fn gpio_read(&mut self, pin: Pin) -> Result<bool, BusError> {
        self.dev.gpio_get(pin).map_err(bus_err)
    }

    fn frame(&mut self, _cs: Pin, out: &[u8], read_len: usize) -> Result<Vec<u8>, BusError> {
        // CS is owned by the transport: rustmesh-ch341::spi_frame brackets every
        // frame with a GPIO0 low->high toggle (commands latch on the CS
        // rising edge, PLAN §1.3-15). The bit-bang detour for odd opcodes
        // is retired — the "LSB glitch" was really the missing toggle.
        let r = self.dev.spi_frame(out, read_len);
        if std::env::var_os("RR_SPI_TRACE").is_some() {
            match &r {
                Ok(inb) => eprintln!("spi out={} read={read_len} in={}", hexs(out), hexs(inb)),
                Err(e) => eprintln!("spi out={} read={read_len} ERR {e}", hexs(out)),
            }
        }
        r.map_err(bus_err)
    }
}

/// Transport error mapping, keeping the *kind* of failure: an unplugged
/// adapter is `BusError::Disconnected` (the run's answer is to stop touching
/// the chip and wait for it to come back), everything else is `Io`.
fn bus_err(e: rustmesh_ch341::Error) -> BusError {
    match e {
        rustmesh_ch341::Error::Disconnected(msg) => BusError::Disconnected(msg),
        other => BusError::Io(other.to_string()),
    }
}

/// Hex dump helper for the `RR_SPI_TRACE` lab mode (byte-diff vs openhop).
fn hexs(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02X}"))
        .collect::<Vec<String>>()
        .concat()
}

/// CH341 GPIO numbers (MeshToad wiring).
#[derive(Debug, Clone, Copy)]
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

/// Which USB adapter to claim. With one radio on the host every field can
/// stay `None`; with two, `port` is the one that survives a replug (bus and
/// address are assigned at enumeration time and move).
#[derive(Debug, Clone, Default)]
pub struct UsbMatch {
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub bus: Option<u8>,
    pub address: Option<u8>,
    /// Physical topology, e.g. `"3-2.4"`; a bare `"2.4"` matches any bus.
    pub port: Option<String>,
    pub serial: Option<String>,
}

/// Which transport drives the SX1262. Chosen by `[radio] backend` (daemon)
/// or `--spi`/`--usb` (CLI); `Ch341` is the only one proven on hardware.
#[derive(Debug, Clone)]
pub enum Backend {
    /// CH341 USB→SPI bridge (MeshToad). The default, and the only backend
    /// ever run on hardware here.
    Ch341(UsbMatch),
    /// Linux spidev + gpio-cdev (SBC header / SPI hat). UNTESTED on hardware.
    Spi(rustmesh_spidev::SpiConfig),
    /// A simulated SX1262 on a shared in-process air medium (`rustmesh-sim`). Lab
    /// harness for the multi-radio fabric: never auto-selected, never a
    /// substitute for a board that failed to open, and loud about it in the log.
    Sim(rustmesh_sim::SimConfig),
}

impl Default for Backend {
    fn default() -> Self {
        Backend::Ch341(UsbMatch::default())
    }
}

impl Backend {
    pub fn name(&self) -> &'static str {
        match self {
            Backend::Ch341(_) => "ch341",
            Backend::Spi(_) => "spidev",
            Backend::Sim(_) => "sim",
        }
    }
}

/// Parses a one-shot device selector (the CLI's `--usb`, the daemon's
/// `--usb` override) into our config-side match spec. The grammar itself
/// lives with the transport, in [`rustmesh_ch341::Selector::parse`].
pub fn parse_usb_selector(spec: &str) -> Result<UsbMatch> {
    let s = Selector::parse(spec)?;
    Ok(UsbMatch {
        vid: Some(s.vid()),
        pid: Some(s.pid()),
        bus: s.bus,
        address: s.address,
        port: s.port,
        serial: s.serial,
    })
}

/// Our config-side match spec, from a transport selector (the reverse of
/// [`selector_of`]) — the listing's probe path builds one per adapter.
pub fn usb_match_of(s: &Selector) -> UsbMatch {
    UsbMatch {
        vid: s.vid,
        pid: s.pid,
        bus: s.bus,
        address: s.address,
        port: s.port.clone(),
        serial: s.serial.clone(),
    }
}

/// rustmesh-ch341's adapter selector, from our config-side match spec.
pub fn selector_of(m: &UsbMatch) -> Selector {
    Selector {
        vid: m.vid,
        pid: m.pid,
        bus: m.bus,
        address: m.address,
        port: m.port.clone(),
        serial: m.serial.clone(),
        any_ids: false,
    }
}

/// Every CH341 adapter this host can see (bus, address, port path, strings).
/// With two radios on the bench, this is how you learn which is which. Use
/// [`discover`] to widen or change the id filter.
pub fn list_adapters() -> Result<Vec<rustmesh_ch341::DeviceInfo>> {
    discover(&DeviceQuery::default())
}

/// The radio handle every caller passes around: the bus is boxed because the
/// backend is a runtime (config) choice.
pub type Radio = Sx1262<Box<dyn LoraBus>>;

#[derive(Debug, Clone)]
pub struct SlotSpec {
    pub freq_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    pub cr: u8,
    pub preamble: u16,
    /// LoRa sync-word register value written to 0x0740 (two bytes).
    /// Meshtastic = 0x24B4 (sync byte 0x2B); MeshCore = 0x1424
    /// (stock MeshCore/RadioLib private sync byte 0x12).
    pub sync_word: u16,
    /// LDRO policy: None = auto (symbol ≥16 ms), matching RadioLib's
    /// default `ldroAuto = true`. MeshCore at SF11/62.5k is therefore
    /// LDRO-**on** (32.8 ms symbols); confirmed by on-air receipt.
    pub ldro: Option<bool>,
}

impl Default for SlotSpec {
    /// US LongFast (AGENTS.md §Verified facts 9).
    fn default() -> Self {
        Self {
            freq_hz: 906_875_000,
            bw_khz: 250,
            sf: 11,
            cr: 5,
            preamble: 16,
            // Meshtastic firmware sync byte 0x2B -> register 0x24B4.
            sync_word: 0x24B4,
            ldro: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RadioSpec {
    pub backend: Backend,
    pub pins: Pins,
    pub tx_power_dbm: u8,
    /// SetModulationParams SF byte offset. Keep 0 (§1.3-13 retracted).
    pub sf_bias: i8,
    pub slot: SlotSpec,
}

pub fn lora_params(spec: &RadioSpec) -> LoRaParams {
    LoRaParams {
        freq_hz: spec.slot.freq_hz,
        bw_khz: spec.slot.bw_khz,
        sf: spec.slot.sf,
        cr: spec.slot.cr,
        preamble: spec.slot.preamble,
        payload_len: 0xFF,
        crc: true,
        invert_iq: false,
        sync_word: spec.slot.sync_word,
        ldro_override: spec.slot.ldro,
    }
}

/// Effective LDRO for a slot: explicit override, else RadioLib's auto rule
/// (symbols ≥ 16 ms, i.e. SF11/62.5k ⇒ on, SF11/250k ⇒ off).
pub fn ldro_of(spec: &RadioSpec) -> bool {
    spec.slot.ldro.unwrap_or({
        let sym_us = (1_000_000u64 << spec.slot.sf) / (spec.slot.bw_khz as u64 * 1000);
        sym_us >= 16_000
    })
}

pub fn airtime_of(spec: &RadioSpec, frame_len: usize) -> Duration {
    let ms = airtime_ms(
        frame_len,
        &AirtimeParams {
            sf: spec.slot.sf,
            bw_khz: spec.slot.bw_khz,
            cr: spec.slot.cr,
            preamble: spec.slot.preamble,
            crc: true,
            ldro: ldro_of(spec),
            explicit_header: true,
        },
    );
    Duration::from_secs_f64(ms / 1000.0)
}

/// One-line description of the airframe settings, for TX/RX banners.
pub fn slot_line(spec: &RadioSpec) -> String {
    format!(
        "{} MHz SF{}/{}k CR{} pre{} sync={:#05X} ldro={}",
        spec.slot.freq_hz,
        spec.slot.sf,
        spec.slot.bw_khz,
        spec.slot.cr,
        spec.slot.preamble,
        spec.slot.sync_word,
        if ldro_of(spec) { "on" } else { "off" },
    )
}

/// Bring-up mirroring the meshtasticd/RadioLib wire trace byte-for-byte
/// (PLAN §1.3-15). The odd `raw_cmd` entries are RadioLib/clone commands
/// with no datasheet mapping; they are kept verbatim because this exact
/// sequence is the only one proven to produce mesh-audible TX on this
/// bench. Unknown opcodes are no-ops on genuine Semtech silicon.
pub fn open_radio(spec: &RadioSpec) -> Result<Radio> {
    if spec.tx_power_dbm > 22 {
        anyhow::bail!("tx_power_dbm must be <= 22 for the HP PA");
    }
    // Pin map first: the simulated transport needs to know which pin the driver
    // will call BUSY/DIO1/NRST, and it must be the same map everything else uses.
    let pins = spec.pins;
    let mut bus: Box<dyn LoraBus> = match &spec.backend {
        Backend::Ch341(m) => {
            let dev = Ch341::open_selector(&selector_of(m)).context("opening CH341")?;
            eprintln!("[radio] ch341  {}", dev.info());
            Box::new(Ch341Bus { dev })
        }
        Backend::Spi(cfg) => {
            let bus = rustmesh_spidev::SpiBus::open(cfg.clone())?;
            eprintln!("[radio] spi    {}", bus.describe());
            eprintln!(
                "[radio] note: the spidev backend has never run on hardware here; \
                 the bring-up below is the CH341/clone-proven sequence"
            );
            Box::new(bus)
        }
        Backend::Sim(cfg) => {
            let wired = rustmesh_sim::SimConfig {
                busy_pin: pins.busy,
                irq_pin: pins.irq,
                reset_pin: pins.reset,
                ..cfg.clone()
            };
            let bus = rustmesh_sim::open(wired).map_err(|e| anyhow::anyhow!("sim radio: {e}"))?;
            // Loud, because a daemon that silently ran on a simulated radio
            // would look healthy while transmitting nothing at all.
            eprintln!("[radio] {}", bus.describe());
            Box::new(bus)
        }
    };
    // RXEN (FEM RX-enable): output, LOW through bring-up and TX; HIGH is
    // only asserted by enter_rx (§1.3-15).
    bus.gpio_dir(pins.rxen, true)
        .and_then(|()| bus.gpio_write(pins.rxen, false))
        .map_err(|e| keep(e, "rxen"))?;
    let mut radio: Radio =
        Sx1262::new(bus, pins.cs, pins.reset, pins.busy).map_err(|e| keep(e, "radio init"))?;
    radio.sf_bias = std::env::var("RR_SF_BIAS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(spec.sf_bias);
    radio.reset().context("reset")?;
    radio.standby_rc().context("standby")?;
    radio.raw_cmd(0x00, &[]).ok(); // trace line 6: bare 0x00 byte, verbatim
    radio.standby_rc().context("standby2")?;
    let _ = radio.read_register(0x0320, 16); // GetDeviceVersions (info)
    let _ = radio.error_status();
    radio.raw_cmd(0x07, &[0x00, 0x00]).context("0x07")?;
    // SetDio3TcxoMode verbatim RadioLib bytes; TCXO is mandatory here (§1.3-4).
    radio
        .raw_cmd(0x97, &[0x02, 0x00, 0x01, 0x40])
        .context("tcxo")?;
    std::thread::sleep(Duration::from_millis(100)); // oscillator settle
    radio.set_buffer_base(0x00, 0x00).context("buf base")?;
    radio.set_lora().context("packet type")?;
    radio.raw_cmd(0x93, &[0x20]).ok(); // clone-only (trace line 42)
    radio.raw_cmd(0x88, &[0x03, 0x16, 0x0A, 0, 0, 0, 0]).ok(); // clone-only (45)
    radio.raw_cmd(0x02, &[0x43, 0xFF]).ok(); // ClearIRQ, RadioLib mask
    radio.set_irq(0).context("irq clear")?;
    radio.raw_cmd(0x89, &[0x7F]).ok(); // Calib — never gate bring-up on it (§1.3-5)
    radio.set_regulator_dc_dc().context("regulator")?;
    let filler = |r: &mut Radio| r.raw_cmd(0x11, &[0x00, 0x00]);
    filler(&mut radio).ok(); // 0x11 spam — RadioLib emits it between ops
    radio.set_modulation_raw(9, 0x06, 1, 0).context("mod1")?;
    filler(&mut radio).ok();
    // The clone resets with sync 0x1424 and honours 0x0740 writes. MT runs
    // on 0x24B4 (Meshtastic 0x2B); a MeshCore slot must write 0x1424.
    radio.set_sync_word(spec.slot.sync_word).context("reg740")?;
    filler(&mut radio).ok();
    radio_pkt_cycle(&mut radio)?;
    radio.write_register(0x08E7, &[0x18]).context("reg8E7")?;
    radio.set_dio2_rf_switch().context("dio2")?;
    radio_pkt_cycle(&mut radio)?;
    radio.set_modulation_raw(11, 0x06, 1, 0).ok();
    filler(&mut radio).ok();
    radio.set_modulation_raw(11, 0x05, 1, 0).context("mod2")?; // LongFast
    radio.raw_cmd(0x98, &[0xE1, 0xE9]).ok(); // CalibImage 902-928 MHz (never gate)
    radio
        .set_rf_frequency(spec.slot.freq_hz)
        .context("frequency")?;
    let _ = radio.read_register(0x08D8, 2);
    radio.write_register(0x08D8, &[0xDE]).ok();
    let _ = radio.read_register(0x08E7, 2);
    radio.set_pa_hp22().context("pa")?;
    radio.write_register(0x08E7, &[0x18]).ok();
    radio.write_register(0x08E7, &[0x38]).ok();
    radio.set_dio2_rf_switch().ok();
    radio.set_rx_gain_boosted().context("rx gain")?;
    let _ = radio.read_register(0x08B5, 2);
    radio.write_register(0x08B5, &[0x05]).ok(); // RC64 errata (§1.3-8)
    let _ = radio.read_register(0x08B5, 2);
    filler(&mut radio).ok();
    radio_pkt_cycle(&mut radio)?;
    radio.standby_rc().ok();
    radio.standby_rc().ok();
    radio
        .set_lora_params(&lora_params(spec))
        .context("modem params")?;
    Ok(radio)
}

/// The 0x0736 read/write + SetPacketParams(255) cycle RadioLib repeats
/// several times during bring-up (§1.3-15).
fn radio_pkt_cycle(r: &mut Radio) -> Result<()> {
    r.raw_cmd(0x11, &[0x00, 0x00]).ok();
    let _ = r.read_register(0x0736, 2);
    r.write_register(0x0736, &[0x0D]).ok();
    r.raw_cmd(0x8C, &[0x00, 0x10, 0x00, 0xFF, 0x01, 0x00]).ok(); // preamble 16, explicit, len 255, CRC on, IQ normal
    Ok(())
}

/// Wrap a transport error **keeping its source**: `anyhow!("{e}")` flattens
/// the error into a string and the chain a caller walks to ask "was the
/// adapter unplugged?" (AGENTS fact 48) no longer contains it. `.context()`
/// renders the same message and keeps the cause.
fn keep<E: std::error::Error + Send + Sync + 'static>(e: E, msg: &'static str) -> anyhow::Error {
    anyhow::Error::new(e).context(msg)
}

/// Enter RX with the FEM switched to the RX port (RXEN high).
pub fn enter_rx(radio: &mut Radio, rxen: Pin, timeout_ms: u32) -> Result<()> {
    radio
        .bus()
        .gpio_write(rxen, true)
        .map_err(|e| keep(e, "rxen rx"))?;
    radio.set_rx(timeout_ms).map_err(|e| keep(e, "set rx"))
}

/// What a transmit actually did at the chip, as far as this clone lets us see.
///
/// `status_before` is GetStatus sampled immediately before SetTx — reliable,
/// because the chip is still in standby there. `irq_after` is the IRQ word read
/// after the burst window closed: a real burst latches TxDone (0x0001) even on
/// this clone, so `irq_after` = 0x0000 against a register we cleared just before
/// SetTx is the fingerprint of a transmit that never happened.
#[derive(Clone, Copy)]
pub struct TxReport {
    pub status_before: u8,
    pub irq_after: u16,
}

/// One LoRa frame's byte ceiling. Firmware caps a whole frame at
/// `MAX_LORA_PAYLOAD_LEN` 255 (`fw:src/mesh/RadioInterface.h:21`, enforced at
/// `fw:src/mesh/Router.cpp:1305` and re-clamped at the radio in
/// `fw:src/mesh/RadioInterface.cpp:1598`), and MeshCore's `MAX_TRANS_UNIT` is
/// the same 255 (`mc:src/MeshCore.h:23`). The SX1262 length byte is a `u8`: a
/// longer frame wrapped mod 256 and put a truncated lie on air — a frame whose
/// header describes a different packet, with the duty budget charged for the
/// wrong airtime. `tx_frame` refuses it instead, before touching the radio.
pub const MAX_FRAME_LEN: usize = 255;

pub fn tx_frame(
    radio: &mut Radio,
    irq_pin: Pin,
    rxen_pin: Pin,
    frame: &[u8],
    airtime: Duration,
) -> Result<TxReport> {
    // The ceiling first, before any command reaches the chip: a frame over 255
    // bytes must never become a wrapped `set_payload_len` (see the constant).
    if frame.len() > MAX_FRAME_LEN {
        anyhow::bail!(
            "frame of {} bytes exceeds the {}-byte LoRa ceiling (MAX_LORA_PAYLOAD_LEN)",
            frame.len(),
            MAX_FRAME_LEN
        );
    }
    // Leave RX first, every time, before touching any TX setting. SetTx is only
    // valid from STBY_RC/STBY_XOSC (§1.3: mode bits), and this clone reports no
    // TxDone to tell us the burst never happened (§1.3-16) — a caller that was
    // sitting in RX would get `Ok(())` for a frame that never left the chip.
    // RadioLib does the same (`setMode(RF_MODE_STANDBY)` before configuring TX).
    radio.standby_rc().map_err(|e| keep(e, "tx standby"))?;
    // TX burst, byte-exact vs the meshtasticd wire trace (§1.3-15).
    radio
        .raw_cmd(0x08, &[0x02, 0x01, 0x00, 0x01, 0, 0, 0, 0]) // SetIRQ: TxDone|Timeout
        .map_err(|e| keep(e, "set irq"))?;
    radio
        .set_buffer_base(0x00, 0x00)
        .map_err(|e| keep(e, "set buffer base"))?;
    radio
        .set_payload_len(frame.len() as u8)
        .map_err(|e| keep(e, "pkt len"))?;
    radio
        .write_buffer(0x00, frame)
        .map_err(|e| keep(e, "write buffer"))?;
    radio
        .raw_cmd(0x02, &[0x43, 0xFF]) // ClearIRQ, RadioLib mask
        .map_err(|e| keep(e, "clear irq"))?;
    let _ = radio.read_register(0x0889, 2); // PA ramp read (RadioLib)
    let _ = radio.get_status();
    radio.raw_cmd(0x11, &[0x00, 0x00]).ok();
    radio.write_register(0x0889, &[0x04]).ok(); // PA ramp write
                                                // RXEN (GPIO1) is the FEM RX-enable: RadioLib drives it LOW for the TX
                                                // burst, high again in RX idle (§1.3-15) — the FEM otherwise feeds the
                                                // PA into the RX port.
    radio
        .bus()
        .gpio_write(rxen_pin, false)
        .map_err(|e| keep(e, "rxen tx"))?;
    let guard_ms = (airtime.as_millis() as u32) + 500;
    // One last look before SetTx: if the chip is not in standby here, SetTx is
    // about to be refused and we are about to log a frame that never flew. This
    // read is reliable — the chip is still in standby (reads in TX are not).
    let status_before = radio.get_status().map_err(|e| keep(e, "tx status"))?;
    radio.set_tx_md().map_err(|e| keep(e, "set tx"))?;
    // Poll DIO1 over USB while in TX mode (SPI reads are invalid there).
    let deadline = Instant::now() + Duration::from_millis(guard_ms as u64 + 200);
    while Instant::now() < deadline {
        if radio.bus().gpio_read(irq_pin).unwrap_or(false) {
            // DIO1 pulsed: burst finished early (short packet or clone
            // variant that does fire TxDone).
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    radio
        .bus()
        .gpio_write(rxen_pin, true)
        .map_err(|e| keep(e, "rxen rx"))?;
    radio.standby_rc().map_err(|e| keep(e, "standby"))?;
    let irq = radio.irq_status().map_err(|e| keep(e, "get irq"))?;
    radio.clear_irq(IRQ_ALL).ok();
    // Restore RX expectation (RadioLib re-arms max length for RX).
    radio.set_payload_len(0xFF).ok();
    // This clone does not latch TxDone after a full TX burst and reports
    // benign clock/rc error bits post-PA (0xA200 observed while the packet
    // was heard by three gateways, §1.3-16); meshtasticd likewise relies on
    // the deterministic airtime guard. Completion = guard elapsed (or DIO1
    // pulse), never the IRQ register — but the IRQ word is still the only
    // receipt the chip offers, so report it instead of discarding it: the
    // caller can tell "burst happened" (TxDone set) from "chip never left
    // standby" (0x0000), which a bare `Ok(())` hid.
    Ok(TxReport {
        status_before,
        irq_after: irq,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustmesh_sx1262::{rssi_inst_plausible, IRQ_ALL, IRQ_RX_DONE};
    use std::time::{Duration, Instant};

    /// A simulated board on medium `m`, on a short-airtime LoRa slot so the
    /// suite does not pay real airtime for a plumbing test.
    fn sim_spec(m: &str, node: usize) -> RadioSpec {
        RadioSpec {
            backend: Backend::Sim(rustmesh_sim::SimConfig {
                medium: m.into(),
                node,
                speed: 50.0,
                ..Default::default()
            }),
            slot: SlotSpec {
                freq_hz: 906_875_000,
                bw_khz: 500,
                sf: 7,
                cr: 5,
                preamble: 8,
                sync_word: 0x24B4,
                ldro: Some(false),
            },
            ..Default::default()
        }
    }

    #[test]
    fn the_proven_bring_up_leaves_the_chip_on_the_requested_air() {
        // The whole `open_radio` sequence — the one proven on the bench, raw
        // clone commands included — has to leave a chip tuned to the slot. If a
        // bring-up step ever clobbered the sync word or the SF, this is where it
        // shows up, and the sim honours register 0x0740 exactly as the clone does.
        let spec = sim_spec("bringup", 0);
        let _radio = open_radio(&spec).expect("bring-up on a sim board");
        let air = rustmesh_sim::medium("bringup");
        let got = air.airframe(0).expect("node 0 exists");
        assert_eq!(
            (got.freq_hz, got.sf, got.bw_khz, got.cr, got.ldro),
            (906_875_000, 7, 500, 5, false)
        );
        assert_eq!(got.sync_word, 0x24B4, "Meshtastic sync survives bring-up");
        assert!(!got.invert_iq);
    }

    /// The air refuses a `SetTx` issued from RX, and our own driver cannot notice:
    /// `tx_frame` judges completion by the airtime guard, because this clone never
    /// latches TxDone (§1.3-16). So a transmit path that forgot to leave RX first
    /// logs success for a frame that never went out — which is how a relayed
    /// MeshCore copy came to be heard by nobody, anywhere, while our own frames
    /// from the same radio were repeated by both repeaters (AGENTS fact 32).
    #[test]
    fn a_transmit_from_the_rx_dwell_reaches_the_air_because_tx_frame_leaves_rx() {
        let spec = sim_spec("tx-from-rx", 0);
        let mut radio = open_radio(&spec).expect("sim board");
        let pins = Pins::default();
        enter_rx(&mut radio, pins.rxen, u32::MAX)
            .expect("the board enters RX, as it does every dwell");
        let air = rustmesh_sim::medium("tx-from-rx");
        assert!(air.is_rx(0), "the board should be dwelling in RX");

        let frame: Vec<u8> = (0..38u8).collect();
        tx_frame(
            &mut radio,
            pins.irq,
            pins.rxen,
            &frame,
            airtime_of(&spec, frame.len()),
        )
        .expect("tx_frame between dwells");
        assert_eq!(
            air.aired(0),
            vec![frame],
            "a transmit issued from the RX dwell put nothing on the air"
        );
    }

    /// The 255-byte frame ceiling (audit gap 1, docs/protocol-adherence.md):
    /// `frame.len() as u8` wrapped a longer frame's length byte mod 256 and put
    /// a truncated lie on air — a header describing a different packet, with
    /// the duty budget charged for the wrong airtime. Firmware caps the whole
    /// frame at `MAX_LORA_PAYLOAD_LEN` 255 (`fw:src/mesh/RadioInterface.h:21`);
    /// the guard must fire before any command reaches the chip.
    #[test]
    fn tx_frame_refuses_a_frame_over_the_255_byte_ceiling() {
        let spec = sim_spec("ceiling", 0);
        let mut radio = open_radio(&spec).expect("sim board");
        let pins = Pins::default();
        let air = rustmesh_sim::medium("ceiling");

        let frame = vec![0xABu8; 256];
        let msg = match tx_frame(
            &mut radio,
            pins.irq,
            pins.rxen,
            &frame,
            airtime_of(&spec, frame.len()),
        ) {
            Ok(_) => panic!("a 256-byte frame must be refused, not wrapped"),
            Err(e) => e.to_string(),
        };
        assert!(
            msg.contains("256"),
            "the error names the frame length: {msg}"
        );
        assert!(msg.contains("255"), "the error names the ceiling: {msg}");
        assert!(
            air.aired(0).is_empty(),
            "the refused frame must never reach the chip: {} frame(s) aired",
            air.aired(0).len()
        );
    }

    /// The guard is a ceiling, not a ban: 255 bytes — firmware's
    /// `MAX_LORA_PAYLOAD_LEN` — still flies, byte-exact. The sim's length byte
    /// is a `u8` because the wire format is a `u8`, so the chip can never be
    /// told more than 255; the driver's cast was the only wrap, and this is the
    /// frame that must survive it intact.
    #[test]
    fn tx_frame_passes_exactly_at_the_255_byte_ceiling() {
        let spec = sim_spec("ceiling-pass", 0);
        let mut radio = open_radio(&spec).expect("sim board");
        let pins = Pins::default();
        let air = rustmesh_sim::medium("ceiling-pass");

        let frame: Vec<u8> = (0..255u32).map(|i| i as u8).collect();
        assert_eq!(frame.len(), MAX_FRAME_LEN);
        tx_frame(
            &mut radio,
            pins.irq,
            pins.rxen,
            &frame,
            airtime_of(&spec, frame.len()),
        )
        .expect("255 bytes is the ceiling, not over it");
        assert_eq!(air.aired(0), vec![frame]);
    }

    /// The `GetRssiInst` round trip: the driver's decode against the model's
    /// encoding, and the three cases the scan loop has to tell apart.
    ///
    /// This is the only place the *opcode* is exercised end to end without the
    /// bench: `rspike --noise` measures whether the real clone answers `0x15`,
    /// and until someone runs it the answer is an inference. What this test does
    /// pin down is that the inference is *handled* — that a plausible floor
    /// survives framing, that a chip outside RX yields no sample rather than a
    /// floor of 0 dBm, and that an absent opcode degrades to "no floor" instead
    /// of to a number a chart would draw.
    #[test]
    fn the_noise_floor_read_measures_the_idle_air_and_never_invents_one() {
        let spec = sim_spec("floor", 0);
        let mut radio = open_radio(&spec).expect("sim board");
        let pins = Pins::default();
        let air = rustmesh_sim::medium("floor");

        // 1. In RX, idle: the floor, and the driver's `-raw/2` decode of it.
        enter_rx(&mut radio, pins.rxen, u32::MAX).expect("enter rx");
        let first = radio.get_rssi_inst().expect("GetRssiInst in RX");
        assert!(
            rssi_inst_plausible(first),
            "the idle air must read plausibly: {first} dBm"
        );
        assert!(
            (first - i16::from(rustmesh_sim::NOISE_FLOOR_DBM)).abs() <= 2,
            "the model wobbles ±2 dB around its floor: {first} vs {}",
            rustmesh_sim::NOISE_FLOOR_DBM
        );

        // 2. Outside RX: the register is meaningless, and the sim says so by
        // answering 0 dBm. The gate, not the caller's mood, is what keeps that
        // out of a floor column.
        radio.standby_rc().expect("standby");
        let away = radio.get_rssi_inst().expect("GetRssiInst in standby");
        assert!(
            !rssi_inst_plausible(away),
            "a read outside RX must be rejected, not averaged in: {away} dBm"
        );

        // 3. The floor moves with the air, so a per-slot number is possible.
        enter_rx(&mut radio, pins.rxen, u32::MAX).expect("enter rx again");
        assert!(air.set_noise_floor(0, -112), "node 0 exists");
        let moved = radio.get_rssi_inst().expect("GetRssiInst after the move");
        assert!(
            (moved - -112i16).abs() <= 2,
            "the read tracks the air it is sitting on: {moved} dBm"
        );

        // 4. The opcode absent (fact 7's shape): every read answers zero bytes,
        // and the caller's only correct action is to report no floor.
        assert!(air.set_rssi_inst_absent(0, true), "node 0 exists");
        let absent = radio.get_rssi_inst().expect("framing still succeeds");
        assert!(
            !rssi_inst_plausible(absent),
            "an unimplemented opcode answers 0 dBm, which is not a level: {absent}"
        );
    }

    /// The gate itself, at its edges. A band with no stated edges is how a floor
    /// of 0 dBm or a stuck-high MISO (−127) ends up on a chart.
    #[test]
    fn the_noise_floor_plausibility_band_rejects_the_two_obvious_artifacts() {
        assert!(rssi_inst_plausible(-125));
        assert!(rssi_inst_plausible(-20));
        assert!(rssi_inst_plausible(-95));
        // 0 dBm: an unimplemented opcode, or a chip that was not in RX.
        assert!(!rssi_inst_plausible(0));
        assert!(!rssi_inst_plausible(3));
        // −127: MISO stuck high reads as the most negative value the encoding has.
        assert!(!rssi_inst_plausible(-127));
        assert!(!rssi_inst_plausible(-128));
        assert!(!rssi_inst_plausible(-126));
        // Anything above the receiver's own ceiling is not a floor.
        assert!(!rssi_inst_plausible(-19));
        assert!(!rssi_inst_plausible(-1000));
    }

    #[test]
    fn a_frame_sent_by_tx_frame_arrives_at_the_other_board() {
        // The board layer both sides of the fabric use: `tx_frame` (with its
        // DIO1 guard) on one board, `enter_rx` + the RX-Done-gated read on the
        // other. This is the shape of the check the second physical board would
        // give us, minus the second physical board.
        let spec = sim_spec("pairing", 0);
        let mut a = open_radio(&spec).expect("radio a");
        let mut b = open_radio(&sim_spec("pairing", 1)).expect("radio b");
        let pins = Pins::default();
        enter_rx(&mut b, pins.rxen, u32::MAX).expect("b enters rx");
        let air = rustmesh_sim::medium("pairing");
        assert!(air.is_rx(1), "b should be dwelling in RX");

        let frame: Vec<u8> = (0..24u8).collect();
        tx_frame(
            &mut a,
            pins.irq,
            pins.rxen,
            &frame,
            airtime_of(&spec, frame.len()),
        )
        .expect("tx_frame on a sim board");
        assert_eq!(air.aired(0), vec![frame.clone()]);

        let deadline = Instant::now() + Duration::from_millis(2_000);
        let mut irq = 0;
        while Instant::now() < deadline {
            irq = b.irq_status().expect("irq");
            if irq & IRQ_RX_DONE != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(irq & IRQ_RX_DONE != 0, "b never heard it (irq {irq:#06x})");
        b.standby_rc().ok();
        b.clear_irq(IRQ_ALL).ok();
        let (len, ptr) = b.rx_buffer_status().expect("buffer status");
        assert_eq!(len as usize, frame.len());
        assert_eq!(
            b.read_buffer(ptr, len as usize).expect("read").len(),
            len as usize
        );
        assert_eq!(air.received(1), vec![frame]);
        let (rssi, snr4, _) = b.packet_status().expect("packet status");
        assert!(
            rssi < 0 && snr4 > 0,
            "plausible metrics: {rssi} dBm, {snr4}/4 dB"
        );
    }

    /// The same exchange with the parameters a **config file** produces — SF7 with
    /// `ldro` left auto and the preamble a Meshtastic slot derives (16, not the 8
    /// the plumbing tests use). A live `[[radios]]` run of `examples/config.sim-fabric.toml`
    /// reported `rx=0` on the second board, which this shape either reproduces or
    /// rules out.
    #[test]
    fn a_derived_slot_pair_exchanges_a_frame() {
        let spec = |node: usize| RadioSpec {
            backend: Backend::Sim(rustmesh_sim::SimConfig {
                medium: "derived".into(),
                node,
                speed: 20.0,
                ..Default::default()
            }),
            slot: SlotSpec {
                freq_hz: 906_875_000,
                bw_khz: 500,
                sf: 7,
                cr: 5,
                preamble: 16,
                sync_word: 0x24B4,
                ldro: None,
            },
            ..Default::default()
        };
        let mut a = open_radio(&spec(0)).expect("radio a");
        let mut b = open_radio(&spec(1)).expect("radio b");
        let pins = Pins::default();
        enter_rx(&mut b, pins.rxen, u32::MAX).expect("b dwells");
        let air = rustmesh_sim::medium("derived");
        assert!(air.is_rx(1));
        assert_eq!(
            air.airframe(0),
            air.airframe(1),
            "two boards on one config's slot must sit on one air"
        );

        let frame: Vec<u8> = (0..31u8).collect();
        tx_frame(
            &mut a,
            pins.irq,
            pins.rxen,
            &frame,
            airtime_of(&spec(0), frame.len()),
        )
        .expect("tx on a");
        let heard = (0..200).any(|_| {
            let irq = b.irq_status().expect("irq");
            irq & IRQ_RX_DONE != 0
        });
        assert!(
            heard,
            "b heard nothing: aired={:?} received={:?} b_in_rx={}",
            air.aired(0).len(),
            air.received(1).len(),
            air.is_rx(1)
        );
    }

    #[test]
    fn a_sim_backend_says_so_and_probes_alive() {
        let spec = sim_spec("label", 0);
        assert_eq!(spec.backend.name(), "sim");
        let r = probe_with(&spec.backend, &Pins::default()).expect("probe");
        assert!(
            r.alive,
            "the sim answers the probe the way a live chip does"
        );
        assert!(
            r.adapter.contains("SIMULATED"),
            "a simulated board must not look like hardware: {}",
            r.adapter
        );
    }
}
