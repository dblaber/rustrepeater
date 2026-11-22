//! SX126x LoRa transceiver driver, transport-agnostic.
//!
//! The radio talks to a [`LoraBus`]: SPI with out-of-band chip select held
//! across a whole frame, plus GPIO access for RESET/BUSY (and optionally an
//! IRQ line, which this driver never needs because BUSY polling and IRQ-status
//! register reads are sufficient).

use thiserror::Error;

pub type Pin = u8;

#[derive(Debug, Error)]
pub enum BusError {
    #[error("bus io: {0}")]
    Io(String),
    #[error("bus timeout")]
    Timeout,
}

/// SPI + GPIO access to the radio, with CS asserted for the duration of a
/// frame. Implementations may split a frame across multiple USB/transport
/// transactions as long as CS stays low (SX126x tolerates clock pauses).
pub trait LoraBus {
    fn delay_ms(&mut self, ms: u64);
    fn gpio_dir(&mut self, pin: Pin, output: bool) -> std::result::Result<(), BusError>;
    fn gpio_write(&mut self, pin: Pin, value: bool) -> std::result::Result<(), BusError>;
    fn gpio_read(&mut self, pin: Pin) -> std::result::Result<bool, BusError>;
    /// Drive CS low, clock `out` then `read_len` filler bytes, drive CS high.
    /// Returns MISO bytes captured during the filler phase (empty when
    /// `read_len == 0`).
    fn frame(
        &mut self,
        cs: Pin,
        out: &[u8],
        read_len: usize,
    ) -> std::result::Result<Vec<u8>, BusError>;
}

impl<B: LoraBus + ?Sized> LoraBus for &mut B {
    fn delay_ms(&mut self, ms: u64) {
        (**self).delay_ms(ms)
    }
    fn gpio_dir(&mut self, pin: Pin, output: bool) -> std::result::Result<(), BusError> {
        (**self).gpio_dir(pin, output)
    }
    fn gpio_write(&mut self, pin: Pin, value: bool) -> std::result::Result<(), BusError> {
        (**self).gpio_write(pin, value)
    }
    fn gpio_read(&mut self, pin: Pin) -> std::result::Result<bool, BusError> {
        (**self).gpio_read(pin)
    }
    fn frame(
        &mut self,
        cs: Pin,
        out: &[u8],
        read_len: usize,
    ) -> std::result::Result<Vec<u8>, BusError> {
        (**self).frame(cs, out, read_len)
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Bus(#[from] BusError),
    #[error("radio stayed BUSY for too long (state may be stuck)")]
    BusyTimeout,
    #[error("invalid argument: {0}")]
    BadArg(&'static str),
}

pub type Result<T> = std::result::Result<T, Error>;

// Operation codes (SX126x datasheet, table of opcodes).
pub const OP_WRITE_REGISTER: u8 = 0x0D;
pub const OP_WRITE_BUFFER: u8 = 0x0E;
pub const OP_READ_REGISTER: u8 = 0x1D;
pub const OP_READ_BUFFER: u8 = 0x1E;
pub const OP_SET_RF_FREQUENCY: u8 = 0x86;
pub const OP_SET_STANDBY: u8 = 0x80;
pub const OP_SET_TX: u8 = 0x83;
pub const OP_SET_RX: u8 = 0x82;
pub const OP_SET_SLEEP: u8 = 0x84;
pub const OP_SET_PA_CONFIG: u8 = 0x95;
pub const OP_SET_RX_DUTY_CYCLE: u8 = 0x94;
pub const OP_SET_CAD_PARAMS: u8 = 0x91;
pub const OP_SET_PACKET_TYPE: u8 = 0x8A;
pub const OP_SET_MODULATION: u8 = 0x8B;
pub const OP_SET_PACKET_PARAMS: u8 = 0x8C;
pub const OP_SET_REGULATOR_MODE: u8 = 0x96;
pub const OP_SET_BUFFER_BASE_ADDR: u8 = 0x8F;
pub const OP_SET_TX_PARAMS: u8 = 0x8E;
pub const OP_SET_CALIB_IMAGE: u8 = 0x98;
pub const OP_SET_CALIB: u8 = 0x89;
pub const OP_SET_DIO_IRQ_PARAMS: u8 = 0x08;
pub const OP_SET_DIO2_AS_RF_SWITCH: u8 = 0x9D;
pub const OP_SET_DIO3_TCXO: u8 = 0x97;
pub const OP_GET_IRQ_STATUS: u8 = 0x12;
pub const OP_CLEAR_IRQ_STATUS: u8 = 0x02;
pub const OP_GET_PACKET_STATUS: u8 = 0x13;
pub const OP_GET_PACKET_STATUS2: u8 = 0x14;
pub const OP_GET_RX_BUFFER_STATUS: u8 = 0x10;
pub const OP_GET_ERROR_STATUS: u8 = 0x17;
pub const OP_GET_STATUS: u8 = 0xC0;
pub const OP_GET_VERSION: u8 = 0x01;

// IRQ status bits.
// SX1262 datasheet IRQ bit map (matches MeshCore/RadioLib).
pub const IRQ_TX_DONE: u16 = 1 << 0;
pub const IRQ_RX_DONE: u16 = 1 << 1;
pub const IRQ_PREAMBLE_DETECT: u16 = 1 << 2;
pub const IRQ_SYNC_WORD_VALID: u16 = 1 << 3;
pub const IRQ_HEADER_VALID: u16 = 1 << 4;
pub const IRQ_HEADER_ERROR: u16 = 1 << 5;
pub const IRQ_CRC_ERROR: u16 = 1 << 6;
pub const IRQ_CAD_DONE: u16 = 1 << 7;
pub const IRQ_CAD_DETECTED: u16 = 1 << 8;
pub const IRQ_TIMEOUT: u16 = 1 << 9;
/// Clear mask, meshtasticd-exact `[0x43, 0xFF]` — this clone only
/// releases its latch when bit 14 is written too (§1.3-16).
pub const IRQ_ALL: u16 = 0x43FF;

pub const CALIB_ALL: u8 = 0xFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketType {
    Gfsk,
    LoRa,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderType {
    Explicit,
    Inherited,
}

#[derive(Debug, Clone, Copy)]
pub struct LoRaParams {
    pub freq_hz: u32,
    pub bw_khz: u32,
    pub sf: u8,
    /// Denominator of the coding rate 4/N, i.e. 5..8 for 4/5..4/8.
    pub cr: u8,
    pub preamble: u16,
    pub payload_len: u8,
    pub crc: bool,
    pub invert_iq: bool,
    /// LoRa sync word; Meshtastic public network = 0x344, private = 0x142.
    pub sync_word: u16,
}

impl LoRaParams {
    /// LoRa symbol time in microseconds.
    pub fn symbol_us(&self) -> u64 {
        (1_000_000u64 << self.sf) / (self.bw_khz as u64 * 1000)
    }

    /// LDRO: long data rate optimization, required when symbols are >= 16 ms.
    pub fn ldro_auto(&self) -> bool {
        // symbol time us = 1e6 * 2^sf / (bw_hz)
        let bw_hz = self.bw_khz * 1000;
        let sym_us = (1_000_000u64 << self.sf) / bw_hz as u64;
        sym_us >= 16_000
    }
}

fn bw_byte(bw_khz: u32) -> Result<u8> {
    Ok(match bw_khz {
        7 => 0x00,
        10 => 0x08,
        15 => 0x01,
        20 => 0x09,
        31 => 0x02,
        41 => 0x0A,
        62 => 0x03,
        125 => 0x04,
        250 => 0x05,
        500 => 0x06,
        _ => return Err(Error::BadArg("bandwidth not a valid SX126x value")),
    })
}

#[derive(Debug)]
pub struct Sx1262<B: LoraBus> {
    bus: B,
    pub cs: Pin,
    pub reset: Pin,
    pub busy: Pin,
    /// Added to `LoRaParams::sf` before writing SetModulationParams.
    /// Keep 0 — the "runs one SF low" theory was disproven against the
    /// meshtasticd wire trace (§1.3-13 retracted, §1.3-15).
    pub sf_bias: i8,
    /// Last params passed to [`Self::set_lora_params`], so per-frame
    /// payload-length updates can re-issue SetPacketParams (TX requires
    /// the length — RadioLib rewrites it before every WriteBuf).
    params: Option<LoRaParams>,
}

impl<B: LoraBus> Sx1262<B> {
    pub fn new(bus: B, cs: Pin, reset: Pin, busy: Pin) -> Result<Self> {
        let mut r = Self {
            bus,
            cs,
            reset,
            busy,
            sf_bias: 0,
            params: None,
        };
        r.bus.gpio_dir(r.cs, true).map_err(Error::Bus)?;
        r.bus.gpio_dir(r.reset, true).map_err(Error::Bus)?;
        r.bus.gpio_dir(r.busy, false).map_err(Error::Bus)?;
        r.bus.gpio_write(r.cs, true).map_err(Error::Bus)?;
        r.bus.gpio_write(r.reset, true).map_err(Error::Bus)?;
        Ok(r)
    }

    pub fn bus(&mut self) -> &mut B {
        &mut self.bus
    }

    /// Exposes raw opcodes for the commands RadioLib emits that the clean
    /// driver API does not model (clone-only set, PLAN §1.3-15).
    pub fn raw_cmd(&mut self, opcode: u8, args: &[u8]) -> Result<()> {
        self.cmd(opcode, args)
    }

    /// TX one-shot exactly as RadioLib sends it: timeout field 0x000000
    /// (§1.3-15); completion is detected via DIO1, as everywhere else.
    pub fn set_tx_md(&mut self) -> Result<()> {
        self.cmd(OP_SET_TX, &[0x00, 0x00, 0x00])
    }

    fn cmd(&mut self, opcode: u8, args: &[u8]) -> Result<()> {
        self.wait_busy()?;
        let mut buf = Vec::with_capacity(1 + args.len());
        buf.push(opcode);
        buf.extend_from_slice(args);
        self.bus.frame(self.cs, &buf, 0).map_err(Error::Bus)?;
        Ok(())
    }

    fn cmd_read(&mut self, opcode: u8, addr: &[u8], len: usize) -> Result<Vec<u8>> {
        self.wait_busy()?;
        let mut buf = Vec::with_capacity(1 + addr.len());
        buf.push(opcode);
        buf.extend_from_slice(addr);
        let data = self.bus.frame(self.cs, &buf, len).map_err(Error::Bus)?;
        Ok(data)
    }

    /// Poll the BUSY pin until LOW (or timeout). All commands call this first.
    pub fn wait_busy(&mut self) -> Result<()> {
        self.wait_busy_timeout(100)
    }

    pub fn wait_busy_timeout(&mut self, max_ms: u64) -> Result<()> {
        let mut waited: u64 = 0;
        while self.bus.gpio_read(self.busy).map_err(Error::Bus)? {
            if waited >= max_ms {
                return Err(Error::BusyTimeout);
            }
            self.bus.delay_ms(1);
            waited += 1;
        }
        Ok(())
    }

    /// Hardware reset pulse; afterwards waits for the radio to leave BUSY
    /// (cold-start calibration can take ~3.5 ms).
    pub fn reset(&mut self) -> Result<()> {
        self.bus.gpio_write(self.reset, false)?;
        self.bus.delay_ms(2);
        self.bus.gpio_write(self.reset, true)?;
        self.bus.delay_ms(1);
        self.wait_busy_timeout(250)?;
        // The very first SPI read after GPIO-only traffic can return one
        // undriven byte on some USB bridges; consume a throwaway transaction.
        let _ = self.cmd_read(OP_GET_STATUS, &[], 1);
        Ok(())
    }

    /// Raw GetStatus byte (chip mode in bits 6:4, command status in 3:1).
    /// The MeshToad module does not answer GetVersion, so this is the
    /// identity/liveness check instead.
    pub fn get_status(&mut self) -> Result<u8> {
        let d = self.cmd_read(OP_GET_STATUS, &[], 1)?;
        Ok(d.first().copied().unwrap_or(0))
    }

    pub fn get_version(&mut self) -> Result<u32> {
        let d = self.cmd_read(OP_GET_VERSION, &[], 4)?;
        if d.len() != 4 {
            return Err(Error::Bus(BusError::Io("short version read".into())));
        }
        Ok(u32::from_be_bytes([d[0], d[1], d[2], d[3]]))
    }

    /// Reference-driver workaround: TX clamp config (0x08D8) |= 0x1E.
    pub fn fix_resistance_antenna(&mut self) -> Result<()> {
        let v = self.read_register(0x08D8, 1)?.first().copied().unwrap_or(0);
        self.write_register(0x08D8, &[v | 0x1E])
    }

    pub fn standby_rc(&mut self) -> Result<()> {
        self.cmd(OP_SET_STANDBY, &[0x00])
    }

    pub fn standby_xtal(&mut self) -> Result<()> {
        self.cmd(OP_SET_STANDBY, &[0x01])
    }

    pub fn calib(&mut self, mask: u8) -> Result<()> {
        self.standby_rc()?;
        self.cmd(OP_SET_CALIB, &[mask])?;
        self.wait_busy_timeout(100)
    }

    /// DIO2 controls the module's TX/RX RF switch (E22-class modules).
    pub fn set_dio2_rf_switch(&mut self) -> Result<()> {
        self.cmd(OP_SET_DIO2_AS_RF_SWITCH, &[0x01])
    }

    /// Enable DIO3 as TCXO supply (1.8 V, 5 ms ramp). The E22-900M30S
    /// module feeds its TCXO from DIO3; without this the XAP error bit is
    /// set and the RF chain never locks.
    pub fn set_dio3_tcxo(&mut self) -> Result<()> {
        self.set_dio3_tcxo_voltage(0x02)
    }

    /// DIO3 TCXO supply with explicit voltage code (0=1.6V, 1=1.8V?, 2=1.8V,
    /// ... 6=3.3V per MeshCore constants; undocumented chips vary).
    pub fn set_dio3_tcxo_voltage(&mut self, voltage: u8) -> Result<()> {
        self.cmd(OP_SET_DIO3_TCXO, &[voltage, 0x00, 0x05, 0x60])?;
        self.bus.delay_ms(50);
        self.standby_rc()
    }

    pub fn set_regulator_dc_dc(&mut self) -> Result<()> {
        self.cmd(OP_SET_REGULATOR_MODE, &[0x01])
    }

    pub fn set_lora(&mut self) -> Result<()> {
        self.cmd(OP_SET_PACKET_TYPE, &[0x01])
    }

    pub fn set_gfsk(&mut self) -> Result<()> {
        self.cmd(OP_SET_PACKET_TYPE, &[0x00])
    }

    pub fn set_rf_frequency(&mut self, hz: u32) -> Result<()> {
        // RF_FREQ = Freq * 2^25 / 32 MHz
        let word = ((hz as u64) << 25) / 32_000_000u64;
        let w = word as u32;
        self.cmd(
            OP_SET_RF_FREQUENCY,
            &[(w >> 24) as u8, (w >> 16) as u8, (w >> 8) as u8, w as u8],
        )
    }

    pub fn set_pa_hp22(&mut self) -> Result<()> {
        // Byte-exact from the meshtasticd USB wire trace (PLAN §1.3-13):
        // PA duty 0x04, hpMax 7, deviceVer 0x00 (SX1261's 0x01 silently
        // caps ~10 dBm), txBurst 0x01 — datasheet says 0 for SX1262, but
        // this clone only gets heard with RadioLib's exact bytes.
        // Ramp 0x04 likewise (meshtasticd writes it verbatim).
        self.cmd(OP_SET_PA_CONFIG, &[0x04, 0x07, 0x00, 0x01])?;
        self.cmd(OP_SET_TX_PARAMS, &[22, 0x04])
    }

    /// Image-band calibration; for 902-928 MHz use (0xE1, 0xE9).
    pub fn set_calib_image(&mut self, freq1: u8, freq2: u8) -> Result<()> {
        self.cmd(OP_SET_CALIB_IMAGE, &[freq1, freq2])
    }

    pub fn set_lora_params(&mut self, p: &LoRaParams) -> Result<()> {
        let bw = bw_byte(p.bw_khz)?;
        let cr = match p.cr {
            5..=8 => p.cr - 4,
            _ => return Err(Error::BadArg("cr must be 5..=8")),
        };
        if !(5..=12).contains(&p.sf) {
            return Err(Error::BadArg("sf must be 5..=12"));
        }
        let sf_byte = (i16::from(p.sf) + i16::from(self.sf_bias)).clamp(5, 12) as u8;
        self.cmd(OP_SET_MODULATION, &[sf_byte, bw, cr, p.ldro_auto() as u8])?;
        self.params = Some(LoRaParams {
            payload_len: p.payload_len,
            ..*p
        });
        self.set_packet_params(p)
    }

    /// Re-issue SetPacketParams with a new payload length (call before every
    /// TX WriteBuf; leave RX at 0xFF).
    pub fn set_payload_len(&mut self, len: u8) -> Result<()> {
        let mut p = self.params.ok_or(Error::BadArg("set_lora_params first"))?;
        p.payload_len = len;
        self.set_packet_params(&p)
    }

    /// SetPacketParams only (no modulation change; CR lives in
    /// SetModulationParams, NOT here). Byte-exact vs the meshtasticd wire
    /// trace (§1.3-15): `[Preamble(2), HeaderType, PayloadLen, CRC, IQ]`,
    /// optional trailing sync word — RadioLib sends 6 bytes and leaves the
    /// POR default sync 0x344 in place. An inserted CR byte shifts CRC into
    /// the IQ slot (inverted IQ!) and the sync, making TX invisible.
    pub fn set_packet_params(&mut self, p: &LoRaParams) -> Result<()> {
        let pre = p.preamble;
        let mut buf = vec![
            (pre >> 8) as u8,
            pre as u8,
            HeaderType::Explicit as u8,
            p.payload_len,
            p.crc as u8,
            p.invert_iq as u8,
        ];
        if p.sync_word != 0x0344 {
            buf.push((p.sync_word >> 8) as u8);
            buf.push(p.sync_word as u8);
        }
        self.cmd(OP_SET_PACKET_PARAMS, &buf)
    }

    /// Raw SetModulationParams (labs/diagnostics: override BW code etc.).
    pub fn set_modulation_raw(&mut self, sf: u8, bw: u8, cr: u8, ldro: u8) -> Result<()> {
        self.cmd(OP_SET_MODULATION, &[sf, bw, cr, ldro])
    }

    /// TX base first, RX base second (matches Semtech/reference drivers).
    pub fn set_buffer_base(&mut self, tx: u8, rx: u8) -> Result<()> {
        self.cmd(OP_SET_BUFFER_BASE_ADDR, &[tx, rx])
    }

    pub fn write_buffer(&mut self, offset: u8, data: &[u8]) -> Result<()> {
        self.wait_busy()?;
        let mut buf = Vec::with_capacity(2 + data.len());
        buf.push(OP_WRITE_BUFFER);
        buf.push(offset);
        buf.extend_from_slice(data);
        self.bus.frame(self.cs, &buf, 0).map_err(Error::Bus)?;
        Ok(())
    }

    pub fn read_buffer(&mut self, offset: u8, len: usize) -> Result<Vec<u8>> {
        self.cmd_read(OP_READ_BUFFER, &[offset], len)
    }

    pub fn set_irq(&mut self, mask: u16) -> Result<()> {
        // DIO1 mirrors the mask; DIO2/DIO3 off.
        self.cmd(
            OP_SET_DIO_IRQ_PARAMS,
            &[
                (mask >> 8) as u8,
                mask as u8,
                (mask >> 8) as u8,
                mask as u8,
                0x00,
                0x00,
                0x00,
                0x00,
            ],
        )
    }

    /// Raw unaddressed-read bytes (lab diagnostics for the §1.3-2 offset).
    pub fn raw_read(&mut self, opcode: u8, len: usize) -> Result<Vec<u8>> {
        self.cmd_read(opcode, &[], len)
    }

    pub fn irq_status(&mut self) -> Result<u16> {
        // This SX1261-class clone does NOT implement GetIRQ (0x12): it
        // returns stale status/echo bytes and repeated 0x12 pounding wedges
        // MISO (§1.3-12/16). meshtasticd instead reads the IRQ flags from
        // registers 0x076B/0x076C via ReadRegister — addressed reads stay
        // alive in RX mode. That is the only working IRQ path.
        // GetIRQ with meshtasticd's EXACT framing: opcode + 2 dummies,
        // 4 IN bytes [stale, status, hi, lo] (§1.3-16). Longer clocks on
        // this clone return repeated status only.
        let d = self.cmd_read(OP_GET_IRQ_STATUS, &[], 2)?;
        Ok(u16::from_be_bytes([d[0], d[1]]))
    }

    pub fn clear_irq(&mut self, mask: u16) -> Result<()> {
        self.cmd(OP_CLEAR_IRQ_STATUS, &[(mask >> 8) as u8, mask as u8])
    }

    /// TX one-shot with timeout in ms.
    pub fn set_tx(&mut self, timeout_ms: u32) -> Result<()> {
        // Timeout unit is 15.625 us; 1 ms = 64 ticks.
        let ticks: u32 = (timeout_ms as u64 * 64).min(0xFFFFFF) as u32;
        self.cmd(
            OP_SET_TX,
            &[(ticks >> 16) as u8, (ticks >> 8) as u8, ticks as u8],
        )?;
        Ok(())
    }

    pub fn set_tx_continuous(&mut self) -> Result<()> {
        self.cmd(OP_SET_TX, &[0xFF, 0xFF, 0xFF])
    }

    /// RX with timeout in ms; pass u32::MAX for continuous RX.
    pub fn set_rx(&mut self, timeout_ms: u32) -> Result<()> {
        // Standby resets the RX gain reg to power-saving (deaf); re-boost it
        // on every RX entry (matches openhop LoRaRF::request()).
        self.set_rx_gain_boosted()?;
        // RadioLib RX-arm preamble, byte-exact from the meshtasticd wire
        // trace (PLAN §1.3-15): ClearIRQ 0x43FF, buffer base 0/0, the 0x11
        // filler. RadioLib leaves the DIO1 output mask 0 and polls GetIRQ
        // over SPI; we route the IRQ mask (RxDone|HdrErr|CrcErr|ValidHdr|
        // PreambleDet|Timeout) to DIO1 instead so the loop can edge-detect.
        self.cmd(
            OP_SET_DIO_IRQ_PARAMS,
            &[0x02, 0x76, 0x00, 0x02, 0x02, 0x76, 0x00, 0x00],
        )?;
        self.cmd(OP_SET_BUFFER_BASE_ADDR, &[0x00, 0x00])?;
        self.cmd(OP_CLEAR_IRQ_STATUS, &[0x43, 0xFF])?;
        // Clone-only 0x88 with the RE-ARM parameters from the meshtasticd RX
        // window ([03 16] at init, [02 18] at every RX re-arm). Without it
        // the clone wedges MISO dead once armed in RX (all reads echo 0xA8).
        self.cmd(0x88, &[0x02, 0x18, 0x0A, 0x00, 0x00, 0x00, 0x00])?;
        self.cmd(0x11, &[0x00, 0x00])?;
        // md RX window: WriteReg(0x0736, 0x0D) + readback immediately before
        // SetRx on every RX entry (PLAN §1.3-16).
        self.cmd(0x0D, &[0x07, 0x36, 0x0D])?;
        self.cmd_read(0x1D, &[0x07, 0x36], 1).ok();
        if timeout_ms == u32::MAX {
            return self.cmd(OP_SET_RX, &[0xFF, 0xFF, 0xFF]);
        }
        // Timeout unit is 15.625 us; 1 ms = 64 ticks.
        let ticks: u32 = (timeout_ms as u64 * 64).min(0xFFFFFF) as u32;
        self.cmd(
            OP_SET_RX,
            &[(ticks >> 16) as u8, (ticks >> 8) as u8, ticks as u8],
        )?;
        Ok(())
    }

    /// meshtasticd brackets every unaddressed Get* read with the raw
    /// `[11 00 00]` filler command and clocks EXACTLY `out+read+1` IN bytes;
    /// over-clocking is what wedged MISO earlier (§1.3-16 re-revised: the
    /// unaddressed reads are implemented, our framing was wrong).
    fn md_spacer(&mut self) -> Result<()> {
        self.cmd(0x11, &[0x00, 0x00])
    }

    /// (payload_len, rx_buffer_ptr) of the last received packet.
    /// GetRxBufferStatus: meshtasticd sends `[13 00 00 00]` (IN = 4 =
    /// [stale, status, payloadLen, bufPtr]) right after GetIRQ — mirrored
    /// byte-for-byte via the transport's `out+read+1` IN equivalence.
    pub fn rx_buffer_status(&mut self) -> Result<(u8, u8)> {
        self.md_spacer()?;
        let d = self.cmd_read(0x13, &[], 2)?;
        Ok((d[0], d[1]))
    }

    /// (rssi_dbm, snr_db_scaled_by_4, signal_snr) from the last packet.
    /// GetPacketStatus: meshtasticd sends `[14 00 00 00 00]` (IN = 5 =
    /// [stale, status, rssi, snr, signalSnr]) after ClearIRQ; the 0x0440
    /// register mirror is stale garbage on this clone.
    pub fn packet_status(&mut self) -> Result<(i8, i8, u8)> {
        self.md_spacer()?;
        let d = self.cmd_read(0x14, &[], 3)?;
        // RssiPkt is reported as -RSSI_dBm * 2 (datasheet); SNRs are dB/4.
        Ok(((-(d[0] as i16) / 2) as i8, d[1] as i8, d[2]))
    }

    pub fn error_status(&mut self) -> Result<u16> {
        let d = self.cmd_read(OP_GET_ERROR_STATUS, &[], 4)?;
        Ok(u16::from_be_bytes([d[2], d[3]]))
    }

    pub fn write_register(&mut self, addr: u16, val: &[u8]) -> Result<()> {
        self.wait_busy()?;
        let mut buf = Vec::with_capacity(3 + val.len());
        buf.push(OP_WRITE_REGISTER);
        buf.push((addr >> 8) as u8);
        buf.push(addr as u8);
        buf.extend_from_slice(val);
        self.bus.frame(self.cs, &buf, 0).map_err(Error::Bus)?;
        Ok(())
    }

    pub fn read_register(&mut self, addr: u16, len: usize) -> Result<Vec<u8>> {
        self.cmd_read(OP_READ_REGISTER, &[(addr >> 8) as u8, addr as u8], len)
    }

    /// Semtech RX sensitivity errata workaround (RC64 trim, register 0x08B5
    /// bit 0). RadioLib/openhop both apply it in begin(); without it SX1262
    /// modules can be effectively deaf in RX.
    pub fn fix_rx_sensitivity(&mut self) -> Result<()> {
        let cur = self.read_register(0x08B5, 1)?;
        let fixed = cur[0] | 0x01;
        self.write_register(0x08B5, &[fixed])
    }

    /// Boosted RX LNA gain (reg 0x08AC = 0x96, retention write to 0x029F).
    /// Standby resets 0x08AC to the power-saving value, which leaves the
    /// front end deaf, so this is re-applied inside [`Self::set_rx`].
    pub fn set_rx_gain_boosted(&mut self) -> Result<()> {
        self.write_register(0x08AC, &[0x96])?;
        self.write_register(0x029F, &[0x01, 0x08, 0xAC])
    }

    pub fn cad_start(&mut self) -> Result<()> {
        // CAD on 8 symbols, exit to standby RC.
        self.cmd(
            OP_SET_CAD_PARAMS,
            &[0x08, 0x49, 0x05, 0x00, 0x00, 0x00, 0x00],
        )?;
        self.set_irq(IRQ_CAD_DONE | IRQ_CAD_DETECTED)?;
        self.cmd(OP_SET_RX, &[0xFF, 0xFF, 0xFF])
    }

    pub fn sleep(&mut self) -> Result<()> {
        self.standby_rc()?;
        self.cmd(OP_SET_SLEEP, &[0x00])?;
        self.bus.delay_ms(1);
        Ok(())
    }
}
