//! Error type and pin alias for the CH341 transport.

use thiserror::Error;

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
