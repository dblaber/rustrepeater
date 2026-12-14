//! Post-TX listen: the sender's own proof that a frame went out and that RX
//! still works afterwards. On this bench the match is often not a loopback at
//! all but the same frame digipeated back by a live node (hop_limit down by
//! one), which is the better result of the two.
//!
//! Same sequence as the daemon's `tx-test` (§1.3-16): wait out the post-TX
//! window where the clone's controller ignores SPI, then arm *continuous* RX
//! (SetRx timeouts tick far too fast on this chip) and police the window in
//! software. It doubles as a short live-traffic window: whatever the net
//! sends right after our TX is printed through the caller's printer too.

use anyhow::{Context, Result};
use std::time::{Duration, Instant};

use rustmesh_radio::{enter_rx, Radio};
use rustmesh_sx1262::{IRQ_ALL, IRQ_CRC_ERROR, IRQ_HEADER_ERROR, IRQ_RX_DONE, IRQ_TIMEOUT};

/// How long the clone ignores SPI right after TxDone (tx-test's value).
const POST_TX_SETTLE_MS: u64 = 2500;

/// Listen for `secs` after a TX, handing every clean frame to `on_frame`.
/// `on_frame` returns true when it is satisfied (it recognised our own frame,
/// directly or digipeated) and the poll stops early. Returns
/// `(frames seen, one of them matched)`.
pub fn after_tx(
    radio: &mut Radio,
    rxen: u8,
    secs: u64,
    mut on_frame: impl FnMut(&[u8], i8, f64) -> bool,
) -> Result<(u64, bool)> {
    std::thread::sleep(Duration::from_millis(POST_TX_SETTLE_MS));
    enter_rx(radio, rxen, u32::MAX).context("enter_rx after tx")?;
    let deadline = Instant::now() + Duration::from_secs(secs);
    let (mut seen, mut matched) = (0u64, false);
    while Instant::now() < deadline && !matched {
        let irq = radio.irq_status().unwrap_or(0);
        if irq & IRQ_TIMEOUT != 0 {
            radio.clear_irq(IRQ_TIMEOUT).ok();
        }
        if irq & (IRQ_RX_DONE | IRQ_CRC_ERROR | IRQ_HEADER_ERROR) != 0 {
            radio.standby_rc().ok();
            radio.clear_irq(IRQ_ALL).ok();
            if irq & (IRQ_CRC_ERROR | IRQ_HEADER_ERROR) == 0 {
                let (len, off) = radio.rx_buffer_status().unwrap_or((0, 0));
                if len > 0 {
                    if let Ok(frame) = radio.read_buffer(off, len as usize) {
                        let (rssi, snr4, _) = radio.packet_status().unwrap_or((0, 0, 0));
                        seen += 1;
                        matched = on_frame(&frame, rssi, f64::from(snr4) / 4.0);
                    }
                }
            }
            enter_rx(radio, rxen, u32::MAX).ok();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok((seen, matched))
}

/// The `--echo-seconds` value both send commands share (0 skips the listen).
pub fn seconds(a: &crate::args::Args) -> Result<u64> {
    a.flag("--echo-seconds")
        .map(|s| s.parse::<u64>().context("--echo-seconds"))
        .transpose()
        .map(|v| v.unwrap_or(5))
}
