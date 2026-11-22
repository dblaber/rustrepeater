//! Raw EP2 byte pipes for byte-exact lab replay of another stack's bus
//! traffic (PLAN §1.3) plus the IN-production probe helpers `rr-spike
//! --inlen` uses.

use std::time::Duration;

use crate::device::{Ch341, EP_IN};
use crate::error::{Error, Result};

impl Ch341 {
    /// Emit raw EP2 bytes verbatim (no header, no byte reversal), then drain
    /// up to `drain` bytes of the CH341 echo/response without validating.
    /// Byte-exact lab replay of another stack's bus traffic (PLAN §1.3).
    pub fn raw_out(&self, wire: &[u8], drain: usize) -> Result<()> {
        self.write_all(wire)?;
        // Cap the drain at what the bridge actually returns for this class
        // (0xA8 -> len-1, 0xAB -> 0), probe --inlen.
        let cap = match wire.first() {
            Some(0xa8) => wire.len().saturating_sub(1),
            _ => 0,
        };
        let n = drain.min(cap);
        if n > 0 {
            let mut buf = vec![0u8; n];
            let _ = self
                .handle
                .read_bulk(EP_IN, &mut buf, Duration::from_millis(50));
        }
        Ok(())
    }

    /// Raw EP2 write; a 0xA8 stream yields wire_len-1 IN bytes (probe
    /// --inlen), other streams (e.g. 0xAB) yield none.
    pub fn raw_xfer(&self, wire: &[u8]) -> Result<Vec<u8>> {
        self.write_all(wire)?;
        let n = if wire.first() == Some(&0xa8) {
            wire.len().saturating_sub(1)
        } else {
            0
        };
        let mut buf = vec![0u8; n];
        if n > 0 {
            self.read_exact(&mut buf)?;
        }
        Ok(buf)
    }

    /// Read `n` raw IN bytes (companion to `raw_out` for trace replay of
    /// submitted-but-unwritten reads, e.g. UIO `a0` polls).
    pub fn raw_read_in(&self, n: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.read_exact(&mut buf)?;
        Ok(buf)
    }

    /// Lab helper: drain any pending IN bytes.
    pub fn drain_all_pub(&self) {
        self.drain_in();
    }

    /// Lab helper: measure IN production per command class.
    pub fn raw_try_read_pub(&self, n: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        match self
            .handle
            .read_bulk(EP_IN, &mut buf, Duration::from_millis(40))
        {
            Ok(k) => {
                buf.truncate(k);
                Ok(buf)
            }
            Err(rusb::Error::Timeout) => Ok(Vec::new()),
            Err(e) => Err(Error::Usb(e)),
        }
    }
}
