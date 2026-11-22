# AGENTS.md — working notes for AI sessions

Read this first, then PLAN.md (design + roadmap + the verified-hardware
findings in §1.3). Do not re-derive what is written here; it cost hours.

## Project in one line

Linux LoRa repeater daemon: host-side SX1262 control over CH341 USB radios
(MeshToad), Meshtastic+MeshCore airframes, multi-slot CAD scheduler, axum
WebUI later.

## Current phase

Phase 0 (hardware bring-up) **complete** — all `rr-spike` probes pass on
the dev host. Phase 1 (single-radio Meshtastic relay daemon) **code
complete 2026-11-22**: `rr-core` (header codec, dedup, queue, airtime)
and `rr-daemon` (`run`/`monitor`/`tx-test`) build clean, 12 unit tests,
TX verified on hardware (TxDone + correct 895 ms SF11 airtime).
**2026-11-22 breakthrough:** a byte-exact replay of a meshtasticd USB wire
trace (`rr-spike --replay`) got !f00d1a2b heard directly by 3 gateways —
root causes were the missing per-command **CS toggle** and unread **CH341
IN echoes** (§1.3-15). Both landed in the transport, and the driver/daemon
now mirror the RadioLib sequences (6-byte SetPacketParams + per-frame
length!) — `tx-test` is heard mesh-side too (6 direct, 3 gateways).
Next: live RX verification (bench still hears zero — §1.3-12), then the
approved modular refactor. Check PLAN.md §4 for the roadmap.

## Commands

```sh
cargo fmt --all && cargo clippy --workspace   # must be clean before commit
cargo test --workspace                        # rr-core codec/dedup/queue tests
cargo run -p rr-spike                         # full bring-up; expect 6× [PASS]
cargo run -p rr-spike -- --modes | --tcxo | --scan | --hyb
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.toml
cargo run -p rr-daemon -- tx-test crates/rr-daemon/examples/config.toml
```

The CH341 on the dev host is USB bus 3, address 8, VID:PID `1a86:5512`
(`lsusb` to confirm; address changes per replug — the probe auto-scans).

## Verified hardware facts (do not re-debug)

All in PLAN.md §1.3; highlights that bite hardest:

 1. **CS toggle per command + IN-echo drain are mandatory** (§1.3-15):
    CS=GPIO0 must go low→high around every 0xA8 stream packet (commands
    latch on the rising edge; our stack never touched CS → nothing ever
    latched), and the CH341 echoes every EP2 OUT on IN — unread echoes
    stall the bridge. The old "LSB glitch / bit-bang odd opcodes" theory
    is RETRACTED; the bit-bang routing is retired (2026-11-22) — all
    commands go through the CS-bracketed 0xA8 stream path now.
2. **Unaddressed reads** (GetIrqStatus/GetErrorStatus) return data two
   bytes deeper than addressed reads; `rr-sx1262` pads +4 and slices
   `[2..4]` for those. Addressed reads use the +1 pad + slice.
3. **Mode bits are `status & 0x70`** (0x20 RC, 0x30 XOSC, 0x40 FS,
   0x50 RX, 0x60 TX), not `>>5`.
4. **TCXO is mandatory** here (SetDio3Tcxo 0x97, voltage code 0x02,
   ~100 ms settle) — without it SetTx/SetRx/Standby(XTN) are ignored.
5. **Never gate on calibration** (0x89/0x98): fails on this unit and
   aborts TX. openhop works because it (accidentally) never runs it.
6. **No SPI reads while in RX mode** — garbage; enter standby first.
7. GetVersion (0x01) unimplemented on this chip; use GetStatus mode bits.
8. **RX gain reg 0x08AC resets to power-saving (0x94) on every standby** —
   deaf RX unless boosted (0x96 + retention 0x029F=01 08 AC) before *every*
   SetRx; `set_rx()` does it. RC64 errata (0x08B5 |= 0x01) in bring-up too.
9. Bench is in the **US**: LongFast = **906.875 MHz** SF11/250/CR5
   (openhop's checked-in 869.618 config is stale — do not trust it).
10. RX-timeout IRQs arrive as 0x0263 (Timeout glued to stray
   TxDone/RxDone/HdrErr/CrcErr bits) on this bridge — treat Timeout by
   masking bit 9 first, and do not count 0x63 alone as RF activity.

 11. **SF quirk RETRACTED** (§1.3-13/15): write the true SF byte
     (`sf_bias = 0`); the byte−1 theory was mis-derived airtime. Airtime
     fingerprint still useful: SF11/255B ≈ 3.7 s + ~310 ms CH341 poll
     overhead. BW bytes standard (0x05=250k). PA/ramp must be RadioLib's
     exact `[04 07 00 01]` + `[22 04]` (`set_pa_hp22`). RXEN (GPIO1) is
     the FEM RX-enable: LOW during TX, HIGH in RX — not "hold high".
     Shadow-register readback is NOT reliable — fingerprint airtime.
12. Channel crypto (CTR nonce, XOR hash, Data proto) is **cross-validated
    byte-exact against corruptedmesh/meshmonitor + Node.js**; don't
    re-audit it, extend it. Local PSK config: `examples/config.local.toml`
    (gitignored, contains the user's dmb channel PSK).

## Code map

- `crates/rr-ch341/src/lib.rs` — libusb transport. `spi_frame` (stream,
  bit-reversed bytes, +1 pad), `bit_bang_bytes` (UIO GPIO, MSB-first),
  GPIO via UIO/`0xA0`.
- `crates/rr-sx1262/src/lib.rs` — driver. Opcode constants + IRQ map
  verified vs SX1262 datasheet / MeshCore. `frame()` routes bang-vs-stream
  by opcode LSB; `cmd`/`cmd_read` + `wait_busy` (GPIO4).
- `crates/rr-spike/src/main.rs` — the lab notebook. `main()` runs the
  full bring-up in the *verified order*; the other flags are diagnostics.
  When you learn something new about the chip, add a probe here first.

## Pin map (MeshToad V3, `ch341-usb-sx1262`)

GPIO0 CS (toggle per command!) · GPIO1 RXEN (FEM RX-en: low in TX) · GPIO2 NRST · GPIO3 SCK · GPIO4 BUSY ·
GPIO5 MOSI · GPIO6 DIO1/IRQ (input) · GPIO7 MISO. DIO2 drives the RF
switch; DIO3 powers the TCXO at 1.8 V. Board reference settings:
`/home/dmb/Projects/openhop_repeater/radio-settings.json`.

## Reference material

- Run `./scripts/get-references.sh` after a fresh clone/boot: it restores
  everything under `references/` (gitignored): the three GPL mesh repos
  (pinned SHAs) **and** the openhop venv (`references/ohvenv`, MIT
  `openhop-core==1.1.3` from PyPI + pyusb). Nothing in `/tmp` is trusted
    to survive anymore.
- `tools/openhop-lab/` (committed): scripts that drive the same board via
  openhop's own driver — the byte-level ground truth for SX1262 sequences
  when `rr-spike` behavior is in question (`oh_trace.py` logs every SPI
  byte). Never vendor GPL code; ideas only. License stays MIT OR
  Apache-2.0.
- Local sibling projects (user-owned, authoritative references):
  `/home/dmb/Projects/corruptedmesh` (yaymesh client + meshmonitor
  gateway-side decrypt/decode reference) and
  `/home/dmb/Projects/ramble` (Kotlin Multiplatform Meshtastic+MeshCore
  chat client, hand-in-hand with yaymesh — client-side framing/handshake
  ideas for both protocols). Ideas only; mind licenses.
- `docs/meshtoad/` (committed): MeshToad schematic PDF/txt + bbox.

## Workflow rules

- Keep the todo list updated as progress happens (mark items completed
  immediately after the work is verified, not in bulk at the end) — the
  user explicitly asked for this.
- Commit small, push to `origin` (https://git.app.da4.org/dmb/rustrepeater.git)
  after every verified milestone — the user asked for regular pushes.
- Keep `cargo fmt --all` + `cargo clippy --workspace` warning-free.
- `rr-spike` prints `[PASS]`/`[FAIL]` steps; a change to driver code is
  only real when the full probe still prints 6× `[PASS]` on hardware.
- Update PLAN.md (and this file) whenever a hardware assumption changes.
- The user's client sometimes re-sends stale messages in a loop; do not
  redo finished work when that happens — continue the current phase.
