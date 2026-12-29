<p align="center">
  <img src="assets/logo/logo.svg" alt="rustrepeater" width="96" />
</p>

# rustrepeater

One radio can act as a repeater on both Meshtastic and MeshCore, monitor packets
and channels, and experimentally scan and discover other mesh presets, frequencies
and spreading factors. Each protocol's channel keys, identity broadcasts and relay
policy are handled independently. Transmitting and relaying are optional;
`monitor`, `survey` and `spectrum` never key the transmitter.

`rustrepeater` is a Linux LoRa repeater. It drives an SX1262 radio over a CH341 USB
bridge or a Linux SPI hat, scans a slot plan, and repeats traffic under stock
firmware's rules. One binary carries the daemon, web dashboard, and REST/websocket
API.

<p>
  <img src="assets/readme/overview-dark.png#gh-dark-mode-only" alt="The dashboard, dark theme" width="420" />
  <img src="assets/readme/overview.png#gh-light-mode-only" alt="The dashboard, light theme" width="420" />&nbsp;&nbsp;
  <img src="assets/readme/slots-dark.png#gh-dark-mode-only" alt="The slot plan editor, dark theme" width="420" />
  <img src="assets/readme/slots.png#gh-light-mode-only" alt="The slot plan editor, light theme" width="420" />
</p>

## The radio and supported hosts

The radio backends support **CH341 USB LoRa radios with SX1262-class modules** and
**SX1262 SPI hats**, including Raspberry Pi LoRa HATs through Linux `spidev` and
GPIO. A **Raspberry Pi or other SBC** can use either path; a **Linux desktop or
laptop** can use a CH341 USB adapter. Both backends target Linux.

Two boards are hardware-tested here:

- **MeshToad V3** — a CH341 USB bridge with an SX1262 module, USB id `1a86:5512`.
  The maker's page is [MtnMesh MeshToad](https://mtnme.sh/devices/MeshToad/); in
  the US it is sold by [Muzi Works](https://muzi.works/products/nullhop-meshtoad-v3).
- **RAK6421 + RAK13302 SPI hat** — the
  [RAK6421 WisBlock adapter board for Raspberry Pi](https://store.rakwireless.com/products/wisblock-adapter-board-raspberry-pi-rak6421?variant=45533055942854)
  carrying the [RAK13302 Meshtastic 1W LoRa module](https://store.rakwireless.com/products/rak13302-meshtastic-1w-lora-module).
  RX verified on hardware (2026-12-20) once the front end's enable pins were driven
  high (`en_pins` in `[radio.spi]`); TX power through the SKY66122 is uncalibrated,
  and this bench has still never clocked a byte over SPI itself.

Other **CH341 USB + SX1262** boards and compatible **SX1262 SPI hats** use the same
drivers. If your board does not work, open an issue naming the board and chip, USB
VID:PID or SPI pin/control-line map, and the `rmesh` or `rspike` output.

[`hardware.md`](docs/hardware.md) has permissions, the pin map, and what a failing
probe means.

## Use cases

One radio can run any slot plan; these are the two the project has exercised:

| Use case | Slot 1 | Slot 2 |
|---|---|---|
| **Meshtastic + MeshCore** | Meshtastic LongFast — US slot 20, 906.875 MHz (SF11, BW250 kHz, CR5) | MeshCore US/Canada standard — 910.525 MHz (SF7, BW62.5 kHz, CR5) |
| **Meshtastic + Meshtastic** | Meshtastic LongFast — US slot 20, 906.875 MHz (SF11, BW250 kHz, CR5) | Meshtastic LongTurbo — US slot 14, 908.750 MHz (SF11, BW500 kHz, CR8) |

The first plan repeats both nets on one radio, with each protocol's keys and relay
policy handled independently. The second repeats two Meshtastic presets: LongTurbo
is the newer US preset firmware's on-screen setup starts a new node on (a
client-set US region leaves LongFast), and it sits 1.875 MHz and one coding rate
away from LongFast — scanning both hears both nets. Both plans are editable on
`/slots`; the presets are the rows `GET /api/config/presets` serves.

## Quick start

One command detects the machine and radio, seeds a config, generates an admin
password, and starts the dashboard in **monitor** mode — receive-only until you flip
the mode. It uses Docker when Docker + Compose are present, otherwise a native build;
a CH341 USB adapter when plugged in, else an SPI hat, else a simulated air (no RF) so
the dashboard works without hardware.

> **Know and follow your local radio laws before transmitting.** The seed plan is
> the US band plan — a starting point, not compliance. See
> [`docs/legal.md`](docs/legal.md).

The one-liner clones the repository into `~/rustrepeater` (or updates an existing
checkout there) and runs `scripts/quickstart.sh`:

```sh
curl -fsSL https://gitlab.com/corruptedstack/rustrepeater/-/raw/main/bootstrap.sh | bash
```

From your own clone:

```sh
git clone https://gitlab.com/corruptedstack/rustrepeater.git
cd rustrepeater
./scripts/quickstart.sh
```

On a terminal the script opens a **setup menu** (arrow keys) for Docker or native,
USB / SPI / simulated, LAN or local-only, port, and a generated or typed password,
pre-filled from detection so Enter through it is a valid setup. Passing flags
(`--method docker --radio usb`) skips the menu — the form scripts and agents use.
`--dry-run` prints the plan and writes nothing.

It ends by printing the sign-in:

```text
 Dashboard : http://127.0.0.1:8081/
 User      : admin
 Password  : <generated — save it now>
 Method    : docker / usb
```

Sign in at that URL (user `admin`, the printed password). Then, in order:

1. **`/channels`** — add your channel key(s). The published default keys are armed
   for RX out of the box, so the public channel decodes first.
2. **`/slots`** — check the scan plan for your region (US presets ship by default).
3. Leave it in **monitor** until you have seen the frames you expect, then flip the
   sidebar mode to relay.

What the script does and refuses:

- Seeds `config/config.toml` from the tested seed and adapts it: USB auto-detect
  (one adapter), an SPI pin map for RAK6421 slot 1 or 2 (`--spi-slot`, with the
  `en_pins` front-end enables), or the sim seed.
- Generates the admin password and stores it in `.env` (Docker) or as an Argon2id
  hash in the config (native). Re-running reuses an existing password; `--password`
  sets one yourself.
- Starts in monitor mode, waits until `/api/status` answers, and prints the URL and
  password. It never adds a channel key, enables relaying, identity broadcasts or
  MQTT, and never writes a secret into a tracked file (`config/` and `.env` are
  gitignored).
- After a USB replug, re-run it: bus numbers move, and the script re-resolves the
  device node and recreates the container.

Useful flags (run `./scripts/quickstart.sh --help` for all):

```sh
./scripts/quickstart.sh --tui                           # the setup menu, arrow keys
./scripts/quickstart.sh --method docker --radio usb     # force the path
./scripts/quickstart.sh --method native --radio spi --spi-slot 1
./scripts/quickstart.sh --radio sim                     # no hardware, no RF
./scripts/quickstart.sh --bind 0.0.0.0                  # LAN access (cleartext!)
./scripts/quickstart.sh --port 9000 --no-start          # config only, don't start
./scripts/quickstart.sh --dry-run                       # print the plan, write nothing
```

`--bind 0.0.0.0` publishes the dashboard to the LAN; the password authenticates but
does not encrypt. Prefer `ssh -L 8081:127.0.0.1:8081 <host>` for remote access. SPI
TX through a switched front end (RAK13302) is uncalibrated — monitor first and check
conducted power before relaying ([`hardware.md`](docs/hardware.md#spi-boards)).

## Paste this to your agent

Copy the block below into an AI coding agent (Claude Code, OpenCode, …) to set up
rustrepeater on the machine it runs on:

```text
Set up rustrepeater (a Linux LoRa repeater for Meshtastic + MeshCore) on this machine.

1. Check the OS is Linux. If it is not, stop and say so.
2. Clone https://gitlab.com/corruptedstack/rustrepeater.git if there is no
   checkout here yet. Do not use a stale copy from elsewhere.
3. Run ./scripts/quickstart.sh from the checkout, non-interactively, with
   flags — never --tui, and never rely on its interactive menu. Prefer
   Docker if `docker compose version` works; otherwise native. Detect the
   radio yourself: a 1a86:5512 USB adapter means --radio usb, a
   /dev/spidev* node means --radio spi, neither means --radio sim (no RF).
   Never guess SPI pins: use the RAK6421 slot 1 map unless the user confirms
   slot 2. Pass --password only if the user gave one; otherwise let the
   script generate one. Run with --dry-run first and show the user the plan
   before starting anything. (The equivalent one-liner is
   `curl -fsSL https://gitlab.com/corruptedstack/rustrepeater/-/raw/main/bootstrap.sh | bash`,
   which clones into ~/rustrepeater and runs the same script.)
4. Verify it actually came up: fetch /api/status with the printed admin
   password (curl -u admin:<password> http://127.0.0.1:8081/api/status)
   and confirm it answers 200, and that an unauthenticated request answers
   401. If the dashboard does not answer, read the logs and fix the cause —
   do not claim success.
5. Report back: the dashboard URL, user admin, the password, the method
   (docker/native) and radio (usb/spi/sim) used, and how to stop it
   (docker compose --profile radio down, or kill $(cat rustrepeater.pid)).
   Tell the user to save the password — it is printed once and stored only
   in .env or as a hash in config/config.toml.
6. Do NOT enable relaying, add channel keys, identities or MQTT, or set
   --bind 0.0.0.0 unless the user explicitly asks. The daemon must stay in
   monitor (RX-only) mode. Only add a channel key if the user provides it,
   and never invent one. Warn the user that the seed plan is the US band
   plan and that they must check their own regulator's rules before
   transmitting.
7. If a USB replug happens later, re-run ./scripts/quickstart.sh — it
   re-resolves the device node.
```

## Getting started

The manual path, for seeing each step; Quick start above does all of this in one
command.

> **Know and follow your local radio laws before transmitting.** This program
> drives a radio transmitter. The example configs and presets describe the **US**
> band plan — starting points, not compliance. Frequencies, power levels, duty
> cycles and licensing are decided by your regulator; following those rules is
> your responsibility, not this project's. The full statement is in
> [`docs/legal.md`](docs/legal.md).

You need a Linux machine, a supported radio (MeshToad V3, another CH341 + SX1262
board, or a compatible SPI SX1262 hat) with an antenna, and Docker for the container
workflow below. For the USB path, plug the adapter in, then:

```sh
# give the adapter a stable name, then replug it
sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger

mkdir -p config && cp container/config.example.toml config/config.toml
$EDITOR config/config.toml          # your channel keys; the dashboard is armed by default

# the one credential the API has; the config file names this variable
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; } > .env

eval "$(container/radio-node.sh)"   # the device node compose must be granted
docker compose --profile radio up -d --build
```

If `RR_ADMIN_PASSWORD` is missing, the API switches off and the scan keeps running;
the container still reads `healthy` because its healthcheck probes the companion
socket. [`container/README.md`](container/README.md) covers the failure modes, why
the device node is resolved at `up`, and what to do after a replug.

For the tested **SPI hat** — the RAK6421 + RAK13302, with wiring in
[`config.spidev.toml`](crates/rr-daemon/examples/config.spidev.toml) — use the
same workflow with the device grants swapped: set `backend = "spidev"` and
the hat's pin map in `config/config.toml`
([`hardware.md`](docs/hardware.md#spi-boards) has the pin table and the `en_pins`
rule), then start with the SPI override:

```sh
mkdir -p config && cp container/config.example.toml config/config.toml
$EDITOR config/config.toml          # backend = "spidev" + [radio.spi] pins
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; } > .env

docker compose -f docker-compose.yml -f docker-compose.spi.yml --profile radio up -d --build
```

The override grants the hat's `/dev/spidevX.Y` and `/dev/gpiochipN`
(`RR_SPI_DEVICE`/`RR_SPI_CHIP` in `.env` when they are not the defaults). No udev
rule and no node-resolution step: unlike a USB bus path, those names do not move
on replug or reboot. TX on a switched-FEM board like the RAK13302 is uncalibrated —
watch a monitor run first, and read [`hardware.md`](docs/hardware.md#spi-boards)
before relaying on one.

Check the board before you trust a relay to it:

```sh
docker compose --profile radio run --rm --entrypoint rmesh rustrepeater probe
```

It resets the chip and reads its mode; it transmits nothing.

Then open <http://127.0.0.1:8081> on the Docker host and sign in as `admin` with the
password from `.env`. The run starts in **monitor** (RX-only) and will not transmit
until you flip the sidebar's mode control to relay once your slot plan is set for
your region. That choice is remembered: restarts and recreates resume relaying
until you flip it back.

From another machine, use `http://<pi-ip>:8081`. Compose publishes host loopback by
default; to listen on the LAN, set `RR_WEB_BIND=0.0.0.0` in `.env` and recreate the
container. The container's own `[web] listen` must be `0.0.0.0:8080` for the
published port to work. Use a strong admin password: HTTP on a LAN does not encrypt
the credential.

### What you are looking at

These images are from a simulated two-slot run; the same pages are served by a real
radio.

<p>
  <img src="assets/readme/live-dark.png#gh-dark-mode-only" alt="The live event log, dark theme" width="420" />
  <img src="assets/readme/live.png#gh-light-mode-only" alt="The live event log, light theme" width="420" />&nbsp;&nbsp;
  <img src="assets/readme/config-dark.png#gh-dark-mode-only" alt="The config page, dark theme" width="420" />
  <img src="assets/readme/config.png#gh-light-mode-only" alt="The config page, light theme" width="420" />
</p>

The dashboard edits the config through the API and reloads the run when a write
changes it. The API answers the same views as `ctl status`; neither returns a key,
and unknown fields are blank rather than guessed.

On a real run, set these in order:

1. a channel key — `/channels` (`[channel]`, `[[mc_channels]]`). Both protocols'
   published default keys are armed for RX out of the box, so a run decodes the
   public channel before you add anything;
2. the scan plan — `/slots`;
3. stay in `monitor` until you see the frames you expect.

### The config file

Everything lives in one TOML file; a slot is one protocol on one frequency, and the
loop visits slots in order. The same keys are editable in the dashboard.

```toml
[device]
name = "rustrepeater"
# A signed nodeinfo supplies the Meshtastic node number; do not also set node_id.

[radio]
backend = "ch341"
[radio.usb]
port = "5-2.1"               # physical socket: survives replugs and reboots

[slot]                       # LF20: Meshtastic LongFast, US slot 20
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906_875_000
bw_khz = 250
sf = 11
cr = 5
identities = ["mt-main"]
# preamble, sync_word, ldro and dwell_ms: derived when unset

[[slots]]
name = "meshcore-us"         # MeshCore US/Canada standard
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62                  # 62.5 kHz
sf = 7
cr = 5
identities = ["mc-main"]

[channel]                    # Meshtastic channel TX uses
name = "mychan"              # hashed with the PSK into the header byte
psk_b64 = "AAECAwQFBgcICQoLDA0ODw=="  # replace with your channel key

[[mc_channels]]              # MeshCore group channels to decrypt and send on
name = "mychan"
secret_b64 = "AAECAwQFBgcICQoLDA0ODw=="  # replace with your group secret

[relay]
role = "client"              # firmware's rebroadcast timing

[mc_relay]
# enabled absent = ON; dormant until a MeshCore identity is assigned to a slot
# to provide the stamp.
path_hash = "auto"           # identity's own bytes; absent reads as "auto"
                             # when enabled is absent too
same_slot = true             # single-radio shape: forward out the air the
                             # frame arrived on

[[identities]]               # one row per identity; ids are unique
id = "mc-main"
kind = "mc_advertise"
enabled = true
name = "rustrepeater"
adv_type = "repeater"        # MeshCore advert type
interval_s = 169200          # 47 h
key = "~/.config/rustrepeater/mc-identity.key"

[[identities]]
id = "mt-main"
kind = "nodeinfo"
enabled = true
long_name = "rustrepeater"
short_name = "RR"
interval_s = 10800           # 3 h
key = "~/.config/rustrepeater/mt-identity.key"

[state]
path = "~/.config/rustrepeater/state.json"  # persistent schedules and seen cache

[web]
listen = "0.0.0.0:8080"       # LAN dashboard; use 127.0.0.1:8080 for local-only
admin_password_env = "RR_ADMIN_PASSWORD"
```

For multiple named identities, use separate `[[identities]]` rows. Give each row a
unique `id` and a `kind` (`mc_advertise`, `nodeinfo` or `position`), then assign a
row to a slot with `identities = ["<id>"]`. A slot carries one identity; an
unassigned row is dormant. The first enabled, slot-assigned entity of a kind is the
primary identity, including for `path_hash = "auto"`.

The example enables one MeshCore advert and one Meshtastic nodeinfo. Set
`enabled = false` on a row to leave it off. `adv_type` is the TOML key for a declared
MeshCore advert's type; `key` is a path, never key material.

The example listens on all interfaces so a Raspberry Pi dashboard is reachable from
the LAN; for a local-only source install, use `127.0.0.1:8080`. Keep the admin
credential and use a trusted network or HTTPS for a LAN bind.

`rustrepeater devices config/my.toml` parses and validates a file without touching
the radio; add `--probe` to reset each named radio and read its status.
[`crates/rr-daemon/examples/`](crates/rr-daemon/examples/) has a working file per
shape (relay, CAD scanner, survey, two brokers, fabric, SPI hat), all parsed and
validated by a test so none is stale. The repository ships no config with secrets;
a real one is gitignored. [`configuration.md`](docs/configuration.md) is the
reference.

**Losing the identity keys matters.** The MeshCore and Meshtastic keypairs are
created `0600` beside `[state] path` (or in the per-user config directory when no
state path is set) and never regenerated — that key is the node peers know. Back
it up; losing it makes you a different node.

## Build from source

Rust (stable) and libusb-1.0:

```sh
sudo apt-get install -y build-essential pkg-config libusb-1.0-0-dev
cargo build --release -p rr-daemon -p rustmesh-cli
```

That produces `target/release/rustrepeater` and `target/release/rmesh`; put
`target/release` on your `PATH` (or call them by full path) — the rest of this page
uses those short names. With `npm` present the build embeds the dashboard in the
binary; without it the API still answers. [`development.md`](docs/development.md)
covers source builds, repository layout, tests and project status.

## Choosing a radio

With one adapter, nothing to configure. With two adapters, or a board that is not
answering, start with the tool that lists and probes them:

```console
$ rmesh probe
USB adapters (0x1a86:0x5512):
  1. bus 5 addr 4 port 5-2.1 1a86:5512 "USB2.0-Serial"
     id:   CH341 in USB→SPI/parallel mode (what this stack drives)
     use:  --usb 5:4   or   --usb port=5-2.1
           --usb serial=20051401
     probe: bus 5 addr 4 port 5-2.1 1a86:5512 "USB2.0-Serial": radio alive — status 0x2a (STBY_RC) → 0x32 (STBY_XOSC)

SPI: no /dev/spidev* nodes — no SPI radio can be attached here
```

A listing only proves a USB bridge is present; `probe` resets the chip and reads its
mode twice. `0x2a → 0x32` is the answer you want: the chip responded to its reset
and its oscillator came up. `0x00` or `0xff` is a stuck MISO — no radio behind the
bridge — and an unchanged status means the TCXO is unpowered, which makes every
mode change the chip ignores. With two boards, name one by **port path**
(`--usb port=5-2.1`, or `usb = { port = "5-2.1" }` in config), because the
bus/address pair moves on every replug and every reboot.
[`hardware.md`](docs/hardware.md#choosing-which-radio) has the table of what each
failing read means.

## CLI tools — for scripts and one-shot radio work

The [`rustmesh`](https://gitlab.com/corruptedstack/rustmesh) repository — primary
on GitLab, with a [GitHub mirror](https://github.com/dblaber/rustmesh) — is the
permissive library and tool repository: the `rustmesh-*` radio and protocol crates,
`rmesh` (`rustmesh-cli`) and `rspike` (`rustmesh-spike`). This repository is the
GPL daemon and dashboard; the tools are independent and usable in scripts.

The exact pin is declared in `Cargo.toml`'s `[workspace.dependencies]`; `Cargo.lock`
records the resolved commit. Replace `<rustmesh-tag>` below with that tag. The
matching page in [`docs/releases/`](docs/releases/) has the commands for a specific
release.

```sh
cargo install --git https://gitlab.com/corruptedstack/rustmesh --tag '<rustmesh-tag>' rustmesh-cli
cargo install --git https://gitlab.com/corruptedstack/rustmesh --tag '<rustmesh-tag>' rustmesh-spike
```

`rmesh` initialises the radio, does one thing, and exits — no daemon or config
file. `rspike` runs the hardware bring-up probe and prints `[PASS]`/`[FAIL]`. The
defaults are the two nets this project has received on air, and every one of those
parameters is also a flag.

```sh
# TX a Meshtastic text, and listen for it coming back off someone else's node
rmesh mt-send "hello mesh" --echo-seconds 20
rmesh mt-send --channel mychan --psk '<b64-psk>' "hello"

# RX, and decrypt
rmesh mt-listen --seconds 300
rmesh mc-listen --mc-secret 'mychan=<b64-secret>' --seconds 300

# MeshCore texts carry no identity; an advert is how peers learn this node.
rmesh mc-send --mc-secret 'mychan=<secret>' "hello"
rmesh mc-advert --name "bench" --verify-only

# Find and prove the radio
rmesh devices
rmesh probe
rspike

# Talk to a running daemon
rmesh ctl status
rmesh ctl send --protocol meshcore --channel mychannel "hi"
rmesh ctl shutdown
```

[`cli.md`](docs/cli.md) has every `rmesh` command and both presets;
[`testing.md`](docs/testing.md) covers `rspike` and the other live graders.

## The daemon

```sh
rustrepeater run     config/my.toml    # scan, decode, repeat
rustrepeater monitor config/my.toml    # receive only: every slot's tx stays 0
rustrepeater survey  config/my.toml --seconds 3600   # survey grid, never transmits
rustrepeater replay  config/my.toml capture.hexl --relay   # offline, no chip
rustrepeater tx-test config/my.toml
```

`monitor` is receive-only in code: the mode is passed down, every TX site refuses,
and the per-slot table stays at `tx = 0` while traffic is heard — which tells a
monitor run from an idle relay run.

Before a long unattended run:

* `--seconds` bounds a capture and flushes `[state]` on exit; `timeout(1)` kills it
  before the flush, so don't wrap one in that.
* `docker stop`, `systemctl stop` and Ctrl-C stop **cooperatively** (state flushed,
  MQTT goodbye published); a *second* signal leaves immediately without the flush.

The dashboard's run controls and `rmesh ctl scan-start` switch modes through the
same cooperative exit and `exec` the new mode in the **same PID** and ports, so a
supervisor sees one continuous process. [`daemon.md`](docs/daemon.md) covers modes,
the companion socket, capture and replay, and a radio unplugged mid-run.

## Two protocols, and the rules that keep a net alive

* **Meshtastic** rebroadcast timing follows firmware's `DeviceConfig` roles:
  `client` transmits in the late window and cancels its queued relay when another
  node already sent the packet; `router` goes early; `client_mute` hears and never
  transmits. The startup banner prints each slot's modelled RX coverage (`window /
  cycle`, frame size stated), because a dwell shorter than the frame it expects is
  blind, and a longer one trades another slot's share for it.
* **MeshCore** forwarding is on by default: `[mc_relay] enabled` is three-state,
  and the key absent means on. The forwarding stamp is the node's own identity key
  prefix; `path_hash = "auto"` (or leaving the key out) derives it from the MeshCore
  identity, so repeats are attributed to your node rather than dropped by clients'
  dedup tables. With no identity, the run starts dormant — it hears and decodes,
  repeats nothing, and the banner says so — and generating an identity arms it.
  `same_slot` (also on by default) makes a one-radio repeater possible: it forwards
  back out of the channel the frame arrived on, bounded by the stamp and dedup
  recorded when a frame is heard.
* Adverts and node-info broadcasts make the radio a named node, and all default to
  off. They go out on the cadence you set; MeshCore's strictly-increasing-timestamp
  rule is preserved across restarts.

## More than one radio

A `[[radios]]` table runs one scan loop per member plus a bridge task with explicit
guards: `mc_shift` off by default, `mt_require_channel` on by default, and no frame
we originated is shifted.

```toml
[[radios]]
name = "up"
[radios.usb]
port = "3-1"

[[radios]]
name = "down"
[radios.usb]
port = "3-2"

[[slots]]
name = "meshtastic"
radio = "up"
```

The normal deployment is one radio scanning multiple presets. Two physical boards
running the fabric together have never been tested on air — policy and fabric are
verified offline and by live smoke test with the second adapter absent.
[`fabric.md`](docs/fabric.md) is the bridge policy.

## Telemetry out

`[mqtt]` publishes `status` (retained, with a Last Will), `rx`, `tx` and `metrics`;
off unless enabled. The bus is per protocol — one table, two sessions, two topic
trees — and Meshtastic's is firmware's `ServiceEnvelope` contract byte for byte, so
a stock meshmonitor or gateway UI ingests it unchanged. Each protocol may name its
own broker and credential. A clean stop publishes its own goodbye before
disconnecting, so a stopped run reads `reason: "clean"` and a killed one
`connection-lost`. [`mqtt.md`](docs/mqtt.md).

## The container image

The commands above build the image locally for your architecture. CI publishes
`ghcr.io/dblaber/rustrepeater` as a multi-arch manifest list — amd64, arm64 and
riscv64 — under four tags: `master` (rolling build of `main`, within minutes of
every push), `latest` (newest release, moved only on certification), `v<version>`
(immutable release) and `dev-<branch>` (feature branch published on purpose, pushed
as its own branch on GitLab). On an SBC, pulling is recommended: a native build on a
2 GB-class Pi is slow, and CI publishes within minutes, so
`docker pull ghcr.io/dblaber/rustrepeater:master` (resolving to your architecture)
is usually faster and equally current — or the same pull without `:master` for the
last release. [`containerization.md`](docs/containerization.md) covers the device
grant, SPI override, seeds, architecture builds, and the GPL §6 duty a published
image carries.

## Documentation

| Read | For |
|---|---|
| [`configuration.md`](docs/configuration.md) | every table, examples, what is derived and why |
| [`daemon.md`](docs/daemon.md) | modes, stop semantics, companion socket, capture and replay |
| [`cli.md`](docs/cli.md) | every `rmesh` command, both presets, deafness checklist |
| [`hardware.md`](docs/hardware.md) | boards, permissions, choosing a radio, failing probe |
| [`web-api.md`](docs/web-api.md) | every endpoint, websocket, credential, survey grid |
| [`mqtt.md`](docs/mqtt.md) | topics, retained status and Last Will, per-protocol brokers |
| [`containerization.md`](docs/containerization.md) | device grants, seeds, deploying to an SBC |
| [`fabric.md`](docs/fabric.md) | two radios and bridge guards |
| [`development.md`](docs/development.md) | source build, repository layout, tests, project status |
| [`testing.md`](docs/testing.md) | CI, live graders, `rspike` |
| [`low-level-radio.md`](docs/low-level-radio.md) | CH341/SX1262 transport behaviour, measured here |
| [`protocol-adherence.md`](docs/protocol-adherence.md) | codecs audited against firmware, cited by line |
| [`legal.md`](docs/legal.md) | regulator rules and what the code does |
| [`publishing.md`](docs/publishing.md) | publishing and mirroring |

## Related projects

Everything this project read, re-implemented and cited — with each licence and the
commit it was read at — is
[`third-party-licenses.md`](docs/third-party-licenses.md).

| Project | What |
|---|---|
| [`rustmesh`](https://gitlab.com/corruptedstack/rustmesh) | permissive library and CLI repository: the `rustmesh-*` crates, `rmesh` and `rspike` |
| [Meshtastic firmware](https://github.com/meshtastic/firmware) | protocol this repeats: relay decisions, rebroadcast windows and packet fields cited to its source, gap by gap, in [`protocol-adherence.md`](docs/protocol-adherence.md) |
| [MeshCore](https://github.com/meshcore-dev/meshcore) | second protocol: frame layout, group-channel rule and advert timestamp rule |
| [openhop_repeater](https://github.com/openhop-dev/openhop_repeater) | Python repeater for the same hardware and an independent implementation of both protocols; its driver is this project's byte-level ground truth (`tools/openhop-lab/`), and its checked-in 868 MHz settings are stale for a US bench |
| [RadioLib](https://github.com/stag57/RadioLib) | SX1262 opcode and register constants, cross-checked against the datasheet and verified on hardware |
| YayRF (`yaymesh-firmware`) | Arduino/ESP32 firmware for these radios; four reliability behaviours ported here behind opt-in flags: adaptive CAD detection peak, wake-slot idle cadence, false-hit accounting, flood retries with overhear route learning |
| yaymesh and `meshmonitor` | MeshCore + Meshtastic client and companion gateway: gateway-side decrypt/decode path this daemon's MQTT uplink was cross-validated against, and ingestion point for [`mqtt.md`](docs/mqtt.md) |
| Ramble | yaymesh's companion chat client; source of the relay-byte ranking rule `GET /api/nodes` uses |
| [MeshToad V3](https://mtnme.sh/devices/MeshToad/) | board this project is developed and tested on; in the US sold by [Muzi Works](https://muzi.works/products/nullhop-meshtoad-v3). Schematic in `docs/meshtoad/`, pin map in [`hardware.md`](docs/hardware.md) |

YayRF, yaymesh/meshmonitor and Ramble come from checkouts whose upstreams are
private or unpublished, so they are named, not linked — the same rule
[`third-party-licenses.md`](docs/third-party-licenses.md) states for them. The
MeshToad links are the maker's page and US retailer, not software upstreams.

## Workspace

This repository is the application: `crates/rr-daemon` — the `rustrepeater` binary
(`run` / `monitor` / `survey` / `tx-test`, companion socket, web API, embedded
dashboard, `[mqtt]` publisher) — plus `ui/` and the docs, examples and container
files. It is GPL-3.0-or-later.

## Where this repository lives

[https://gitlab.com/corruptedstack/rustrepeater](https://gitlab.com/corruptedstack/rustrepeater)
is the primary — the URL `Cargo.toml`'s `repository` names and the one to file
issues against.
[https://github.com/dblaber/rustrepeater](https://github.com/dblaber/rustrepeater)
is a read-only mirror kept for CI and GitHub readers; a push to it is the primary's
mirror job, never a place to commit. The library half it builds on is
[https://gitlab.com/corruptedstack/rustmesh](https://gitlab.com/corruptedstack/rustmesh),
with the exact tag or branch declared in `Cargo.toml`.

Everything else is a dependency from the library repository: the eight `rustmesh-*`
libraries in `Cargo.toml`'s `[workspace.dependencies]` (dual MIT OR Apache-2.0),
plus the two tool binaries — installed rather than linked, because a dependency's
binary is not otherwise put on disk (see *One spelling changes between the two
repositories*).

| Crate | Role | Licence |
|---|---|---|
| `rustmesh-ch341` | libusb driver for the CH341 bridge: CS-bracketed 0xA8 stream frames, UIO GPIO, exact IN clocking | MIT OR Apache-2.0 |
| `rustmesh-sx1262` | SX126x driver on a bus trait: bring-up ops, sync word, RX/TX entry, IRQ/buffer/status reads | MIT OR Apache-2.0 |
| `rustmesh-airtime` | LoRa time-on-air and symbol-time math, the bandwidth table, per-slot duty budgets | MIT OR Apache-2.0 |
| `rustmesh-radio` | board layer: `open_radio` (verified bring-up), `enter_rx`, `tx_frame`, backend choice + adapter selectors | MIT OR Apache-2.0 |
| `rustmesh-spidev` | `LoraBus` backend on `/dev/spidevX.Y` + `/dev/gpiochipN` (SBC SPI hats) — first field bring-up on RAK6421 + RAK13302 (RX verified; TX uncalibrated) | MIT OR Apache-2.0 |
| `rustmesh-sim` | lab-only `LoraBus` backend: simulated chips on a shared in-process medium, so multi-radio behaviour is testable with zero hardware | MIT OR Apache-2.0 |
| `rustmesh-meshtastic` | Meshtastic 2.x air frames: header codec, channel crypto (AES-CTR), rebroadcast verdicts | MIT OR Apache-2.0 |
| `rustmesh-meshcore` | MeshCore air frames: framing, dedup hash, AES-128-ECB group channels + MAC, advert parse, flood loop-guard | MIT OR Apache-2.0 |
| `rustmesh-cli` | the `rmesh` binary: one-shot test tools `mt-send`, `mc-send`, `mc-advert`, `mt-listen`, `mc-listen`, `devices`, `probe`. **Installed, not linked**: no `[workspace.dependencies]` entry | MIT OR Apache-2.0 |
| `rustmesh-spike` | the `rspike` binary: hardware lab notebook, full bring-up probe + `--cad`/`--noise`/`--scan-probe`. **Installed, not linked** | MIT OR Apache-2.0 |
| `rr-daemon` | **this repository**: the daemon, its API and its dashboard | GPL-3.0-or-later |

The line is provenance, not tidiness: relay and rebroadcast policy read out of GPL
firmware lives here; drivers and codecs were written against the datasheet, MIT
MeshCore and this bench's own measurements.
[`docs/third-party-licenses.md`](docs/third-party-licenses.md) states which numbers
in the permissive crates came from a GPL project's generated headers, so you can
judge that line rather than trust it.

**One spelling changes between the two repositories.** The commands in this README
and `AGENTS.md` are written `cargo run -p rustmesh-cli …` / `-p rustmesh-spike …`,
how the development workspace runs them. In this tree those packages are
dependencies, so `cargo run -p` and `cargo build -p` cannot reach them; `cargo
install` puts their binaries on disk and needs the package named, because a `--git`
source holds two packages with binaries. The same `<rustmesh-tag>` substitution
applies to these `--locked` install commands:

```sh
cargo install --git https://gitlab.com/corruptedstack/rustmesh --tag '<rustmesh-tag>' rustmesh-cli   --locked
cargo install --git https://gitlab.com/corruptedstack/rustmesh --tag '<rustmesh-tag>' rustmesh-spike --locked
rmesh devices
rspike
```

`rustmesh-cli` ships `rmesh` and `rustmesh-spike` ships `rspike`; both work with no
daemon or config file and are documented by the library workspace's README. The
container image does the same through `tools/build-bins.sh`, because its healthcheck
runs `rmesh ctl`.

## Transmitting

This drives a radio transmitter. Nothing here checks, caps or validates your
frequency, power or duty cycle against anyone's rules — a slot on a frequency your
regulator does not allow transmits exactly as configured, and so does a repeater
forwarding other people's traffic on it. The example configs describe the **US**
band plan and are starting points, not compliance. Following the rules where you
operate is your responsibility; [`legal.md`](docs/legal.md) is the full statement,
including what the daemon does and does not do about duty cycle.

To see everything the daemon does before it keys the transmitter, run it in
`monitor` or `survey` mode: both receive without transmitting. On a board with a
switched front end (the RAK13302's SKY66122, for one), conducted power is not
calibrated per board — check it before leaning on one as a relay, per
[`hardware.md`](docs/hardware.md#spi-boards).

## License

Two licences, and this tree holds only one of them:

| | Licence |
| --- | --- |
| **This repository** — the repeater daemon in `crates/rr-daemon` and the dashboard in `ui/` | **GPL-3.0-or-later** ([`LICENSE`](LICENSE)) |
| **The libraries it builds on** — [https://gitlab.com/corruptedstack/rustmesh](https://gitlab.com/corruptedstack/rustmesh) at the pin declared in `Cargo.toml`: the CH341/SX1262/spidev transports, the radio bring-up layer, the simulated chip, the LoRa airtime math, both protocol codecs, and the `rmesh` and `rspike` binaries | **MIT OR Apache-2.0** ([`LICENSE-MIT`](LICENSE-MIT), [`LICENSE-APACHE`](LICENSE-APACHE)) |

The line is drawn by provenance, not tidiness: relay and rebroadcast policy in the
daemon (frame eligibility, device-role contention windows, modem-preset table,
MeshCore's overhear link model) was read out of GPL firmware, so it lives in the
GPL crate. Driver and codec layers were written against the SX1262 datasheet, MIT
MeshCore, MIT RadioLib and openhop, and one bench's measurements, so they are
permissive and live in their own repository. Take `rustmesh-radio` or
`rustmesh-meshtastic` on its own under either permissive term — Apache-2.0 carries
the patent grant, worth having for chip-control code.

[`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE) are carried here
because the built binary links those crates, and a recipient gets every licence text
that applies to what they received. `LICENSE` covers everything in this tree.

This project was developed against Meshtastic firmware and YayRF (GPL), MeshCore
(MIT), `meshmonitor_reference` (BSD-3), Ramble (CC0) and openhop (MIT), reading
their source for behaviour rather than taking code.
[`docs/third-party-licenses.md`](docs/third-party-licenses.md) states which numbers
came from a GPL project's generated headers and which crate each rule ended up in;
the libraries carry their own record in
[`NOTICE.md`](https://gitlab.com/corruptedstack/rustmesh/-/blob/main/NOTICE.md).

That file is also the notice: each reference's licence, what came out of it, the
licences of crates and npm packages in the binary, and what redistributing this
program obliges you to do — for a GPL program, shipping its source. The daemon
embeds the dashboard and links the permissive crates, so the built program goes out
under GPL-3.0-or-later, and a published container image owes Corresponding Source
like any GPL conveyance: name the commit it was built from and keep that source
reachable.
