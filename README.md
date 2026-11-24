# rustrepeater

Linux LoRa repeater daemon that drives USB radios directly — a MeshToad V3
(CH341 USB→SPI/GPIO bridge + SX1262-class module), no intermediate MCU
firmware. Speaks both **Meshtastic** and **MeshCore** airframes from one
radio, time-sliced across slots, with a WebUI planned later.

- Design, roadmap and the verified hardware findings: [PLAN.md](PLAN.md)
- Low-level radio behaviour (read before touching the driver):
  [docs/low-level-radio.md](docs/low-level-radio.md)
- Session guidance for AI assistants: [AGENTS.md](AGENTS.md)

## Status

| Phase | State |
|---|---|
| 0 — hardware bring-up | **complete**: 6× `[PASS]` from `rr-spike`, every CH341/SX1262 clone quirk worked around |
| 1 — single-radio Meshtastic relay | **complete**: TX and RX both verified on air (LongFast, 906.875 MHz) |
| 2 — multi-slot single radio | **in progress**: MT+MC slots, MeshCore RX codec, companion socket, state persistence. MeshCore **verified bidirectionally** on air 2026-11-24. MeshCore *relay* TX intentionally off (flood-loop risk) |
| 3 — multi-radio fabric | not started |

## Workspace

| Crate | Role |
|---|---|
| `rr-ch341` | libusb driver for the CH341 bridge: CS-bracketed 0xA8 stream frames, UIO GPIO, exact IN clocking |
| `rr-sx1262` | SX126x driver on a bus trait: bring-up ops, sync word, RX/TX entry, IRQ/buffer/status reads |
| `rr-core` | protocol-agnostic pieces: airtime math, seen-cache/dedup, TX queue |
| `rr-meshtastic` | Meshtastic 2.x air frames: header codec, channel crypto (AES-CTR), rebroadcast verdicts |
| `rr-meshcore` | MeshCore air frames: framing, dedup hash, AES-128-ECB group channels + MAC, advert parse, flood loop-guard |
| `rr-radio` | MeshToad board layer shared by daemon and CLI: `open_radio` (verified bring-up), `enter_rx`, `tx_frame` |
| `rr-daemon` | the `rustrepeater` binary: `run` (relay) / `monitor` / `tx-test` + companion socket |
| `rr-cli` | one-shot test tools: `mt-send`, `mc-send`, `mt-listen`, `mc-listen`, `ctl` |
| `rr-spike` | hardware lab notebook: full bring-up probe + `--cad`/`--modes`/`--tcxo`/`--scan`/`--hyb` |

## Requirements

- A CH341-based SX1262 board (MeshToad V3) — VID:PID `1a86:5512`.
  Bus/address change on every replug; everything auto-scans.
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

Always sanity-check the radio first:

```sh
cargo run -p rr-spike            # expect 6x [PASS]
```

## `rr-cli` — testing one thing at a time

Every subcommand initialises the radio, does one job, and exits. Each
airframe has a **preset** (the live-confirmed bench nets); any parameter can
still be overridden by a flag.

| Command | Does |
|---|---|
| `rr-cli mt-send <text...>` | transmit one **Meshtastic** frame (alias: `send`) |
| `rr-cli mc-send <text...>` | transmit one **MeshCore** group-channel frame |
| `rr-cli mt-listen` | RX dump on the Meshtastic slot (alias: `listen`) |
| `rr-cli mc-listen` | RX dump on the MeshCore slot |
| `rr-cli listen --protocol <mt\|mc>` | same as the two listen aliases |
| `rr-cli ctl <status\|packets\|send>` | talk to a running daemon's socket |

Presets:

| Preset | Freq | SF | BW | CR | Preamble | Sync (`0x0740`) | LDRO |
|---|---|---|---|---|---|---|---|
| Meshtastic (US LongFast) | 906 875 000 | 11 | 250 kHz | 5 | 16 | `0x24B4` (`0x2B`) | off (8.2 ms symbols) |
| MeshCore (local net) | 910 525 000 | 11 | 62.5 kHz | 5 | 16 | `0x1424` (`0x12`) | **on** (32.8 ms symbols) |

Shared slot flags (all subcommands): `--freq <hz> --sf <n> --bw <khz>
--cr <n> --preamble <n> --sync-word <hex> --ldro auto|on|off --usb <bus:addr>`.
`rr-cli <cmd> --help` lists the per-command flags.

### Meshtastic

```sh
# TX on the default channel (firmware default PSK, LongFast name)
cargo run -p rr-cli -- mt-send "hello mesh"

# TX on your own channel (channel name matters: it XOR-hashes into the header)
cargo run -p rr-cli -- mt-send --channel mychan --psk '<b64-psk>' "hello" \
    --node 0x12345678 --hop-limit 3

# RX + decrypt your channel; --raw hex-dumps frames, --from filters a node
cargo run -p rr-cli -- mt-listen --channel mychan --psk '<b64-psk>' --seconds 120
cargo run -p rr-cli -- mt-listen --seconds 30 --debug-phy   # count CRC/header errors too
```

### MeshCore

```sh
# TX a group text (flood-routed, unverified-channel semantics like the firmware)
cargo run -p rr-cli -- mc-send --mc-secret 'mychan=<b64-or-hex-secret>' "hello"

# RX + decrypt; several group channels can be armed at once (comma-separated)
cargo run -p rr-cli -- mc-listen --mc-secret 'a=<secret-a>,b=<secret-b>' --seconds 300
```

`mc-listen` prints every MeshCore frame it syncs (ADVERT, GRP_TXT, PATH, …),
decodes adverts (name/type/position) and decrypts group texts whose channel
hash it recognises.

### Cross-checking when something is deaf

```sh
RR_SPI_TRACE=1 cargo run -q -p rr-cli -- mc-listen --seconds 10   # logical SPI frames
cargo run -q -p rr-cli -- mc-send --mc-secret '<secret>' --debug-hex "probe"
```

If TX is not heard, check in this order: **sync word (`--sync-word`), then
LDRO (`--ldro`), then payload length/BW** — those are the settings that have
actually caused deafness on this bench ([docs/low-level-radio.md §7](docs/low-level-radio.md)).

## `rustrepeater` daemon

```sh
cargo run -p rr-daemon -- monitor  crates/rr-daemon/examples/config.toml   # RX dump, no TX
cargo run -p rr-daemon -- tx-test  crates/rr-daemon/examples/config.toml   # TX + echo listen
cargo run -p rr-daemon -- run      crates/rr-daemon/examples/config.toml   # relay (production mode)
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
sf = 11
cr = 5
ldro = "auto"             # auto => ON at SF11/62.5k
sync_word = 5156          # 0x1424
preamble = 16
dwell_ms = 1500

[server]                  # newline-JSON companion socket on 127.0.0.1
port = 7789

[state]                   # seen-cache + event-log tail, flushed atomically
path = "/var/lib/rustrepeater/state.json"
```

A two-slot (Meshtastic + MeshCore) demo config is
[`examples/config.scan.toml`](crates/rr-daemon/examples/config.scan.toml).
Keep secrets in a gitignored local config; only the examples are committed.

### Companion socket

With `[server] port` set, the daemon accepts newline-JSON commands on
`127.0.0.1` (TX is executed between RX dwells):

```sh
cargo run -p rr-cli -- ctl status
cargo run -p rr-cli -- ctl packets --n 40
cargo run -p rr-cli -- ctl send "queued text" --protocol meshcore
```

A systemd unit template lives in [`docs/systemd/rustrepeater.service`](docs/systemd/rustrepeater.service).

## Development

```sh
cargo fmt --all && cargo clippy --workspace   # must stay warning-free
cargo test --workspace
cargo run -p rr-spike                         # driver changes are only real at 6x [PASS]
```

Never vendor GPL code (yaymesh/openhop/MeshCore are researched as *ideas*
only, kept out of tree under gitignored `references/`).

## License

MIT OR Apache-2.0.
