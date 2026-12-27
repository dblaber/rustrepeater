# Changelog

The daemon and the dashboard. The version in `[workspace.package]` is this
repository's release version; the crates it builds on live in a separate
repository — [rustmesh](https://gitlab.com/corruptedstack/rustmesh) — and are
pinned here by one of that repository's tags.

Releases are cut by hand on GitLab under the operator's certification, and the
recipe is [`docs/publishing.md`](docs/publishing.md). A tag is immutable once
pushed: a mistake is a new release, never a moved tag. Each version's full notes
are in [`docs/releases/`](docs/releases/).

## v0.5.0 — 2026-12-27

The differences are stated against v0.4.0.

- **RX-only spectrum analysis** under **Scan → Spectrum**: sequential RSSI and
  CAD sweeps, partial progress, bounded completed-sweep history and live
  websocket updates. Starting the analyzer cooperatively stops relaying and
  resumes the previous mode when stopped; sends and on-demand adverts are
  refused while it owns the radio.
- **Per-mode controls and stable views**: the analyzer has method-specific
  controls, a stable waterfall and center-activity table, plus a center-frequency
  activity map. Scan status remains visible across views.
- **Experimental power histogram**: the patched spectral-scan method is an
  explicit research opt-in, never the default. Its 33 values are power-bin
  counts, not frequency bins or calibrated dBm; real-RF validation is still
  required.
- **RX LED pulse**: the MeshToad green LED pulses for received packets.
- **Library release**: rustmesh v0.5.0 adds the experimental SX1262
  spectral-scan command path and simulator contract. The daemon, both
  Dockerfiles and the tool install lines now pin that immutable tag.

## v0.4.0 — 2026-12-24

The differences are stated against v0.3.1.

- **Channel utilization follows Meshtastic firmware's arithmetic**
  (`AirTime::channelUtilizationPercent`): heard airtime plus this radio's TX
  airtime over the window, under either scan basis, reported **per slot** —
  the Overview's slot cards, the Metrics slots table and the noise panel
  share one explanation of the figure and its `≥` floor marker. The CAD
  probe fraction is no longer reported as channel use (it stays `busy_pct`);
  probe-only or unmeasured rows answer `null`, never a fabricated 0 %. The
  Overview's busiest-air card is gone — channel use is a per-slot figure.
- **Opt-in CoreScope (`meshcoretomqtt`) MeshCore publisher**:
  `[mqtt.meshcore.corescope]` reuses the MeshCore broker, credential, QoS and
  keepalive and publishes every hearing's complete frame as hex on
  `meshcore/<REGION>/<OBSERVER_ID>/packet`, plus a non-retained 60 s
  `status`; the existing `rustrepeater/meshcore/*` feed is untouched.
  Configured from the MeshCore section on /config;
  `examples/config.corescope.toml` is the template. Off by default.
- **The phone install prompt is captured**: `beforeinstallprompt` was wired
  when the More sheet's install card mounted, so the one-shot event fired
  while the sheet was closed and was missed; it is now wired at module load,
  and the no-prompt fallback names the platform's own install route.
- **Session bar**: the sidebar's session rows (live, Theme, Install, Logout,
  build chip) moved to a sticky bar above every page; the rail keeps brand,
  nav, run card and metrics, and the layout fits 1280×720 without shrinking
  a control.
- **No library release.** No `rustmesh-*` crate changed since v0.3.0, so the
  daemon keeps pinning `tag = "v0.3.0"` and the tool install lines keep
  naming it.

## v0.3.1 — 2026-12-23

The differences are stated against v0.3.0.

- **Quick start: one command to a running repeater.** `bootstrap.sh` (the
  `curl | bash` one-liner) clones or updates `~/rustrepeater` and hands off to
  `scripts/quickstart.sh`, which detects Docker-vs-native and
  USB / SPI / simulated radio, seeds a config, generates the admin password
  and starts the dashboard in monitor mode — receive-only until you flip the
  mode. An arrow-key setup menu on a terminal, flags (`--method`, `--radio`,
  `--spi-slot`, `--bind`, `--dry-run`) for scripts, and the sign-in printed
  last. README carries the same walk-through and the radio-law caveat.
- **No library release.** No `rustmesh-*` crate changed since v0.3.0, so the
  daemon keeps pinning `tag = "v0.3.0"` and the tool install lines keep naming
  it.

## v0.3.0 — 2026-12-23

The differences are stated against v0.1.1.

- **Channel utilization per slot**, for both airframes, from this daemon's own
  measurements: `/api/noise`'s `usage` gains `tx_ms`, `channel_util_pct`,
  `tx_util_pct` and `lower_bound`, `/api/metrics` carries the same per
  slot-minute, and the dashboard labels them. Under a `dwell` plan the figure is
  a lower bound; under `cad` it is the probe fraction, not an airtime sum.
  `busy_pct` keeps its own meaning and is called *RX busy*.
- **MeshCore floods declare a 3-byte path hash** (`[mc_relay]
  path_hash_size`, 1..=3, default 3).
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