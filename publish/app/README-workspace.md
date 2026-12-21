## Workspace

This repository is the **application**: `crates/rr-daemon` — the `rustrepeater`
binary (`run` / `monitor` / `survey` / `tx-test`, the companion socket, the web API
and the embedded dashboard, the `[mqtt]` publisher) — plus the dashboard sources in
`ui/` and the docs, examples and container files around them. It is
GPL-3.0-or-later.

## Where this repository lives

[{{SELF_URL}}]({{SELF_URL}}) is the **primary** — the URL `Cargo.toml`'s
`repository` names and the one to file issues against.
[{{SELF_MIRROR}}]({{SELF_MIRROR}}) is a read-only mirror kept for CI and for
people who live on GitHub; a push to it is the primary's mirror job, never
a place to commit. The library half it builds on is [{{LIBS_URL}}]({{LIBS_URL}}),
pinned to `{{LIBS_TAG}}`.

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
| `rustmesh-spidev` | `LoraBus` backend on `/dev/spidevX.Y` + `/dev/gpiochipN` (SBC SPI hats) — hardware bring-up not yet verified here | MIT OR Apache-2.0 |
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
holds two packages with binaries. The install lines name the newest **release**;
this tree's own dependency pin (`{{LIBS_TAG}}`) equals it at a release and tracks
the floating `dev` tag between releases —

```sh
cargo install --git {{LIBS_URL}} --tag {{LIBS_RELEASE_TAG}} rustmesh-cli   --locked
cargo install --git {{LIBS_URL}} --tag {{LIBS_RELEASE_TAG}} rustmesh-spike --locked
rmesh devices
rspike
```

`rustmesh-cli` ships the `rmesh` binary and `rustmesh-spike` the `rspike` one; both
work with no daemon and no config file, and both are documented by the library
workspace's own README. The container image does the same thing through
`tools/build-bins.sh`, because its healthcheck runs `rmesh ctl`.
