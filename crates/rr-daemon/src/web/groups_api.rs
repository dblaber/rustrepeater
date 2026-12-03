//! `GET`/`POST /api/config/groups` — named slot plans the operator switches
//! between.
//!
//! The problem this exists for: a repeater's scan plan is not one thing. The
//! evening net, the MeshCore-only night, the field day with two airs — today each
//! of those has to be typed out key by key through `/api/config/slots`, every
//! time. A `[[slot_groups]]` entry stores a plan under a name, and switching to it
//! is one POST.
//!
//! **A group is never scanned.** The scan loop reads `[slot]`/`[[slots]]`, and
//! `activate` replaces that region with the group's slots — the whole region, not
//! a merge into it, because a scan plan is a schedule whose dwells are budgeted
//! against each other and a half-replaced one is a coverage split nobody chose.
//! The write goes through [`write_toml`], the same single path `apply` and the
//! channel editor use, and the answer is `restart_required`: the scan loop owns
//! the radio, so nothing in this codebase retunes a live run.
//!
//! Two rules the rest of the API already lives by, restated because both bite
//! here:
//!
//! * **The base is the file on disk, not the running text.** `apply` writes the
//!   file and never reloads the loop, so the two can disagree; a group write
//!   computed from the startup text would put a plan back over the operator's newer
//!   file. Every answer carries `matches_running` so the page can say `false` out
//!   loud, and a base that no longer *parses* is refused before any value rule, so
//!   a stale browser tab reads as a parse refusal instead of silently overwriting
//!   an operator who edited the file by hand.
//! * **A refusal still answers the text.** A candidate `Config::validate` refuses
//!   (a MeshCore slot on Meshtastic's sync word, a second group with a taken name)
//!   is a 400 that carries `new_toml` and the diff and leaves the file
//!   byte-identical, because that is the text the operator has to fix.
//!
//! No `[web] key_edits` gate, deliberately: a group is thirteen slot keys per slot
//! and no secret, and that gate exists to stop a *key* crossing a cleartext link.
//!
//! The region is rewritten as text, block by block, exactly like the slot region
//! ([`super::slots_api`]) rather than by re-serialising the document: everything
//! outside `[[slot_groups]]` keeps its bytes, and a key whose value did not move
//! keeps the file's own spelling (`906_875_000`, `0x1424`), so posting a group back
//! untouched is a byte-for-byte no-op.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

use super::config_api::{check, write_toml};
use super::slots_api::{
    block_key_text, canonicalise, disk_text, first_draft_error, is_group_header, matches_running,
    one_line, quoted, region_of, render_slot_keys, rewrite_slots, slot_view, unified_diff,
    SlotDraft,
};
use super::Api;
use crate::config::{Config, Slot, DWELL_FRAME_BYTES};

/// What one POST may do. `save` is an upsert — it is the only "add".
const ACTIONS: [&str; 5] = ["save", "capture", "activate", "rename", "remove"];

/// A group name's length cap: long enough for `field-day-two-airs`, short enough
/// that a name never wraps the picker's row.
const MAX_NAME_CHARS: usize = 64;

/// The region's name in every refusal, so a message about a group never says
/// "the slot plan".
const REGION: &str = "the [[slot_groups]] region";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Capture,
    Activate,
    Rename,
    Remove,
}

impl Action {
    fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "save" => Self::Save,
            "capture" => Self::Capture,
            "activate" => Self::Activate,
            "rename" => Self::Rename,
            "remove" => Self::Remove,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Capture => "capture",
            Self::Activate => "activate",
            Self::Rename => "rename",
            Self::Remove => "remove",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupBody {
    /// Defaults to `save`, the way the channel route defaults to `set`.
    #[serde(default)]
    action: Option<String>,
    /// The group this action addresses. `save` creates it when it is new.
    name: String,
    /// `rename` only.
    #[serde(default)]
    new_name: Option<String>,
    /// `save` only: the plan to store. `capture` takes the file's own plan and
    /// ignores this.
    #[serde(default)]
    slots: Option<Vec<SlotDraft>>,
    /// The text to rewrite; defaults to the file on disk. The UI sends the
    /// editor's buffer, so "edit, read the diff, apply" stays one document.
    #[serde(default)]
    base_toml: Option<String>,
}

/// One group as the writer holds it: a name and the plan that goes under it.
struct NamedPlan {
    name: String,
    slots: Vec<SlotDraft>,
}

fn groups_of(cfg: &Config) -> Vec<NamedPlan> {
    cfg.slot_groups
        .iter()
        .map(|g| NamedPlan {
            name: g.name.clone(),
            slots: g.slots.iter().map(SlotDraft::from).collect(),
        })
        .collect()
}

/// `GET /api/config/groups` — every stored plan, each with the numbers it would
/// produce, beside the plan the file runs today.
pub async fn get_groups(State(api): State<Arc<Api>>) -> Response {
    let disk = disk_text(&api);
    let running = (*api.running).clone();
    // The same precedence the slot editor uses: the file is what a POST rewrites
    // and what the next restart arms, so it is what a group list has to be about.
    // A file that no longer parses falls back to the running plan and says so.
    let (cfg, source, matches, note) = match disk.as_deref() {
        Some(text) => match check(text) {
            Ok((cfg, _)) => (
                cfg,
                json!(api.running.source),
                matches_running(&api, text),
                None,
            ),
            Err(e) => (
                running.clone(),
                json!(api.running.source.clone()),
                matches_running(&api, text),
                Some(format!(
                    "{} no longer parses as a config ({}); these groups are the plan this run \
                     armed with, and a POST will answer the file's own error",
                    api.running.source.clone().unwrap_or_default(),
                    one_line(&e)
                )),
            ),
        },
        None => (
            running.clone(),
            json!(api.running.source.clone()),
            Value::Null,
            None,
        ),
    };

    let live: Vec<SlotDraft> = cfg.scan_plan().into_iter().map(SlotDraft::from).collect();
    let live_refs: Vec<&Slot> = cfg.scan_plan();
    let running_live: Vec<SlotDraft> = api
        .running
        .scan_plan()
        .into_iter()
        .map(SlotDraft::from)
        .collect();

    let groups: Vec<Value> = cfg
        .slot_groups
        .iter()
        .map(|g| {
            let drafts: Vec<SlotDraft> = g.slots.iter().map(SlotDraft::from).collect();
            let refs_: Vec<&Slot> = g.slots.iter().collect();
            let plan_cfg = plan_config(&cfg, &g.slots);
            json!({
                "name": g.name,
                "slots": drafts,
                // The same per-slot rows `/api/config/slots` answers — dwell,
                // airtime, RX window, coverage — computed for *this* plan, so the
                // operator can see what switching would cost before switching.
                "view": slot_view(&refs_, Some(&plan_cfg)),
                "cycle_ms": crate::coverage::coverage(&refs_, DWELL_FRAME_BYTES).cycle_ms,
                "matches_file": drafts == live,
                "matches_running": drafts == running_live,
            })
        })
        .collect();

    let hint = if groups.is_empty() {
        Some(
            "no [[slot_groups]] in this file yet: POST {\"action\":\"capture\",\"name\":\"\u{2026}\"\
             } to store the plan the file runs right now, then edit a copy of it into another \
             plan and save that under a second name.",
        )
    } else {
        None
    };

    Json(json!({"ok": true, "data": {
        "source": source,
        "rewritable": api.running_text.is_some(),
        "matches_running": matches,
        "is_fabric": cfg.is_fabric(),
        "note": note,
        "hint": hint,
        "actions": ACTIONS,
        "frame_bytes": DWELL_FRAME_BYTES,
        "live": {
            "slots": live,
            "view": slot_view(&live_refs, Some(&cfg)),
            "cycle_ms": crate::coverage::coverage(&live_refs, DWELL_FRAME_BYTES).cycle_ms,
        },
        "groups": groups,
    }}))
    .into_response()
}

/// `POST /api/config/groups` — one route, five actions, one write path.
pub async fn post_groups(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: GroupBody = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON {{\"name\", an optional \"action\" ({}), and the \
                     action's own fields}}: {e}",
                    ACTIONS.join(" | ")
                ),
                None,
            )
        }
    };
    // Absent means `save`, and the name is matched case-insensitively so a
    // client may spell it the way its own docs do.
    let raw = req.action.as_deref().map(str::trim).unwrap_or("save");
    let raw = raw.to_ascii_lowercase();
    let Some(action) = Action::parse(&raw) else {
        return error(
            StatusCode::BAD_REQUEST,
            format!("action {raw:?} unknown — want {}", ACTIONS.join(" | ")),
            Some("bad_action"),
        );
    };
    let name = match checked_name(&req.name, "name") {
        Ok(n) => n,
        Err((msg, code)) => return error(StatusCode::BAD_REQUEST, msg, code),
    };
    let new_name = match req.new_name.as_deref() {
        Some(raw) => match checked_name(raw, "new_name") {
            Ok(n) => Some(n),
            Err((msg, code)) => return error(StatusCode::BAD_REQUEST, msg, code),
        },
        None => None,
    };

    // Structural answers before anything needs a file, so a client that cannot
    // describe a slot hears that and not "no config file".
    if let Some(drafts) = req.slots.as_deref() {
        if let Some(err) = first_draft_error(drafts) {
            return error(StatusCode::BAD_REQUEST, err, None);
        }
    }
    if action == Action::Save && req.slots.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "save needs \"slots\": the plan to store. To store the plan the file runs right \
             now, post \"action\": \"capture\" instead.",
            Some("no_slots"),
        );
    }
    if action == Action::Rename && new_name.is_none() {
        return error(
            StatusCode::BAD_REQUEST,
            "rename needs \"new_name\" — the name this group should have afterwards.",
            None,
        );
    }

    let Some(path) = api.running.source.as_deref() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file to write: a group belongs in a file, so start the \
             daemon from one, or edit the file yourself and use POST /api/config/apply",
            None,
        );
    };
    let base = match (req.base_toml.as_deref(), disk_text(&api)) {
        (Some(t), _) => t.to_owned(),
        (None, Some(t)) => t,
        (None, None) => match api.running_text.as_deref() {
            Some(t) => t.to_owned(),
            None => {
                return error(
                    StatusCode::CONFLICT,
                    "this run has no config file to write: a group belongs in a file",
                    None,
                )
            }
        },
    };
    // The base has to parse before any value rule, for the reason advert_api
    // learned: a browser tab holding a stale draft must read as a parse refusal,
    // not as permission to overwrite the operator who edited the file by hand.
    let (cfg, _) = match check(&base) {
        Ok(ok) => ok,
        Err(e) => {
            return error(
                StatusCode::CONFLICT,
                format!(
                    "the base cannot be edited because it does not parse as a config ({}) — \
                     fix it, or POST the text to edit as base_toml",
                    one_line(&e)
                ),
                Some("base_unparsable"),
            )
        }
    };

    let mut plans = groups_of(&cfg);
    // The plan the action wrote, for the answer's own summary. Filled by every
    // arm that has one — `rename`/`remove` carry the plan they touched so the
    // page can show what a switch would have done; nothing is derived from it.
    // Filled by every arm that has one: the plan the action wrote (or, for the
    // two name actions, the plan it left alone). `note_for` spells the count in
    // the answer's own words, so it is read rather than merely stored.
    let mut drafts: Vec<SlotDraft> = Vec::new();
    debug_assert!(drafts.is_empty(), "no earlier value to lose");
    let new = match action {
        Action::Save | Action::Capture => {
            let mut slots = match req.slots.as_ref() {
                Some(d) if action == Action::Save => d.clone(),
                // `capture` stores what the file runs *now* — the plan the
                // operator has just tuned. A `save` with no slots was refused
                // above, so the fallback arm is `capture` only.
                _ => cfg.scan_plan().into_iter().map(SlotDraft::from).collect(),
            };
            canonicalise(&mut slots);
            drafts = slots.clone();
            match plans.iter_mut().find(|p| p.name == name) {
                Some(p) => p.slots = slots,
                None => plans.push(NamedPlan {
                    name: name.clone(),
                    slots,
                }),
            }
            match rewrite_groups(&base, &plans, Some(&cfg)) {
                Ok(t) => t,
                Err(e) => return error(StatusCode::CONFLICT, e, None),
            }
        }
        Action::Rename => {
            let want = new_name.clone().expect("checked above");
            let Some(at) = plans.iter().position(|p| p.name == name) else {
                return no_such_group(&name, &plans);
            };
            if plans.iter().any(|p| p.name == want) {
                return error(
                    StatusCode::CONFLICT,
                    format!(
                        "a group named {want:?} already exists — a group is addressed by \
                         name, and two with one name could not be switched to"
                    ),
                    Some("group_exists"),
                );
            }
            drafts = plans[at].slots.clone();
            plans[at].name = want;
            match rewrite_groups(&base, &plans, Some(&cfg)) {
                Ok(t) => t,
                Err(e) => return error(StatusCode::CONFLICT, e, None),
            }
        }
        Action::Remove => {
            let Some(at) = plans.iter().position(|p| p.name == name) else {
                return no_such_group(&name, &plans);
            };
            drafts = plans[at].slots.clone();
            plans.remove(at);
            match rewrite_groups(&base, &plans, Some(&cfg)) {
                Ok(t) => t,
                Err(e) => return error(StatusCode::CONFLICT, e, None),
            }
        }
        Action::Activate => {
            let Some(found) = cfg.slot_group(&name) else {
                return no_such_group(&name, &plans);
            };
            drafts = found.slots.iter().map(SlotDraft::from).collect();
            // The switch itself: the live region becomes the group's plan, whole.
            match rewrite_slots(&base, &drafts) {
                Ok(t) => t,
                Err(e) => return error(StatusCode::CONFLICT, e, None),
            }
        }
    };

    let (changed, diff) = unified_diff(&base, &new);
    let (candidate, mut warnings) = match check(&new) {
        Ok(ok) => ok,
        Err(e) => {
            // The text to fix travels with the complaint, as everywhere else in
            // this API: a refusal the operator cannot read is a dead end.
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": e,
                    "changed": changed,
                    "new_toml": new,
                    "diff": diff,
                })),
            )
                .into_response();
        }
    };
    if cfg.is_fabric() {
        warnings.push(match action {
            Action::Activate => "this is a [[radios]] fabric run: activating a group replaces \
                                 every radio's slots at once, so the plan must name the radios \
                                 it belongs to"
                .to_string(),
            _ => "this is a [[radios]] fabric run: a group is one plan for every radio, so its \
                 slots should carry radio = \"\u{2026}\" where they belong to a board"
                .to_string(),
        });
    }

    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match write_toml(std::path::Path::new(path), &new, previous) {
        Ok(r) => r,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e, None),
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }

    let matches = match api.running_text.as_deref() {
        Some(t) => json!(t == new),
        None => Value::Null,
    };
    let restart_required = match api.running_text.as_deref() {
        // Nothing moved and the run is armed from exactly this text: no restart to
        // ask for. Anything else — a moved plan, or a file already ahead of the
        // run — needs one.
        Some(t) => changed || t != new,
        None => true,
    };
    let note = note_for(action, &name, new_name.as_deref(), drafts.len(), changed);

    // What the file's plan is afterwards, for `activate`: the same rows the slot
    // editor answers, so the page can show the new cycle without a second round
    // trip. Any other action leaves the plan alone, so it answers `null`.
    let live = if action == Action::Activate {
        let plan: Vec<&Slot> = candidate.scan_plan();
        json!({
            "slots": plan.iter().map(|s| SlotDraft::from(*s)).collect::<Vec<_>>(),
            "view": slot_view(&plan, Some(&candidate)),
            "cycle_ms": crate::coverage::coverage(&plan, DWELL_FRAME_BYTES).cycle_ms,
        })
    } else {
        Value::Null
    };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "action": action.as_str(),
                "name": name,
                "written": report.written,
                "backup": report.backup,
                "changed": changed,
                "restart_required": restart_required,
                "matches_running": matches,
                "groups": plans.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
                "live": live,
                "new_toml": new,
                "diff": diff,
                "warnings": warnings,
                "note": note,
            }
        })),
    )
        .into_response()
}

/// What the action did, in the answer's own words — including the case where
/// nothing moved, because "I wrote your file" and "your file already said this"
/// are different facts and the operator has to be able to tell them apart.
fn note_for(
    action: Action,
    name: &str,
    new_name: Option<&str>,
    slots: usize,
    changed: bool,
) -> String {
    if !changed {
        return match action {
            Action::Activate => format!(
                "the file already runs {name:?}: nothing moved, and the run keeps the plan it \
                 armed with"
            ),
            _ => format!(
                "the file already said this about {name:?}: nothing moved, and the run keeps \
                 the plan it armed with"
            ),
        };
    }
    match action {
        Action::Save => format!(
            "{name:?} now holds {slots} slot(s) in the file; the run keeps scanning what it \
             armed with until it restarts"
        ),
        Action::Capture => format!(
            "the plan the file runs ({slots} slot(s)) is stored as {name:?}; the run is \
             unchanged"
        ),
        Action::Activate => format!(
            "the file's scan plan is now {name:?} ({slots} slot(s)) — restart to arm it, the \
             scan loop owns the radio"
        ),
        Action::Rename => format!(
            "the group is {:?} now; its slots moved with it and the live plan did not",
            new_name.unwrap_or(name)
        ),
        Action::Remove => format!(
            "{name:?} is gone from the file; the live plan is untouched, so this write \
             changes nothing the run scans"
        ),
    }
}

fn no_such_group(name: &str, plans: &[NamedPlan]) -> Response {
    let known: Vec<&str> = plans.iter().map(|p| p.name.as_str()).collect();
    error(
        StatusCode::NOT_FOUND,
        format!(
            "no group named {name:?} in this file — it holds {}. A group is created by \
             \"action\": \"save\" with the slots it should hold, or by \"capture\" of the plan \
             the file runs now.",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        ),
        Some("no_such_group"),
    )
}

fn checked_name(raw: &str, what: &str) -> Result<String, (String, Option<&'static str>)> {
    let name = raw.trim();
    if name.is_empty() {
        return Err((
            format!("{what} is empty: a group is addressed by name"),
            Some("bad_name"),
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err((
            format!(
                "{what} is {} characters; {MAX_NAME_CHARS} is the cap",
                name.chars().count()
            ),
            Some("bad_name"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err((
            format!("{what} contains a control character"),
            Some("bad_name"),
        ));
    }
    Ok(name.to_string())
}

/// A `Config` whose scan plan is `slots`, for the derivations that read a plan
/// (`slot_view`, coverage, the role a slot inherits from `[relay]`). A group is
/// not the run's plan, so this is a *view* of the file with the group's slots in
/// the plan's place: nothing else is touched, and nothing here is ever written.
fn plan_config(base: &Config, slots: &[Slot]) -> Config {
    let mut c = base.clone();
    if slots.is_empty() {
        return c;
    }
    let mut v = slots.to_vec();
    c.slot = v.remove(0);
    c.slots = v;
    c
}

/// Rewrite the `[[slot_groups]]` region so it holds exactly `plans`, in order.
///
/// Everything outside the region keeps its bytes. Inside it, a slot key whose
/// value did not move keeps the file's own spelling (the same rule
/// `rewrite_slots` follows, and for the same reason: these configs are written
/// `906_875_000` and `0x1424`, and decimalising them would make every first apply
/// claim changes that were never made). The file's text is matched by position and
/// confirmed by name, so a reordered or renamed group loses the spelling
/// preservation for its keys — a cosmetic diff line, never a wrong value.
///
/// A file with no groups yet gets the region appended at the end, which is also
/// where TOML would put it: the slot region stays contiguous either way, because
/// `[[slot_groups]]` is a header the slot scan stops at.
fn rewrite_groups(text: &str, plans: &[NamedPlan], old: Option<&Config>) -> Result<String, String> {
    let region = region_of(text, is_group_header, REGION)?;
    let lines: Vec<&str> = text.split('\n').collect();
    let raws = region
        .as_ref()
        .map(|r| block_key_text(&lines[r.clone()], is_group_header))
        .unwrap_or_default();
    let body = render_groups(plans, old, &raws);

    let joined = match region {
        Some(r) => {
            let mut out: Vec<String> = lines[..r.start].iter().map(|l| l.to_string()).collect();
            // `render_groups` ends its last block with a newline and the join
            // supplies the one between the region and the tail: leaving both in
            // puts a blank line in the file that was not there, and makes saving
            // the same group twice not a no-op.
            out.push(body.trim_end_matches('\n').to_string());
            out.extend(lines[r.end..].iter().map(|l| l.to_string()));
            out.join("\n")
        }
        None => {
            let mut out = text.trim_end_matches('\n').to_string();
            out.push_str("\n\n");
            out.push_str(&body);
            out
        }
    };
    if joined.parse::<toml_edit::DocumentMut>().is_err() {
        return Err(format!(
            "rewriting {REGION} produced a file TOML cannot parse — edit the file by hand and \
             use POST /api/config/apply"
        ));
    }
    Ok(joined)
}

/// The region's text: one `[[slot_groups]]` block per plan, each slot a
/// `[[slot_groups.slots]]` sub-block, keys rendered by the shared slot renderer.
fn render_groups(
    plans: &[NamedPlan],
    old: Option<&Config>,
    raws: &[std::collections::BTreeMap<String, String>],
) -> String {
    let mut out = String::new();
    // `block_key_text` yields one map per block in file order, and a group is
    // 1 + N blocks (its own header, then one per slot), so the cursor walks the
    // old region in the same shape the renderer writes the new one.
    let mut at = 0usize;
    for (i, g) in plans.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str("[[slot_groups]]\n");
        out.push_str(&format!("name = {}\n", quoted(&g.name)));
        at += 1;
        let prev_group = old.and_then(|c| c.slot_group(&g.name));
        for (j, d) in g.slots.iter().enumerate() {
            out.push('\n');
            out.push_str("[[slot_groups.slots]]\n");
            let prev = prev_group
                .and_then(|p| p.slots.get(j))
                .filter(|s| s.name == d.name);
            let raw = if prev.is_some() { raws.get(at) } else { None };
            at += 1;
            render_slot_keys(&mut out, d, prev, raw);
        }
    }
    out
}

/// The flat error envelope every refusal here uses, with the same
/// machine-readable `code` half the other config routes have.
fn error(status: StatusCode, msg: impl Into<String>, code: Option<&'static str>) -> Response {
    let mut body = json!({"ok": false, "error": msg.into()});
    if let Some(c) = code {
        body["code"] = json!(c);
    }
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Shared;
    use crate::web::router;
    use axum::body::to_bytes;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// The bench's two airs, in a file: a run with a file to write is the only
    /// shape in which a group can exist.
    const BASE: &str = r#"
[device]
name = "web-bench"

[radio]
backend = "sim"
[radio.sim]
medium = "groups-test"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906_875_000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910_525_000
bw_khz = 62
sf = 7
cr = 5

[relay]
role = "client"
"#;

    struct Run {
        path: std::path::PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let dir = std::path::PathBuf::from("/tmp/opencode");
            let dir = if dir.is_dir() {
                dir
            } else {
                std::env::temp_dir()
            };
            let path = dir.join(format!(
                "rr-groups-{}-{}.toml",
                std::process::id(),
                RUNS.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::write(&path, text).expect("write the config file");
            Self { path }
        }

        fn api(&self) -> Arc<Api> {
            let cfg = crate::config::load(&self.path).expect("the file loads and validates");
            let shared = Arc::new(Shared::new("web", vec![]));
            shared.set_monitor(false);
            Arc::new(Api::new(shared, &cfg, None))
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read the file back")
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(format!("{}.bak", self.path.display()));
        }
    }

    async fn post(api: Arc<Api>, body: &str) -> (StatusCode, Value) {
        let res = router(api)
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/config/groups")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("the body collects");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(api: Arc<Api>) -> (StatusCode, Value) {
        let res = router(api)
            .oneshot(
                Request::builder()
                    .uri("/api/config/groups")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("the body collects");
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    const EVENING: &str = r#"{"action":"save","name":"evening","slots":[
        {"name":"longfast","protocol":"meshtastic","freq_hz":906875000,"bw_khz":250,"sf":11,"cr":5},
        {"name":"mc-sf7","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5}
    ]}"#;

    /// The round trip a UI does: save a plan, read it back with the numbers it
    /// would produce, and see that the run has not been retuned by it.
    #[tokio::test]
    async fn a_saved_group_round_trips_and_answers_its_own_numbers() {
        let run = Run::new(BASE);
        let (status, v) = post(run.api(), EVENING).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], true);
        assert_eq!(d["restart_required"], true, "a group is a file write");
        assert_eq!(
            d["matches_running"], false,
            "the run is still armed with the old plan"
        );
        assert_eq!(d["groups"].as_array().unwrap().len(), 1);
        assert!(d["note"].as_str().unwrap().contains("restarts"), "{d}");

        let written = run.text();
        assert!(written.contains("[[slot_groups]]"), "{written}");
        assert!(written.contains("[[slot_groups.slots]]"), "{written}");
        assert!(written.contains("\"evening\""), "{written}");
        // The rest of the file is untouched: the plan and the policy tables are
        // still there, because the write is a region splice, not a re-serialise.
        assert!(written.contains("[relay]"), "{written}");
        assert!(written.contains("role = \"client\""), "{written}");
        assert!(written.contains("medium = \"groups-test\""), "{written}");

        let (status, v) = get(run.api()).await;
        assert_eq!(status, StatusCode::OK);
        let g = &v["data"]["groups"][0];
        assert_eq!(g["name"], "evening");
        assert_eq!(g["slots"].as_array().unwrap().len(), 2);
        assert_eq!(g["view"].as_array().unwrap().len(), 2);
        assert!(g["cycle_ms"].as_u64().unwrap() > 0);
        assert_eq!(
            g["matches_file"], false,
            "the file still runs the other plan"
        );
        assert_eq!(g["matches_running"], false);
        // The per-slot rows carry what the banner prints, so the operator can see
        // what switching would cost before doing it.
        assert!(g["view"][0]["effective"]["dwell_ms"].as_u64().unwrap() > 0);
        assert!(
            g["view"][0]["effective"]["dwell_ms"].as_u64().unwrap() > 0,
            "{}",
            g["view"][0]
        );
        assert!(
            g["view"][0]["effective"]["coverage_pct"].is_number(),
            "{}",
            g["view"][0]
        );
        assert_eq!(v["data"]["live"]["slots"].as_array().unwrap().len(), 2);
        assert_eq!(v["data"]["live"]["slots"][0]["name"], "longfast");
    }

    /// Saving the same plan again is a byte-for-byte no-op — the rule every
    /// editor in this codebase has, and the one that makes "apply" safe to press
    /// twice.
    #[tokio::test]
    async fn saving_a_group_that_already_said_this_changes_nothing() {
        let run = Run::new(BASE);
        let (status, _) = post(run.api(), EVENING).await;
        assert_eq!(status, StatusCode::OK);
        let before = run.text();
        let (status, v) = post(run.api(), EVENING).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false);
        assert_eq!(
            v["data"]["restart_required"], false,
            "nothing moved to restart into"
        );
        assert_eq!(v["data"]["diff"], "");
        assert!(
            v["data"]["note"].as_str().unwrap().contains("already"),
            "{}",
            v["data"]
        );
        assert_eq!(run.text(), before, "the file is byte-identical");
    }

    /// The switch itself: the live region becomes the group's plan, whole, and
    /// everything that is not a slot keeps its bytes. The answer carries the new
    /// plan's rows so the page can show the cycle without a second round trip.
    #[tokio::test]
    async fn activating_a_group_replaces_the_live_plan_and_nothing_else() {
        let run = Run::new(BASE);
        // A group that is a different plan: one slot, MeshCore only.
        let (status, _) = post(
            run.api(),
            r#"{"action":"save","name":"mc-only","slots":[
                {"name":"mc-sf7","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5,"dwell_ms":1200}
            ]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let before = run.text();

        let (status, v) = post(run.api(), r#"{"action":"activate","name":"mc-only"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["restart_required"], true);
        assert_eq!(v["data"]["matches_running"], false);
        assert_eq!(v["data"]["live"]["slots"].as_array().unwrap().len(), 1);
        assert_eq!(v["data"]["live"]["slots"][0]["name"], "mc-sf7");
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap()
                .contains("restart to arm"),
            "{}",
            v["data"]
        );

        let after = run.text();
        // The primary slot is now the group's first slot, and the second slot of
        // the old plan is gone — replaced, not merged.
        let cfg: Config = toml::from_str(&after).expect("the written file parses");
        assert_eq!(cfg.slot.name, "mc-sf7");
        assert_eq!(cfg.slot.protocol, "meshcore");
        assert_eq!(cfg.slot.dwell_ms, Some(1200));
        assert!(
            cfg.slots.is_empty(),
            "the old plan's extra slot survived: {after}"
        );
        assert_eq!(cfg.slot_groups.len(), 1, "the group is still stored");
        // Everything outside the two regions is byte-identical.
        let keep = |t: &str| -> Vec<String> {
            t.lines()
                .filter(|l| {
                    !l.starts_with("[[slot_groups")
                        && !l.starts_with("[slot]")
                        && !l.starts_with("[[slots]]")
                        && !l.is_empty()
                        && !l.starts_with("name = \"longfast\"")
                        && !l.starts_with("name = \"meshcore-us\"")
                        && !l.starts_with("name = \"mc-sf7\"")
                        && !l.starts_with("protocol")
                        && !l.starts_with("freq_hz")
                        && !l.starts_with("bw_khz")
                        && !l.starts_with("sf =")
                        && !l.starts_with("cr =")
                        && !l.starts_with("dwell_ms")
                })
                .map(String::from)
                .collect()
        };
        assert_eq!(
            keep(&before),
            keep(&after),
            "the write touched a non-slot line"
        );
    }

    /// `capture` is the way a group gets *created* from a run the operator has
    /// just tuned, without them retyping thirteen keys per slot.
    #[tokio::test]
    async fn capture_stores_the_plan_the_file_runs() {
        let run = Run::new(BASE);
        let (status, v) = post(run.api(), r#"{"action":"capture","name":"as-shipped"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        // The live plan is unchanged by a capture — it is a copy, not a switch.
        assert!(v["data"]["live"].is_null());

        let (status, v) = get(run.api()).await;
        assert_eq!(status, StatusCode::OK);
        let g = &v["data"]["groups"][0];
        assert_eq!(g["name"], "as-shipped");
        assert_eq!(
            g["matches_file"], true,
            "a capture copies the file's own plan"
        );
        assert_eq!(g["matches_running"], true);
        assert_eq!(g["slots"].as_array().unwrap().len(), 2);
        assert_eq!(g["slots"][1]["name"], "meshcore-us");
    }

    /// A group holding a MeshCore slot on Meshtastic's sync word is fact 30
    /// waiting for activation day, so `Config::validate` refuses the candidate —
    /// and the refusal carries the text to fix and leaves the file alone.
    #[tokio::test]
    async fn a_deaf_slot_in_a_group_is_refused_and_the_file_is_untouched() {
        let run = Run::new(BASE);
        let before = run.text();
        let (status, v) = post(
            run.api(),
            r#"{"action":"save","name":"broken","slots":[
                {"name":"mc","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5,"sync_word":9396}
            ]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("0x24B4"),
            "the refusal names the word to remove: {v}"
        );
        assert!(v["new_toml"].as_str().unwrap().contains("[[slot_groups]]"));
        assert!(!v["diff"].as_str().unwrap().is_empty());
        assert_eq!(run.text(), before, "a refusal never writes");
    }

    #[tokio::test]
    async fn rename_moves_the_name_and_refuses_a_taken_one() {
        let run = Run::new(BASE);
        post(run.api(), EVENING).await;
        post(
            run.api(),
            r#"{"action":"save","name":"night","slots":[
                {"name":"mc","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5}
            ]}"#,
        )
        .await;

        let (status, v) = post(
            run.api(),
            r#"{"action":"rename","name":"evening","new_name":"night"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "group_exists");
        assert!(run.text().contains("\"evening\""), "a refusal never writes");

        let (status, v) = post(
            run.api(),
            r#"{"action":"rename","name":"evening","new_name":"  late  "}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        let (status, v) = get(run.api()).await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = v["data"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["late", "night"], "trimmed, and in file order");
        // The slots moved with the name: `late` still has two of them.
        assert_eq!(v["data"]["groups"][0]["slots"].as_array().unwrap().len(), 2);
    }

    /// Removing the last group takes the region with it: a file left holding an
    /// empty `[[slot_groups]]` array is a shape TOML cannot even spell.
    #[tokio::test]
    async fn remove_drops_the_group_and_the_region_when_it_was_the_last() {
        let run = Run::new(BASE);
        post(run.api(), EVENING).await;
        let (status, v) = post(run.api(), r#"{"action":"remove","name":"evening"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["groups"].as_array().unwrap().len(), 0);
        assert!(
            v["data"]["live"].is_null(),
            "a remove never changes the plan"
        );
        let after = run.text();
        assert!(!after.contains("[[slot_groups"), "{after}");
        let cfg: Config = toml::from_str(&after).expect("the file still parses");
        assert_eq!(cfg.slot.name, "longfast", "the live plan is untouched");
        assert!(cfg.slot_groups.is_empty());

        let (status, v) = post(run.api(), r#"{"action":"remove","name":"evening"}"#).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
        assert_eq!(v["code"], "no_such_group");
        assert!(v["error"].as_str().unwrap().contains("none"), "{v}");
    }

    /// A group is addressed by name, so a name nothing holds is a 404 that says
    /// what the file does hold and how one is made — not a silent no-op.
    #[tokio::test]
    async fn an_unknown_group_names_what_the_file_does_hold() {
        let run = Run::new(BASE);
        post(
            run.api(),
            r#"{"action":"save","name":"night","slots":[
                {"name":"mc","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5}
            ]}"#,
        )
        .await;
        for action in ["activate", "rename", "remove"] {
            let body = format!(r#"{{"action":"{action}","name":"nope","new_name":"x"}}"#);
            let (status, v) = post(run.api(), &body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{action}: {v}");
            assert_eq!(v["code"], "no_such_group");
            assert!(v["error"].as_str().unwrap().contains("night"), "{v}");
        }
    }

    /// The structural refusals come before anything needs a file, and a file with
    /// no groups yet is answered with the way to make one.
    #[tokio::test]
    async fn the_empty_file_says_how_to_start_and_save_needs_slots() {
        let run = Run::new(BASE);
        let (status, v) = get(run.api()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["groups"].as_array().unwrap().len(), 0);
        assert!(v["data"]["hint"].as_str().unwrap().contains("capture"));
        assert_eq!(v["data"]["rewritable"], true);

        let (status, v) = post(run.api(), r#"{"name":"empty"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["code"], "no_slots");

        let (status, v) = post(run.api(), r#"{"action":"save","name":"","slots":[]}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["code"], "bad_name");

        let (status, v) = post(run.api(), r#"{"action":"frobnicate","name":"x"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["code"], "bad_action");

        let (status, v) = post(run.api(), r#"{"action":"rename","name":"x"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("new_name"), "{v}");
    }

    /// A run with no config file has nothing to store a group in. The answer says
    /// so instead of writing somewhere surprising.
    #[tokio::test]
    async fn a_run_with_no_file_cannot_have_groups() {
        let c: Config = toml::from_str(BASE).unwrap();
        let shared = Arc::new(Shared::new("web", vec![]));
        let api = Arc::new(Api::new(shared, &c, None));
        let (status, v) = post(api.clone(), EVENING).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("no config file"),
            "{v}"
        );
        // Reading still works: the plan is real, there are just no groups.
        let (status, v) = get(api).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["rewritable"], false);
        assert_eq!(v["data"]["groups"].as_array().unwrap().len(), 0);
    }

    /// A base that does not parse is refused before any value rule, so a stale
    /// tab's draft cannot overwrite the operator who broke the file by hand — and
    /// the message quotes the parser.
    #[tokio::test]
    async fn a_base_that_no_longer_parses_is_refused_before_anything_else() {
        let run = Run::new(BASE);
        let (status, v) = post(
            run.api(),
            r#"{"action":"save","name":"x","base_toml":"[slot]\nname = \nbroken","slots":[
                {"name":"a","protocol":"meshtastic","freq_hz":906875000,"bw_khz":250,"sf":11,"cr":5}
            ]}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "base_unparsable");
        assert!(run.text().contains("[relay]"), "the file is untouched");
    }

    /// The file's own spelling survives: a group saved from a plan whose numbers
    /// the file already spelled `906_875_000` keeps that text, so re-saving a
    /// group that came from the file is a no-op rather than a wall of diff.
    #[tokio::test]
    async fn a_group_captured_from_the_file_re_saves_as_a_no_op() {
        let run = Run::new(BASE);
        let (status, _) = post(run.api(), r#"{"action":"capture","name":"as-shipped"}"#).await;
        assert_eq!(status, StatusCode::OK);
        let before = run.text();
        // The captured group's drafts, posted straight back as a `save`.
        let (_, v) = get(run.api()).await;
        let slots = serde_json::to_string(&v["data"]["groups"][0]["slots"]).unwrap();
        let body = format!(r#"{{"action":"save","name":"as-shipped","slots":{slots}}}"#);
        let (status, v) = post(run.api(), &body).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "diff:\n{}", v["data"]["diff"]);
        assert_eq!(run.text(), before);
    }

    /// The renderer and the parser agree on the shape: what `render_groups`
    /// writes, `Config` reads back as the same plan — including the optional keys
    /// a draft leaves absent, which must stay absent so they keep deriving.
    #[test]
    fn the_written_region_parses_back_to_the_same_plan() {
        let drafts: Vec<SlotDraft> = serde_json::from_str(
            r#"[{"name":"a","protocol":"meshtastic","freq_hz":906875000,"bw_khz":250,"sf":11,"cr":5,"role":"Router-Late"},
                {"name":"b","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5,"dwell_ms":1500}]"#,
        )
        .unwrap();
        let plans = vec![NamedPlan {
            name: "evening".into(),
            slots: drafts.clone(),
        }];
        let text = rewrite_groups(BASE, &plans, None).expect("renders");
        let cfg: Config = toml::from_str(&text).expect("parses");
        assert_eq!(cfg.slot_groups.len(), 1);
        assert_eq!(cfg.slot_groups[0].name, "evening");
        assert_eq!(cfg.slot_groups[0].slots.len(), 2);
        assert_eq!(cfg.slot_groups[0].slots[1].dwell_ms, Some(1500));
        // The live plan is untouched by a group write, and the group's slots are
        // ordinary slots: the role is kept as sent (normalisation is the plan
        // writer's job, and `canonicalise` is what does it on the way in).
        assert_eq!(
            cfg.slot_groups[0].slots[0].role.as_deref(),
            Some("Router-Late")
        );
        assert_eq!(cfg.slot.name, "longfast");

        let mut canonical = drafts;
        canonicalise(&mut canonical);
        assert_eq!(
            canonical[0].role.as_deref(),
            Some("router_late"),
            "and the route canonicalises it"
        );
    }

    /// A file whose slot blocks are split by another table is refused rather than
    /// half-rewritten — the same rule the slot editor has, reached through the
    /// shared region scanner, and graded here because `activate` is the caller.
    #[tokio::test]
    async fn a_split_slot_plan_is_refused_not_half_rewritten() {
        // `[relay]` moved *between* the two slot blocks, which is the shape the
        // region scanner refuses: rewriting the slot plan would strand the later
        // block behind a table nobody edited.
        let split = BASE
            .replace("\n[relay]\nrole = \"client\"\n", "")
            .replace("[[slots]]", "[relay]\nrole = \"client\"\n\n[[slots]]");
        let run = Run::new(&split);
        post(
            run.api(),
            r#"{"action":"save","name":"mc-only","slots":[
                {"name":"mc","protocol":"meshcore","freq_hz":910525000,"bw_khz":62,"sf":7,"cr":5}
            ]}"#,
        )
        .await;
        let before = run.text();
        let (status, v) = post(run.api(), r#"{"action":"activate","name":"mc-only"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("not contiguous"),
            "{v}"
        );
        assert_eq!(run.text(), before);
    }
}
