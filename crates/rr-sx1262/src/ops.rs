//! SX126x opcodes and IRQ bit map (datasheet table; matches MeshCore /
//! RadioLib). Verified against the meshtasticd USB wire trace (§1.3-15/16).

// Operation codes.
pub const OP_WRITE_REGISTER: u8 = 0x0D;
pub const OP_WRITE_BUFFER: u8 = 0x0E;
pub const OP_READ_REGISTER: u8 = 0x1D;
pub const OP_READ_BUFFER: u8 = 0x1E;
pub const OP_SET_RF_FREQUENCY: u8 = 0x86;
pub const OP_SET_STANDBY: u8 = 0x80;
pub const OP_SET_TX: u8 = 0x83;
pub const OP_SET_RX: u8 = 0x82;
/// Start channel activity detection (datasheet §13.5; enters CAD mode).
/// **0xC5, not 0xC1** — 0xC1 is SetFS, which is what the old CAD probe
/// actually sent (see fact 13 / 2026-11-27 correction).
pub const OP_SET_CAD: u8 = 0xC5;
pub const OP_SET_SLEEP: u8 = 0x84;
pub const OP_SET_PA_CONFIG: u8 = 0x95;
pub const OP_SET_RX_DUTY_CYCLE: u8 = 0x94;
/// SetCadParams: `[symbols, detPeak, detMin, exitMode, timeout(24)]`.
/// **0x88, not 0x91** (RadioLib/openhop `setCadParams`).
pub const OP_SET_CAD_PARAMS: u8 = 0x88;
pub const OP_SET_PACKET_TYPE: u8 = 0x8A;
pub const OP_SET_MODULATION: u8 = 0x8B;
pub const OP_SET_PACKET_PARAMS: u8 = 0x8C;
/// Stop the RX timeout at preamble detection (1 byte enable). Needed for
/// CAD_RX: without it an 8-symbol RX timeout aborts a real frame mid-air.
pub const OP_SET_TIMER_ON_PREAMBLE: u8 = 0x9F;
pub const OP_SET_REGULATOR_MODE: u8 = 0x96;

/// GetStatus chip-mode field (`status & 0x70`, §1.3-3 — the field is *not*
/// `status >> 5`), named the way `rr-spike` prints it.
pub fn chip_mode(status: u8) -> &'static str {
    match status & 0x70 {
        0x20 => "STBY_RC",
        0x30 => "STBY_XOSC",
        0x40 => "FS",
        0x50 => "RX",
        0x60 => "TX",
        0x10 => "SLEEP",
        _ => "??",
    }
}

/// Whether a GetStatus byte says the chip is sitting in RX right now.
///
/// This is the question the scan loop has to ask rather than infer: an RX
/// window is a *chip* timer, so any host that assumes "I armed it `timeout`
/// ago, so it is still armed" is wrong the moment the chip leaves RX on its
/// own — which is what a timeout does, and what `[radio.sim] speed` makes
/// happen early because the compression applies to the chip's timers and not
/// to `Instant`. Mode, not assumption (fact 32's rule).
pub fn is_rx_mode(status: u8) -> bool {
    status & 0x70 == 0x50
}
pub const OP_SET_BUFFER_BASE_ADDR: u8 = 0x8F;
pub const OP_SET_TX_PARAMS: u8 = 0x8E;
pub const OP_SET_CALIB_IMAGE: u8 = 0x98;
pub const OP_SET_CALIB: u8 = 0x89;
pub const OP_SET_DIO_IRQ_PARAMS: u8 = 0x08;
pub const OP_SET_DIO2_AS_RF_SWITCH: u8 = 0x9D;
pub const OP_SET_DIO3_TCXO: u8 = 0x97;
pub const OP_GET_IRQ_STATUS: u8 = 0x12;
pub const OP_CLEAR_IRQ_STATUS: u8 = 0x02;
pub const OP_GET_RX_BUFFER_STATUS: u8 = 0x13;
pub const OP_GET_PACKET_STATUS: u8 = 0x14;
/// `GetRssiInst` — the instantaneous signal level at the front end *right now*,
/// not the level of the last packet (`0x14`). This is the only read on this chip
/// that can answer "how loud is the idle air".
///
/// **Unproven on this clone.** It is in the datasheet and in RadioLib
/// (`GetRssiInst`), and the neighbouring unaddressed Get* reads (0x13/0x14) are
/// implemented once meshtasticd framing is used (§1.3-16), but this bench has
/// caught us assuming an opcode before — GetVersion `0x01` is absent (fact 7).
/// `rr-spike --noise` is the probe that settles it; until someone runs it, every
/// caller must treat a zero or out-of-range answer as "no sample".
pub const OP_GET_RSSI_INST: u8 = 0x15;
pub const OP_GET_ERROR_STATUS: u8 = 0x17;
pub const OP_GET_STATUS: u8 = 0xC0;
pub const OP_GET_VERSION: u8 = 0x01;

// IRQ status bits (SX1262 datasheet).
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
