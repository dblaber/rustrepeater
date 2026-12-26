# The radio: boards, permissions, choosing one

## Supported boards

| Board | Backend | Status |
|---|---|---|
| CH341 USB→SPI/GPIO bridge + SX1262-class module (MeshToad V3), VID:PID `1a86:5512` | `ch341` | **proven** — every hardware fact in [`low-level-radio.md`](low-level-radio.md) and [`../PLAN.md`](../PLAN.md) §1.3 was measured on one |
| SBC SPI hat on `/dev/spidevX.Y` + `/dev/gpiochipN` | `spidev` | **first field bring-up reported**: RAK6421 + RAK13302, RX verified 2026-12-20 (TX uncalibrated — see [SPI boards](#spi-boards)); never clocked a byte on *this* bench |
| Simulated SX1262, in-process | `sim` | lab only, no RF — [`fabric.md`](fabric.md) |

With one adapter nothing has to be configured. Permission to claim the device
does:

```sh
sudo tee /etc/udev/rules.d/99-ch341.rules <<'EOF'
SUBSYSTEM=="usb", ATTR{idVendor}=="1a86", ATTR{idProduct}=="5512", MODE="0666"
EOF
sudo udevadm control --reload && sudo udevadm trigger
```

(For a container, use `container/99-rustrepeater-radio.rules` instead: it names
the device so the container can be granted exactly one node —
[`../container/README.md`](../container/README.md).)

Sanity-check a board before trusting anything else to it:

```sh
cargo run -p rustmesh-spike                       # the full bring-up: expect 6x [PASS]
cargo run -p rustmesh-spike -- --usb port=5-2.1   # with two adapters, probe one
```

`rspike` is the lab notebook, and it is where a driver change gets graded — a
change to driver code is only real when the full probe still prints 6× `[PASS]`.
Its other flags are diagnostics: `--modes` `--tcxo` `--regs` `--scan` `--hyb`
`--airtime`, `--noise 30` (an `GetRssiInst` noise floor in RX), `--cad 10`
(CAD feasibility), `--cad-cost` / `--cad-tcxo` (what one CAD visit and the
programmed TCXO delay actually cost), `--scan-probe` (survey-grid feasibility),
`--demod-skirt`, `--replay <md-trace>` / `--rxdiff`. What each one measured is recorded in
[`low-level-radio.md`](low-level-radio.md).

## Choosing which radio

Ask the tools what is plugged in, then pin the **socket** it is in: bus and
address are assigned at enumeration, so both move on every replug and reboot.

```sh
cargo run -p rustmesh-cli -- devices
# USB adapters (0x1a86:0x5512):
#   1. bus 5 addr 4 port 5-2.1 1a86:5512 "USB2.0-Serial"
#      id:   CH341 in USB→SPI/parallel mode (what this stack drives)
#      use:  --usb 5:4   or   --usb port=5-2.1
#            --usb serial=20003089
#   2. bus 5 addr 6 port 5-2.2 1a86:5512 "USB2.0-Serial"
#      id:   CH341 in USB→SPI/parallel mode (what this stack drives)
#      use:  --usb 5:6   or   --usb port=5-2.2
#   note: bus/address move when a cable moves — prefer port=
```

| Selector | Example | Stable across |
|---|---|---|
| *(nothing)* | — | only while exactly one adapter is plugged in |
| `bus:addr` | `--usb 5:4` | nothing: a replug or reboot moves both |
| `port=<path>` | `--usb port=5-2.1` | **replugs and reboots**, while the cable stays in the same physical socket (a bare `2.1` matches too) |
| `serial=<s>` | `--usb serial=20003089` | the adapter itself, when it reports `iSerialNumber` |
| `vid=/pid=` | `--usb vid=0x1a86,pid=0x5512,port=2.1` | combinable with any of the above |

In the daemon the same selector is config, and both flags work as one-off
overrides on its command line:

```toml
[radio]
backend = "ch341"          # ch341 | spidev | sim

[radio.usb]
port = "5-2.1"             # preferred: survives replug/reboot
# bus = 5                  # lsusb numbers: fine for a one-off, they move
# address = 4
# serial = "20003089"      # if the adapter reports one
```

```sh
cargo run -p rr-daemon -- monitor my.toml --usb port=5-2.1   # override, no edit
cargo run -p rr-daemon -- run spi.toml --spi /dev/spidev1.0  # node override; pins stay in config
```

`--usb` and `--spi` are refused on a `[[radios]]` fabric config: retuning one
radio of several looks like it worked, which is worse than an error.

## Does the chip actually answer?

USB enumeration only proves a bridge chip is present. `probe` resets each one and
reads the chip mode twice (~0.2 s per adapter, no frequency touched):

```sh
cargo run -p rustmesh-cli -- probe                    # devices, probing on by default
cargo run -p rustmesh-cli -- devices --all-usb        # every USB device, CH34x ids annotated
cargo run -p rustmesh-cli -- devices --vid 0x1a86 --pid 0x7523
cargo run -p rr-daemon -- devices my.toml --probe     # also probe the radio my config drives
cargo run -p rustmesh-cli -- probe --spi /dev/spidev0.0 --pins reset=22,busy=17,irq=27
```

```
probe: bus 3 addr 3 port 3-2 1a86:5512: radio alive — status 0x2a (STBY_RC) → 0x32 (STBY_XOSC)
```

Healthy looks like that: RC standby after reset, XTAL standby after the TCXO
nudge. `status 0x00`/`0xff` means MISO never moved — nothing behind the bridge,
or wrong CS. A status that never leaves `STBY_RC` means the chip answers but its
oscillator never started, so `SetRx`/`SetTx` would be ignored too: on this board
DIO3 powers the TCXO and that is mandatory
([`low-level-radio.md`](low-level-radio.md) §11). `--probe` claims the adapter
for a moment, so it fails on a radio a running daemon already holds. The same
rule for the daemon's own listing: `rustrepeater devices my.toml` parses and
validates the file and prints what it selects **without touching the radio**;
add `--probe` to reset each radio it names and read its status — and that is
where an EBUSY against a running daemon comes from.

SPI nodes and gpiochips are always listed, including whether we may open them:
on a fresh SBC `/dev/spidev0.0` exists but is root-only, which is a permissions
problem, not a missing radio.

## SPI boards

`backend = "spidev"` needs the node **and** the three control lines stated
explicitly — nothing is guessed, because reading a floating BUSY line silently
blinds the driver. Omit `cs` to use the spidev node's own hardware CS.

```toml
[radio]
backend = "spidev"

[radio.spi]
device = "/dev/spidev0.0"
gpio_chip = "/dev/gpiochip0"
speed_hz = 1000000           # the SX1262 takes 8 MHz; 1 MHz survives jumper wires
reset = 16                   # gpiochip line numbers
busy = 24
irq = 22
# cs = 8                     # omit to use the spidev node's own hardware CS
# rxen = 25                  # omit when the hat's FEM is not software-controlled
en_pins = [12, 13]           # FEM enables — see below; omit when the board has none
```

A worked config is
[`config.spidev.toml`](../crates/rr-daemon/examples/config.spidev.toml) — the
RAK6421 + RAK13302 wiring, the pair the first field bring-up ran; the
transport is the `rustmesh-spidev` crate. The bring-up sequence those paths run
is the one proven on the CH341 clone — that is the claim, and no more than that.

### FEM enable pins (`en_pins`)

The RAK13302 is an SX1262 behind a SKY66122 front end whose enable pins (GPIO
12 and 13, slot 1) must be HIGH before bring-up. Without them the chip answers
SPI fine but the FEM is unconfigured: it starts up clean and then hears almost
nothing, and TX never reaches the antenna. `en_pins` drives each line high and
**holds it for the run's lifetime**, with a 100 ms settle — openhop's exact
pattern ("go high on init" + settle); meshtasticd does the same with its
`Enable_Pins`. This is **not** `rxen`: rxen is the MeshToad's dynamic FEM
RX-enable (LOW during TX bursts, HIGH in RX — one pin, switched per burst),
while en_pins are static power enables. A host-side pin-holder service — the
workaround this key replaces — now *blocks* the run instead of helping it: the
lines would be requested EBUSY against it, and the open error names that
remedy. If you were running one, stop and disable it.

### RAK6421 + RAK13302 — the tested hat

The spidev backend's first hardware bring-up was a **RAK6421** (HAT+ with the
EEPROM overlay) carrying a **RAK13302**, 2026-12-20: SPI and bring-up worked
and a monitor run heard frames — with the enable pins held high. TX was not
calibrated (below), so the run stayed in monitor.

| Slot | SPI node | reset | busy | irq | en_pins | Status |
|---|---|---|---|---|---|---|
| 1 | `/dev/spidev0.0` | 16 | 24 | 22 | 12, 13 | verified on hardware (RX) |
| 2 | `/dev/spidev0.1` | 24 | 19 | 18 | 26, 23 | as reported, unverified — and as reported, line 24 lands in both slots, so confirm with `gpioinfo` before trusting slot 2 |

On HAT+ boards the spidev nodes appear on their own — no `dtoverlay=dspi0` /
`dtparam=spi=on` needed; hunt for overlays only when `ls /dev/spidev*` is
empty on a board that is not HAT+.

### TX power on a switched-FEM board is uncalibrated

`open_radio` caps at 22 dBm (`set_pa_hp22` + fixed TX params) and this stack
has no per-board PA gain table, so conducted power through a front end like
the SKY66122 is unverified — meshtasticd ran the same module at TxPower 30
with a per-SF `TX_GAIN_LORA` table (as reported by the field test). The
RAK13302's FCC grant is ~290 mW peak; what *this* stack puts into the antenna
is not measured. Watch a monitor run first (`monitor` never keys the
transmitter), and check conducted power before leaning on a TX-uncalibrated
board as a relay. [`legal.md`](legal.md) puts compliance on the operator
either way.

### In a container

The radio profile's USB grant does not cover an SPI hat; the repo ships an
override that does — `docker-compose.spi.yml`, granted at `up` time from
`RR_SPI_DEVICE`/`RR_SPI_CHIP` (defaults: slot 1's two nodes). The container
runs as root and the grant is a device-cgroup entry, so host node permissions
do not matter inside it. That path is rendered and not yet run against an SPI
radio on this bench — the field bring-up above was bare metal.
[`containerization.md`](containerization.md) has the sequence.

## The board's LEDs

The MeshToad has two, and neither has a pin of its own: LED1 (green) is
gated by `RXEN` through a MOSFET (schematic p2), and LED2 (red) by
`TXEN`, which the SX1262 drives as DIO2. So the green LED is simply
"in RX" — lit during dwell RX and during CAD probes — and the red LED
lights for every TX burst, chip-driven.

`[radio] rx_led_pulse_ms = N` (CH341 only, default `0`) makes the green
LED blink once per received packet: after an RX-Done has latched the
frame, the daemon dips `RXEN` low for `N` ms and raises it again. A dip
any earlier would disconnect the antenna mid-packet, so the pulse is
taken only on a completed frame, never on a CAD hit. `Config::validate`
refuses a non-zero value on any other backend. The dashboard's Config
page writes the same key (`POST /api/config/radio`).

## No radio at all

The daemon builds and runs end to end against simulated chips
(`[radio] backend = "sim"`): the same engine, bridge and driver code, an air that
nothing outside the process can hear, and a loud `SIMULATED` banner. Nothing
auto-detects it and it is never a fallback. See
[`fabric.md`](fabric.md).

## When the radio disappears

A bare `USB disconnect` in `dmesg` with no error line is the cable or the power,
not the stack — check whether a *group* of ports went together, then
`ls /sys/bus/usb/devices/` for `1a86`. A running daemon does not die over it:
the scan loop stops touching the chip, publishes `radio-lost` on
`GET /api/status`, and retries the open every second
([`daemon.md`](daemon.md)).
