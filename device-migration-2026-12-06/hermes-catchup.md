# rustrepeater — catch-up dump for a new session/host (2026-12-06)

Written so another AI session (or a human) can come up to speed in one read.
It points at the repo's own docs for depth; this file is the map, not the
territory.

## What it is

Linux LoRa repeater daemon, written from scratch in Rust (MIT OR Apache-2.0):
host-side SX1262 control over CH341 USB radios (MeshToad V3 boards, VID:PID
`1a86:5512`), speaking **both Meshtastic and MeshCore airframes from one
radio**, time-sliced across frequency/preset slots. Ships an axum REST +
websocket API and an embedded React dashboard (Vite + TS, served from the
binary — no separate web server), a companion socket for a CLI, an MQTT
publisher, a CAD-based spectrum survey mode, and a docker compose stack.

## Repos and where the code lives

- **Main repo**: `https://git.app.da4.org/dmb/rustrepeater.git` (self-hosted
  Gitea, `origin` of the working tree at `~/Projects/rustrepeater`). 200+
  commits, 2026-11-21 → present. Everything below is in it.
- **`references/`** (305 MB, **gitignored**, restore with
  `./scripts/get-references.sh` after a fresh clone/boot): pinned-SHA clones
  of the three GPL reference repos (`Meshtastic` firmware, `firmware`
  (openhop), `meshcore`) plus an openhop Python venv (`ohvenv`). **Never
  vendor GPL code into the tree** — those repos are researched as ideas only.
- **Sibling projects** (user-owned, authoritative references, ideas only):
  `~/Projects/corruptedmesh` (yaymesh client + meshmonitor gateway-side
  decrypt/decode reference) and `~/Projects/ramble` (Kotlin Meshtastic+
  MeshCore client).
- **No GitHub presence** — the only remote is the Gitea one. Issues/PRs are
  not used; work is tracked in `docs/TODO.md`.

## The documents that matter (read in this order)

1. **`AGENTS.md`** — the working-notes document. Read first. Contains the
   current-phase narrative, the command list, the code map, and **47
   verified hardware facts** (§"Verified hardware facts") that took hours to
   establish — do not re-derive them. Every fact is load-bearing; several
   supersede earlier wrong conclusions that are marked RETRACTED in place.
2. **`PLAN.md`** — design + roadmap + the full hardware-facts appendix
   (§1.3, where the AGENTS.md highlights live in long form) + MC air facts
   (§4) + open questions (§5) + risks (§6).
3. **`docs/TODO.md`** — operator-requested work in flight: what was asked,
   what the design must respect, what is blocked on the operator vs on us.
4. **`README.md`** — user-facing: usage, CLI, dashboard, MQTT, install
   (docker compose).
5. **`docs/low-level-radio.md`** — the long-form CH341/SX1262 behaviour doc.
   Read before touching `rr-ch341`/`rr-sx1262`/`rr-radio`; update it when you
   learn something new (probe it in `rr-spike` first).
6. **`docs/web-api.md`**, **`docs/mqtt.md`**, **`docs/containerization.md`**,
   **`container/README.md`** — endpoint reference, topic reference, container
   design + honest verification status, container runbook.

## Workspace layout (cargo workspace, 11 crates)

| Crate | Role |
|---|---|
| `rr-ch341` | libusb transport for the CH341 bridge (CS-bracketed 0xA8 stream framing, UIO GPIO) |
| `rr-sx1262` | the radio driver (opcode/IRQ constants, md-exact Get* framing, `wait_busy`) |
| `rr-radio` | board layer: `open_radio` (the *verified* bring-up — do not clean up), `enter_rx`, `tx_frame`, backend selection (ch341 / spidev / sim), `probe` |
| `rr-sim` | **lab-only** simulated SX1262 + shared in-process air (`backend = "sim"`); never auto-detected, emits no RF; models CAD, RX-Done gating, the fact-32 mode rules |
| `rr-core` | protocol-agnostic: airtime, dedup, priority TX queue |
| `rr-meshtastic` | MT 2.x air frames: header codec, rebroadcast verdicts (roles), channel crypto, modem presets, ports table |
| `rr-meshcore` | MC air frames: framing, packet-hash dedup, AES-128-ECB group channels, flood relaying, identity (ed25519 adverts), presets |
| `rr-daemon` | the daemon: scan loop (relay/monitor/survey), companion socket, web API (`web/`), embedded UI, fabric, MQTT publisher, replay harness |
| `rr-cli` | one-shot CLI: `mt-send`/`mc-send`, `mt-listen`/`mc-listen`, `ctl` (daemon socket), `devices`, `probe` |
| `rr-spike` | the lab notebook: bring-up probe printing `[PASS]`/`[FAIL]` steps + diagnostics (`--cad`, `--noise`, `--scan-probe`, …) |
| `rr-spidev` | SBC-hat backend (`/dev/spidev` + gpiochip); compiles, **never tested on hardware** |

`ui/` is the dashboard (Vite + React + TS, hand-rolled CSS, embedded by
`crates/rr-daemon/build.rs`). `tools/` holds the oracle/monitor/smoke
harnesses (`mc-advert-oracle`, `mc-node-watch`, `mqtt-smoke`,
`openhop-lab`). `examples/` under rr-daemon are committed configs (a test
parses and validates every one). `container/` is the docker seed + host files.

## State of play (as of 2026-12-06)

- **Phase 0–3 essentially complete.** TX and RX verified **on real air** on
  both airframes: Meshtastic relay decoded live LongFast traffic and a bot
  answered our ping addressed to our node id; MeshCore relayed third-party
  texts with `path=7d` witnessed by an independent node, and our signed
  advert put node `7d1b09` "rustrepeater bench" into the operator's MeshCore
  app. CAD scanning, LBT, dwell derivation, role-based rebroadcast delays,
  duty budgeting, the survey mode, MQTT publishing, the whole web dashboard
  (11 routes, PWA, light/dark themes, phone shell) — all landed and graded,
  much of it browser-verified over CDP.
- **Open items**: `rr-spidev` on real hardware (backlogged, no hat on the
  bench); the MQTT broker at `mqtt.patinhas.da4.org` closes every CONNECT
  without a CONNACK (blocked on the operator/broker side; publisher is
  graded against local mosquitto); the docker image has **never been built
  or run** (dev host's docker daemon was root/group-only — but compose
  renders cleanly and the base images are verified multi-arch amd64+arm64).
- **Hardware caveat**: the SX1262 modules are Chinese clones with real
  quirks (the 47 facts). The driver's bring-up sequence is *verified*, not
  canonical — "cleaning it up" has repeatedly broken working behaviour.

## The bench and its identity

- Dev host: Gentoo x86-64, CH341 on bus 3 (bus/address move on replug —
  the **port path** `3-2` is the stable selector; USB serial of the adapter:
  `20003089`).
- The running bench daemon: `./target/release/rustrepeater run
  config/bench-hw.toml`, web on `0.0.0.0:8099`, log `/tmp/ui/hw.log`.
  **The radio device is migrating to an ARM machine** (see
  `device-migration-2026-12-06/` for the capture: configs, both identity
  keys, adapter serial, advert timestamps, cutover procedure). The MeshCore
  identity is node `7d1b09`; the key IS the node — never lose it, never run
  two hosts as it at once.
- Live air facts: the local Meshtastic air is LongFast **906.875 MHz**
  (US bench — not openhop's stale 869.618); the local MeshCore net is the
  US standard preset **910.525 MHz SF7/62.5k, sync 0x1424, preamble 32,
  LDRO off** (its SF is a user setting that has changed under us — always
  print the slot a frame arrived on). Two live MeshCore repeaters share that
  net: path bytes `0xb4` (Corruptedstack Rep) and `0x35` (Deadc0de).

## Working rules (the ones that will bite a new session)

- `cargo fmt --all && cargo clippy --workspace` must stay clean;
  `cargo test --workspace` is green — but **never gate a commit on a piped
  test run** (`| tail` reports the last command's status; a compile error
  once landed on origin that way — check `${pipestatus[1]}`).
- Commit small, push to origin after every verified milestone (the user
  asked for regular pushes).
- After every verified featureset, **restart the bench daemon** so the
  operator sees the change (kill, `cargo build --release -p rr-daemon`,
  relaunch) — a merged-but-not-running feature reads as "did not land".
- Driver changes are only real when `rr-spike` still prints 6× `[PASS]` on
  hardware.
- Update AGENTS.md/PLAN.md whenever a hardware assumption changes; new chip
  knowledge gets probed in `rr-spike` first, then written down.
- Silence is never evidence (fact 21): "the air is quiet" requires proving
  you can hear something first (loopback or a peer-confirmed frame).
- The UI rule everything hangs on: **the page may only claim what the daemon
  told it** — no invented floors, no inferred state, unknown renders as an
  em dash.
- Keep todos updated as work progresses (operator's explicit ask).

## Quick commands

```sh
cargo run -p rr-spike                          # full bring-up; expect 6x [PASS]
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.toml   # RX only
cargo run -p rr-daemon -- monitor cfg.toml --seconds 3600                 # bounded capture
cargo run -p rr-cli -- ctl status              # daemon companion socket
cargo run -p rr-cli -- devices / probe         # radio presence + reset check
cargo run -p rr-daemon -- replay cfg.toml capture.hexl --relay            # offline inject->expect
cd ui && npm ci && npm run build               # dashboard bundle (embedded at daemon build)
docker compose --profile sim up -d --build     # lab profile, no hardware
```

## One-paragraph version

rustrepeater is a ground-up Rust LoRa repeater that drives clone SX1262
boards through CH341 USB bridges, relaying Meshtastic and MeshCore traffic
from one radio across time-sliced preset slots, with a verified-on-air TX
and RX path on both protocols, a full web dashboard (REST/WS API, embedded
SPA, PWA, MQTT uplink), and a docker compose deployment — built by an AI
session pair with the operator over ~2 weeks (2026-11-21 → 2026-12-06),
200+ commits, with the hardware knowledge captured as 47 numbered facts in
AGENTS.md/PLAN.md that must not be re-derived.