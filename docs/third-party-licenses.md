# Third-party code, licences and what we did with each

This project is **GPL-3.0-or-later** — the full text is [`LICENSE`](../LICENSE)
(`SPDX: GPL-3.0-or-later`).

It was written by reading GPL-licensed source: Meshtastic firmware and YayRF are
GPL, and `docs/protocol-adherence.md` cites firmware line-by-line for the relay
rules, the rebroadcast windows and the cadences. Choosing GPL makes the project's
terms independent of where the boundary of a derivative work actually falls — the
question a permissive licence would have had to win in order to be valid — and it
lets any GPL project take this one without a licence question. Nothing is vendored,
so the choice costs nothing; it only removes an argument.

This file is the notice that comes with it: what each reference is licensed under,
what came out of it, what is *compiled into* the binary, and what redistributing
this program obliges you to do.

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
| [Meshtastic firmware](https://github.com/meshtastic/firmware) | **GPL-3.0** (its `LICENSE`; the checkout carries no “or later” notice) | `f584291` (`references/firmware`) | Protocol behaviour, cited line-by-line in `docs/protocol-adherence.md`: the relay eligibility set, the role-derived rebroadcast windows, the MQTT uplink gate, the default broadcast cadences. **No GPL text is in this repository**, and none is linked or generated against. |
| [Meshtastic docs](https://github.com/meshtastic/Meshtastic) | GPL-3.0 (the checkout's own `LICENSE`) | `8210e9d` (`references/Meshtastic`) | Read only; no text from it is shipped. |
| [MeshCore](https://github.com/meshcore-dev/meshcore) (Scott Powell / rippleRadios) | **MIT** (its `license.txt`, © 2025 Scott Powell / rippleradios.com) | `75b04ef` (`references/meshcore`) | Frame layout, the AES-128-ECB group-channel rule, the advert timestamp rule, the flood-advert cadence. MIT code may be combined with a GPL program, and nothing of it shipped here. Its `lib/ed25519/license.txt` is **zlib** (Orson Peters, 2015), and we do not take it: `tools/mc-advert-oracle/build.sh` compiles *that checkout's* files at grade time, inside the gitignored `references/` tree, to ask whether MeshCore's own verifier accepts an advert our signer produced. Nothing of it enters this repo or a shipped binary. |
| **YayRF** (`yaymesh-firmware`, the yaymesh project's firmware) | **GPL-3.0-or-later** (its `Cargo.toml`) | `e359a11` (sibling checkout) | The CAD-probe scheduler and the LBT retry/force rule, re-implemented as `cad.rs` and `lbt_decide`. Ideas only. |
| yaymesh client + `meshmonitor_reference` | `meshmonitor_reference/LICENSE` is **BSD-3-Clause** (© 2025 meshmonitor contributors); that checkout's `protobufs/` is **GPL-3.0**. Note its `bridge/NOTICE`: the meshmonitor sidecar bundles `rns`/`lxmf` under the non-OSI Reticulum licence — nothing of ours comes from either, but it is a reason not to read that directory as plain BSD | `8e0c337` (sibling checkout) | The gateway-side decrypt/decode path our channel crypto was cross-validated against (AGENTS.md fact 12). No text shipped. |
| Ramble (yaymesh's companion client) | **CC0-1.0** (its `LICENSE`) | `5717a9a6` (sibling checkout) | The relay-byte ranking rule (`hops*32 − snr/8*32`), documented in `docs/ramble-relay-labeling-algorithm.md`. CC0 places no obligation at all. |
| [openhop_repeater](https://github.com/openhop-dev/openhop_repeater) (+ [`openhop-core`](https://pypi.org/project/openhop-core/) on PyPI) | MIT | `openhop-core==1.1.3` from PyPI, in the gitignored `references/ohvenv` | The byte-level SX1262 control sequences that `tools/openhop-lab/` drives the same board with, and the board's `radio-settings.json`. The venv is a gitignored build artifact. |

**The GPL rows are why the project is GPL.** Reading a program's source and writing
your own implementation of the behaviour it describes is not copying it, and none of
these projects' text, constant tables or generated headers are in this tree — but an
MIT/Apache grant would have depended on that being true in every case, including the
preset tables transcribed from firmware. Under GPL it does not have to be true for
the licence to be one we were entitled to give.

The working rule is unchanged, and it is not a licence rule any more: read a
reference for behaviour, re-implement it, cite it where it lands. That is what makes
a constant auditable against the firmware line it came from, which is the thing that
has actually caught bugs here (AGENTS.md fact 30 was a sync-word default, found by
comparing two of our own paths).

## Compiled into the binary

*Direct* dependencies only. `Cargo.lock` resolves 152 external crates: 147 are MIT
or an MIT/Apache-2.0/BSD-style permissive mix, 4 carry a BSD notice that travels with
a distributed copy, and one is MPL-2.0 at file level. Every one of them is
GPL-compatible — which is the practical reason this is **GPL-3.0-or-later** and not
GPL-3.0-only: the graph contains Apache-2.0-licensed crates, and the `or-later` clause
keeps the grant open if a future dependency's terms need it.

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
own source (`ui/`) is ours and is GPL-3.0-or-later like the rest, which
`ui/package.json` states so a reader of that directory does not have to infer it.
Note that the bundle is a *work combined with* the daemon binary (it is embedded into
it by `crates/rr-daemon/build.rs`), so its BSD-2/ISC/MIT pieces are the parts whose
notices travel with a distributed copy.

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
  registry): keep this file and the copyright notices, include the GPL text, and
  license the whole to the recipient under GPL-3.0-or-later. You may charge for the
  copy and for support.
* **Distributing a binary** — the `cargo build --release` artifact, a `.deb`, a Docker
  image — additionally requires the **Corresponding Source** (GPL §6). For a project
  this shape, the cheapest compliant route is §6(d)'s equivalent for public repositories
  if the build is public: publish the exact commit and the containerfile and say where
  they are, in the image label or the release notes. `Dockerfile` and
  `docker-compose.yml` are in the tree for exactly that reason.
* **Modifying it and conveying the result** means the modified files carry the GPL too,
  and you must state what you changed and keep any notice of the change (GPL §5).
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

No part of this file is legal advice; it is the record of what we read and took, and
of what we believe the terms require.
