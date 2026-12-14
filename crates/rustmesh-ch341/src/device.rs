//! Device lifecycle and raw bulk plumbing for [`Ch341`].
//!
//! USB facts (CH341 sync-serial): interface 0, bulk OUT 0x02 / IN 0x82.
//! A transaction is one bulk OUT packet starting with a command byte; the
//! chip clocks it out and returns one MISO byte per byte clocked on EP IN
//! for 0xA8 streams only — 0xAB UIO writes return nothing (probe --inlen).
//! Every byte is bit-reversed relative to the wire because the chip shifts
//! LSB-first.

use std::time::Duration;

use rusb::{DeviceHandle, GlobalContext};

use crate::enumerate::{self, DeviceInfo, Selector};
use crate::error::{classify_transfer, Error, Result};

pub const DEFAULT_VID: u16 = 0x1A86;
pub const DEFAULT_PID: u16 = 0x5512;

pub(crate) const EP_OUT: u8 = 0x02;
pub(crate) const EP_IN: u8 = 0x82;
pub(crate) const CMD_SPI_STREAM: u8 = 0xA8;
const CMD_UIO_STREAM: u8 = 0xAB;
const CMD_UIO_READ: u8 = 0xA0;
const STM_OUT: u8 = 0x80;
const STM_DIR: u8 = 0x40;
const STM_END: u8 = 0x20;
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(2000);

/// An open CH341 adapter with shadow GPIO state.
pub struct Ch341 {
    pub(crate) handle: DeviceHandle<GlobalContext>,
    info: DeviceInfo,
    pub(crate) gpio_dir: u16,
    pub(crate) gpio_out: u16,
    pub(crate) timeout: Duration,
}

impl Ch341 {
    /// Open the only CH341 with the default VID/PID, or the one matching
    /// `bus`/`address` when given.
    pub fn open(vid: u16, pid: u16, bus: Option<u8>, address: Option<u8>) -> Result<Self> {
        Self::open_selector(&Selector {
            vid: Some(vid),
            pid: Some(pid),
            bus,
            address,
            port: None,
            serial: None,
            any_ids: false,
        })
    }

    /// Open the one adapter a [`Selector`] picks out. With two radios on the
    /// bench this is the call that decides which one you get; the error
    /// messages name every adapter that is present.
    pub fn open_selector(sel: &Selector) -> Result<Self> {
        if sel.any_ids {
            // A listing scan is not an address: without an id filter `find`
            // would treat a webcam as a candidate radio.
            return Err(Error::Detailed {
                msg: "this selector scans every USB device (any-ids); name a vid/pid \
                      (or bus:addr / port= / serial=) to open one — `rmesh devices` \
                      lists them"
                    .into(),
            });
        }
        let (info, dev) = enumerate::find(sel)?;
        let handle = dev.open()?;
        if handle.kernel_driver_active(0).unwrap_or(false) {
            handle.detach_kernel_driver(0)?;
        }
        handle.claim_interface(0)?;

        let this = Self {
            handle,
            info,
            // Match reference bring-up: CS0/SCK/MOSI outputs, all idle high.
            gpio_dir: (1 << 0) | (1 << 3) | (1 << 5),
            gpio_out: (1 << 0) | (1 << 3) | (1 << 5),
            timeout: DEFAULT_TIMEOUT,
        };
        this.uio_stream(Some(this.gpio_out), Some(this.gpio_dir))?;
        this.drain_in();
        Ok(this)
    }

    pub fn open_default() -> Result<Self> {
        Self::open_selector(&Selector::default())
    }

    pub fn bus_address(&self) -> (u8, u8) {
        (self.info.bus, self.info.address)
    }

    /// Which adapter this is (bus/address/port path/strings) — worth logging
    /// so a bench with two radios is never ambiguous again.
    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }

    pub(crate) fn drain_in(&self) {
        let mut buf = [0u8; 64];
        loop {
            match self
                .handle
                .read_bulk(EP_IN, &mut buf, Duration::from_millis(5))
            {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }

    pub(crate) fn write_all(&self, payload: &[u8]) -> Result<()> {
        let mut off = 0;
        while off < payload.len() {
            let n = self
                .handle
                .write_bulk(EP_OUT, &payload[off..], self.timeout)
                .map_err(classify_transfer)?;
            if n == 0 {
                return Err(Error::ShortTransfer {
                    expected: payload.len() - off,
                    got: off,
                });
            }
            off += n;
        }
        Ok(())
    }

    pub(crate) fn read_exact(&self, out: &mut [u8]) -> Result<()> {
        let mut off = 0;
        while off < out.len() {
            let n = self
                .handle
                .read_bulk(EP_IN, &mut out[off..], self.timeout)
                .map_err(classify_transfer)?;
            if n == 0 {
                return Err(Error::ShortTransfer {
                    expected: out.len() - off,
                    got: off,
                });
            }
            off += n;
        }
        Ok(())
    }

    /// Drive UIO output/dir state (6-bit masks). Bits set in `dir` are outputs.
    pub(crate) fn uio_stream(&self, out: Option<u16>, dir: Option<u16>) -> Result<()> {
        let mut cmd = vec![CMD_UIO_STREAM];
        if let Some(o) = out {
            cmd.push(STM_OUT | (o as u8 & 0x3F));
        }
        if let Some(d) = dir {
            cmd.push(STM_DIR | (d as u8 & 0x3F));
        }
        cmd.push(STM_END);
        self.write_all(&cmd)?;
        // (probe --inlen) UIO writes produce NO IN bytes; never read here.
        Ok(())
    }

    /// Sample an input pin via the UIO read command (6-byte response).
    pub(crate) fn uio_read(&self) -> Result<[u8; 6]> {
        self.write_all(&[CMD_UIO_READ])?;
        let mut data = [0u8; 6];
        self.read_exact(&mut data)?;
        Ok(data)
    }
}

impl Drop for Ch341 {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(0);
    }
}

impl std::fmt::Debug for Ch341 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ch341")
            .field("info", &self.info)
            .field("gpio_dir", &self.gpio_dir)
            .field("gpio_out", &self.gpio_out)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_open_and_default_agree_on_the_ids() {
        // No hardware required: both must fail the same way on a host with no
        // matching adapter, which also proves the delegating path compiles. That
        // half of the test runs everywhere, including a runner where libusb
        // cannot start. The ids-in-the-message half needs the answer to be
        // about the ids, which it cannot be on such a host.
        let a = Ch341::open(0xDEAD, 0xBEAF, None, None).err();
        let b = Ch341::open_selector(&Selector {
            vid: Some(0xDEAD),
            pid: Some(0xBEAF),
            ..Default::default()
        })
        .err();
        assert_eq!(
            a.as_ref().map(|e| e.to_string()),
            b.as_ref().map(|e| e.to_string()),
            "open_selector must not answer differently from open"
        );
        let a = a.expect("invented ids cannot match a real adapter");
        if matches!(a, Error::Unavailable(_)) {
            eprintln!("SKIP selector_open ids half: {a}");
            return;
        }
        assert!(
            a.to_string().to_lowercase().contains("dead"),
            "error should name the ids that were asked for: {a}"
        );
    }
}
