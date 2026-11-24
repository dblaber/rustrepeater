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

const MODES: [&str; 5] = ["run", "monitor", "tx-test", "replay", "gen-frames"];

const USAGE: &str = "\
usage: rustrepeater [mode] [args]
  run [config.toml]                        relay traffic (default mode)
  monitor [config.toml]                    RX dump only, no TX
  tx-test [config.toml]                    transmit one frame, listen for echo
  replay <config.toml> <script.hexl>       offline inject→expect harness
  gen-frames <config.toml> <script.hexl>   write that harness's fixtures
  flags: --relay (replay with relay decisions armed), --help";

fn main() -> Result<()> {
    let mut relay_mode = false;
    let mut positional: Vec<String> = Vec::new();
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--relay" => relay_mode = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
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
            let cfg = config::load(std::path::Path::new(&path))?;
            match mode.as_str() {
                "monitor" => engine::relay_run(&cfg, true),
                "tx-test" => txtest::tx_test(&cfg),
                _ => engine::relay_run(&cfg, false),
            }
        }
    }
}
