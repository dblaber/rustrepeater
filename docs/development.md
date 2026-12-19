# Development

This page is for changing the code. If you run the daemon on a radio, start at
[`README.md`](../README.md).

The working record is [`AGENTS.md`](../AGENTS.md) and [`PLAN.md`](../PLAN.md):
numbered hardware findings, the reason each protocol constant is what it is, and
the order to diagnose a dead link. Read the fact your change rests on before you
change a driver or a codec. [`CONTRIBUTING.md`](../CONTRIBUTING.md) lists what to
read first.

## Build from source

Rust (stable) and libusb-1.0:

```sh
sudo apt-get install -y build-essential pkg-config libusb-1.0-0-dev   # Debian/Ubuntu
cargo build --release -p rr-daemon
cargo run -p rr-daemon -- run config/my.toml
```

With `npm` present, `crates/rr-daemon/build.rs` builds `ui/` and embeds the
dashboard in the binary; without it the API answers and the web routes explain
how to build the dashboard. The dashboard's map is the one part of a running
daemon that fetches from somewhere else: OpenStreetMap raster tiles
([`osm-tile-usage.md`](osm-tile-usage.md)).

## Repository layout

This checkout, the source of truth for both published repositories:

| Path | What |
|---|---|
| `crates/rustmesh-ch341` | CH341 USB transport: CS-bracketed stream ops, GPIO, device selection |
| `crates/rustmesh-sx1262` | the SX1262 driver on that transport |
| `crates/rustmesh-spidev` | `LoraBus` over `/dev/spidevX.Y` for SBC hats — never tested on hardware |
| `crates/rustmesh-sim` | an in-process pair of simulated SX1262s on a named medium (lab only) |
| `crates/rustmesh-airtime` | airtime, symbol timing, LDRO rule, duty budget |
| `crates/rustmesh-meshtastic` | radio frames: header codec, channel crypto, presets, signed adverts |
| `crates/rustmesh-meshcore` | radio frames: framing, group channels, signing and verifying adverts |
| `crates/rustmesh-radio` | board bring-up shared by daemon and CLI |
| `crates/rr-daemon` | the daemon: scan loop, relay policy, web API, MQTT publisher |
| `crates/rustmesh-cli` | `rmesh` |
| `crates/rustmesh-spike` | `rspike`, the lab notebook |
| `ui/` | the dashboard (Vite + React, no component kit), embedded at build time |

The published application repository holds only `crates/rr-daemon`, `ui/` and the
shared `docs/`, `container/` and `tools/` trees. The ten `rustmesh-*` crates live
in the library repository and arrive there as a tagged git dependency. See *The
published pair* below.

## Tests and hardware probes

```sh
sh tools/ci.sh                  # dashboard, fmt, clippy -D warnings, test, doc — what CI runs
cargo run -p rustmesh-spike     # full radio bring-up: expect 6x [PASS]
```

Codec, scheduler, config and API tests need no hardware, and the daemon runs
against simulated chips. The live graders answer what needs a counterparty —
`tools/mc-advert-oracle/check.sh` (does *MeshCore's* ed25519 accept our advert),
`tools/mqtt-smoke/run.sh` (the bus), `tools/mqtt-envelope-oracle/check.sh` (does
firmware's own schema parse our bytes). [`testing.md`](testing.md) indexes what
each harness answers and what it needs to run.

## Status

Phase 0–3 complete; Phase 4 (the web API and dashboard) landed. The receipts:

* Both protocols **received by a third party**: a Meshtastic bot on the private
  channel answered our node id; a MeshCore client rendered our text, and its app
  counted the two repeaters' copies as one; our signed advert put a new node in
  that app.
* **Our MeshCore relay witnessed by another node** — a third-party text, our
  stamped copy (`mode=0x20 irq=0x0001`), and a second node logging our stamp
  `path=7d`. Our forwarded copy is byte-identical in shape to the foreign
  repeaters' copies on this net.
* **On air**: `role = client`, MeshCore advert + relay + cross-slot repeat, the
  signed advert, a CAD-probe scanner decoding frames, and a live position
  broadcast, all verified with `[mc_relay] contention` on.
* **Offline**: codecs cross-validated against firmware and meshmonitor; 31
  protocol gaps audited against firmware and MeshCore source, cited to file and
  line ([`protocol-adherence.md`](protocol-adherence.md)).

What has not been done: a `[[radios]]` fabric on two physical boards, and the
`rustmesh-spidev` backend on real hardware (both verified offline; both
backlogged).

## The published pair

This checkout is one cargo workspace with all eleven crates as members, and it is
the single source of truth for the published pair. It is split on **provenance**:
the daemon's relay policy was read out of GPL firmware, so it is GPL, and a
permissive crate may not depend on a GPL one — so the ten permissive crates are
published as their own repository and the application consumes them as a
dependency of one tag.

Both published trees are **generated** from this one
(`tools/make-app-tree.py`, `tools/make-libs-tree.py`); do not hand-maintain a
copy of either. [`publishing.md`](publishing.md) is the record of how that split
works, and [`third-party-licenses.md`](third-party-licenses.md) is the per-crate
table.