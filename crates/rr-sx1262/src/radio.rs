//! The [`Sx1262`] driver: command framing, bring-up helpers, mode entry.

use thiserror::Error;

use crate::bus::{BusError, LoraBus, Pin};
use crate::ops::*;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketType {
    Gfsk,
    LoRa,
}

/// Standby mode used before programming a CAD visit.
///
/// This matters for the scan cycle: STBY_RC powers the TCXO down, so the
/// next command pays an RC→XOSC restart (measured ~20 ms on the MeshToad
/// clone), while STBY_XOSC keeps it powered. CAD itself returns the chip to
/// STBY_RC (exit mode 0x00) whatever prelude was used, so the cost returns
/// on the following visit unless the chip is re-primed deliberately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CadStart {
    /// STBY_RC, the RadioLib prelude; TCXO drops, next command restarts it.
    StandbyRc,
    /// STBY_XOSC: TCXO stays powered.
    StandbyXosc,
    /// Leave the current mode alone (caller knows it is already standby).
    Current,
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
    /// LoRa sync-word register value (2 bytes, register 0x0740).
    /// Meshtastic = 0x24B4 (sync byte 0x2B), MeshCore = 0x1424
    /// (private sync byte 0x12, the stock MeshCore/RadioLib setting).
    /// This is NOT part of SetPacketParams: SX126x sync lives in registers
    /// 0x0740/0x0741, and this clone honours those writes.
    pub sync_word: u16,
    /// Force LDRO on/off regardless of symbol time (None = auto ≥16 ms,
    /// matching RadioLib's `ldroAuto = true`). MeshCore at SF11/62.5k is
    /// therefore LDRO-on: 2^11 / 62.5k = 32.8 ms symbols.
    pub ldro_override: Option<bool>,
}

impl LoRaParams {
    /// LoRa symbol time in microseconds.
    ///
    /// `rr_core::airtime::bw_hz`, not `bw_khz * 1000`: the field is the integer
    /// kHz *spelling*, and the bandwidth the chip spreads with is 62.5 kHz for
    /// the value 62 — `bw_byte`'s own table below, and firmware's `bwCodeToKHz`
    /// at `fw:src/mesh/MeshRadio.h:166-167`. The 0.8 % this was off by only
    /// matters near a threshold, which is precisely what LDRO's 16 ms line is.
    pub fn symbol_us(&self) -> u64 {
        rr_core::airtime::symbol_us(self.sf, self.bw_khz)
    }

    /// LDRO: long data rate optimization, required when symbols are >= 16 ms.
    pub fn ldro_auto(&self) -> bool {
        self.symbol_us() >= 16_000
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

/// The range a `GetRssiInst` reading has to fall in to be believed.
///
/// The chip's own range is 0..=−127 dBm, so anything ≥ 0 dBm is not a level —
/// it is a zero byte, which is what an unimplemented opcode answers with after
/// the `[11 00 00]` spacer, and what a chip sitting outside RX answers with too.
/// The top of the accepted band is −20 dBm rather than −1 dBm because a real
/// idle-air floor at a sub-GHz receiver is tens of dB below that; a reading at
/// −2 dBm is a stuck or absent register, not a loud channel. The bottom is
/// −125 because the datasheet's own sensitivity floor for the widest settings is
/// above it, so a lower number is a read artifact.
///
/// This is a *plausibility* gate, not a validity proof: it exists so that an
/// absent opcode shows up as "no samples" (which the API says out loud) instead
/// of a floor of 0 dBm on a dashboard.
pub fn rssi_inst_plausible(dbm: i16) -> bool {
    (-125..=-20).contains(&dbm)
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

    /// Enable DIO3 as TCXO supply (1.8 V, 5 ms start-up). The E22-900M30S
    /// module feeds its TCXO from DIO3; without this the XAP error bit is
    /// set and the RF chain never locks.
    pub fn set_dio3_tcxo(&mut self) -> Result<()> {
        self.set_dio3_tcxo_voltage(0x02)
    }

    /// DIO3 TCXO supply with explicit voltage code (0=1.6V, 1=1.8V?, 2=1.8V,
    /// ... 6=3.3V per MeshCore constants; undocumented chips vary).
    ///
    /// Args are `[voltage, delay 3 bytes big-endian]`, delay in 15.625 µs
    /// ticks. `0x00_01_40` = 320 ticks = 5 ms — the value
    /// `open_radio` writes verbatim and the one the CAD scans are priced
    /// against. **The delay is paid on every TCXO power-up**, and a CAD
    /// visit after STBY_RC powers the TCXO from cold, so a larger value
    /// appears one-for-one in `rr-spike --cad-cost` (0x0560 = 21.5 ms was
    /// the "~30 ms fixed cost" once mis-attributed to the CAD engine).
    pub fn set_dio3_tcxo_voltage(&mut self, voltage: u8) -> Result<()> {
        self.cmd(OP_SET_DIO3_TCXO, &[voltage, 0x00, 0x01, 0x40])?;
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
        // Sync word belongs to the LoRa modem, not the packet-params command.
        // Re-assert it on every slot/TX retune: the daemon switches between
        // Meshtastic (0x24B4) and MeshCore (0x1424) slots on one radio.
        self.set_sync_word(p.sync_word)?;
        let sf_byte = (i16::from(p.sf) + i16::from(self.sf_bias)).clamp(5, 12) as u8;
        let ldro = p.ldro_override.unwrap_or_else(|| p.ldro_auto());
        self.cmd(OP_SET_MODULATION, &[sf_byte, bw, cr, ldro as u8])?;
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
    /// SetModulationParams, NOT here). RadioLib 7's exact 6-byte payload:
    /// `[Preamble(2), HeaderType, PayloadLen, CRC, IQ]`. An inserted CR byte
    /// shifts CRC into the IQ slot (inverted IQ!) and makes TX invisible.
    /// Sync word is NOT part of this command — see [`Self::set_sync_word`].
    pub fn set_packet_params(&mut self, p: &LoRaParams) -> Result<()> {
        let pre = p.preamble;
        let buf = [
            (pre >> 8) as u8,
            pre as u8,
            HeaderType::Explicit as u8,
            p.payload_len,
            p.crc as u8,
            p.invert_iq as u8,
        ];
        self.cmd(OP_SET_PACKET_PARAMS, &buf)
    }

    /// Write the LoRa sync word (register 0x0740) as two bytes.
    /// RadioLib/MeshCore values: private 0x12 -> register 0x1424,
    /// Meshtastic 0x2B -> register 0x24B4, public 0x34 -> 0x3444.
    /// This clone's reset value is 0x1424 and it DOES honour the write, so
    /// each slot must re-assert its own sync word before TX/RX.
    pub fn set_sync_word(&mut self, sync_word: u16) -> Result<()> {
        self.write_register(0x0740, &[(sync_word >> 8) as u8, sync_word as u8])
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

    /// Raw unaddressed-read bytes (lab diagnostics; §1.3-16 framing rules
    /// apply: bracket with [`Self::md_spacer`], clock exactly `len+2`).
    pub fn raw_read(&mut self, opcode: u8, len: usize) -> Result<Vec<u8>> {
        self.cmd_read(opcode, &[], len)
    }

    pub fn irq_status(&mut self) -> Result<u16> {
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
        // SetCadParams 0x88 (4 symbols, detPeak 24, detMin 10), the block
        // meshtasticd writes before RX ([03 16] at init, [02 18] per
        // re-arm). Formerly logged as a "clone-only re-arm"; with the
        // corrected opcode it is just the CAD parameter block. Without it
        // the clone wedges MISO dead once armed in RX (reads echo 0xA8).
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

    /// Enable/disable `SetStopRxTimerOnPreambleDetect` (0x9F).
    ///
    /// With it on, the RX timeout armed by [`Self::set_rx`] stops the moment a
    /// preamble is detected, so a scanner can afford a *short* probe window:
    /// noise expires the timer cheaply, while a real preamble switches the
    /// receiver into open-ended full-frame listening. This is the mechanism
    /// yayrf's `CAD_RX` path relies on; this clone has no working CAD_RX
    /// (§1.3-35) but honours the same register bit for a plain `SetRx`.
    pub fn set_stop_rx_timer_on_preamble(&mut self, enable: bool) -> Result<()> {
        self.cmd(OP_SET_TIMER_ON_PREAMBLE, &[u8::from(enable)])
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
        let d = self.cmd_read(OP_GET_RX_BUFFER_STATUS, &[], 2)?;
        Ok((d[0], d[1]))
    }

    /// (rssi_dbm, snr_db_scaled_by_4, signal_snr) from the last packet.
    /// GetPacketStatus: meshtasticd sends `[14 00 00 00 00]` (IN = 5 =
    /// [stale, status, rssi, snr, signalSnr]) after ClearIRQ; the 0x0440
    /// register mirror is stale garbage on this clone.
    pub fn packet_status(&mut self) -> Result<(i8, i8, u8)> {
        self.md_spacer()?;
        let d = self.cmd_read(OP_GET_PACKET_STATUS, &[], 3)?;
        // RssiPkt is reported as -RSSI_dBm * 2 (datasheet); SNRs are dB/4.
        Ok(((-(d[0] as i16) / 2) as i8, d[1] as i8, d[2]))
    }

    pub fn error_status(&mut self) -> Result<u16> {
        let d = self.cmd_read(OP_GET_ERROR_STATUS, &[], 4)?;
        Ok(u16::from_be_bytes([d[2], d[3]]))
    }

    /// Instantaneous RSSI at the front end **right now** (`GetRssiInst` `0x15`,
    /// read 1), meshtasticd-framed like every other unaddressed Get*: `[11 00
    /// 00]` spacer, then exactly `out+read+1` IN bytes (§1.3-16). `RssiInst` is
    /// `-dBm * 2`, the same encoding as `RssiPkt`.
    ///
    /// Unlike [`Self::packet_status`] this is a measurement of *the channel*, not
    /// of a packet: called while the chip sits in RX with nothing arriving it is
    /// the closest thing this part has to a noise-floor read. It is only
    /// meaningful **in RX** — outside RX the register holds whatever the last
    /// reception left there, or zero — and the opcode itself is unproven on this
    /// clone (see [`OP_GET_RSSI_INST`]), so callers must range-check the answer
    /// and treat anything else as no sample. Use [`rssi_inst_plausible`].
    pub fn get_rssi_inst(&mut self) -> Result<i16> {
        Ok(-(i16::from(self.get_rssi_inst_raw()?)) / 2)
    }

    /// The same read, undecoded. A lab probe needs the raw byte: `0x00` is what
    /// an unimplemented opcode answers after the spacer, and it is also what a
    /// genuinely 0 dBm front end would answer, and the only way to tell those
    /// from a real floor is to see the byte beside the mode it was read in.
    pub fn get_rssi_inst_raw(&mut self) -> Result<u8> {
        self.md_spacer()?;
        let d = self.cmd_read(OP_GET_RSSI_INST, &[], 1)?;
        Ok(d[0])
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

    /// Program CAD parameters and start one CAD (datasheet §13.5 / RadioLib
    /// `setCADParams` + `setCAD`). All of this is one command sequence
    /// because the chip only offers one-shot CAD here.
    ///
    /// * `symbols_code` — RadioLib's encoded count: `0x00`=1, `0x01`=2,
    ///   `0x02`=4, `0x03`=8, `0x04`=16 symbols.
    /// * `det_peak` / `det_min` — AN1200.48 detection thresholds. Our
    ///   scanner uses peak `sf + 13`, min `10` (yayrf's measured choice;
    ///   RadioLib's table is 1–2 higher and misses strong SF7 packets).
    /// * `exit_mode` — `0x00` = CAD only, back to STBY_RC when done;
    ///   `0x01` = on detection continue into RX (CAD_RX, what the scanner
    ///   wants: no USB turnaround in the detection path).
    /// * `timeout_ticks` — 24-bit RX-on-detection timeout in 15.625 µs
    ///   ticks (`symbol_us * symbols * 64 / 1000`); `0` disables it.
    ///
    /// The command bytes matter: **SetCAD is 0xC5**, not 0xC1 — `0xC1` is
    /// SetFS. The 2026-11-22 "CAD is stripped on this clone" probe sent
    /// 0xC1 and saw the chip sit in FS (mode 0x40) with a zero IRQ, which
    /// is exactly SetFS's signature, not a missing CAD engine. Re-probed
    /// 2026-11-27 with the datasheet opcodes.
    ///
    /// Standby comes first: SetCAD is ignored from RX/TX (§1.3-32 mode
    /// rule), and standby resets the LNA boost, so re-boost after it.
    pub fn enter_cad(
        &mut self,
        symbols_code: u8,
        det_peak: u8,
        det_min: u8,
        exit_mode: u8,
        timeout_ticks: u32,
    ) -> Result<()> {
        self.enter_cad_from(
            CadStart::StandbyRc,
            symbols_code,
            det_peak,
            det_min,
            exit_mode,
            timeout_ticks,
        )
    }

    /// [`Self::enter_cad`] with the standby prelude chosen by the caller.
    /// `rr-spike --cad-cost` uses this to price a scan visit: the fixed cost
    /// is part CAD's own detection window and part the RC→XOSC restart that
    /// the chip inflicts on itself after every CAD.
    pub fn enter_cad_from(
        &mut self,
        start: CadStart,
        symbols_code: u8,
        det_peak: u8,
        det_min: u8,
        exit_mode: u8,
        timeout_ticks: u32,
    ) -> Result<()> {
        match start {
            CadStart::StandbyRc => {
                self.standby_rc()?;
                self.set_rx_gain_boosted()?;
            }
            CadStart::StandbyXosc => {
                self.standby_xtal()?;
                self.set_rx_gain_boosted()?;
            }
            // Already standby: setting CAD params from STBY_RC/STBY_XOSC is
            // legal, and skipping the standby command saves the USB cost of
            // re-powering the TCXO (but not the chip's own restart).
            CadStart::Current => {}
        }
        // CAD_RX relies on the RX timeout stopping at preamble detection;
        // without it the chip abandons a 16-symbol Meshtastic preamble
        // before the header completes (probe: detections but no RX_DONE).
        if exit_mode == 0x01 {
            self.cmd(OP_SET_TIMER_ON_PREAMBLE, &[0x01])?;
        }
        let t = (timeout_ticks & 0xFF_FFFF).to_be_bytes();
        self.cmd(
            OP_SET_CAD_PARAMS,
            &[symbols_code, det_peak, det_min, exit_mode, t[1], t[2], t[3]],
        )?;
        self.set_irq(IRQ_CAD_DONE | IRQ_CAD_DETECTED)?;
        self.clear_irq(IRQ_ALL)?;
        self.cmd(OP_SET_CAD, &[])
    }

    pub fn sleep(&mut self) -> Result<()> {
        self.standby_rc()?;
        self.cmd(OP_SET_SLEEP, &[0x00])?;
        self.bus.delay_ms(1);
        Ok(())
    }
}
