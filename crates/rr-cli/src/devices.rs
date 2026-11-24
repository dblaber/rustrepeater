//! rr-cli devices: what radios are reachable right now, and the exact
//! selector to pick each one. Two adapters on the bench makes "which one did
//! I just open?" a real question — bus/address move on every replug, so the
//! listing leads with the stable USB topology path.

use anyhow::Result;
use rr_radio::list_adapters;

pub fn run() -> Result<()> {
    let devs = list_adapters()?;
    if devs.is_empty() {
        println!("no CH341 adapters visible (vid 1a86 pid 5512)");
        println!("  check `lsusb`, and that this user may claim the device (udev)");
    } else {
        println!("CH341 adapters ({}):", devs.len());
        for (i, d) in devs.iter().enumerate() {
            println!("  {}. {d}", i + 1);
            println!(
                "     select with:  --usb {bus}:{addr}   or   --usb port={p}",
                bus = d.bus,
                addr = d.address,
                p = d.port
            );
            if let Some(s) = &d.serial {
                println!("     or:           --usb serial={s}");
            }
        }
        if devs.len() > 1 {
            println!("  note: bus/address change when a cable moves — prefer port=");
        }
    }

    let (spi, chips) = rr_spidev::list_nodes();
    if spi.is_empty() {
        println!("\nno /dev/spidev* nodes (SPI backend unavailable on this host)");
    } else {
        println!("\nSPI radios (backend is untested on hardware here):");
        for d in &spi {
            println!("  --spi {}", d.display());
        }
        println!(
            "  gpiochips: {}",
            chips
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    Ok(())
}
