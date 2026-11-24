//! rustrepeater: multi-slot LoRa repeater for CH341/SX1262 radios.
//!
//! Modes: `run` (relay), `monitor` (RX dump), `tx-test` (transmit one
//! frame, then listen for its echo), `replay` (offline inject→expect
//! harness, no radio), `gen-frames` (write that harness's fixtures).

mod config;
mod engine;
mod neighbours;
mod replay;
mod server;
mod state;
mod txtest;

pub mod hex {
    pub fn encode(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}

use anyhow::Result;

const MODES: [&str; 6] = [
    "run",
    "monitor",
    "tx-test",
    "replay",
    "gen-frames",
    "devices",
];

const USAGE: &str = "\
usage: rustrepeater [mode] [args]
  run [config.toml]                        relay traffic (default mode)
  monitor [config.toml]                    RX dump only, no TX
  tx-test [config.toml]                    transmit one frame, listen for echo
  replay <config.toml> <script.hexl>       offline inject→expect harness
  gen-frames <config.toml> <script.hexl>   write that harness's fixtures
  devices                                  list radios and how to select them
  flags: --relay (replay with relay decisions armed), --help
         --usb <sel>   override [radio.usb]: 3:7 | port=3-2.4 | serial=ABC
         --spi <node>  use an SBC SPI radio (/dev/spidev0.0) — untested";

fn main() -> Result<()> {
    let mut relay_mode = false;
    let mut positional: Vec<String> = Vec::new();
    // Radio-selection overrides, applied to the config after it loads so the
    // bench can drive two adapters without editing two config files.
    let mut usb: Option<String> = None;
    let mut spi: Option<String> = None;
    let mut argv = std::env::args().skip(1);
    while let Some(a) = argv.next() {
        match a.as_str() {
            "--relay" => relay_mode = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--usb" | "--spi" => {
                let v = argv
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("{a} needs a value\n{USAGE}"))?;
                if a == "--usb" {
                    usb = Some(v);
                } else {
                    spi = Some(v);
                }
            }
            other if other.starts_with('-') => anyhow::bail!("unknown flag {other}\n{USAGE}"),
            _ => positional.push(a),
        }
    }
    // A leading mode word is optional ("rustrepeater monitor cfg.toml").
    let mode = positional
        .first()
        .filter(|a| MODES.contains(&a.as_str()))
        .cloned()
        .unwrap_or_else(|| "run".to_string());
    let rest: Vec<String> = if positional.first().is_some_and(|a| a == &mode) {
        positional[1..].to_vec()
    } else {
        positional
    };

    if mode == "devices" {
        return list_devices();
    }
    match mode.as_str() {
        "replay" | "gen-frames" => {
            if rest.len() < 2 {
                anyhow::bail!("{mode} needs <config.toml> <script.hexl>\n{USAGE}");
            }
            let cfg = config::load(std::path::Path::new(&rest[0]))?;
            let script = std::path::PathBuf::from(&rest[1]);
            if mode == "gen-frames" {
                return replay::gen(&cfg, &script);
            }
            let rep = replay::run(&script, cfg, relay_mode, &mut std::io::stdout())?;
            println!("{}", replay::summary(&rep));
            if rep.failed > 0 || rep.injected == 0 {
                std::process::exit(1);
            }
            Ok(())
        }
        _ => {
            let path = rest
                .first()
                .cloned()
                .unwrap_or_else(|| "rustrepeater.toml".into());
            let cfg = apply_overrides(config::load(std::path::Path::new(&path))?, &usb, &spi)?;
            match mode.as_str() {
                "monitor" => engine::relay_run(&cfg, true),
                "tx-test" => txtest::tx_test(&cfg),
                _ => engine::relay_run(&cfg, false),
            }
        }
    }
}
/// `[radio.usb]`/`[radio] backend` overrides from the command line.
fn apply_overrides(
    mut cfg: config::Config,
    usb: &Option<String>,
    spi: &Option<String>,
) -> Result<config::Config> {
    if let Some(sel) = usb {
        let m = rr_radio::parse_usb_selector(sel)?;
        cfg.radio.backend = "ch341".into();
        cfg.radio.usb.port = m.port;
        cfg.radio.usb.serial = m.serial;
        cfg.radio.usb.bus = m.bus;
        cfg.radio.usb.address = m.address;
        if m.vid.is_some() {
            cfg.radio.usb.vid = m.vid;
        }
        if m.pid.is_some() {
            cfg.radio.usb.pid = m.pid;
        }
    }
    if let Some(node) = spi {
        cfg.radio.backend = "spidev".into();
        cfg.radio.spi.device = node.clone();
    }
    if usb.is_some() || spi.is_some() {
        // The overrides can change the backend, so re-run the cross-field
        // checks (a --spi override still needs [radio.spi] pin lines).
        cfg.validate()?;
    }
    Ok(cfg)
}

/// What is plugged in, and the flag that selects each one.
fn list_devices() -> Result<()> {
    match rr_radio::list_adapters() {
        Ok(devs) if devs.is_empty() => {
            println!("no CH341 adapters visible (vid 1a86 pid 5512)");
            println!("  check `lsusb`, and that this user may claim the device (udev)");
        }
        Ok(devs) => {
            println!("CH341 adapters ({}):", devs.len());
            for (i, d) in devs.iter().enumerate() {
                println!("  {}. {d}", i + 1);
                println!(
                    "     config: [radio.usb] bus = {}, address = {}   or   port = \"{}\"",
                    d.bus, d.address, d.port
                );
                println!(
                    "     flag:   --usb {}:{}   or   --usb port={}",
                    d.bus, d.address, d.port
                );
                if let Some(s) = &d.serial {
                    println!("     flag:   --usb serial={s}");
                }
            }
            if devs.len() > 1 {
                println!("  note: bus/address move when a cable moves — prefer port");
            }
        }
        Err(e) => println!("CH341 enumeration failed: {e}"),
    }
    let (spi, chips) = rr_spidev::list_nodes();
    if spi.is_empty() {
        println!("\nno /dev/spidev* nodes (SPI backend unavailable on this host)");
    } else {
        println!("\nSPI radios (backend compiles; never run on hardware here):");
        for d in &spi {
            println!(
                "  --spi {}   (or [radio] backend = \"spidev\" device = \"{}\"",
                d.display(),
                d.display()
            );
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
