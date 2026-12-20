# Low-level radio notes (MeshToad + SX1262 clone over CH341)

**Purpose.** This is the “read this before touching the radio” document: the
hard-won, bench-verified behaviour of the MeshToad V3 / CH341 / SX1262 stack.
It exists because several plausible-looking ideas (bit-banging, CAD, sync
writes in packet params, LDRO-off MeshCore) were wrong on this hardware.
Everything below is either verified on the bench (`rspike` 6× `[PASS]`) or
explicitly marked uncertain.

Last verified on air: **2026-11-24** — bidirectional MeshCore link with
`910.525 MHz / SF11 / BW 62.5 kHz / CR5 / preamble 16 / sync 0x1424 /
LDRO ON`.

Which MeshCore preset the tools *default* to is a separate question from what
is verified here: the default is the region **standard** (§14), and SF/BW/CR/
freq/preamble/sync/LDRO are always configurable per slot or per flag, so a net
on the older SF11 net above needs one number changed, not a rebuild.

Do not use the private channel keys in this file. They live in the
gitignored local config, never here.

---

## 1. Board, bus and pin map

MeshToad V3 (`ch341-usb-sx1262`) on the dev host:

- USB: CH341 bridge, VID:PID `1a86:5512`. Bus/address changes on every
  replug; never hardcode it in tools. The stack auto-scans, and one adapter
  needs no selector at all. `rmesh devices` (or `rustrepeater devices`) lists
  what is present with the flag that selects it; with two radios on the bench,
  pin one by **physical topology** — `--usb port=3-2` /
  `[radio.usb] port = "3-2"` — because that survives replugs and reboots while
  bus/address do not. This unit also answers `iSerialNumber`
  (`--usb serial=20003089`), so a serial selector works here even though bare
  CH341 parts usually expose none. `rmesh devices` prints all of this;
  `--all-usb` widens the scan to every device and annotates the WCH ids, which
  is how you find a bridge that answers a `pid` other than 5512 (a CH341 left in
  serial mode answers `7523` and is not an SPI bus at all).
- Radio: SX1262-class die. This unit answers the version-string register
  with `SX1261 V2D 2D02`; do **not** trust the marketing name. It behaves
  like a stripped SX1261/SX1262 clone.

| CH341 GPIO | Signal | Direction / use |
|---|---|---|
| GPIO0 | CS | output, low→high around **every** SPI command |
| GPIO1 | RXEN | output; **LOW during TX**, HIGH in RX (FEM RX enable) |
| GPIO2 | NRST | output reset, active low |
| GPIO3 | SCK | SPI clock |
| GPIO4 | BUSY | input; poll LOW before commands |
| GPIO5 | MOSI | SPI data in |
| GPIO6 | DIO1/IRQ | input; TX-done / RX IRQ edge |
| GPIO7 | MISO | SPI data out |
| DIO2 | RF switch | chip-controlled TX/RX RF switch |
| DIO3 | TCXO supply | 1.8 V, mandatory on this module |

Reference settings for the same board via openhop’s driver:
the sibling `openhop_repeater` checkout's `radio-settings.json`.

---

## 2a. Transport backends: one contract, three implementations

`Sx1262<B: LoraBus>` sits on a four-method contract (`rustmesh-sx1262::bus`):
`gpio_dir/gpio_write/gpio_read` plus `frame(cs, out, read_len)`. A frame is
**one** CS-bracketed transaction with a fixed shape:

```
out bytes … , one status byte , read_len payload bytes     (read_len > 0)
out bytes …                                                (read_len == 0)
```

`frame` returns only the `read_len` payload bytes — the status byte is
skipped — so `rustmesh-sx1262`'s Get* helpers are identical on both transports.
The CS rising edge is what latches a command (§1.3-15), so a frame must never
be split across transactions that release CS.

| Backend | Proven? | Notes |
|---|---|---|
| `rustmesh-ch341` (`[radio] backend = "ch341"`) | **yes** — everything in this document | Every byte is bit-reversed by the bridge (it shifts LSB-first), CS is GPIO0 toggled around each 0xA8 stream, and IN is clocked `out+read+1` (§1.3-16) |
| `rustmesh-spidev` (`backend = "spidev"`) | **no — never run on hardware** | `/dev/spidevX.Y` + `/dev/gpiochipN`, mode 0, MSB-first (no bit reversal), one `transfer()` per frame so the kernel holds CS. `reset`/`busy`/`irq` lines must be configured: an unmapped BUSY/IRQ read is an error rather than a silent `false`, because a blind busy-wait reproduces the “commands never latch” failure this file already documents |
| `rustmesh-sim` (`backend = "sim"`) | **lab harness, not hardware** — deliberate | A simulated SX1262 whose far end is another simulated chip on a named in-process `Medium`, so N boards share one air with no radio attached. It exists because this bench has one CH341 and the multi-radio fabric needs two: it is selected only by config (never auto-detected, never a fallback), the banner prints `SIMULATED`, and nothing it puts on air leaves the process. It reproduces the rules in this file that the fabric is tested against — sync word is register `0x0740` (reset `0x1424`, writes honoured, §7), CAD never fires (§12), an RX-buffer read before RX-Done returns `(0, base)` because SRAM surviving a soft reset is what makes stale-buffer "decodes" look real (§13), `GetStatus` goes `0x2A → 0x32` only after the TCXO nudge (§11), DIO1 pulses at TxDone, and a frame is audible only to a node armed in RX on a matching freq/SF/BW/CR/LDRO/sync/IQ. `speed` compresses wall clock only: airtime is still computed, and TX still takes it |

The bring-up sequence `open_radio` runs is the CH341/clone-proven one, and it
is what an SPI board would receive too. It is also what `rustmesh-sim` receives:
`rustmesh-radio`'s tests run the real `open_radio` and `tx_frame` against a simulated
chip and assert the chip ends up on the requested airframe and that the frame is
what the far board's RX-Done-gated read gets back — so the sequence this document
proves is pinned by a test, not just by bench logs. Several verified facts are
board-specific (TCXO voltage code, RX-gain retention, the clone's
unimplemented `GetVersion`, never gating on calibration) and may or may not
apply to genuine silicon — treat a first SPI run as bring-up, and start with
`rspike`-equivalent steps under `RR_SPI_TRACE=1`.

---

## 2. CH341 transport rules (non-negotiable)

These rules came from hours of “nothing ever latches” debugging.

1. **CS toggles per command.** The CH341 does not generate a usable
   per-command CS. `rustmesh-ch341::spi_frame` drives GPIO0 low, streams the packet,
   then high. The clone latches commands on the **rising** CS edge. A command
   without the toggle is a no-op.
2. **Drain the IN echo.** The CH341 returns an IN packet for every EP2 OUT
   packet. If it is not read, the bridge stalls. This includes UIO/GPIO
   writes.
3. **SPI bytes are bit-reversed.** The transport reverses the logical bytes
   before clocking them out.
4. **Pad OUT packets with `0x00`, never `0xFF`.** `0xFF` can leave MISO
   undriven/disabled in RX on this clone.
5. **Unaddressed reads need meshtasticd-exact framing.**
   - Bracket with an `[11 00 00]` filler command.
   - Clock exactly `out_len + read_len + 1` IN bytes. Over-clocking wedges
     MISO (all reads begin echoing `0xA8`).
   - The read framing is effectively `[stale, status, data…]`; the driver
     accounts for that. Do not “fix” it to a nicer-looking 2-byte read.
6. **Bit-bang mode is retired.** The old LSB-glitch / odd-opcode bit-bang
   theory was really the missing CS toggle. Do not resurrect it.

`RR_SPI_TRACE=1` prints every logical SPI frame (`spi out=… read=… in=…`)
from `crates/rustmesh-radio/src/lib.rs`; use it when comparing against openhop.

---

## 3. Opcode summary used by this stack

From `crates/rustmesh-sx1262/src/ops.rs` (datasheet/RadioLib/MeshCore verified):

| Opcode | Command |
|---|---|
| `0x80` | SetStandby (`00` RC, `01` XOSC) |
| `0x82` | SetRx |
| `0x83` | SetTx |
| `0x84` | SetSleep |
| `0x86` | SetRfFrequency |
| `0x89` | Calibrate (do not gate bring-up on it) |
| `0x8A` | SetPacketType (`01` = LoRa) |
| `0x8B` | SetModulationParams |
| `0x8C` | SetPacketParams |
| `0x8E` | SetTxParams |
| `0x8F` | SetBufferBaseAddress |
| `0x91` | SetCadParams |
| `0x95` | SetPaConfig |
| `0x96` | SetRegulatorMode |
| `0x97` | SetDio3AsTcxoCtrl |
| `0x98` | CalibrateImage |
| `0x9D` | SetDio2AsRfSwitch |
| `0x02` | ClearIrqStatus |
| `0x08` | SetDioIrqParams |
| `0x12` | GetIrqStatus |
| `0x13` | GetRxBufferStatus |
| `0x14` | GetPacketStatus |
| `0x17` | GetErrorStatus |
| `0x1D` | ReadRegister |
| `0x1E` | ReadBuffer |
| `0x0D` | WriteRegister |
| `0x0E` | WriteBuffer |
| `0xC0` | GetStatus |
| `0xC1` | SetCad |

IRQ bits (u16): TxDone `0x0001`, RxDone `0x0002`,
PreambleDetected `0x0004`, SyncWordValid `0x0008`,
HeaderValid `0x0010`, HeaderErr `0x0020`, CrcErr `0x0040`,
CadDone `0x0080`, CadDetected `0x0100`, Timeout `0x0200`.
The clone’s IRQ-clear mask is **`0x43FF`** (RadioLib/meshtasticd), not
`0x03FF`; bit 14 must be written too because of a latch quirk.
Timeout is sometimes glued to stray TxDone/RxDone/HdrErr bits as
`0x0263`; mask timeout bit 9 first and do not treat `0x63` alone as RF.

`GetStatus` mode bits are **`status & 0x70`**:

| mask | mode |
|---|---|
| `0x20` | standby RC |
| `0x30` | standby XOSC |
| `0x40` | FS |
| `0x50` | RX |
| `0x60` | TX |

Do not use `>>5`; that was a bug. `GetVersion (0x01)` is not implemented on
this die.

---

## 4. Bring-up: the minimum proven sequence

Do not “clean this up”. The odd commands are here because the clone needs
them.

1. Open CH341, configure GPIO directions, **RXEN = LOW**.
2. Pulse NRST low ~2 ms, high ~1 ms, wait BUSY LOW (cold calibration can
   take a few ms). Throw away the first status read: one undriven byte on
   some USB bridges.
3. `reset()` consumes one throwaway `GetStatus (0xC0)` read (the first
   post-reset byte can be undriven).
4. `SetStandby RC (0x80 00)`, a bare `0x00`, then standby again.
   The bare `0x00` is a trace-derived clone quirk.
5. Read version at `0x0320` (info only), read error status `0x17`.
6. **TCXO**: `97 02 00 01 40` (voltage code `0x02` = 1.8 V, ~5 ms
   timeout); wait ~100 ms. Without TCXO:
   SetTx / SetRx / standby-XOSC are ignored or error out.
7. `SetBufferBase 0x8F 00 00`, `SetPacketType LoRa 0x8A 01`.
8. Clone-only trace bytes retained verbatim: `93 20`, `88 03 16 0A 00 00 00 00`,
   clear IRQ `02 43 FF`, `SetDioIrqParams` all zeros.
9. `Calibrate 0x89 7F` and `CalibrateImage 0x98 E1 E9` are issued but
   **never gated**. On this unit calibration can fail/abort; openhop only
   works because it does not check it either.
10. `SetRegulator DC-DC 0x96 01`.
11. Repeated filler `11 00 00` between operations (trace-verbatim).
12. Read/modify/write registers below.
13. `SetPaConfig 95 04 07 00 01`; `SetTxParams 8E 16 04` (22 dBm, ramp 4).
    Byte-exact RadioLib; do not “fix” it.
14. **Sync word** (see §7): write `0x0740`.
15. Final `SetModulationParams` and `SetPacketParams` for the slot
    (see §5–6). Sync is re-asserted here.

Critical register writes (with the values that worked on the bench):

| Register | Write | Why |
|---|---|---|
| `0x0740` | `14 24` (MC) / `24 B4` (MT) / `34 44` (public) | LoRa sync word |
| `0x08AC` | `96` | boosted RX LNA gain; re-apply **before every SetRx** |
| `0x029F` | `01 08 AC` | retention for the boosted gain across sleep/wake |
| `0x08B5` | `05` (read first) | RC64 / sensitivity errata; keep not gated |
| `0x08D8` | `DE` (read `C8 00`, OR `0x1E`) | PA clamping / antenna-resistance fix |
| `0x08E7` | `18` then `38` | trace-verified helper knobs; do not invent values |
| `0x0736` | `0D` | clone RX re-arm helper; write + read back before SetRx |
| `0x0889` | `04` | PA ramp before TX |
| `0x0903` | `01` / `0F 01 0F` | lab LSB-sensitivity probes only, not a required path |

`0x08AC` is the classic deaf-RX trap: **standby resets it to the
power-saving value**. `set_rx()` must re-write `96` and the `0x029F`
retention value every time it enters RX.

---

## 5. Modulation parameters (`0x8B`) — exact encoding

`8B [sf] [bw_code] [cr_code] [ldro]`

- `sf` = **true** spreading factor, 5..12. `sf_bias = 0`. The old “one SF
  low” theory was retracted; writing SF−1 gives the wrong airtime.
- `bw_code`:

| BW kHz | code |
|---|---|
| 7 | `0x00` |
| 10 | `0x08` |
| 15 | `0x01` |
| 20 | `0x09` |
| 31 | `0x02` |
| 41 | `0x0A` |
| 62 | `0x03` |
| 125 | `0x04` |
| 250 | `0x05` |
| 500 | `0x06` |

- `cr_code = cr - 4` for CR 4/5..4/8 (CR5 → `0x01`).
- `ldro` byte: `0x00` off, `0x01` on.
  **Auto rule:** `symbol_time_ms = 2^sf / bw_khz`.
  LDRO if `>= 16 ms`.
  - SF11/250 → 8.19 ms → **off** (Meshtastic LongFast).
  - SF11/62.5 → **32.77 ms → ON** (MeshCore's older narrow net).
  - SF7/62.5 → **2.05 ms → off** (MeshCore region standard).
  RadioLib 7’s `ldroAuto = true` is the source of truth. The clone also
  honours the bit; a forced mismatch gives preamble + header errors.

`SetModulationParams` must be followed by `SetPacketParams`; CR lives only
in modulation.

---

## 6. Packet parameters (`0x8C`) — exact encoding

RadioLib 7 / meshtasticd send **6 bytes**:

```
8C [preamble_hi] [preamble_lo] [header=00] [payload_len] [crc 01/00] [iq 00/01]
```

- `header=00` → explicit LoRa header.
- `crc=01` for the Mesh nets used here. The SX1262 hardware CRC is checked
  and stripped before the payload reaches the host.
- `iq=00` → standard IQ (not inverted).
- **No CR byte here.** Inserting one shifts CRC into the IQ slot and makes
  TX invisible. This caused a long false debugging trail.
- **No sync word here.** Sync is registers `0x0740/0x0741` (§7). Appending
  sync bytes after the 6 packet bytes is harmless on RadioLib-style 6-byte
  commands but is not the mechanism, and some drivers send 9 bytes
  (6 + 3 zeros). Do not treat the extra bytes as sync.
- Before TX, re-issue `0x8C` with the **real payload length** before every
  `WriteBuffer` (0x0E). For RX use `0xFF` (max length). A stale `0xFF` at
  TX time makes the radio send a bogus length and no receiver decodes it.
- Preamble: Meshtastic LongFast uses **16**. MeshCore does not have a fixed
  preamble — `RadioLibWrappers.h` has
  `preambleLengthForSF(sf) { return sf <= 8 ? 32 : 16; }` and `setParams()`
  calls `updatePreamble(sf)`, so the preamble **belongs to the SF**: 16 at
  SF11, 32 at SF7. Both the CLI and the daemon therefore derive it that way
  when it is not stated, and an `--sf`/`sf =` change moves it with the SF
  (state it explicitly to pin it).

---

## 7. Sync word (`0x0740`) — the 2026-11-24 correction

This is the single most important correction in this document.

**Facts, verified by direct register access (`oh_sync_probe.py`):**

- LoRa sync word is **not** part of `SetPacketParams`.
- Register `0x0740` reset value on this clone is **`14 24` (0x1424)**.
- Writes to `0x0740` **stick**:

| written | readback |
|---|---|
| `14 24` | `14 24` |
| `34 44` | `34 44` |
| `24 B4` | `24 B4` |
| `00 00` | `00 00` |

- RadioLib one-byte sync encoding:
  `b -> [(b & 0xF0) | 0x04, ((b & 0x0F) << 4) | 0x04]`
  - MeshCore private `b=0x12` → **`14 24`**
  - Meshtastic `b=0x2B` → **`24 B4`**
  - LoRa public `b=0x34` → **`34 44`**

**What broke:** `open_radio()` had hardcoded `0x0740 <- 24 B4`
(Meshtastic’s `0x2B` sync) for every slot, including MeshCore. MeshCore
nodes use private sync `0x12 -> 0x1424`; they cannot hear `0x24B4` frames,
and the reverse is true. That is why the MC link was deaf **both ways**
while Meshtastic LongFast worked. After the fix: TX was received by the user;
our RX decoded the user’s frames.

**Old retraction to ignore:** “this clone ignores sync writes and is
sync-locked to 0x3444.” False — writes to `0x0740` stick, including
`34 44` (public sync byte `0x34`). The real issue was our own hardcoded
`0x24B4`. Nothing is sync-locked; pick the sync word the net actually
uses (MT `0x24B4`, stock MC `0x1424`, public `0x3444`) and write it.

**Per-slot rule:** the scan loop must re-write `0x0740` after every
retune/standby change, before TX/RX. The driver’s
`set_lora_params()`/`set_sync_word()` and the daemon’s `apply_slot()` both
do this now.

---

## 8. Frequency

```
word = round(hz * 2^25 / 32_000_000)
```

Send `86` + 4 big-endian bytes. For the MeshCore local net
`910_525_000 Hz -> 0x38E86666`. Meshtastic LongFast is `906.875 MHz`.

The module has a TCXO, so the 32 MHz reference is disciplined; no
crystal-pull trim is used. TCXO is mandatory (§4).

---

## 9. RX entry: exact byte order that worked

Current `set_rx()` (timeout = continuous shown):

```
# final slot modulation / packet params first
8B  [sf] [bw] [cr] [ldro]
8C  [preamble_hi] [preamble_lo] 00 [payload=FF] 01 00

# boost gain, always re-apply before RX
0D  08 AC 96
0D  02 9F 01 08 AC

# IRQ + buffer + clear
08  02 76 00 02 02 76 00 00      # see note below
8F  00 00
02  43 FF

# clone-specific RX re-arm
88  02 18 0A 00 00 00 00
11  00 00
0D  07 36 0D
1D  07 36                       # readback; ignore value

# arm
82  FF FF FF                    # continuous RX
```

Notes:

- The `08` line above is the raw bytes `set_rx()` sends:
  `irq=0x0276` (RxDone|PreambleDetected|HeaderValid|HeaderErr|CrcErr|Timeout),
  `dio1=0x0002` (RxDone only), `dio2=0x0276`, `dio3=0x0000`.
  Completion is found by polling `GetIrqStatus (0x12)` over SPI; if you want
  every IRQ type on DIO1, set `dio1 = irq` explicitly (add `SyncWordValid
  0x0008` to the mask if desired).
- The clone needs the `0x88` re-arm bytes; without them it can wedge MISO
  dead once armed in RX (all reads echo `0xA8`).
- `0x0736 = 0x0D` is a clone-only helper observed in meshtasticd’s RX
  window; write and read it back immediately before `SetRx`.
- `RXEN` (GPIO1) goes **high** only after RX is armed and stays high while
  listening. It must be low for TX.
- The RX gain registers are reset by standby; re-write them **inside**
  every RX entry, as above.

After `SetRx`, poll `0x12`:

- `RxDone (0x0002)` → read `GetRxBufferStatus (0x13)` → `(payload_len,
  rx_ptr)`, then `GetPacketStatus (0x14)` → `(rssi_raw, snr_raw,
  signal_snr)`, then `ReadBuffer (0x1E, offset)`.
- `RSSI = -rssi_raw / 2`; `SNR = snr_raw / 4` (signed).
- `CrcErr (0x0040)` / `HeaderErr (0x0020)` are useful for phy-error
  classification; `Timeout (0x0200)` needs masking first.
- Clear with `02 43 FF`.

---

## 10. TX entry: exact order

```
# per-frame
08  02 01 00 01 00 00 00 00      # SetDioIrqParams: TxDone|Timeout, DIO1=TxDone
8F  00 00                        # buffer base
8C  [preamble...] [len]          # re-issue with real payload length
0E  00 [payload bytes...]        # WriteBuffer offset 0
02  43 FF                        # clear IRQ
1D  08 89                        # read PA ramp (info)
C0                                # GetStatus
11  00 00                        # filler
0D  08 89 04                     # PA ramp
# RXEN = LOW (GPIO1)
83  00 00 00                     # SetTx, timeout 0 (RadioLib immediate)
# poll DIO1 (GPIO6) while TX; SPI reads are unreliable in TX mode
# RXEN = HIGH again, standby, read IRQ (informational), clear IRQ 0x43FF
# restore RX expectation: set_payload_len(0xFF)
```

- **`SetTx` is only valid from STBY_RC/STBY_XOSC, and this clone silently ignores it
  from RX** (2026-11-25, `AGENTS.md` fact 32). Nothing on the bus complains, no IRQ is
  raised, and DIO1 never pulses, so a transmit issued while the chip sat in RX looks
  exactly like one that went out and was not heard. RadioLib calls
  `setMode(RF_MODE_STANDBY)` before it configures TX; `tx_frame` now does the same
  (`standby_rc()` first, before any TX register), so no caller can send from the RX
  dwell, and `rustmesh-sim` refuses `SetTx` unless the modelled chip is in standby — which is
  what gives the rule a failing test
  (`rustmesh-radio::tests::a_transmit_from_the_rx_dwell_reaches_the_air_because_tx_frame_leaves_rx`).
  Re-assert the slot's frequency and `SetModulationParams`/`SetPacketParams` too, not
  just the mode: the engine's `tune_for_tx` does standby → freq → params on every
  transmit, because the RX gain errata (§13) already proved this chip drops register
  state across mode changes.
- `SetTx` timeout 0 is RadioLib’s immediate mode; completion is detected
  via DIO1 or a deterministic airtime guard. This clone often does not
  latch TxDone after a full packet; benign clock/RC error bits may appear
  post-PA (`0xA200` seen). Do not treat that as a failed transmission.
- Airtime is deterministic: SF11/255 B ≈ 3.7 s + CH341 poll overhead; the
  MC GRP_TXT frames used here are ~4.8–5.4 s depending on payload/LDRO.
- If the packet is not heard: re-check sync (§7) and LDRO (§5) **first**,
  before blaming RF/PA. Those two settings caused the 2026-11 MC deafness.
  Then check the mode (§10): a transmit issued from RX is the third member of
  that family, and unlike the other two it also lies in our own log.
- PA/ramp bytes must remain RadioLib-exact: `95 04 07 00 01`,
  `8E 16 04`, `0D 08 89 04`.

---

## 11. TCXO, reset and calibration

- TCXO command: `97 [voltage] [timeout 3 bytes]`.
  Voltage code `0x02` = 1.8 V on this board. Use ~5 ms timeout
  (`00 01 40`) or openhop’s 10 ms (`00 02 80`); both work. Wait ~100 ms
  after enabling.
- Without TCXO, `SetTx`/`SetRx`/standby-XOSC fail or are ignored. Do not
  debug RF until TCXO is correct.
- Calibration (`89`) and image calibration (`98 E1 E9` for 902–928 MHz)
  are issued but must not gate anything. The chip can time out/fail them;
  openhop/openhop-like drivers proceed regardless.
- Reset: NRST low ~2 ms, high ~1 ms, wait BUSY low (up to 250 ms). First
  SPI read after reset can return one undriven byte; discard it.

---

## 12. CAD works — the old "absent" verdict was SetFS, and the hand-off
matters

The 2026-11-22 probe concluded CAD was stripped because the chip sat in
FS (`status & 0x70 == 0x40`) with a zero IRQ. That is exactly what
**SetFS** does: `0xC1` is SetFS, not SetCAD.

- Correct opcodes: `SetCadParams 0x88`, `SetCAD 0xC5` (RadioLib, openhop
  LoRaRF and yayrf agree). Params are `[symbols, detPeak, detMin,
  exitMode, timeout(24 bit)]`, issued from STBY.
- **Exit mode `0x00` + explicit RX is the working path.** On
  `CAD_DETECTED` the scanner calls the normal `set_rx()`; measured
  2 decodable frames from 3 detections at SF11/250. `CAD_RX`
  (`exit_mode 0x01`) makes the chip enter RX itself, which bypasses this
  clone's `0x88/0x11/0x0736` RX re-arm: mode reads `0x50`, no RX_DONE
  arrives. `SetTimerOnPreamble 0x9F` does not rescue it.
- **CAD is not the receive path, it is the trigger.** Spend one CAD per
  slot visit; only a detection pays the RX arm and header wait.
- **Visit cost is dominated by the programmed TCXO delay.** With
  `97 02 00 01 40` (5 ms) the measured visit (retune + CAD) is MT
  SF11/250 `n=1 ~28 ms`, MC SF7/62 `n=1 ~16 ms`. The 2026-11-27
  "~36 ms fixed cost" was `97 02 00 05 60` (21.5 ms) — the helper's
  doc claimed 5 ms. CAD time tracks the delay one-for-one, so a bigger
  value appears in full on every visit that powers the TCXO from
  STBY_RC. The scanner must keep the verified 5 ms value and re-arm it
  once after reset/reinit.
- A multi-slot cycle must fit inside the shortest preamble (MeshCore
  SF7/62.5: 32 symbols = 65.5 ms, minus a ~3 ms margin). MT(2)+MC(2)
  symbols ≈ 53 ms on this bench, so 2 symbols on the SF11 slot is the
  workable plan; 4 does not fit.
- `rspike --cad-cost` prints the model per preset/symbol count and
  `--cad-tcxo` isolates the TCXO-delay term; `RR_FREQ` moves a probe run
  off the primary channel.

### The scanner that uses it (`[relay] scan = "cad"`, 2026-11-27)

The daemon's CAD mode is one probe per slot visit (`CadStart::Current`,
2 symbols on the SF11 slot, 2 on MC SF7 above) and then, on a detection,
the proven `set_rx()`. Four things the on-air bring-up taught that the
probe did not:

- **RXEN (GPIO1) must be HIGH during CAD.** `open_radio` leaves the FEM
  RX-enable low outside RX/TX. A CAD with the front end disabled still
  latches `CAD_DONE`/`CAD_DETECTED` on the chip's own noise floor — the
  first daemon run produced 75 "hits" and zero frames. Raise RXEN before
  `SetCadParams`, not just in `enter_rx`.
- **A detection is not a frame.** At 2 symbols SF11/250 the detector
  false-alarms on a busy channel (RadioLib wants 4 above SF9, which does
  not fit the cycle). A real preamble latches `IRQ_HEADER_VALID`; noise
  does not. The scan loop gives the hit a short header window
  (preamble + 14 symbols) and extends to the rest of the frame's airtime
  once `HEADER_VALID` arrives — a header precedes `RX_DONE` by up to
  seconds at SF11/250, and cutting at the header window truncated real
  frames until this was added.
- **`SetStopRxTimerOnPreambleDetect` (`0x9F`) makes false alarms cheap.**
  Arm a hit with an 8-symbol probe timeout and `0x9F` on: a preamble
  stops the timer and the receiver keeps listening for the whole frame;
  a false alarm expires the timer in ~65 ms at SF11/250 instead of
  paying a 300 ms header window. This is the mechanism yayrf's CAD_RX
  relies on, reproduced here without CAD_RX (which is still dead, see
  above).
- **Banner and budget.** `cad::plan` prints
  `scan cad: symbols [2, 2] cycle 54 ms vs shortest preamble 66 ms — fits`
  at startup. `rustmesh-sim` reproduces the two CAD exits (working `0x00`,
  dead-end `0x01`) and treats an injected frame as CAD activity, so the
  scanner path is tested offline; `examples/config.cad-scan.toml` is the
  committed template.

### Listen-before-talk on TX (`[relay] lbt`, 2026-11-27)

yayrf's `TxScheduler` decides not to talk over a frame already on the air,
and the daemon now does the same when `[relay] lbt = true`:

- Before a queued relay leaves, one CAD runs on the egress slot
  (`cad::symbols_for`: 4 symbols above SF9, 2 below) with the same
  `sf+13 / 10 / 0x00` parameters as a scan visit. A clear answer sends
  the frame; a busy answer requeues it with a 120/240/360/480 ms retry
  (`getCADFailRetryDelay`).
- A channel continuously busy past `lbt_force_ms` (default 4000 ms,
  yayrf `CAD_FAIL_MAX_MS`) is transmitted anyway (`TxForce`) — the
  escape hatch that stops a repeater starving behind a chatty channel.
  A clear CAD, a forced TX, or any other transmit ends the episode; a
  CAD *command* error logs and transmits, because a probe failure is
  not evidence of a busy channel.
- Companion `ctl send` and scheduled adverts still leave immediately
  (operator/identity traffic) and reset the episode, mirroring yayrf's
  `on_tx_done`.
- Off by default; `config.cad-scan.toml` / `config.combined.toml` enable
  it. The decision half (`lbt_decide`) is pure and unit-tested, and
  `rustmesh-sim`'s `Medium::set_channel_busy` supplies a foreign-carrier busy
  answer so the defer/force paths are tested without racing a sender.

RX duty-cycle (`0x94`) exists but is not the slot-scan mechanism; use it
only as a later power-saving option.

## 13. Register/errata details that matter

### Stale RX-buffer reads — the phantom-decode trap (2026-11-24)

`GetRxBufferStatus`/`ReadBuffer` return whatever is in SX1262 SRAM, and on this
clone that survives the soft reset a new process performs. The last TX frame is
still sitting at the buffer offset, so a listener that reads the buffer without
gating on `IRQ_RX_DONE` reports the previous run's own transmissions as incoming
traffic. Observed with the openhop reference driver: it "decoded" ~20 frames
that were the three `mc-send` frames we had sent minutes earlier, byte-for-byte
plus repeats, with `GetPacketStatus` frozen at rssi −115 / snr −9.75 — an SNR
below the SF7 demod floor, so physically impossible as a real decode. Reading
them as "the net is at SF11, and payload_len 37 instead of 255 is what makes RX
work" was the wrong inference: a frozen RSSI/SNR and byte-identical repeats of
our own TX are the signature of a stale buffer, so neither the SF nor a
required RX payload length follows from them. Our RX keeps `payload_len 0xFF`
(what Meshtastic and MeshCore's own drivers use) and decodes fine.

Rules for this bench:

- Never read the RX buffer unless `IRQ_RX_DONE` fired since the last TX
  (`engine.rs` and `rmesh listen` gate on it; that is why they reported
  `rx=0` while the reference driver "heard" 20 frames).
- Sanity-check every decode: the SNR must be plausible for the SF, and a
  byte-identical repeat of the previous frame is an artifact, not a mesh.

- **0x08AC**: boosted RX gain. Standby resets it; re-apply before every
  `SetRx`, plus retention `0x029F = 01 08 AC`.
- **0x08B5**: sensitivity/RC64 trim. Read, set bit 0 (write observed
  `0x05`), keep not gated.
- **0x08D8**: PA clamping / resistance-antenna fix. Read 2 bytes (starts
  `C8 00`), write `DE` (OR `0x1E`).
- **0x08E7**: trace-verified helper values `18`/`38`; do not invent.
- **0x0736**: clone RX re-arm helper, write `0D`, read back before SetRx.
- **0x0889**: PA ramp; read before TX, write `04`.
- **0x0740**: sync word (see §7).
- **0x0320**: version string (`SX1261 V2D 2D02` here), info only.
- **0x076D/0x076C/0x076B/0x0904/0x0440**: stale/misleading mirrors on
  this clone. Do not use them for RSSI/SNR/status.
- Shadow-register readback is unreliable in general; verify with airtime
  fingerprints or actual on-air results rather than assuming a register is
  correct.

---

### `GetRssiInst` (opcode `0x15`) — the idle-air floor, and when its answer is not a level (2026-11-29)

This is the only thing on the chip that answers *"how loud is the air with
nothing addressed to me"* — `GetPacketStatus` (0x14) answers only about a frame
that completed, and the register mirrors in the list above are stale. Measured on
the bench with `rspike --noise 30`, after the noise slice had already landed
(the API refuses to publish a number nobody has measured on this chip):

| chip state | raw byte | `−raw/2` | verdict |
| --- | --- | --- | --- |
| RX (`status 0x52`, mode `0x50`), idle air at 906.875 MHz SF11/250 | `0xac`–`0xb0` | −86 … −88 dBm | the floor: 30/30 reads, ±1 dB |
| STBY_RC (`status 0x22`) | `0xff` | −127 dBm | **rejected** — no receiver floor is there |
| a clone that did not implement the opcode | `0x00` | 0 dBm | **rejected** — a zero byte is what the `[11 00 00]`-framed read answers with when nothing drives MISO |

Framing is the same as every other unaddressed read (§1.3-16): the `[11 00 00]`
spacer and exactly `out + read + 1` IN bytes, data at `miso[2]`. It is a real
opcode on this clone — the 2026-11-22 lesson that we have "assumed an opcode
before" is why the driver returns the *raw byte* (`get_rssi_inst_raw`) and the
plausibility gate is a separate function (`rustmesh_sx1262::rssi_inst_plausible`,
accepting −125 …= −20 dBm) rather than an `unwrap` on a hope.

What the daemon does with it (`[relay]` scan, both modes): at most one read per
second, **only on a poll with no frame event pending** (fact 37 — it must never
delay a buffer read) and only while `is_rx_mode()` says the chip is in RX. A read
that fails or lands outside the band is **no sample**; it is counted separately
and `/api/noise` prints the rejected count, so an absent opcode shows up as
`source: "unavailable"` with a number of rejected reads instead of a floor of
0 dBm on a dashboard. A read taken in the instant a preamble arrives is a *signal*
sample and stays plausible, which is why the reported floor is the **median**, not
the mean, of the window.

Measured through the running daemon (`GET /api/noise`, this antenna, no frame
pending): `longfast` −84 dBm (min −85, one −55 that is a frame arriving),
`meshcore-us` −98 dBm. Against the arithmetic thermal floor
(`−174 dBm/Hz + 10·log10(bw)`: −120.0 dBm at 250 kHz, −126.1 dBm at 62.5 kHz) that
is ~36 dB and ~28 dB up, which is this front end's noise figure plus whatever the
environment is contributing — nothing here separates the two, and the API says so
instead of naming a cause.

### The −74 dBm plateau: a level that is not the air (2026-12-03)

The floor above was measured on one frequency. Walking the band with the same
probe shows that a floor is not always a floor:

| frequency | floor / mode of `GetRssiInst` (SF7/BW125) |
| --- | --- |
| 820, 860, 880 MHz | −119, −116, −117 dBm — tight, no structure |
| 890 MHz | −102 dBm |
| 895 MHz | −92 dBm |
| **898 – 926 MHz** | **−74 ± 1 dBm, bimodal: ~75 % of samples on a −74 plateau, the rest ~8 dB below it** |
| 928, 930, 932 MHz | −90, −89, −90 dBm |
| 906.875 MHz (the MT air) | −87 dBm floor **plus 12 discrete bursts peaking at −20 dBm** |

Three things make that plateau not a signal:

1. **It does not vary with frequency.** 900 MHz is outside the ISM band and reads
   the same as 915.075. No transmitter behaves like that.
2. **It survives the front end being switched off.** `RR_NOISE_RXEN=0` drives
   GPIO1 low, which is the FEM RX enable (§1.3-11) — the antenna stops feeding the
   LNA. At 912 MHz the plateau then covers 98/100 samples instead of 26/100; at
   928 MHz nothing changes. A level that grows when the antenna is disconnected is
   generated at or after the front end, not in the air.
3. **It has no time structure.** A real air is a floor with bursts; this is a
   floor with a second, higher floor.

Why it matters for everything else in this document: `GetRssiInst` is the only
level this stack can read without a frame, so it is what the survey's energy map
and `/api/noise` publish. Any "this frequency is busy" claim built on it is a
claim about the receiver unless the number is compared against a frequency known
to be quiet — and the plateau spans the whole US band, so *inside* the band there
is no such control. The measured CAD false-alarm rates on the designated quiet
frequency (920 MHz) are the size of the effect: **SF9/62k 24 %, SF9/125k 20 %,
SF7/62k 4 %, SF7/125k 4 %** per visit, against fact 44's sf+13 numbers measured
the same way. SF9 is where the plateau trips the detector; SF7 is not.

The probe's own bug was found doing this: `probe_noise` printed a bandwidth it
never programmed — `RR_NOISE_BW` only fed the thermal-floor caption, so every
walk in this section ran through the bring-up SF11/250 until it was fixed to call
`set_lora_params` with the requested SF/BW (`RR_NOISE_SF` added at the same time).
Every number in the table above is from a probe that genuinely armed the shape it
printed. One open item survives: fact 44's "every BW62.5 arm answers `0xff`" is
specific to `--scan-probe`'s arming — with `--noise` at BW62.5, 20/20 reads at
four frequencies were plausible.

The RXEN experiment is the only route this bench has to that conclusion: there is
no second receiver to compare against, and the antenna cannot be unplugged from
across the room.

## 14. Protocol-level parameter sets (this bench)

### Meshtastic LongFast (working)

- `906.875 MHz`, SF11, BW 250 kHz, CR5 (4/5), preamble 16,
  **LDRO off** (8.2 ms symbols).
- Sync register `0x0740 = 24 B4` (sync byte `0x2B`).
- CRC on, explicit header, IQ standard.
- This link worked independently of the MeshCore failure; use it to prove
  the radio/PA/front-end is healthy.

### MeshCore region standard (the default)

- `910.525 MHz`, SF7, BW 62.5 kHz, CR5 (4/5) — upstream `docs/faq.md`: the
  USA/Canada (Recommended) preset, and the setting current firmware ships
  with (“narrow”, since October 2025).
- Preamble **32** (`preambleLengthForSF(SF<=8)`), so 32 symbols ≈ 66 ms of
  preamble — long enough that a 1.5 s RX dwell sees the sync word comfortably.
- Sync register `0x0740 = 14 24` (unchanged — the sync byte is not part of a
  region preset).
- **LDRO off** (2.05 ms symbols, and RadioLib `ldroAuto` agrees).
- Fingerprints: `8B 07 03 01 00` (SF7/62.5/CR5/LDRO-off) and a 37-byte frame
  transmits `8C 00 20 00 25 01 00` (preamble 0x0020 = 32).
- **Live-confirmed here on 2026-11-24** by a three-slot scan (MT + MC SF7 +
  MC SF11 on one radio): the SF7 slot decoded two MAC-ok `dmb` group texts at
  RSSI −22 dBm / SNR +12.25 dB and deduped four longer copies of them, while
  the SF11 slot on the same frequency heard nothing. This is also what the
  tools now default to.
- Dedup is **path-independent**, and that run proved it on air: each repeated
  message arrived again one byte longer (37 → 38) with a repeater's 1-byte
  path entry appended, and `packet_hash(payload_type, payload)` — which
  covers neither the path nor the header — folded all copies into one entry.
  Hashing the whole frame instead would have forwarded every repeat.
- Do **not** cite the older "openhop decoded MeshCore at SF7" note for this:
  those captures were stale RX-buffer reads of our own transmissions (§13),
  frozen at rssi −115 / snr −9.75.

### MeshCore advert signature: who may speak, and how often

An advert is the only MeshCore frame with an identity attached, so it is the only
one the firmware treats as an act rather than noise. `Mesh::onRecvPacket` reads
`pub_key | timestamp | signature | app_data`, rebuilds the message as
`pub_key || timestamp(4 LE) || app_data` (capped at `MAX_ADVERT_DATA_SIZE`, 32),
and verifies the signature **before** `onAdvertRecv` stores the contact and
before `routeRecvPacket` forwards the packet. A bad signature is logged as
"forged signature" and the frame is dropped without being relayed, so a relayer
forwarding our advert has, by construction, verified it.

Consequences this bench depends on:

* **The message has no length prefixes and no padding.** Signing `app_data`
  without the `pub_key || ts` prefix, or big-endian, or padding the payload to 32
  bytes, each produce a frame that *our* decoder reads fine and every peer calls
  a forgery.
* **`app_data[0]` is a flags byte, and the type nibble is small.** Upstream
  `AdvertDataHelpers.h`: `ADV_TYPE_CHAT = 1`, `ADV_TYPE_REPEATER = 2`,
  `ADV_LATLON_MASK = 0x10`, `ADV_NAME_MASK = 0x80`. So a repeater advert with a
  name and no position is `0x82`; the live "Corruptedstack Rep" advert on this
  bench's net is `0x92` (name + latlon + repeater). Both are type `2`.
* **A name is mandatory.** `BaseChatMesh::onAdvertRecv` rejects an advert whose
  `AdvertDataParser` is invalid *or* which carries no name, so `[mc_advertise]`
  without a usable name is a config error here rather than a silent non-advert.
  `isValidName` rejects `[ ] \ : , ? *` (the apps use those as syntax).
* **A re-advert needs a strictly newer timestamp**, or the peer logs "Possible
  replay attack" and ignores it. That is why the last timestamp we signed is
  persisted and the next is `max(now, last + 1)`: a restart inside the same
  second, or an NTP step backwards, would otherwise emit a frame the whole net
  discards.
* **A peer ignores an advert whose `pub_key` is its own** (`self_id.matches`), so
  a node never sees its own advert — but a *second* radio on the bench does, and
  that echo is a real TX/RX agreement check.

`tools/mc-advert-oracle/check.sh` proves the frame offline: it compiles the
ed25519 from `references/meshcore` (not vendored — restore the reference tree
first) and runs the same `ed25519_verify` a node runs, over the message
`Mesh::onRecvPacket` builds. Our advert: VALID. A live captured repeater advert:
VALID (the control — the harness is right independently of our signer). The same
frame with one bit of `app_data` flipped: REJECTED. Airtime is 121 B / 760 ms at
SF7/62.5k, measured on air.

**Payload vs frame.** `Keys::advert()` (and `relay::build_advert`) produce the
*payload*: `pub_key | timestamp | signature | app_data`. The thing that goes on
air is the *packet*: `[(payload_type << 2) | route] [path_len] [payload]`, i.e.
`build_flood_frame(PT_ADVERT, &payload)` → leading bytes `11 00` for a zero-hop
advert. Transmit the payload alone and `pub_key[0..2]` is read as the header: the
payload type becomes whatever those bits say and `path_len` claims a flood path
that long, so the peer discards it without a trace on our side — TxDone still
fires. This happened for real (AGENTS fact 27) and showed only as a frame two
bytes shorter than the CLI's for the same name. Any test that inspects a frame
should reach it through `Frame::parse`, the way the scan loop and the peer do.

### MeshCore advert payload — identity first, name last

`PAYLOAD_TYPE_ADVERT` is **not** the flags-first advert blob. MeshCore prepends
the sender's identity (`Mesh::createAdvert` and `Mesh::onRecvPacket`,
`src/Mesh.cpp:404` / `:252`):

| offset | bytes | contents |
| --- | --- | --- |
| 0 | 32 | sender public key (`PUB_KEY_SIZE`) |
| 32 | 4 | emitted timestamp, u32 LE |
| 36 | 64 | Ed25519 signature (`SIGNATURE_SIZE`) |
| 100 | ≤ 32 | advert data: flags byte, optional lat/lon (i32 deg×1e6 LE), optional feature u16s, name in the remainder (`AdvertDataBuilder`) |

Reading this from byte 0 takes `pubkey[0]` for the flags byte. That is exactly
what the bench hit live on 2026-11-24: real adverts decoded as
`adv repeater node=dd51ed name=None lat=None lon=None` (the "repeater" type was
a nibble of a public key) while our own fixture decoded a name fine — because
the fixture had no identity prefix. A fixture that does not carry the real
layout proves nothing; build adverts with `relay::build_advert`.

- **A node's identity is a prefix of its public key** (`Identity::copyHashTo`:
  "hash is just prefix of pub_key"), so an advert's neighbour-table key is
  `pubkey[..3]` — the same six hex digits a MeshCore client shows. Never the
  flood path: a zero-hop advert has no path, and a relayed one carries the
  *relay's* hash.
- **Group texts carry no identity at all** — only the flood-path hashes of the
  relays they came through.
- The 64-byte signature is **not verified** here (Ed25519 verify is out of scope
  for a passive repeater), so names and positions are claims, not proof.
  MeshCore's own RX drops an advert whose signature fails.

### MeshCore flood relaying: stamp the path or you are the storm

The flood path sits between the header (plus transport codes, on the scoped
route types) and the payload. One byte encodes both its width and its length:
`path_len = ((hash_size - 1) << 6) | count` (`Packet.h`), so
`getPathHashSize() = (path_len >> 6) + 1` and `getPathHashCount() = path_len & 63`.
Shipped MeshCore builds set `PATH_HASH_SIZE 1` — **each relay adds one byte** —
with `MAX_PATH_SIZE 64` as the ceiling.

A repeater's copy is the received frame with **its own hash appended to the path
and the count bumped**, from `Mesh::routeRecvPacket` ("append this node's hash to
'path'", then `ACTION_RETRANSMIT_DELAYED`); `rustmesh_meshcore::relay::
forward_for_relay` mirrors it. Forwarding **verbatim** is not merely unfaithful:

- the hash is the only thing that tells the next repeater we already repeated
  this frame, so a verbatim copy makes a path-hash loop guard unreachable, and
- hop limits are read from that same count (`isFloodHopLimitExceeded` compares
  `getPathHashCount()`), so a verbatim copy never ages and never stops.

That is why `[mc_relay] path_hash` is mandatory (`Config::validate`): with no
hash to stamp, the daemon declines to forward instead of emitting a path-less
copy.

- **Dedup is unaffected.** MeshCore's seen-cache key covers the payload type and
  payload, not the path, so a stamped copy still dedups — and the bench confirms
  it from the other side: a real repeater's copy of a group text arrived
  `len=38` against our `len=37` and still logged `mc dup`.
- **Seen on air, on an advert** (2026-11-25 09:54Z, `airframes-live.hexl` in
  `examples/`): node `b40142`'s advert went out `11 00 …` (134 B) and
  came back seconds later as `11 01 35 …` (135 B) — header untouched, count
  `00`→`01`, `0x35` as the path entry, and everything from byte 3 on identical
  **including the timestamp**, which is the signature covering the payload
  verbatim. Our engine logged `mc dup flood len=135` and did not transmit. This
  is upstream behaviour we did not write, captured at 910.525 MHz SF7/BW62.5.
- **On this net the hash is 1 byte wide**, so the configured `path_hash`
  contributes its leading byte only (prefix semantics, like
  `Identity::copyHashTo`). Hop limits are read from that same count, and a
  collision is 1-in-256 per path entry with a benign failure (a dropped forward,
  never a storm) — we compare strictly, one sighting is a loop, matching upstream
  `max_loop_strict`.
- **But the byte is not yours to pick.** A repeater's stamp is
  `self_id.copyHashTo(&path[n * size])`, and `Identity::copyHashTo` is
  `memcpy(dest, pub_key, len)` — *"hash is just prefix of pub_key"*. So a
  repeater's path byte **is** its node id's leading byte, and a peer resolves a
  path entry with `Identity::isHashMatch`, which compares the entry to `pub_key`.
  A stamp that is not our own public-key prefix is therefore *anonymous*: the
  copy is still forwarded and still counted by every dedup (their seen-cache
  covers type+payload, not the path), but no node can say which repeater made it,
  and a client that lists or attributes repeats by repeater can never name us.
  That is why `[mc_relay] path_hash` accepts `"auto"`: it takes the public-key
  prefix of the `[mc_advertise]` identity, so the stamp, the advert and the node
  id are the same three bytes by construction (`Keys::path_hash()`), and
  `engine` prints a warning when a hand-written hash disagrees with the identity.
- **Our forward is byte-identical to theirs**, and that is a test, not a hope:
  the live net gave us one group text heard three times — the sender's `15 00 4d …`
  (53 B), Corruptedstack Rep's `15 01 b4 4d …` and Deadc0de's `15 01 35 4d …`
  (54 B each). `forward_for_relay(original, [0xB4,0,0])` and
  `forward_for_relay(original, [0x35,0,0])` reproduce those two frames
  byte-for-byte (`relay::tests::
  our_forward_is_byte_identical_to_a_captured_repeater_copy`). So when a repeat
  goes unattributed, suspect the *value* of the stamp, not the framing.
- Hop limits: firmware has **no** hop threshold. `Mesh::routeRecvPacket`
  (`mc:src/Mesh.cpp:344-357`) relays any flood whose path still fits one more
  stamp — `(n + 1) * getPathHashSize() <= MAX_PATH_SIZE` (64 bytes) — and
  `forward_for_relay`/`append_path` enforce exactly that ceiling ("path full").
  `[mc_relay] max_hops` is an **optional tightening** on top; its default (64)
  is past the deepest `path_hops()` can hold (63), so it never fires and a deep
  mesh is relayed like every other repeater on it. The old default of 3 was a
  bug: it refused every frame on a net whose traffic arrived at 6–19 hops,
  leaving the relay armed, stamped and silent (the 2026-12-20 outage).
- **No delay is needed to be faithful.** Upstream's retransmit delay is
  `rand(0, 5*t+1)` with `t = est_airtime * tx_delay_factor`, and
  `tx_delay_factor` defaults to `0` (`CommonCLI.h`), so a stock repeater
  retransmits essentially immediately, like we do.

### MeshCore SF11/62.5 (confirmed earlier on 2026-11-24, then superseded)

The same codec path decoded this net at SF11/62.5k LDRO-on earlier the same
day (7 GRP_TXT, 6 MAC-ok, RSSI −22..−28 dBm, SNR 7.25..8.5 dB) and the user's
device received our sync-0x1424 LDRO-on TX. The net's SF is a user setting and
moved to the standard preset, so keep scanning both (the example configs ship
an `meshcore-us` SF7 slot and a `meshcore-sf11` slot) and print the slot a
frame arrived on.

Old SF11 parameters, still valid for any net configured that way:

- `910.525 MHz`, SF11, BW 62.5 kHz, CR5 (4/5).
- Preamble **16** (`preambleLengthForSF(SF>8)`).
- Sync register `0x0740 = 14 24` (private sync byte `0x12`).
- **LDRO ON** (RadioLib `ldroAuto = true`; 2^11 / 62.5k = 32.77 ms).
- CRC on, explicit header, IQ standard.
- Channel/secret and frame codec are separate; see `rustmesh-meshcore` and PLAN
  §4. Never transmit relay traffic on a live MC net without a flood-loop
  guard; relay TX is intentionally disabled.

### Why the earlier “openhop decoded it” story was misleading

- Openhop’s LoRaRF driver:
  - `setSyncWord()` is a **no-op** (commented out) → leaves the clone at its
    reset value `0x1424`.
  - its wrapper passes `preamble_length=32` and auto-LDRO; that is a
  different receiver configuration from stock MeshCore.
  - `setPacketParamsLoRa` sends 9 bytes (6 + 3 zeros); RadioLib 7 sends 6.
    Both are accepted by the clone.
- Therefore a successful openhop capture proved that `0x1424` + LDRO-on
  could decode the user’s frames; it did **not** prove LDRO-off or
  `0x3444` sync.

---

## 15. Diagnostic recipes

### Presence probe (`rmesh probe`, `rustrepeater devices --probe`)

Three bring-up steps, no frequency: reset → GetStatus → SetDio3Tcxo + SetStandby(XTN)
→ GetStatus. The healthy fingerprint on this board is

```
probe: bus 3 addr 3 port 3-2 1a86:5512: radio alive — status 0x2a (STBY_RC) → 0x32 (STBY_XOSC)
```

| Reading | Meaning |
|---|---|
| `0x2a → 0x32` | radio alive, TCXO up: SetRx/SetTx will be honoured |
| `0x00` or `0xff` after reset | MISO never moved: no radio fitted, SPI wiring, or wrong CS |
| status unchanged, still `STBY_RC` | chip answers but the oscillator never started — DIO3 is not powering the TCXO (§1.3-4), so every mode-change command would be ignored too |

This claims the adapter for ~150 ms, so it fails against a radio a running
daemon already holds — stop the daemon first.

```sh
# 1. Full bring-up (must print 6x [PASS])
cargo run -p rustmesh-spike

# 2. Raw SPI trace (logical bytes, before bit reversal)
RR_SPI_TRACE=1 cargo run -q -p rustmesh-cli -- listen --protocol meshcore \
  --mc-secret 'dmb=<secret>' --seconds 10

# 3. MeshCore RX
cargo run -q -p rustmesh-cli -- listen --protocol meshcore \
  --mc-secret 'dmb=<secret>' --seconds 120
# optional: --ldro on|off|auto --sync-word 0x1424 --preamble 16

# 4. MeshCore TX (defaults now: MC private net)
cargo run -q -p rustmesh-cli -- mc-send --mc-secret 'dmb=<secret>' \
  --count 2 --gap-ms 800 "hello mesh"

# 5. Meshtastic proof
cargo run -q -p rustmesh-cli -- send "hello mesh"
cargo run -q -p rustmesh-cli -- listen --seconds 30

# 6. Pin a device if auto-scan is ambiguous
... --usb 3:3
```

Useful checks:

- Read `0x0740` first when a link is deaf. Expect `14 24` for MeshCore,
  `24 B4` for Meshtastic.
- Confirm the final modulation frame is `8B 07 03 01 00` for the MeshCore
  standard SF7/62.5, `8B 0B 03 01 01` for MeshCore SF11/62.5 (LDRO on) and
  `8B 0B 05 01 00` for LongFast SF11/250 (off).
- Confirm TX PacketParams length equals the actual frame length, e.g.
  `8C 00 20 00 25 01 00` for a 37-byte MC frame at SF7 (preamble 32), or
  `8C 00 10 00 25 01 00` with preamble 16.
- If RX is deaf but the front end was working, check `0x08AC` and the
  re-arm sequence, then sync/LDRO.

---

## 16. Failure → cause quick table

| Symptom | Check |
|---|---|
| Nothing ever acks / all commands no-op | CS toggle per frame, IN-echo drain, BUSY pin |
| MISO all `0xA8` after RX arm | over-clocked reads, RX gain/re-arm missing |
| TX not heard, MT works | sync 0x0740, LDRO, packet length, CR byte not inserted |
| "Did our MeshCore TX reach anyone?" | `[mc_advertise]` + wait for a copy: path byte = theirs, pubkey prefix = ours ⇒ received and signature-accepted (`AGENTS.md` fact 31). No copy ≠ not received — the air must be proven live first (fact 21) |
| "Our forwarded MeshCore copies are heard by nobody, though our own texts are repeated" | Not the frame, not the stamp, not timing: check that the transmit **left the chip**. A `SetTx` issued from the RX dwell does nothing and `tx_frame` cannot report it (§10, fact 32). Ask an independent node (`tools/mc-node-watch`) for a frame whose flood path holds our byte — a repeater that heard the original drops our copy at its own `wasSeen` gate and never stamps it (fact 20), so peers cannot show this for us |
| Both directions deaf on MeshCore | sync must be `14 24`, LDRO ON, preamble 16, BW 62.5 |
| MT deaf | `0x0740` must be `24 B4`, LDRO off, SF11/250 |
| TCXO not locking | `97 02 …`, wait 100 ms, no calibration gating |
| Random timeout IRQ `0x0263` | mask timeout bit 9 first; not RF activity by itself |
| TX completion weirdness | DIO1 poll + airtime guard; ignore post-PA 0xA200 |

---

## 17. Source map / where to look

- `crates/rustmesh-ch341/src/` — CH341/libUSB transport (`spi.rs` CS framing,
  `gpio.rs`, `device.rs`). CS toggle lives here.
- `crates/rustmesh-sx1262/src/` — opcodes (`ops.rs`), driver (`radio.rs`):
  `set_sync_word`, `set_lora_params`, `set_packet_params`, `set_rx`,
  `set_rx_gain_boosted`, IRQ/buffer helpers.
- `crates/rustmesh-radio/src/lib.rs` — board layer: `open_radio` bring-up,
  `enter_rx`, `tx_frame`, `RR_SPI_TRACE`.
- `crates/rustmesh-cli/src/` — `send`, `listen`, `mc-send`, `ctl`.
- `crates/rustmesh-spike/src/main.rs` — lab probes; add new hardware learnings
  here first, never in the daemon.
- `tools/openhop-lab/` — openhop reference scripts (`oh_trace.py` logs
  every SPI byte). Never vendor GPL code; ideas only.
- `PLAN.md` §1.3 and §4, `AGENTS.md` “Verified hardware facts” — short
  canonical summaries; this document is the long-form version.

If you learn a new hardware fact, add a probe in `rspike`, update this
document, then `PLAN.md`/`AGENTS.md`. Keep the radio facts ahead of the
protocol stories.
