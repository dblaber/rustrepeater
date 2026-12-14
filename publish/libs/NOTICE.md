# NOTICE — provenance of `rustmesh`

This repository is dual-licensed MIT OR Apache-2.0. Nothing here is copied from
GPL-licensed source. This file records what *was* read while it was written, so
that claim can be checked rather than trusted.

## Read as reference, re-implemented in Rust

| Read here | What was taken from it | Where it lands |
|---|---|---|
| Meshtastic firmware (`src/mesh`, generated protobuf headers) | Behaviour and constants: the channel-hash XOR, how a 1-byte PSK index expands to a key, the `PortNum` names, header field layout, the device-role slot-time and contention-window math | `rustmesh-meshtastic` (`crypto`, `ports`, `lib.rs`, `role.rs`). Every site carries a `fw:<file>:<line>` comment naming what was read. |
| `meshtasticd` (the daemon's C++ driver) | A **wire capture**: the exact clocking an unaddressed `Get_irq` / `GetRxBufferStatus` / `GetPacketStatus` read needs on this CH341 clone — opcode plus 3 dummy clocks, `0x00` fillers, IN = `[stale, status, data…]`. This is the one place the framing is *derived from a trace* rather than invented, and it is stated at the code that depends on it. | `rustmesh-ch341/src/spi.rs`, `rustmesh-sx1262/src/radio.rs` |
| openhop (`openhop-core`, Python; MIT) and LoRaRF | The bring-up *order* and which opcodes a working driver issues on an SX1262 over CH341 | `rustmesh-radio::open_radio`, `rustmesh-sx1262` |
| MeshCore (`lib/MeshCrypto`, `Mesh.cpp`) — **MIT** | The airframe: packet framing, the type+payload packet hash, AES-128-ECB group channels with the 2-byte HMAC-SHA256 MAC, the advert layout and its Ed25519 signature, flood-path stamping | `rustmesh-meshcore`. MIT permits this directly; the citations stay so a reader can diff our parse against theirs. |
| YayRF firmware (`yayrf-core`) | *Behaviour only*: the CAD-then-RX scanner shape, the CAD detection-peak choice, an airtime-cost model. The two modules that **were** ported from it — MeshCore's overhear link model and detour router — are deliberately **not in this repository**: they live in the GPL application. | `rustmesh-sim`, `rustmesh-spike`, `rustmesh-sx1262` (cited as measurement, not as source) |
| SX1262/SX126x datasheet and Semtech's LoRa modulation notes | Register addresses, IRQ bits, the symbol and time-on-air formulas | `rustmesh-sx1262/src/ops.rs`, `rustmesh-airtime` |
| The same firmware's `MeshRadio.h` for one constant set | The radio's supported bandwidth list, including that a configured `62` means 62.5 kHz on air (`fw:src/mesh/MeshRadio.h:154-172`) — a measurement fact stated in firmware's generated header, cited rather than trusted | `rustmesh-airtime::bw_hz` |
| Bench measurements on one MeshToad V3 (SX1262 + CH341) | Every hardware quirk: CS must bracket each command, exact-length IN clocking, sync word at `0x0740`, the RX-gain register that resets on standby, `SetTx` being ignored from RX mode, `GetRssiInst` being valid only in RX | wherever it changes behaviour, with the measurement quoted in the comment |

## What is deliberately *not* here

Relay and rebroadcast **policy** — firmware's eligibility rules, the
`DeviceConfig` role decision tree, the shipped modem-preset table, MeshCore's
overhear link model — is GPL-derived, so it lives in the GPL application
repository, not in a permissive crate. If you are looking for it, it is not
missing here: it is on the other side of the licence line, and it says where it
came from there.

## Verification

The cryptographic parts are checked against other implementations rather than
against ourselves: the Meshtastic CTR path and channel hash against firmware and
Node.js vectors, and the MeshCore advert against MeshCore's own ed25519 verifier
(`tools/mc-advert-oracle/` in the application repository compiles upstream's
verifier and runs our bytes through it).
