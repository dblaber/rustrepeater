# rustrepeater

A Linux LoRa repeater for Meshtastic and MeshCore: a host-side driver for an
SX1262-class radio on a CH341 USB bridge (or an SBC SPI hat), a scan loop that
round-robins a plan of slots, and a relay policy ported from firmware for both
airframes. It ships as a single static binary with an embedded web dashboard,
REST + websocket API and companion socket.

It repeats on the air it is configured for — and only that: `monitor` and
`survey` never key the transmitter, MeshCore forwarding is opt-in, and the
identity broadcasts are off until you arm them.

<p>
  <img src="assets/readme/overview-dark.png#gh-dark-mode-only" alt="The dashboard, dark theme" width="420" />
  <img src="assets/readme/overview.png#gh-light-mode-only" alt="The dashboard, light theme" width="420" />&nbsp;&nbsp;
  <img src="assets/readme/slots-dark.png#gh-dark-mode-only" alt="The slot plan editor, dark theme" width="420" />
  <img src="assets/readme/slots.png#gh-light-mode-only" alt="The slot plan editor, light theme" width="420" />
</p>

## Getting started

**The recommended path is Docker Compose** — nothing to install but Docker. The
profile below starts a **simulated** radio, so it works with no hardware, and a
real run uses the same compose file: the profiles differ only in the config
file and the device grant. A source build is one section further down.

```sh
git clone https://gitlab.com/dblaber/rustrepeater
cd rustrepeater
docker compose --profile sim up --build
```

Open <http://127.0.0.1:8081> and sign in as `admin` with
`sim-dev-password-not-a-secret` — compose's default for this profile, published
on the host's loopback only. Set `RR_ADMIN_PASSWORD` (in the environment or in a
`.env` next to the compose file) to change it: both seeds name it as
`[web] admin_password_env`, and it is the one credential the API has.

This is a full daemon on simulated chips — a loud `SIMULATED` banner and no RF,
so an antenna would hear nothing. Its config is baked into the image and its root
filesystem is read-only, which is why this profile takes no channel key: keys
belong to a real run's `config/config.toml`, below. Stop the run with Ctrl-C.

**With a radio on this machine**, plug it in first, then:

```sh
sudo cp container/99-rustrepeater-radio.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules && sudo udevadm trigger   # then replug the adapter
mkdir -p config && cp container/config.example.toml config/config.toml
$EDITOR config/config.toml                                    # channel keys; [web] is already armed
{ printf 'RR_ADMIN_PASSWORD=%s\n' "$(openssl rand -base64 24)"; } > .env
eval "$(container/radio-node.sh)"                             # resolves the device node compose grants
docker compose --profile radio up -d --build
```

Before it relays anything, the same image can check the board:

```sh
docker compose --profile radio run --rm --entrypoint rmesh rustrepeater probe
```

That resets the chip and reads its mode; it transmits nothing. The dashboard is
then at `http://127.0.0.1:8081/`. [`container/README.md`](container/README.md) is
these steps in full, with the failure modes: why the device node has to be
resolved at `up` time, what a missing `RR_ADMIN_PASSWORD` actually does (the API
switches off and the scan keeps running, so the container still reads `healthy`),
and what to do after a replug.

The compose files build the image locally, so this works whether or not a
published image exists — see *The container image*, below.

### What you are looking at

<p>
  <img src="assets/readme/live-dark.png#gh-dark-mode-only" alt="The live packet feed, dark theme" width="420" />
  <img src="assets/readme/live.png#gh-light-mode-only" alt="The live packet feed, light theme" width="420" />&nbsp;&nbsp;
  <img src="assets/readme/config-dark.png#gh-dark-mode-only" alt="The config page, dark theme" width="420" />
  <img src="assets/readme/config.png#gh-light-mode-only" alt="The config page, light theme" width="420" />
</p>

The dashboard edits the config through the API and reloads the run when a write
needs it. The API answers the same views `ctl status` does. Neither one ever
returns a key, and every field that is unknown is blank rather than guessed.

**The first thing to set on a real run**, in this order:

1. a channel key — `/channels` (`[channel]`, `[[mc_channels]]`). Both airframes'
   published default keys are armed for RX out of the box, so a run decodes the
   public channel before you add anything;
2. the scan plan — `/slots`;
3. leave it `monitor` until you have seen the frames you expect.

### The config file

Everything lives in one TOML file; a slot is one air, and the loop visits slots
in order. The same keys are editable in the dashboard.

```toml
[device]
name = "rustrepeater"
node_id = "0xDEADBEEF"       # the id forwarded packets are stamped with

[radio]
backend = "ch341"
[radio.usb]
port = "5-2.1"               # the physical socket: survives replugs and reboots

[[slots]]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000          # US LongFast
# sf, bw_khz, cr, preamble, sync_word, dwell_ms: derived from `protocol` if unset

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000          # US/Canada standard

[channel]                    # the Meshtastic channel TX uses
name = "mychan"              # hashed with the PSK into the header byte
psk_b64 = "<b64-psk>"

[[mc_channels]]              # MeshCore group channels to decrypt and send on
name = "mychan"
secret_b64 = "<b64-secret>"

[relay]
role = "client"              # firmware's rebroadcast timing

[mc_relay]
enabled = false              # MeshCore forwarding: opt-in
path_hash = "auto"           # required once enabled — your identity's own bytes

[web]
listen = "127.0.0.1:8080"
admin_password_env = "RR_ADMIN_PASSWORD"
```

`cargo run -p rr-daemon -- devices config/my.toml` checks a file without
touching the radio, and
[`crates/rr-daemon/examples/`](crates/rr-daemon/examples/) has a working file
per shape (relay, CAD scanner, survey, two brokers, fabric, SPI hat) — all of
them parsed and validated by a test, so none of them is stale. The repository
ships no config with secrets in it; a real one is gitignored.
[`configuration.md`](docs/configuration.md) is the reference.

**Losing the identity keys matters.** The MeshCore and Meshtastic keypairs are
created `0600` next to the `[state]` file and **never regenerated** — that key is
the node peers know. Back it up; losing it makes you a different node.

### Build from source

Rust (stable) and libusb-1.0:

```sh
sudo apt-get install -y build-essential pkg-config libusb-1.0-0-dev   # Debian/Ubuntu
cargo build --release -p rr-daemon
cargo run -p rr-daemon -- run config/my.toml
```

With `npm` present, `crates/rr-daemon/build.rs` builds `ui/` and embeds the
dashboard in the binary; without it the API answers and the web routes explain
how to build the dashboard. The dashboard's map is the one part of a running
daemon that fetches from somewhere else: OpenStreetMap raster tiles
([`osm-tile-usage.md`](docs/osm-tile-usage.md)).

## Choosing a radio

With one adapter, nothing to configure. Two adapters, or a board that is not
answering, starts with the tool that lists and prods them:

```console
$ cargo run -p rustmesh-cli -- probe
USB adapters (0x1a86:0x5512):
  1. bus 5 addr 4 port 5-2.1 1a86:5512 "USB2.0-Serial"
     id:   CH341 in USB→SPI/parallel mode (what this stack drives)
     use:  --usb 5:4   or   --usb port=5-2.1
           --usb serial=20051401
     probe: bus 5 addr 4 port 5-2.1 1a86:5512 "USB2.0-Serial": radio alive — status 0x2a (STBY_RC) → 0x32 (STBY_XOSC)

SPI: no /dev/spidev* nodes — no SPI radio can be attached here
```

A listing only proves a USB bridge is present; `probe` resets the chip and reads
its mode twice. `0x2a → 0x32` is the answer you want: the chip responded to its
reset and its oscillator came up. `0x00` or `0xff` is a stuck MISO — no radio
behind the bridge — and an unchanged status means the TCXO is unpowered, which
makes every mode change the chip ignores. With two boards, name one by
**port path** (`--usb port=5-2.1`, or `usb = { port = "5-2.1" }` in config),
because the bus/address pair moves on every replug and every reboot.
[`hardware.md`](docs/hardware.md#choosing-which-radio) has the udev rule, the SPI
hat's pin keys, and the table of what each failing read means.

## `rmesh` — one job per run

No daemon, no config file: initialises the radio, does one thing, exits. The
defaults are the two nets this bench has received on air, and every one of those
parameters is also a flag.

```sh
# TX a Meshtastic text, and listen for it coming back off someone else's node
cargo run -p rustmesh-cli -- mt-send "hello mesh" --echo-seconds 20
cargo run -p rustmesh-cli -- mt-send --channel mychan --psk '<b64-psk>' "hello"

# RX, and decrypt
cargo run -p rustmesh-cli -- mt-listen --seconds 300
cargo run -p rustmesh-cli -- mc-listen --mc-secret 'mychan=<b64-secret>' --seconds 300

# MeshCore has no identity in a text message, so an advert is how anyone learns
# this radio exists. Publishing, on a timer you set, never by itself
cargo run -p rustmesh-cli -- mc-send --mc-secret 'mychan=<secret>' "hello"
cargo run -p rustmesh-cli -- mc-advert --name "bench" --verify-only

# talk to a running daemon
cargo run -p rustmesh-cli -- ctl status
cargo run -p rustmesh-cli -- ctl send --protocol meshcore --channel mychannel "hi"
cargo run -p rustmesh-cli -- ctl shutdown
```

In the published application tree these tools are not workspace members: they
come from the library repository, one `cargo install` away
([`publishing.md`](docs/publishing.md)).

## The daemon

```sh
cargo run -p rr-daemon -- run     config/my.toml    # scan, decode, repeat
cargo run -p rr-daemon -- monitor config/my.toml    # receive only: every slot's tx stays 0
cargo run -p rr-daemon -- survey  config/my.toml --seconds 3600   # survey grid, never transmits
cargo run -p rr-daemon -- replay  config/my.toml capture.hexl --relay   # offline, no chip
cargo run -p rr-daemon -- tx-test config/my.toml
```

`monitor` is receive-only in code, not by convention: the mode is passed down,
every TX site refuses, and the per-slot table stays at `tx = 0` while traffic is
heard — which is how you tell a monitor run from a relay run that is idle.

Two things worth knowing before a long unattended run:

* `--seconds` bounds a capture and makes the run flush `[state]` on the way out;
  `timeout(1)` kills it before the flush, so don't wrap one in that.
* `docker stop`, `systemctl stop` and Ctrl-C stop **cooperatively** (state
  flushed, MQTT goodbye published). A *second* signal is the escape hatch and
  leaves immediately without the flush.

The dashboard's run controls, `POST /api/mode` and `rmesh ctl scan-start` switch
modes by the same cooperative exit and `exec` the new one in the **same PID** on
the same ports, so a supervisor sees one continuous process.
[`daemon.md`](docs/daemon.md) is the reference: modes, the companion socket,
capture and replay, and a radio that is unplugged mid-run.

## Two airframes, and the rules that keep a net alive

* **Meshtastic** rebroadcast timing comes from firmware's `DeviceConfig` roles —
  a `client` transmits in the late window and cancels its queued relay when
  another node already sent the packet; a `router` goes early. `client_mute`
  hears and never transmits. The startup banner prints the slot's modelled RX
  **coverage** (`window / cycle`, frame size stated), because a dwell that is
  shorter than the frame it expects is blind, and a longer one trades another
  slot's share for it.
* **MeshCore** forwarding is off until `[mc_relay] enabled` is true. The
  forwarding node's stamp is its **own identity's key prefix** — write
  `path_hash = "auto"` and the daemon derives it, so your repeats show up
  attributed to your node rather than being dropped by every client's dedup
  table. `same_slot` is what makes a one-radio repeater possible at all: it
  forwards back out of the air the frame arrived on, bounded by that stamp plus
  dedup recorded the instant a frame is heard.

Adverts and node-info broadcasts make the radio a named node, and **all of them
default to off**. They go out on the cadence you set, with MeshCore's
strictly-increasing-timestamp rule preserved across a restart.

## More than one radio

A `[[radios]]` table runs one scan loop per member plus a bridge task with
explicit guards: `mc_shift` off by default, `mt_require_channel` on by default,
no frame we originated shifted at all.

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

`backend = "sim"` exercises a two-board deployment on one machine, or on a
machine with no radio at all — the same engine and bridge code, and the simulated
chips talk through an in-process medium, so nothing outside the process can hear
them:

```sh
cargo run -p rr-daemon -- run crates/rr-daemon/examples/config.sim-fabric.toml
```

[`fabric.md`](docs/fabric.md) is the bridge policy and the sim. The normal
deployment is one radio scanning multiple presets; **two physical boards running
the fabric together have never been tested on air** — policy and fabric are
verified offline and by live smoke test with the second adapter absent.

## Telemetry out

`[mqtt]` publishes `status` (retained, with a Last Will), `rx`, `tx` and
`metrics`. Off unless enabled. The bus is **per airframe**: one table, two
sessions, two topic trees, and Meshtastic's is firmware's `ServiceEnvelope`
contract byte for byte, so a stock meshmonitor or gateway UI ingests it
unchanged. Each protocol may name its own broker and credential. A clean stop
publishes its own goodbye before it disconnects, so a stopped run reads as
`reason: "clean"` and a killed one as `connection-lost`.
[`mqtt.md`](docs/mqtt.md).

## Tests and hardware probes

```sh
sh tools/ci.sh                  # dashboard, fmt, clippy -D warnings, test, doc — what CI runs
cargo run -p rustmesh-spike     # full radio bring-up: expect 6x [PASS]
```

Codec, scheduler, config and API tests need no hardware, and the daemon runs
against simulated chips. The live graders answer what needs a counterparty —
`tools/mc-advert-oracle/check.sh` (does *MeshCore's* ed25519 accept our advert),
`tools/mqtt-smoke/run.sh` (the bus), `tools/mqtt-envelope-oracle/check.sh`
(does firmware's own schema parse our bytes).
[`testing.md`](docs/testing.md) is the index of what each harness in `tools/`
answers and what it needs to run.

## The container image

CI's container job builds the image and smoke-checks both binaries on every push,
and the workflow holds the steps that would publish `ghcr.io/dblaber/rustrepeater`
(`latest` from a push to `main`, `v<version>` from a release tag, nothing from a
pull request). **Nothing has been published yet**: the registry has no package for
this repository as of 2026-12-15, and the job runs a plain `docker build`, so what
it publishes is one architecture, not a manifest list. Until a publish has run,
build it: `docker compose --profile sim build`, or `docker build -t rustrepeater .`
— which is what the commands at the top of this file do.

The container reference — the device grant, the seeds, the `arm64` build the bench
actually runs, and the GPL §6 duty a published image carries — is
[`containerization.md`](docs/containerization.md).

## Documentation

| Read | For |
|---|---|
| [`configuration.md`](docs/configuration.md) | every table, the examples, what is derived and why |
| [`daemon.md`](docs/daemon.md) | modes, stop semantics, the companion socket, capture and replay |
| [`cli.md`](docs/cli.md) | every `rmesh` command, both presets, the deafness checklist |
| [`hardware.md`](docs/hardware.md) | boards, permissions, choosing a radio, what a bad `probe` means |
| [`web-api.md`](docs/web-api.md) | every endpoint, the websocket, the one credential, the survey grid |
| [`mqtt.md`](docs/mqtt.md) | topics, retained status and Last Will, per-protocol brokers |
| [`containerization.md`](docs/containerization.md) | device grants, the seeds, deploying to an SBC |
| [`fabric.md`](docs/fabric.md) | two radios, the bridge guards, `rustmesh-sim` |
| [`testing.md`](docs/testing.md) | what CI runs, the live graders, `rspike` |
| [`low-level-radio.md`](docs/low-level-radio.md) | CH341/SX1262 transport behaviour, measured here |
| [`protocol-adherence.md`](docs/protocol-adherence.md) | our codecs audited against firmware, cited by line |
| [`legal.md`](docs/legal.md) | who answers for the regulator's rules, and what the code does about them |
| [`publishing.md`](docs/publishing.md) | how this repository is published and mirrored |

## Status

Phase 0–3 complete; Phase 4 (the web API and dashboard) landed. The receipts:

* Both airframes **received by a third party**: a Meshtastic bot on the private
  channel answered our node id; a MeshCore client rendered our text, and its app
  counted the two repeaters' copies as one; our signed advert put a new node in
  that app.
* **Our MeshCore relay witnessed by another node** — a third-party text, our
  stamped copy (`mode=0x20 irq=0x0001`), and a second node logging our stamp
  `path=7d`. Our forwarded copy is byte-identical in shape to the foreign
  repeaters' copies on this air.
* **On air**: `role = client`, MeshCore advert + relay + cross-slot repeat, the
  signed advert, a CAD-probe scanner decoding frames, and a live position
  broadcast, all verified with `[mc_relay] contention` on.
* **Offline**: codecs cross-validated against firmware and meshmonitor; 31
  protocol gaps audited against firmware and MeshCore source, cited to file and
  line ([`protocol-adherence.md`](docs/protocol-adherence.md)).

What has not been done: a `[[radios]]` fabric on two physical boards, and the
`rustmesh-spidev` backend on real hardware (both verified offline; both backlogged).

## Repository layout

| Path | What |
|---|---|
| `crates/rustmesh-ch341` | CH341 USB transport: CS-bracketed stream ops, GPIO, device selection |
| `crates/rustmesh-sx1262` | the SX1262 driver on that transport |
| `crates/rustmesh-spidev` | `LoraBus` over `/dev/spidevX.Y` for SBC hats — never tested on hardware |
| `crates/rustmesh-sim` | an in-process pair of simulated SX1262s on a named medium (lab only) |
| `crates/rustmesh-airtime` | airtime, symbol timing, LDRO rule, duty budget |
| `crates/rustmesh-meshtastic` | air frames: header codec, channel crypto, presets, signed adverts |
| `crates/rustmesh-meshcore` | air frames: framing, group channels, signing and verifying adverts |
| `crates/rustmesh-radio` | board bring-up shared by daemon and CLI |
| `crates/rr-daemon` | the daemon: scan loop, relay policy, web API, MQTT publisher |
| `crates/rustmesh-cli` | `rmesh` |
| `crates/rustmesh-spike` | `rspike`, the lab notebook |
| `ui/` | the dashboard (Vite + React, no component kit), embedded at build time |

## Related projects

Everything this project read, re-implemented and cited — with each licence and
the commit it was read at — is
[`third-party-licenses.md`](docs/third-party-licenses.md).

| Project | What |
|---|---|
| [Meshtastic firmware](https://github.com/meshtastic/firmware) | the protocol this repeats: every relay decision, rebroadcast window and packet field is cited to its source, gap by gap, in [`protocol-adherence.md`](docs/protocol-adherence.md) |
| [MeshCore](https://github.com/meshcore-dev/meshcore) | the second airframe: frame layout, the group-channel rule and the advert timestamp rule |
| [openhop_repeater](https://github.com/openhop-dev/openhop_repeater) | a Python repeater for the same hardware and an independent implementation of both airframes; its driver is this project's byte-level ground truth (`tools/openhop-lab/`), and its checked-in 868 MHz radio settings are stale for a US bench |
| [RadioLib](https://github.com/stag57/RadioLib) | the SX1262 opcode and register constants, cross-checked against the datasheet and verified on hardware |
| YayRF (`yaymesh-firmware`) | Arduino/ESP32 firmware for these radios. Four of its reliability behaviours are ported here behind opt-in flags: adaptive CAD detection peak, a wake-slot idle cadence, false-hit accounting, flood retries with overhear route learning |
| yaymesh and `meshmonitor` | a MeshCore + Meshtastic client and its companion gateway: the gateway-side decrypt and decode path this daemon's MQTT uplink was cross-validated against, and the ingestion point for [`mqtt.md`](docs/mqtt.md) |
| Ramble | yaymesh's companion chat client; the source of the relay-byte ranking rule `GET /api/nodes` uses |
| MeshToad V3 | the board this bench runs: the schematic in `docs/meshtoad/`, and the pin map in [`hardware.md`](docs/hardware.md) |

The last four are read from checkouts whose upstreams are private or unpublished,
so they are named, not linked — the same rule [`third-party-licenses.md`](docs/third-party-licenses.md)
states for them.

## Workspace

This repository is the **application**: `crates/rr-daemon` — the `rustrepeater`
binary (`run` / `monitor` / `survey` / `tx-test`, the companion socket, the web API
and the embedded dashboard, the `[mqtt]` publisher) — plus the dashboard sources in
`ui/` and the docs, examples and container files around them. It is
GPL-3.0-or-later.

## Where this repository lives

[https://gitlab.com/dblaber/rustrepeater](https://gitlab.com/dblaber/rustrepeater) is the **primary** — the URL `Cargo.toml`'s
`repository` names and the one to file issues against.
[https://github.com/dblaber/rustrepeater](https://github.com/dblaber/rustrepeater) is a read-only mirror kept for CI and for
people who live on GitHub; a push to it is the primary's mirror job, never
a place to commit. The library half it builds on is [https://gitlab.com/dblaber/rustmesh](https://gitlab.com/dblaber/rustmesh),
pinned to `v0.1.0`.

Everything else it is built from is a **dependency**, taken from the library
repository: the eight `rustmesh-*` libraries declared in `Cargo.toml`'s
`[workspace.dependencies]`, dual MIT OR Apache-2.0, plus the two tool binaries
they build — installed rather than linked, because a dependency's binary is not
otherwise put on disk (see *One spelling changes between the two repositories*).

| Crate | Role | Licence |
|---|---|---|
| `rustmesh-ch341` | libusb driver for the CH341 bridge: CS-bracketed 0xA8 stream frames, UIO GPIO, exact IN clocking | MIT OR Apache-2.0 |
| `rustmesh-sx1262` | SX126x driver on a bus trait: bring-up ops, sync word, RX/TX entry, IRQ/buffer/status reads | MIT OR Apache-2.0 |
| `rustmesh-airtime` | LoRa time-on-air and symbol-time math, the bandwidth table, per-slot duty budgets | MIT OR Apache-2.0 |
| `rustmesh-radio` | board layer: `open_radio` (verified bring-up), `enter_rx`, `tx_frame`, backend choice + adapter selectors | MIT OR Apache-2.0 |
| `rustmesh-spidev` | `LoraBus` backend on `/dev/spidevX.Y` + `/dev/gpiochipN` (SBC SPI hats) — **never run on hardware** | MIT OR Apache-2.0 |
| `rustmesh-sim` | lab-only `LoraBus` backend: simulated chips on a shared in-process medium, so multi-radio behaviour is testable with zero hardware | MIT OR Apache-2.0 |
| `rustmesh-meshtastic` | Meshtastic 2.x air frames: header codec, channel crypto (AES-CTR), rebroadcast verdicts | MIT OR Apache-2.0 |
| `rustmesh-meshcore` | MeshCore air frames: framing, dedup hash, AES-128-ECB group channels + MAC, advert parse, flood loop-guard | MIT OR Apache-2.0 |
| `rustmesh-cli` | the `rmesh` binary: one-shot test tools `mt-send`, `mc-send`, `mc-advert`, `mt-listen`, `mc-listen`, `devices`, `probe`. **Installed, not linked**: no `[workspace.dependencies]` entry | MIT OR Apache-2.0 |
| `rustmesh-spike` | the `rspike` binary: hardware lab notebook, full bring-up probe + `--cad`/`--noise`/`--scan-probe`. **Installed, not linked** | MIT OR Apache-2.0 |
| `rr-daemon` | **this repository**: the daemon, its API and its dashboard | GPL-3.0-or-later |

The line is provenance, not tidiness. Relay and rebroadcast policy read out of GPL
firmware lives here; the drivers and codecs were written against the datasheet, MIT
MeshCore and this bench's own measurements.
[`docs/third-party-licenses.md`](docs/third-party-licenses.md) states which numbers
in the permissive crates were transcribed from a GPL project's generated headers, so
you can judge that line rather than trust it.

**One spelling changes between the two repositories.** The commands in this README
and in `AGENTS.md` are written `cargo run -p rustmesh-cli …` / `-p rustmesh-spike …`, which is
how the development workspace (every crate a member) runs them. In this tree those
two packages are *dependencies*, so `cargo run -p` cannot reach them and neither can
`cargo build -p`: a dependency's binary is only put on disk by `cargo install`,
which wants the **package** named, because a `--git` source is searched whole and
holds two packages with binaries —

```sh
cargo install --git https://gitlab.com/dblaber/rustmesh --tag v0.1.0 rustmesh-cli   --locked
cargo install --git https://gitlab.com/dblaber/rustmesh --tag v0.1.0 rustmesh-spike --locked
rmesh devices
rspike
```

`rustmesh-cli` ships the `rmesh` binary and `rustmesh-spike` the `rspike` one; both
work with no daemon and no config file, and both are documented by the library
workspace's own README. The container image does the same thing through
`tools/build-bins.sh`, because its healthcheck runs `rmesh ctl`.

## Transmitting

This drives a radio transmitter. Nothing here checks, caps or validates your
frequency, power or duty cycle against anyone's rules — a slot on a frequency
your regulator does not allow transmits exactly as configured, and so does a
repeater forwarding other people's traffic on it. The example configs describe
the **US** band plan and are starting points, not compliance. Knowing and
following the rules where you operate is on you;
[`legal.md`](docs/legal.md) is the full statement, including what the daemon
does and does not do about duty cycle.

If you want to see everything the daemon does before it keys the transmitter,
`backend = "sim"` runs the whole stack with no RF, and `monitor` and `survey`
receive without ever transmitting.

## License

Two licences, and this tree holds only one of them:

| | Licence |
| --- | --- |
| **This repository** — the repeater daemon in `crates/rr-daemon` and the dashboard in `ui/` | **GPL-3.0-or-later** ([`LICENSE`](LICENSE)) |
| **The libraries it builds on** — [https://gitlab.com/dblaber/rustmesh](https://gitlab.com/dblaber/rustmesh) at `v0.1.0`: the CH341/SX1262/spidev transports, the radio bring-up layer, the simulated chip, the LoRa airtime math, both protocol codecs, and the `rmesh` and `rspike` binaries | **MIT OR Apache-2.0** ([`LICENSE-MIT`](LICENSE-MIT), [`LICENSE-APACHE`](LICENSE-APACHE)) |

The line is drawn by provenance, not by tidiness. The relay and rebroadcast
policy in the daemon — a frame's eligibility to be repeated, the device-role
contention windows, the shipped modem-preset table, MeshCore's overhear link
model — was read out of GPL-licensed firmware, so it lives in the GPL crate. The
driver and codec layers were written against the SX1262 datasheet, MIT-licensed
MeshCore, MIT RadioLib and openhop, and one bench's own measurements, so they are
permissive and they live in their own repository. Take `rustmesh-radio` or
`rustmesh-meshtastic` out of it on its own under either permissive term —
Apache-2.0 carries the patent grant, which is the one worth having for
chip-control code.

[`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE) are carried
here because this program conveys them: the built binary links those crates, and a
recipient gets every licence text that applies to what they received, in whichever
repository they got it from. `LICENSE` covers everything in *this* tree.

This project was developed against Meshtastic firmware and YayRF (GPL), MeshCore
(MIT), `meshmonitor_reference` (BSD-3), Ramble (CC0) and openhop (MIT), reading
their source for behaviour rather than taking their code.
[`docs/third-party-licenses.md`](docs/third-party-licenses.md) states exactly
which numbers were read off a GPL project's generated headers and which crate
each rule ended up in, so you can judge it rather than trust it. The libraries
carry their own record in [`NOTICE.md`](https://gitlab.com/dblaber/rustmesh/-/blob/v0.1.0/NOTICE.md)
in that repository.

That file is also the notice: each reference's licence, what came out of it, the
licences of the crates and npm packages that end up in the binary, and **what
redistributing this program obliges you to do** — which, for a GPL program,
includes shipping its source. The daemon embeds the dashboard and links the
permissive crates, so **the built program goes out under GPL-3.0-or-later**, and
a published container image owes Corresponding Source like any other GPL
conveyance: name the commit it was built from and keep that source reachable.
