# AGENTS.md — working notes for AI sessions

Read this first, then PLAN.md (design + roadmap + the verified-hardware
findings in §1.3). Do not re-derive what is written here; it cost hours.

## Project in one line

Linux LoRa repeater daemon: host-side SX1262 control over CH341 USB radios
(MeshToad), Meshtastic+MeshCore airframes, multi-slot CAD scheduler, axum
WebUI later.

## Current phase

Phase 0 (hardware bring-up) **complete** — all `rr-spike` probes pass on
the dev host. Phase 1 (single-radio Meshtastic relay daemon): **TX AND RX
both verified on air 2026-11-22.** Monitor decodes live LongFast frames
(SNR matches gateway DB); tx-test heard csbo (!40893fb6) on the private
dmb channel plus an exact-length loopback of its own frame
(`[PASS] loopback echo`). RX fixes were: `0x00` pad fillers (0xFF kept
MISO disabled in RX), meshtasticd-exact unaddressed-read framing
(`[11 00 00]` spacer + exactly `out+read+1` IN bytes — 0x13/0x14 ARE
implemented; the old "unimplemented/wedge" verdict was our over-clocked
framing), IRQ clear mask 0x43FF, RSSI = −raw/2. Post-TX wedge is gone.
Modular refactor + protocol-layer crates (`rr-meshtastic`, `rr-meshcore`,
`rr-radio`) and the `rr-cli` one-shot tool are done and pushed. **Phase 2
started:** first finding — CAD is not implemented on this clone (fact 13),
so multi-slot scan = time-sliced RX dwell (PLAN §1.3-17). 2b multi-slot
engine + 2c MeshCore RX codec are landed (`rr-meshcore`: framing, dedup
hash, AES-128-ECB group channels; MC air facts in PLAN §4). MC relay TX
is deliberately NOT enabled (flood-forward risk on live MC nets). MC params
are now live-confirmed bidirectionally (2026-11-24): 910.525 MHz /
SF7 / BW62.5 / CR5, sync **0x1424**, preamble **32**, **LDRO off** —
MeshCore's shipped region preset (the same net ran SF11 earlier that day:
facts 16/17; long-form radio doc `docs/low-level-radio.md`).
Phase-2 infra
landed: companion socket `f153ce2` (newline-JSON status/packets/send +
`rr-cli ctl`), state persistence `fd1a9d2` (seen-cache + event-log tail,
atomic flush, restore at start), MC RX-side relay helpers `ecc1734`
(seen-ring dedup + advert logging in the engine; flood loop-guard
helper). User-side RX/TX confirmation is DONE live on both airframes; the
CLI is now symmetric per protocol (`mt-send`/`mc-send`,
`mt-listen`/`mc-listen`, presets in `args::Proto`) and README.md documents
usage. Per-slot duty accounting, `[neighbours]`, opt-in `[mc_relay]` and
advert logging landed (`803c544`); device selection + the UNTESTED `rr-spidev`
backend (`c3f881a`); the `devices`/`probe` detectors (`579aeec`). **Phase 3
started:** multi-radio fabric — `[[radios]]` + `radio = "<name>"` on slots,
`Config::per_radio()` derives one single-radio Config per radio so the proven
scan loop runs N times unchanged; `fabric.rs` = one task per radio + one bridge
task over bounded non-blocking channels; `bridge.rs` = the cross-radio policy
(4 guards, digipeater hop rewrite, MC cross-radio opt-in). Policy and fabric are
verified offline and by live smoke test with the 2nd adapter absent; **two
boards on air together is still to be done**. Remaining Phase-2 items are
listed in PLAN.md §4 (MC adverts→neighbours, MC relay TX behind an opt-in,
yayrf-sim harness, spidev on real hardware): the round-robin MT+MC verify and
"MC decode inside the live scan loop" are DONE — one scan loop relayed MT
frames and decoded MAC-ok MC group texts in the same run.

## Commands

`monitor` really is RX-only from 2026-11-24 on (`main.rs::is_monitor`): the
single-radio dispatch ignored the mode and ran the relay loop, so every bench
log before that labelled "monitor" — including the Phase-2 on-air evidence
above — actually transmitted relays. The header now prints `[monitor]` and the
per-slot table stays `tx=0` while traffic is heard, which is how to prove it.

```sh
cargo fmt --all && cargo clippy --workspace   # must be clean before commit
cargo test --workspace                        # rr-core codec/dedup/queue tests
cargo run -p rr-spike                         # full bring-up; expect 6× [PASS]
cargo run -p rr-spike -- --modes | --tcxo | --scan | --hyb
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.toml  # RX only ([monitor] in header)
cargo run -p rr-daemon -- tx-test crates/rr-daemon/examples/config.toml
cargo run -p rr-cli -- mt-send "hello mesh"                       # Meshtastic TX
cargo run -p rr-cli -- mc-send --mc-secret 'name=<b64>' "hello"   # MeshCore TX
cargo run -p rr-cli -- mt-listen --channel <n> --psk '<b64>' --seconds 30
cargo run -p rr-cli -- mc-listen --mc-secret 'name=<b64>' --seconds 30
cargo run -p rr-cli -- ctl status | packets | send                # daemon socket
cargo run -p rr-cli -- <cmd> --help                               # all flags
cargo run -p rr-cli -- devices              # radios present + how to pick one
cargo run -p rr-cli -- devices --all-usb    # every USB device, CH34x ids annotated
cargo run -p rr-cli -- probe                # + reset each radio: does it answer?
cargo run -p rr-daemon -- devices cfg.toml --probe   # same, probe EVERY radio cfg names
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.fabric.toml  # [[radios]] → N tasks + bridge
cargo run -p rr-cli -- ctl --port 7791 status       # per-radio socket (base port + radio index)
```

Device selection (two radios on the bench): `--usb <bus:addr|port=<path>|
serial=<s>>` on any rr-cli command and on the daemon (`monitor cfg.toml --usb
port=3-2`), or `[radio.usb] port = "3-2"` in config. bus/address move on every
replug/reboot — **port path is the stable one**; ambiguous/unmatched opens
print the adapter list. `rr-spike --usb <sel>` probes one board. SPI: `[radio]
backend = "spidev"` (+ `[radio.spi]` device/chip/pins) or `rr-cli --spi
<node> --pins reset=..,busy=..,irq=..` — compiles, never tested on hardware.

The CH341 on the dev host is VID:PID `1a86:5512` (currently bus 3, address
3 — bus/address change on every replug/reboot, the tools auto-scan;
`lsusb` to confirm).

## Verified hardware facts (do not re-debug)

All in PLAN.md §1.3; highlights that bite hardest:

 1. **CS toggle per command + IN-echo drain are mandatory** (§1.3-15):
    CS=GPIO0 must go low→high around every 0xA8 stream packet (commands
    latch on the rising edge; our stack never touched CS → nothing ever
    latched), and the CH341 echoes every EP2 OUT on IN — unread echoes
    stall the bridge. The old "LSB glitch / bit-bang odd opcodes" theory
    is RETRACTED; the bit-bang routing is retired (2026-11-22) — all
    commands go through the CS-bracketed 0xA8 stream path now.
 2. **Unaddressed Get* reads WORK but need meshtasticd-exact framing**
    (§1.3-16): bracket with `[11 00 00]` filler and clock EXACTLY
    `out+read+1` IN bytes — longer clocks wedge MISO (that, not
    "unimplemented opcodes", was the earlier wedge). Data at `miso[2]`
    (`[stale, status, data...]`); GetRxBufferStatus 0x13 read2 →
    `[payloadLen, bufPtr]`; GetPacketStatus 0x14 read3 → rssi=−raw/2,
    snr=dB×4. Do NOT use the 0x076D/0x0904/0x0440 register mirrors —
    stale/irrelevant on this clone.
3. **Mode bits are `status & 0x70`** (0x20 RC, 0x30 XOSC, 0x40 FS,
   0x50 RX, 0x60 TX), not `>>5`.
4. **TCXO is mandatory** here (SetDio3Tcxo 0x97, voltage code 0x02,
   ~100 ms settle) — without it SetTx/SetRx/Standby(XTN) are ignored.
5. **Never gate on calibration** (0x89/0x98): fails on this unit and
   aborts TX. openhop works because it (accidentally) never runs it.
 6. SPI reads are fine in RX mode when meshtasticd-framed (§1.3-16);
    meshtasticd polls GetIRQ in-RX. Our stack readies standby-first too.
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
 13. **No CAD on this clone** (spike `--cad`, §1.3-17): SetCAD accepted
     but never fires CADDone/CadDetected (register or DIO1); chip idles at
     FS. Phase-2 slot scan = time-sliced RX dwell (RxDone is sync-word
     filtered → self-classifying), not CAD. Do not re-probe CAD.

 14. **Sync word is register 0x0740, and this clone HONOURS its writes**
     (§1.3-18 revised 2026-11-24). It is NOT part of SetPacketParams.
     Reset value is **0x1424**; writes stick (`0x0740 <- 14 24` / `24 B4`
     / `34 44`). Meshtastic uses sync byte 0x2B -> **0x24B4**; stock
     MeshCore/RadioLib private byte 0x12 -> **0x1424**. The old
     "sync-locked to 0x3444 / writes ineffective" verdict was wrong — the
     broken MC link was `open_radio` hardcoding 0x24B4 (MT's sync) for
     MC slots. Public byte 0x34 -> **0x3444** is equally writable; nothing
     on this clone is sync-locked.
 15. **Clone HONORS the LDRO bit** (SMP byte3, §1.3-19): openhop control
     at SF11/250 — LDRO-forced-on heard only preamble+hdr-err (0x0024)
     vs 26 decodes with LDRO-off. Our `ldro_auto()` encoding (byte3=1
     when symbol ≥16 ms) matches openhop's `LDRO_ON=0x01`.
 16. **MeshCore local net = the region standard preset, SF7/62.5k** (revised
     2026-11-24 evening: a three-slot scan heard `meshcore-us` SF7 rx=6 →
     mc=6, two MAC-ok `dmb` decrypts ("corruptedstack T114: Ok/Test", RSSI
     −22 dBm, SNR +12.25 dB, four duplicates deduped) while the SF11 slot on
     the same frequency heard nothing). Earlier the same day the identical
     codec path decoded this net at SF11/62.5k LDRO-on (7 GRP_TXT, 6 MAC-ok,
     RSSI −22..−28 dBm / SNR 7.25..8.5 dB) and the user's device received our
     sync=0x1424 + LDRO-on TX — so the net's SF is a *user setting* that has
     changed under us once; print the slot a frame arrived on, never assume.
     Both decodes used sync 0x1424. RadioLib 7 has `ldroAuto = true`, so LDRO
     follows the SF (on at SF11/62.5k, off at SF7/62.5k), and MeshCore passes
     `RADIOLIB_SX126X_SYNC_WORD_PRIVATE` (0x12 -> **0x1424**). The old
     "LDRO-off / sync 0x3444" openhop capture stays retracted (see fact 17).
 17. **MeshCore's region *standard* preset is SF7/BW62.5, where the preamble
     is 32** (2026-11-24, upstream source; now the tool default, and fact 16
     confirms the local net runs on it):
     `docs/faq.md` — "USA/Canada (Recommended) preset is 910.525MHz, SF7,
     BW62.5, CR5"; `RadioLibWrappers.h` — `preambleLengthForSF(sf) { return
     sf <= 8 ? 32 : 16; }` and `setParams()` calls `updatePreamble(sf)`, so
     the **preamble belongs to the SF** (16 at SF11, 32 at SF7) — never a
     constant. Sync stays **0x1424** (the sync byte is not part of a region
     preset; MeshCore passes `RADIOLIB_SX126X_SYNC_WORD_PRIVATE` in
     `CustomSX1262.h`) and auto-LDRO is **off** at SF7/62.5k (2.05 ms
     symbols); SMP fingerprint `8B 07 03 01 00`, packet params
     `8C 00 20 00 <len> 01 00`. `rr-cli` and the daemon both derive the
     preamble when it is unstated and move it when the SF changes; an SF11 net
     stays one flag away (`--sf 11` / `sf = 11`). Everything
     (freq/SF/BW/CR/preamble/sync/LDRO) is a flag or a per-slot config key —
     the preset is a starting point only.
 18. **An RX-buffer read is only meaningful after an RX-Done** (2026-11-24):
     SX1262 SRAM on this clone survives the soft reset a new process does, and
     the last TX frame is still sitting at the buffer offset, so a listener
     that reads `GetRxBufferStatus`/`ReadBuffer` without gating on
     `IRQ_RX_DONE` will "decode" the previous run's own transmissions. Proof:
     the openhop reference listener replayed our earlier `mc-send` frames
     byte-for-byte (3 distinct, then repeats) at a frozen rssi −115 / snr
     −9.75 — an SNR below the SF7 demod floor. `engine.rs` and `rr-cli listen`
     gate on RX_DONE, which is why they correctly said rx=0 while the
     reference driver "heard" 20 frames. Keep the gate; treat an
     implausible-for-the-SF SNR or a byte-identical repeat as an artifact.
 19. **A MeshCore advert carries its sender's identity before the data**
     (2026-11-24, live + upstream `Mesh.cpp:404`/`:252`): payload =
     pub_key(32) | timestamp(4 LE) | Ed25519 signature(64) | advert data(≤32).
     Parsing flags-first reads `pubkey[0]` as the flags byte, which is how real
     adverts decoded as `adv repeater … name=None` while our (prefix-less)
     fixture decoded names fine. Node id = **pubkey prefix** (`copyHashTo`:
     "hash is just prefix of pub_key") — never the flood path (a zero-hop advert
     has none; a relayed advert carries the relay's hash). Group texts carry no
     identity at all. Signature is not verified: names/positions are claims.
     Build test adverts with `relay::build_advert`, and put the real layout in
     any fixture. See `docs/low-level-radio.md` (advert payload).
 20. **A forwarded MeshCore flood must carry our path hash** (2026-11-24,
     `Mesh::routeRecvPacket` + `Packet.h`): the copy is the heard frame with our
     hash **appended to the flood path** and the count bumped. `path_len =
     ((hash_size-1)<<6)|count`; shipped builds use a **1-byte** hash, so each
     relay adds one byte, and `MAX_PATH_SIZE` is 64. `relay::forward_for_relay`
     does the stamp; `[mc_relay] path_hash` is required by `Config::validate`
     because a verbatim copy is a storm generator (no repeater can see we
     repeated it, and the hop count never ages). Only the leading byte is used on
     a 1-byte mesh. Dedup is untouched: the packet hash is type+payload only, so
     stamped copies still dedup (bench: `len=38` copy of our `len=37` frame →
     `mc dup`). Upstream loop-detect strictness = one sighting of our hash.
     See `docs/low-level-radio.md` (flood relaying).

## Code map

- `crates/rr-ch341/src/` — libusb transport. `device.rs` (open/lifecycle,
  UIO plumbing), `spi.rs` (`spi_frame`: CS-bracketed 0xA8 stream,
  bit-reversed bytes, 0x00 pads, exact `out+read+1` IN clocking),
  `gpio.rs` (UIO pins + retired `bit_bang_bytes`), `enumerate.rs` (adapter
  list + `Selector::parse` for `--usb`, port-path matching), `raw.rs` (lab
  replay). Everything re-exported from `lib.rs`.
- `crates/rr-spidev/src/lib.rs` — `LoraBus` over `/dev/spidevX.Y` +
  `/dev/gpiochipN` (SBC hats). **UNTESTED on hardware**; one spidev
  `transfer()` per frame so CS stays held, MSB-first (no bit-reversal), and
  unmapped reset/busy/irq lines are a hard error rather than a fake read.
- `crates/rr-sx1262/src/` — driver. `bus.rs` (`LoraBus` trait), `ops.rs`
  (opcode/IRQ constants, datasheet-verified), `radio.rs` (`Sx1262`:
  `cmd`/`cmd_read` + `wait_busy` (GPIO4), md-exact Get* framing).
  Re-exported from `lib.rs`.
- `crates/rr-core/src/` — protocol-agnostic: `airtime.rs`, `dedup.rs`,
  `queue.rs`. (Meshtastic wire codec moved to `rr-meshtastic`.)
- `crates/rr-meshtastic/src/lib.rs` — Meshtastic 2.x air frames: header
  codec, rebroadcast verdicts, channel crypto (AES-CTR, Node-validated
  vectors). `rr-meshcore` = MeshCore air frames: `Frame::parse`,
  `packet_hash`, `channel::{channel_hash_variants, calc_mac,
  decrypt_group_txt}` (AES-128-ECB + 2-byte HMAC-SHA256 MAC), `relay`
  (SeenRing packet-hash dedup, flood_would_loop guard, parse_advert).
- `crates/rr-radio/src/probe.rs` — `devices`/`probe` backing: `discover(DeviceQuery)`
  (id filters, `--all-usb`) and `probe`/`probe_with`, which reset the chip and read
  GetStatus twice. Healthy = `0x2a (STBY_RC) → 0x32 (STBY_XOSC)`; 0x00/0xFF = MISO
  stuck (no radio); unchanged = TCXO not powered (§1.3-4) and TX would be ignored.
- `crates/rr-radio/src/lib.rs` — board layer shared by daemon and CLI tools:
  `Ch341Bus`, `Backend` (`Ch341(UsbMatch)` | `Spi(SpiConfig)`), `RadioSpec`
  (plain struct, no config dep), `Radio = Sx1262<Box<dyn LoraBus>>`,
  `list_adapters`, `parse_usb_selector`, `open_radio` (the *verified* bring-up
  sequence — do not clean up), `enter_rx`, `tx_frame`.
- `crates/rr-daemon/src/` — `main.rs` (CLI; refuses `--usb`/`--spi` when
  `[[radios]]` is set, and sends `monitor`/`run` to the fabric when
  `cfg.is_fabric()`), `config.rs` (TOML + mapping to `rr_radio::RadioSpec`,
  `[[slots]]`/`[[mc_channels]]`/`ldro`, `[[radios]]` + `[bridge]`,
  `Slot::preamble()` (unset ⇒ MT 16, MC 32 at SF≤8 else 16),
  `per_radio()` = one derived Config per radio: `[server] port + n`,
  `path-<radio>.json`), `engine.rs` (relay/monitor scan loop, handle_rx,
  companion-socket TX between dwells; `relay_run_link(…, Option<Link>)` is the
  fabric hook — `offer()` publishes ingress frames, `queue_shifts()` drains
  bridge shifts into the local TxQueue *and pre-records them* so our own air
  copy dedups), `bridge.rs` (cross-radio policy: `Policy`/`Bridge`/`Ingress`/
  `Action` + the four guards and the (packet, radio) shift ledger — pure, no
  I/O, unit-tested), `fabric.rs` (`Plan::build` egress table, `Link`/
  `IngressFrame`/`Shift` over `sync_channel` 256/64 with `try_send` + drop
  counters, `route()` = the whole decision path for tests, `start()` = N radio
  tasks + the bridge task), `server.rs` (newline-JSON companion socket on
  127.0.0.1 — `[server] port`; status/packets/send; `rr-cli ctl`
  client; status names its `radio` and carries bridge_offer/tx/drop),
  `txtest.rs`.
- `crates/rr-cli/src/` — one-shot CLI ("runs and dies"), symmetric per
  airframe: `mt-send` (alias `send`) and `mc-send` for TX, `mt-listen`
  (alias `listen`) and `mc-listen` for RX (`listen --protocol mt|mc` is the
  generic form), plus `ctl` for the daemon companion socket (`status`,
  `packets --n`, `send [--protocol]`). `args.rs` holds the tiny flag parser
  and `args::Proto` — the two live-confirmed presets (MT 906.875/SF11/250/
  0x24B4, MC standard 910.525/SF7/62/0x1424 with the preamble derived from
  the SF) that every `--freq/--sf/--bw/--cr/
  --preamble/--sync-word/--ldro/--usb` flag can override. Repeatable
  multi-slot listening is still the daemon's job.
- `crates/rr-spike/src/main.rs` — the lab notebook. `main()` runs the
  full bring-up in the *verified order*; the other flags are diagnostics
  (`--cad` = Phase-2 CAD feasibility, see fact 13). When you learn
  something new about the chip, add a probe here first.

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
- `docs/low-level-radio.md` (committed): the long-form hardware behaviour
  document — CH341 transport rules, proven bring-up/RX/TX byte sequences,
  SetModulation/SetPacket/sync encodings, register errata, failure→cause
  table. Read it before touching `rr-ch341`/`rr-sx1262`/`rr-radio`; update
  it when you learn something new (probe it in `rr-spike` first).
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
