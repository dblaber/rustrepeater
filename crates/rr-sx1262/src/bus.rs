//! Transport abstraction: SPI + GPIO with CS held across a frame.

use thiserror::Error;

pub type Pin = u8;

#[derive(Debug, Error)]
pub enum BusError {
    #[error("bus io: {0}")]
    Io(String),
    #[error("bus timeout")]
    Timeout,
    /// The transport is **gone**, not merely busy or slow: an unplugged USB
    /// adapter (libusb `NoDevice`) or a simulated board pulled out from under
    /// a running harness. Distinct from [`BusError::Io`] because the caller's
    /// response differs — the run stops touching the chip, says so, and waits
    /// for the transport to come back (AGENTS fact 48).
    #[error("transport disconnected: {0}")]
    Disconnected(String),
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

/// Runtime-selected transports (`[radio] backend` decides at startup, so the
/// radio is `Sx1262<Box<dyn LoraBus>>`).
impl LoraBus for Box<dyn LoraBus> {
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
