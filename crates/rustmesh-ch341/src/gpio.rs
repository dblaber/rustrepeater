//! UIO GPIO: shadow-dir/output pins and the legacy bit-bang helper.

use crate::device::Ch341;
use crate::error::Pin;
use crate::error::{Error, Result};

impl Ch341 {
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
        let data = self.uio_read()?;
        Ok(if pin < 8 {
            data[0] & (1 << pin) != 0
        } else {
            data[1] & (1 << (pin - 8)) != 0
        })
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
}
