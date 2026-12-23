# Changelog

The daemon and the dashboard. The version in `[workspace.package]` is this
repository's release version; the crates it builds on live in a separate
repository — [rustmesh](https://gitlab.com/corruptedstack/rustmesh) — and are
pinned here by one of that repository's tags.

Releases are cut by hand on GitLab under the operator's certification, and the
recipe is [`docs/publishing.md`](docs/publishing.md). A tag is immutable once
pushed: a mistake is a new release, never a moved tag — which is why **v0.2.0 is
withdrawn** rather than re-cut. Each version's full notes are in
[`docs/releases/`](docs/releases/).

## v0.3.0 — 2026-12-23

Supersedes the withdrawn v0.2.0; the differences are stated against v0.1.1.

- **Channel utilization per slot**, for both airframes, from this daemon's own
  measurements: `/api/noise`'s `usage` gains `tx_ms`, `channel_util_pct`,
  `tx_util_pct` and `lower_bound`, `/api/metrics` carries the same per
  slot-minute, and the dashboard labels them. Under a `dwell` plan the figure is
  a lower bound; under `cad` it is the probe fraction, not an airtime sum.
  `busy_pct` keeps its own meaning and is called *RX busy*.
- **MeshCore floods declare a 3-byte path hash** (`[mc_relay]
  path_hash_size`, 1..=3, default 3) — the change v0.2.0 was cut to carry.
  Originations declare it; relays keep the size their ingress frame declared.
  Written from **Config → Path size** (`POST /api/config/mc_path_size`) and from
  `rmesh mc-send` / `mc-advert --path-hash-size`.
- **Fixed:** the receive-mechanism switch (`cad` / `dwell`) warns before it
  writes instead of writing on one click, and the scan-plan note on **Slots** is
  gone.
- **Repository:** the generators are retired — GitLab is the golden source and
  both repositories are edited directly — and the GitLab URLs moved to the
  `corruptedstack` group. The GitHub mirrors and the image registry did not move.
- The library half ships as **rustmesh v0.3.0**, pinned by tag.

## v0.1.1 — 2026-12-22

- **CAD is the default receive mechanism** (`[relay] scan`), the shape the
  reference firmware has used from day one; `dwell` remains an explicit setting
  and a single-slot plan is unaffected by either.
- A **scan switch** on the dashboard, written through `POST /api/config/relay`.
- **Fixed:** a config write could lose its own confirmation when the parked
  reload won the race against the HTTP answer.

## v0.1.0 — 2026-12-21

The first release: the repeater daemon and the embedded dashboard, both airframes
on one radio, the scan scheduler, the web API and the container images.