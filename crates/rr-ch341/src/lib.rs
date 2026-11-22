//! Userspace driver for CH341 (PID 0x5512) USB-to-SPI bridges in sync-serial
//! mode: SPI stream transfers plus bit-banged GPIO on the CS/serial pins.
//!
//! See [`device`] for USB facts and lifecycle; [`spi`] for the CS-bracketed
//! 0xA8 stream framing; [`gpio`] for UIO pins; [`raw`] for byte-exact lab
//! replay. Everything is re-exported here for dependents.

mod device;
mod error;
mod gpio;
mod raw;
mod spi;

pub use device::{Ch341, DEFAULT_PID, DEFAULT_VID};
pub use error::{Error, Pin, Result};
