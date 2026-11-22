//! Userspace driver for CH341 (PID 0x5512) USB-to-SPI bridges in sync-serial
//! mode: SPI stream transfers plus bit-banged GPIO on the CS/serial pins.
//!
//! USB facts (CH341 sync-serial): interface 0, bulk OUT 0x02 / IN 0x82.
//! A transaction is one bulk OUT packet starting with a command byte; the
//! chip clocks it out and returns one MISO byte per byte clocked on EP IN.
//! Every byte is bit-reversed relative to the wire because the chip shifts
//! LSB-first. GPIO uses the UIO stream command; input state is fetched with
//! the UIO read command (6-byte response).

use std::time::Duration;

use rusb::{DeviceHandle, GlobalContext};
use thiserror::Error;

pub const DEFAULT_VID: u16 = 0x1A86;
pub const DEFAULT_PID: u16 = 0x5512;

const EP_OUT: u8 = 0x02;
const EP_IN: u8 = 0x82;
const CMD_SPI_STREAM: u8 = 0xA8;
const CMD_UIO_STREAM: u8 = 0xAB;
const CMD_UIO_READ: u8 = 0xA0;
const STM_OUT: u8 = 0x80;
const STM_DIR: u8 = 0x40;
const STM_END: u8 = 0x20;
/// Max payload bytes per 0xA8 packet (32-byte packets, first byte is command).
const DEFAULT_TIMEOUT: Duration = Duration::from_millis(2000);

/// GPIO pin numbers as seen by the UIO interface. In sync-serial mode these
/// map to physical pins: 0=CS0, 1=CS1, 2=CS2, 3=SCK, 5=MOSI, 7=MISO.
pub type Pin = u8;

#[derive(Debug, Error)]
pub enum Error {
    #[error("usb: {0}")]
    Usb(#[from] rusb::Error),
    #[error("no CH341 device found (vid={vid:04x} pid={pid:04x})")]
    NotFound { vid: u16, pid: u16 },
    #[error("multiple CH341 devices present, select by bus/address")]
    Ambiguous,
    #[error("usb transfer timeout")]
    Timeout,
    #[error("short usb transfer (expected {expected}, got {got})")]
    ShortTransfer { expected: usize, got: usize },
    #[error("invalid pin {0} (must be 0..=15)")]
    BadPin(u8),
}

pub type Result<T> = std::result::Result<T, Error>;

fn rev_byte(b: u8) -> u8 {
    b.reverse_bits()
}

/// An open CH341 adapter with shadow GPIO state.
pub struct Ch341 {
    handle: DeviceHandle<GlobalContext>,
    bus_number: u8,
    device_address: u8,
    gpio_dir: u16,
    gpio_out: u16,
    timeout: Duration,
}

impl Ch341 {
    /// Open the only CH341 with the default VID/PID, or the one matching
    /// `bus`/`address` when given.
    pub fn open(vid: u16, pid: u16, bus: Option<u8>, address: Option<u8>) -> Result<Self> {
        let mut matches = Vec::new();
        for dev in rusb::devices()?.iter() {
            let desc = dev.device_descriptor()?;
            if desc.vendor_id() == vid && desc.product_id() == pid {
                if bus.is_some_and(|b| dev.bus_number() != b) {
                    continue;
                }
                if address.is_some_and(|a| dev.address() != a) {
                    continue;
                }
                matches.push(dev);
            }
        }
        let dev = match matches.len() {
            0 => return Err(Error::NotFound { vid, pid }),
            1 => matches.pop().unwrap(),
            _ if bus.is_none() || address.is_none() => return Err(Error::Ambiguous),
            _ => return Err(Error::NotFound { vid, pid }),
        };

        let handle = dev.open()?;
        if handle.kernel_driver_active(0).unwrap_or(false) {
            handle.detach_kernel_driver(0)?;
        }
        handle.claim_interface(0)?;

        let (bus_number, device_address) = (dev.bus_number(), dev.address());
        let this = Self {
            handle,
            bus_number,
            device_address,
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
        Self::open(DEFAULT_VID, DEFAULT_PID, None, None)
    }

    pub fn bus_address(&self) -> (u8, u8) {
        (self.bus_number, self.device_address)
    }

    fn drain_in(&self) {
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

    fn write_all(&self, payload: &[u8]) -> Result<()> {
        let mut off = 0;
        while off < payload.len() {
            let n = self
                .handle
                .write_bulk(EP_OUT, &payload[off..], self.timeout)
                .map_err(|e| match e {
                    rusb::Error::Timeout => Error::Timeout,
                    other => Error::Usb(other),
                })?;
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

    fn read_exact(&self, out: &mut [u8]) -> Result<()> {
        let mut off = 0;
        while off < out.len() {
            let n = self
                .handle
                .read_bulk(EP_IN, &mut out[off..], self.timeout)
                .map_err(|e| match e {
                    rusb::Error::Timeout => Error::Timeout,
                    other => Error::Usb(other),
                })?;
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
    fn uio_stream(&self, out: Option<u16>, dir: Option<u16>) -> Result<()> {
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

    /// Set an output pin value (pins 0..=5 are output-capable).
    pub fn gpio_set(&mut self, pin: Pin, value: bool) -> Result<()> {
        if pin > 5 {
            return Err(Error::BadPin(pin));
        }
        if value {
            self.gpio_out |= 1 << pin;
        } else {
            self.gpio_out &= !(1 << pin);
        }
        self.uio_stream(Some(self.gpio_out), Some(self.gpio_dir))
    }

    /// Configure pin direction. Pins 6..=15 are input-only.
    pub fn gpio_set_dir(&mut self, pin: Pin, output: bool) -> Result<()> {
        if pin > 15 {
            return Err(Error::BadPin(pin));
        }
        if output && pin > 5 {
            return Err(Error::BadPin(pin));
        }
        if output {
            self.gpio_dir |= 1 << pin;
        } else {
            self.gpio_dir &= !(1 << pin);
        }
        self.uio_stream(None, Some(self.gpio_dir))
    }

    /// Sample an input pin.
    pub fn gpio_get(&self, pin: Pin) -> Result<bool> {
        if pin > 15 {
            return Err(Error::BadPin(pin));
        }
        self.write_all(&[CMD_UIO_READ])?;
        let mut data = [0u8; 6];
        self.read_exact(&mut data)?;
        Ok(if pin < 8 {
            data[0] & (1 << pin) != 0
        } else {
            data[1] & (1 << (pin - 8)) != 0
        })
    }

    /// One SPI transaction bracketed by a CS (GPIO0) low→high toggle: the
    /// SX1262 latches commands on the CS rising edge, so every frame must be
    /// clocked with CS low and released after (§1.3-15). Clocks `out`, then
    /// `read_len` extra bytes while capturing MISO; returns the reversed MISO
    /// from the padding phase (or of `out` when `read_len == 0`).
    pub fn spi_frame(&self, out: &[u8], read_len: usize) -> Result<Vec<u8>> {
        self.uio_stream(Some(self.gpio_out & !1), Some(self.gpio_dir))?;
        let r = self.spi_frame_inner(out, read_len);
        self.uio_stream(Some(self.gpio_out | 1), Some(self.gpio_dir))?;
        r
    }

    fn spi_frame_inner(&self, out: &[u8], read_len: usize) -> Result<Vec<u8>> {
        // Empirical bridge semantics (probe --inlen, PLAN §1.3-16): a 0xA8
        // stream of L wire bytes yields exactly L-1 IN bytes of sampled MISO
        // (the header byte consumes one); UIO writes yield none. So clock
        // `out` + `read_len` filler bytes and read wire_len-1: the last
        // `read_len` bytes are the MISO response.
        let mut stream: Vec<u8> = out.iter().copied().map(rev_byte).collect();
        // The clone answers starting two clocks into the stream: IN =
        // [stale, status, data...]. meshtasticd's GetIRQ wire clocks
        // opcode + 3 dummies for a 4-byte IN ([a8 48 00 00 00], §1.3-16).
        // Fillers are 0x00 like meshtasticd: with 0xFF fillers this clone
        // never enables MISO in RX mode (reads echo prior MOSI bytes).
        if read_len > 0 {
            stream.resize(out.len() + read_len + 1, 0x00u8);
        }
        let mut miso: Vec<u8> = Vec::with_capacity(stream.len());
        let mut off = 0;
        while off < stream.len() {
            // The 0xA8 stream command carries at most 30 payload bytes per
            // EP2 packet (MAX_PAYLOAD-1 header byte).
            let now = (stream.len() - off).min(30);
            let mut packet = Vec::with_capacity(1 + now);
            packet.push(CMD_SPI_STREAM);
            packet.extend_from_slice(&stream[off..off + now]);
            self.write_all(&packet)?;
            let mut resp = vec![0u8; packet.len() - 1];
            self.read_exact(&mut resp)?;
            miso.extend(resp.into_iter().map(rev_byte));
            off += now;
        }
        if read_len > 0 {
            let off = out.len() + 1;
            if miso.len() < off + read_len {
                return Err(Error::ShortTransfer {
                    expected: read_len,
                    got: miso.len().saturating_sub(off),
                });
            }
            Ok(miso[off..off + read_len].to_vec())
        } else {
            Ok(miso)
        }
    }

    /// Clock `bytes` MSB-first by toggling `sck`/`mosi` pins directly.
    /// Legacy lab tool from the (retracted, §1.3-1) "LSB glitch" era; the
    /// CS-fixed `spi_frame` stream path is the supported one.
    pub fn bit_bang_bytes(&mut self, sck: Pin, mosi: Pin, bytes: &[u8]) -> Result<()> {
        self.gpio_set(sck, false)?;
        for &b in bytes {
            for i in (0..8).rev() {
                self.gpio_set(mosi, (b >> i) & 1 != 0)?;
                self.gpio_set(sck, true)?;
                self.gpio_set(sck, false)?;
            }
        }
        Ok(())
    }

    /// SPI write of `data` (single CS frame).
    pub fn spi_write(&self, data: &[u8]) -> Result<()> {
        self.spi_frame(data, 0).map(|_| ())
    }

    /// SPI read: clock `header` bytes, then capture `len` bytes (single CS
    /// frame). Returns the captured bytes.
    pub fn spi_read(&self, header: &[u8], len: usize) -> Result<Vec<u8>> {
        self.spi_frame(header, len)
    }
}

impl Drop for Ch341 {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(0);
    }
}

impl Ch341 {
    /// Lab helpers: measure IN production per command class.
    pub fn drain_all_pub(&self) {
        self.drain_in();
    }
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
