# rustrepeater

Multi-frequency LoRa repeater daemon for Linux. Drives USB LoRa radios
directly (MeshToad = CH341 USB→SPI bridge + E22-900M30S / SX1262) — no
intermediate MCU firmware. Targets both Meshtastic and MeshCore airframes
(as isolated networks) from one radio, with a CAD-based multi-slot
scan/repeat scheduler, later an axum WebUI.

Design, roadmap and — critically — the verified hardware findings live in
[PLAN.md](PLAN.md). Session guidance for AI assistants in
[AGENTS.md](AGENTS.md).

## Workspace

| Crate | Role |
|---|---|
| `rr-ch341` | libusb driver for the CH341 USB→SPI/GPIO bridge (stream mode + UIO bit-bang fallback) |
| `rr-sx1262` | SX1262 Semtech driver on a generic bus trait |
| `rr-core` | protocol-agnostic repeater engine: Meshtastic header codec, dedup, TX queue, airtime/duty budget |
| `rr-daemon` | the `rustrepeater` binary: `run` (relay) / `monitor` / `tx-test` |
| `rr-spike` | bring-up probe / hardware lab notebook; every known-good init sequence lives here |

## Quick start

```sh
cargo build
cargo run -p rr-spike          # full bring-up probe (reset/TCXO/FIFO/TX/RX)
cargo run -p rr-spike -- --tcxo   # DIO3 TCXO voltage sweep
cargo run -p rr-spike -- --modes  # mode/IRQ/error raw-stream diagnostics
cargo run -p rr-spike -- --scan   # opcode scan (chip identity / bus debugging)
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.toml
cargo run -p rr-daemon -- tx-test crates/rr-daemon/examples/config.toml
```

The probe needs the CH341 attached (VID `1a86:5512`) and permission to
claim it (udev rule or run once with elevated rights).

## Status

Phase 0 **complete**: single-radio bring-up verified on real hardware —
TX one-shot with TxDone IRQ, RX entry, FIFO integrity, oscillator/TCXO
requirements, and all CH341 quirks worked around in `rr-ch341`.

Phase 1 **code complete** (2026-11-22): single-slot Meshtastic LongFast
relay (`rr-daemon`) with dedup, airtime-budgeted TX queue and systemd
unit; TX verified on hardware. Live RX verification pending — the bench
antenna hears no traffic (openhop's driver hears none either).

## License

MIT OR Apache-2.0. No GPL dependencies; ideas (not code) were researched
from yaymesh/openhop/MeshCore sources, which are kept out of tree under
`references/` (gitignored).
