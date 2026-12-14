//! Presence detection for the `devices`/`probe` verbs: not "a USB device
//! appeared" but "a radio behind this bridge answers commands".
//!
//! Enumeration cannot tell you that the SX1262 is alive — a CH341 in the wrong
//! mode, a dead radio, or an SPI hat with BUSY unwired all look identical from
//! `lsusb`. The probe is `rspike`'s first three steps in ~150 ms and no
//! frequencies: reset, GetStatus, then the TCXO + SetStandby(XTN) nudge that
//! this clone ignores unless DIO3 powers the TCXO (§1.3-4). A mode that leaves
//! RC standby proves MISO is live and the oscillator runs.

use std::time::Duration;

use anyhow::{Context, Result};
use rustmesh_ch341::{Ch341, DeviceInfo};
use rustmesh_sx1262::{chip_mode, LoraBus, Sx1262};

use crate::{Backend, Ch341Bus, Pins, Radio};

/// What the device listing should show. Everything defaults to "the CH341
/// adapters, by their usual ids".
#[derive(Debug, Clone, Default)]
pub struct DeviceQuery {
    /// Every USB device on the host, annotated with [`DeviceInfo::family`],
    /// for when a board answers an id the defaults do not match.
    pub all_usb: bool,
    /// `--vid`/`--pid`: override the id filter instead of `1a86:5512`.
    pub vid: Option<u16>,
    pub pid: Option<u16>,
}

/// Adapters matching a [`DeviceQuery`] (`list_adapters` is the default query).
pub fn discover(q: &DeviceQuery) -> Result<Vec<DeviceInfo>> {
    let list = if q.all_usb {
        rustmesh_ch341::list_any()
    } else {
        rustmesh_ch341::list_devices(q.vid, q.pid)
    }
    // The cause stays typed: `anyhow!("enumerating USB: {e}")` flattens the
    // transport's error into a string and its class is gone (fact 48 learned
    // that in the other direction — "no USB here" and "no adapter matched" are
    // different answers, and a caller cannot tell them apart from prose).
    .map_err(|e| anyhow::Error::new(e).context("enumerating USB"))?;
    Ok(list)
}

/// Result of poking one radio.
#[derive(Debug, Clone)]
pub struct ProbeReport {
    /// What was opened (`bus 3 addr 3 port 3-2 …`, or the spidev node).
    pub adapter: String,
    /// The chip answered, and its oscillator came up.
    pub alive: bool,
    /// GetStatus right after the hardware reset.
    pub status_reset: u8,
    /// GetStatus after SetDio3Tcxo + SetStandby(XTN).
    pub status_xtal: u8,
    /// How to read the probe when it is not a clean yes.
    pub note: String,
}

impl std::fmt::Display for ProbeReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {} — status {:#04x} ({}) → {:#04x} ({})",
            self.adapter,
            if self.alive {
                "radio alive"
            } else {
                "NO RADIO"
            },
            self.status_reset,
            chip_mode(self.status_reset),
            self.status_xtal,
            chip_mode(self.status_xtal),
        )?;
        if !self.note.is_empty() {
            write!(f, "\n     {}", self.note)?;
        }
        Ok(())
    }
}

/// Probe the radio behind `backend` with the board's default pin map.
pub fn probe(backend: &Backend) -> Result<ProbeReport> {
    probe_with(backend, &Pins::default())
}

/// Probe with an explicit pin map (the daemon's `[radio] pins`). Opens the
/// transport, resets the radio, and reads the chip mode twice; it does not
/// touch frequency, PA or packet parameters, so it is safe to run on a board
/// that is already configured elsewhere — but it does claim the adapter, so it
/// cannot run while a daemon holds it.
pub fn probe_with(backend: &Backend, pins: &Pins) -> Result<ProbeReport> {
    let (mut bus, adapter): (Box<dyn LoraBus>, String) = match backend {
        Backend::Ch341(m) => {
            let dev = Ch341::open_selector(&crate::selector_of(m)).context("opening CH341")?;
            let name = dev.info().to_string();
            (Box::new(Ch341Bus { dev }), name)
        }
        Backend::Spi(cfg) => {
            let bus = rustmesh_spidev::SpiBus::open(cfg.clone())?;
            let name = bus.describe();
            (Box::new(bus), name)
        }
        Backend::Sim(cfg) => {
            // Probeable on purpose: the sim answers the same two status bytes a
            // healthy board does, which is what keeps `probe`'s classification
            // honest. The adapter string says SIMULATED so nobody misreads it.
            let bus = rustmesh_sim::open(cfg.clone())?;
            let name = bus.describe();
            (Box::new(bus), name)
        }
    };
    // RXEN (FEM RX enable) is irrelevant to a status read; drive it high so a
    // board that needs it for RX does not matter here, and ignore boards that
    // have no such line.
    let _ = bus
        .gpio_dir(pins.rxen, true)
        .and_then(|()| bus.gpio_write(pins.rxen, true));
    let mut radio: Radio = Sx1262::new(bus, pins.cs, pins.reset, pins.busy)
        .map_err(|e| anyhow::anyhow!("radio init: {e}"))?;

    radio.reset().context("hardware reset")?;
    let status_reset = radio.get_status().context("GetStatus after reset")?;
    // SetDio3Tcxo with the proven voltage code, then ask for XTAL standby.
    // On this clone the XTAL request is ignored unless the TCXO is powered
    // (§1.3-4), which is exactly why the probe does both.
    radio.raw_cmd(0x97, &[0x02, 0x00, 0x01, 0x40]).ok();
    std::thread::sleep(Duration::from_millis(100));
    let _ = radio.standby_xtal();
    std::thread::sleep(Duration::from_millis(15));
    let status_xtal = radio.get_status().context("GetStatus after XTAL")?;

    let (alive, note) = classify(status_reset, status_xtal);
    Ok(ProbeReport {
        adapter,
        alive,
        status_reset,
        status_xtal,
        note,
    })
}

/// Reads the two status bytes. `0x00`/`0xFF` means MISO never moved (nothing is
/// answering); a mode that leaves RC standby means the oscillator started, so
/// SetRx/SetTx would be honoured; a chip that answers but never leaves RC has a
/// TCXO that is not powered (§1.3-4) and would ignore every mode change.
fn classify(status_reset: u8, status_xtal: u8) -> (bool, String) {
    let stuck_bus = matches!(status_reset, 0x00 | 0xFF);
    let moved = (status_xtal & 0x70) != 0x20 || status_xtal != status_reset;
    if stuck_bus {
        (
            false,
            format!(
                "status read {status_reset:#04x} after reset: MISO is stuck — nothing is \
                 answering on this bus (radio not fitted, SPI wiring, or wrong CS)"
            ),
        )
    } else if !moved {
        (
            false,
            format!(
                "status stayed {status_xtal:#04x} ({}): the chip is alive but the \
                 oscillator did not start — DIO3 is not powering a TCXO, so SetRx/SetTx \
                 would be ignored too (§1.3-4)",
                chip_mode(status_xtal)
            ),
        )
    } else {
        (true, String::new())
    }
}

/// Probe one adapter from a [`discover`] listing, pinned by enumeration number
/// (which is valid because it was just read from the same enumeration).
pub fn probe_adapter(dev: &DeviceInfo) -> Result<ProbeReport> {
    probe(&Backend::Ch341(crate::usb_match_of(
        &rustmesh_ch341::Selector::for_device(dev),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Did the host refuse USB entirely, rather than answer "nothing matched"?
    /// A container that was not granted `/dev/bus/usb` is the first, and it is
    /// not a fact about adapters, so a test that asks about adapters has
    /// nothing to assert there. `discover` keeps the transport's error as a
    /// typed cause, so this is a downcast and not a string match.
    fn no_usb_access(e: &anyhow::Error) -> bool {
        matches!(
            e.downcast_ref::<rustmesh_ch341::Error>(),
            Some(rustmesh_ch341::Error::Unavailable(_))
        )
    }

    #[test]
    fn query_defaults_to_the_bridge_this_project_drives() {
        let q = DeviceQuery::default();
        assert!(!q.all_usb);
        assert_eq!((q.vid, q.pid), (None, None));
        // Whatever is plugged in, discovery must not fail, and an id nobody owns
        // must match nothing. Both halves need a host that answers libusb; on
        // one that does not, the print says which kind of skip this was.
        let with_vid = DeviceQuery {
            vid: Some(0xDEAD),
            ..Default::default()
        };
        match discover(&with_vid) {
            Ok(v) => assert!(v.is_empty(), "an unknown vid matches nothing"),
            Err(e) if no_usb_access(&e) => {
                eprintln!("SKIP query_defaults: {e}");
                return;
            }
            Err(e) => panic!("discovery with an unknown vid failed: {e}"),
        }
        let _ = discover(&q).expect("listing must work on a host with no radio");
    }

    #[test]
    fn a_moving_mode_means_a_live_radio() {
        // What the bench prints: RC standby after reset, XOSC after the nudge.
        let (alive, note) = classify(0x2A, 0x32);
        assert!(alive, "{note}");
        assert!(note.is_empty());
        // RX/TX/FS modes all count as "oscillator up" too.
        assert!(classify(0x2A, 0x50).0);
    }

    #[test]
    fn a_stuck_miso_is_reported_as_no_radio() {
        for dead in [0x00, 0xFF] {
            let (alive, note) = classify(dead, dead);
            assert!(!alive);
            assert!(note.contains("MISO is stuck"), "{note}");
        }
    }

    #[test]
    fn an_unpowered_tcxo_is_called_out_separately() {
        let (alive, note) = classify(0x2A, 0x2A);
        assert!(!alive, "no oscillator = no TX either");
        assert!(note.contains("TCXO"), "{note}");
    }

    #[test]
    fn report_display_shows_both_modes() {
        let r = ProbeReport {
            adapter: "spidev /dev/spidev0.0".into(),
            alive: true,
            status_reset: 0x2A,
            status_xtal: 0x32,
            note: String::new(),
        };
        let s = r.to_string();
        assert!(s.contains("radio alive"), "{s}");
        assert!(s.contains("STBY_RC") && s.contains("STBY_XOSC"), "{s}");
        assert!(!s.contains('\n'), "no note, no second line: {s}");
    }
}
