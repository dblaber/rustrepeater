# Licences, per crate, and what we read to write this

## The short version

| Part | Licence | Text |
| --- | --- | --- |
| `crates/rr-daemon` (the repeater: scan loop, scheduler, Web API, MQTT publisher) | **GPL-3.0-or-later** | [`LICENSE`](../LICENSE) |
| `ui/` (the dashboard, embedded into the daemon binary) | **GPL-3.0-or-later** | same |
| `crates/rustmesh-ch341`, `rustmesh-sx1262`, `rustmesh-spidev`, `rustmesh-radio`, `rustmesh-sim`, `rustmesh-airtime`, `rustmesh-meshtastic`, `rustmesh-meshcore`, `rustmesh-cli` (the `rmesh` binary), `rustmesh-spike` (the `rspike` binary) | **MIT OR Apache-2.0** | [`LICENSE-MIT`](../LICENSE-MIT), [`LICENSE-APACHE`](../LICENSE-APACHE) |
| `docs/`, `examples/`, `container/`, `tools/` | GPL-3.0-or-later with the daemon | [`LICENSE`](../LICENSE) |

Each crate declares its own `license` in its own `Cargo.toml`; the workspace default
is GPL, so a new crate starts copyleft and has to say otherwise on purpose.

**This checkout publishes as two trees**, because the split above is a legal
boundary and a single workspace containing both halves would ship a permissive
crate next to a GPL one with nothing between them. `tools/make-libs-tree.py`
produces the library workspace — every permissive crate, `LICENSE-MIT`,
`LICENSE-APACHE`, a `NOTICE.md` that records what each layer was read against, and
its own CI — and `tools/make-app-tree.py` produces the application tree, where
those crates are git dependencies of one tag. Both generators read this tree, so
the two published copies of a codec cannot disagree; neither generated tree is
edited by hand. The library repository's `NOTICE.md` is the permissive half's
provenance record; this file is the whole project's.

**The binary is GPL.** `cargo build --release -p rr-daemon` links the permissive
crates and embeds `ui/dist` (`crates/rr-daemon/build.rs`), and the result is conveyed
as one work under GPL-3.0-or-later — that is also what the image's
`org.opencontainers.image.licenses` label says. Splitting the licences changes what you
may do with `rustmesh-radio` or `rustmesh-meshtastic` **on their own**; it does not make the
repeater permissive, and a permissive crate may not be made to depend on a GPL one,
which is why the dependency direction here is
`rr-daemon → protocols → radio → chip` and never the reverse.

Why the split falls where it does, in one line each:

* **The chip and radio layer is permissive** because its sources are the Semtech
  SX1262 datasheet, MIT-licensed openhop and RadioLib, MIT-licensed MeshCore, and this
  bench's own USB traces. It is also the layer with reuse value: someone building a
  different LoRa daemon wants `rustmesh-radio` and `rustmesh-sx1262`, not our scheduler.
  Say the traces plainly: `rustmesh-ch341`'s framing was settled by capturing **meshtasticd's**
  SPI traffic on the same CH341 board (the `--inlen` and `--rxdiff` probes in `rspike`
  read and replay that capture format) after guessing wrong about it cost days.
  meshtasticd is GPL. What those
  traces show is the byte sequence the *chip and bridge* require — clock `out + read + 1`
  IN bytes, toggle CS around every stream packet — which is a hardware interface, and
  nobody's expression survives stating it. If you want a permissive driver with no such
  contact at all, write it from the datasheet; that is what `rustmesh-spidev` is, and it is
  untested on hardware for the reason that makes this hard to get wrong: nobody has
  hooked a hat up yet.
* **The two protocol codecs are permissive**, with their provenance stated below
  rather than glossed.
* **The daemon and dashboard are GPL** because that is where behaviour read out of
  GPL firmware lives: the relay eligibility set, the role-derived rebroadcast windows,
  the flood-path stamp rule, the MQTT uplink gate, the CAD/LBT scheduler ported from
  YayRF, the seen-cache and TX-queue policy.

Three things were **moved into the daemon** to make that line real rather than
cosmetic, each one used by nothing else in the tree:

| Moved | From | Why |
| --- | --- | --- |
| `queue.rs`, `dedup.rs` | `rr-core` (deleted) | the relay-queue and `PacketHistory` policies, cited to `FloodingRouter.cpp` / `NextHopRouter.cpp` |
| `mc_links.rs`, `mc_routes.rs` | `rustmesh-meshcore` | the only two modules in the tree whose headers say *"ported from"* — they came from GPL-licensed YayRF |
| `mt_presets.rs` | `rustmesh-meshtastic` | firmware's `RDEF` modem-preset compilation: a transcribed table of numbers chosen by a project, not an interface fact |

`rr-core` is gone; `airtime.rs` became `rustmesh-airtime`, because LoRa time-on-air math is
a datasheet formula plus a bandwidth table and every crate in the tree repeats it.

## How to read the `fw:` and `yayrf:` comments

Roughly 150 comments in this tree cite a GPL project by file and line —
`fw:src/mesh/NextHopRouter.cpp:266`, `yayrf's measured choice`,
`references/firmware/src/mesh/Channels.cpp:44-62`. **They are kept in the permissive
crates too, on purpose.** They record where a behaviour is documented so a constant can
be audited against the line it came from — that practice is what actually caught the
bugs here (AGENTS.md fact 30 was a sync-word default found by comparing two of our own
paths) — and deleting them to make a licence look cleaner would destroy the only
provenance record this project has.

So, read them for what they are:

* They point at **behaviour**, not at code we took. Not one line of C++, not one
  comment, not one constant table from a GPL project is in this tree. Check it
  yourself: the firmware and YayRF checkouts live in the gitignored `references/`
  directory and nothing in the build reads them.
* Where a GPL project is the source of a **number we had to match exactly to
  interoperate** — the `PortNum` enum and the protobuf field numbers in
  `rustmesh-meshtastic/src/ports.rs`, transcribed from firmware's generated `mesh.pb.h` and
  `portnums.pb.h` — the comment says so, and the claim is that a protocol's wire
  interface is not the kind of expression GPL protects. That is the argument the
  permissive half of this tree rests on. It is stated here rather than implied by a
  licence field.
* Where a fact has a non-GPL primary source, that source is cited too: the 255-byte
  frame limit is the SX126x payload-length field and MeshCore's MIT
  `MAX_TRANS_UNIT`; the 62.5 kHz bandwidth code is verified on air (fact 16); the CAD
  cadence numbers in `rustmesh-sim` were measured on this bench (fact 35).
* The one place a comment claims **derivation** rather than citation — "ported from" —
  is the pair of YayRF modules, and they are in the GPL crate.

If you need a permissive guarantee stronger than that argument, use the chip and radio
layer (`rustmesh-ch341`, `rustmesh-sx1262`, `rustmesh-spidev`, `rustmesh-radio`, `rustmesh-airtime`), take the
`Apache-2.0` side for its patent grant, and stay away from `rustmesh-meshtastic` — its
README-level caveat is in its own `Cargo.toml`.

## Projects this project read, and what it took

None of these is vendored. Three are cloned into the gitignored `references/`
directory by [`scripts/get-references.sh`](../scripts/get-references.sh) at the
pinned commits in the table below; the rest are checkouts sitting **beside** this
repository, at the commits they held when this work was done (their upstreams are
private or unpublished, so name the project, not a URL, in a PR). "Ideas only"
means the gate AGENTS.md states: read their source to learn a constant, a sequence
or a decision rule, then write your own.

| Project | Licence | Commit read | What came out of it |
| --- | --- | --- | --- |
| [Meshtastic firmware](https://github.com/meshtastic/firmware) | **GPL-3.0** (its `LICENSE`; the checkout carries no "or later" notice) | `f584291` (`references/firmware`) | Protocol behaviour, cited line-by-line in `docs/protocol-adherence.md`: the relay eligibility set, the role-derived rebroadcast windows, the MQTT uplink gate, the default broadcast cadences — all in the GPL crate. Plus the protocol numbers in `rustmesh-meshtastic/src/ports.rs` (see above). **No GPL text is in this repository**, and none is linked or generated against. |
| [Meshtastic docs](https://github.com/meshtastic/Meshtastic) | GPL-3.0 (the checkout's own `LICENSE`) | `8210e9d` (`references/Meshtastic`) | Read only; no text from it is shipped. |
| [MeshCore](https://github.com/meshcore-dev/meshcore) (Scott Powell / rippleRadios) | **MIT** (its `license.txt`, © 2025 Scott Powell / rippleradios.com) | `75b04ef` (`references/meshcore`) | Frame layout, the AES-128-ECB group-channel rule, the advert timestamp rule, the flood-advert cadence, the 255-byte transit unit — in `rustmesh-meshcore`, which is why that crate can be permissive. MIT code may be combined with a GPL program *and* with a permissive one. Its `lib/ed25519/license.txt` is **zlib** (Orson Peters, 2015), and we do not take it: `tools/mc-advert-oracle/build.sh` compiles *that checkout's* files at grade time, inside the gitignored `references/` tree, to ask whether MeshCore's own verifier accepts an advert our signer produced. Nothing of it enters this repo or a shipped binary. |
| **YayRF** (`yaymesh-firmware`, the yaymesh project's firmware) | **GPL-3.0-or-later** (its `Cargo.toml`) | `e359a11` (sibling checkout) | The CAD-probe scheduler and the LBT retry/force rule (`cad.rs`, `lbt_decide`) and the two overhear link/route modules — **all in the GPL crate**. Ideas only elsewhere: `rustmesh-sim` models CAD the way this bench measured it. |
| yaymesh client + `meshmonitor_reference` | `meshmonitor_reference/LICENSE` is **BSD-3-Clause** (© 2025 meshmonitor contributors); that checkout's `protobufs/` is **GPL-3.0**. Note its `bridge/NOTICE`: the meshmonitor sidecar bundles `rns`/`lxmf` under the non-OSI Reticulum licence — nothing of ours comes from either, but it is a reason not to read that directory as plain BSD | `8e0c337` (sibling checkout) | The gateway-side decrypt/decode path our channel crypto was cross-validated against (AGENTS.md fact 12). No text shipped. |
| Ramble (yaymesh's companion client) | **CC0-1.0** (its `LICENSE`) | `5717a9a6` (sibling checkout) | The relay-byte ranking rule (`hops*32 − snr/8*32`), documented in `docs/ramble-relay-labeling-algorithm.md`. CC0 places no obligation at all. |
| [openhop_repeater](https://github.com/openhop-dev/openhop_repeater) (+ [`openhop-core`](https://pypi.org/project/openhop-core/) on PyPI) | MIT | `openhop-core==1.1.3` from PyPI, in the gitignored `references/ohvenv` | The byte-level SX1262 control sequences that `tools/openhop-lab/` drives the same board with, and the board's `radio-settings.json`. The venv is a gitignored build artifact. |
| [RadioLib](https://github.com/stag57/RadioLib) (via MeshCore's `src/helpers/radiolib`) and its SX126x spectral-scan example | MIT | the copy inside `references/meshcore`, plus the upstream spectral-scan example | The SX1262 opcode/register constants and the experimental FSK/scan command shape in `rustmesh-sx1262/src/ops.rs` and `spectrum.rs`. The 386-word volatile patch originates in Lora-net `sx1302_hal` under the Semtech BSD-3-Clause notice retained in `patch_scan.rs`; it is not calibrated IQ/FFT data and has not been hardware-validated. |

The working rule never changed, and it is not a licence rule: read a reference for
behaviour, re-implement it, cite it where it lands.

## Compiled into the binary

*Direct* dependencies only. `Cargo.lock` resolves 152 external crates: 147 are MIT
or an MIT/Apache-2.0/BSD-style permissive mix, 4 carry a BSD notice that travels with
a distributed copy, and one is MPL-2.0 at file level. Every one of them is
GPL-compatible — which is the practical reason the daemon is **GPL-3.0-or-later** and
not GPL-3.0-only: the graph contains Apache-2.0-licensed crates, and the `or-later`
clause keeps the grant open if a future dependency's terms need it.

| Crate | Version | Licence | Direct |
| --- | --- | --- | --- |
| `curve25519-dalek` | 4.1.3 | **BSD-3-Clause** | yes — the X25519/XEdDSA side of a Meshtastic identity |
| `ed25519-dalek` | 2.2.0 | **BSD-3-Clause** | yes — MeshCore adverts, Meshtastic nodeinfo |
| `subtle` | 2.6.1 | **BSD-3-Clause** | no (dalek's constant-time primitives) |
| `matchit` | 0.8.4 | **MIT AND BSD-3-Clause** | no (axum's router) |
| `option-ext` | 0.2.0 | **MPL-2.0** | no (transitive; file-level copyleft, unmodified) |
| `zerocopy` | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT | no |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | no |
| `ryu`, `same-file`, `memchr` | — | Apache-2.0 OR BSL-1.0 / Unlicense OR MIT | no |
| `axum`, `tokio`, `rusb`, `rust-embed`, `similar`, `rust-embed`, the RustCrypto family (`aes`, `ctr`, `cipher`, `sha2`, `hmac`, `blake2`, `ccm`), `serde*`, `toml`, `base64`, `thiserror`, `tracing` | — | MIT or MIT OR Apache-2.0 | most are direct |

BSD-3-Clause and ISC notices are reproduced by the crates themselves
(`~/.cargo/registry/.../<crate>-<version>/LICENSE`); a redistribution of
rustrepeater that ships binaries should ship those texts alongside this file.

The dashboard's own dependencies, all built into `ui/dist` and embedded in the
daemon binary by `crates/rr-daemon/build.rs`:

| Package | Version | Licence |
| --- | --- | --- |
| `leaflet` | 1.9.4 | **BSD-2-Clause** (its `LICENSE`) — the map renderer on `/map` |
| `lucide-react` | 1.82.0 | **ISC** — the icon set |
| `react`, `react-dom` | 19.x | MIT |
| `vite`, `typescript`, `@vitejs/plugin-react` | — | Apache-2.0 / MIT — dev-only, nothing ships |
| `lightningcss` (+ its platform binaries) | — | MPL-2.0 — dev-only, a build step of `vite build`; nothing of it is in the bundle |

There is no component kit, no chart library and no font in the bundle. The dashboard's
own source (`ui/`) is GPL-3.0-or-later, which `ui/package.json` states so a reader of
that directory does not have to infer it. Note that the bundle is a *work combined
with* the daemon binary (it is embedded into it by `crates/rr-daemon/build.rs`), so its
BSD-2/ISC/MIT pieces are the parts whose notices travel with a distributed copy.

## Third-party services and assets

* **OpenStreetMap raster tiles** — `/map` fetches `https://tile.openstreetmap.org`.
  That is the only network request the dashboard makes to anything that is not this
  daemon, which is why the CSP names that host in `img-src` and
  [`docs/osm-tile-usage.md`](osm-tile-usage.md) records the measurement and the
  attribution. The tiles are © OpenStreetMap contributors under ODbL, and using them
  is bound by the [OSM tile usage policy](https://operations.osmfoundation.org/policies/tiles/).
* **`docs/meshtoad/`** — the MeshToad V3 board's schematic (PDF plus text extracts),
  captured 2026-11-21 because the pin map in `AGENTS.md` is unreadable without it.
  **No licence text came with these files.** They are hardware documentation, not
  source, and nothing in the build reads them. If the MeshToad project's terms do not
  allow redistributing them, delete the directory — no code or test refers to it.

## What redistributing this program obliges you to do

GPL is a conditional grant, so these are the conditions, in the order they usually
come up. This is a summary for a distributor, not the licence text: [`LICENSE`](../LICENSE)
is the licence.

* **Conveying a copy** (a fork, a mirror, a release tarball, a container image on a
  registry): keep this file and the copyright notices, include the GPL text and both
  permissive texts, and license the whole to the recipient under GPL-3.0-or-later. You
  may charge for the copy and for support.
* **Distributing a binary** — the `cargo build --release` artifact, a `.deb`, a Docker
  image — additionally requires the **Corresponding Source** (GPL §6). For a project
  this shape, the cheapest compliant route is §6(d)'s equivalent for public repositories
  if the build is public: publish the exact commit and the containerfile and say where
  they are, in the image label or the release notes. `Dockerfile` and
  `docker-compose.yml` are in the tree for exactly that reason.
* **Modifying it and conveying the result** means the modified files carry the GPL too
  where the crate is GPL, and you must state what you changed and keep any notice of
  the change (GPL §5).
* **Using one permissive crate on its own** (`rustmesh-radio`, `rustmesh-sx1262`, `rustmesh-ch341`,
  `rustmesh-meshtastic`, …): MIT OR Apache-2.0, your choice. Pick Apache-2.0 if you want the
  explicit patent grant; keep the MIT text and the copyright line if you pick MIT. The
  moment you link it into something that also contains the GPL crates, the combined
  work goes out under GPL.
* **Third-party notices to reproduce:** the BSD-3-Clause crates (`curve25519-dalek`,
  `ed25519-dalek`, `subtle`, `matchit`), the BSD-2 (`leaflet`, `zerocopy` if you use
  that option), the ISC packages (`lucide-react`, `picocolors`) and the MPL-2.0 file
  (`option-ext`, unmodified — the MPL's terms apply to that file, not to your build).
  The crates ship their own licence texts in `~/.cargo/registry/src/*/<crate>/LICENSE`
  (`cargo install cargo-license` or `cargo about` will generate one file for a release).
* **The two things that are not ours to license:** the OpenStreetMap tiles `/map`
  renders (ODbL plus their tile-usage policy — attributed on the page, fetched by the
  browser, not distributed by us), and `docs/meshtoad/`, which came with no licence
  text and may simply be deleted (nothing refers to it).

## The one thing the author keeps

Every commit in this project's history is by one author, so that author may release
any version of it under other terms — including a proprietary one — at any time. The
GPL governs what recipients may do with a copy, not what the author may do with their
own code. That stops being true the moment someone else's GPL patch lands; a
contribution is GPL forever. `CONTRIBUTING.md` says so where a contributor will read it.

No part of this file is legal advice; it is the record of what we read and took, and
of what we believe the terms require.
