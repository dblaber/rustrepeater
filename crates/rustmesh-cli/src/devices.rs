//! rmesh devices / probe: what radios are reachable right now, the exact
//! selector that picks each one, and — with `--probe` — whether the SX1262
//! behind each bridge actually answers.
//!
//! Two things make this worth having on a bench. Bus/address move on every
//! replug, so the listing leads with the stable USB topology path; and USB
//! enumeration alone cannot tell a live radio from a bridge whose radio is
//! dead or fitted with the wrong mode, which is what `--probe` settles in
//! about 200 ms per adapter.

use anyhow::Result;
use rustmesh_radio::{probe, probe_adapter, DeviceInfo, DeviceQuery, DEFAULT_PID, DEFAULT_VID};

const USAGE: &str = "\
usage: rmesh devices [flags]                 (alias: rmesh probe = --probe)
  --vid <hex>        id filter, default 0x1a86   (for bridges we do not default to)
  --pid <hex>        id filter, default 0x5512
  --all-usb          list every USB device, annotating the CH34x family ids
  --probe            open each radio and confirm it answers (~0.2 s per adapter)
  --spi <node>       also probe this SPI radio             (/dev/spidev0.0)
  --spi-chip <path>  gpiochip for --spi                    (default: /dev/gpiochip0)
  --spi-hz <n>       SPI clock for --spi                   (default: 1000000)
  --pins <list>      --spi pin map: reset=22,busy=17,irq=27[,cs=..][,rxen=..][,en=12;13]
                     (en= is the FEM enable list, semicolon-separated — the
                     RAK13302's SKY66122 needs en=12;13 on slot 1)

`--usb`/`--freq`-style flags belong to the other verbs; this one only lists.
Note --probe claims each adapter for a moment, so it fails on a radio a running
daemon already holds.";

pub fn run() -> Result<()> {
    run_inner(false)
}

/// `rmesh probe` — same listing, probing on by default.
pub fn run_probe() -> Result<()> {
    run_inner(true)
}

fn run_inner(probe_by_default: bool) -> Result<()> {
    let valueless = ["--probe", "--all-usb"];
    let with_value = [
        "--vid",
        "--pid",
        "--spi",
        "--spi-chip",
        "--spi-hz",
        "--pins",
    ];
    let a = crate::args::parse(&valueless, &with_value, USAGE)?;
    let do_probe = a.has("--probe") || probe_by_default;

    let q = DeviceQuery {
        all_usb: a.has("--all-usb"),
        vid: a.flag("--vid").as_deref().map(hex16).transpose()?,
        pid: a.flag("--pid").as_deref().map(hex16).transpose()?,
    };
    // What a listing without --all-usb is implicitly matched against; drives
    // the "this one is a radio bus" annotation.
    let want = (q.vid.unwrap_or(DEFAULT_VID), q.pid.unwrap_or(DEFAULT_PID));

    match rustmesh_radio::discover(&q) {
        Err(e) => println!("USB: enumeration failed: {e}"),
        Ok(list) if list.is_empty() => {
            println!("USB: no devices matched {}", want_label(&q, want));
            println!("  (a CH341 in serial mode answers a different pid — try --all-usb)");
        }
        Ok(list) => {
            let mut list = list;
            // Recognised ids first: on a laptop the unknown ones are a webcam.
            list.sort_by_key(|d| (d.family.is_none(), d.bus, d.address));
            println!(
                "USB {} ({}):",
                if q.all_usb {
                    "every device"
                } else {
                    "adapters"
                },
                want_label(&q, want)
            );
            for (i, d) in list.iter().enumerate() {
                println!("  {}. {d}", i + 1);
                if let Some(f) = d.family {
                    println!("     id:   {f}");
                }
                // With no id filter, only the bridge we can actually drive gets
                // a "use this" hint (and a probe).
                let drivable = if q.all_usb {
                    (d.vid, d.pid) == want
                } else {
                    true
                };
                if drivable {
                    println!(
                        "     use:  --usb {}:{}   or   --usb port={}",
                        d.bus, d.address, d.port
                    );
                    if let Some(s) = &d.serial {
                        println!("           --usb serial={s}");
                    }
                }
                if do_probe && drivable {
                    match probe_adapter(d) {
                        Ok(r) => println!("     probe: {r}"),
                        Err(e) => println!("     probe: failed — {e}"),
                    }
                }
            }
            let radios = list.iter().filter(|d| is_want(d, want)).count();
            if list.len() > radios {
                println!(
                    "  note: {} other device(s) here are not radios; only {} is driven \
                     by the ch341 backend",
                    list.len() - radios,
                    hex_pair(want)
                );
            }
            if radios > 1 {
                println!("  note: bus/address move when a cable moves — prefer port=");
            }
        }
    }

    list_spi(&a, do_probe)?;
    Ok(())
}

/// SPI nodes and gpiochips, with whether we may actually open them: a node
/// that exists but is root-only is not a usable radio, and the spidev backend
/// has never been run here at all.
fn list_spi(a: &crate::args::Args, do_probe: bool) -> Result<()> {
    let spi = rustmesh_spidev::list_spi_nodes();
    if spi.is_empty() {
        println!("\nSPI: no /dev/spidev* nodes — no SPI radio can be attached here");
    } else {
        println!("\nSPI nodes ({}):", spi.len());
        for n in &spi {
            println!("  {}{}", n.path.display(), suffix(n));
        }
        println!("  select with --spi <node> (backend untested on hardware here)");
    }

    let chips = rustmesh_spidev::list_gpio_chips();
    if !chips.is_empty() {
        println!("gpiochips ({}):", chips.len());
        for c in &chips {
            println!(
                "  {}  {}{}",
                c.path.display(),
                c.hint.as_deref().unwrap_or("?"),
                match &c.error {
                    Some(e) => format!("  — cannot open: {e}"),
                    None => String::new(),
                }
            );
        }
    }

    if let Some(node) = a.flag("--spi") {
        // Same builder the TX/RX verbs use, so a half-configured hat reports
        // the lines it is missing instead of clocking blind.
        print!("probing --spi {node}: ");
        match crate::args::spi_backend(a, &node).and_then(|b| probe(&b)) {
            Err(e) => println!("failed — {e}"),
            Ok(r) => println!("{r}"),
        }
    }
    let _ = do_probe;
    Ok(())
}

fn suffix(n: &rustmesh_spidev::NodeInfo) -> String {
    let hint = n
        .hint
        .as_deref()
        .map(|h| format!("  {h}"))
        .unwrap_or_default();
    let err = n
        .error
        .as_deref()
        .map(|e| format!("  — cannot open: {e}"))
        .unwrap_or_default();
    format!("{hint}{err}")
}

fn is_want(d: &DeviceInfo, want: (u16, u16)) -> bool {
    (d.vid, d.pid) == want
}

fn want_label(q: &DeviceQuery, want: (u16, u16)) -> String {
    if q.all_usb {
        "no id filter".to_string()
    } else {
        hex_pair(want)
    }
}

fn hex_pair((vid, pid): (u16, u16)) -> String {
    format!("{vid:#06x}:{pid:#06x}")
}

fn hex16(s: &str) -> Result<u16> {
    let s = s.trim();
    let digits = s.strip_prefix("0x").unwrap_or(s);
    u16::from_str_radix(digits, 16).map_err(|e| anyhow::anyhow!("--vid/--pid {s:?}: {e}"))
}
