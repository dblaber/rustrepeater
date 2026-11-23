//! rr-cli: one-shot MeshToad tools, everything via flags, runs and dies.
//!
//! Subcommands: `send` (one Meshtastic frame TX) and `listen` (slot-debug
//! RX dump). Future: repeatable multi-slot listening, MeshCore frames.

mod args;
mod ctl;
mod listen;
mod mcsend;
mod send;

use anyhow::Result;

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("send") => send::run(),
        Some("listen") => listen::run(),
        Some("mc-send") => mcsend::run(),
        Some("ctl") => ctl::run(),
        Some("-h") | Some("--help") | None => {
            println!(
                "rr-cli — one-shot MeshToad TX/RX tools (defaults: US LongFast)\n\
                 \n\
                 usage:\n\
                 \x20 rr-cli send    [flags] <text...>   transmit one frame and exit\n\
                 \x20 rr-cli listen  [flags]             dump/decrypt a slot, then exit\n\
                 \x20 rr-cli mc-send [flags] <text...>   MeshCore group-channel TX
\x20 rr-cli ctl    <cmd> [flags]           talk to the daemon socket\n\
                 \n\
                 rr-cli <cmd> --help for per-command flags"
            );
            Ok(())
        }
        Some(other) => {
            anyhow::bail!(
                "unknown command {other:?} — try: send | listen | mc-send | ctl (or --help)"
            )
        }
    }
}
