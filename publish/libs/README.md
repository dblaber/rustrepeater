<p align="center">
  <img src="assets/logo/logo.svg" alt="rustmesh" width="96" />
</p>

# rustmesh

A modular Rust stack for LoRa mesh applications: SX1262 radio drivers for CH341
USB and Linux SPI, Meshtastic and MeshCore codecs, LoRa timing math, and the
`rmesh` / `rspike` tools. Use the codecs without a radio, or drive a radio from
your own Linux application. Each crate can be used independently.

**Supported host patterns**

- **Raspberry Pi / SBC:** use a CH341 USB adapter or a compatible SX1262 SPI hat
  through Linux `spidev` and GPIO.
- **Desktop / laptop:** use a CH341 USB adapter on a Linux desktop or laptop,
  either directly or in a container.
- **No radio needed:** the protocol and airtime crates are pure Rust, and
  `rustmesh-sim` provides a simulated radio for testing.

The USB and SPI radio backends target Linux. If you want the complete repeater,
see the application repository: `rustrepeater` is the daemon, the web API and the
dashboard, and it is GPL-3.0-or-later. Everything here is **MIT OR Apache-2.0**
and is designed to be taken without it: a permissive crate cannot depend on a GPL
one, and the dependency direction is protocols → radio → chip.

```
rustmesh-ch341    CH341 USB→SPI bridge: libusb transport, CS-bracketed stream
                  framing, UIO GPIO, adapter enumeration and selection
rustmesh-sx1262   SX126x driver over a bus trait: bring-up ops, sync word,
                  RX/TX entry, IRQ, buffer and packet-status reads
rustmesh-spidev   the same bus trait on /dev/spidevX.Y + /dev/gpiochipN, for
                  SPI hats on an SBC
rustmesh-radio    board layer over both buses: the verified bring-up sequence,
                  RX entry, TX, backend selection, USB selectors
rustmesh-airtime  LoRa time-on-air and symbol-time math, the bandwidth table,
                  a per-slot duty budget  (no hardware dependency at all)
rustmesh-sim      a simulated SX1262 whose far end is another simulated chip on
                  a shared in-process air, so multi-radio behaviour is testable
                  with no hardware  (lab-only, never auto-detected)
rustmesh-meshtastic  Meshtastic 2.x air frames: header codec, AES-CTR channel
                  crypto, roles and rebroadcast delays, presets, signed nodeinfo
rustmesh-meshcore    MeshCore air frames: framing, AES-128-ECB group channels
                  + MAC, advert signing and verification, flood-path stamping
rustmesh-cli      the `rmesh` binary: one-shot TX/RX tools and the companion-
                  socket client — mt-send, mc-send, mc-advert, mt-listen,
                  mc-listen, ctl
rustmesh-spike    the `rspike` binary: a bring-up probe that prints [PASS]/[FAIL]
                  for the chip, in the order that is known to work
```

## Where this repository lives

[{{LIBS_URL}}]({{LIBS_URL}}) is the **primary**: it is what `Cargo.toml`'s
`repository` names and what the lines above resolve from.
[{{SELF_MIRROR}}]({{SELF_MIRROR}}) is a read-only mirror, kept for CI and for
people who live on GitHub. Pin a tag, not a branch: `main` moves,
and a build that tracks it will one day break on someone else's push.

Issues and merge requests belong on the primary, which is where they get answered.

## Using it as a dependency

```toml
[dependencies]
rustmesh-radio = { git = "{{LIBS_URL}}", tag = "{{LIBS_TAG}}" }
rustmesh-meshtastic = { git = "{{LIBS_URL}}", tag = "{{LIBS_TAG}}" }
```

The crates are also published independently on crates.io:
`cargo add rustmesh-meshtastic` works.

## Installing the two tools

`rustmesh-cli` builds `rmesh`, `rustmesh-spike` builds `rspike`. From a clone of
this workspace, `cargo run -p rustmesh-cli -- devices` works; from anywhere else,
name the **package**, because a `--git` source is searched whole and holds two
packages with binaries, so a bare `--git … --bins` refuses with *multiple packages
with binaries found*:

```sh
cargo install --git {{LIBS_URL}} --tag {{LIBS_TAG}} rustmesh-cli     # rmesh
cargo install --git {{LIBS_URL}} --tag {{LIBS_TAG}} rustmesh-spike   # rspike
```

Both need permission to open the adapter (`1a86:5512` for the MeshToad), which on
Linux means a udev rule — the application repository's README carries one — or a
one-off `sudo -E`; the SPI backend additionally needs `/dev/spidevX.Y` and a
`/dev/gpiochipN`. Neither takes a config file: `devices` and `probe` invent
nothing, they read what is plugged in. `rspike` is the one to run first — it
prints `[PASS]`/`[FAIL]` for the chip in the order that is known to work, and it
is the check this project uses before believing any change to the driver.

## What each crate actually needs to be useful

`rustmesh-meshtastic` and `rustmesh-meshcore` are pure codecs — no I/O, no
hardware, no async runtime — and they are the part most projects want. They
decode what a radio of *any* make received:

```rust
use rustmesh_meshtastic::{crypto, RadioHeader, HEADER_LEN};

/// `frame` is one LoRa payload: the 16-byte radio header, then the channel's
/// ciphertext. `psk` is the channel key: firmware's published `LongFast` key
/// for a public frame, the operator's own bytes for a private one.
pub fn open(frame: &[u8], psk: &[u8]) -> Option<(u32, Vec<u8>)> {
    let header = RadioHeader::decode(frame)?;
    // AES-CTR is symmetric, so this is also the decrypt; the key check is
    // `data_decode`, which fails on a frame this key did not open.
    let mut plain = crypto::encrypt_channel(psk, header.from, header.id, &frame[HEADER_LEN..]);
    crypto::data_decode(&mut plain)
}

let psk = crypto::default_psk(crypto::DEFAULT_PSK_INDEX).expect("index #1 is a key");
```

`rustmesh-airtime` answers the question a scheduler has to ask before it
transmits — how long this frame will hold the air — with no dependency on a
radio:

```rust
use rustmesh_airtime::{airtime_ms, AirtimeParams};

let ms = airtime_ms(
    59,
    &AirtimeParams {
        sf: 11,
        bw_khz: 250,
        cr: 5,
        preamble: 16,
        crc: true,
        ldro: false,
        explicit_header: true,
    },
);
assert!(ms > 1000.0, "SF11/250 kHz holds the air for over a second");
```

`rustmesh-radio` is what you need when you own the chip. `open_radio` is the
sequence proven on this bench, in the order that works, and its comments say
why each step is there. `rustmesh-sim` gives you the same trait with a fake
chip, which is how this project tests a two-radio fabric on a host with one
adapter.

## Hardware and compatibility

The drivers support **CH341 USB LoRa radios with SX1262-class modules** and
**SX1262 SPI hats**, including Raspberry Pi LoRa HATs through Linux `spidev` and
GPIO. A Raspberry Pi or other SBC can use either path; a Linux desktop or laptop
can use a CH341 USB adapter.

The **MeshToad V3** is the only board hardware-tested here — an SX1262 radio on
a CH341 USB bridge, USB id `1a86:5512`. In the **US**, LongFast is 906.875 MHz
and the MeshCore US preset is 910.525 MHz. The driver includes the board-specific
behaviour measured here: CS must toggle around every command, unaddressed register
reads work only with exact-length clocking, the sync word lives at register
`0x0740` and its writes are honoured, the RX gain register resets to a
power-saving value on every standby, and a transmit issued from RX mode is
silently ignored because the chip accepts `SetTx` only from standby.

The [MtnMesh MeshToad product page](https://mtnme.sh/devices/MeshToad/) is the
official maker’s page. In the **US**, the board is sold by
[Muzi Works](https://muzi.works/products/nullhop-meshtoad-v3).

Other **CH341 USB + SX1262** boards and compatible **SX1262 SPI hats** use the
same drivers, but have not been tested here. `rustmesh-spidev` is implemented and
selectable, but has not had a hardware bring-up on this bench. If your board does
not work, please [open an issue]({{LIBS_URL}}/-/issues/new) with the board and
chip, USB VID:PID or SPI pin/control-line map, and the `rspike` or `rmesh` output.

## Legal and regulatory responsibility

`rmesh` transmits — `mt-send`, `mc-send` and `mc-advert` put real frames on the
air — and what you may transmit is decided by the regulator of the country you
operate in: which frequencies, how much power, what duty cycle, and whether you
need a licence at all. **Following those rules is your responsibility, not this
project's.** The presets and examples here describe the **US** band plan;
nothing in these crates checks, caps or validates your settings against
anyone's rules, and a frame configured on a frequency your regulator does not
allow transmits exactly as configured.

The software is provided **"as is", without any warranty** (see the licences
below), and the authors and contributors accept **no liability** for any claim,
damage or other liability arising from its use or the hardware it drives. A
licence covers the code, never the air; nothing here is legal advice. To
exercise the stack with no RF at all, `rustmesh-sim` is a simulated chip
backend, and `rmesh mt-listen`/`mc-listen` only receive.

## Licence and provenance

Dual-licensed as MIT OR Apache-2.0 — see `LICENSE-MIT` and `LICENSE-APACHE`.

Two of these crates read GPL source while they were written: the Meshtastic
firmware, for channel hashing, the PSK derivation, preset tables and the
rebroadcast window, and the openhop Python library, for the CH341 byte sequence.
In both cases the code here is a Rust re-implementation, not a translation, and
every place where firmware behaviour is reproduced says so with a `fw:` citation
to the file and line. The CH341 transport's framing also matches a **meshtasticd**
SPI trace — GPL software — and is therefore stated as derived: see
`NOTICE.md`, which sits beside this README.

Because these crates are permissive, the GPL-cited *policy* (a relay's
eligibility rules, the firmware preset tables, MeshCore's link and route model)
does not live here: it lives in the GPL application, where it can stay honest
about where it came from. What is here is the airframe, the math and the
hardware facts.

## Contributing

See `CONTRIBUTING.md`. A claim that hardware was tested must be measured on this
bench; compatibility with other boards is described separately as untested.
