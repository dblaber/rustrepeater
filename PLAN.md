> **This tree is the application half.** The `rustmesh-*` crates this
> file names are a separate repository (https://gitlab.com/corruptedstack/rustmesh at `mc-path-size`),
> so paths like `crates/rustmesh-meshcore/src/` are not here: read them
> as that repository's files. Everything under `crates/rr-daemon/`,
> `ui/`, `docs/`, `container/` and `tools/` is this tree.

# rustrepeater — Plan

Multi-frequency LoRa repeater daemon for Linux in Rust. Drives USB LoRa radios
(MeshToad-class) directly from userspace — raw LoRa frame control, no meshtasticd
in the loop — relaying for **Meshtastic** and **MeshCore**, multiple radios and
multiple slots per radio, with a web UI.

References studied (each checked out **beside** this repo, in the same parent
directory; none of them is vendored — ideas only, and the licences are listed in
[`docs/third-party-licenses.md`](docs/third-party-licenses.md)):
- `../yaymesh-firmware` ("YayRF") — Rust, GPL-3.0-or-later.
- `../openhop_repeater` — Python MeshCore repeater daemon, MIT.
- `../corruptedmesh` — yaymesh client + meshmonitor
  (gateway-side Meshtastic decrypt/decode reference; crypto cross-validated
  against it, §1.3-14).
- `../ramble` — Kotlin Multiplatform Meshtastic+MeshCore
  chat client (pairs with yaymesh); CC0-1.0, client-side framing/handshake for
  both protocols. Ideas only.

---

## 1. What the references give us

### 1.1 YayRF (yaymesh-firmware) — the protocol brain, reusable almost as-is

A `no_std`/`no_alloc` workspace built around a hardware-agnostic event engine
(paths below are inside *that* workspace, not this one):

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
  Defaults: MeshCore `910.525 MHz BW62.5 SF11 CR5`, sync 0x1424,
  preamble 16, LDRO auto-on; Meshtastic LongFast `906.875 MHz BW250
  SF11 CR5`, sync 0x24B4.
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

**Lesson:** we did not need to write Meshtastic/MeshCore relay logic, crypto or
scheduling from scratch — YayRF had already worked out the behaviour. Nothing of
`yayrf-core` is in this tree (no crate, no header, no generated table): its
CAD-probe cadence and its LBT retry/force rule were re-implemented in Rust from
what its source describes, each cited in `docs/protocol-adherence.md`. The project
is **GPL-3.0-or-later**, so a GPL reference is not a licensing hazard — but the
re-implement-and-cite rule stays, because it is what makes each constant
auditable against firmware.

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

#### Verified on real hardware (rspike, amd64 dev host, 2026-11)

Full bring-up passing on this host: reset, TCXO, FIFO round-trip, **TX
one-shot TxDone**, RX entry. Hard-won facts (all baked into the crates):

 1. **"CH341 stream LSB glitch" — RETRACTED (see 15)**: odd-LSB opcodes were
    believed to silently run as even over the 0xA8 stream (hence the UIO
    bit-bang workaround in `Ch341Bus::frame`). A byte-level meshtasticd USB
    trace shows RadioLib streams odd-wire opcodes (SetTx 0xC1, SetTCXO 0xE9)
    over 0xA8 with no problem and its TX is heard — the phantom-command
    symptoms were the *missing CS toggle* of 15, not a glitch. Keep bit-bang
    only until the CS-fixed stream path passes the full probe suite.
2. **Read alignment** (superseded in part by 16): stream MISO returns
   header+1 filler; *unaddressed* reads return data **two bytes later
   again** — request len+4, take [2..4]. Addressed reads use the +1
   slice. IN byte count must equal `out+read+1` exactly — over-clocking
   is what wedged MISO (§1.3-16), not the opcodes being unimplemented.
3. **Mode decode is `status & 0x70`** (bits 6:4), not bit5: 0x20 STBY_RC,
   0x30 STBY_XOSC, 0x40 FS, 0x50 RX, 0x60 TX.
4. **TCXO (SetDio3Tcxo 0x97, 1.8 V code 0x02) is mandatory** on this board:
   without it the SX1262 silently ignores SetTx/SetRx/Standby(XTN). Needs
   ~100 ms settle before RF modes work.
5. **Skip radio calibration entirely** (Calib 0x89 / CalibImage 0x98): on
   this unit they fail (RC13M/IMG device errors) and abort TX; openhop
   never actually runs them (see 1) and works. Do calibration
   opportunistically, never gate TX on it.
 6. **SPI reads in RX mode**: earlier "garbage in RX" note was wrong —
    meshtasticd polls GetIRQ and reads GetRxBufferStatus/GetPacketStatus
    while staying in RX (see 16). Our stack leaves RX for standby before
    buffer access, which also works; the real failure mode was
    over-clocked IN bytes, not the mode.
7. SX1262 IRQ map: TxDone=0x0001, RxDone=0x0002, Timeout=0x0200.
8. GetVersion (0x01) is not implemented on this chip — use GetStatus mode
   bits for presence detection.
9. **RX LNA gain register 0x08AC resets to the power-saving value (0x94)
   whenever the chip leaves RX** — the front end is effectively deaf. Write
   boosted gain 0x96 + the retention sequence (reg 0x029F = 01 08 AC) before
   *every* SetRx. openhop/LoRaRF re-applies it inside `request()`; the driver
   does it inside `set_rx()`. Also apply the RC64 sensitivity errata
   (reg 0x08B5 |= 0x01) once in bring-up.
 10. Bench mesh runs **US, Meshtastic LongFast = 906.875 MHz** SF11/250/CR5
     (the earlier EU_868/869.618 note was from openhop's stale config).
 13. **"SF = byte − 1" quirk — RETRACTED (superseded by 15)**: the airtime
     ladder that produced this theory is fully explained by standard SF =
     written byte + ~310 ms CH341 poll overhead (4018 ms ≈ 3697 + 310 for
     SF11/255B). meshtasticd writes SF byte 11 for LongFast and is heard
     mesh-side. Keep `sf_bias = 0`. BW byte map standard (0x04=125k,
     0x05=250k, 0x06=500k).
14. Channel crypto is byte-exact cross-validated: rustmesh-meshtastic AES-128/256-CTR +
    XOR channel hash + `Data` protobuf match Node.js `createCipheriv`
    (gateway-side impls, per corruptedmesh/meshmonitor reference) on live
    frames — "no gateway heard my TX" is range, not crypto. Monitor
    decrypts configured channels on RX.
 15. **meshtasticd USB wire trace = ground truth** (an LD_PRELOAD shim that
    logs libusb transfers, `usbtrace.so`; traces named `md_*.txt`; replayed
    byte-exactly by `rspike --replay`, which produced the first-ever
    rustrepeater TX heard: 3 direct gateway receptions of !f00d1a2b):
    - **CS is GPIO0 and RadioLib toggles it around EVERY command packet**
      (`ab 87 6f 20` = CS high, `ab 86 6f 20` = CS low; the command is
      clocked with CS low and latched by the next CS-high packet). Our
      stack never touched CS ⇒ no command ever latched — all previous
      "phantom command" / "LSB glitch" symptoms trace back to this.
    - **The CH341 returns an IN echo for EVERY EP2 OUT packet** (len-in =
      len-out). Any unread echo stalls the bridge; drain it (even after
      0xAB UIO writes). `rustmesh-ch341::raw_out/raw_xfer` implement this.
    - **RXEN (GPIO1) is driven LOW during TX** (RadioLib pair `ab 85/84`),
      high in RX idle — it is the FEM RX-enable, not "hold high".
    - RadioLib writes PA `[04 07 00 01]` + ramp `0x04` verbatim (clone
      tolerates and needs it); SF byte is the true SF (see 13); LDRO off
      at SF11/250 (symbol time 8.2 ms < 16 ms).
    - **SetPacketParams layout is `[Preamble(2), HeaderType, PayloadLen,
      CRC, IQ]`** — 6 bytes, NO CR byte (CR belongs to SetModulationParams;
      inserting one shifts CRC into the IQ slot, silently killing TX), and
      NO sync word: sync lives in register 0x0740 (reset 0x1424; writes
      stick). Meshtastic writes 0x24B4 (byte 0x2B), MeshCore 0x1424
      (byte 0x12), so slots must re-assert it on retune. The length must be
      re-issued with the real frame size before *every* WriteBuf; 0xFF is
      for RX only.
    - The native stack (rustmesh-sx1262 + rr-daemon), rebuilt on this ground
      truth (CS toggle, drain, 6-byte PktP + per-frame length, RadioLib
      bring-up/TX ordering incl. the unknown 0x00/0x07/0x11/0x88/0x89/0x93
      commands and reg writes 0x0740/0x0736/0x08E7/0x0889), is now heard
      mesh-side too: 6 direct receptions across 3 gateways, 2026-11-22.
    - Clone-only bring-up extras worth copying: reg 0x0704/0x0736/0x08D8/
      0x08E7 writes, opcodes 0x93/0x88/0x89/0x11 with their payloads; see
      the trace decode in commit history / `rspike --replay`.
 12. **"Bench hears zero" — RESOLVED 2026-11-22**: RX now works
    end-to-end. Monitor decodes live LongFast frames (nodeinfo/position,
    SNR matches gateway DB to 0.25 dB); tx-test on the private dmb
    channel received csbo (!40893fb6) traffic plus an exact-length
    loopback of its own TX frame (`[PASS] loopback echo`). The old
    "quiet RF / antenna placement" theory was wrong — RX was broken by
    0xFF pad fillers (MISO never enabled, §1.3-15) and the wrong Get*
    framing (see 16). The glued 0x63-with-Timeout IRQ pattern was the
    stale-window misread of GetIRQ, treated correctly by masking bit 9.
 16. **meshtasticd RX event handling** (md_trace.txt decoded from the
    bit-reversed 0xA8 wire; supersedes the "0x13/0x14 unimplemented,
    read 0x076D/0x0904/0x0440 instead" detour — those registers are
    stale/irrelevant on this clone and the unaddressed reads DO work):
    - loop: GetIRQ `[12 00 00 00]` (IN 4 = [stale, status, IRQhi, IRQlo]).
    - on IRQ: raw filler `[11 00 00]` → **GetRxBufferStatus `[13 00 00 00]`**
      (IN 4 = [stale, status, payloadLen, bufPtr]) → **ReadBuffer offset 0,
      bulk ~176 B** (md reads the whole FIFO, slices after).
    - ClearIRQ `[02 43 FF]` → `[11 00 00]` → **GetPacketStatus
      `[14 00 00 00 00]`** ×2 (IN 5 = [stale, status, RssiPkt, SnrPkt,
      SignalRssiPkt]; RSSI is −dBm×2, SNR is dB×4).
    - then ReadRegister 0x076D/0x076C/0x076B (+GetStatus between) for
      its stats log — not needed for RX; and RX re-arm per §1.3-15.
    - Every Get* is bracketed by the `[11 00 00]` filler and clocks
      EXACTLY `out+read+1` IN bytes; longer reads wedge MISO. With the
      0x43FF clear mask and this framing the post-TX wedge is gone.
 17. **CAD works; the hand-off is CAD→`set_rx`, and the "fixed cost" was
    our TCXO delay** (revised 2026-11-27, retracting the 2026-11-22
    "absent" verdict). The old probe sent `0xC1` (SetFS) for SetCAD; the
    datasheet/RadioLib opcodes are **SetCAD `0xC5`** and **SetCadParams
    `0x88`**, params `[symbols, detPeak, detMin, exitMode, timeout24]`
    (our `enter_cad` also had the fields misordered). Re-probed at
    SF11/250 with 8 symbols: `cad_done=50/50`, live detections.
    **What works:** exit mode `0x00`, then on `CAD_DETECTED` call the
    normal `set_rx()`; 2 of 3 detections decoded
    (`[PASS] CAD->SetRx delivered a decodable frame`). **What does not:**
    `CAD_RX` (exit `0x01`) enters RX inside the chip, bypassing this
    clone's `0x88/0x11/0x0736` RX re-arm — mode `0x50` but zero
    RX_DONE. So CAD is the trigger, not the receive path.
    **Visit cost** (median, daemon's 5 ms TCXO delay, includes a retune
    from the other slot, `CadStart::Current`-equivalent): MT SF11/250
    `n=1 28 ms / n=2 36 / n=4 51`; MC SF7/62 `n=1 16 / n=2 17 /
    n=4 21`. The 2026-11-27 "~36 ms fixed TCXO/XOSC restart" was
    `set_dio3_tcxo_voltage` writing a 21.5 ms delay (`00 05 60`) while
    its doc said 5 ms (`00 01 40`); CAD time tracks the programmed
    delay one-for-one (SF7/62 one symbol: 31 ms at 21.5 ms delay,
    12 ms at 5 ms, 5.5 ms at 0.25 ms). `open_radio` always wrote the
    5 ms value, so only the lab probe paid it.
    **Consequence:** a two-slot plan MT(2 sym)+MC(2 sym) is ~53 ms,
    inside SF7/62.5's 65.5 ms preamble (−3 ms margin = 62.5 ms);
    yayrf's 4-symbol SF≥9 default (~68 ms) does not fit. So a
    yayrf-shaped CAD scanner is viable **with 2 symbols on the SF11
    slot** and the 5 ms TCXO delay, with `CAD→set_rx` as the receive
    half.
    **The scanner landed and is verified on air** (2026-11-27,
    `[relay] scan = "cad"`). `cad.rs` plans symbols per slot
    (RadioLib 4 above SF9, halved costliest-until-fits against the
    shortest preamble), the scan loop runs one CAD per visit on
    `CadStart::Current`, and a hit arms the known-good `set_rx()`.
    Two refinements the bench forced: (a) **RXEN must be HIGH during
    CAD** — `open_radio` leaves the FEM RX-enable low outside RX/TX,
    and a CAD run with the front end disabled latches detections on
    its own noise floor (first run: 75 hits, 0 frames); (b) a short
    probe needs **`SetStopRxTimerOnPreambleDetect 0x9F`** plus a
    header check, or a detected preamble is cut off before RX_DONE
    (a 2-symbol CAD on SF11 false-alarms often, and each false alarm
    would otherwise cost a full header window). With the 8-symbol
    probe, a hit that reaches `HEADER_VALID` is extended to the rest
    of the frame's airtime.
    On air (2 slots, MT 906.875/SF11 + MC 910.525/SF7, monitor):
    `scan cad: symbols [2, 2] cycle 54 ms … fits`; two dmb texts
    (`--ch-index 5`, ch hash `0x78`) decoded as
    `dec portnum=1 "cad scan alpha"` / `"cad scan beta"`, each heard
    2–3 times including hop-decremented repeater copies. `rustmesh-sim`
    now models CAD: exit `0x00` latches CADDone/CadDetected and
    returns to standby; `CAD_RX` (`0x01`) enters RX and never delivers
    a frame; an injected frame or a peer mid-TX is detected. The
    default was `scan = "dwell"` then — **`scan = "cad"` is the default
    since 2026-12-22** (operator ask: work like yayrf out of the box; see
    AGENTS fact 35); `examples/config.cad-scan.toml` is the template.
 18. **LBT on the transmit path mirrors yayrf's `TxScheduler`** (2026-11-27,
    opt-in `[relay] lbt = true`). Before a queued relay leaves, one CAD on
    the egress slot (RadioLib's symbols for the SF: 4 above SF9, 2 below)
    answers "is the air free". Busy requeues the item with a
    120/240/360/480 ms retry (yayrf `getCADFailRetryDelay`); a channel
    continuously busy past `lbt_force_ms` (default 4000, yayrf
    `CAD_FAIL_MAX_MS = 4s`) is transmitted anyway (`TxForce`). A clear
    answer, a forced TX, or any other transmit ends the busy episode. A
    CAD command error logs and transmits — a probe error is not evidence
    the channel is busy. Companion `ctl send` and scheduled adverts still
    go out immediately (operator-originated / identity traffic) and reset
    the episode like `on_tx_done`. Off by default so an existing
    deployment's air behaviour does not change silently; enabled in
    `examples/config.cad-scan.toml` and `config.combined.toml`.
    `rustmesh-sim` gained a foreign-carrier hook (`Medium::set_channel_busy`)
    so the defer and force paths are tested without racing a real
    transmitter, and `lbt_decide` is a pure function with the yayrf
    retry/force semantics pinned by tests.

 37. **"Am I still in RX?" is a question for the chip, not for the clock**
     (2026-11-29). `[relay] rx_timeout_s` arms RX with a *chip-side* timer
     (`SetRxTimeout`), so the chip returns to standby by itself and stops
     hearing, and nothing about the host's clock says so. The loop's own window
     test (`rx_armed_at.elapsed() >= rx_timeout_ms`) is a second, independent
     clock, and the two need not agree: under `[radio.sim] speed` the
     compression applies to the chip's timers and not to `Instant`, so a board
     armed for 10 s was deaf 19 seconds of every 20 — which is how a second
     simulated board came to report `rx = 0` in a fabric test that `rustmesh-sim`'s own
     two-board test passed. On hardware the same gap is every *unrequested* exit
     from RX: an expired timer, a mode that never took, a standby after a failed
     read. Fact 32's rule generalises — a mode is something you read, not
     something you remember. The loop now asks `radio.is_rx_mode()` (GetStatus,
     mode bits `status & 0x70 == 0x50`, fact 3), gated four ways so it cannot
     damage the proven RX path: only on a poll with no frame event pending (it
     must never delay a buffer read), at most once per 200 ms against a loop that
     otherwise reads GetIRQ every 20 ms (a GetStatus costs a busy-wait, so an
     eager probe lengthens the dwell it is measuring), **two** agreeing non-RX
     reads before acting (one odd readback is not evidence, §1.3-11), and a
     *failed* read falls back to the clock rather than counting as evidence.
     Re-arming goes `standby_rc()` first, the fact-32 mode rule. The
     elapsed-window test stays: it is also the periodic refresh of the RX gain
     boost every standby drops (§1.3-8). `rustmesh-sim` expires an armed window for
     real and answers `is_rx_mode` false afterwards, which is what makes the rule
     testable offline (`a_radio_that_left_rx_is_armed_again`).

 38. **`GetRssiInst` (`0x15`) works, and its answer is only a level in RX**
     (2026-11-29; = AGENTS.md fact 43). `rspike --noise 30`: 30/30 in-RX reads
     plausible (raw `0xac`–`0xb0` = −86…−88 dBm on idle 906.875 MHz air), and the
     three reads taken after the chip had left RX answered raw `0xff` (−127 dBm),
     which the gate rejects. So the opcode exists on this clone, and the failure
     mode is not "unimplemented" but "read in the wrong mode" — the fact-37
     pattern again. The driver returns the raw byte; `rssi_inst_plausible`
     (−125…=−20 dBm) is what decides, so a zero byte (an absent opcode) and a
     −127 (outside RX) both become *no sample* rather than a floor. Long-form,
     with the measured floors (−84 / −98 dBm) and their margin over thermal:
     `docs/low-level-radio.md` §13.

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
| `rustmesh-airtime` | LoRa airtime/symbol-time math and the duty budget (was `rr-core`, whose `dedup.rs`/`queue.rs` moved into `rr-daemon` when the tree was split by licence — see `docs/third-party-licenses.md`) |
| `rustmesh-radio-sx1262` | re-export/vendor `yayrf-sx1262` w/ Linux HAL adapters |
| `rustmesh-ch341` *(built)* | libusb CH341 SPI+GPIO; adapter discovery + selectors by bus/addr, USB port path or serial |
| `rustmesh-spidev` *(built, UNTESTED)* | `/dev/spidevX.Y` + `/dev/gpiochipN` backend for SBC SPI hats |
| `rr-backend-kiss` | KISS serial modem (stretch) |
| `rr-daemon` | tokio supervisor, config, web (axum+ws), cli |
| `rr-web` | SPA (leptos or react, TBD) |
| upstream deps | `yayrf-core`, `yayrf-sim` (tests), path dep or vendored |

### Config sketch (`/etc/rustrepeater/config.toml`)

```toml
[device]
name = "rustrepeater"
role = "client"            # meshtastic role (default; router | router_late are the
                           # early-window / late-window-with-keep options); meshcore
                           # advert type repeater

[[radio]]
id = "local"
backend = "ch341"          # ch341 | spidev | kiss | null
usb = { vid = 0x1a86, pid = 0x5512, port = "1-2.1" }  # port path = stable; bus/address move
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
- Clean-room `rr-core` (header codec, dedup, TX queue, airtime/duty budget — that crate is
  since split: `rustmesh-airtime` + `rr-daemon`'s `dedup.rs`/`queue.rs`) +
  `rr-daemon` (config, bring-up, run/monitor/tx-test, systemd unit example).
  TX verified on hardware (TxDone); RX path parity-checked against openhop but
  not yet verified live — bench hears zero traffic (see §1.3-11).
- Vendored/dep `yayrf-core` engine loop in a tokio task; config load; LongFast
  RX: decode 16-byte header, dedup history, relay; TX queue w/ CAD + airtime
  budget; systemd unit. **Exit: it repeats LongFast.** (yayrf-core was never
  taken as a dependency: its loop was re-implemented, which is what the cited
  lines in docs/protocol-adherence.md are citations of.)

**Phase 2 — multi-slot single radio (YayRF parity)**
- Slot scan — CAD is dead on this clone (§1.3-17), so: time-sliced RX
  dwell per slot, round-robin; a slot = {freq, SF/BW/CR, sync word,
  protocol codec}; RxDone self-classifies. MeshCore slot (adverts, flood
  relays, seen-ring, loop-detect, regions), PSK config, yayrf CLI over
  local socket (LANDED: companion socket `server.rs` — `[server] port`,
  newline-JSON status/packets/send, TX executed between dwells by the
  engine; `rmesh ctl` client), state persist (LANDED: the SeenCache in `dedup.rs`
  snapshot/restore + `state.rs` atomic JSON flush at the 30 s tick,
  restore at start; `[state] path`). RX-side relay helpers LANDED:
  `rustmesh-meshcore::relay` SeenRing packet-hash dedup wired into the MC RX
  branch (`mc_dup`, upstream `_tables->wasSeen` parity) + advert
  name/type/lat/lon logging; MC relay TX stays disabled.
  Use `yayrf-sim` as regression harness (inject→expect).
  2c MeshCore facts (verified against upstream docs/Packet.h + the ramble
  Kotlin client): on-air blob `[header][tcode?][path_len][path][payload]`
  with radio HW-CRC (stripped by SX1262 — payload delivered CRC-free);
  sync register 0x0740 = 0x1424 (RadioLib private byte 0x12) — NOT
  Meshtastic's 0x24B4 (0x2B); slots are distinguished by freq/SF/BW and
  sync word. Preamble 32 symbols for SF≤8 else 16; group channels = AES-128-ECB over
  zero-padded plaintext, HMAC-SHA256(secret-zpad-32, ct)[..2] MAC, payload
  `[hash1][mac2][ct]`, plaintext `ts4||txttype||"name: msg"`; channel hash
  byte = sha256(secret16)[0]; packet dedup hash = sha256(type||payload)[..8].
  USA preset list (api.meshcore.nz) says 910.525 MHz SF7/62.5k/CR5 — the
  local net runs **SF11** at that frequency (a deliberate user/net setting,
  not the shipped preset).
  RX path + unit tests landed (`rustmesh-meshcore`, engine `mc` lines,
  `rmesh listen --protocol meshcore`); on-air MC validation is now
  bidirectional (2026-11-24): local net is **SF11/62.5 LDRO-ON**
  (RadioLib `ldroAuto`, 32.8 ms symbols), sync **0x1424**, preamble 16.
  The earlier "LDRO-off" / "sync 0x3444" readings were stale artifacts
  (openhop's driver skips `setSyncWord`); retracted. ("SF7" was never a
  local-net reading — it is the shipped preset, see below.) User
  received our sync-0x1424 LDRO-on TX, and our RX decoded 7 GRP_TXT
  frames (6 MAC-ok, dmb hash 4D, RSSI −22..−28 dBm). Relay TX
  deliberately NOT enabled (flood-forward risk), see AGENTS.
  2d-bis **MeshCore default = the region standard preset, live-confirmed**
  (2026-11-24): 910.525 MHz **SF7**/BW62.5/CR5, sync 0x1424, LDRO off, preamble
  derived from the SF (`32` at SF<=8 else 16 — `RadioLibWrappers.h`
  `preambleLengthForSF`, re-applied by `setParams`). The preamble is no longer
  a constant anywhere: `Slot.preamble` is optional and derived per airframe,
  and the CLI moves it when `--sf` changes. Everything remains overridable
  (`--freq/--sf/--bw/--cr/--preamble/--sync-word/--ldro`, or the same keys per
  `[[slots]]`), so an SF11 net is one number away.
  Confirmed on air by the scan loop with both MC SFs configured on one radio:
  the SF7 slot read rx=6 → mc=6 (two MAC-ok `dmb` group texts, "corruptedstack
  T114: Ok/Test", RSSI −22 dBm, SNR +12.25 dB, plus four `mc dup` at len=38 —
  the same messages with a repeater's path byte appended, deduped correctly),
  while the SF11 slot on the same frequency read rx=0. That closes PLAN §4's
  "MC decode inside the live scan loop" item. Earlier silent windows (40 s
  SF11, 170 s SF7, a 12-point preset sweep, a sync/LDRO matrix, all `rx=0`)
  were simply a quiet net. The "openhop decoded MC at SF7" note is retracted
  for a different reason: those were stale RX-buffer reads of our own
  transmissions (stale RX-buffer reads, `docs/low-level-radio.md` §13), not RF.
  2e Device selection + SPI backend LANDED (2026-11-24): `rmesh devices` /
  `rustrepeater devices` list every CH341 with the selector that picks it;
  `--usb bus:addr|port=<path>|serial=<s>` (CLI) and `[radio.usb]
  bus/address/port/serial` (daemon, also overridable with `--usb`) make two
  attached radios unambiguous — ambiguous or unmatched opens now print the
  adapter list instead of "ambiguous". `rspike --usb <sel>` targets one
  board. New `rustmesh-spidev` crate implements `LoraBus` over `/dev/spidevX.Y` +
  `/dev/gpiochipN` and is selectable via `[radio] backend = "spidev"`
  (+ `--spi`), but **has never clocked a byte**: there is no SPI hardware on
  this bench, so it ships marked untested and refuses to guess reset/busy/irq
  lines.
  2f Detection/probe LANDED (2026-11-24): `rmesh devices` /
  `rustrepeater devices` filter by id (`--vid/--pid`, default `1a86:5512`), can
  scan **every** USB device with the WCH ids annotated (`--all-usb`), and
  `--probe` (alias `rmesh probe`) resets each radio to check it answers —
  `0x2a (STBY_RC) → 0x32 (STBY_XOSC)` on this board, `0x00/0xff` = MISO stuck,
  unchanged = TCXO unpowered. SPI is visible too: `/dev/spidev*` nodes and
  `/dev/gpiochip*` are listed with a sysfs hint and whether we may open them,
  and `--spi <node> --pins …` probes a hat (still unverified: no SPI hardware).
  2d Test surface + docs LANDED (2026-11-24): `rmesh` is symmetric per
  airframe (`mt-send`/`mc-send`, `mt-listen`/`mc-listen`, preset-driven by
  `args::Proto`, `--mc-secret` accepts several channels), README.md
  documents usage, `docs/low-level-radio.md` is the long-form radio
  reference. Also landed since: per-slot duty/airtime accounting with
  radio-wide budget (`SlotBudgets`, per-slot `rx/tx/tx_ms/duty` in
  `ctl status` + the 30 s report), neighbour table from MT headers and MC
  adverts (`ctl nodes`), opt-in `[mc_relay]` cross-slot forwarding
  (dedup + `flood_would_loop` + never back out of the ingress slot), and the
  radio-free `rustrepeater replay <cfg> <script.hexl>` inject→expect harness
  with its committed fixture (`examples/airframes.hexl`) kept green by the
  test suite. **Phase-2 live verify DONE 2026-11-24:** one scan loop on one
  radio (`monitor examples/config.local.scan.toml`, three slots: MT LongFast +
  MC SF7 + MC SF11) decoded both airframes in the same run — MT relayed four
  frames with hop decrements and per-slot `tx_ms` charging, MC decoded six
  group texts (two MAC-ok `dmb`, four deduped repeater copies) on the SF7 slot
  only. Adverts arrived in the same window (`mc ADVERT` at hops 0 and 1, the
  relay copies deduped), and they exposed a parser bug: we read the advert
  payload flags-first, but MeshCore puts `pub_key(32) | timestamp(4) |
  signature(64)` in front of the advert data, so name, position and node id all
  came back empty (`rustmesh-meshcore::relay::parse_advert` now follows
  `Mesh::createAdvert`, node id = public-key prefix as in `Identity::copyHashTo`,
  AGENTS fact 19). Locked in by `relay::build_advert` plus a new replay
  expectation (`expect dd51ed`); the committed fixture now carries a real advert.
  `monitor` is passive now (`main.rs::is_monitor`): the single-radio dispatch
  fell through to the relay loop, so monitor runs on this bench had been
  digipeating since Phase 1 — verified passive on air 2026-11-24 (header
  `[monitor]`, five MT frames heard with `tx=0`, and the `[capture]` file
  replayed offline to five neighbour rows).
  Arming MC TX surfaced a third bug: the forwarder transmitted the heard frame
  **verbatim**, but a MeshCore repeater appends its own hash to the flood path and
  bumps the count (`Mesh::routeRecvPacket`; `path_len = ((size-1)<<6)|count`, and
  shipped builds use 1-byte hashes so each relay adds one byte). A path-less copy
  is what storms a net — no other repeater can see we repeated it, and the count
  the hop limits read never ages — so `relay::forward_for_relay` now stamps the
  copy, `[mc_relay] path_hash` is required by `Config::validate` (the engine and
  the fabric both drop an unstampable MC frame instead of transmitting it), and
  `flood_would_loop` compares our hash as a *prefix* so it actually fires on a
  1-byte mesh (it could never match a 3-byte hash against 1-byte entries before).
  Stamping does not disturb dedup: the packet hash covers type+payload only, which
  is also why a repeater's longer copy of our frame deduped on air.
  The armed forwarder was dry-run offline against the live capture before going
  near the air: `replay --relay <mc-relay cfg> /tmp/capture-scan.hexl`
  (the `--relay` flag is what lets a replay make TX decisions) forwarded three of
  the thirteen real frames — `len=37 → 38 hops=1`, a `hops=1` ingress out as
  `len=55 hops=2` under `max_hops = 2` — skipped both adverts
  (`mc_relay.adverts=false`) and deduped every repeater copy.
  `[capture] path = …` now closes the capture→fixture gap: the scan loop
  appends every heard frame in `replay`-script format, so a few minutes on a
  live net becomes a radio-free regression test (`replay <cfg> <capture>`).
  **MC relay TX verified on air 2026-11-24** (window on
  `examples/config.local.mc-relay.toml`, `[mc_relay] enabled = true`,
  `path_hash = "0xa7c3f1"`, `max_hops = 2`, adverts off): three
  `mc fwd GRP_TXT … hops=1/2` with slot 1 at `tx=3 tx_ms=942` and `tx_err=0`,
  byte-for-byte what the offline dry run had predicted, and each forwarded
  frame exactly 1 byte longer than the ingress copy, as a stamped forwarder's
  must be. A 31-minute passive capture on the same net then showed the mesh
  mirroring us — a `🦊 Corruptedstack Rep` advert decoded as `node=b40142`
  (the fixed advert parser, confirmed on air) plus `mc dup … len=38` copies of
  every `len=37` text we sent, so our flood reached repeaters and they forwarded
  it with their own hash appended. Those same frames explain why a client never
  sees a repeater's copy of *its own* packet: `calculatePacketHash` covers
  type+payload only, so the copy hashes identically and the receiver's `wasSeen`
  gate drops it — our bench has no such gate, which is exactly why it prints
  `mc dup` instead. 45 MT + 7 MC frames banked, replayed clean.
  **MeshCore verified bidirectionally with a real client 2026-11-25 10:28Z**
  (one CH341, `rmesh mc-listen` then `rmesh mc-send`, 910.525 MHz SF7/62.5
  LDRO-off sync `0x1424`): their node's `dmb` group text decoded `mac=ok` at
  RSSI −20 dBm / SNR +12.0 dB, with two `hops=1` copies one byte longer arriving
  behind it (fact 20 again, live), and the phone then displayed our
  `mc-send` frame (`GRP_TXT hash=4D len=69 airtime=482 ms`). The client-receipt
  question that hung over the SF11 result is closed. Note the trap that made the
  earlier exchanges look one-sided: the peer node had been left on 915 MHz by a
  previous test — see AGENTS fact 21, check the peer's preset first.
  **Meshtastic TX is now confirmed by firmware, not just by our own decoder**
  (2026-11-25 10:45Z, `rmesh mt-send --channel dmb --psk <dmb> "ping"`, node
  `f00d1a2b`, channel hash `0x78`, 906.875 MHz SF11/250): the channel's bot
  `40893fb6` answered and our echo listener decoded the reply — `@!f00d1a2b
  PONG [RF] SNR:12.5 RSSI:-55` — addressed to our node id, with the SNR/RSSI the
  *bot* measured for our signal. Same window, MT digipeat semantics in the wild:
  the reply arrived hop_limit-decremented `6/7 -> 5/7 -> 4/7` across three
  repeaters, and our own frame returned once as a loopback copy (`hop=2/3`).
  Every earlier "TX verified" claim proved only that bits went out; this one
  proves a node parsed the header and decrypted the payload (fact 12's
  cross-validation, now endorsed by firmware).
  **Remaining Phase 2:** a first run of the spidev backend on real SPI hardware,
  and a cross-check against upstream `yayrf-sim` if those repos come back into
  `references/` — tonight's `rustmesh-sim` (Phase 3) covers the inject→expect role
  meanwhile. Done since: `flood_would_loop`, which had been armed on air but had
  never had to fire, is now exercised against a *real* repeater's copy
  (`the_flood_loop_guard_fires_on_a_real_repeater_copy`): that capture proves
  `0x35` is a hash in use on this net, so arming `[mc_relay] path_hash` with a
  hash that leads with it must decline (and does), while our `0xa7…` forwards the
  same 135-byte frame as a 136-byte copy whose path is `35 a7`.

  **Corrected 2026-11-25 — the stamp byte was the bug, not the framing.** The
  operator had never seen a third repeat from this bench, and the reason is that
  `0xa7` identifies *nobody*: `Mesh::routeRecvPacket` appends
  `Identity::copyHashTo` — a copy of the public key's first bytes — and a peer
  resolves a path entry with `Identity::isHashMatch` against `pub_key`. Our
  forward was byte-identical to the two live repeaters' copies (now a test, run
  against their captured frames), so every node forwarded and counted it; it just
  could not be attributed. `[mc_relay] path_hash = "auto"` now derives the stamp
  from the `[mc_advertise]` identity (`Keys::path_hash()` — the same bytes as the
  node id, `0x7d` for `7d1b09`), `validate` refuses `auto` with no identity, and
  the engine warns when hand-written bytes disagree with it. The bench runs
  `auto` with `same_slot = true`, i.e. it is a real single-radio MeshCore
  repeater as long as the standing advert run is up. Note for whoever tests this
  next: **a node never repeats its own frames** (the packet hash is recorded on
  transmit), so the witness needs the operator to send the text — an `mc-send`
  from us produces no repeat from us.

  **The actual root cause was one register further down (`AGENTS.md` fact 30).**
  With the stamp fixed, the operator still saw only the two foreign repeats, and
  the reason was that the bench had never heard the MeshCore net at all:
  `Slot::sync_word` defaulted to Meshtastic's `0x24B4` whatever the protocol, and
  the standing config had omitted the key. RX stays at `rx=0 crc_err=0` with a
  non-matching sync word, which reads as a quiet net; the same register on TX
  meant a MeshCore peer could not receive our frames either. Every working MeshCore
  config in the tree had set `sync_word = 5156` by hand — which is why the Phase-2
  MeshCore evidence is valid and this run was not. Now the default follows
  `protocol`, `validate` refuses a sync word that cannot hear its own airframe, and
  "the air is silent" may only be claimed after proving we can hear *something*.

  **Our MeshCore TX is now proven received — by repeaters, not by a human
  (`AGENTS.md` fact 31).** Within thirty seconds of the sync-word fix,
  `[mc_advertise]` put a 121-byte advert on air and *both* repeaters copied it:
  `11 01 b4 7d1b09…` and `11 01 35 7d1b09…`, payload verbatim including our timestamp
  and signature. That is the strongest witness a one-radio bench can get —
  `Mesh::onRecvPacket` verifies an advert's Ed25519 signature before it stores **or
  forwards** it, so a peer that copied our advert has received us and accepted our
  identity — and it retires "our TX never leaves the box" without needing the
  operator's phone at all. The engine says so itself now: `mc tx-witness <TYPE>
  hops=… path=… — repeated on by <stamp>`, printed before dedup (a peer's copy has the
  same packet hash as what it came from), for both a foreign stamp on top of *our*
  stamp and a copy of an advert whose pubkey prefix is ours. The two real frames are
  in `examples/airframes-live.hexl` and the witness is graded against them, not
  against frames we constructed.

  What that does **not** settle is the client's repeat badge. At the pinned SHA,
  `Packet::calculatePacketHash` is SHA256(type ‖ payload) — flood path excluded (that
  is fact 20) — and `Mesh::onRecvPacket` gates `PAYLOAD_TYPE_GRP_TXT` on
  `!_tables->wasSeen(pkt)` *before* `onGroupDataRecv`, so a duplicate copy of a group
  text never reaches the chat layer of a node that already heard the original.
  Whatever increments a repeat count therefore lives below this library (MeshFDK /
  MeshCoreApp, not vendored here). Our copy is structurally identical to the two
  foreign copies that demonstrably do count — same header, `path_len` `00`→`01`, one
  path entry, payload untouched — so what is left is client-side policy, not the
  wire: does the badge count copies of messages the node *received* but not ones it
  sent, and does it resolve a path entry against a known contact? Both are questions
  for the operator's app, and both became testable the moment our advert started being
  propagated by the other two repeaters.

**Phase 3 — one radio, many presets** *(re-scoped 2026-11-25; the fabric work
under it started 2026-11-24)*

> **Scope decision (operator, 2026-11-25):** the normal deployment is **one radio
> scanning multiple presets** — Meshtastic LongFast, MeshCore SF7, MeshCore SF11,
> whatever else the operator arms — time-sliced by the scan loop. Two physical
> radios is a *nice to have*: the fabric (`[[radios]]` + bridge) stays in the tree,
> tested offline and on `rustmesh-sim`, and nothing more is scheduled against it. That
> removes the last hardware dependency from the roadmap. What "Phase 3 done" means
> now is single-radio multi-preset quality: RX coverage across slots, duty honesty
> per slot, and the identity/relay features working together on one air-busy slot
> plan.

- 3a Fabric + cross-radio bridge LANDED: `[[radios]]` (named radios, each with
  its own transport/pins) + `radio = "<name>"` on slots; `Config::per_radio()`
  derives **one single-radio Config per radio** so the proven scan loop runs
  unchanged N times — a sub-config also takes `[server] port + n` and
  `[state] path` suffixed `-<radio>`, so nothing contends. `fabric.rs` spawns a
  task per radio plus one bridge task; the wire is two bounded, non-blocking
  channels (a radio *drops and counts* an offer it cannot send, and the bridge
  can neither retune nor claim an adapter, so a wedged decision can cost a
  bridge but never a receive). Policy is `bridge.rs`: four guards in order —
  never out of the ingress radio; airframe must match, and the Meshtastic
  channel too unless `[bridge] mt_require_channel = false` (no `[channel]`
  armed ⇒ nothing shifts, which the first live replay showed is wrong for the
  public channel — see below); one shift per (packet, egress radio)
  until TTL, bounded by `hop_limit`; and if the egress radio heard the packet
  itself, stay silent. A shift is a **digipeater hop**: rewrite `hop_limit`
  (−`mt_hop_cost`, default 1) and stamp `relay_node` — no re-encryption, since
  the CTR nonce is `(from, id)` and neither moves. `mt_repeats` (extra shifts)
  and `mc_shift` (cross-radio MeshCore forwarding) are opt-in; MC floods stay on
  their own radio by default. The egress radio **pre-records** the shifted
  packet in its own seen-cache/flood ring, so its RX of its own transmission is
  a duplicate rather than new traffic to relay — the difference between a
  digipeater and a storm. Duty is charged to the egress slot by the normal
  queue (`bridge_drop` when it cannot afford it). `monitor` decides and prints
  `bridge would shift …` without transmitting (pairing check before air).
  Verified: 76 rr-daemon tests (route/hop-rewrite byte-exact, ledger, channel
  refusal + the opt-out, MC opt-in, egress-heard, backpressure, config
  derivation + error
  cases, shift queuing) and a live two-radio run with the second adapter absent
  (healthy radio scans, missing radio reports at once, `ctl status` names its
  radio).
- 3b `rustmesh-sim` LANDED (same day): the bench has one CH341, so the second board was
  the blocker for everything above the transport. `rustmesh-sim` is a `LoraBus` whose
  far end is another simulated SX1262 on a named **medium**; boards that name one
  medium share one in-process air. It keeps the rules the fabric is tested
  against — audible only to a node armed in RX with matching
  freq/SF/BW/CR/LDRO/sync/IQ, deaf if not in RX, an RX-buffer read before RX-Done
  returns nothing (fact 18), CAD never fires (fact 13), `GetStatus`
  `0x2A → 0x32` after the TCXO nudge (fact 4), DIO1 pulses at TxDone, sync is
  register `0x0740` at reset `0x1424` with writes honoured (fact 14) — and
  `speed` compresses wall-clock only, never the airtime math. It is selected
  **only** by `backend = "sim"` in config (`[radio.sim]` / `[[radios.sim]]`:
  `medium`/`node`/`speed`), never auto-detected and never a fallback, and the run
  banner says `SIMULATED`. Verified: 11 sim tests + 3 rustmesh-radio tests (the proven
  `open_radio` bring-up leaves the chip on the requested airframe; a `tx_frame`
  is what the far board's RX-Done-gated read gets back), and **the fabric end to
  end**: two simulated boards on one medium running the real `start_stop` (two
  engine tasks + the bridge) — a Meshtastic broadcast put in front of `up` leaves
  `down` with `hop_limit` decremented, `relay_node` stamped and the encrypted
  payload byte-identical, and both boards then read the copies that come back as
  duplicates rather than relaying their own echoes (one TX each). The MeshCore
  side runs on two boards on **different frequencies** (the shape an MC repeater
  has, and the air model matches frequency, so a copy cannot be heard back):
  `mc_shift = true` puts the group text out one byte longer with `0xa7` in the
  flood path and a packet hash that still dedups against the original,
  `mc_shift = false` moves nothing, and `[mc_relay] path_hash` unset **drops**
  the copy instead of emitting a path-less flood. Two config guards that only a
  fabric can hit are now tested too: `[bridge] enabled` with both shifts off is
  refused, and two radios that resolve to the same transport (for sim, the same
  `medium`+`node`) are refused before a task starts. A second test
  proves `engine::Stop` ends every radio task, which is also what the new
  `ctl shutdown` sets — a cooperative request the scan loop reads at the top of
  its next iteration, so it leaves through its normal exit path and still does
  the final state flush (a signal handler could not, because the loop owns the
  radio and must not be stopped mid-command). `--seconds <n>` sets the same handle
  from a timer (`Stop::request_after`), which is the right way to bound an
  unattended capture: `timeout(1)` kills the process before that flush, so a
  night's seen-cache would be lost with it. `examples/config.sim-fabric.toml`
  runs the whole thing with zero hardware, and the same path was smoke-tested
  live: `ctl --port 7792 send` → heard on `down` → shifted back, `shutdown`
  ended both radios cleanly. **Fabric-aware `replay` landed as 3c below.**

  **Deferred with the re-scope** (kept, not deleted): two *physical* boards on air
  together (the shift itself, both directions, real traffic), cross-radio
  *unicast* policy (declined today: broadcast + floods only), and cross-radio
  MT↔MC pairing. The code and its tests stay; the bench has one CH341 and the
  operator's deployment has one radio.

  **Single-radio multi-preset status (updated 2026-11-27, Phase 3 closed here):**
  - **(a) RX coverage — DONE, quantified.** `coverage.rs` (pure, 7 tests) models
    a slot as heard only when a frame *completes* inside its dwell: `window =
    dwell − airtime`, `cycle = Σdwell + 15 ms/switch`, `coverage = window/cycle`.
    `relay_run_stop` prints the table at startup and WARNs on a zero window (a
    dwell shorter than the frame is blind whatever the switch order). It is a
    model, not a sim hit-rate: the loss is structural (a frame starting in the
    last airtime of a dwell is lost), and a longer dwell trades one slot's share
    for another's — the deliverable is the number, not a false fix. At 128 B the
    two-slot combined plan reads `cycle=3327 ms`, 250 ms window, 7.5 %/slot;
    smaller real frames score higher (~60 B MT text ⇒ ~36 % for the same dwell).
  - **(b) Dwell / `rx_timeout` per family — DONE.** `Slot.dwell_ms` is `Option`;
    unset ⇒ airtime(128 B) + 250 ms headroom, floored at 500 ms. Derived values:
    SF11/250 ⇒ 2250 ms (MT), SF7/62.5k ⇒ 1047 ms (MC), SF11/62.5k(LDRO-on) ⇒
    ~9.5 s. The flat 1500 ms was blind for SF11. `[relay] rx_timeout_s` is now
    consumed (default 10 s; `0` = infinite): finite RX windows, re-armed in the
    idle branch **after `standby_rc()`** (SetRx from RX is ignored by this clone,
    the fact-32 rule), so a window cannot leave the radio deaf.
  - **(c) Combined armed plan — DONE (on air for scan + TX).** MT relay +
    `[mc_relay]` + `[mc_advertise]` on one slot plan (MT 909.375/SF11/250 + MC
    910.525/SF7/62) under a duty budget. Committed template
    `examples/config.combined.toml`; the operator's secrets live in gitignored
    `*.local.*`. Offline: `replay` resolves `path_hash = "auto"` from an existing
    identity file (read-only), so the local combined config replays green (MT relay
    queued; `mc fwd GRP_TXT`/`ADVERT stamp=7d1b09`; echoes dedup). On air: both
    slots armed (`sw=0x24B4` / `0x1424`), coverage banner correct, signed advert
    TX `mode=0x20 irq=0x0001` (121 B / 760 ms) while the MT slot is in the scan.
    A peer's advert copy is not caught in the 2-slot window because it can land on
    the other dwell (~2.8 s after TX in the single-slot run) — silence remains no
    evidence (fact 21); the phone confirms the relay legs.
  - **(d) `rustmesh-spidev` on real hardware — BACKLOG** (no SBC hat on the bench; an
    SBC hat is the normal one-radio deployment, so this is the one still-open
    Phase-3 item).
  - **(e) Per-slot views in one socket/WebUI** — Phase 4 (observability + WebUI).

- 3c **`replay` speaks fabric** (2026-11-24, same night as `rustmesh-sim`): a
  `[[radios]]` config now drives the real `Plan` + `Bridge` + `route()` over a
  capture, dry, printing `bridge would shift up:0 -> down:0 hop=Some(2) …` for
  `expect` to match plus a tally line. `engine::ingress_frame()` was pulled out
  of `offer()` so replay builds the same offer the scan loop does, and
  `Config::radio_slot_of()` maps a script's flat slot index to the
  (radio, per-radio slot) pair the egress table is keyed by. `[mc_relay]` (the
  *single-radio* forwarder) is switched off for a bridged replay — its slot
  indices mean something else once slots are spread over radios, and MeshCore
  crossing is `[bridge] mc_shift`'s job; the harness prints which is deciding.
  What it found immediately: replaying this bench's overnight capture (76–82
  frames, all public channel `ch=08`, armed `[channel] dmb` = `0x78`) granted
  **nothing** — `42 frame(s) offered, 0 shift(s) granted channel=42`. A
  verbatim digipeat needs no key (the same-air engine has always repeated
  whatever header it could decode), so the channel guard became
  `mt_require_channel`, default on; with it off the same capture gives `46
  offered, 31 granted, seen=15` — i.e. the ledger, not the guard, is doing the
  dedup where it should. (That was the partial capture on disk at the time; the
  full 7 h capture is 3d below: `402 offered, 295 granted, seen=105`, gate on =
  `0 granted, channel=400`.)

- 3d **A third-party repeater, caught on air** (2026-11-25; 7 h passive capture:
  589 MT + 3 MC frames, 130 nodes, 73 CRC-failed, `tx=0` throughout). MeshCore
  came back on the **SF7** slot at 07:54Z and 09:54Z — the SF11 slot heard
  nothing all night, fact 16 again. Two of the three MC frames are node `b40142`
  ("🦊 Corruptedstack Rep") advertising and, seconds later, **another
  repeater's forwarded copy of the second one**: header `11` untouched,
  `path_len` `00`→`01`, hash `0x35` as the flood-path entry, payload byte
  identical including the timestamp — fact 20 confirmed by traffic we did not
  write. The engine logged `mc dup flood len=135` and stayed off the air. Both
  are now `examples/airframes-live.hexl`, hand-curated because `airframes.hexl`
  is `gen-frames` output and the generator cannot make another node's advert;
  green as `live_capture_fixture_is_green`. The same capture caught rot:
  `examples/config.scan.toml` carried a duplicate `dwell_ms` and did not parse at
  all, so `Config::every_example_config_loads` now parses **and** validates every
  committed example (gitignored `*.local.*` excluded).

- 3e **MeshCore identity: the bench can now sign adverts** (2026-11-25, offline
  verified; on air pending the radio). Why this instead of chasing the "companions
  do not see the repeat" report: a forwarded flood has the **same packet hash** as
  the original, so every node that heard it — the sender included — drops our copy
  through its `wasSeen` table. That is firmware behaviour, not our bug (fact 20 +
  3d's captured pair), and no frequency choice fixes it. An **advert** is the one
  MeshCore frame whose hash has never been seen, whose signature `Mesh::onRecvPacket`
  checks *before* storing or forwarding, and which a repeater therefore stamps with
  **its** path hash when it forwards it: the copy coming back is a deterministic
  witness that real firmware parsed us.
  Landed: `rustmesh-meshcore::identity` (`Keys` from seed/random, `advert_message`,
  `verify`, `advert_data`, `advert`), `rmesh mc-advert` (identity file `create_new`
  + `0600`, `--verify-only`, `--echo-seconds`, self-echo filtered so a third
  repeater's stamp shows as `[PASS]`), and `[mc_advertise]` in the daemon
  (`name`/`type`/`interval_s`/`key`/`slot`; default off; `monitor` refuses it;
  `[[radios]]` must name `slot`). The scheduling rule is the **timestamp**, not the
  interval: a re-advert not strictly newer is dropped as "Possible replay attack",
  so `last_ts` persists in `[state]` and each advert is `max(now, last+1)`.
  Witness while the bench radio is off the bus: `tools/mc-advert-oracle/check.sh`
  compiles `references/meshcore/lib/ed25519` and runs *MeshCore's* verifier over the
  message `Mesh::onRecvPacket` builds — our advert **VALID**, a live captured
  repeater advert **VALID** (control: the harness is right independently of our
  signer), a 1-bit-tampered copy **REJECTED**. Frame-level 121 B / 760 ms at
  SF7/62.5k.

  **Done on air (2026-11-25 21:15Z).** After the bench radio was physically
  replugged (a clean `USB disconnect` that took three ports of one cluster —
  `AGENTS.md` fact 26), `rspike` printed 6× `[PASS]`, a 30 s `mc-listen` at the
  standard preset heard nothing (`rx=0 phy-err=0`, not even a preamble: silence is
  not evidence, fact 21), and one `rmesh mc-advert --name "rustrepeater bench"`
  (node `7d1b09`, identity `~/.config/rustrepeater/mc-identity.key`, 121 B on air)
  put a **new node in the operator's MeshCore app**. Shipped firmware verified our
  Ed25519 signature, stored the contact and rendered the name — the first
  peer-attributed MeshCore identity from this codebase, and the witness a forwarded
  flood copy structurally cannot provide. Still unwitnessed: a **third-party
  forward** of our advert — the 120 s echo window heard `0 other frame(s)`, i.e. the
  air was silent, no repeater present to stamp it (they advertise on a 2 h timer).
  That is a bonus and not a prerequisite: a node that appeared already proves
  parse + verify + store. Next use is `[mc_advertise]` as the bench's standing
  MeshCore presence — and standing presence earned its keep immediately: the
  daemon's advert was **119 bytes** where the CLI's was **121**, because
  `plan_frame` handed the advert *payload* to the radio instead of the *packet*
  (`[(PT_ADVERT<<2)|route][path_len][payload]`), so peers were silently dropping
  it while our own test suite stayed green (the test indexed the pubkey at
  `[0..32]`, which is the header on a correct frame). Fixed through
  `build_flood_frame` + a `Frame::parse`-level test + a self-verify before TX; the
  corrected advert is 121 B on air and MeshCore's own verifier accepts those exact
  bytes. Lesson written up as AGENTS facts 27/28: grade a new TX path against the
  tool that already works, because two implementations disagreeing by two bytes is
  the cheapest witness there is.

- 3f **Meshtastic device roles: the rebroadcast is a role-derived delay, not
  a flat 200 ms** (2026-11-26): `[relay] backoff_ms = 200` was a flat 200 ms for
  every relayed packet regardless of how the node is configured to behave. Real
  firmware picks a device *role* — `client`, `router`, `router_late` — and uses it
  to pick the rebroadcast window (early vs late), the contention window size, and
  the dupe handling. This lands the same semantics on the MT relay path.

  What landed (`rustmesh-meshtastic::role`, ~150 lines, 18 tests; engine + queue +
  config):
  - **`role = "client"` default** (`[relay] role`, case-insensitive, accepts
    `router_late`/`router-late`/`routerlate`, rejects anything else —
    `CLIENT_BASE` included — at config validation). `ROUTER` rebroadcasts in the
    early window (`random(0, 2*CWsize) * slotTime`); `CLIENT` and
    `ROUTER_LATE` wait in the late window (`2 * CW_MAX * slotTime +
    random(0, 2^CWsize) * slotTime`); both derive CWsize from the SNR the frame
    arrived with (`map(trunc(snr), -20, 10, 3, 8)`, clamped — firmware's Arduino
    `map` has no clamp; the deviation is documented).
  - **Dupe handling** (`FloodingRouter::perhapsCancelDupe`, roleAllowsCanceling
    Dupe): a duplicate copy of a packet we already rebroadcast — `ROUTER` keeps
    the pending relay (`roleAllowsCancelingDupe == false`); `CLIENT` cancels it
    (the packet is already on the air somewhere; repeating it would storm the
    net — `roleAllowsCancelingDupe == true`); `ROUTER_LATE` keeps it but pushes
    it out to the end of the late window (`clampToLateRebroadcastWindow`:
    `p->tx_after = now + getTxDelayMsecWeightedWorst(p->rx_snr)`). The SNR travels
    on the queued `TxItem`, so the clamp reads the *original* packet's SNR, as
    firmware does.
  - **Queue ordering**: `push` inserts by priority then by `not_before` so the
    earliest-due relay goes first; `cancel_relays` / `retarget_relays` (with
    re-sort) implement the two dupe paths.
  - **`rebroadcast_verdict` now rejects id-0** (`NextHopRouter::perhapsRebroadcast`
    ignores id-0 packets entirely, broadcasts included).
  - **Timing math**: slot time `max(2.25, 4.5) * 2^sf/bw_khz + 7.6` ms (SX126x,
    CAD symbols 4). A frame without a measured SNR (offline replay, a failed
    `GetPacketStatus` read) takes the unweighted path: utilization 0 → CW_MIN →
    `random(0, 2^CW_MIN) * slotTime`, identical for every role.

  Escape hatch: `[relay] backoff_ms = N` pins the delay (lab configs — rustmesh-sim
  reports a fixed +10 dB SNR, and a weighted CLIENT path would delay seconds per
  relay in a test). The MeshCore path is untouched: it keeps its own grid/fixed
  delay model (`[mc_relay] forward_delay_ms`/`contention`), falling back to 200
  ms when `[relay] backoff_ms` is unset — the fallback constant is unchanged from
  before, only the *role model* is new.

  Same-air bridge shifts carry no SNR yet: `queue_shifts` uses the unweighted
  role model (documented deviation; a bridge shift re-airs a frame the egress
  radio never heard, and inventing a SNR for it would be a lie about the egress
  slot's airtime).

  **Deferred**: `next_hop` rebroadcast rule; hop-upgrade (`removePendingTXPacket`,
  a worse-hop_limit copy replacing a pending one); the `isRepeated` re-relay of
  reliability-retransmission frames; `CLIENT_BASE` with its favorited-node rule;
  the LoRa-only guard in `perhapsCancelDupe` (our decode carries no explicit
  `transport_mechanism` field — the dupe handling applies to any decodable
  broadcast frame, documented); bridge-shift SNR carrying.

**Phase 4 — observability + WebUI**
- **Backend landed 2026-11-27** (`[web]`, `crates/rr-daemon/src/web/`): axum REST
  + websocket over the *same* views the companion socket serves — `server::dispatch`
  is one implementation with two transports, so `rmesh ctl status` and
  `GET /api/status` cannot drift. Routes: `/`, `/openapi.json`, `/api/status`,
  `/api/packets` (newest-first or `?since=` cursor + `truncated`), `/api/nodes`,
  `/api/send`, `/api/shutdown`, `/api/events` (WS: `hello`/`backlog`/event/`lag`),
  `/api/config` (redacted), `/api/config/effective`, `/api/config/validate`,
  `/api/config/apply`.
  - **The scan loop owns the radio**: no handler touches the chip. `send` and
    `shutdown` park requests; `apply` writes the file (backup + atomic rename)
    and answers `restart_required` instead of pretending to retune a live run.
  - **Auth is two shared credentials, not JWT** (documented deviation — a
    single-tenant local daemon has no session to issue): the **admin password**
    (`[web] admin_password_hash` — an Argon2id PHC string that
    `rustrepeater passwd <config.toml>` computes and writes — or
    `admin_password_env`/`admin_password`), offered as HTTP Basic with the user
    `admin` or empty, and the **bearer token** (`[web] token`/`token_env`). Either
    one opens `/api/*`, neither is required, and a listener that holds neither
    answers every request and ignores any credential offered to it. `?token=` and
    `?auth=` are accepted only on a request that asks to upgrade the websocket;
    a secret is compared in constant time (`ct_eq`) or verified as an Argon2id hash,
    and `/` and `/openapi.json` stay public. A
    `listen` outside loopback with no credential is a startup **warning**, not a
    refusal — a credential over cleartext authenticates without encrypting, so it
    was never what made a LAN bind safe.
  - **Secrets never leave**: redaction is by key-name substring (`psk`, `secret`,
    `token`, `password`, `private`, …) over the *file*, so it over-redacts rather
    than leak; `[mc_advertise] key` is a path and stays. `apply` refuses
    `409 secret_loss` when a candidate drops a secret the running config holds —
    the redacted document cannot be round-tripped.
  - **Cursor**: `LogEvent.seq` is monotonic and survives a restart (`[state]`
    restores the tail *and* the counter), which is what makes `?since=` and the
    WS `lag` frame meaningful.
  - **RSSI/SNR "survey" is passive** — per-slot last/min/max + a 16-bucket
    histogram from arriving frames; a failed packet-status read is skipped, never
    recorded as 0 dBm. An active CAD sweep is not exposed (it would mean the HTTP
    thread doing radio work).
  - **OpenAPI 3.1 is hand-written and checked**: a test asserts the document's
    path/method set equals `web::ROUTES`, and that every entry answers on the live
    router (no 404) while a wrong verb is 405.
  - Smoke-tested against a `backend = "sim"` run: status/packets/nodes/send,
    redaction, `secret_loss` refusal + override, a raw-handshake websocket (hello,
    live event, `since=` backlog, kind filter). The gate itself is graded by router
    tests — `a_token_gates_the_api_and_not_the_docs`,
    `the_admin_password_is_a_credential_on_its_own`,
    `basic_accepts_the_admin_user_and_nothing_else`,
    `a_query_credential_is_honoured_on_a_websocket_upgrade_only`. Reference:
    `docs/web-api.md`.
- **SPA landed 2026-11-27** (`ui/`): Vite + React + TypeScript, hand-rolled CSS
  design system, no component kit, no router library. `build.rs` copies
  `ui/dist` into `OUT_DIR` and `web/assets.rs` embeds it with `rust-embed` —
  `cargo run -p rr-daemon` serves the frontend with zero extra files and no node
  toolchain on the host. `GET /` speaks HTML to a browser and JSON to curl;
  unknown extensionless paths fall through to `index.html` (client router
  owns them); unknown `/api/*` never returns HTML (JSON 404); hashed `/assets/*`
  are immutable, `index.html` is always `no-cache`. Routes: `/` (overview:
  per-slot coverage/duty bars, signal histograms, signal stats), `/events`
  (live console: grouped rx/tx/adv/phy chips, frozen pause, resync on
  `lag`/`truncated`), `/nodes` (neighbours), `/tx` (send, monitor→409, honest
  shutdown), `/config` (effective plan read-only; a paste-a-candidate TOML editor
  with validate + apply + restart_required — never a round-trip of the redacted
  file). Credentials live where their lifetime belongs — the admin password in
  `sessionStorage` (`rustrepeater.auth`, so a closed tab forgets it), the bearer
  token in `localStorage` (`rustrepeater.token`) — sent as an `Authorization`
  header on REST and as `?auth=`/`?token=` on the WS handshake only, to the same
  origin only.
- **Snoop + metrics + the air pulse landed 2026-11-28.** `/api/snoop` and
  `/api/snoop/events` are a second, larger ring (`SNOOP_CAP = 5000`) of
  **structured** decode records — airframe, slot, channel hash and (once a key
  opened the frame) channel name and plaintext, rssi/snr, addressing, flood
  path — filled in the RX path beside the log line, because "which slot heard
  it" and "was it readable" are the two questions the page has to answer and
  neither survives being parsed back out of prose. `/api/metrics?minutes=` is
  the engine's counters bucketed per minute (`METRIC_CAP = 720` ≈ 12 h), every
  value a **delta of a since-start counter `/api/status` also serves** — no
  second probe that could measure the same thing differently. The identity a
  stacked chart depends on is **`frames == mt + mc + crc`**: the per-slot
  counters count every hearing the PHY reported, so unparsed frames are the
  third term, and an earlier `mt = rx` put a MeshCore frame in two stacks of
  one column. On the page: `/snoop` (newest first, slot + channel chips, an
  explicit *encrypted — no armed channel for hash 0x…* instead of a blank,
  retention including "all the daemon holds" in `localStorage`), `/metrics`
  (hand-rolled SVG — stacked columns and step lines, minute columns capped at
  240 — both of the endpoint's caveats printed on the page), and an **air
  activity** row on `/` that pulses for a heard frame *and* for one this radio
  put on air, with failures counted beside the TX mark rather than as a
  transmit. Verified in a real browser on live air (RX LED hot, `air-flash`
  0.26 s, 24 trail marks, rows carrying `channel 0x08` unreadable because only
  `dmb` is armed) and on two `rustmesh-sim` boards (TX LED hot, decoded snoop rows,
  charts with positioned nonzero columns).
- **Identity broadcasts became operable, and the daemon speaks MQTT**
  (2026-11-29). The two scheduled transmits — the signed MeshCore advert and the
  signed Meshtastic nodeinfo — had config tables but no control surface, so the only
  way to stop one was to edit TOML on the box. `POST /api/config/adverts` and
  `POST /api/config/nodeinfo` (one module `web/advert_api.rs`, one body shape) now
  write `enabled`/interval/name/slot/key-path and answer `restart_required`, with the
  rules the file already enforced moved up into the route: interval floors,
  MeshCore's name alphabet, and **a file that no longer parses is refused before any
  value rule**, so a browser tab holding a stale draft reads as a parse refusal
  rather than overwriting an operator who edited the file by hand. One route is the
  other one's guard: `path_hash = "auto"` takes the advertising identity's own key
  prefix (fact 29), so disabling `[mc_advertise]` would silently destroy a relay's
  stamp — that write is refused, by `[mc_relay]`'s writer, the only route that can
  answer the question. `key` is a filesystem **path**, so these routes are
  deliberately not gated by `[web] key_edits`: that gate exists to stop a secret
  crossing a cleartext link, and no secret is in the body.
- The identity the API answers is the identity the loop is **using**
  (`server::IdentityView`, pushed by `engine::push_identity` at startup and after
  every identity transmit — the `[mc_advertise]` branch had been left out, so a bench
  that advertised every 15 minutes kept answering `sent = 0` until something else
  pushed): `/api/status` gained `identity` plus `now`, the clock `next_epoch` counts
  down against, so a countdown is never browser time, and both `/api/config` and
  `/api/config/effective` carry the same `nodeinfo` view so the two cannot disagree
  about which `[nodeinfo]` is armed.
- `[mqtt]` publishes `<root>/status` (retained, and the Last Will carried in
  CONNECT), `<root>/rx`, `<root>/tx` and `<root>/metrics` over a **hand-rolled
  MQTT 3.1.1 codec** (`mqtt_proto.rs`, std only — no dependency for a protocol this
  small), from a thread that is a *reader* of the same `Shared` the web API reads, and
  it needs no `[web] listen`. A `<root>/tx` row is a **receipt** — only the kinds the
  engine logs after a burst (`tx`, `mc-adv`, `nodeinfo`), the same list the
  dashboard's air pulse calls a transmit, pinned both ways by a test that scrapes
  `engine.rs`; the fact-32 `mode`/`irq` ride along as `chip`, absent rather than
  `0x0000` when no register was read. The bus's `identity` block carries
  `sent`/`next_epoch` and nothing else: a topic any LAN host can subscribe to is not
  where a node's name or key path belongs, and a test asserts no key, key path or
  token string ever reaches the encoder. A clean stop is **ordered, not hoped for** —
  the loop waits `Publisher::finish` (2800 ms) for the retained `reason:"clean"`
  PUBLISH before the session sends DISCONNECT, or the broker's Will overwrites our own
  statement of what just happened. Verified against a real mosquitto 2.0.22: retained
  status, per-minute metrics, rx rows (solo and per-radio on a fabric), the Will after
  `kill -9`, the goodbye after `ctl shutdown`, and a client-id collision that the
  broker resolves by dropping one connection (MQTT-3.1.4-2), which a fabric now avoids
  by giving each member its own id.
- **The publisher now answers "is it publishing?"** — `GET /api/status` carries an
  `mqtt` block (`server::BusView`) because otherwise `[mqtt]` silence has two
  identical-looking causes: no table, and a broker that will not answer. The
  connection fields come only from the thread that owns the socket (CONNACK, a failed
  connect, a clean DISCONNECT), because a reader cannot know what that thread is
  between; `publishes` is the one shared counter it bumps after each accepted row; a
  run that never spawned a thread answers the row from the table itself
  (`bus_view_off`, so `password_env` naming an unset variable reads `configured: true`
  with the error that says why, while no table at all says so in its own words);
  `last_error` outlives a reconnect, because *why* is the question; and the live note
  names the retry delay the code is actually sleeping. Nothing in it can carry a
  credential — the table's only secret is the name of an environment variable.
- **Docker**: 3-stage `Dockerfile` (node builds `ui/dist` → cargo → Debian-slim
  runtime with libusb and no toolchain) and `docker-compose.yml` with `radio` and
  `sim` profiles; the CH341 is granted by device *type* (`c 189:* rmw`), not by host
  path, and the seeds are repo files so `every_example_config_loads` — which now walks
  `container/` too — refuses a seed that carries a secret. **The image has never been
  built or run here**: `/var/run/docker.sock` is `root:docker` 0660 and this user is
  not in that group, and
  `docs/containerization.md` states that instead of implying otherwise.
- **Still open**: `rustmesh-spidev` on real hardware (3d). The per-slot views landed
  with the slot editor (`/slots`), and browser-side validation is no longer
  open — the dashboard has been driven in a real browser over the LAN and in a
  headless one against both live air and the sim fabric.
- Original plan line, for the record: axum REST (config get/apply/validate,
  status, neighbors, packet log, radio scan) + WS live packets; live noise/RSSI/SNR
  + airtime charts; JWT auth; minimal SPA; OpenAPI contract from day one.

**Phase 5 — stretch**
- KISS serial modem backend (ESP32 modems, RNode), meshtasticd-TCP companion
  injection (read-only monitor/mqtt bridge), GPS/sensors, MT↔MC app-bridge plugin,
  OTA/packaging.
- **Docker is done, unverified.** `Dockerfile` (node → cargo → debian-slim, three
  stages, no shell form, no `--service`, no `USER 0`) + `docker-compose.yml`
  (`radio` and `sim` profiles, `restart: unless-stopped`, device access by USB device
  *type* rather than host path) + `container/*.toml` seeds held to the same parse and
  validate as every example. The verification host's docker daemon was not reachable
  in the session that wrote them, so `docs/containerization.md` records them as
  unbuilt rather than describing them as working. Building the image once, and
  confirming `docker compose --profile radio` actually gets the CH341 through
  `device_cgroup_rules`, is the operator's first job on a real deploy.
- **`docker stop` and `systemctl stop` stop us cooperatively** (fact 41): SIGTERM and
  SIGINT park the same `engine::Stop` that `rmesh ctl shutdown` parks, so the state
  file is written and the bus good-bye is published — measured 305 ms from signal to
  exit, well inside docker's 10 s and systemd's 90 s defaults. A second signal restores
  `SIG_DFL` and re-raises (`128+signum`), which is the operator's escape hatch and the
  only thing that still skips the flush. That part *was* verified, on the real CH341
  bench, because a container host only ever asks with a signal; what is still
  unverified is the image build itself.
- **MQTT is a publisher only.** No subscription means no inbound TX path — see the
  open questions in §5 before adding one: an HTTP body can be refused with a 400, a
  broker message has nowhere to refuse to.

- **Survey scanner (`[survey]`, 2026-12-01)** — the operator's "scan whatever
  the radio supports" ask, landed as a passive run mode rather than a slot
  plan: `rustrepeater survey cfg.toml` walks a grid of (frequency × SF ×
  bandwidth) combinations with 2-symbol CAD probes and never transmits
  (`POST /api/send` refuses with `code:"survey"`). The design is built on
  fact 44's measured physics: cross-combo CAD is blind (chirp slope
  BW/2^SF never collides in the grid), so the survey visits every combo
  itself; detPeak sf+16 is the measured false-alarm lever (14.4% → 2.4% on
  the quiet control, and the busy air still answered 8.6% at the stricter
  sf+19); a GetRssiInst energy pass (67 ms/frequency, ~7 s for the whole
  902–928 band) orders targets loud-first as a hint, never a verdict; and
  per-combo baseline rows at `survey.baseline_hz` measure the false-alarm
  floor live. `/api/scan` answers the rows with the honesty note that zero
  hits means "sampled and heard nothing", not proof of emptiness. Sync
  rotation (Meshtastic 0x24B4 / MeshCore-private 0x1424 / LoRaWAN-public
  0x3444) turns repeated undecodable hits into airframe identification.
  Verified offline on `rustmesh-sim` (injected frame decoded, zero on-air
  transmits); the on-air trial is the operator's next datum. The trial's
  own finding then shaped the second tier: a coarse point half a bandwidth
  off-center CAD-detects an air all day and demodulates nothing (the trial
  sat on 906.75/907.0 with the MT air live at the 906.875 midpoint and
  decoded zero), so a coarse row that keeps detecting earns a fine lattice
  walk (offsets in `bw/4` out to ±step/2, the midpoint always a point) and
  the energy map re-runs every few cycles as a second candidate source; rows
  persist in `[state]` across bounded restarts.

**Preset menu, region filter and one-click starting plans LANDED (2026-12-02).**
Two of the operator's three asks, plus a correction: the "switchable groups"
idea was tried and **removed** the same day — the operator wanted an easy click,
not a named-plan surface, so `[[slot_groups]]` and `/api/config/groups` were
deleted and replaced by `starters` (three plans, one button each, drafts only,
never a write on their own).
1. **The full Meshtastic preset table** (`rustmesh_meshtastic::presets`) with firmware's
   own slot arithmetic, MeshCore's region presets, and `GET /api/config/presets`
   serving `regions` derived from the rows. Region is view state; it is never
   written into a draft or the file.
2. **`starters`**: Meshtastic LongFast, MeshCore US standard, both airs. Each
   names preset ids, and `/api/config/presets` answers them from one place so the
   UI cannot invent a blend. A click fills the drafts through the same
   `presetPatch` a picked preset uses; nothing is written until Apply.
3. **`POST /api/config/slots` writes.** It splices the slot region and writes it
   through `config_api::write_toml` (the `.bak`/mode path `apply` and the channel
   editor use); a plan that did not move answers `changed:false,
   restart_required:false` and writes nothing. `apply` stays the writer for
   arbitrary pasted TOML.
Verified: presets/starters tests (every starter id resolves), 25 slots tests
(rewritten to the write contract), the full workspace green, clippy clean, and a
browser pass over `/slots` with the three starter buttons and the EU-433 / US
region filter.

## 5. Open questions (blocking further work)

1. **Hardware on hand**: which and how many? (MeshToad V1/V2/V3 ×N? RPi SPI hat?
   ESP32 for KISS? Host = RPi or x86?) Decides backend priority & allows the
   Phase-0 spike; without any hardware I can only build sim-tested code.
2. **License** — *answered*: **GPL-3.0-or-later**, matching the GPL references
   this project reads (Meshtastic firmware, YayRF). No GPL crate was taken — the
   behaviour was re-implemented and cited — but the terms no longer depend on that
   judgement. What the ~months would have bought is in
   `docs/protocol-adherence.md` instead.
3. **"Work with both meshtastic and meshcore"**: per §2.1 — assume isolated
   networks (v1)? Any desire for an app-level bridge?
4. **Frequency-shift repeater** (same Meshtastic network across two radios/
   freqs, `[[bridge]]` in sketch) — **answered 2026-11-25: slot-scanning is
   enough**; one radio with many presets is the deployment, and the fabric that
   would do the shift is implemented but out of scope.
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
- **Licence bookkeeping, not GPL contamination** — the project is
  GPL-3.0-or-later now, so a GPL reference raises no contamination question.
  What is left is honest provenance: nothing is vendored, the checkouts live in
  the gitignored `references/`, and a line taken from one must be cited where it
  lands. The pre-release check is to grep for a reference project's identifiers
  and confirm each one is attributed.
- Meshtastic firmware changes (2.5→2.7: portnum/role additions) — track
  upstream `device-ui` protos; yayrf-core constants may need refresh.
- Slot-scan duty cost: scanning 3 slots loses RX on others (YayRF's known
  trade-off). **Accepted**, because one radio *is* the deployment (2026-11-25
  re-scope): the multi-radio fabric would remove the trade-off but is out of
  scope, so this is managed by dwell policy and by measuring the loss instead.
