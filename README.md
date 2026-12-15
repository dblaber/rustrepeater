# rustrepeater

Linux LoRa repeater daemon that drives USB radios directly — a MeshToad V3
(CH341 USB→SPI/GPIO bridge + SX1262-class module), no intermediate MCU
firmware. Speaks both **Meshtastic** and **MeshCore** airframes from one
radio, time-sliced across slots, with a web dashboard (the `/slots` editor
included), a companion socket, an MQTT publisher, and a container image.

- Design, roadmap and the verified hardware findings: [PLAN.md](PLAN.md)
- Low-level radio behaviour (read before touching the driver):
  [docs/low-level-radio.md](docs/low-level-radio.md)
- Session guidance for AI assistants: [AGENTS.md](AGENTS.md)
- Install (docker compose, radio or lab profile):
  [container/README.md](container/README.md)
- Who is responsible for what on the air:
  [Legal and regulatory responsibility](#legal-and-regulatory-responsibility)

## Getting started

Three ways to run rustrepeater, one of them recommended. **Docker Compose is the recommended way**: one command, no toolchain, no host configuration. Plain Docker is the same image without the compose conveniences, and the native build is for development or for radios you want to control directly.

No radio handy? The lab profile runs the real daemon against a simulated SX1262 — `backend = "sim"`, no hardware, no RF, nothing on air — which is the honest way to see the dashboard and the API before a radio is involved. The same Docker Compose command starts it. The screenshots below are from that lab run.

| Page | Light | Dark |
|---|---|---|
| Overview | ![The dashboard, light theme](assets/readme/overview.png) | ![The dashboard, dark theme](assets/readme/overview-dark.png) |
| Live | ![The packet feed, light theme](assets/readme/live.png) | ![The packet feed, dark theme](assets/readme/live-dark.png) |
| Slots | ![The scan plan editor, light theme](assets/readme/slots.png) | ![The scan plan editor, dark theme](assets/readme/slots-dark.png) |
| Config | ![The effective plan, light theme](assets/readme/config.png) | ![The effective plan, dark theme](assets/readme/config-dark.png) |

### 1. Docker Compose — recommended

```sh
docker compose --profile sim up -d --build
```

Open `http://127.0.0.1:8081/` and sign in as `admin` with the password the sim profile supplies (`.env`, or the public lab default `sim-dev-password-not-a-secret`). Browse the dashboard, then stop it with `docker compose --profile sim down`.

For a real radio instead — a CH341/MeshToad granted to the container as exactly one USB device node, config bind-mounted, state in a named volume — see [`container/README.md`](container/README.md): the udev rule, `RR_RADIO_NODE`, `.env` and the `radio` profile.

### 2. Docker — plain

```sh
docker build -t rustrepeater .
docker run --rm -p 127.0.0.1:8081:8081 \
  -e RR_ADMIN_PASSWORD='your-password' \
  rustrepeater run /usr/share/rustrepeater/config.sim.toml
```

The image is baked with both seeds — `config.sim.toml` above, and `config.example.toml` for the radio — so there is no host config to assemble for the lab profile; the dashboard appears as soon as the run starts. Without `RR_ADMIN_PASSWORD` the run continues but the web API does not start (`web API disabled: …` in the log, the published port answers nothing) — the daemon never serves an open dashboard, so that is not a failure.

### 3. Native — build from source

```sh
cd ui && npm ci && npm run build && cd ..   # the dashboard (compiled into the daemon)
cargo build --release -p rr-daemon -p rustmesh-cli
./target/release/rustrepeater run config/my-bench.toml
```

Requires Rust 1.99.1+ and the system libusb (`libusb-1.0-0-dev` and `pkg-config`). A config is required — start from `crates/rr-daemon/examples/config.web.toml` for a dashboard-first local run, or a config shaped like `container/config.sim.toml` for a no-radio lab run — and check it before trusting a radio to it.

## Status

| Phase | State |
|---|---|
| 0 — hardware bring-up | **complete**: 6× `[PASS]` from `rspike`, every CH341/SX1262 clone quirk worked around |
| 1 — single-radio Meshtastic relay | **complete**: TX and RX both verified on air (LongFast, 906.875 MHz) — and a live node answered our `ping` on the private `dmb` channel (2026-11-25), so TX + channel crypto are confirmed by Meshtastic firmware, not only by our own decoder |
| 2 — multi-slot single radio | **in progress**: MT+MC slots, MeshCore RX codec, companion socket, state persistence. MeshCore **verified bidirectionally** on air with a real client at the SF7 preset (2026-11-25): their group text decoded `mac=ok`, their phone rendered ours, and their app showed one bubble with two repeater repeats — client-side dedup agrees with our packet hash. MeshCore *relay* TX intentionally off (flood-loop risk). The bench is also a **named MeshCore node** now: one signed advert put `rustrepeater bench` (`7d1b09`) in the operator's app, so shipped firmware verified our Ed25519 and stored the contact |
| 3 — one radio, many presets | **re-scoped 2026-11-25**: the deployment is one radio scanning several presets (MT LongFast, MeshCore SF7, …), time-sliced by the scan loop — that path is in use daily. The multi-radio fabric (one task per radio + the cross-radio bridge: Meshtastic frequency shift, per-slot duty and dedup, own socket/state per radio) is implemented and verified offline and on two simulated boards, and stays as an extra; **two physical boards on air is out of scope**|

<!-- workspace:begin — tools/make-app-tree.py replaces everything between the
     markers with publish/app/README-workspace.md when it builds the
     application-only tree. Keep the two versions' facts in step. -->
## Workspace

| Crate | Role |
|---|---|
| `rustmesh-ch341` | libusb driver for the CH341 bridge: CS-bracketed 0xA8 stream frames, UIO GPIO, exact IN clocking |
| `rustmesh-sx1262` | SX126x driver on a bus trait: bring-up ops, sync word, RX/TX entry, IRQ/buffer/status reads |
| `rustmesh-airtime` | LoRa time-on-air and symbol-time math, the bandwidth table, per-slot duty budgets |
| `rustmesh-meshtastic` | Meshtastic 2.x air frames: header codec, channel crypto (AES-CTR), rebroadcast verdicts |
| `rustmesh-meshcore` | MeshCore air frames: framing, dedup hash, AES-128-ECB group channels + MAC, advert parse, flood loop-guard |
| `rustmesh-radio` | board layer shared by daemon and CLI: `open_radio` (verified bring-up), `enter_rx`, `tx_frame`, backend choice + adapter selectors |
| `rustmesh-spidev` | optional `LoraBus` backend on `/dev/spidevX.Y` + `/dev/gpiochipN` (SBC SPI hats) — **never run on hardware** |
| `rustmesh-sim` | lab-only `LoraBus` backend: simulated SX1262 chips on a shared in-process air medium, so multi-radio behaviour is testable with zero hardware |
| `rr-daemon` | the `rustrepeater` binary: `run` (relay) / `monitor` / `tx-test` + companion socket, the embedded web API and dashboard, and the `[mqtt]` publisher (`mqtt_proto.rs` is its own 3.1.1 codec) |
| `rustmesh-cli` | the `rmesh` binary: one-shot test tools `mt-send`, `mc-send`, `mc-advert`, `mt-listen`, `mc-listen`, `ctl` |
| `rustmesh-spike` | the `rspike` binary: hardware lab notebook, full bring-up probe + `--cad`/`--modes`/`--tcxo`/`--scan`/`--hyb` |
<!-- workspace:end -->

## Requirements

- A CH341-based SX1262 board (MeshToad V3) — VID:PID `1a86:5512`. With one
  adapter nothing has to be configured; bus/address change on every replug, so
  pin a second adapter by its USB port (`rmesh devices`, see
  [Choosing which radio](#choosing-which-radio)). An SPI hat works in principle
  (`backend = "spidev"`) but has never been tested here.
- Permission to claim the device (udev rule, or run once with elevated
  rights):

  ```sh
  sudo tee /etc/udev/rules.d/99-ch341.rules <<'EOF'
  SUBSYSTEM=="usb", ATTR{idVendor}=="1a86", ATTR{idProduct}=="5512", MODE="0666"
  EOF
  sudo udevadm control --reload && sudo udevadm trigger
  ```

- Optional (only for the byte-level reference lab): `./scripts/get-references.sh`
  restores the gitignored `references/` tree and the openhop venv.

- No radio at all? The daemon still builds, runs and can be exercised end to end
  against simulated chips (`[radio] backend = "sim"`, see
  [Testing a fabric with no radio](#testing-a-fabric-with-no-radio-rustmesh-sim)). It is
  a lab harness for multi-radio logic, not a way to move real air.

Always sanity-check the radio first:

```sh
cargo run -p rustmesh-spike                         # expect 6x [PASS]
cargo run -p rustmesh-spike -- --usb port=5-2.1     # with two adapters, which one to probe
```

## What this repository never contains

`config/` holds only a `.gitkeep`. A real config — a channel PSK, an admin password
hash, an `[mqtt] password` — is gitignored, and so are the identity keypairs
(`*.key`) the daemon and `mc-advert` create. Nothing here needs one to build or run,
which is also why nothing here carries one. Start from a template and check it before
a radio is involved:

```sh
cp container/config.example.toml config/my-bench.toml    # or crates/rr-daemon/examples/config.*.toml
cargo run -p rr-daemon -- devices config/my-bench.toml   # loads and validates it, then lists radios
cargo run -p rr-daemon -- passwd config/my-bench.toml    # hash an admin password into [web]
```

Two things it writes are yours to keep: `~/.config/rustrepeater/mc-identity.key`
(that key **is** the MeshCore node — losing it makes you a different node to every
peer) and the `[state]` file beside the config. A `~` in a `[state] path` or
`[capture] path` is expanded when the file is read.

## `rmesh` — testing one thing at a time

Every subcommand initialises the radio, does one job, and exits. Each
airframe has a **preset** (the live-confirmed bench nets); any parameter can
still be overridden by a flag.

| Command | Does |
|---|---|
| `rmesh mt-send <text...>` | transmit one **Meshtastic** frame (alias: `send`) |
| `rmesh mc-send <text...>` | transmit one **MeshCore** group-channel frame |
| `rmesh mc-advert` | TX a signed MeshCore advert (makes us a named node) |
| `rmesh mt-listen` | RX dump on the Meshtastic slot (alias: `listen`) |
| `rmesh mc-listen` | RX dump on the MeshCore slot |
| `rmesh listen --protocol <mt\|mc>` | same as the two listen aliases |
| `rmesh ctl <status\|packets\|nodes\|send\|shutdown>` | talk to a running daemon's socket |
| `rmesh devices` | list the radios present + the flag that picks each one |
| `rmesh probe` | the same listing, and reset each radio to check it answers |

Presets:

| Preset | Freq | SF | BW | CR | Preamble | Sync (`0x0740`) | LDRO |
|---|---|---|---|---|---|---|---|
| Meshtastic (US LongFast) | 906 875 000 | 11 | 250 kHz | 5 | 16 | `0x24B4` (`0x2B`) | off (8.2 ms symbols) |
| MeshCore (US/Canada standard) | 910 525 000 | 7 | 62.5 kHz | 5 | 32 | `0x1424` (`0x12`) | off (2.0 ms symbols) |

A preset is only a starting point — every one of those columns is a flag
(`--freq/--sf/--bw/--cr/--preamble/--sync-word/--ldro`), so a net on another
SF or frequency is one flag away and needs no rebuild. The MeshCore preset is
its region **standard** (910.525 MHz SF7/BW62.5/CR5, what current firmware
ships with); an older narrow net on SF11 is `--sf 11`, and the preamble
follows the SF by MeshCore's own rule (`32` at SF≤8, `16` above) unless
`--preamble` says otherwise.

Shared slot flags (all subcommands): `--freq <hz> --sf <n> --bw <khz>
--cr <n> --preamble <n> --sync-word <hex> --ldro auto|on|off`. Device
selection: `--usb <bus:addr|port=<path>|serial=<s>>`, or `--spi
<node> [--spi-chip <chip>] [--pins reset=..,busy=..,irq=..]` (see
[Choosing which radio](#choosing-which-radio)). `rmesh <cmd> --help` lists
the per-command flags.

### Meshtastic

```sh
# TX on the default channel (firmware default PSK, LongFast name)
cargo run -p rustmesh-cli -- mt-send "hello mesh"

# TX on your own channel (channel name matters: it XOR-hashes into the header)
cargo run -p rustmesh-cli -- mt-send --channel mychan --psk '<b64-psk>' "hello" \
    --node 0x12345678 --hop-limit 3

# Every send also listens for its own frame afterwards (--echo-seconds,
# default 5, 0 or --no-echo to skip). On a live net that match is usually the
# packet digipeated back by someone else's node — proof of both directions.
cargo run -p rustmesh-cli -- mt-send "hello" --echo-seconds 20

# RX + decrypt your channel; --raw hex-dumps frames, --from filters a node
cargo run -p rustmesh-cli -- mt-listen --channel mychan --psk '<b64-psk>' --seconds 120
cargo run -p rustmesh-cli -- mt-listen --seconds 30 --debug-phy   # count CRC/header errors too
```

### MeshCore

```sh
# TX a group text (flood-routed, unverified-channel semantics like the firmware)
cargo run -p rustmesh-cli -- mc-send --mc-secret 'mychan=<b64-or-hex-secret>' "hello"

# ... and the same post-TX listen for a MeshCore frame
cargo run -p rustmesh-cli -- mc-send --mc-secret 'mychan=<secret>' "hello" --echo-seconds 20

# RX + decrypt; several group channels can be armed at once (comma-separated)
cargo run -p rustmesh-cli -- mc-listen --mc-secret 'a=<secret-a>,b=<secret-b>' --seconds 300

# The one MeshCore TX a peer can attribute to us: a signed advert. It creates (or
# reuses) an identity file and asks the net to list us as a node — publishing, so
# it is a command you run, never something the daemon does on its own.
cargo run -p rustmesh-cli -- mc-advert --name "rustrepeater bench" --verify-only
cargo run -p rustmesh-cli -- mc-advert --name "rustrepeater bench" \
    --key ~/.config/rustrepeater/mc-identity.key --echo-seconds 120

# Not on the standard preset? Override the slot, nothing else changes
cargo run -p rustmesh-cli -- mc-listen --sf 11 --mc-secret 'mychan=<secret>' --seconds 300
cargo run -p rustmesh-cli -- mc-listen --freq 915000000 --sf 9 --bw 62 --cr 5 \
    --mc-secret 'mychan=<secret>' --seconds 300
```

`mc-listen` prints every MeshCore frame it syncs (ADVERT, GRP_TXT, PATH, …),
decodes adverts (name/type/position) and decrypts group texts whose channel
hash it recognises.

### Cross-checking when something is deaf

```sh
RR_SPI_TRACE=1 cargo run -q -p rustmesh-cli -- mc-listen --seconds 10   # logical SPI frames
cargo run -q -p rustmesh-cli -- mc-send --mc-secret '<secret>' --debug-hex "probe"
```

If TX is not heard, check in this order: **sync word (`--sync-word`), then
LDRO (`--ldro`), then payload length/BW** — those are the settings that have
actually caused deafness on this bench ([docs/low-level-radio.md §7](docs/low-level-radio.md)).

## Choosing which radio

One adapter needs no addressing; two need exactly one line of config, so the
rule is: **ask the tools what is plugged in, then pin the socket it is in.**

```sh
cargo run -p rustmesh-cli -- devices
# USB adapters (0x1a86:0x5512):
#   1. bus 5 addr 4 port 5-2.1 1a86:5512 "USB2.0-Serial"
#      id:   CH341 in USB→SPI/parallel mode (what this stack drives)
#      use:  --usb 5:4   or   --usb port=5-2.1
#            --usb serial=20003089
#   2. bus 5 addr 6 port 5-2.2 1a86:5512 "USB2.0-Serial"
#      use:  --usb 5:6   or   --usb port=5-2.2
#   note: bus/address move when a cable moves — prefer port=
#
# SPI: no /dev/spidev* nodes — no SPI radio can be attached here
# gpiochips (2):
#   /dev/gpiochip0  AMDIF031:00  — cannot open: Permission denied (os error 13)
#   /dev/gpiochip1  AMDIF031:01  — cannot open: Permission denied (os error 13)
```

### Detecting: filters, and does the radio actually answer?

USB enumeration only proves a bridge chip is present. `probe` resets each one
and reads the chip mode twice (~0.2 s per adapter, no frequency touched), which
is what tells a live SX1262 from a dead radio, wrong CS, or a TCXO that DIO3
does not power:

```sh
cargo run -p rustmesh-cli -- probe                 # devices, probing on by default
cargo run -p rustmesh-cli -- devices --probe        # same thing, spelled explicitly
cargo run -p rustmesh-cli -- devices --all-usb      # every USB device, CH34x ids annotated
cargo run -p rustmesh-cli -- devices --vid 0x1a86 --pid 0x7523   # any id, not just the defaults
cargo run -p rr-daemon -- devices my.toml --probe          # also probe the radio my config drives
cargo run -p rustmesh-cli -- probe --spi /dev/spidev0.0 --pins reset=22,busy=17,irq=27
```

```
probe: bus 3 addr 3 port 3-2 1a86:5512: radio alive — status 0x2a (STBY_RC) → 0x32 (STBY_XOSC)
```

Healthy looks like that: RC standby after reset, XTAL standby after the TCXO
nudge. `status 0x00`/`0xff` means MISO never moved (nothing behind the bridge);
a status that never leaves `STBY_RC` means the chip answers but its oscillator
never started, so SetRx/SetTx would be ignored too
([docs/low-level-radio.md §11](docs/low-level-radio.md)). `--probe` claims the
adapter for a moment, so it fails on a radio a running daemon already holds.
SPI nodes and gpiochips are always listed, including whether we may open them —
on a fresh SBC `/dev/spidev0.0` exists but is root-only, and that is a
permissions problem, not a missing radio.

| Selector | Example | Stable across |
|---|---|---|
| *(nothing)* | — | only while exactly one adapter is plugged in |
| `bus:addr` | `--usb 5:4` | nothing: both are assigned at enumeration, so a replug or reboot moves them |
| `port=<path>` | `--usb port=5-2.1` | **replugs and reboots**, as long as the cable stays in the same physical socket (a bare `2.1` also matches, ignoring the bus number) |
| `serial=<s>` | `--usb serial=20003089` | the adapter itself, when it reports `iSerialNumber` |
| `vid=/pid=` | `--usb vid=0x1a86,pid=0x5512,port=2.1` | combinable with any of the above |

In the daemon it is the same selector in config form, and both flags work as
one-off overrides on its command line too:

```toml
[radio]
backend = "ch341"          # ch341 (proven) | spidev (never run on hardware)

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

Two or more adapters can also run as **one process** — see
[Two radios, one process](#two-radios-one-process-the-fabric). One daemon per
radio still works, and is still what the single-radio examples do.

**SPI boards** (`backend = "spidev"`, `/dev/spidev0.0` + `/dev/gpiochip0`)
compile and are selectable, but **have never clocked a byte here** — the bench
has no SPI hardware, and the bring-up sequence those paths run is the one
proven on the CH341 clone. `reset`, `busy` and `irq` lines must be stated
explicitly (nothing is guessed, because reading a floating BUSY line would
silently blind the driver); omit `cs` to use the spidev node's own hardware
CS. A worked config ships as
[`examples/config.spidev.toml`](crates/rr-daemon/examples/config.spidev.toml);
the transport itself is [`crates/rustmesh-spidev`](crates/rustmesh-spidev/src/lib.rs).

## Two radios, one process (the fabric)

> **Optional.** One radio scanning many presets is the deployment; two radios are a
> nice to have (2026-11-25 scope decision). Everything here works and is tested —
> offline against captures and end to end on `rustmesh-sim` — it is just not what the
> roadmap aims at, so treat it as available capability rather than the plan.

A second board turns the question from *"should I repeat this?"* into *"may this
leave on **that** radio?"* — so a second board comes with a second decision
point, and that decision is the whole feature. One task runs per radio (the same
scan loop a single radio uses, on a config derived for that radio) and one
bridge task sits between them:

```text
 radio a task ──heard frames──▶ ┌────────┐ ──shifts──▶ radio b task
 radio b task ──heard frames──▶ └ bridge ┘ ──shifts──▶ radio a task
```

Neither end ever blocks the other: a radio that cannot reach the bridge drops
the frame and counts it (a stalled decision must not stop a scan loop mid-dwell),
and the bridge cannot retune or claim an adapter (so it can cost a bridge, never
a receive).

```toml
[radio]                       # the primary radio; [slot]/[[slots]] belong to it
name = "up"
[radio.usb]
port = "3-2"

[[radios]]                    # every extra radio: same fields, plus a name
name = "down"
[radios.usb]
port = "3-3"

[[slots]]
name = "down-link"            # a slot says which radio scans it
protocol = "meshtastic"
freq_hz = 908425000
radio = "down"

[bridge]
enabled = true
mt_shift = true               # Meshtastic may cross radios
mt_repeats = 0                # one shift per packet per radio (digipeater default)
mt_hop_cost = 1               # a shift costs a hop; 0 = byte-identical translator
mt_require_channel = true     # false: bridge traffic you cannot decrypt (public ch)
mc_shift = false              # MeshCore is flood-routed: opt-in only
```

Worked example: [`examples/config.fabric.toml`](crates/rr-daemon/examples/config.fabric.toml).
Each radio keeps its own companion socket (`[server] port` is the base: `up`
gets 7790, `down` 7791 — `rmesh ctl --port 7791 status`, and the reply names
its radio) and its own state file (`[state] path` gains `-<radio>`), so the
process cannot fight itself over either.

The four guards, in order ([`src/bridge.rs`](crates/rr-daemon/src/bridge.rs) is
the policy, with the reasoning in full):

| Guard | Why |
|---|---|
| never out of the radio that heard it | that is a same-air repeat, and that radio's engine already decided it |
| airframe must match, and by default the channel too | a frame from one net should not be pushed onto air armed for another, so `[channel]` has to be armed. A shift is a **verbatim** copy (the channel byte is in the header), so `mt_require_channel = false` opens this up — that is how a repeater bridges the public channel (`0x08`) whose PSK it does not hold |
| one shift per (packet, egress radio) until the TTL, bounded by `hop_limit` | the packet's own budget ends its journey, not our enthusiasm |
| if the egress radio heard it too, stay silent | the far side plainly has it; a shift would be a pure duplicate |

A shift consumes a hop and rewrites the header (stamp `relay_node`, decrement
`hop_limit`) exactly as a same-air relay does. It needs **no re-encryption**: a
Meshtastic payload is encrypted under a nonce of `(from, id)`, and a shift moves
neither.

Two checks worth knowing: `--usb`/`--spi` are refused on a `[[radios]]` config
(retuning one radio of several looks like it worked, which is worse than an
error), and a radio that will not open is reported *immediately* while the other
radios keep serving. `monitor` with a fabric decides and prints
`bridge would shift up:0 -> down:0 hop=2 …` without transmitting anything, which
is how to confirm a pairing before putting it on air.

**Verified:** all of the policy and the fabric's egress table offline (hop
rewrite byte-for-byte, dedup ledger, channel refusal, MC opt-in, egress-heard
suppression, queue backpressure, config derivation and its error cases), the
whole fabric end to end on **two simulated boards** (below), plus a live two-radio
run on the bench with the second adapter absent — the healthy radio scans
normally, the missing one says so. Two *physical* boards on air together is still
to be done.

## Testing a fabric with no radio: `rustmesh-sim`

The bench has one CH341, so the second radio was the blocker for everything above
the transport. `rustmesh-sim` removes it: a `LoraBus` whose far end is another simulated
SX1262 on a named **medium**, and any number of boards that name the same medium
share one air.

```sh
cargo run -p rr-daemon -- run crates/rr-daemon/examples/config.sim-fabric.toml
cargo run -p rustmesh-cli -- ctl --port 7792 status     # radio "up"
cargo run -p rustmesh-cli -- ctl --port 7793 status     # radio "down"
cargo run -p rustmesh-cli -- ctl --port 7792 send "hi"  # heard by "down", shifted back
cargo run -p rustmesh-cli -- ctl --port 7792 shutdown   # clean stop: state flushed
```

```toml
[radio]
backend = "sim"           # ch341 | spidev | sim
[radio.sim]
medium = "bench"          # boards that name one medium share air
node = 0                  # which board this one is
speed = 20                # wall-clock compression only: airtime 20x shorter
```

It is a **lab harness, never a fallback**: nothing auto-detects it, a config has
to name `backend = "sim"`, and the run banner prints `SIMULATED` because a frame
put on this air can be heard by nothing outside the process. The rules it does
keep are the ones the fabric is being tested against — a frame is audible only to
a board armed in RX with a matching freq/SF/BW/CR/LDRO/sync word, a board that is
not in RX is deaf, an RX-buffer read before RX-Done returns nothing (hardware
fact 18), CAD never fires (fact 13), `GetStatus` goes `0x2A → 0x32` after the
TCXO nudge (fact 4), and DIO1 pulses at TxDone. `speed` compresses wall-clock
only; airtime is still computed and still gated.

What that buys is the one test no single board can give: `fabric::tests` starts
the real fabric (two engine tasks + the bridge) on two simulated boards, puts one
Meshtastic broadcast in front of `up`, and asserts it leaves `down` with
`hop_limit` decremented, `relay_node` stamped, the encrypted payload byte-identical — and
that both boards then read the copies that come back as duplicates instead of
relaying their own echoes. The MeshCore tests use two boards on **different
frequencies** (the shape a MeshCore repeater actually has, since the air model
matches frequency and so the copy genuinely cannot be heard back): with
`mc_shift = true` a group text leaves the far radio one byte longer with our path
hash appended and a packet hash that still dedups against the original; with
`mc_shift = false` nothing moves; and with `[mc_relay] path_hash` unset the copy
is dropped rather than transmitted, because a path-less flood is what storms a
net. `rustmesh-radio`'s own sim tests pin the driver against the
same chip: the proven `open_radio` bring-up leaves it on the requested airframe,
and a frame written with `tx_frame` is what the other board's RX-Done-gated read
gets back.

The simulator's one non-physical hook is `Medium::inject(node, frame)` — it puts
a frame in front of a board instead of conjuring a transmitter, so a test asks
"did it reach the engine, the bridge and the far radio" rather than racing dwell
timing. Everything else is the same engine, bridge and driver code that runs on
the bench.

## `rustrepeater` daemon

```sh
cargo run -p rr-daemon -- monitor  crates/rr-daemon/examples/config.toml   # RX dump, no TX
cargo run -p rr-daemon -- tx-test  crates/rr-daemon/examples/config.toml   # TX + echo listen
cargo run -p rr-daemon -- run      crates/rr-daemon/examples/config.toml   # relay (production mode)
cargo run -p rr-daemon -- devices --probe                                # radios present + alive?
cargo run -p rr-daemon -- monitor my.toml --seconds 3600                  # and stop after an hour
cargo run -p rr-daemon -- passwd my.toml                                 # store an admin password
                                                           # as [web] admin_password_hash
```

`--seconds` bounds a `run`/`monitor` session **cooperatively**: the loop notices
at the top of an iteration and still writes its state, so the seen-cache and
event tail a night's capture learned survive it. The socket verb
(`rmesh ctl shutdown`) is the same stop, just triggered by hand, and so is
**SIGTERM or Ctrl-C** — `docker stop` and `systemctl stop` send the former. A
second signal is taken as "now, not politely" and exits without the flush, which
is the escape hatch for a wedged run; `kill -9` is the same but unlistenable.

```sh
tools/mqtt-smoke/run.sh          # live proof: bus rows vs /api/status, and a stop by SIGTERM
```

Minimal config (`examples/config.toml`): `[device]`, `[radio]`, `[slot]`,
`[duty]`, `[relay]`. Extras:

```toml
[channel]                 # Meshtastic channel used by tx-test / socket TX
name = "mychan"
psk_b64 = "<b64-psk>"

[[mc_channels]]           # MeshCore group channels to decrypt (RX) and send on
name = "mychan"
secret_b64 = "<b64-secret>"

[[slots]]                 # additional scanned slots (Phase-2 round-robin dwell)
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 7                    # MeshCore region standard; set 11 for an older net
cr = 5
ldro = "auto"             # auto => symbols >= 16 ms, so off at SF7, on at SF11
sync_word = 5156          # 0x1424
# preamble omitted: defaults per airframe (MT 16; MC 32 at SF<=8, else 16)
# dwell_ms omitted: derived from the slot's own airtime (a 128 B frame plus
# 250 ms headroom, floored at 500 ms) so an SF11 slot is not given a window
# too short for the frames it will hear. Set it to pin one explicitly.

[server]                  # newline-JSON companion socket on 127.0.0.1
port = 7789

[state]                   # seen-cache + event-log tail, flushed atomically
path = "/var/lib/rustrepeater/state.json"

[capture]                 # optional: append every heard air frame to a file
path = "/tmp/rr-capture.hexl"   # in `replay` script format, flushed per frame

[mc_relay]                # MeshCore flood forwarding — off unless enabled
enabled = false
max_hops = 3              # stop forwarding at this many flood-path entries
adverts = false           # adverts flood harder than chat; keep off first
same_slot = false         # forward back out the air it was heard on (see below)
path_hash = "auto"        # our identity's public-key prefix = our node id; required
                          # (hex like "0x7D1B09" also works, but must be that prefix)

[mc_advertise]            # originate signed MeshCore adverts — off unless enabled
enabled = false
name = "rustrepeater bench"
type = "repeater"         # or "chat"
interval_s = 169200       # MeshCore's repeater default (47 h) is what this
                          # table arms when you leave the key out; a shipped
                          # repeater also sends a zero-hop local advert every
                          # 2 minutes, which this daemon does not
                          # which is a handheld's cadence, not an unattended one
# key = "~/.config/rustrepeater/mc-identity.key"   # created 0600 if missing;
#   default: beside the [state] path, else ~/.config/rustrepeater/mc-identity.key
# slot = "meshcore-us"    # which MeshCore slot; required in a [[radios]] fabric
```

`[relay]` governs the Meshtastic rebroadcast. A fixed `backoff_ms = N` is a lab
escape hatch (and pins the bridge-shift delay too); the default is the device
role — `[relay] role = "client"` (other values: `"router"`, `"router_late"`).
The role picks the rebroadcast window: `router` rebroadcasts early
(`random(0, 2 * CWsize) * slotTime`), `client` and `router_late` wait in the
late window (`2 * CW_MAX * slotTime + random(0, 2 ^ CWsize) * slotTime`), with
CWsize derived from the SNR the frame arrived with — at SF11/250 that puts a
client relay ~0.7 s out even at zero SNR, up to ~12 s at +10 dB. The dupe
handling follows the same role: on a second copy of a packet we already
rebroadcast, `client` cancels the pending relay (another node already sent it,
so a repeat would storm the net), `router` keeps it, `router_late` keeps it but
pushes it out to the end of the late window. Frames heard without a measured
SNR (replays, failed reads) take the unweighted path — CW_MIN — for every role.
MeshCore forwarding is governed by its own `[mc_relay]` model and is unchanged.

MeshCore forwarding is opt-in because a flood relay that gets it wrong storms a
live net. By default it needs two MeshCore slots on different air (a second
preset or frequency): a heard flood is forwarded to the *other* MeshCore slots,
never back out of the one it arrived on. `same_slot = true` lifts that, which is
the shape every real MeshCore repeater has — they are single-radio devices — and
without it a bench with one MeshCore air cannot forward MeshCore at all. It is
safe for the same reason the stamp exists: the copy carries our `path_hash`, so a
frame that already has it is refused (`mc fwd skip: own path hash`), and the
ingress frame's packet hash is recorded the instant we hear it, so our own copy
comes back as `mc dup` instead of a second transmit.
`path_hash` is mandatory once `enabled = true` — a MeshCore repeater stamps its
own hash into the flood path (`Mesh::routeRecvPacket`), and that stamp is what
tells the next repeater the frame was already repeated. We decline to forward
rather than emit a path-less copy.

**Write `path_hash = "auto"` unless you have a reason not to.** The stamp is not
a free choice of label: `Mesh::routeRecvPacket` appends
`Identity::copyHashTo`, which is a copy of the public key's first bytes, so a
repeater's path byte *is* its node id, and a peer resolves it with
`Identity::isHashMatch` (compare the entry to `pub_key`). `auto` takes those
bytes from the `[mc_advertise]` identity, so the stamp and the node id agree. A
hand-picked hash is still forwarded and still counted — dedup ignores the path —
but it names nobody, so no app can attribute the repeat to us. That is exactly
what happened on this bench: it ran `0xA7…`, the neighbours' repeats (`0xb4`
"Corruptedstack Rep", `0x35` "Deadc0de") showed up in the operator's app and
ours never did. If you do name bytes by hand, `engine` warns when the lead byte
disagrees with the identity. Only the leading bytes matching the mesh's on-air
hash size are used, and MeshCore's shipped builds use 1-byte path hashes
(`PATH_HASH_SIZE 1`).

`[mc_advertise]` is the other direction: it makes the bench a *named* node. An
advert is the only MeshCore frame a peer can attribute to anyone — the payload
opens with our public key and everything after it is Ed25519-signed, and
`Mesh::onRecvPacket` checks that signature before it stores the contact **and
before it forwards the packet**. Group texts carry no identity at all, and a
forwarded flood copy is dropped by the `wasSeen` table of every node that already
heard the original, so neither can ever appear as "that repeater repeated it".
If a repeater forwards our advert, the copy that comes back carries *its* path
hash: that is proof a real MeshCore build parsed us.

The rule that decides whether anyone acts on it is the timestamp, not the
interval: a node keeps the newest advert per node and drops a re-advert whose
timestamp is not strictly newer ("Possible replay attack"), so `last_ts` is
persisted in the `[state]` file and each advert is stamped `max(now, last+1)` —
a restart cannot emit a frame the whole net silently discards. The interval is
restored too, and a failing transmit advances the schedule anyway rather than
retrying into a live net. `monitor` refuses to advertise even when the section
is enabled, and says so: its contract is `tx=0`. Identity assignment is owned
by the slot: a `[[radios]]` fabric advertises only on the slot that carries the
identity, so assigning it to one radio's slot avoids the duplicate — and no
slot carrying it leaves the advert dormant rather than invalid.

The identity is a private key: it is written `create_new` + `0600`, and losing it
means a new node id, because peers hold the advert the old key signed. The default
path is never the current directory — beside `[state] path` for the daemon,
otherwise `$XDG_CONFIG_HOME`/`~/.config/rustrepeater/mc-identity.key` — because a
relative default puts a private key in whatever tree the tool was started from.
`rmesh mc-advert` uses the same default, so `mc-advert --verify-only` prints the
node id the bench would advertise as.

To check the signature without radio hardware at all — the question "would a real
MeshCore build accept this, or call it a forgery?" — run
[`tools/mc-advert-oracle/check.sh`](tools/mc-advert-oracle/check.sh). It compiles
the ed25519 from the pinned `references/meshcore` checkout (nothing vendored),
rebuilds the message bytes the way `Mesh::onRecvPacket` does, and grades three
vectors: our advert, a live captured repeater advert, and a one-bit-tampered
copy. It proves the frame, not the radio.

A capture is a regression fixture: run the daemon against a live net for a
while, then replay what it heard with no radio at all —
`cargo run -p rr-daemon -- replay <config.toml> /tmp/rr-capture.hexl` (add
`--relay` to arm the relay decisions). Real captures catch what hand-written
fixtures miss (the MeshCore advert-layout bug of 2026-11-24 decoded fine against
our own fixture, because the fixture had no identity prefix).

[`examples/airframes-live.hexl`](crates/rr-daemon/examples/airframes-live.hexl)
is that idea kept in the repo: three frames this bench actually heard, including
a *third-party repeater's* copy of one of them — same advert, `path_len` `00` →
`01`, that repeater's hash in the flood path, payload byte-identical. Our dedup
reads it as a duplicate and stays off the air, which is the behaviour a MeshCore
client's "why didn't I see my own message twice?" question comes from. Unlike
`airframes.hexl` it is hand-curated: `gen-frames` can only build frames this
daemon could send.

A `[[radios]]` config replays through the **bridge** as well: every frame is
offered to the same egress table and ledger the live fabric runs and each verdict
prints as `bridge would shift up:0 -> down:0 hop=Some(2) …`, which `expect` can
match, with a tally at the end (`46 frame(s) offered, 31 shift(s) granted
seen=15`). Nothing is transmitted — a replay has no radio to shift onto, so the
decision is the product. That is how a two-radio pairing gets checked against a
real capture before anything goes on air, and it is how you find out your guards
are eating everything: replaying the public-channel traffic this bench actually
hears against a `dmb`-armed egress granted nothing at all until
`mt_require_channel = false`.

A two-slot (Meshtastic + MeshCore) demo config is
[`examples/config.scan.toml`](crates/rr-daemon/examples/config.scan.toml); the
fully armed one-radio deployment shape (MT relay + `[mc_relay]` +
`[mc_advertise]` on one slot plan) is
[`examples/config.combined.toml`](crates/rr-daemon/examples/config.combined.toml).
Keep secrets in a gitignored local config; only the examples are committed.

At startup the daemon prints a **coverage table** for the plan: per slot the
modeled 128 B airtime, the effective dwell, the `dwell − airtime` window a frame
must start in, and `window / cycle`. It is the honest cost of time-slicing one
radio (`cycle = Σdwell + ~15 ms/switch`): a slot whose window is zero is blind
and is WARNed. Coverage is frame-size dependent — a small text scores much better
than the 128 B worst case — so treat the table as a lower bound at the size it
states, not a promise about every frame. `[relay] rx_timeout_s` (default 10 s;
`0` = infinite) bounds each RX window and the loop re-arms standby-first.

### Companion socket

With `[server] port` set, the daemon accepts newline-JSON commands on
`127.0.0.1` (TX is executed between RX dwells):

```sh
cargo run -p rustmesh-cli -- ctl status
cargo run -p rustmesh-cli -- ctl packets --n 40
cargo run -p rustmesh-cli -- ctl nodes                  # neighbours: MT nodes + MC adverts
cargo run -p rustmesh-cli -- ctl send "queued text" --protocol meshcore
cargo run -p rustmesh-cli -- ctl shutdown               # finish this iteration, flush, exit
```

`shutdown` is a request, not a signal: the scan loop owns the radio and must not
be stopped mid-command, so it leaves at the top of its next iteration — through
its normal exit path, which is what still writes the seen-cache and event log. On
a fabric one request stops every radio, because keeping traffic moving into a
radio that has stopped is worse than stopping.

### Web dashboard

With `[web] listen`, the daemon serves a single-page dashboard at `/` — a live view
(overview with an RX/TX pulse, the event console, `/snoop`, `/metrics`, neighbours,
transmit) plus the two editors, `/slots` and `/channels`. The frontend is compiled
into the binary (`ui/dist`, never node at runtime), so `cargo run -p rr-daemon` ships
it with no extra files. Interactive
design rule: the page reads the API and never touches the radio, and the two
editors are the only writes. Both write the config file and answer
`restart_required` — they never reload a live loop, because the scan loop owns the
radio: `/slots` rebuilds the slot region and applies through
`POST /api/config/apply` (the same contract as `curl`), `/channels` posts single
actions to `POST /api/config/channels`, and a channel key is write-only — no page
and no endpoint serves one back. The paste-a-
candidate-TOML editor stays on `/config` as the escape hatch.

```sh
cargo run -p rr-daemon -- monitor crates/rr-daemon/examples/config.web.toml
# open http://127.0.0.1:8080/
curl -s localhost:8080/api/status | jq        # the same payload `ctl status` prints
```

One credential opens `/api/*`, and it is **not required**: the **admin password**
(`[web] admin_password_hash`, or `admin_password_env` /
`admin_password`), offered as HTTP Basic with the user `admin` or empty. The
**bearer token** (`[web] token` / `token_env`) that used to open the same door is
**removed** — a second way to be turned away that the dashboard could not put in one
login field, and a script loses nothing (`curl -u admin:…` replaces
`curl -H "Authorization: Bearer …"`). Write the hash, not the password —
`cargo run -p rr-daemon -- passwd <config.toml>` computes it and writes it into the
file, and so does the dashboard's first-run step (`POST /api/config/password`, the
one config write that needs no restart, because a password belongs to the listener
and not to the scan loop). A listener with no password answers every request and ignores any credential
offered to it, because refusing one there would claim an authentication the daemon
never performed; a `listen` outside loopback with nothing configured is allowed and
warned about at startup, since a credential over cleartext authenticates without
encrypting. `/` and `/openapi.json` stay public so the dashboard can render
its own gate; the page keeps the password in `sessionStorage` and sends it as a
header on REST and as `?auth=` on the
websocket handshake only. A refusal sends **no** `WWW-Authenticate` — a challenge
would make the browser ask for the same password in its own dialog before the page
asks once — and names the schemes it accepts in `x-auth-methods` (`Basic`) instead.

`--usb <bus:addr|port=<path>>` and `monitor`/`run` flags behave as for the
companion socket; a monitor run answers `409` for sends, at the endpoint and in
the scan loop. Full contract: [`docs/web-api.md`](docs/web-api.md).

A systemd unit template lives in [`docs/systemd/rustrepeater.service`](docs/systemd/rustrepeater.service).

### Two scheduled broadcasts, and who we are when they go out

The daemon can be a named node on both airs instead of an anonymous relay, and
both are off until the operator turns them on: `[mc_advertise]` sends a signed
MeshCore advert (the one MeshCore TX a peer can attribute to us — its copy coming
back is the witness that the net accepted our identity), `[nodeinfo]` sends a
signed Meshtastic `NODEINFO_APP`, which since firmware 2.8 is the only way to
appear in someone's node list at all. Both take a key **path**, never a key, and
both persist their schedule in `[state]` so a restart cannot re-advertise inside
the interval or repeat a packet id. All three broadcast tables — those two plus the
fixed `[position]` — default to **one frame every three hours** for the nodeinfo
and every twelve hours for a position (`NODEINFO_DEFAULT_INTERVAL_S`,
`POSITION_DEFAULT_INTERVAL_S`, and 47 h for a MeshCore advert), which is an unattended station's
cadence; the per-table floors (advert 60 s, nodeinfo 3600 s, and firmware's
21 960 s stationary-position raise, which lifts a smaller value rather than
refusing it) and the 30-day ceiling are unchanged, and
`GET /api/config/effective` serves each table's `interval_min_s` / `interval_max_s`
/ `interval_default_s` so an editor cannot offer a value the route refuses.

Where to change them from a browser: the **Overview** page, on the configured
identity card (the MeshCore and Meshtastic halves) and the fixed-position card
below it. Each cadence is a collapsed picker whose summary says `advert`,
`nodeinfo` or `position` followed by the interval it will write. The position card
shows even when `[position]` is absent or switched off, because it is the surface
that creates and arms that table; `/config` prints all three cadences as one
`Broadcasts` row and links there.

`POST /api/config/adverts` and `POST /api/config/nodeinfo` are the dashboard's
half of that, and one route is the other one's guard: with
`[mc_relay] path_hash = "auto"` the relay's flood-path stamp *is* the advertising
identity's key prefix, so switching the adverts off would silently destroy a
working relay's stamp — `Config::validate` refuses the resulting file, and the
route answers the ordinary 400 carrying `new_toml` and the diff. `/api/status`
answers the identity the loop is actually using (`identity`, plus `now` to count
the next fire against), and the overview's identity card switches the schedules
and shows that identity.

### Publishing to MQTT

`[mqtt] url = "mqtt://host:1883"` publishes four topics — `<root>/status`
(retained, and the client's Last Will), `<root>/rx`, `<root>/tx`,
`<root>/metrics`:

```sh
mosquitto_sub -h 127.0.0.1 -v -t 'rustrepeater/#'
```

A `tx` row is a **receipt**, never a decision: only the three kinds the engine
logs after a burst reach the bus, each with the chip readback (`mode 0x20`,
`irq 0x0001`) that says the frame left. A clean `ctl shutdown` publishes
`online:false reason:"clean"` before it disconnects, so an honest stop is not
recorded as a crash — the retained document after a `kill -9` says
`connection-lost` instead. No key, key path or web credential is ever published; the
broker may be on any LAN host, so the bus carries
air facts, not identity.
Protocol: MQTT 3.1.1 over cleartext TCP, QoS 0 or 1 (`[mqtt] qos`), no new
dependency (the codec is
`mqtt_proto.rs`, std only). Reference: [`docs/mqtt.md`](docs/mqtt.md).

### Install (docker compose)

The deployment shape is **one container**, and there are two profiles of the
same image:

```sh
# No radio, no RF — the lab profile (rustmesh-sim emits nothing):
docker compose --profile sim up -d --build
#   dashboard: http://127.0.0.1:8081/   sign in as admin with $RR_ADMIN_PASSWORD,
#   which compose defaults to the public literal sim-dev-password-not-a-secret

# The real thing — a CH341/MeshToad granted to the container as exactly ONE
# USB device node, config bind-mounted, state in a named volume:
sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger
mkdir -p config && cp container/config.example.toml config/config.toml
$EDITOR config/config.toml        # channel PSK, slot plan, what to publish
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; echo COMPOSE_PROFILES=radio; } > .env
chmod 0600 .env
eval "$(container/radio-node.sh)"  # RR_RADIO_NODE=/dev/bus/usb/BBB/DDD
docker compose --profile radio up -d --build
#   dashboard: http://127.0.0.1:8081/   sign in as admin with your RR_ADMIN_PASSWORD
```

The device grant is re-resolved after every replug
(`eval "$(container/radio-node.sh)" && docker compose --profile radio up -d
--force-recreate`) — the container keeps the node it was created with, the
kernel hands out a new one. `RR_WEB_BIND=0.0.0.0` publishes to the LAN (read
the security notes first: a password authenticates, it does not encrypt).

The command-by-command runbook is [`container/README.md`](container/README.md);
the design, the measurements and what is verified vs inferred is
[`docs/containerization.md`](docs/containerization.md). The image builds for
any architecture the base images publish — amd64 in CI on the mirror, and
arm64 on this host for the bench — and the deployed container is the one the
bench runs, so what that document labels as measured is what a running image
answers.

## Development

```sh
sh tools/ci.sh                 # fmt · clippy -D warnings · test · doc — what CI runs
cargo run -p rustmesh-spike    # driver changes are only real at 6x [PASS]
```

`tools/ci.sh` is the one step list: the development workspace, the published
library workspace and the published application tree all run it, and so do both
CI pipelines, which are thin callers rather than second definitions of "green".

Nothing is vendored from the reference projects. They live in the gitignored
`references/` directory, are read for behaviour, and every constant or rule they
answered is cited line-by-line in [`docs/protocol-adherence.md`](docs/protocol-adherence.md).

This workspace is published as **two repositories** — `rustmesh` (MIT OR
Apache-2.0) and `rustrepeater` (GPL-3.0-or-later) — because a permissive crate
may not depend on a GPL one. Neither published tree is maintained by hand: both
come out of `tools/make-libs-tree.py` and `tools/make-app-tree.py`. The order the
two are pushed in is forced by `Cargo.lock`, and the history that predates the
split is not published: [`docs/publishing.md`](docs/publishing.md).

## Legal and regulatory responsibility

This project drives a **radio transmitter**, and what you may transmit is
decided by the regulator of the country you operate in — which frequencies, how
much power, what duty cycle, and whether you need a licence at all. In the US
that can mean FCC Part 15 for unlicensed operation or an amateur-radio licence;
in the EU, ETSI rules such as EN 300 220 and the 868 MHz duty-cycle limits;
everywhere else, your national regulator's rules. **Following them is your
responsibility, not this project's.**

The presets and example configs here describe the **US** band plan, measured on
a bench there; they are starting points, not compliance. Nothing in this
software checks, caps or validates your frequency, power or duty cycle against
anyone's rules — a slot configured on a frequency your regulator does not allow
transmits exactly as configured, and so does a repeater forwarding other
people's traffic on it. You are responsible for the hardware you attach
(over-driving a module, or fitting an antenna or amplifier outside its rating,
can damage it and break the rules), for what your station puts on the air, and
for any interference it causes.

The licences below already state that the software comes **"as is", without any
warranty**, and limit the authors' liability to their terms; a licence covers
the code, never the air. The authors and contributors accept **no liability**
for any claim, damage or other liability arising from the use of this software
or the hardware it drives, and nothing here is legal advice.

If you are not sure whether an operation is legal where you are, do not transmit
until you have confirmed it. The lab paths exist for exactly that:
`backend = "sim"` exercises the whole stack with no RF at all, and `monitor`
receives without ever transmitting.

<!-- license:begin — tools/make-app-tree.py replaces everything between the
     markers with publish/app/README-license.md when it builds the
     application-only tree, where the libraries are a dependency and not a
     directory. Keep the two versions' facts in step. -->
## License

Two licences, split by what the code is:

| | Licence |
| --- | --- |
| **The repeater** — `crates/rr-daemon` and the dashboard in `ui/` | **GPL-3.0-or-later** ([`LICENSE`](LICENSE)) |
| **The libraries** — the CH341/SX1262/spidev transport, the radio bring-up layer, the simulated chip, the LoRa airtime math, both protocol codecs, and the CLI and lab probe | **MIT OR Apache-2.0** ([`LICENSE-MIT`](LICENSE-MIT), [`LICENSE-APACHE`](LICENSE-APACHE)) |

This checkout is where both halves are written and tested, and it is the source
of truth for both. It also **publishes as two trees**, because a permissive
crate must not depend on a GPL one and this workspace contains both:
`tools/make-libs-tree.py` produces the library workspace (every permissive crate
plus its own README, contributing notes, `NOTICE.md` and CI) and
`tools/make-app-tree.py` produces the application tree, where those crates are
dependencies of one tag instead of directories. Neither generated tree is
maintained by hand, so a crate cannot say one thing in one repository and
another in the other.

Each crate declares its own in `Cargo.toml`. Take `rustmesh-radio` or `rustmesh-meshtastic` on
its own under either permissive term — Apache-2.0 carries the patent grant, which is
the one worth having for chip-control code. The `cargo build --release` binary links
the permissive crates and embeds the GPL dashboard, so **the built program goes out
under GPL-3.0-or-later**, and a published container image owes Corresponding Source
like any other GPL conveyance.

This project was developed against Meshtastic firmware and YayRF (GPL), MeshCore
(MIT), `meshmonitor_reference` (BSD-3), Ramble (CC0) and openhop (MIT), reading their
source for behaviour rather than taking their code. The parts that came out of reading
GPL firmware — the relay and rebroadcast policy, the CAD/LBT scheduler, the firmware
preset table — are the GPL crate and the modules that moved into it; the driver and
codec layers are permissive because their sources are the datasheet, MIT MeshCore, MIT
RadioLib/openhop and this bench's own measurements. That is a real distinction, not a
label: [`docs/third-party-licenses.md`](docs/third-party-licenses.md) states exactly
which numbers in the permissive crates were read off a GPL project's generated headers,
so you can judge it rather than trust it.

That file is also the notice: each reference's licence, what came out of it, the
licences of the crates and npm packages that end up in the binary, and **what
redistributing this program obliges you to do** — which, for a GPL program, includes
shipping its source.
<!-- license:end -->

## Published image

The container job in `.github/workflows/ci.yml` builds the image and publishes it
to the GitHub Container Registry — on a push, and nothing else:

- `ghcr.io/dblaber/rustrepeater:latest` — the tip of `main`
- `ghcr.io/dblaber/rustrepeater:v<version>` — the immutable release tag

```sh
docker pull ghcr.io/dblaber/rustrepeater:latest
```

The image is built from the published application tree on the GitHub mirror —
the same `docker build` the CI smoke-checks. The commands in *Getting started*
above build from source rather than pulling this, so the two are independent
ways in.

The publish steps have not been run yet — the first publish happens on the
next push to `main` or a `v*` tag. A green container job says the push was
attempted, not that the image is there; verify from the registry with the
`docker pull` above, or the repository's packages page, after the run.
