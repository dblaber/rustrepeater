//! rustrepeater Phase-1 repeater: one CH341/SX1262, one Meshtastic slot.
//!
//! Modes: `run` (relay), `monitor` (RX dump), `tx-test` (transmit one
//! frame, then listen for its echo).

mod config;
mod engine;
mod server;
mod state;
mod txtest;

pub mod hex {
    pub fn encode(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}

use anyhow::Result;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = "run";
    let mut path = "rustrepeater.toml".to_string();
    for a in args.iter().skip(1) {
        match a.as_str() {
            "run" | "monitor" | "tx-test" => mode = a,
            "-h" | "--help" => {
                println!("usage: rustrepeater [run|monitor|tx-test] [config.toml]");
                return Ok(());
            }
            _ => path = a.clone(),
        }
    }
    let cfg = config::load(std::path::Path::new(&path))?;
    match mode {
        "monitor" => engine::relay_run(&cfg, true),
        "tx-test" => txtest::tx_test(&cfg),
        _ => engine::relay_run(&cfg, false),
    }
}
