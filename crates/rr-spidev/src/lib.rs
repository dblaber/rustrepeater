//! LoraBus backend for SX1262 radios wired straight to a Linux SBC header
//! (Raspberry Pi / Pi-class boards, RAK-style SPI hats): `/dev/spidevX.Y` for
//! the SPI stream plus `/dev/gpiochipN` lines for CS, RESET, BUSY and DIO1.
//!
//! # Status: UNTESTED ON HARDWARE
//!
//! Everything in this crate is written from the datasheet and the spidev /
//! gpio-cdev APIs. The bench only has CH341 adapters, so no code path here
//! has ever clocked a byte. The framing is deliberately identical to the
//! proven CH341 path (`rr-ch341::spi_frame`): clock the command bytes, one
//! status byte, then the payload, and return the payload — see
//! [`SpiBus::frame`]. Do not wire a real radio to this and conclude the chip
//! is dead before re-reading AGENTS.md §1.3: several verified facts there
//! (TCXO, RX-gain retention, the clone's 0-byte GetVersion) are
//! board-specific and may or may not apply to genuine Semtech silicon.
//!
//! # Pin model
//!
//! [`LoraBus`] speaks the MeshToad UIO pin numbers (0=CS, 1=RXEN, 2=NRST,
//! 4=BUSY, 6=DIO1). A spidev board has its own numbering, so [`SpiConfig`]
//! maps each logical pin to a gpiochip line, and a logical pin can be marked
//! *absent* (`None`) when the board does not wire it (many hats have no FEM
//! RXEN). Reads of an absent pin are an error — silently returning `false`
//! would turn a BUSY wait into a no-op and produce the exact "commands land
//! on deaf silicon" failure this project already spent days chasing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use gpio_cdev::{Chip, LineHandle, LineRequestFlags};
use rr_sx1262::{BusError, LoraBus, Pin};
use spidev::{SpiModeFlags, Spidev, SpidevOptions, SpidevTransfer};

/// Conservative default clock. The SX1262 takes 8 MHz; 1 MHz is well inside
/// spec for jumper wires and still far faster than the airframe needs.
pub const DEFAULT_SPEED_HZ: u32 = 1_000_000;

/// How to reach the radio over Linux device nodes.
#[derive(Debug, Clone)]
pub struct SpiConfig {
    /// e.g. `/dev/spidev0.0`.
    pub spidev: PathBuf,
    /// e.g. `/dev/gpiochip0`.
    pub gpio_chip: PathBuf,
    /// SPI clock in Hz (mode 0, MSB first).
    pub speed_hz: u32,
    /// Logical (MeshToad) pin → gpiochip line, or `None` when the board does
    /// not wire that signal. Pins missing from the map are treated as absent.
    pub pins: BTreeMap<Pin, Option<u32>>,
}

impl Default for SpiConfig {
    /// Nothing is wired, so nothing is guessed: driving an arbitrary header
    /// line is worse than refusing to start. Start from here (or
    /// [`Self::rak_hat`]) and set `reset`, `busy` and `irq` explicitly.
    fn default() -> Self {
        let mut pins = BTreeMap::new();
        pins.insert(0, None); // CS: the spidev node's own hardware CS
        pins.insert(1, None); // RXEN: hats have no controllable FEM
        pins.insert(2, None); // NRST
        pins.insert(4, None); // BUSY
        pins.insert(6, None); // DIO1
        Self {
            spidev: PathBuf::from("/dev/spidev0.0"),
            gpio_chip: PathBuf::from("/dev/gpiochip0"),
            speed_hz: DEFAULT_SPEED_HZ,
            pins,
        }
    }
}

impl SpiConfig {
    /// The wiring of a RAK2287-class SPI hat on a Raspberry Pi: NRST GPIO22,
    /// BUSY GPIO17, DIO0 GPIO27, CS on the controller's own line. Copy it and
    /// correct what differs — `gpioinfo` and the hat's pinout diagram are the
    /// authority here, not this function.
    pub fn rak_hat() -> Self {
        Self::default()
            .with_pin(2, Some(22))
            .with_pin(4, Some(17))
            .with_pin(6, Some(27))
    }

    /// Which required signals still have no line. Non-empty means [`SpiBus`]
    /// will refuse to read BUSY/IRQ, so callers should fail before opening.
    pub fn missing_required(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        for (pin, name) in [(2u8, "reset"), (4u8, "busy"), (6u8, "irq")] {
            if self.line_of(pin).is_none() {
                v.push(name);
            }
        }
        v
    }

    /// `/dev/spidev0.0` on `gpiochip0` with the given logical→line map.
    pub fn new(spidev: impl AsRef<Path>, chip: impl AsRef<Path>) -> Self {
        Self {
            spidev: spidev.as_ref().to_path_buf(),
            gpio_chip: chip.as_ref().to_path_buf(),
            ..Default::default()
        }
    }

    pub fn with_speed(mut self, hz: u32) -> Self {
        self.speed_hz = hz;
        self
    }

    /// Wire one logical pin to a gpiochip line (`None` = not present).
    pub fn with_pin(mut self, pin: Pin, line: Option<u32>) -> Self {
        self.pins.insert(pin, line);
        self
    }

    /// gpiochip line for a logical board pin, if it is wired at all.
    pub fn line_of(&self, pin: Pin) -> Option<u32> {
        *self.pins.get(&pin)?
    }
}

/// One open spidev device + the gpiochip lines it needs.
pub struct SpiBus {
    spi: Spidev,
    chip: Chip,
    lines: BTreeMap<Pin, (LineHandle, bool)>,
    cfg: SpiConfig,
}

impl SpiBus {
    pub fn open(cfg: SpiConfig) -> Result<Self> {
        let mut spi = Spidev::open(&cfg.spidev)
            .with_context(|| format!("opening {}", cfg.spidev.display()))?;
        let mut opts = SpidevOptions::new();
        opts.bits_per_word(8)
            .max_speed_hz(cfg.speed_hz.max(1))
            .lsb_first(false)
            .mode(SpiModeFlags::SPI_MODE_0);
        spi.configure(&opts.build())
            .context("configuring spidev (mode 0 / 8 bits / MSB first)")?;
        let chip = Chip::new(&cfg.gpio_chip)
            .with_context(|| format!("opening {}", cfg.gpio_chip.display()))?;
        Ok(Self {
            spi,
            chip,
            lines: BTreeMap::new(),
            cfg,
        })
    }

    /// Human-readable identity for startup logs (mirrors `Ch341::info`).
    pub fn describe(&self) -> String {
        let mut bits = Vec::new();
        for (pin, line) in &self.cfg.pins {
            if let Some(l) = line {
                bits.push(format!("{pin}->{l}"));
            }
        }
        format!(
            "spidev {} chip {} {} Hz [{}]",
            self.cfg.spidev.display(),
            self.cfg.gpio_chip.display(),
            self.cfg.speed_hz,
            bits.join(" ")
        )
    }

    fn line_no(&self, pin: Pin) -> Option<u32> {
        self.cfg.line_of(pin)
    }

    /// Requests the line once and keeps the handle (re-requests it if the
    /// caller switches direction, dropping the old handle first). Outputs are
    /// requested idle-high: driving CS or RESET low while other pins are set
    /// up would glitch the bus mid-command.
    fn request(&mut self, pin: Pin, output: bool) -> Result<(), BusError> {
        if self
            .lines
            .get(&pin)
            .is_some_and(|(_, was_output)| *was_output == output)
        {
            return Ok(());
        }
        self.lines.remove(&pin);
        let Some(line_no) = self.line_no(pin) else {
            return Err(BusError::Io(format!(
                "logical pin {pin} is not wired on this board ([radio.spi] pins)"
            )));
        };
        let flags = if output {
            LineRequestFlags::OUTPUT
        } else {
            LineRequestFlags::INPUT
        };
        let line = self
            .chip
            .get_line(line_no)
            .map_err(|e| BusError::Io(format!("gpiochip line {line_no}: {e}")))?;
        let handle = line
            .request(flags, u8::from(output), "rustrepeater")
            .map_err(|e| BusError::Io(format!("request line {line_no}: {e}")))?;
        self.lines.insert(pin, (handle, output));
        Ok(())
    }

    /// The kernel's own CS for the spidev node is used whenever the logical
    /// CS pin is not mapped to a header line; then CS needs no GPIO at all.
    fn cs_is_kernel(&self, cs: Pin) -> bool {
        self.line_no(cs).is_none()
    }
}

impl LoraBus for SpiBus {
    fn delay_ms(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn gpio_dir(&mut self, pin: Pin, output: bool) -> Result<(), BusError> {
        if self.line_no(pin).is_none() {
            // Un-wired optional signals (RXEN on most hats) are a no-op to
            // *configure*; only reads refuse (see gpio_read).
            return Ok(());
        }
        self.request(pin, output)
    }

    fn gpio_write(&mut self, pin: Pin, value: bool) -> Result<(), BusError> {
        if self.line_no(pin).is_none() {
            return Ok(());
        }
        self.request(pin, true)?;
        let v = u8::from(value);
        let (h, _) = self
            .lines
            .get_mut(&pin)
            .ok_or_else(|| BusError::Io(format!("pin {pin}: line not held")))?;
        h.set_value(v)
            .map_err(|e| BusError::Io(format!("write line {pin}: {e}")))
    }

    fn gpio_read(&mut self, pin: Pin) -> Result<bool, BusError> {
        if self.line_no(pin).is_none() {
            return Err(BusError::Io(format!(
                "logical pin {pin} is not wired: BUSY/IRQ reads cannot be faked"
            )));
        }
        self.request(pin, false)?;
        let (h, _) = self
            .lines
            .get_mut(&pin)
            .ok_or_else(|| BusError::Io(format!("pin {pin}: line not held")))?;
        h.get_value()
            .map(|v| v != 0)
            .map_err(|e| BusError::Io(format!("read line {pin}: {e}")))
    }

    /// One CS-bracketed frame: `out`, one status byte, `read_len` payload
    /// clocks — byte-for-byte the framing the CH341 path uses. CS is held low
    /// for the whole frame by doing it as a single `transfer()`: the kernel
    /// asserts the spidev node's CS for the duration of a transfer, and the
    /// SX1262 latches the command on the CS rising edge (PLAN §1.3-15), so a
    /// frame must never be split across transfers.
    fn frame(&mut self, cs: Pin, out: &[u8], read_len: usize) -> Result<Vec<u8>, BusError> {
        let clock_len = out.len() + if read_len > 0 { read_len + 1 } else { 0 };
        let mut buf = Vec::with_capacity(clock_len);
        buf.extend_from_slice(out);
        buf.resize(clock_len, 0x00);
        let mut rx = vec![0u8; clock_len];

        let manual_cs = !self.cs_is_kernel(cs);
        if manual_cs {
            self.gpio_write(cs, false)?;
        }
        let mut t = SpidevTransfer::read_write(&buf, &mut rx);
        let r = self
            .spi
            .transfer(&mut t)
            .map_err(|e| BusError::Io(format!("spidev transfer: {e}")));
        if manual_cs {
            self.gpio_write(cs, true)?;
        }
        r?;

        if std::env::var_os("RR_SPI_TRACE").is_some() {
            eprintln!("spi out={} read={read_len} in={}", hex(&buf), hex(&rx));
        }
        if read_len == 0 {
            return Ok(rx);
        }
        // rx[0..out.len()] is MISO while clocking the command; rx[out.len()]
        // is the status byte; the payload starts one byte later — the same
        // slice rr-ch341 hands back, so rr-sx1262 works unchanged.
        let off = out.len() + 1;
        if rx.len() < off + read_len {
            return Err(BusError::Io(format!(
                "short transfer: expected {clock_len} clocks, got {}",
                rx.len()
            )));
        }
        Ok(rx[off..off + read_len].to_vec())
    }
}

fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02X}"))
        .collect::<Vec<_>>()
        .concat()
}

/// What SPI/GPIO device nodes exist — the spidev half of `rr-cli devices`.
pub fn list_nodes() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let scan = |prefix: &str| -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir("/dev") else {
            return Vec::new();
        };
        let mut v: Vec<PathBuf> = rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(prefix))
            })
            .collect();
        v.sort();
        v
    };
    (scan("spidev"), scan("gpiochip"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_wires_nothing_and_reports_what_is_missing() {
        let c = SpiConfig::default();
        assert_eq!(c.speed_hz, DEFAULT_SPEED_HZ);
        assert_eq!(
            c.missing_required(),
            vec!["reset", "busy", "irq"],
            "nothing may be guessed"
        );
        assert_eq!(c.pins.get(&0).copied().flatten(), None, "kernel CS");
        assert_eq!(c.pins.get(&1).copied().flatten(), None, "RXEN unwired");
    }

    #[test]
    fn rak_hat_example_wires_the_three_required_lines() {
        let c = SpiConfig::rak_hat();
        assert!(
            c.missing_required().is_empty(),
            "{:?}",
            c.missing_required()
        );
        assert_eq!(c.pins.get(&2).copied().flatten(), Some(22));
        assert_eq!(c.pins.get(&4).copied().flatten(), Some(17));
        assert_eq!(c.pins.get(&6).copied().flatten(), Some(27));
        assert_eq!(c.pins.get(&0).copied().flatten(), None, "still kernel CS");
    }

    #[test]
    fn builder_overrides_device_chip_speed_and_pins() {
        let c = SpiConfig::new("/dev/spidev1.0", "/dev/gpiochip1")
            .with_speed(500_000)
            .with_pin(4, None)
            .with_pin(1, Some(24));
        assert_eq!(c.spidev, PathBuf::from("/dev/spidev1.0"));
        assert_eq!(c.gpio_chip, PathBuf::from("/dev/gpiochip1"));
        assert_eq!(c.speed_hz, 500_000);
        assert_eq!(c.pins.get(&4).copied().flatten(), None);
        assert_eq!(c.pins.get(&1).copied().flatten(), Some(24));

        // Starting from the hat example and *un*wiring BUSY: reads would have
        // to fake it, so BUSY shows up as missing again.
        let c = SpiConfig::rak_hat().with_pin(4, None);
        assert_eq!(c.missing_required(), vec!["busy"]);
        // A CS on a spare line is legal (manual CS) and stops nothing.
        let c = SpiConfig::rak_hat().with_pin(0, Some(8));
        assert_eq!(c.pins.get(&0).copied().flatten(), Some(8));
        assert!(c.missing_required().is_empty());
    }

    #[test]
    fn missing_device_nodes_error_instead_of_panicking() {
        let cfg = SpiConfig {
            spidev: PathBuf::from("/definitely/not/a/node"),
            gpio_chip: PathBuf::from("/definitely/not/a/node"),
            ..Default::default()
        };
        let e = SpiBus::open(cfg).err().expect("open must fail");
        assert!(e.to_string().contains("definitely"), "{e}");
    }

    #[test]
    fn node_scan_is_sane_on_any_linux() {
        let (spi, chips) = list_nodes();
        for p in spi.iter().chain(chips.iter()) {
            assert!(p.starts_with("/dev/"), "{}", p.display());
        }
    }
}
