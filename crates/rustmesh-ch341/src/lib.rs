//! Userspace driver for CH341 (PID 0x5512) USB-to-SPI bridges in sync-serial
//! mode: SPI stream transfers plus bit-banged GPIO on the CS/serial pins.
//!
//! See `device` for USB facts and lifecycle; `spi` for the CS-bracketed 0xA8
//! stream framing; `gpio` for UIO pins; `raw` for byte-exact lab replay;
//! `enumerate` for finding one adapter among several. The types that matter are
//! re-exported here for dependents; the modules themselves stay private.

mod device;
mod enumerate;
mod error;
mod gpio;
mod raw;
mod spi;

pub use device::{Ch341, DEFAULT_PID, DEFAULT_VID};
pub use enumerate::{known_id, list as list_devices, list_any, DeviceInfo, Selector, KNOWN_IDS};
pub use error::{Error, Pin, Result};
