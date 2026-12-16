# The radio: boards, permissions, choosing one

## Supported boards

| Board | Backend | Status |
|---|---|---|
| CH341 USB→SPI/GPIO bridge + SX1262-class module (MeshToad V3), VID:PID `1a86:5512` | `ch341` | **proven** — every hardware fact in [`low-level-radio.md`](low-level-radio.md) and [`../PLAN.md`](../PLAN.md) §1.3 was measured on one |
| SBC SPI hat on `/dev/spidevX.Y` + `/dev/gpiochipN` | `spidev` | compiles and is selectable, **has never clocked a byte here** |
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
for a moment, so it fails on a radio a running daemon already holds.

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
reset = 22                   # gpiochip line numbers
busy = 17
irq = 27
# cs = 8                     # omit to use the spidev node's own hardware CS
# rxen = 25                  # omit when the hat's FEM is not software-controlled
```

A worked config is
[`config.spidev.toml`](../crates/rr-daemon/examples/config.spidev.toml); the
transport is the `rustmesh-spidev` crate.
The bring-up sequence those paths run is the one proven on the CH341 clone —
that is the claim, and no more than that.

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
