# `GET /api/noise` — the channel-condition surface, for the UI agent

Backend landed 2026-11-29. This is the contract as **shipped**, with the JSON
captured from the daemon's own serializer, plus what each field is allowed to
mean and what it is not.

**Status (same day): the UI half landed too** — `NoisePanel.tsx` on `/metrics`,
reading this route and printing each block's own `caveats` rather than a summary
of them, and the metrics charts plot the `condition` block's floor, usage and gap
series beside the traffic ones. `GET /api/neighbours/node/<node>` was not needed
here and was not built. What the operator sees on air is in `docs/TODO.md` §3:
floors of −83 dBm on the Meshtastic slot and −93 on the MeshCore slot, the latter
from 40 idle reads in a window with zero frames on it.

The operator asked for three numbers and none of them is packet RSSI:

> *"Noise floor, not the rssi/snr of a packet — but the background noise floor
> that the radio sees, and the interval between received packets (I think), and
> maybe the channel usage."*

`/api/status`'s `signal` block already answers "how loud were the frames that
arrived". This answers "how loud is the air", "how often does anything arrive",
and "what share of the time is it occupied". They are different questions and
they stay in different places.

---

## 1. The route

```
GET /api/noise[?window_s=300]
```

* One new route in `web::ROUTES`; the OpenAPI document carries it (a test
  asserts the document's path/method set equals `ROUTES`, so it cannot drift).
* The same one credential as every other `/api/*` route — the admin password as
  HTTP Basic, and none required if the listener holds no secret.
* **It never touches the radio.** The scan loop owns the chip; this handler reads
  the rings the loop fills, exactly like `/api/snoop` and `/api/metrics`. There
  is deliberately no "go and measure now" endpoint: that would be the HTTP
  thread doing radio work, and it would lengthen the dwell it is measuring.

`window_s` is clamped to `1..=900` and the answer's own `window_s` says what was
used. A request for an hour is answered with a quarter of one, not with an error
and not with a fiction. Default 300.

## 2. The document, verbatim

Captured with `curl 'localhost:8098/api/noise?window_s=120'` from a live
`backend = "sim"` run (`[radio.sim]` is lab-only and emits no RF): two simulated
boards on one air, one transmitting `ctl send` frames so the other has real
hearings to report. A `[[radios]]` fabric answers one plan per radio, which is
why this document has one slot row; a single-radio run with two slots answers the
same shape twice. Field order, key sorting and `null` handling are the
serializer's — nothing here is hand-written.

```json
{
  "data": {
    "now": 1795979551,
    "scan_mode": "dwell",
    "slots": [
      {
        "cadence": {
          "caveats": [
            "Frame gaps are measured only while this slot is receiving: time between packets this slot heard, not packets on the air",
            "this plan switches between slots: the slot listened 26% of the 120s window, so the median is an upper bound"
          ],
          "frames": 6,
          "gap_hist": [
            {
              "bucket": "<1 s",
              "n": 0
            },
            {
              "bucket": "1-2 s",
              "n": 0
            },
            {
              "bucket": "2-5 s",
              "n": 5
            },
            {
              "bucket": "5-10 s",
              "n": 0
            },
            {
              "bucket": "10-30 s",
              "n": 0
            },
            {
              "bucket": "30-60 s",
              "n": 0
            },
            {
              "bucket": ">1 min",
              "n": 0
            }
          ],
          "last_gap_ms": 4025,
          "max_gap_ms": 4025,
          "mean_gap_ms": 4004,
          "median_gap_ms": 4004
        },
        "freq_hz": 906875000,
        "noise": {
          "caveats": [
            "floor_dbm is the median of 32 GetRssiInst reads taken while this slot sat in RX with no frame pending (one per second at most); now_dbm is the most recent of them",
            "thermal_floor_dbm is arithmetic, not a measurement: -174 dBm/Hz + 10*log10(bw_hz) for this slot's bandwidth. It excludes the receiver's own noise figure, so margin_db (floor - thermal) is an upper bound on how much of the floor is this radio and its environment; no noise figure is published, because none is measured"
          ],
          "floor_dbm": -95,
          "hist": [
            {
              "dbm": -124,
              "n": 0
            },
            {
              "dbm": -120,
              "n": 0
            },
            {
              "dbm": -116,
              "n": 0
            },
            {
              "dbm": -112,
              "n": 0
            },
            {
              "dbm": -108,
              "n": 0
            },
            {
              "dbm": -104,
              "n": 0
            },
            {
              "dbm": -100,
              "n": 5
            },
            {
              "dbm": -96,
              "n": 27
            },
            {
              "dbm": -92,
              "n": 0
            },
            {
              "dbm": -88,
              "n": 0
            },
            {
              "dbm": -84,
              "n": 0
            },
            {
              "dbm": -80,
              "n": 0
            },
            {
              "dbm": -76,
              "n": 0
            },
            {
              "dbm": -72,
              "n": 0
            },
            {
              "dbm": -68,
              "n": 0
            },
            {
              "dbm": -64,
              "n": 0
            }
          ],
          "last_sample_epoch": 1795979551,
          "margin_db": 22.0,
          "max_dbm": -93,
          "min_dbm": -97,
          "now_dbm": -96,
          "samples": 32,
          "source": "rssi_inst",
          "thermal_floor_dbm": -117.0
        },
        "protocol": "meshtastic",
        "slot": "sim-down",
        "usage": {
          "basis": "heard_frames",
          "busy_pct": 0.56,
          "caveats": [
            "a dwell scan hears a fraction of the air: busy_pct is a LOWER BOUND, because a frame that starts while this slot is not the one being dwelt on is never counted",
            "basis is Sum heard-frame airtime / 32080 ms the slot was armed in RX during the 120s window, not / the window itself"
          ],
          "listened_ms": 32080,
          "occupied_ms": 180
        }
      }
    ],
    "window_s": 120
  },
  "ok": true
}
```

The three shapes a `noise` block takes, from the same run and from the tests
that pin them:

| `source` | when | `floor_dbm` is | `now_dbm` |
| --- | --- | --- | --- |
| `rssi_inst` | at least one plausible `GetRssiInst` read in the window | median of those reads | present: the most recent read |
| `heard_frames` | no plausible read, but frames arrived | 10th percentile of heard-frame RSSI — an **upper bound** on the floor | **absent** |
| `unavailable` | neither | **absent** | **absent** |

`usage.basis` is `heard_frames` under `scan_mode: "dwell"` and `cad` under
`scan_mode: "cad"` (with a fallback to `heard_frames` if a CAD plan has counted
no probe in the window — said in the caveats, not hidden).

## 3. The rule the shape is built around

**A value the daemon did not measure is absent, never 0.**

`floor_dbm: 0` is not "no data" — it is a number a chart draws and an operator
believes, and 0 dBm is exactly what an unimplemented opcode answers after the
`[11 00 00]` spacer, and what a chip outside RX answers. So:

* `now_dbm`, `floor_dbm`, `min_dbm`, `max_dbm`, `last_sample_epoch`,
  `margin_db`, `busy_pct`, `cad_probes`, `cad_busy` are all
  `skip_serializing_if = "Option::is_none"`.
* `hist` and `gap_hist` always carry **every** bucket, zeros included — a chart
  needs its x-axis, and an empty histogram is a real answer about a quiet air.
* `samples: 0` beside `source: "unavailable"` is the pair to check.

Three honesty tests pin this and are worth reading before rendering anything:

* `an_implausible_read_is_counted_and_never_becomes_a_sample` — ten reads that
  answer 0 dBm produce `source: "unavailable"`, `samples: 0`, and a caveat that
  reports `10/10 … rejected as implausible`.
* `a_window_the_chip_was_not_in_rx_is_not_reported_as_a_bad_read` — a declined
  window is a third state, not a rejected read, and the prose must not merge them.
* `a_frame_with_no_signal_level_adds_no_rssi_to_anything` — a hearing whose
  `GetPacketStatus` read failed contributes a frame count and **no level**
  (§1.3-16: that read does fail on this bridge).

## 4. `noise` — the background floor

```jsonc
"noise": {
  "source": "rssi_inst",          // rssi_inst | heard_frames | unavailable
  "now_dbm": -95,                 // rssi_inst only
  "floor_dbm": -95,               // median (rssi_inst) or p10 (heard_frames)
  "min_dbm": -98,
  "max_dbm": -92,
  "samples": 41,                  // how many readings are behind those numbers
  "last_sample_epoch": 1764_000_000,
  "hist": [ { "dbm": -124, "n": 0 }, … 16 buckets … ],
  "thermal_floor_dbm": -120.0,    // arithmetic, not a measurement
  "margin_db": 25.0,              // floor_dbm - thermal_floor_dbm
  "caveats": [ … ]
}
```

**Where it comes from.** `GetRssiInst` (`0x15`, read 1), meshtasticd-framed like
every other unaddressed Get* on this bridge (§1.3-16: `[11 00 00]` spacer, then
exactly `out+read+1` IN bytes). `RssiInst` is `-dBm × 2`, the same encoding as
`RssiPkt`.

**How often, and where.** Once per second per slot, in the scan loop's
**no-frame-event** branch (`crates/rr-daemon/src/engine.rs`, `NOISE_PROBE`).
Four gates, each of which is a fact rather than a preference:

1. the GetIRQ poll returned **no** `RX_DONE | CRC_ERROR | HEADER_ERROR` — a read
   taken while a frame is landing reports *that frame*, not the idle air. This is
   also fact 37's constraint (`RX_MODE_PROBE`): nothing on that path may delay a
   buffer read.
2. the loop believes the slot is RX-armed;
3. **`GetStatus` says the chip is in RX** (mode bits `0x50`). The RX window is a
   *chip-side* timer (`[relay] rx_timeout_s`), so the chip can stop hearing in the
   middle of a dwell and `RssiInst` then holds whatever the last reception left in
   it. Fact 32's rule: a mode is something you read, not something you remember.
   A status read that fails proves nothing, so that one case falls back to the
   loop's belief, exactly as the dropout probe does.
4. one second since the last read — every read on this bridge is a busy-wait, so
   a faster rate buys nothing and lengthens the dwell it is measuring.

A read that fails, or that lands outside `-125..=-20` dBm, is **counted and
discarded**; that count is what lets `source: "unavailable"` state *why* in words
instead of being an empty chart. A window the chip declined is counted
**separately** and is not a read at all, which is what keeps two different
sentences apart: *"N of M reads were rejected"* is evidence about whether this
clone implements `0x15`; *"K times the chip was not in RX"* is a statement about
our own timing. Both appear in `caveats` when both are true.

**`thermal_floor_dbm` is arithmetic.** `-174 dBm/Hz + 10·log10(bw_hz)` for the
slot's own bandwidth, published to a tenth: −120.0 dBm at 250 kHz, −117.0 dBm at
500 kHz, −114.0 dBm at 62 kHz (the file rounds `bw_khz` to an integer, so a
62.5 kHz slot carries `62` and its real bandwidth is in the preset's `note`). It
**excludes the receiver's noise figure**, and no noise figure is published
anywhere in this API because nothing here measures one.
`margin_db = floor_dbm − thermal_floor_dbm` is therefore an *upper bound* on how
much of the floor is this radio and its environment — the two cannot be separated
with the instruments in this project. Say that if the page shows the number at
all; the caveat string says it already. Both numbers are rounded at the source so
the subtraction a reader checks with a calculator comes out exact.

**`hist` is the same grid as `signal.rssi_hist`** — 16 buckets, 4 dB wide,
starting at −124 dBm (`HIST_DB` / `HIST_FLOOR_DBM` / `HIST_BUCKETS`). That is
deliberate: a page can put the floor and the per-frame levels on one axis
without inventing a second scale. Do not rescale one of them.

## 5. `cadence` — the interval between frames

```jsonc
"cadence": {
  "frames": 37,                   // every hearing the PHY reported, CRC fails included
  "last_gap_ms": 8_412,
  "median_gap_ms": 8_003,
  "mean_gap_ms": 9_771,
  "max_gap_ms": 61_220,
  "gap_hist": [ { "bucket": "<1 s", "n": 4 }, … 7 buckets … ],
  "caveats": [ … ]
}
```

* Gaps are measured in the engine from a monotonic `Instant`, **not** from
  1-second buckets — a bucket-derived gap would be quantised to the very clock
  the histogram is trying to resolve.
* The median is over a **bounded recent window** (the ring is
  `GAP_SAMPLE_CAP = 1024` gaps over `COND_SEC_CAP = 900` seconds), never
  since-start. If the ring is shorter than the window asked for, a caveat says
  how far back the gaps actually reach.
* A bucket is `[previous edge, its own edge)`. The first version of `gap_hist`
  counted a 12 s gap in three buckets at once and the columns summed past the
  frames they described; the test asserts the sum equals the gap count.
* `frames` counts every hearing the PHY reported, CRC failures included — the
  same population `MetricBucket::frames` splits into `mt + mc + crc`.
* **The caveat is not decoration.** Under `scan_mode: "dwell"` the radio
  time-slices, so the row prints the percentage of the window this slot was
  actually watched and says the median is an upper bound on the real one. Under
  `"cad"` it says the opposite: the slot was probed continuously, so a gap here
  is close to the true inter-arrival time.

## 6. `usage` — how busy the air was

```jsonc
"usage": {
  "basis": "heard_frames",        // heard_frames | cad
  "busy_pct": 0.56,               // absent when nothing was watched; 2 decimals
  "occupied_ms": 38_480,          // Σ heard-frame airtime
  "tx_ms": 12_000,                // our own TX airtime in the window
  "channel_util_pct": 5.2,        // (heard + TX) / window, on either basis
  "tx_util_pct": 1.6,             // our TX / window
  "lower_bound": false,           // no marker after the edge tolerance; null = unmeasured
  "listened_ms": 740_000,         // time this slot was being watched
  "cad_probes": null,             // cad basis only
  "cad_busy": null,               // cad basis only
  "caveats": [ … ]
}
```

* `basis: "heard_frames"` → `busy_pct = occupied_ms / listened_ms`. A dwell scan
  cannot see the whole air, so this is a **lower bound** and the caveat says so
  in the first sentence.
* `basis: "cad"` → `busy_pct = cad_busy / cad_probes`, the fraction of probes
  that found a preamble. A detection is a preamble, not a completed frame, and
  `occupied_ms` is reported beside it as a *separate* measurement, not as its
  numerator.
* `listened_ms` is the denominator the daemon can actually attribute: the loop
  credits each tick it spends polling a slot, and **drops** (does not truncate) a
  tick longer than `WATCH_TICK_MAX = 250 ms` or one that spans a slot switch —
  that time was a transmit, a retune, or a descheduled process, none of which is
  listening. So `listened_ms` is itself a lower bound, in the same direction as
  `busy_pct`.
* `busy_pct` is `null`, not `0`, when nothing was watched. "0 % busy" and "we did
  not look" are different answers and only one of them is a fact about the air.
  When it is present it is rounded to **two decimals**, because a duty cycle on a
  quiet air is legitimately `0.04 %` and one decimal would publish `0.0` — a
  number that reads as "nothing occupied the air" about a window that held frames.
* `occupied_ms` uses `plan[slot].frame_airtime_ms(len)` — the same number the
  duty budget charges — so "how busy was the air" and "what did this cost"
  cannot drift apart.
* `channel_util_pct` is `(occupied_ms + tx_ms) / the window` on **either** basis:
  Meshtastic's channel-utilization arithmetic, per slot, so a CAD run and a dwell
  run are comparable on it. Probes alone do not measure the numerator: when the
  ring has no RX watch, heard airtime, or TX airtime, `channel_util_pct` and
  `tx_util_pct` are absent. What the probes found is `busy_pct`, a separate question.
* `lower_bound` is **null** when utilization is unmeasured. A measured CAD row is
  a **lower bound**, including a zero-probe fallback, because the plan samples the
  air. A dwell row is a floor when more than **one 1 s bucket**
  (`USAGE_EDGE_SLACK_MS`) was unaccounted for. `false` only suppresses that
  bookkeeping marker within the tolerance; it is not a claim of complete coverage.
  The store is bucketed per daemon second and a loop tick too long to attribute is
  dropped rather than truncated, so a fully watched slot can still report a few
  hundred ms of edge.
* The **plan's shape is part of the prose**, not an inference the reader makes: a
  one-slot run's caveats say *this slot is the plan's only air; unwatched time is
  still unmeasured*, where a multi-slot run says what time went to other slots.
  Do not hard-code the multi-slot sentence in a panel: print `caveats[]`.
* Do not label `busy_pct` "channel utilisation" under a dwell plan; call it
  "RX busy" or "heard-frame airtime / listening time". The Meshtastic-comparable
  number is `channel_util_pct`, and its own `lower_bound` flag is part of it.

## 7. `/api/metrics` gained the condition columns

Each `series[].slots[]` row now also carries:

```jsonc
{ "name": "longfast-us", "rx": 12, "tx": 0,
  "noise_dbm": -95, "median_gap_ms": 8003, "busy_pct": 0.56,
  "channel_util_pct": 5.2, "channel_util_lower_bound": true, "tx_util_pct": 1.6 }
```

A minute the rings reach but that held no frames carries `median_gap_ms: null`
and `busy_pct: 0.0` beside a real `noise_dbm` — the floor was measured, nothing
arrived. That is the honest row, not a row of zeros. `channel_util_pct` and
`tx_util_pct` are `null` for minutes the condition ring does not reach or that
have no RX watch, heard airtime, or TX airtime; `channel_util_lower_bound` is
`null` with them, and otherwise is a floor flag, not a percentage.

and the response gained a `condition` block:

```jsonc
"condition": { "oldest_epoch": 1764000000, "caveats": [ … ] }
```

The rings behind those columns are ~15 minutes of per-second rows against this
endpoint's 12 hours of minute buckets, so minutes older than `condition.oldest_epoch`
carry `null`. **Render `null` as a gap, not as zero and not as a flat line at
the axis.** The existing `frames == mt + mc + crc` identity is untouched and
still guarded by a test.

## 8. Things the UI must not do

* Do not draw `noise.hist` and `signal.rssi_hist` as one series. Same axis,
  different populations: one is the idle air, one is frames that arrived.
* Do not label `thermal_floor_dbm` a measurement, and do not compute a "noise
  figure" client-side from `margin_db`. That number is not measured here.
* Do not fall back to `0` for an absent `busy_pct` or `floor_dbm`.
* Do not describe `busy_pct` under a dwell plan as "channel utilisation" — the
  Meshtastic-comparable field is `channel_util_pct`, and it is a lower bound
  while `lower_bound` is true. Under `cad` it is still the same airtime sum; a
  measured CAD row is a floor, and an unmeasured row has a null flag.
* Do not cache `scan_mode` across a restart: a config change from `dwell` to
  `cad` changes what two of the three blocks mean.

## 9. What is *not* here, and why

* **No active sweep.** An endpoint that retunes the radio to measure the floor on
  demand would be the HTTP thread doing radio work, in a daemon whose one rule
  is that the scan loop owns the chip.
* **No noise figure, no SINR, no per-channel-per-slot floor history beyond 15
  minutes.** None of it is measured; the first would be invented, the second
  needs a demodulator, the third is a different storage decision than the one
  this ring is.
* **No `0x15` verdict.** Whether this clone implements `GetRssiInst` is answered
  by `rspike --noise` on the bench, not by this API. Until someone runs it,
  the daemon reports what its reads did — including "all N of them were
  implausible", which is the sentence that means "go run the probe".

## 10. Where the code is

| What | Where |
| --- | --- |
| the read | `rustmesh-sx1262::Sx1262::get_rssi_inst` / `get_rssi_inst_raw`, `rssi_inst_plausible` |
| the opcode | `rustmesh-sx1262::ops::OP_GET_RSSI_INST` (documented as unproven on this clone) |
| the model | `rustmesh-sim` `OP_GET_RSSI_INST` arm; `Medium::set_noise_floor`, `Medium::set_rssi_inst_absent` |
| the sampling | `rr-daemon/src/engine.rs`: `NOISE_PROBE`, `WATCH_TICK_MAX`, the `note_*` calls |
| the rings and views | `rr-daemon/src/server.rs`: `ChannelCondition`, `NoiseRow`, `CadenceRow`, `UsageRow`, `ConditionView` |
| the route | `rr-daemon/src/web/noise_api.rs` |
| the series | `rr-daemon/src/web/metrics_api.rs` + `SlotMinute` |
| the probe | `rspike --noise [n]` |
