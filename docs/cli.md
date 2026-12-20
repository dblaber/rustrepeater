# `rmesh` — one job per run

`rmesh` initialises the radio, does one thing, and exits. No daemon, no config
file. Each airframe has a **preset** — the two nets this bench has received on
air — and every parameter of a preset is also a flag, so a net on another
frequency or SF is one flag away.

In this workspace every command is `cargo run -p rustmesh-cli -- <cmd>`; the
installed binary is `rmesh`. In the published application tree the tool is not a
workspace member and comes from the library repository
([`docs/publishing.md`](publishing.md)).

## Commands

| Command | Does |
|---|---|
| `mt-send <text...>` | transmit one **Meshtastic** frame (alias: `send`) |
| `mc-send <text...>` | transmit one **MeshCore** group-channel frame |
| `mt-listen` | RX dump on the Meshtastic slot (alias: `listen`) |
| `mc-listen` | RX dump on the MeshCore slot |
| `listen --protocol <mt\|mc>` | the two listen aliases in one spelling |
| `mc-advert` | TX a signed MeshCore advert — makes this radio a named node |
| `ctl <verb>` | talk to a running daemon's companion socket: `status`, `packets`, `nodes`, `send`, `advert`, `restart`, `scan-start`, `scan-stop`, `shutdown` |
| `devices` | list the radios present and the flag that picks each one |
| `probe` | the same listing, resetting each radio to check it answers |

`rmesh <cmd> --help` lists the per-command flags.

## Presets

| Preset | Freq | SF | BW | CR | Preamble | Sync (`0x0740`) | LDRO |
|---|---|---|---|---|---|---|---|
| Meshtastic (US LongFast) | 906 875 000 | 11 | 250 kHz | 5 | 16 | `0x24B4` (`0x2B`) | off (8.2 ms symbols) |
| MeshCore (US/Canada standard) | 910 525 000 | 7 | 62.5 kHz | 5 | 32 | `0x1424` (`0x12`) | off (2.0 ms symbols) |

Every column is a flag: `--freq <hz> --sf <n> --bw <khz> --cr <n>
--preamble <n> --sync-word <hex> --ldro auto|on|off`. The MeshCore preset is its
region **standard** (what current firmware ships with); an older narrow net is
`--sf 11`, and the preamble follows the SF by MeshCore's own rule (32 at SF≤8,
16 above) unless `--preamble` says otherwise.

Device selection is `--usb <bus:addr|port=<path>|serial=<s>>` or
`--spi <node> [--spi-chip <n>] [--pins reset=..,busy=..,irq=..,en=12;13]` — see
[`hardware.md`](hardware.md). `en=` is the front-end enable list,
semicolon-separated (the RAK13302's SKY66122 needs `en=12;13` on slot 1); the
lines are driven high and held, so a host-side pin-holder service would now
block the tool with EBUSY.

## Meshtastic

```sh
# TX on the default channel (firmware default PSK, LongFast name)
cargo run -p rustmesh-cli -- mt-send "hello mesh"

# TX on your own channel. The channel name matters: it XOR-hashes into the header.
cargo run -p rustmesh-cli -- mt-send --channel mychan --psk '<b64-psk>' "hello" \
    --node 0x12345678 --hop-limit 3

# Every send listens for its own frame afterwards (--echo-seconds, default 5;
# 0 or --no-echo to skip). On a live net the match is usually the packet
# digipeated back by someone else's node, which proves both directions.
cargo run -p rustmesh-cli -- mt-send "hello" --echo-seconds 20

# RX + decrypt. --raw hex-dumps frames, --from filters a node.
cargo run -p rustmesh-cli -- mt-listen --channel mychan --psk '<b64-psk>' --seconds 120
cargo run -p rustmesh-cli -- mt-listen --seconds 30 --debug-phy   # count CRC/header errors too
```

## MeshCore

```sh
# TX a group text (flood-routed, unverified-channel semantics like the firmware)
cargo run -p rustmesh-cli -- mc-send --mc-secret 'mychan=<b64-or-hex-secret>' "hello"
cargo run -p rustmesh-cli -- mc-send --mc-secret 'mychan=<secret>' "hello" --echo-seconds 20

# RX + decrypt. Several group channels at once, comma-separated.
cargo run -p rustmesh-cli -- mc-listen --mc-secret 'a=<secret-a>,b=<secret-b>' --seconds 300

# Off the standard preset? Override the slot; nothing else changes.
cargo run -p rustmesh-cli -- mc-listen --sf 11 --mc-secret 'mychan=<secret>' --seconds 300
cargo run -p rustmesh-cli -- mc-listen --freq 915000000 --sf 9 --bw 62 --cr 5 \
    --mc-secret 'mychan=<secret>' --seconds 300
```

`mc-listen` prints every frame it syncs (ADVERT, GRP_TXT, PATH, …), decodes
adverts (name / type / position) and decrypts group texts whose channel hash it
recognises.

An advert is the one MeshCore transmit a peer can attribute to anyone: the
payload opens with the public key and everything after it is Ed25519-signed, and
a peer verifies that signature before it stores the contact **or forwards the
packet**. Group texts carry no identity, and a forwarded flood copy is dropped by
the dedup table of every node that already heard the original. `mc-advert` is
therefore publishing — a command you run deliberately, never something that
happens on its own.

```sh
# Build and verify one without transmitting: prints the node id this key advertises as.
cargo run -p rustmesh-cli -- mc-advert --name "rustrepeater bench" --verify-only

# Transmit it, and listen for a neighbour's copy coming back with its stamp on it.
cargo run -p rustmesh-cli -- mc-advert --name "rustrepeater bench" \
    --key ~/.config/rustrepeater/mc-identity.key --echo-seconds 120
```

The key file is created `0600` if missing. Its default path is beside the
daemon's `[state]` file, else `~/.config/rustrepeater/mc-identity.key` — never
the current directory, because a relative default would write a private key into
whatever tree the tool was started from. Losing it means a new node id: peers
keep the advert the old key signed.

To ask whether a real MeshCore build would accept a frame — with no radio
involved — run [`tools/mc-advert-oracle/check.sh`](../tools/mc-advert-oracle/check.sh).
It compiles the ed25519 from the pinned `references/meshcore` checkout and grades
three vectors: our advert, a live captured repeater advert, and a one-bit-tampered
copy. It proves the frame, not the radio.

## When nothing is heard

```sh
RR_SPI_TRACE=1 cargo run -q -p rustmesh-cli -- mc-listen --seconds 10   # logical SPI frames
cargo run -q -p rustmesh-cli -- mc-send --mc-secret '<secret>' --debug-hex "probe"
```

Check in this order — these are the settings that have actually caused deafness
on this bench ([`low-level-radio.md`](low-level-radio.md) §7):

1. **sync word** (`--sync-word`): a MeshCore slot on Meshtastic's `0x24B4` hears
   nothing at all, not even a preamble, and reads as a quiet net;
2. **LDRO** (`--ldro`) against the SF;
3. **bandwidth and payload length**.

Then confirm the *peer's* frequency before blaming the link: MeshCore gives a
sender no feedback about a neighbour sitting on another channel, and silence on
our side after a transmit is not evidence — a node is not obliged to repeat, and
a repeater that advertises on a 47 h timer may simply not be up.
