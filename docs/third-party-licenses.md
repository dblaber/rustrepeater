# Third-party code, licences and what we did with each

This project's own code is **MIT OR Apache-2.0** (see [`LICENSE-MIT`](../LICENSE-MIT),
[`LICENSE-APACHE`](../LICENSE-APACHE)) — the same dual licence the Rust ecosystem
uses, so a downstream crate can pick either side.

This file is the third-party notice that dual licence requires you to read: nothing
below is *compiled into* rustrepeater unless the row says so, and everything that is
is permissive.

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
| [MeshCore](https://github.com/meshcore-dev/meshcore) (Scott Powell / rippleRadios) | **MIT** (its `license.txt`, © 2025 Scott Powell / rippleradios.com) | `75b04ef` (`references/meshcore`) | Frame layout, the AES-128-ECB group-channel rule, the advert timestamp rule, the flood-advert cadence. MIT is compatible with our dual licence. Its `lib/ed25519/license.txt` is **zlib** (Orson Peters, 2015), and we do not take it: `tools/mc-advert-oracle/build.sh` compiles *that checkout's* files at grade time, inside the gitignored `references/` tree, to ask whether MeshCore's own verifier accepts an advert our signer produced. Nothing of it enters this repo or a shipped binary. |
| **YayRF** (`yaymesh-firmware`, the yaymesh project's firmware) | **GPL-3.0-or-later** (its `Cargo.toml`) | `e359a11` (sibling checkout) | The CAD-probe scheduler and the LBT retry/force rule, re-implemented as `cad.rs` and `lbt_decide`. Ideas only. |
| yaymesh client + `meshmonitor_reference` | `meshmonitor_reference/LICENSE` is **BSD-3-Clause** (© 2025 meshmonitor contributors); that checkout's `protobufs/` is **GPL-3.0**. Note its `bridge/NOTICE`: the meshmonitor sidecar bundles `rns`/`lxmf` under the non-OSI Reticulum licence — nothing of ours comes from either, but it is a reason not to read that directory as plain BSD | `8e0c337` (sibling checkout) | The gateway-side decrypt/decode path our channel crypto was cross-validated against (AGENTS.md fact 12). No text shipped. |
| Ramble (yaymesh's companion client) | **CC0-1.0** (its `LICENSE`) | `5717a9a6` (sibling checkout) | The relay-byte ranking rule (`hops*32 − snr/8*32`), documented in `docs/ramble-relay-labeling-algorithm.md`. CC0 places no obligation at all. |
| [openhop_repeater](https://github.com/openhop-dev/openhop_repeater) (+ [`openhop-core`](https://pypi.org/project/openhop-core/) on PyPI) | MIT | `openhop-core==1.1.3` from PyPI, in the gitignored `references/ohvenv` | The byte-level SX1262 control sequences that `tools/openhop-lab/` drives the same board with, and the board's `radio-settings.json`. The venv is a gitignored build artifact. |

**The GPL rows are the reason this file exists.** Reading GPL source and writing an
independent implementation of the behaviour it describes does not make this project
derivative — and the rule we hold ourselves to anyway is that no GPL-licensed text,
constant table or generated header is ever copied into this tree. `grep`-ing for it
is a fair check before a release: every GPL project here is a gitignored path.

## Compiled into the binary

*Direct* dependencies only; the full graph is 140 crates, of which 118 are
MIT and/or Apache-2.0 dual, and the rest are listed here because their notices
travel with a distributed copy.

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
| `leaflet` | 1.9.4 | **BSD-3-Clause** — the map renderer on `/map` |
| `lucide-react` | 1.82.0 | **ISC** — the icon set |
| `react`, `react-dom` | 19.x | MIT |
| `vite`, `typescript`, `@vitejs/plugin-react` | — | MIT / Apache-2.0 — dev-only, nothing ships |

There is no component kit, no chart library and no font in the bundle. The dashboard's
own source (`ui/`) is ours and carries the same MIT OR Apache-2.0 as the rest, which
`ui/package.json` states so a reader of that directory does not have to infer it.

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
