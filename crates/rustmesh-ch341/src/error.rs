//! Error type and pin alias for the CH341 transport.

use thiserror::Error;

/// GPIO pin numbers as seen by the UIO interface. In sync-serial mode these
/// map to physical pins: 0=CS0, 1=CS1, 2=CS2, 3=SCK, 5=MOSI, 7=MISO.
pub type Pin = u8;

#[derive(Debug, Error)]
pub enum Error {
    #[error("usb: {0}")]
    Usb(#[from] rusb::Error),
    /// The adapter was unplugged (or the hub/cable dropped it) while a
    /// transfer was in flight. Distinct from [`Error::Usb`] because the
    /// response is: a daemon must not keep hammering a handle that libusb
    /// reports gone — it stops, says so, and waits for the adapter to come
    /// back (AGENTS fact 48).
    #[error("usb adapter disconnected: {0}")]
    Disconnected(String),
    #[error("no CH341 device found (vid={vid:04x} pid={pid:04x}): is it plugged in, and may this user claim it (udev/`dialout`)?")]
    NotFound { vid: u16, pid: u16 },
    #[error("{count} CH341 adapters are present, and this call did not say which one:\n{list}\n  pick one: --usb port=<port> or --usb bus:addr (rmesh), [radio.usb] port/bus/address (daemon) — `rmesh devices` prints all of it")]
    Ambiguous { count: usize, list: String },
    #[error("no CH341 adapter matched [{want}]; adapters present:\n{list}")]
    NoMatch { want: String, list: String },
    #[error("{msg}")]
    Detailed { msg: String },
    /// This process cannot ask libusb anything, which is a different fact from
    /// "no adapter is plugged in": the answer to the first is about the host
    /// (a container without `/dev/bus/usb`, a sandbox), the answer to the second
    /// is about the cable. It also has to exist as a variant, because libusb's
    /// init failure arrives as a **panic** — see `enumerate::usb_devices`.
    #[error(
        "no USB access from this process: {0}. A container needs the device \
             granted (--device /dev/bus/usb, or device_cgroup_rules for c 189:*); \
             a host user may need the udev rule / `dialout` group."
    )]
    Unavailable(String),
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

/// Classify a libusb transfer error: a device libusb says is **gone** is not
/// a timeout and not a generic io error — it is an unplug, and the response
/// to an unplug is different from the response to a busy bus (stop, say so,
/// wait for the adapter to come back). Only `NoDevice`/`NotFound` earn the
/// classification: on some stacks a disconnect surfaces as `Io` too, and
/// mistaking a transient io failure for an unplug would throw away a live
/// handle for nothing.
pub fn classify_transfer(e: rusb::Error) -> Error {
    match e {
        rusb::Error::Timeout => Error::Timeout,
        rusb::Error::NoDevice | rusb::Error::NotFound => Error::Disconnected(
            "libusb reports the device is gone (NoDevice): unplugged, or the hub dropped it".into(),
        ),
        other => Error::Usb(other),
    }
}

pub type Result<T> = std::result::Result<T, Error>;
