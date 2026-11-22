# rustrepeater — Plan

Multi-frequency LoRa repeater daemon for Linux in Rust. Drives USB LoRa radios
(MeshToad-class) directly from userspace — raw LoRa frame control, no meshtasticd
in the loop — relaying for **Meshtastic** and **MeshCore**, multiple radios and
multiple slots per radio, with a web UI.

References studied:
- `/home/dmb/Projects/yaymesh-firmware` ("YayRF") — Rust, GPL-3.0-or-later.
- `/home/dmb/Projects/openhop_repeater` — Python MeshCore repeater daemon.
- `/home/dmb/Projects/corruptedmesh` — yaymesh client + meshmonitor
  (gateway-side Meshtastic decrypt/decode reference; crypto cross-validated
  against it, §1.3-14).
- `/home/dmb/Projects/ramble` — Kotlin Multiplatform Meshtastic+MeshCore
  chat client (pairs with yaymesh); client-side framing/handshake for both
  protocols. Ideas only.

---

## 1. What the references give us

### 1.1 YayRF (yaymesh-firmware) — the protocol brain, reusable almost as-is

A `no_std`/`no_alloc` workspace built around a hardware-agnostic event engine:

- `crates/yayrf-core/src/engine.rs` — `Engine` state machine. Input `Event`
  (`RxPacket{bytes,rssi,snr_x4}`, `TxDone{airtime_ms}`, `TxBusy{bytes}`,
  `Timer`, `CliLine`, `BootLoaded`), output `Action`
  (`Tx`/`TxForce` (CAD first), `SetTimer`, `SetRadio(RadioParams)`,
  `CliReply`, `Persist`, `Erase`, `Reboot`) — `types.rs:45-106`.
  `yayrf-sim` drives this exact interface with a virtual world; a Linux shell can
  drive it with real radios the same way.
- **Multi-slot** (`multi.rs`): up to `MAX_SCAN = 3` logical slots share one radio
  (freq + BW/SF/CR + protocol MeshCore|Meshtastic each). One radio time-slices:
  CAD-scan slots, dwell/receive on a hit. **Packets are relayed only onto the
  slot they arrived on** (slot isolation), one device identity, `@N` CLI prefix.
  Defaults: MeshCore `910.525 MHz BW62.5 SF7 CR5`; Meshtastic LongFast
  `906.875 MHz BW250 SF11 CR5`.
- `radio.rs`: `RadioParams` validation (BW 7800..500000, SF 5..12, CR 5..8),
  MeshCore preamble rule (32 symbols if SF<=8 else 16), symbol/airtime math,
  `plan_cad` CAD symbol planning, LDRO.
- `txsched.rs`: priority TX queue (16 deep), per-window airtime budget
  (`WINDOW_MS = 1h`), CAD retry/backoff (`CAD_FAIL_MAX_MS = 4s`), flood vs direct
  priority.
- Complete **MeshCore** stack: packet/hash/seen-ring dedup (`meshcore/`:
  8-byte hashes, `MAX_SEEN = 160`), flood loop-detect modes off/minimal/moderate/
  strict, regions + HMAC transport codes (`region.rs`), adverts (repeater type),
  admin/CLI auth, AES-128-ECB+HMAC envelope crypto, XEdDSA.
- Complete **Meshtastic** router stack (`meshtastic/`): 16-byte LoRa header,
  239-byte payload, id-history dedup (`history.rs`, CAPACITY 128, 6 relayers),
  next-hop + infra tables with TTL/decay (`tables.rs`), role rules
  (`is_infra`: ROUTER/ROUTER_LATE/CLIENT_BASE), channel PSK expansion incl.
  default LongFast key (`crypto/meshtastic.rs`), minimal no-alloc proto3 codec
  (`pb.rs`).
- `yayrf-sx1262/`: SX126x driver written against **embedded-hal 1.0** traits
  (works on Linux via `linux-embedded-hal` spidev/gpiod, or a custom CH341
  adapter).

**Lesson:** we do not need to write Meshtastic/MeshCore relay logic, crypto, or
scheduling from scratch. Reuse `yayrf-core` (+ `yayrf-sx1262` behind an HAL
adapter). License is **GPL-3.0-or-later** → rustrepeater inherits that choice
(see Open Questions).

### 1.2 openhop_repeater — the Linux product shape

Python asyncio daemon (MeshCore-only; low-level code in closed-to-this-repo pip
pkg `openhop_core`), but its Linux integration patterns are exactly what we need
to copy:

- **Radio backends** (`repeater/modem_config.py`, `config.yaml.example:435-570`):
  `sx1262` (RPi spidev+GPIO), **`sx1262_ch341`** (CH341 USB→SPI, pins on CH341
  GPIO 0-7, user-space **libusb**, multi-adapter selection by USB
  `vid/pid/bus/address/serial`), `kiss` (serial KISS modem), `modem_tcp`,
  `modem_usb`, `null`.
- **Multi-radio "fabric"** (`radios[]` list + `fabric.tx_mode: default|sticky|
  bridge`) — including two MeshToads on *different frequencies* (their example:
  869.618 + 864.200 MHz backhaul). This is the openhop analog of "rx/tx on
  multiple frequencies".
- MeshCore flood loop-detect, dedup TTL, neighbor links, airtime/duty tracking,
  sensors/GPS, SQLite packet archive, RRD metrics.
- **WebUI**: React SPA served by the daemon, ~95 REST endpoints + OpenAPI
  contract + WebSocket live packets; setup wizard w/ serial/USB discovery; JWT
  auth; config editor that writes the YAML.
- Deploy: Docker + systemd, non-privileged user in `dialout/gpio/spi` groups.

### 1.3 MeshToad (verified facts)

NULLHOP/MtnMesh **MeshToad V1–V3** = **CH341 USB→SPI bridge + E22-900M30S
(SX1262 + 1 W PA + LNA, 902-926 MHz SAW-filtered)**, onboard EEPROM (used by
meshtasticd 2.6.5+ for autoconfig). No MCU mesh firmware: the **host drives the
SX1262 directly**. Sold explicitly for `meshtasticd` *and* `pyMC_Repeater`
(openhop's predecessor). "Other USB LoRa radios meshtastic supports" = same
class: CH341/MeshStick, RPi-native SPI hats (RAK etc. via SPI), plus (later) any
ESP32 running a **KISS modem** firmware over serial.

#### Verified on real hardware (rr-spike, amd64 dev host, 2026-11)

Full bring-up passing on this host: reset, TCXO, FIFO round-trip, **TX
one-shot TxDone**, RX entry. Hard-won facts (all baked into the crates):

1. **CH341 stream LSB glitch (host-specific)**: on the dev host, 0xA8 stream
   writes present the first byte's LSB as 0 to the chip → all odd-LSB
   opcodes (0x01, 0x0D, 0x1D, 0x89, 0x8B, 0x95, 0x97, 0x9D…) silently
   execute as even opcodes. Fix: `Ch341Bus::frame` bit-bangs any odd opcode
   via UIO GPIO, streams the rest. (openhop suffers the same bug here; its
   "working" setup on this host silently skips calibration for this reason.)
2. **Read alignment**: stream MISO returns header+1 filler; *unaddressed*
   reads (GetIrqStatus 0x12, GetErrorStatus 0x17) return data **two bytes
   later again** — request len+4, take [2..4]. Addressed reads use the
   +1 slice.
3. **Mode decode is `status & 0x70`** (bits 6:4), not bit5: 0x20 STBY_RC,
   0x30 STBY_XOSC, 0x40 FS, 0x50 RX, 0x60 TX.
4. **TCXO (SetDio3Tcxo 0x97, 1.8 V code 0x02) is mandatory** on this board:
   without it the SX1262 silently ignores SetTx/SetRx/Standby(XTN). Needs
   ~100 ms settle before RF modes work.
5. **Skip radio calibration entirely** (Calib 0x89 / CalibImage 0x98): on
   this unit they fail (RC13M/IMG device errors) and abort TX; openhop
   never actually runs them (see 1) and works. Do calibration
   opportunistically, never gate TX on it.
6. **Do not SPI-read IRQ/status while in RX mode** — returns garbage;
   check mode bits, read IRQ from standby only.
7. SX1262 IRQ map: TxDone=0x0001, RxDone=0x0002, Timeout=0x0200.
8. GetVersion (0x01) is not implemented on this chip — use GetStatus mode
   bits for presence detection.
9. **RX LNA gain register 0x08AC resets to the power-saving value (0x94)
   whenever the chip leaves RX** — the front end is effectively deaf. Write
   boosted gain 0x96 + the retention sequence (reg 0x029F = 01 08 AC) before
   *every* SetRx. openhop/LoRaRF re-applies it inside `request()`; the driver
   does it inside `set_rx()`. Also apply the RC64 sensitivity errata
   (reg 0x08B5 |= 0x01) once in bring-up.
10. Local mesh runs **EU_868, Meshtastic 2.6 LongFast = 869.618 MHz**
    SF11/250/CR5 (not the old 869.525 centre, and not US 906.875).
13. **Bench E22 module is not genuine SX1262 behavior**: measured TX-airtime
    ladders show it runs SF = (SetModulationParams byte − 1); write SF byte+1
    for true SF. Verified: SF11/255B measured 4018−310(USB poll)≈3708 ms =
    formula 3697. BW byte map otherwise standard (0x04=125k, 0x05=250k,
    0x06=500k; ladders measured via rr-spike --airtime RR_BW_BYTE/RR_SF_BYTE).
    Driver: `Sx1262::sf_bias` + `[radio] sf_bias = 1` in configs.
14. Channel crypto is byte-exact cross-validated: rr-core AES-128/256-CTR +
    XOR channel hash + `Data` protobuf match Node.js `createCipheriv`
    (gateway-side impls, per corruptedmesh/meshmonitor reference) on live
    frames — "no gateway heard my TX" is range, not crypto. Monitor
    decrypts configured channels on RX.
12. RX on the dev bench hears nothing even via openhop's own driver
    (cross-checked 2026-11-22 on US 906.875 LongFast: both stacks, 90 s,
    zero real packets; the only IRQs are the RX-timeout flag carrying
    stray 0x63 bits — TxDone|RxDone|HdrErr|CrcErr always arrive glued to
    Timeout, worth a follow-up look at the unaligned IRQ read after
    timeout). Bench is in the **US** (openhop's checked-in 869.618 config
    is stale); RF is quiet at the bench ⇒ antenna placement. Needs an
    antenna check or a second TX node for live RX verification.

---

## 2. What "multiple frequencies" means here — operating models

1. **Slot scanning (YayRF model)** — one radio hops between ≤3 freq/protocol
   slots via CAD; relays only within a slot. Cheap: 1 MeshToad serves
   MeshCore + Meshtastic.
2. **Multi-radio fabric (openhop model)** — N radios, eachRX/TX on its own
   frequency **simultaneously** (true N×freq, e.g. MeshToad pair = same network
   on two freqs = **frequency-shift repeater**; or Meshtastic + MeshCore
   dedicated radios). New relay policy in our fabric layer: bridges between
   slots/radios are **explicit config**, default-isolated like YayRF.
3. Optional later: KISS modem backends and meshtasticd/TCP companion injection.

## 2.1 Meshtastic + MeshCore together

- Separate networks (slot/radio isolation) — the model both references use;
  achievable with reused yayrf-core logic. **This is v1.**
- App-layer MT↔MC bridge (bridged room/bot) — needs both crypto identities and
  is a feature, not a repeater; stretch goal, separate plugin.
- L2 bridge impossible (framing/crypto/signatures differ).

---

## 3. Architecture

```
web (axum: REST + WS + static SPA)      cli (local)      mqtt (later)
        │ serde commands/events                    │
        ▼                                          ▼
┌────────────────────────────────────────────────────────┐
│                    supervisor (tokio)                   │
│  config mgmt (TOML, hot-reload) · metrics · log ring   │
│                                                        │
│  Fabric: bridge policy between endpoints, cross dedup  │
│  ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  │
│  │ RadioTask #1 │  │ RadioTask #2 │  │ KISS/serial  │  │  (later)
│  │ Engine       │  │ Engine       │  │ (later)      │  │
│  │ (yayrf-core, │  │ (yayrf-core, │  └──────────────┘  │
│  │  ≤3 slots)   │  │  ≤3 slots)   │                    │
│  │ yayrf-sx1262 │  │ yayrf-sx1262 │                    │
│  │  ↓ adapter   │  │  ↓ adapter   │                    │
│  └──────┬───────┘  └──────┬───────┘                    │
│    sx1262-ch341       sx1262-spidev                    │
│    (libusb)           (linux-embedded-hal)             │
└────────────────────────────────────────────────────────┘
```

- One OS task per radio; `Engine` is synchronous & single-threaded per radio —
  no interior mutability; fabric messages via `tokio::mpsc`.
- RX path: DIO1 IRQ → read SX1262 FIFO → `Event::RxPacket` → Actions → TxQueue
  → CAD+TX with airtime budget (all yayrf-core).
- Fabric hop between radios = re-inject into peer engine's TX queue through the
  appropriate slot's protocol rules (Meshtastic flood relay semantics preserved,
  hop_start/hop_limit per Meshtastic repeater rules; cross-radio dedup via
  shared id cache when radios share a network).
- Timing risk: CAD/BUSY polling on a preemptive Linux box — measure, and if
  kernel GPIO/IRQ latency is too high for CH341 GPIO (it will be — CH341 GPIO is
  polled over USB), fall back to **busy-pin polling inside the radio task** at
  100–500 µs with busy-wait + `SCHED_FIFO`; openhop lives with the same
  constraint.

### Crates (workspace `rustrepeater`)

| crate | role |
|---|---|
| `rr-core` | glue: fabric, bridge policy, shared dedup, metrics structs |
| `rr-radio-sx1262` | re-export/vendor `yayrf-sx1262` w/ Linux HAL adapters |
| `rr-backend-ch341` | libusb CH341 SPI+GPIO (vid/pid/bus/addr select) |
| `rr-backend-spidev` | linux-embedded-hal backend (RPi hats etc.) |
| `rr-backend-kiss` | KISS serial modem (stretch) |
| `rr-daemon` | tokio supervisor, config, web (axum+ws), cli |
| `rr-web` | SPA (leptos or react, TBD) |
| upstream deps | `yayrf-core`, `yayrf-sim` (tests), path dep or vendored |

### Config sketch (`/etc/rustrepeater/config.toml`)

```toml
[device]
name = "rustrepeater"
role = "router"            # meshtastic role; meshcore advert type repeater

[[radio]]
id = "local"
backend = "ch341"          # ch341 | spidev | kiss | null
usb = { vid = 0x1a86, pid = 0x5512, bus = 1, address = 5 }  # or spidev = "/dev/spidev1.0"
pins = { cs = 0, reset = 1, busy = 2, irq = 3 }             # ch341 gpio numbers
tx_power_dbm = 22

[[radio.slot]]
name = "mc-us"
protocol = "meshcore"
freq = 910_525_000; bw = 62_500; sf = 7; cr = 5

[[radio.slot]]
name = "longfast"
protocol = "meshtastic"
freq = 906_875_000; bw = 250_000; sf = 11; cr = 5
psk_b64 = "..."            # or psk = "default"

[[radio]]
id = "link"
backend = "ch341"
usb = { bus = 1, address = 8 }
[[radio.slot]]
name = "shift"
protocol = "meshtastic"
freq = 915_000_000; bw = 250_000; sf = 11; cr = 5

[[bridge]]                 # explicit cross-radio/slot relays (default: none)
a = "local/longfast"
b = "link/shift"

[duty]
window_s = 3600
budget_pct = 30            # per-slot airtime budget

[web]
listen = "0.0.0.0:8080"
```

Persisted state (yayrf-core `Persist` records → LSM-free flat files under
`/var/lib/rustrepeater/<radio>.state`), plus SQLite packet log + neighbor table
for the UI (openhop pattern).

---

## 4. Roadmap

**Phase 0 — decisions & spike (blocked on user, see §5)**
- CH341 spike: libusb init → SX1262 `ReadRegister(0x032F...)`/version read,
  TX→loopback RX of own frame, IRQ/BUSY latency measurements. Two-adapter
  concurrent-open test (USB bandwidth: SPI polled-over-USB, keep ≤~1 MHz equiv.).

**Phase 1 — single MeshToad, single Meshtastic slot** *(in progress 2026-11-22)*
- Clean-room `rr-core` (header codec, dedup, TX queue, airtime/duty budget) +
  `rr-daemon` (config, bring-up, run/monitor/tx-test, systemd unit example).
  TX verified on hardware (TxDone); RX path parity-checked against openhop but
  not yet verified live — bench hears zero traffic (see §1.3-11).
- Vendored/dep `yayrf-core` engine loop in a tokio task; config load; LongFast
  RX: decode 16-byte header, dedup history, relay; TX queue w/ CAD + airtime
  budget; systemd unit. **Exit: it repeats LongFast.** (clean-room decision
  supersedes yayrf-core vendoring: MIT/Apache-2.0 only.)

**Phase 2 — multi-slot single radio (YayRF parity)**
- Slot scan (CAD dwell), MeshCore slot (adverts, flood relays, seen-ring,
  loop-detect, regions), PSK config, yayrf CLI over local socket, state persist.
  Use `yayrf-sim` as regression harness (inject→expect).

**Phase 3 — multi-radio fabric**
- 2nd/3rd radio tasks; CH341 by bus/address; explicit bridge policy (freq-shift
  Meshtastic repeater; MC multi-port advert); cross-radio dedup; per-radio
  duty/airtime accounting; `rr-backend-spidev`.

**Phase 4 — observability + WebUI**
- axum REST (config get/apply/validate, status, neighbors, packet log, radio
  scan) + WS live packets; live noise/RSSI/SNR + airtime charts; JWT auth;
  minimal SPA (setup wizard for radio discovery, dashboard, config editor);
  OpenAPI contract from day one.

**Phase 5 — stretch**
- KISS serial modem backend (ESP32 modems, RNode), meshtasticd-TCP companion
  injection (read-only monitor/mqtt bridge), GPS/sensors, Docker, MT↔MC
  app-bridge plugin, OTA/packaging.

## 5. Open questions (blocking further work)

1. **Hardware on hand**: which and how many? (MeshToad V1/V2/V3 ×N? RPi SPI hat?
   ESP32 for KISS? Host = RPi or x86?) Decides backend priority & allows the
   Phase-0 spike; without any hardware I can only build sim-tested code.
2. **License**: reuse `yayrf-core` under GPL-3.0-or-later (project becomes GPL —
   recommended, saves ~months)? Or clean-room permissive (huge extra work)?
3. **"Work with both meshtastic and meshcore"**: per §2.1 — assume isolated
   networks (v1)? Any desire for an app-level bridge?
4. **Frequency-shift repeater** (same Meshtastic network across two radios/
   freqs, `[[bridge]]` in sketch) — required for v1, or slot-scanning enough?
5. **Meshtastic transport expectation**: direct raw-radio control only (needs
   MeshToad-class SPI devices; stock meshtasticd can't do custom CAD/timing),
   with meshtasticd/USB-node integration as a later side-channel — OK?
6. **WebUI stack & auth** preference (leptos fullstack vs react SPA + axum;
   local-only vs exposed with JWT)?

## 6. Risks

- **USB↔GPIO latency for CAD/BUSY** on CH341 (polled): worst-case turnaround
  bloat; mitigations above; if unacceptable, KISS-modem path still works, or
  RPi-native SPI.
- **Realtime on Linux**: use `SCHED_FIFO`, busy-poll loops, one core pinned per
  radio; no hard-realtime needed (LoRa RX tolerance is generous vs SF symbol
  times ≥ 320 µs at SF7/62.5k, but TX must start ≤ a few ms after CAD clear).
- **CH341 concurrent USB bandwidth** with 2+ adapters at 2 Mbps SPI — fine for
  255-byte frames but measure.
- **GPL contamination** if any permissive-licensed component links the vendored
  core.
- Meshtastic firmware changes (2.5→2.7: portnum/role additions) — track
  upstream `device-ui` protos; yayrf-core constants may need refresh.
- Slot-scan duty cost: scanning 3 slots loses RX on others (YayRF's known
  trade-off); fabric (multi-radio) is the answer for full-duplex multi-freq.
