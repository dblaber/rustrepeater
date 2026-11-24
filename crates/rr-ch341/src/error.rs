//! Error type and pin alias for the CH341 transport.

use thiserror::Error;

/// GPIO pin numbers as seen by the UIO interface. In sync-serial mode these
/// map to physical pins: 0=CS0, 1=CS1, 2=CS2, 3=SCK, 5=MOSI, 7=MISO.
pub type Pin = u8;

#[derive(Debug, Error)]
pub enum Error {
    #[error("usb: {0}")]
    Usb(#[from] rusb::Error),
    #[error("no CH341 device found (vid={vid:04x} pid={pid:04x}): is it plugged in, and may this user claim it (udev/`dialout`)?")]
    NotFound { vid: u16, pid: u16 },
    #[error("{count} CH341 adapters are present, and this call did not say which one:\n{list}\n  pick one: --usb port=<port> or --usb bus:addr (rr-cli), [radio.usb] port/bus/address (daemon) — `rr-cli devices` prints all of it")]
    Ambiguous { count: usize, list: String },
    #[error("no CH341 adapter matched [{want}]; adapters present:\n{list}")]
    NoMatch { want: String, list: String },
    #[error("{msg}")]
    Detailed { msg: String },
    #[error("usb transfer timeout")]
    Timeout,
    #[error("short usb transfer (expected {expected}, got {got})")]
    ShortTransfer { expected: usize, got: usize },
    #[error("invalid pin {0} (must be 0..=15)")]
    BadPin(u8),
    #[error("bad device selector: {0}")]
    BadSelector(String),
}

impl Error {
    /// Keep this message and append a line of guidance (used when a selector
    /// still leaves more than one adapter standing).
    pub fn with_hint(self, hint: impl AsRef<str>) -> Self {
        Error::Detailed {
            msg: format!("{self}\n  hint: {}", hint.as_ref()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
