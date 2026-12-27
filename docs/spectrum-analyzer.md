# Spectrum analyzer

The **Scan → Spectrum** card is a live, RX-only swept-RSSI/CAD
instrument. It is not an IQ/FFT analyzer and it does not claim simultaneous
band coverage. Each record is a sequential sweep or an explicitly marked
partial snapshot with a daemon timestamp and sweep ID; completed records also
carry a cursor.

## Start and stop

Use the start button in the open tab on `/scan/spectrum` (the legacy `/spectrum`
URL redirects there): **Start RSSI sweep**,
**Start CAD sweep**, or **Start power histogram (experimental)**. Each starts a
one-run method override without changing the saved config. An empty
`POST /api/spectrum/start` uses the method already in `[spectrum]`; the CLI form
is:

```sh
rustrepeater spectrum path/to/config.toml --method rssi
# use cad, both, or spectral-scan for the other one-run methods
```

The analyzer owns one radio. Starting it cooperatively stops relaying, flushes
state and performs the MQTT goodbye before the same-PID exec; **Stop analyzer**
resumes the previous `run` or `monitor` mode. A `[[radios]]` fabric is refused.
The scan controls include a collapsed **About this scan** disclosure comparing
RSSI, CAD, and the experimental power histogram.
Sends and on-demand adverts are refused in analyzer mode, and a survey cannot be
started underneath it. A directly launched analyzer with no recorded previous
mode falls back to `monitor`, never to an unexpected relay run.

The default measurement methods are:

- **`rssi`** — median/min/max instantaneous RSSI per frequency, with valid and
  rejected sample counts. Missing readings are `null`, never `0 dBm`.
- **`cad`** — LoRa activity detections as booleans, kept separate from RSSI.
  Zero detections is not proof that a frequency is empty.
- **`both`** — one RSSI sweep followed by one CAD sweep.

A full sweep pauses normal relay reception. Retune, settling, filter bandwidth,
AGC and CH341/SPI overhead determine its real resolution and duration; the PLL
step is not spectrum resolution. The card and API say this explicitly.

## Configuration

See [`crates/rr-daemon/examples/config.spectrum.toml`](../crates/rr-daemon/examples/config.spectrum.toml)
for a complete template. The table is inert unless `spectrum` mode is selected:

```toml
[spectrum]
freqs = [902_000_000, 902_250_000]
band = []                 # frequencies-only; omit for the default 902–928 MHz band
step_khz = 250
bw_khz = 250              # 62 means the chip's 62.5 kHz setting
sf = 7
sync_word = 9396          # 0x24B4; physical CAD setting
samples = 4
dwell_ms = 100
settle_ms = 60
history = 128             # RSSI/CAD completed sweeps
experimental_history = 4096 # experimental center rows; multiple full cycles
method = "both"           # rssi | cad | both | spectral-scan
# experimental_samples = 2048
```

`band = [start_hz, end_hz]` is an inclusive custom band. `band = []` is the
explicit no-band spelling, useful when `freqs` is the whole plan. Frequencies
are sorted and deduplicated. History is bounded and process-local: a mode exec
starts a new ring rather than presenting old sweeps as new radio settings.
`experimental_history` defaults to 4096 center rows because an experimental
cycle emits one row per center; the smaller RSSI/CAD `history` is unchanged.
This keeps a selected center's waterfall from alternating as old rows are
evicted. Extremely large plans can still wrap the bounded ring, and the API
reports truncation rather than hiding it.

The current trace also has a `current` snapshot while a sweep is running. RSSI
and CAD publish it after each frequency with `partial: true` and
`expected_bins`; unmeasured frequencies stay absent rather than becoming zero.
Partial snapshots have `seq = 0` and do not enter the completed-sweep ring or
advance its cursor. The websocket sends them as `{"kind":"partial","event":…}`.
The waterfall uses a fixed 32-row viewport with **one row per sweep at a
center**. RSSI/CAD partial snapshots have a stable frequency axis and replace
the current sweep's row in place; a completed sweep replaces that partial row,
and later completed sweeps append at the bottom so older history moves upward.
Partial snapshots never enter the daemon's completed history or advance its
cursor. Experimental scans also have a selected-center time waterfall: its axis
is power bins 0–32, not frequency, and colour shows sample counts. A
**center-frequency activity map** puts every measured center on an MHz axis;
bar height is the latest attempt's nonzero power-bin count (0–33), with missing
attempts shown as hollow markers and valid zero results as solid baseline ticks.
The map is a slider: click or use
arrow keys to select a center. It shows center-level activity only, never a
claim that the 33 bins are frequencies. A bounded **center-activity table**
lists the most recent centers, their last successful sweep, nonzero/max counts,
and a **Use** action for choosing one. The initial center is the most recent
measured center once, then stays stable. Zero counts are baseline ticks; missing
values stay missing. The histogram, activity table and waterfall label bins 0,
8, 16, 24 and 32.

## HTTP and websocket

| Route | Purpose |
|---|---|
| `GET /api/spectrum?since=<cursor>&n=64` | plan, current partial snapshot, bounded completed-sweep page, cursor and truncation state |
| `GET /api/spectrum/events` | live completed sweeps and partial progress; subscribe before the backlog read |
| `POST /api/spectrum/start` | park the analyzer mode switch; optional `method` is a one-run `rssi`, `cad`, `both`, or `spectral-scan` override with no config write |
| `POST /api/spectrum/stop` | leave the analyzer and resume the previous mode |

Each view and websocket hello carries an `instance` process identifier. Clients
must reset their ring when it changes: sweep sequence numbers restart with a
new daemon process, even though the PID and executable stay the same. A cursor
page is oldest-first and its `cursor` is the last row returned; request the next
page with that cursor when the page is full. The websocket drains full pages
before live delivery, and with no `since` drains retained history from cursor
zero. `lag` and `truncated` messages ask for a cursor resync; they are not
permission to invent missing rows. A pending start/stop has a bounded wait and
reports a timeout rather than leaving the control disabled forever.

## Experimental patched spectral scan

`method = "spectral-scan"` is an explicit research opt-in, never the default.
The dashboard's **Power histogram (experimental)** tab selects a result view and
shows its **Start power histogram (experimental)** button. That button starts a
one-run override: the
daemon starts `spectrum --method spectral-scan` without changing the saved
config. To make the method permanent, set `method = "spectral-scan"` in
`[spectrum]` and restart the analyzer. A config with no `[spectrum]` table uses
the default `method = "rssi"`.

It uploads RadioLib/Semtech's volatile 386-word patch and returns **33 power-bin
counts**. Those values are not frequency bins, not an IQ/FFT spectrum and not
calibrated dBm. The center-activity table summarizes the latest attempt at each
center and its last successful result; it does not turn the 33 counts into a
frequency spectrum. The selected-center waterfall remains a separate time view.
The patch must be uploaded again after every power cycle; the
daemon also re-prepares it after a radio reconnect. The path has **not been
validated on real RF hardware** and can have undocumented side effects. Use a
known-good board, keep relaying off, and compare it with the proven RSSI sweep
and an independent reference before trusting it. The Semtech notice is retained
in `rustmesh-sx1262/src/patch_scan.rs`; see [`third-party-licenses.md`](third-party-licenses.md).

The research and WadaMesh comparison are in
[`reports/SX1262 Spectrum Analyzer.md`](../reports/SX1262%20Spectrum%20Analyzer.md).

## Release pin

This feature branch deliberately pins the library repository's
`feature/spectrum-analyzer` branch in `Cargo.toml` and in both Dockerfiles so the
daemon and the container's `rmesh` build the same experimental library code.
That is a development pin, not a release pin. After the library merge request
merges, move `Cargo.toml`, `Cargo.lock`, `tools/build-bins.sh` inputs and both
Dockerfiles to the merged ref or release tag together, then rerun CI before
cutting a release. No real-RF validation is claimed for either measurement path.
