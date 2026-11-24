//! MeshToad board layer: CH341->LoraBus adapter, verified bring-up
//! sequence, RX/TX entry helpers. Mirrors the meshtasticd/RadioLib wire
//! trace byte-for-byte (PLAN §1.3-15/16); do not "clean up" the raw_cmd
//! calls — this exact sequence is the only one proven mesh-audible on this
//! bench. Config-agnostic: callers hand in a [`RadioSpec`].

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rr_ch341::{Ch341, Pin, Selector};
use rr_core::airtime::{airtime_ms, AirtimeParams};
use rr_sx1262::{BusError, LoRaParams, LoraBus, Sx1262, IRQ_ALL};

pub mod probe;

pub use probe::{discover, probe, probe_adapter, probe_with, DeviceQuery, ProbeReport};
/// Re-exported so a listing (rr-cli/daemon `devices`) does not need to depend
/// on the transport crate just to print an adapter.
pub use rr_ch341::{DeviceInfo, DEFAULT_PID, DEFAULT_VID};

pub struct Ch341Bus {
    dev: Ch341,
}

impl LoraBus for Ch341Bus {
    fn delay_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }
    fn gpio_dir(&mut self, pin: Pin, output: bool) -> Result<(), BusError> {
        self.dev
            .gpio_set_dir(pin, output)
            .map_err(|e| BusError::Io(e.to_string()))
    }
    fn gpio_write(&mut self, pin: Pin, value: bool) -> Result<(), BusError> {
        self.dev
            .gpio_set(pin, value)
            .map_err(|e| BusError::Io(e.to_string()))
    }
    fn gpio_read(&mut self, pin: Pin) -> Result<bool, BusError> {
        self.dev
            .gpio_get(pin)
            .map_err(|e| BusError::Io(e.to_string()))
    }

    fn frame(&mut self, _cs: Pin, out: &[u8], read_len: usize) -> Result<Vec<u8>, BusError> {
        // CS is owned by the transport: rr-ch341::spi_frame brackets every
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
        r.map_err(|e| BusError::Io(e.to_string()))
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
    Spi(rr_spidev::SpiConfig),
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
        }
    }
}

/// Parses a one-shot device selector (the CLI's `--usb`, the daemon's
/// `--usb` override) into our config-side match spec. The grammar itself
/// lives with the transport, in [`rr_ch341::Selector::parse`].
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

/// rr-ch341's adapter selector, from our config-side match spec.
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
pub fn list_adapters() -> Result<Vec<rr_ch341::DeviceInfo>> {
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
    let mut bus: Box<dyn LoraBus> = match &spec.backend {
        Backend::Ch341(m) => {
            let dev = Ch341::open_selector(&selector_of(m)).context("opening CH341")?;
            eprintln!("[radio] ch341  {}", dev.info());
            Box::new(Ch341Bus { dev })
        }
        Backend::Spi(cfg) => {
            let bus = rr_spidev::SpiBus::open(cfg.clone())?;
            eprintln!("[radio] spi    {}", bus.describe());
            eprintln!(
                "[radio] note: the spidev backend has never run on hardware here; \
                 the bring-up below is the CH341/clone-proven sequence"
            );
            Box::new(bus)
        }
    };
    let pins = spec.pins;
    // RXEN (FEM RX-enable): output, LOW through bring-up and TX; HIGH is
    // only asserted by enter_rx (§1.3-15).
    bus.gpio_dir(pins.rxen, true)
        .and_then(|()| bus.gpio_write(pins.rxen, false))
        .map_err(|e| anyhow::anyhow!("rxen: {e}"))?;
    let mut radio: Radio = Sx1262::new(bus, pins.cs, pins.reset, pins.busy)
        .map_err(|e| anyhow::anyhow!("radio init: {e}"))?;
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

/// Enter RX with the FEM switched to the RX port (RXEN high).
pub fn enter_rx(radio: &mut Radio, rxen: Pin, timeout_ms: u32) -> Result<()> {
    radio
        .bus()
        .gpio_write(rxen, true)
        .map_err(|e| anyhow::anyhow!("rxen rx: {e}"))?;
    radio.set_rx(timeout_ms).map_err(|e| anyhow::anyhow!("{e}"))
}

pub fn tx_frame(
    radio: &mut Radio,
    irq_pin: Pin,
    rxen_pin: Pin,
    frame: &[u8],
    airtime: Duration,
) -> Result<()> {
    // TX burst, byte-exact vs the meshtasticd wire trace (§1.3-15).
    radio
        .raw_cmd(0x08, &[0x02, 0x01, 0x00, 0x01, 0, 0, 0, 0]) // SetIRQ: TxDone|Timeout
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .set_buffer_base(0x00, 0x00)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .set_payload_len(frame.len() as u8)
        .map_err(|e| anyhow::anyhow!("pkt len: {e}"))?;
    radio
        .write_buffer(0x00, frame)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    radio
        .raw_cmd(0x02, &[0x43, 0xFF]) // ClearIRQ, RadioLib mask
        .map_err(|e| anyhow::anyhow!("{e}"))?;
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
        .map_err(|e| anyhow::anyhow!("rxen tx: {e}"))?;
    let guard_ms = (airtime.as_millis() as u32) + 500;
    radio.set_tx_md().map_err(|e| anyhow::anyhow!("{e}"))?;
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
        .map_err(|e| anyhow::anyhow!("rxen rx: {e}"))?;
    radio.standby_rc().map_err(|e| anyhow::anyhow!("{e}"))?;
    let irq = radio.irq_status().map_err(|e| anyhow::anyhow!("{e}"))?;
    radio.clear_irq(IRQ_ALL).ok();
    // Restore RX expectation (RadioLib re-arms max length for RX).
    radio.set_payload_len(0xFF).ok();
    // This clone does not latch TxDone after a full TX burst and reports
    // benign clock/rc error bits post-PA (0xA200 observed while the packet
    // was heard by three gateways, §1.3-16); meshtasticd likewise relies on
    // the deterministic airtime guard. Completion = guard elapsed (or DIO1
    // pulse), never the IRQ register.
    let _ = irq;
    Ok(())
}
