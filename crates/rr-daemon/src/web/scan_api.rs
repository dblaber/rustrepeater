//! `GET /api/scan` — the RX-only survey run's table — and the two writes that
//! start and stop a scan from the dashboard.
//!
//! One row per (frequency, SF, bandwidth, airframe) combination the survey
//! loop has visited, with how many times it sampled each and what it heard
//! there. Like every read surface here, this handler only reads [`Shared`]:
//! the survey loop owns the radio, so a page that wants a combination
//! re-checked waits for the loop's next cycle — there is no endpoint that
//! goes and samples on demand.
//!
//! The honesty rule the view carries in `note`: detection is probabilistic
//! (one visit per cycle), so a row with zero hits means this run sampled the
//! combination and heard nothing — never proof that the frequency is empty.
//!
//! # Starting a scan is a mode switch, not a radio command
//!
//! `POST /api/scan/start` does not retune anything. It writes the `[survey]`
//! grid the file is missing (through [`write_toml`], the config API's one write
//! path) and then parks the same request `rr-cli ctl scan-start` parks: the
//! scan loop's loop-top hook leaves through its normal exit — state flush, MQTT
//! good-bye — and `main` re-execs the process as
//! `survey <config> --seconds <n> --resume <mode>` in the same PID. That is
//! what makes it allowed at all: the radio is handed over by the thread that
//! owns it, which is the rule every other write in this daemon obeys and the
//! reason there is no endpoint that "just starts scanning".
//!
//! The repeater is **off** for the duration — a survey run transmits nothing
//! (`POST /api/send` answers `409 code=survey`) — and the window always has an
//! end: `--resume` brings the previous mode back by itself, and `POST
//! /api/scan/stop` closes it early. A *signal* does not resume, because
//! `docker stop` asks for the process to end rather than to pause.
//!
//! Like `[mc_advertise]` and `[nodeinfo]`, these routes are deliberately
//! **not** gated by `[web] key_edits`: a survey grid is frequencies and
//! spreading factors — no secret is in the body and none is served back.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use toml_edit::{value, DocumentMut, Item, Table, Value as TomlValue};

use super::advert_api::error;
use super::channels_api::{scrub, secrets_in};
use super::config_api::{check, write_toml};
use super::slots_api::{disk_text, unified_diff};
use super::Api;
use crate::config::Survey;
use crate::server;

/// `GET /api/scan` — the survey view, as the loop reports it. Idle before the
/// loop starts the survey; the rows accumulate from empty.
pub async fn scan(State(api): State<Arc<Api>>) -> Response {
    let view = api.shared.survey_view();
    let (presets, presets_note) = preset_view(&view.rows);
    let mut data = json!(view);
    data["presets"] = json!(presets);
    data["presets_note"] = json!(presets_note);
    Json(json!({ "ok": true, "data": data })).into_response()
}

/// The join rule, in the answer itself, because a `quiet` row is a fact about
/// this run's sampling and nothing else.
const PRESETS_NOTE: &str = "A survey row belongs to a preset when it was probed under that protocol's sync \
 word, with the preset's SF and bandwidth, at a frequency within ±bw/2 of the preset's centre — \
 the skirt CAD detects through (fact 44). `heard` means a frame decoded there, `detected` means CAD \
 saw something and nothing opened, `quiet` means this run visited it and detected nothing, and \
 `unsampled` means it has not been visited yet. Quiet and unsampled are this run's sampling, never \
 proof that a preset is unused.";

/// The one preset table as the API serves it: protocol, id, label and the four
/// physical fields.
struct Air {
    protocol: &'static str,
    id: &'static str,
    label: &'static str,
    freq_hz: u32,
    bw_khz: u32,
    sf: u8,
    cr: u8,
    region: &'static str,
    verified: bool,
}

fn airs() -> Vec<Air> {
    let mt = rr_meshtastic::presets::presets().into_iter().map(|p| Air {
        protocol: p.protocol,
        id: p.id,
        label: p.label,
        freq_hz: p.freq_hz,
        bw_khz: p.bw_khz,
        sf: p.sf,
        cr: p.cr,
        region: p.region,
        verified: p.verified,
    });
    let mc = rr_meshcore::presets::presets().into_iter().map(|p| Air {
        protocol: p.protocol,
        id: p.id,
        label: p.label,
        freq_hz: p.freq_hz,
        bw_khz: p.bw_khz,
        sf: p.sf,
        cr: p.cr,
        region: p.region,
        verified: p.verified,
    });
    mt.chain(mc).collect()
}

/// Every preset, annotated with what this run has heard there.
///
/// The join is deliberately the *detection* skirt and not equality: a coarse
/// grid point can sit a half step off an air and still detect it (fact 44), so
/// requiring an exact centre would hide exactly the airs this page exists to
/// find. A row that decoded is `heard` wherever its centre landed.
fn preset_view(rows: &[server::SurveyRow]) -> (Vec<Value>, &'static str) {
    let mut out: Vec<(u8, u64, u64, Value)> = Vec::with_capacity(64);
    for p in airs() {
        let skirt = i64::from(p.bw_khz) * 500;
        let mut decoded = 0u64;
        let mut hits = 0u64;
        let mut visits = 0u64;
        let mut last_hit: Option<u64> = None;
        let mut level: Option<(u64, i16)> = None;
        for r in rows {
            if r.kind != p.protocol || r.sf != p.sf || r.bw_khz != p.bw_khz {
                continue;
            }
            if (i64::from(r.freq_hz) - i64::from(p.freq_hz)).unsigned_abs() as i64 > skirt {
                continue;
            }
            decoded += r.decoded;
            hits += r.hits;
            visits += r.visits;
            if let Some(t) = r.last_hit {
                if last_hit.is_none_or(|prev| t >= prev) {
                    last_hit = Some(t);
                    // The newest hit's own level, never carried over from the hit
                    // before it: a hit with no measurement is not a 0 dBm sample.
                    level = r.last_rssi_dbm.map(|v| (t, v));
                }
            }
        }
        let verdict = if decoded > 0 {
            "heard"
        } else if hits > 0 {
            "detected"
        } else if visits > 0 {
            "quiet"
        } else {
            "unsampled"
        };
        let (last_hit, last_rssi) = match (last_hit, level) {
            (_, Some((_, v))) => (last_hit, Some(v)),
            (t, None) => (t, None),
        };
        let entry = json!({
            "protocol": p.protocol,
            "id": p.id,
            "label": p.label,
            "freq_hz": p.freq_hz,
            "bw_khz": p.bw_khz,
            "sf": p.sf,
            "cr": p.cr,
            "region": p.region,
            "verified": p.verified,
            "verdict": verdict,
            "decoded": decoded,
            "hits": hits,
            "visits": visits,
            "last_hit": last_hit,
            "last_rssi_dbm": last_rssi,
        });
        // Heard first: rank 0 is the row that decoded. Then hits, decoded, and
        // finally the physical order so the list cannot shuffle between polls.
        let rank = match verdict {
            "heard" => 0u8,
            "detected" => 1,
            "quiet" => 2,
            _ => 3,
        };
        out.push((rank, decoded, hits, entry));
    }
    out.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(b.1.cmp(&a.1))
            .then(b.2.cmp(&a.2))
            .then_with(|| {
                let x = &a.3;
                let y = &b.3;
                let k = |v: &Value| {
                    (
                        v["freq_hz"].as_u64().unwrap_or(0),
                        v["sf"].as_u64().unwrap_or(0),
                        v["bw_khz"].as_u64().unwrap_or(0),
                        v["id"].as_str().unwrap_or("").to_string(),
                    )
                };
                k(x).cmp(&k(y))
            })
    });
    (
        out.into_iter().map(|(_, _, _, v)| v).collect(),
        PRESETS_NOTE,
    )
}

/// What a scan-start request may name. Every field is optional: an empty body
/// means "scan the grid the file already describes, for the default window".
#[derive(Debug, Default, Deserialize)]
struct Start {
    /// How long to scan, in minutes. Bounded by `server::dispatch`, and the
    /// answer reports the number actually used.
    #[serde(default)]
    minutes: Option<u64>,
    /// Explicit target frequencies (Hz), in addition to `band`.
    #[serde(default)]
    freqs: Option<Vec<u32>>,
    /// The band to sweep, `[start_hz, end_hz]`.
    #[serde(default)]
    band: Option<Vec<u32>>,
    #[serde(default)]
    step_khz: Option<u32>,
    #[serde(default)]
    sfs: Option<Vec<u8>>,
    #[serde(default)]
    bws: Option<Vec<u32>>,
    #[serde(default)]
    symbols: Option<u8>,
    #[serde(default)]
    baseline_hz: Option<u32>,
    #[serde(default)]
    decode_ms: Option<u64>,
}

/// The synthesizer's own range: a grid outside it cannot be tuned at all, so
/// it is refused here rather than visited as a row that never hears anything.
const TUNE_LO_HZ: u32 = 150_000_000;
const TUNE_HI_HZ: u32 = 960_000_000;

/// `POST /api/scan/start` — write the grid if the file has none, then park the
/// switch into a bounded survey run.
pub async fn post_start(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    // An absent body is a real request ("scan the file's grid, default
    // window"), so only a malformed one is a 400.
    let req: Start = if body.is_empty() {
        Start::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "body must be JSON with any of minutes, freqs, band, step_khz, sfs, \
                         bws, symbols, baseline_hz, decode_ms (all optional): {e}"
                    ),
                )
            }
        }
    };
    if let Err(msg) = check_grid(&req) {
        return error(StatusCode::BAD_REQUEST, msg);
    }

    // The file on disk, not the text this run armed from: `apply` writes the
    // file and never reloads the loop, and the fresh survey image re-reads the
    // file, so the file is the thing that has to carry the grid.
    let Some(path) = api.running.source.clone() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write, and a scan's grid lives in that file: start \
             the daemon from a config, or add a [survey] block and run \
             `rustrepeater survey <config>` yourself",
        );
    };
    let base = match disk_text(&api) {
        Some(text) => text,
        None => {
            return error(
                StatusCode::CONFLICT,
                "this run's config file cannot be read, so there is nothing to write a grid \
                 into; fix the file or use POST /api/config/apply",
            )
        }
    };
    if let Err(e) = base.parse::<DocumentMut>() {
        return error(
            StatusCode::CONFLICT,
            format!(
                "the config on disk no longer parses, so there is nothing to write a grid into: \
                 {e}. Nothing was written; fix the file or use POST /api/config/apply"
            ),
        );
    }

    // Write only what the request asks for, or what the file lacks. A request
    // that moves no value writes nothing — the rule `/slots` and `/channels`
    // hold too — so posting the same grid twice cannot report a change the
    // second time.
    let wrote = match ensure_grid(&path, &base, &req) {
        Ok(wrote) => wrote,
        Err((status, msg)) => return error(status, msg),
    };

    // `dispatch`'s `no_survey` gate reads a flag the engine pushes at startup
    // from this same file. Re-reading the file is the same authority, so a run
    // whose file describes a grid is never refused over a flag that has not been
    // refreshed — and a file that describes none still cannot start a scan. This
    // is the only writer besides the engine, and it only ever moves the flag
    // `false -> true`: a run cannot be talked into a scan its file forbids.
    if wrote.is_some() || grid_of(&base, &Start::default()).is_some() {
        api.shared.note_survey_grid(true);
    }

    // Park the switch. The refusals (`scanning`, `no_survey`) are `dispatch`'s,
    // so the companion socket and this route cannot drift apart.
    let parked = server::dispatch(
        &api.shared,
        json!({"cmd": "scan", "action": "start", "minutes": req.minutes}),
    );
    if parked["ok"] != true {
        let status = if parked["code"] == "scanning" {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        let mut v = parked.clone();
        if let Some(w) = &wrote {
            // The file moved even though nothing restarted. Answering only
            // "the scan was refused" would hide a change the operator finds in
            // the file later with no memory of making it.
            v["note"] = json!(format!(
                "the [survey] grid was written to {} (backup {}), but the scan was not started; \
                 the file now carries it",
                w["written"], w["backup"]
            ));
        }
        return (status, Json(v)).into_response();
    }

    let mut data = parked["data"].clone();
    match &wrote {
        Some(w) => {
            data["written"] = w["written"].clone();
            data["backup"] = w["backup"].clone();
            data["diff"] = w["diff"].clone();
            data["moved"] = w["moved"].clone();
            data["warnings"] = w["warnings"].clone();
        }
        None => {
            data["written"] = Value::Null;
            data["diff"] = json!("");
        }
    }
    // The answer carries the two things the page would otherwise need a second
    // round-trip for: `can_start` (true from here, because the file has a grid
    // — which is exactly the case this route had to write) and `switching`,
    // because `/api/scan` keeps answering `mode: run` for the rest of the dwell
    // the loop takes to leave. Without it the page would read its own request as
    // having done nothing.
    data["can_start"] = json!(api.shared.can_start_now());
    data["switching"] = json!(true);
    // The one promise this route can make and not keep is the page itself: a
    // config with no `[web] listen` means the survey image starts no listener,
    // so the dashboard drops and only reconnects when the run resumes.
    if !base.contains("[web]") {
        data["note"] = json!(format!(
            "{} This file has no [web] listen, so the scan run serves no dashboard: this page \
             will drop and only reconnect when the scan ends and `{}` resumes.",
            data["note"].as_str().unwrap_or_default(),
            data["resumes"].as_str().unwrap_or("run"),
        ));
    }
    (StatusCode::OK, Json(json!({"ok": true, "data": data}))).into_response()
}

/// `POST /api/scan/stop` — close the window early. The parked request is a
/// `Mode` switch, so the resumed repeater is not left on the scan's deadline.
pub async fn post_stop(State(api): State<Arc<Api>>, _body: axum::body::Bytes) -> Response {
    let parked = server::dispatch(&api.shared, json!({"cmd": "scan", "action": "stop"}));
    let status = if parked["ok"] == true {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    (status, Json(parked)).into_response()
}

/// The rules a grid has to satisfy before it is written or believed. Kept
/// separate from `Config::validate` (which grades the whole file) so a refusal
/// here can name the one field the request carried, before anything is built.
fn check_grid(req: &Start) -> Result<(), String> {
    if let Some(band) = &req.band {
        if band.len() != 2 {
            return Err(format!(
                "band takes exactly [start_hz, end_hz], not {band:?}"
            ));
        }
        if band[0] >= band[1] {
            let (lo, hi) = (band[0], band[1]);
            return Err(format!("band must ascend: {lo} is not below {hi}"));
        }
        for hz in band {
            check_hz(*hz, "band")?;
        }
    }
    for hz in req.freqs.iter().flatten() {
        check_hz(*hz, "freqs")?;
    }
    if let Some(sfs) = &req.sfs {
        if sfs.is_empty() {
            return Err(
                "sfs cannot be empty — a grid with no spreading factor walks nothing".into(),
            );
        }
        if let Some(&bad) = sfs.iter().find(|sf| **sf < 5 || **sf > 12) {
            return Err(format!("sf {bad} is outside LoRa's 5–12"));
        }
    }
    if let Some(bws) = &req.bws {
        if bws.is_empty() {
            return Err("bws cannot be empty — a grid with no bandwidth walks nothing".into());
        }
        if let Some(&bad) = bws.iter().find(|bw| **bw < 7 || **bw > 500) {
            return Err(format!(
                "bw_khz {bad} is outside 7–500 (MeshCore's 62.5 kHz is written 62)"
            ));
        }
    }
    if req.symbols.is_some_and(|s| s == 0 || s > 8) {
        return Err("symbols takes 1–8 (the CAD detection length)".into());
    }
    if req.step_khz.is_some_and(|s| s == 0) {
        return Err("step_khz must be at least 1".into());
    }
    if req.decode_ms.is_some_and(|d| d < 100) {
        return Err(
            "decode_ms below 100 cannot finish a frame — it would score every detection as a \
             timeout"
                .into(),
        );
    }
    if let Some(hz) = req.baseline_hz {
        check_hz(hz, "baseline_hz")?;
    }
    Ok(())
}

fn check_hz(hz: u32, field: &str) -> Result<(), String> {
    if !(TUNE_LO_HZ..=TUNE_HI_HZ).contains(&hz) {
        return Err(format!(
            "{field}: {hz} Hz is outside the synthesizer's range \
             ({TUNE_LO_HZ}–{TUNE_HI_HZ})"
        ));
    }
    Ok(())
}

/// The grid the file would walk for this request: the file's own values with
/// the request's overrides on top, resolved through `Config` so the answer is
/// the same one the survey loop computes — not a second copy of the defaults
/// kept here. `None` means "the file and the request together still describe an
/// empty grid", which is why `template_grid` exists.
fn grid_of(base: &str, req: &Start) -> Option<Survey> {
    let mut cfg: crate::config::Config = toml::from_str(base).ok()?;
    if let Some(v) = &req.freqs {
        cfg.survey.freqs = v.clone();
    }
    if let Some(v) = &req.band {
        cfg.survey.band = Some(v.clone());
    }
    if let Some(v) = req.step_khz {
        cfg.survey.step_khz = v;
    }
    if let Some(v) = &req.sfs {
        cfg.survey.sfs = v.clone();
    }
    if let Some(v) = &req.bws {
        cfg.survey.bws = v.clone();
    }
    if let Some(v) = req.symbols {
        cfg.survey.symbols = v;
    }
    if let Some(v) = req.baseline_hz {
        cfg.survey.baseline_hz = v;
    }
    if let Some(v) = req.decode_ms {
        cfg.survey.decode_ms = v;
    }
    let has_freq = !cfg.survey.freqs.is_empty()
        || cfg
            .survey
            .band
            .as_ref()
            .is_some_and(|b| b.len() == 2 && b[0] < b[1]);
    if has_freq && !cfg.survey.sfs.is_empty() && !cfg.survey.bws.is_empty() {
        Some(cfg.survey)
    } else {
        None
    }
}

/// The grid written into a file that has none: the shipped template's numbers
/// (`examples/config.survey.toml`), cited in the comment that goes with it. A
/// `Survey::default()` would have no frequencies at all, and writing an
/// empty-but-present `[survey]` is how a scan starts and immediately refuses.
fn template_grid() -> Survey {
    Survey {
        band: Some(vec![902_000_000, 928_000_000]),
        ..Survey::default()
    }
}

/// What [`ensure_grid`] wrote: `written`/`backup`/`diff`/`moved`/`warnings`, or
/// `None` when nothing moved.
type Wrote = Option<Value>;

/// Put the grid into the file, writing only keys that moved.
///
/// A key whose value did not move keeps the file's own text — its comments and
/// spacing included — so posting the same grid twice is a no-op the second
/// time, exactly as on `/slots`. And a request that names one key moves only
/// that key: materialising the whole *resolved* grid (which carries defaults for
/// every unstated key) would rewrite values the operator never mentioned and
/// turn `band = [906_000_000, …]` into `[906000000, …]` while doing it.
fn ensure_grid(path: &str, base: &str, req: &Start) -> Result<Wrote, (StatusCode, String)> {
    let named: Vec<&'static str> = [
        req.freqs.as_ref().map(|_| "freqs"),
        req.band.as_ref().map(|_| "band"),
        req.step_khz.map(|_| "step_khz"),
        req.sfs.as_ref().map(|_| "sfs"),
        req.bws.as_ref().map(|_| "bws"),
        req.symbols.map(|_| "symbols"),
        req.baseline_hz.map(|_| "baseline_hz"),
        req.decode_ms.map(|_| "decode_ms"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if grid_of(base, &Start::default()).is_none() {
        // No walkable grid: no `[survey]` at all, or a table that cannot answer
        // frequencies. Write the template whole, because "Start a scan" has to
        // work on a config that has never surveyed; the answer names every key
        // that appeared, and the comment in the file says why.
        return write_grid(path, base, &template_grid(), None);
    }
    if named.is_empty() {
        // Nothing was asked for and the file already walks a grid: no write, no
        // `.bak`, and no claim that the file changed.
        return Ok(None);
    }
    let grid = match grid_of(base, req) {
        Some(grid) => grid,
        None => {
            return Err((
                StatusCode::BAD_REQUEST,
                "the grid this request describes walks nothing — it needs at least one \
                 frequency, one spreading factor and one bandwidth. Nothing was written"
                    .into(),
            ))
        }
    };
    write_grid(path, base, &grid, Some(&named))
}

/// The write itself: move the `[survey]` keys with `toml_edit`, validate the
/// whole candidate the way `apply` does, and hand it to the config API's one
/// write path (which owns the `.bak` at `0600` and the file mode).
///
/// `only` restricts the keys considered, for a request that named some of them;
/// `None` means "the whole grid", which is what a file with none receives.
fn write_grid(
    path: &str,
    base: &str,
    grid: &Survey,
    only: Option<&[&'static str]>,
) -> Result<Wrote, (StatusCode, String)> {
    let mut doc: DocumentMut = base.parse().map_err(|e| {
        (
            StatusCode::CONFLICT,
            format!("the config on disk parses: {e}"),
        )
    })?;
    let mut table = match doc.get("survey") {
        Some(Item::Table(t)) => t.clone(),
        _ => {
            let mut t = Table::new();
            t.set_implicit(false);
            // The block appears in the operator's file with an explanation
            // attached: a `[survey]` written silently and walked by nothing is
            // the kind of edit nobody can account for later.
            t.decor_mut().set_prefix(
                "\n# Written by the dashboard's \"Start a scan\": the US band walked at the \
                 spreading factors and bandwidths the Meshtastic and MeshCore presets use (the \
                 grid of examples/config.survey.toml). A survey run transmits nothing; relaying \
                 resumes when the scan's window closes.\n",
            );
            t
        }
    };
    let mut moved: Vec<String> = Vec::new();
    for (key, want) in [
        ("freqs", ints(&grid.freqs)),
        ("band", ints(&grid.band.clone().unwrap_or_default())),
        ("step_khz", Some(scalar(grid.step_khz as i64))),
        ("sfs", Some(array(grid.sfs.iter().map(|s| *s as i64)))),
        ("bws", ints(&grid.bws)),
        ("symbols", Some(scalar(grid.symbols as i64))),
        ("baseline_hz", Some(scalar(grid.baseline_hz as i64))),
        ("decode_ms", Some(scalar(grid.decode_ms as i64))),
    ] {
        if only.is_some_and(|only| !only.contains(&key)) {
            continue;
        }
        // An empty `freqs`/`band` means "not part of this grid": writing an
        // empty array would claim the operator chose nothing, and an empty
        // `band` is also what the loader refuses.
        let Some(want) = want else { continue };
        if table.get(key).is_some_and(|it| same_text(it, &want)) {
            continue;
        }
        table[key] = value(want);
        moved.push(key.to_string());
    }
    if moved.is_empty() {
        return Ok(None);
    }
    doc["survey"] = Item::Table(table);
    let new = doc.to_string();
    let secrets = secrets_in(base, &new);
    let (changed, diff) = unified_diff(base, &new);
    // The candidate goes through the same gate `apply` uses: a grid that does
    // not validate must not become the file the survey image is about to read.
    let (_, mut warnings) = match check(&new) {
        Ok(ok) => ok,
        // A refusal that carries the text is the shape every other config write
        // here has: the caller has to be able to fix it.
        Err(e) => {
            return Err((
                StatusCode::BAD_REQUEST,
                format!(
                    "the grid did not validate, so nothing was written: {}\n\nnew_toml:\n{}\n\
                     diff:\n{}",
                    scrub(&e, &secrets),
                    scrub(&new, &secrets),
                    scrub(&diff, &secrets)
                ),
            ));
        }
    };
    if !changed {
        return Ok(None);
    }
    let previous = (!base.is_empty()).then_some(base);
    let report = write_toml(std::path::Path::new(path), &new, previous)
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if let Some(w) = report.warning {
        warnings.push(w);
    }
    Ok(Some(json!({
        "written": report.written,
        "backup": report.backup,
        "diff": scrub(&diff, &secrets),
        "moved": moved,
        "warnings": warnings,
    })))
}

fn ints<T: Into<i64> + Copy>(v: &[T]) -> Option<TomlValue> {
    if v.is_empty() {
        None
    } else {
        Some(array(v.iter().map(|x| (*x).into())))
    }
}

fn array(items: impl Iterator<Item = i64>) -> TomlValue {
    let mut a = toml_edit::Array::new();
    for i in items {
        a.push(i);
    }
    TomlValue::Array(a)
}

fn scalar(i: i64) -> TomlValue {
    TomlValue::from(i)
}

/// Whether the file's current text for a key already means the value we are
/// about to write. Whitespace-insensitive, because `band = [902000000,928000000]`
/// and `band = [902_000_000, 928_000_000]` are the same grid and must not both
/// count as a change.
fn same_text(item: &Item, want: &TomlValue) -> bool {
    let flat = |s: String| -> String {
        s.chars()
            .filter(|c| !c.is_whitespace() && *c != '_')
            .collect()
    };
    item.as_value()
        .is_some_and(|v| flat(v.to_string()) == flat(want.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A file with a slot plan and a web listener but **no** `[survey]` — the
    /// shape of every config that has never surveyed, which is the case the
    /// Start-scan route has to survive.
    const NO_GRID: &str = "\
[device]
name = \"rr-scan-test\"

[radio]
backend = \"sim\"

[radio.sim]
medium = \"__MEDIUM__\"
node = 1

[slot]
name = \"longfast\"
protocol = \"meshtastic\"
freq_hz = 906_875_000
bw_khz = 250
sf = 11
cr = 5

[web]
listen = \"127.0.0.1:0\"
";

    const WITH_GRID: &str = "\
[device]
name = \"rr-scan-test\"

[radio]
backend = \"sim\"

[radio.sim]
medium = \"__MEDIUM__\"
node = 1

[slot]
name = \"longfast\"
protocol = \"meshtastic\"
freq_hz = 906_875_000
bw_khz = 250
sf = 11
cr = 5

[survey]
band = [906_000_000, 908_000_000]
sfs = [11]
bws = [250]

[web]
listen = \"127.0.0.1:0\"
";

    struct Run {
        path: PathBuf,
        dir: PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let preferred = PathBuf::from("/tmp/opencode");
            let root = if preferred.is_dir() {
                preferred
            } else {
                std::env::temp_dir()
            };
            let dir = root.join(format!(
                "rr-scanapi-{}-{}",
                std::process::id(),
                RUNS.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("create the run's directory");
            let path = dir.join("cfg.toml");
            std::fs::write(
                &path,
                text.replace(
                    "__MEDIUM__",
                    &format!("scanapi-{}", RUNS.load(Ordering::Relaxed)),
                ),
            )
            .expect("write the config file");
            Self { path, dir }
        }

        fn api(&self) -> Arc<Api> {
            let cfg = crate::config::load(&self.path).expect("the fixture file loads");
            let shared = Arc::new(crate::server::Shared::new("web", vec![]));
            shared.set_monitor(false);
            Arc::new(Api::new(
                shared,
                &cfg,
                cfg.web.resolve_token().expect("fixture token resolves"),
            ))
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read the file back")
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    async fn read(api: &Arc<Api>) -> serde_json::Value {
        let res = axum::Router::new()
            .route("/api/scan", get(scan))
            .with_state(api.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/scan")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn post_route(api: &Arc<Api>, route: &str, body: &str) -> (StatusCode, Value) {
        let resp = if route == "/api/scan/start" {
            post_start(
                State(api.clone()),
                axum::body::Bytes::from(body.to_string()),
            )
            .await
        } else {
            post_stop(
                State(api.clone()),
                axum::body::Bytes::from(body.to_string()),
            )
            .await
        };
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn scan_answers_the_survey_view() {
        let api = crate::web::tests::api("");
        // Before the loop starts the survey: idle, empty, caveat attached.
        let v = read(&api).await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["phase"], "idle");
        // The mode the page's button depends on, stated rather than inferred.
        assert_eq!(v["data"]["mode"], "run");
        assert!(v["data"]["rows"].as_array().unwrap().is_empty());
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap_or_default()
                .contains("zero hits"),
            "{}",
            v["data"]["note"]
        );

        api.shared.survey_start(4, 920_000_000);
        api.shared.note_survey_visit(
            906_875_000,
            11,
            250,
            "meshtastic",
            true,
            Some(-71),
            Some(crate::server::SurveyHitOutcome::Decoded),
        );
        let v = read(&api).await;
        assert_eq!(v["data"]["phase"], "scanning");
        assert_eq!(v["data"]["targets"], 4);
        assert_eq!(v["data"]["quiet_hz"], 920_000_000);
        let rows = v["data"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["freq_hz"], 906_875_000);
        assert_eq!(rows[0]["sf"], 11);
        assert_eq!(rows[0]["bw_khz"], 250);
        assert_eq!(rows[0]["kind"], "meshtastic");
        assert_eq!(rows[0]["visits"], 1);
        assert_eq!(rows[0]["hits"], 1);
        assert_eq!(rows[0]["decoded"], 1);
        assert_eq!(rows[0]["last_rssi_dbm"], -71);
    }

    #[tokio::test]
    async fn starting_a_scan_writes_the_missing_grid_and_parks_the_switch() {
        let run = Run::new(NO_GRID);
        let api = run.api();
        assert!(
            !api.shared.can_start_now(),
            "a file with no [survey] says so"
        );
        let (status, v) = post_route(&api, "/api/scan/start", r#"{"minutes": 5}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["queued"], true);
        assert_eq!(v["data"]["minutes"], 5);
        assert_eq!(v["data"]["resumes"], "run");
        // The grid is in the file the fresh survey image will read, resolved to
        // the band the shipped template uses.
        let text = run.text();
        assert!(text.contains("[survey]"), "{text}");
        assert!(text.contains("Start a scan"), "{text}");
        let after = crate::config::load(&run.path).expect("the written file still loads");
        assert_eq!(after.survey.band, Some(vec![902_000_000, 928_000_000]));
        assert_eq!(
            api.shared.take_restart(),
            Some(restart::Target::Survey {
                secs: 300,
                resume: "run".into()
            })
        );
        // …and the flag that made the answer possible is now true.
        assert!(api.shared.can_start_now());
    }

    #[tokio::test]
    async fn a_grid_the_file_already_has_is_left_byte_for_byte() {
        let run = Run::new(WITH_GRID);
        let api = run.api();
        let before = run.text();
        let (status, v) = post_route(&api, "/api/scan/start", r#"{"minutes": 2}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        // Nothing was asked for beyond the window, so nothing was written and no
        // `.bak` was made: a request that moves no value changes no file.
        assert_eq!(v["data"]["written"], Value::Null, "{v}");
        assert_eq!(run.text(), before, "the file must not move");
        assert_eq!(
            api.shared.take_restart(),
            Some(crate::restart::Target::Survey {
                secs: 120,
                resume: "run".into()
            })
        );
    }

    #[tokio::test]
    async fn a_grid_in_the_request_moves_only_the_keys_that_differ() {
        let run = Run::new(WITH_GRID);
        let api = run.api();
        let (status, v) = post_route(
            &api,
            "/api/scan/start",
            r#"{"sfs": [7, 9, 11], "minutes": 1}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["moved"], json!(["sfs"]), "{v}");
        let text = run.text();
        assert!(text.contains("sfs = [7, 9, 11]"), "{text}");
        // The band the operator wrote is untouched, and so is the rest of the
        // document — only the `[survey]` region moved.
        assert!(text.contains("band = [906_000_000, 908_000_000]"), "{text}");
        assert!(
            std::path::Path::new(&format!("{}.bak", run.path.display())).exists(),
            "a written config keeps its backup"
        );
    }

    #[tokio::test]
    async fn a_grid_that_cannot_be_tuned_is_refused_before_anything_is_parked() {
        let run = Run::new(NO_GRID);
        let api = run.api();
        // Outside the synthesizer: refused without touching the file, because a
        // grid the radio cannot reach is a scan that hears nothing anywhere.
        let (status, v) = post_route(&api, "/api/scan/start", r#"{"band": [1000, 2000]}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"]
            .as_str()
            .unwrap_or_default()
            .contains("synthesizer"));
        assert!(!run.text().contains("[survey]"), "nothing was written");
        assert!(api.shared.take_restart().is_none(), "and nothing parked");
        // An empty sf list is refused for the same reason: it walks nothing.
        let (status, v) = post_route(&api, "/api/scan/start", r#"{"sfs": []}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        // Malformed JSON says what the body may contain.
        let (status, v) = post_route(&api, "/api/scan/start", "minutes=5").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    }

    #[tokio::test]
    async fn stopping_a_scan_reports_the_mode_it_returns_to_or_refuses() {
        let run = Run::new(WITH_GRID);
        let api = run.api();
        // Not scanning: there is no window to close.
        let (status, v) = post_route(&api, "/api/scan/stop", "").await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "not_scanning");
        api.shared.set_survey(true);
        let (status, v) = post_route(&api, "/api/scan/stop", "").await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["resumes"], "run");
        assert_eq!(
            api.shared.take_restart(),
            Some(crate::restart::Target::Mode("run".into())),
            "the window must not survive into the resumed run"
        );
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    fn row(
        freq_hz: u32,
        sf: u8,
        bw_khz: u32,
        kind: &str,
        visits: u64,
        hits: u64,
        decoded: u64,
    ) -> server::SurveyRow {
        server::SurveyRow {
            freq_hz,
            sf,
            bw_khz,
            kind: kind.to_string(),
            visits,
            hits,
            decoded,
            crc_err: 0,
            hdr_err: 0,
            timeouts: 0,
            first_hit: None,
            last_hit: if hits > 0 { Some(1_000) } else { None },
            last_rssi_dbm: if hits > 0 { Some(-20) } else { None },
        }
    }

    fn find<'a>(rows: &'a [Value], id: &str) -> &'a Value {
        rows.iter()
            .find(|r| r["id"] == id)
            .expect("preset id is in the table")
    }

    #[test]
    fn the_skirt_is_inclusive_and_the_wrong_sf_never_joins() {
        // longfast-us is 906.875 MHz SF11/250. Its skirt is ±125 kHz, so 906.75
        // (250 kHz away is out) — 906.75 is 125 kHz below and joins; 906.625
        // (250 kHz away) does not.
        let rows = vec![
            row(906_750_000, 11, 250, "meshtastic", 4, 2, 0), // inside (±125 kHz)
            row(907_000_000, 11, 250, "meshtastic", 4, 1, 1), // inside (+125 kHz) and decoded
            row(907_125_000, 11, 250, "meshtastic", 9, 9, 9), // exactly 250 kHz: outside
            row(906_875_000, 7, 250, "meshtastic", 9, 9, 9),  // right freq, wrong SF
            row(906_875_000, 11, 250, "meshcore", 9, 9, 9),   // right freq, wrong sync/kind
        ];
        let (view, _) = preset_view(&rows);
        let p = find(&view, "longfast-us");
        assert_eq!(p["verdict"], "heard");
        assert_eq!(p["decoded"], 1);
        assert_eq!(p["hits"], 3, "two joining rows summed");
        assert_eq!(p["visits"], 8);
    }

    #[test]
    fn the_verdict_ladder_and_the_order() {
        let rows = vec![row(906_875_000, 11, 250, "meshtastic", 3, 2, 0)];
        let (view, note) = preset_view(&rows);
        let p = find(&view, "longfast-us");
        assert_eq!(p["verdict"], "detected");
        assert!(note.contains("never") && note.contains("skirt"));
        // The detected row leads the whole table: everything after it is quiet
        // or unsampled (`detected` beats both), and the list is ordered
        // heard -> detected -> quiet -> unsampled.
        assert_eq!(view[0]["id"], "longfast-us");
        let rank = |v: &str| match v {
            "heard" => 0,
            "detected" => 1,
            "quiet" => 2,
            _ => 3,
        };
        let ranks: Vec<u8> = view
            .iter()
            .map(|r| rank(r["verdict"].as_str().unwrap()))
            .collect();
        assert!(
            ranks.windows(2).all(|w| w[0] <= w[1]),
            "order is by verdict rank"
        );
    }
}
