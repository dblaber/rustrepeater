//! rmesh: one-shot MeshToad tools, everything via flags, runs and dies.
//!
//! Symmetric TX/RX per airframe: `mt-send`/`mc-send` and
//! `mt-listen`/`mc-listen` (generic `send` / `listen --protocol …` do the
//! same thing). Presets are the live-confirmed bench nets; every slot
//! parameter stays overridable.

mod args;
mod ctl;
mod devices;
mod echo;
mod listen;
mod mcadvert;
mod mcsend;
mod send;

use anyhow::Result;

const HELP: &str = "\
rmesh — one-shot MeshToad TX/RX tools (each run re-initialises the radio)

  TX  rmesh mt-send [flags] <text...>    Meshtastic frame  (alias: send)
  TX  rmesh mc-send [flags] <text...>    MeshCore group frame
  TX  rmesh mc-advert [flags]            MeshCore signed repeater advert
  RX  rmesh mt-listen [flags]            Meshtastic slot    (alias: listen)
  RX  rmesh mc-listen [flags]            MeshCore slot
      rmesh listen --protocol <mt|mc>    same, explicit
      rmesh ctl <status|packets|nodes|send|restart|shutdown>  the running daemon
      rmesh devices                      list radios + the flags that pick one
      rmesh probe                        the same, and check each radio answers

presets (all overridable by flags — see `rmesh <cmd> --help`):
  MT  906875000 Hz SF11 BW250 CR5 preamble 16 sync 0x24B4 LDRO off
  MC  910525000 Hz SF7  BW62.5 CR5 preamble 32 sync 0x1424 LDRO off
      (MeshCore region standard; an SF11 net is just --sf 11)

example:
  rmesh mc-listen --mc-secret 'dmb=<b64 secret>' --seconds 120";

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("send") | Some("mt-send") => send::run(),
        Some("mc-send") => mcsend::run(),
        Some("mc-advert") => mcadvert::run(),
        Some("listen") | Some("mt-listen") => listen::run(),
        Some("mc-listen") => listen::run_with(args::Proto::MeshCore),
        Some("ctl") => ctl::run(),
        Some("devices") => devices::run(),
        Some("probe") => devices::run_probe(),
        Some("-h") | Some("--help") | Some("help") | None => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => {
            anyhow::bail!(
                "unknown command {other:?} — try: mt-send | mc-send | mc-advert | mt-listen \
                 | mc-listen | listen | ctl | devices | probe (or --help)"
            )
        }
    }
}
