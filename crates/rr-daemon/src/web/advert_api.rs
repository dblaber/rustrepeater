//! `POST /api/config/adverts` and `POST /api/config/nodeinfo` — the two
//! scheduled broadcasts, switched from the dashboard.
//!
//! Both tables are the same shape of feature — an opt-in, timer-driven transmit
//! of a signed frame that identifies *this* radio — so they share one module, one
//! body shape and one set of rules. `[mc_advertise]` puts a signed MeshCore
//! advert on air (fact 23: the only MeshCore TX a peer can attribute to us);
//! `[nodeinfo]` puts a signed Meshtastic `NODEINFO_APP` broadcast on air, which
//! is what makes this node appear in a Meshtastic app with a name instead of an
//! anonymous `!hex`. Neither exists unless the operator turns it on, and both
//! take a key *path* rather than a key — which is why this module may read and
//! write the file and still never serve a secret.
//!
//! ## The rules these two routes obey
//!
//! * **The scan loop owns the radio.** Nothing here touches `engine` or a
//!   `TxQueue`: this writes a file and answers `restart_required`, exactly like
//!   `/api/config/slots` and `/api/config/channels`. A schedule started mid-run
//!   would be a second owner of the transmit path, and the advert and nodeinfo
//!   schedulers keep state (`last_ts` must be strictly increasing, fact 23) that
//!   a mid-run start would silently reset. The one thing it does park on `Shared`
//!   is the cooperative reload a write that moved the file implies
//!   (`config_api::park_reload`): a request the loop acts on at its own exit,
//!   after the state flush, which is not a second hand on the transmit path.
//!   `restart: false` declines it, for a caller staging several writes.
//! * **The file on disk is the base**, not `api.running_text` — `apply` writes
//!   and never reloads, so the two can disagree, and the file is the one about to
//!   be overwritten (`slots_api::disk_text`; the same reasoning is in
//!   `channels_api`).
//! * **`Config::validate` is the referee.** The candidate goes through
//!   `config_api::check`, so a MeshCore advert with no MeshCore slot, a nodeinfo
//!   aimed at a MeshCore slot (fact 30 — that one leaves the frame on a sync word
//!   no Meshtastic node can receive), an interval below its floor and a `slot`
//!   that names nothing are refused here the way they are refused at startup. A
//!   refusal is a 400 that still carries `new_toml` and the diff, because that is
//!   the text the operator has to fix, and it leaves the file byte-identical.
//! * **One write path.** `config_api::write_toml` owns the `.bak`, the file mode
//!   and the single rename. Nothing in this module opens the config itself.
//! * **No endpoint serves a key.** `key` here is a filesystem path — the reason
//!   `[mc_advertise] key` is deliberately not in `channels_api::SECRET_HINTS` —
//!   and it is served back so the operator can see where the identity lives. The
//!   *values* of the document's real secrets are scrubbed out of `new_toml` and
//!   `diff` by `channels_api::scrub`, because an appended block lands at the end
//!   of the file, where a `[channel]` table written last has its `psk_b64` line
//!   inside the diff's three context lines: without scrubbing, turning on an
//!   advert would print the PSK.
//!
//! ## Why `[web] key_edits` does not gate these routes
//!
//! `channels_api` refuses a non-loopback peer because a PSK typed into a browser
//! crosses the wire in cleartext. Nothing here crosses the wire that is a secret:
//! a name, an interval, a slot name, a path. The admin password gates the write,
//! which is the same bar `POST /api/config/apply` already holds — and that route
//! can rewrite the whole document, keys included. A stricter gate here would make
//! the dashboard inconsistent, not the config safer.
//!
//! ## What is deliberately missing
//!
//! There is no `action = "remove"`. These tables' schedules live in `[state]`'s
//! file and their identity seeds beside it; deleting the block would leave both
//! behind and lose the operator's name and interval with them. `disable` says
//! what it means — `enabled = false`, everything else kept — and deleting a block
//! from one's own file is what `/api/config/apply` is for.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use toml_edit::{DocumentMut, Item, Table, Value as Tv};

use super::channels_api::{scrub, secrets_in};
use super::config_api::{check, park_reload, restart_note, summary, write_toml};
use super::slots_api::{disk_text, unified_diff};
use super::Api;
// `MAX_INTERVAL_S` lives in `config` beside the floors, so the `interval_max_s`
// this module publishes and the ceiling this route refuses cannot drift apart.
// `BROADCAST_MIN_PICKER_S` is the dashboard's offered minimum; the floors below
// are what the routes themselves accept, and `summary` serves the picker's.
use crate::config::{Config, ADVERT_MIN_INTERVAL_S, MAX_INTERVAL_S, NODEINFO_MIN_INTERVAL_S};

/// Which of the two tables a request is about. Chosen by the route, never by the
/// body: one route per table is what lets each one's messages name its own keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// `[mc_advertise]` — signed MeshCore adverts.
    McAdvertise,
    /// `[nodeinfo]` — signed Meshtastic `NODEINFO_APP` broadcasts.
    NodeInfo,
    /// `[position]` — a fixed position, broadcast as Meshtastic `POSITION_APP`
    /// and folded into the MeshCore advert.
    Position,
}

impl Target {
    /// The TOML table this target writes, and the key `config_api::summary`
    /// answers the same table under.
    fn table(self) -> &'static str {
        match self {
            Self::McAdvertise => "mc_advertise",
            Self::NodeInfo => "nodeinfo",
            Self::Position => "position",
        }
    }

    /// The route a client must use instead for a field this table has no idea
    /// what to do with (`name` vs `long_name`).
    fn other_route(self) -> &'static str {
        match self {
            Self::McAdvertise => "/api/config/nodeinfo",
            Self::NodeInfo => "/api/config/adverts",
            // The position's two neighbours are the identity broadcasts; the
            // only route it shares a table with is neither, so name the other
            // two so a mixed-up client learns where each field belongs.
            Self::Position => "/api/config/adverts | /api/config/nodeinfo",
        }
    }

    /// The floor **this route** accepts — not what the dashboard offers.
    /// `config_api::summary` serves `BROADCAST_MIN_PICKER_S.max(this)` as
    /// `interval_min_s`, so the picker never offers a value the route refuses,
    /// while a hand-written or scripted body keeps the lower floor: the bench's
    /// 900 s advert cadence is below the picker's 3 h and above this 60 s.
    fn min_interval(self) -> u64 {
        match self {
            Self::McAdvertise => ADVERT_MIN_INTERVAL_S,
            Self::NodeInfo => NODEINFO_MIN_INTERVAL_S,
            // A fixed position never moves, and firmware raises its effective
            // interval to the stationary floor (`PositionModule.cpp:589-598`).
            // Refusing anything under that would refuse the floor itself, so
            // the minimum this route accepts is 1 and the number the file
            // states is lifted to the floor by `effective_interval_s`.
            Self::Position => 1,
        }
    }

    /// What the table's own `Default` says, so the refusal of an out-of-range
    /// interval can point at the value the file would have used. **One cadence
    /// for all three** — an advert, a nodeinfo and a position are all identity
    /// payloads, and twelve hours is the default the operator asked for, not three
    /// numbers an editor would have to remember. Read out of `Default` rather than
    /// restated here, so a message cannot drift from what `Config` actually arms;
    /// `the_api_named_default_is_the_config_default` pins that they agree.
    fn default_interval(self) -> u64 {
        use crate::config::{FixedPosition, McAdvertise, NodeInfo};
        match self {
            Self::McAdvertise => McAdvertise::default().interval_s,
            Self::NodeInfo => NodeInfo::default().interval_s,
            Self::Position => FixedPosition::default().interval_s,
        }
    }

    /// The table's own spelling, for messages.
    fn label(self) -> &'static str {
        match self {
            Self::McAdvertise => "[mc_advertise]",
            Self::NodeInfo => "[nodeinfo]",
            Self::Position => "[position]",
        }
    }

    /// The protocol the schedule's frames go out on, for the message that
    /// refuses a slot of the other kind.
    fn protocol(self) -> &'static str {
        match self {
            Self::McAdvertise => "meshcore",
            Self::NodeInfo => "meshtastic",
            // The position's frame is Meshtastic air; its MeshCore half is the
            // advert, so this is the protocol whose slot carries the timer.
            Self::Position => "meshtastic",
        }
    }

    /// The fields this route accepts, for the two messages that have to enumerate
    /// them. One list per table, so the error and the code cannot drift.
    fn fields(self) -> &'static str {
        match self {
            Self::McAdvertise => "`enabled`, `interval_s`, `name`, `slot`, `key`",
            Self::NodeInfo => "`enabled`, `interval_s`, `long_name`, `short_name`, `slot`, `key`",
            Self::Position => {
                "`enabled`, `lat`, `lon`, `alt_m`, `interval_s`, `precision_bits`, `slot`"
            }
        }
    }
}

/// The actions `action` accepts. `set` is the default — the same convention
/// `POST /api/config/channels` uses, and what keeps a body that only names values
/// working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// `enabled = true`, nothing else.
    Enable,
    /// `enabled = false`, nothing else.
    Disable,
    /// Write whichever of the named fields the body carried.
    Set,
}

const ACTIONS: [&str; 3] = ["enable", "disable", "set"];

impl Action {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            "set" => Some(Self::Set),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Set => "set",
        }
    }

    /// The operator-facing consequence, for the note that follows a write.
    ///
    /// The words are the operator's, not the scheduler's: "the schedule" is a
    /// word for this codebase, and the 2026-12-11 round of operator feedback
    /// was that `restart to stop the schedule — next frame due in 641 s` read
    /// as a contradiction. "Broadcasting" is what the card's own buttons say.
    fn verb(self) -> &'static str {
        match self {
            Self::Enable => "start broadcasting",
            Self::Disable => "stop broadcasting",
            Self::Set => "apply what changed",
        }
    }
}

/// One key this request will write into the table.
struct Edit {
    key: &'static str,
    value: Tv,
    /// The same value as the file will spell it, used to decide whether it
    /// actually moved (see [`action_warnings`]).
    shown: String,
}

/// One body shape for both routes, so a client that hands this route the other
/// route's field gets a sentence naming the right route rather than serde's list
/// of one candidate. The fields are then checked against the target by [`plan`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    interval_s: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    long_name: Option<String>,
    #[serde(default)]
    short_name: Option<String>,
    #[serde(default)]
    slot: Option<String>,
    #[serde(default)]
    key: Option<String>,
    // `[position]`'s own fields. Kept in the one body shape so a client that
    // hands them to the wrong route reads a sentence, not serde's list.
    #[serde(default)]
    lat: Option<f64>,
    #[serde(default)]
    lon: Option<f64>,
    #[serde(default)]
    alt_m: Option<i32>,
    #[serde(default)]
    precision_bits: Option<u32>,
    /// Absent means: reload the run with what was just written. `false` writes
    /// the file and leaves the run alone, for a caller staging several writes.
    #[serde(default = "super::config_api::reload_wanted")]
    restart: bool,
}

/// A refusal that has a status of its own.
enum Refusal {
    /// The body asked for something this route cannot honour: 400, untouched.
    Bad(String),
    /// The request is fine and the file is not: 409, untouched.
    File(String),
}

/// `POST /api/config/adverts` — turn MeshCore adverts on or off, or set the
/// table's values.
pub async fn post_adverts(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    apply_toggle(&api, Target::McAdvertise, body)
}

/// `POST /api/config/nodeinfo` — the same three actions for the signed
/// Meshtastic nodeinfo broadcast.
pub async fn post_nodeinfo(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    apply_toggle(&api, Target::NodeInfo, body)
}

/// `POST /api/config/position` — the fixed position.
///
/// `set` writes whichever of `lat`, `lon`, `alt_m`, `interval_s`,
/// `precision_bits` and `slot` the body named; `enable`/`disable` move
/// `enabled` and nothing else. This route is the one an operator uses from the
/// dashboard's Position card, and it is deliberately not gated by
/// `[web] key_edits`: a coordinate is not a secret, and the table holds no key.
pub async fn post_position(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    apply_toggle(&api, Target::Position, body)
}

/// The whole route, for both tables.
fn apply_toggle(api: &Api, target: Target, body: axum::body::Bytes) -> Response {
    let req: Body = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON with an optional \"action\" ({}) and {}'s own fields \
                     ({}): {e}",
                    ACTIONS.join(" | "),
                    target.label(),
                    target.fields(),
                ),
            )
        }
    };
    let (action, edits) = match plan(target, &req) {
        Ok(ok) => ok,
        // The split is the enum's own contract, not today's reachability: `plan`
        // reads only the body, so what it can refuse is the request (400). Were it
        // ever to learn a rule about the file, that answer must not arrive as a
        // complaint about the caller's JSON.
        Err(Refusal::Bad(msg)) => return error(StatusCode::BAD_REQUEST, msg),
        Err(Refusal::File(msg)) => return error(StatusCode::CONFLICT, msg),
    };

    let Some(path) = api.running.source.as_deref() else {
        return error(
            StatusCode::CONFLICT,
            format!(
                "this run has no config file to write: {} belongs in one — start the \
                     daemon from a file, or use POST /api/config/apply",
                target.label()
            ),
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes the file
    // and never reloads the loop, and the file is the one about to be rewritten.
    let base = match disk_text(api).or_else(|| api.running_text.clone()) {
        Some(text) => text,
        None => {
            return error(
                StatusCode::CONFLICT,
                format!(
                    "this run has no config file to write: {} belongs in a file",
                    target.label()
                ),
            )
        }
    };

    // Which refusal comes first is a decision. A file that no longer parses is the
    // operator's config being broken, and that is true whatever this request asked
    // for, so it is answered before any rule that reads values out of the text —
    // including the "already off" shortcut below, which would otherwise report that
    // a broken file has no `[mc_advertise]` block, and the name rule after it, which
    // would answer a 400 about a field while the real problem is unreadable bytes.
    if let Err(e) = base.parse::<DocumentMut>() {
        return error(
            StatusCode::CONFLICT,
            format!(
                "the file no longer parses ({e}): fix it by hand, or replace it with \
                     POST /api/config/apply"
            ),
        );
    }

    // `disable` on a file with no table is not a change: an absent table *is* the
    // default, which is disabled. Writing `enabled = false` into a file that
    // already means it would report `changed` and ask for a restart over a value
    // that did not move.
    if action == Action::Disable && !has_table(&base, target.table()) {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "data": {
                    "table": target.table(),
                    "action": action.as_str(),
                    "written": Value::Null,
                    "backup": Value::Null,
                    "changed": false,
                    "restart_required": restart_required(api, &base, false),
                    // Nothing was written, so nothing is reloading. The key is in
                    // this answer too, because a payload shape must not depend on
                    // which arm produced it.
                    "restarting": false,
                    "matches_running": matches_running(api, &base),
                    "new_toml": scrub_base(&base),
                    "diff": "",
                    "warnings": [],
                    "note": format!(
                        "already off — the file has no [{}] block",
                        target.table()
                    ),
                    "planned": summary(&api.running)
                        .get(target.table())
                        .cloned()
                        .unwrap_or(Value::Null),
                }
            })),
        )
            .into_response();
    }

    // An enabled `[mc_advertise]` needs a name this radio can put on air: MeshCore
    // drops a nameless advert (`onAdvertRecv`), and `Config::validate` refuses the
    // file for the same reason. Say so **before** building a block, because the
    // alternative is a 400 carrying a half-written `[mc_advertise]` whose only
    // missing key is the one a peer reads first. The remedy is to send `name` with
    // the enable; this route will not invent a name for the air to see.
    let turning_on = action == Action::Enable || req.enabled == Some(true);
    if turning_on && target == Target::McAdvertise {
        let named = req.name.as_deref().is_some_and(|n| !n.trim().is_empty())
            || file_value(&base, target.table(), "name").is_some_and(|n| !n.trim().is_empty());
        if !named {
            return error(
                StatusCode::BAD_REQUEST,
                "MeshCore refuses a nameless advert: send `name`, or put one in \
                     [mc_advertise]. Nothing was written.",
            );
        }
    }

    let new = match rewrite(&base, target, &edits) {
        Ok(text) => text,
        Err(Refusal::File(msg)) => return error(StatusCode::CONFLICT, msg),
        Err(Refusal::Bad(msg)) => return error(StatusCode::BAD_REQUEST, msg),
    };
    let new = new.as_str();
    // Everything secret in either text, longest first. The block being appended
    // lands at the end of the document, where a `[channel]` table written last
    // has its `psk_b64` inside the diff's context lines — so both texts are
    // scrubbed with these values before they leave. The file gets the real bytes.
    let secrets = secrets_in(&base, new);
    let (changed, diff) = unified_diff(&base, new);

    let (cfg, mut warnings) = match check(new) {
        Ok(ok) => ok,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": scrub(&e, &secrets),
                    "changed": changed,
                    "new_toml": scrub(new, &secrets),
                    "diff": scrub(&diff, &secrets),
                })),
            )
                .into_response();
        }
    };
    warnings.extend(action_warnings(target, &base, &cfg, &edits));

    if !changed {
        // Nothing moved: no `.bak`, no write, and nothing new to restart for — and
        // no reload to park either, because a no-op must never cost a radio gap.
        return finish(
            api,
            target,
            action,
            Answer {
                report: None,
                changed,
                restarting: false,
                diff: &diff,
                new,
                cfg: &cfg,
                secrets: &secrets,
                warnings,
            },
        );
    }

    // `write_toml` treats `Some(previous)` as "back this up"; an empty file has
    // nothing to back up, and `check` above is what refuses the result.
    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match write_toml(std::path::Path::new(path), new, previous) {
        Ok(report) => report,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if let Some(w) = report.warning {
        warnings.push(w);
    }
    // A write that moved the file is the operator asking the **run** to change,
    // not only the file, so the reload comes with it: the same request
    // `POST /api/restart` parks, which the loop takes at the top of its next
    // iteration and leaves through its normal exit (state flush, good-bye,
    // re-exec). Parked exactly once, here, after the rename — and `restart:
    // false` is the opt-out for a caller staging several writes behind one
    // reload.
    let restarting = park_reload(api, true, changed, req.restart);
    finish(
        api,
        target,
        action,
        Answer {
            report: Some((&report.written, &report.backup)),
            changed,
            restarting,
            diff: &diff,
            new,
            cfg: &cfg,
            secrets: &secrets,
            warnings,
        },
    )
}

/// Everything [`finish`] needs that is not *which table* and *which action*.
/// Bundled because the two call sites are the written path and the no-op path,
/// and a parameter list this long is where one of them quietly starts meaning
/// something different in the two.
struct Answer<'a> {
    /// `(written, backup)` once there is a write; `None` for a no-op.
    report: Option<(&'a str, &'a str)>,
    changed: bool,
    /// Whether the cooperative reload is parked behind this write. Carried in
    /// rather than worked out here because `finish` is a pure answer builder:
    /// parking belongs to the arm that renamed the file, and a function whose
    /// job is to format an answer must not also be starting a reload.
    restarting: bool,
    diff: &'a str,
    new: &'a str,
    cfg: &'a Config,
    secrets: &'a [String],
    warnings: Vec<String>,
}

/// The consequence of a write, phrased against **this run's** schedule — in one
/// clause, because it is the line under a green checkmark.
///
/// The first version of this sentence said "nothing is scheduled yet" for every
/// write, which is false the moment the table being switched off is already
/// armed: the combined smoke run had `sent = 1` and a next frame 52 s out while
/// the route that had just disabled it claimed nothing was scheduled. That is
/// the same class of error as fact 38 — a surface asserting what the daemon
/// never told it — so the note reads [`Shared::identity`], the very view
/// `/api/status` answers, and says what that run is doing.
///
/// What it stopped carrying is the boilerplate around that fact ("this writes
/// the file; the schedule this run armed with keeps running until restart, so…"):
/// `restart_required` is the field for it, and the operator had to read the same
/// sentence three times before reaching the part that was about *their* run.
///
/// And what it stopped carrying on 2026-12-11's second pass is the unarmed
/// clause: `; nothing is scheduled in this run` was operator-reported as "does
/// not help the user", because on a write pending a restart it is the state the
/// restart exists to change, and on a monitor run the card's not-armed badge and
/// the startup banner already say it. An unarmed run now gets the same one
/// clause as an armed one.
fn note_after_write(api: &Api, target: Target, action: Action) -> String {
    let side = match target {
        Target::McAdvertise => api.shared.identity().meshcore,
        Target::NodeInfo => api.shared.identity().meshtastic,
        // A position has no "armed" boolean of its own in the identity view the
        // way an advert does (it is a schedule in `[position]`, not an identity),
        // so a `disable` of it never claims a running schedule is untouched —
        // the row's own `sent`/`next_epoch` answer that.
        Target::Position => {
            return format!(
                "restart to {}",
                match action {
                    Action::Enable => "start broadcasting the position",
                    Action::Disable => "stop broadcasting the position",
                    Action::Set => "apply the new position",
                }
            );
        }
    };
    let mut note = format!("restart to {}", action.verb());
    // Only a switch-off has a frame to name, and only a run that armed a
    // schedule has one at all. The countdown is the run's own (`next_epoch`
    // against the same clock `/api/status` prints `now` from, so the two
    // surfaces cannot disagree about what "due in 52 s" means), phrased as a
    // consequence of *not* restarting yet, because the old `— next frame due in
    // 52 s` beside `stop the schedule` read as the daemon promising two opposite
    // things in one line.
    if action == Action::Disable && side.armed {
        match side.next_epoch {
            Some(next) => {
                let now = crate::state::unix_now();
                if next > now {
                    note.push_str(&format!(
                        " — until then, the next frame goes out in {} s",
                        next - now
                    ));
                } else {
                    note.push_str(" — this run's next frame is already due");
                }
            }
            None => note.push_str(" — nothing has gone out in this run yet"),
        }
    }
    note
}

/// The answer, built once for both the written and the no-op path so the two can
/// never disagree about what their flags mean.
fn finish(api: &Api, target: Target, action: Action, got: Answer<'_>) -> Response {
    let Answer {
        report,
        changed,
        restarting,
        diff,
        new,
        cfg,
        secrets,
        mut warnings,
    } = got;
    let restart = restart_required(api, new, changed);
    // The route's own clause, unless the run is already reloading: a box that
    // says `restarting` and then promises `restart to apply what changed` is the
    // daemon contradicting its own green checkmark, which is the reason this note
    // goes through `restart_note` rather than printing `restart to …` outright.
    let note = restart_note(
        restarting,
        if changed {
            note_after_write(api, target, action)
        } else {
            "the file already said this".to_string()
        },
    );
    let (written, backup) = match report {
        Some((w, b)) => (json!(w), json!(b)),
        None => (Value::Null, Value::Null),
    };
    if !changed {
        // The coverage warnings `check` raises are about the plan, not this
        // no-op; keeping them is honest either way, so nothing is dropped here.
        warnings.shrink_to_fit();
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "table": target.table(),
                "action": action.as_str(),
                "written": written,
                "backup": backup,
                "changed": changed,
                "restart_required": restart,
                // Whether the reload is already parked, i.e. whether the restart
                // this answer is asking for is the daemon's next act rather than
                // the operator's second click.
                "restarting": restarting,
                "matches_running": matches_running(api, new),
                // The candidate and the diff are what make this auditable from
                // another machine, and they are the two texts a neighbouring
                // `[channel]` table's value could ride in. Both scrubbed; the
                // file is not.
                "new_toml": scrub(new, secrets),
                "diff": scrub(diff, secrets),
                "warnings": warnings,
                "note": note,
                // The table as this file will arm it after a restart — `summary`'s
                // own view, not a second spelling of the same four facts. What it
                // cannot know (the node id, the public key) is `/api/status`'s
                // `identity` block, which is the engine's to report because it
                // reads the key file.
                "planned": summary(cfg).get(target.table()).cloned().unwrap_or(Value::Null),
            }
        })),
    )
        .into_response()
}

/// Turn the body into the keys to write. Every refusal here happens **before the
/// file is opened for editing**, so a body that cannot be honoured never depends
/// on what the file happens to say.
fn plan(target: Target, req: &Body) -> Result<(Action, Vec<Edit>), Refusal> {
    let action = match req.action.as_deref() {
        None => Action::Set,
        Some(text) => Action::parse(text.trim()).ok_or_else(|| {
            Refusal::Bad(format!(
                "action must be one of {} (or omitted for `set`)",
                ACTIONS.join(" | ")
            ))
        })?,
    };

    // A field the action has no business moving. The two toggle actions mean
    // exactly one thing each; a body that also retunes the interval or moves the
    // identity key while turning the schedule off is two intents in one request,
    // and the second one would be invisible in the note. `name` is the one field
    // `enable` may carry, because MeshCore cannot be enabled without it (see
    // `advertised_name`): "advertise, as this name" is a single intent.
    if action != Action::Set {
        let mut extra = Vec::new();
        for (name, present) in [
            ("enabled", req.enabled.is_some()),
            ("interval_s", req.interval_s.is_some()),
            ("name", req.name.is_some() && action != Action::Enable),
            ("long_name", req.long_name.is_some()),
            ("short_name", req.short_name.is_some()),
            ("slot", req.slot.is_some()),
            ("key", req.key.is_some()),
            // The position fields are `set`-only for the same reason: enabling a
            // schedule and moving its coordinates in one request is two intents.
            ("lat", req.lat.is_some()),
            ("lon", req.lon.is_some()),
            ("alt_m", req.alt_m.is_some()),
            ("precision_bits", req.precision_bits.is_some()),
        ] {
            if present {
                extra.push(name);
            }
        }
        if !extra.is_empty() {
            return Err(Refusal::Bad(format!(
                "action {:?} writes `enabled` and nothing else; drop {} or use \
                 `\"action\": \"set\"` to change them",
                action.as_str(),
                extra.join(", ")
            )));
        }
    }
    // A field the other table owns. Both routes accept one body shape (so a client
    // that posts the wrong name gets this sentence rather than serde's list of one
    // candidate), and neither route may quietly ignore the other's.
    let wrong = match target {
        Target::McAdvertise if req.long_name.is_some() || req.short_name.is_some() => {
            Some("`long_name`/`short_name`")
        }
        Target::NodeInfo if req.name.is_some() => Some("`name`"),
        // The identity tables have no place a coordinate goes in this daemon —
        // MeshCore's advert takes its lat/lon from `[position]`, not from
        // `[mc_advertise]`, and Meshtastic's position timer is its own table.
        Target::McAdvertise | Target::NodeInfo
            if req.lat.is_some()
                || req.lon.is_some()
                || req.alt_m.is_some()
                || req.precision_bits.is_some() =>
        {
            Some("`lat`/`lon`/`alt_m`/`precision_bits`")
        }
        _ => None,
    };
    if let Some(field) = wrong {
        let position = field.contains("lat");
        return Err(Refusal::Bad(if position {
            format!(
                "{field} are not {} keys: a position lives in [position], which POST \
                     /api/config/position writes",
                target.label()
            )
        } else {
            format!(
                "{field} is not a {} key: MeshCore advert names are `name`, Meshtastic names are \
                 `long_name`/`short_name`. Use {}",
                target.label(),
                target.other_route()
            )
        }));
    }

    let mut edits = Vec::new();
    let enabled = match action {
        Action::Enable => Some(true),
        Action::Disable => Some(false),
        Action::Set => req.enabled,
    };
    if let Some(on) = enabled {
        edits.push(Edit {
            key: "enabled",
            value: Tv::from(on),
            shown: on.to_string(),
        });
    }
    if let Some(secs) = req.interval_s {
        if !(target.min_interval()..=MAX_INTERVAL_S).contains(&secs) {
            // The *why* differs per table: an identity frame below its floor is
            // congestion, a position below 6.1 h is deduped away. A shared
            // sentence would tell a position operator about channel filler they
            // are not producing.
            let why = match target {
                Target::Position => format!(
                    "a fixed position below {} s is raised to that floor: receivers \
                         drop a repeated stationary position",
                    crate::config::POSITION_STATIONARY_FLOOR_S,
                ),
                _ => format!(
                    "a signed identity frame more often than once in {} s is channel \
                     filler, not coverage",
                    target.min_interval()
                ),
            };
            return Err(Refusal::Bad(format!(
                "{} interval_s must be between {} and {} s (got {secs}); {} s is the default. {}",
                target.label(),
                target.min_interval(),
                MAX_INTERVAL_S,
                target.default_interval(),
                why,
            )));
        }
        edits.push(Edit {
            key: "interval_s",
            value: Tv::from(i64::try_from(secs).unwrap_or(i64::MAX)),
            shown: secs.to_string(),
        });
    }
    if let Some(name) = &req.name {
        let name = check_advert_name(name)?;
        edits.push(Edit {
            key: "name",
            value: Tv::from(name.as_str()),
            shown: name.clone(),
        });
    }
    if let Some(name) = &req.long_name {
        let name = check_len(name, rr_meshtastic::identity::LONG_NAME_MAX, "long_name")?;
        edits.push(Edit {
            key: "long_name",
            value: Tv::from(name.as_str()),
            shown: name.clone(),
        });
    }
    if let Some(name) = &req.short_name {
        let name = check_len(name, rr_meshtastic::identity::SHORT_NAME_MAX, "short_name")?;
        edits.push(Edit {
            key: "short_name",
            value: Tv::from(name.as_str()),
            shown: name.clone(),
        });
    }
    if let Some(slot) = &req.slot {
        let slot = slot.trim();
        if slot.is_empty() {
            return Err(Refusal::Bad(format!(
                "an empty \"slot\" is not a slot: omit it to let {} use the plan's \
                     {:#} egress slot",
                target.label(),
                target.protocol()
            )));
        }
        edits.push(Edit {
            key: "slot",
            value: Tv::from(slot),
            shown: slot.to_string(),
        });
    }
    if let Some(key) = &req.key {
        let key = key.trim();
        if key.is_empty() {
            return Err(Refusal::Bad(
                "an empty \"key\" is not a path: omit the field to keep the default beside \
                 [state] path"
                    .into(),
            ));
        }
        // A TOML basic string cannot hold a raw newline or NUL, and a multi-line
        // path is not a path: refuse rather than write text that will not
        // re-parse.
        if key.contains(['\n', '\r', '\0']) {
            return Err(Refusal::Bad(
                "`key` must be one filesystem path, on one line".into(),
            ));
        }
        edits.push(Edit {
            key: "key",
            value: Tv::from(key),
            shown: key.to_string(),
        });
    }
    // The position's four numeric keys. A `set` that names a coordinate without
    // its pair is refused here: the pair is one value, and half of one is not a
    // place any more than a lat without a lon is.
    match (req.lat, req.lon) {
        (Some(lat), Some(lon)) => {
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                return Err(Refusal::Bad(format!(
                    "lat/lon {lat},{lon} are outside -90..90 / -180..180 degrees"
                )));
            }
            // `0,0` is firmware's all-zero "no position" and open water in the
            // Gulf of Guinea — a marker there would look like a real place.
            if lat == 0.0 && lon == 0.0 {
                return Err(Refusal::Bad(
                    "lat/lon are both 0, firmware's all-zero \"no position\" — put in the \
                     real coordinates or disable the table"
                        .into(),
                ));
            }
            edits.push(Edit {
                key: "lat",
                value: Tv::from(lat),
                shown: format!("{lat}"),
            });
            edits.push(Edit {
                key: "lon",
                value: Tv::from(lon),
                shown: format!("{lon}"),
            });
        }
        // Half a pair is not a place, and a `set` that moved one without the
        // other would leave the file unable to say where this radio is.
        (Some(_), None) => {
            return Err(Refusal::Bad(
                "`lat` came without `lon`: both are required together (and vice versa)".into(),
            ))
        }
        (None, Some(_)) => {
            return Err(Refusal::Bad(
                "`lon` came without `lat`: both are required together (and vice versa)".into(),
            ))
        }
        (None, None) => {}
    }
    if let Some(alt) = req.alt_m {
        edits.push(Edit {
            key: "alt_m",
            value: Tv::from(i64::from(alt)),
            shown: alt.to_string(),
        });
    }
    if let Some(bits) = req.precision_bits {
        if !(1..=32).contains(&bits) {
            return Err(Refusal::Bad(format!(
                "precision_bits {bits} is outside 1..=32 (32 = exact, 15 = the public-channel cap)"
            )));
        }
        edits.push(Edit {
            key: "precision_bits",
            value: Tv::from(i64::from(bits)),
            shown: bits.to_string(),
        });
    }
    if action == Action::Set && edits.is_empty() {
        return Err(Refusal::Bad(format!(
            "`set` with nothing to set: name at least one of {}",
            target.fields()
        )));
    }
    Ok((action, edits))
}

/// MeshCore's name rule, enforced here rather than quietly applied:
/// `Identity::isValidName` rejects `[ ] \ : , ? *` and `advert_data` **strips**
/// them. Stripping would mean the file says one name and the air carries another
/// — the kind of difference this project refuses to hide — and `MAX_NAME_LEN`
/// bytes is MeshCore's own truncation point, so the rest of a longer name is not
/// a name but an invisible tail.
fn check_advert_name(raw: &str) -> Result<String, Refusal> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(Refusal::Bad(
            "an empty advert name is refused by every peer: omit `name` to keep the file's".into(),
        ));
    }
    let banned: Vec<String> = name
        .chars()
        .filter(|c| matches!(c, '[' | ']' | '\\' | ':' | ',' | '?' | '*'))
        .map(|c| c.to_string())
        .collect();
    if !banned.is_empty() {
        return Err(Refusal::Bad(format!(
            "MeshCore's `isValidName` forbids {} in a node name, and the advert would \
                 go out with them stripped",
            banned.join(" ")
        )));
    }
    if name.len() > rr_meshcore::identity::MAX_NAME_LEN {
        return Err(Refusal::Bad(format!(
            "a MeshCore advert name is at most {} bytes ({} here): the rest would not \
                 go out",
            rr_meshcore::identity::MAX_NAME_LEN,
            name.len()
        )));
    }
    Ok(name.to_string())
}

/// Firmware's own cap on a `User` name, refused rather than truncated: a name we
/// could not broadcast whole is worse than a refused request.
fn check_len(raw: &str, max: usize, field: &str) -> Result<String, Refusal> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(Refusal::Bad(format!(
            "an empty {field} is not a name: omit it to fall back to `[device] name`"
        )));
    }
    if name.len() > max {
        return Err(Refusal::Bad(format!(
            "{field} is at most {max} UTF-8 bytes ({name:?} is {})",
            name.len()
        )));
    }
    Ok(name.to_string())
}

/// Whether the file has this table at all. An unparseable document answers
/// `true`, because "there is no block" is a claim about a file we could not read
/// — `rewrite` is what says what is wrong with it.
pub(crate) fn has_table(text: &str, table: &str) -> bool {
    match text.parse::<DocumentMut>() {
        Ok(doc) => doc.as_table().contains_key(table),
        Err(_) => true,
    }
}

/// Move the named keys, keep every other byte.
///
/// A missing block is created with *all* the edits at once (`Table::new` with its
/// own header), which is the only text this function adds; every other change is
/// one value inside a table that already exists, rewritten in place with its own
/// decor — so the operator's comments, the key order and the quoting style
/// survive, and a value that did not move produces no diff line at all.
fn rewrite(base: &str, target: Target, edits: &[Edit]) -> Result<String, Refusal> {
    let mut doc: DocumentMut = base.parse().map_err(|e| {
        Refusal::File(format!(
            "the config on disk no longer parses, so there is nothing to edit: {e}"
        ))
    })?;
    let table = target.table();
    if !doc.as_table().contains_key(table) {
        let mut t = Table::new();
        t.set_implicit(false);
        for Edit { key, value, .. } in edits {
            t.insert(key, Item::Value(value.clone()));
        }
        doc[table] = Item::Table(t);
        return Ok(doc.to_string());
    }
    if doc
        .as_table()
        .get(table)
        .is_some_and(|item| item.is_inline_table())
    {
        return Err(Refusal::File(format!(
            "[{table}] is an inline table: this route will not rewrite it — edit the \
                 file or use POST /api/config/apply"
        )));
    }
    for Edit { key, value, .. } in edits {
        let Some(item) = doc.as_table_mut().get_mut(table) else {
            // `rewrite` created the block two lines up when it was missing, so the
            // only way to get here is for the loop to have removed it — which it
            // does not do.
            unreachable!("[{table}] exists: created above or present in the file");
        };
        match item {
            Item::Table(t) => put(t, key, value),
            Item::ArrayOfTables(_) => {
                return Err(Refusal::File(format!(
                    "[[{table}]] is an array of tables, and {table} is one table: edit the file \
                     and use POST /api/config/apply"
                )))
            }
            _ => {
                return Err(Refusal::File(format!(
                    "[{table}] is not a table in this file: edit the file or use POST \
                         /api/config/apply"
                )))
            }
        }
    }
    Ok(doc.to_string())
}

/// Move one value inside a table without disturbing the rest of the document. An
/// existing value is rewritten where it stands and keeps its own decor — the
/// ` = ` around it, the indentation, the comment the operator wrote beside it —
/// so the diff moves exactly one line, and a request that repeats the file's own
/// value produces no line at all.
pub(crate) fn put(table: &mut Table, key: &str, value: &Tv) {
    let mut new = value.clone();
    if let Some(Item::Value(old)) = table.get_mut(key) {
        // Whatever stood there (a bool, a number, a string), the new value wears
        // its clothes: the line is the same line.
        *new.decor_mut() = old.decor().clone();
    }
    table.insert(key, Item::Value(new));
}

/// What the action does to the air, in the operator's terms, before the write's
/// own notes (a tightened file mode).
fn action_warnings(target: Target, base: &str, cfg: &Config, edits: &[Edit]) -> Vec<String> {
    let mut out = Vec::new();
    let moved = |key: &str| {
        edits.iter().any(|e| {
            e.key == key
                && file_value(base, target.table(), key).as_deref() != Some(e.shown.as_str())
        })
    };
    if moved("key") {
        // Both airframes derive the node id *from the key*: MeshCore's path hash
        // is the public-key prefix (fact 29) and Meshtastic's node num is the
        // crc32 of the Curve25519 key (`NodeDB::setIDs`), so this is not a
        // cosmetic edit.
        out.push(format!(
            "a new {} key file is a new identity: peers will see a second node, and \
                 the old schedule state no longer applies",
            target.label()
        ));
    }
    if target == Target::NodeInfo && moved("slot") {
        // `Config::validate` refuses a nodeinfo on a MeshCore slot outright, so
        // this only fires for a plan where the named slot *is* Meshtastic but the
        // radio has no other reason to be on it — which is worth saying out loud.
        if let Some(want) = cfg.nodeinfo.slot.as_deref() {
            let plan = cfg.scan_plan();
            if plan.iter().all(|s| s.name != want) {
                out.push(format!(
                    "slot {want:?} is not in this plan: the schedule will not run"
                ));
            }
        }
    }
    out
}

/// The text a key currently has in the file, when it has one and it is a string.
/// Used only to decide whether a value moved, never served.
pub(crate) fn file_value(base: &str, table: &str, key: &str) -> Option<String> {
    let doc = base.parse::<DocumentMut>().ok()?;
    doc.get(table)?.get(key)?.as_str().map(str::to_string)
}

pub(crate) fn matches_running(api: &Api, text: &str) -> Option<bool> {
    api.running_text.as_deref().map(|t| t == text)
}

/// Whether a restart is needed to make `new` the armed config. `false` only when
/// nothing moved **and** the run is armed from exactly this text; a file that was
/// already ahead of the run has a restart pending whatever this request did.
pub(crate) fn restart_required(api: &Api, new: &str, changed: bool) -> Value {
    match api.running_text.as_deref() {
        Some(t) => json!(changed || t != new),
        None => json!(true),
    }
}

/// The no-write path's `new_toml`: the file as it stands, with its secrets cut.
pub(crate) fn scrub_base(base: &str) -> String {
    let secrets = secrets_in(base, base);
    scrub(base, &secrets)
}

pub(crate) fn error(status: StatusCode, msg: impl AsRef<str>) -> Response {
    (status, Json(json!({"ok": false, "error": msg.as_ref()}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BROADCAST_MIN_PICKER_S;
    use crate::server::{IdentitySide, IdentityView, Shared};
    use http_body_util::BodyExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A two-slot plan (Meshtastic + MeshCore) with a real channel key, because
    /// `[mc_advertise]` needs a MeshCore slot to advertise on, `[nodeinfo]` needs
    /// the Meshtastic one, and both need a file to write. `[channel]` comes
    /// **last** on purpose: an appended block lands right after it, so the diff's
    /// context lines are the PSK's lines — the exact exposure the module's
    /// scrubbing exists to close. `__DIR__` becomes a directory only this run
    /// uses, so `[state] path` — and therefore the default identity key path
    /// beside it — cannot collide with another test or with a real key in
    /// `~/.config/rustrepeater`.
    const BASE: &str = r#"[device]
name = "rustrepeater bench"

[radio]
backend = "sim"
[radio.sim]
medium = "advert-api"

[slot]
name = "longfast-us"
protocol = "meshtastic"
freq_hz = 906875000
sf = 11
bw_khz = 250
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5

[state]
path = "__DIR__/state.json"

[web]
listen = "127.0.0.1:0"

[channel]
name = "dmb"
psk_b64 = "ZQdD5UUFw3CuuVWp0E4QpQ=="
"#;

    /// The PSK above, as it appears in the file: what must never appear in an
    /// answer.
    const PSK_B64: &str = "ZQdD5UUFw3CuuVWp0E4QpQ==";

    /// A run that really was started from a file: `Api::new` reads `running_text`
    /// back from `Config::source`, and these routes write that file, so both
    /// halves can only be tested by having one.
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
                "rr-advertapi-{}-{}",
                std::process::id(),
                RUNS.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).expect("create the run's directory");
            let path = dir.join("cfg.toml");
            std::fs::write(&path, text.replace("__DIR__", &dir.display().to_string()))
                .expect("write the config file");
            Self { path, dir }
        }

        fn api(&self) -> Arc<Api> {
            let cfg = crate::config::load(&self.path).expect("the file loads and validates");
            let shared = Arc::new(Shared::new("web", vec![]));
            shared.set_monitor(false);
            Arc::new(Api::new(shared, &cfg))
        }

        /// A run with no file behind it, the way a `[[radios]]` fabric's derived
        /// config has none.
        fn api_without_file() -> Arc<Api> {
            let mut cfg: Config =
                toml::from_str(&BASE.replace("__DIR__", "/tmp/opencode")).unwrap();
            cfg.validate().expect("the fixture validates");
            cfg.source = None;
            let shared = Arc::new(Shared::new("web", vec![]));
            Arc::new(Api::new(shared, &cfg))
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

    /// Post a body with `"restart": false` filled in when the test did not name
    /// it.
    ///
    /// Production defaults `restart` to true — a write that moved the file reloads
    /// the run — but a test that is grading the file's text, a refusal, or a diff
    /// has no business parking a restart it never intends to take, and a note
    /// assertion written against `restart to …` would read `restarting`. Filling
    /// the key in here keeps every existing test grading exactly what it graded
    /// before; [`post_now`] is the one that sends the body verbatim, which is how
    /// the production default gets graded instead.
    ///
    /// A body that is not JSON is passed through untouched: the route's own 400 is
    /// what such a test is asserting, and the helper must not answer for it.
    async fn post(api: &Arc<Api>, target: Target, body: &str) -> (StatusCode, Value) {
        let staged = serde_json::from_str::<Value>(body)
            .ok()
            .filter(|v| v.is_object())
            .map(|mut v| {
                v.as_object_mut()
                    .unwrap()
                    .entry("restart".to_string())
                    .or_insert_with(|| json!(false));
                v.to_string()
            });
        post_now(api, target, staged.as_deref().unwrap_or(body)).await
    }

    /// Post a body exactly as written. `restart` absent therefore means what it
    /// means for a real caller: the daemon reloads the run with this write.
    async fn post_now(api: &Arc<Api>, target: Target, body: &str) -> (StatusCode, Value) {
        let resp = match target {
            Target::McAdvertise => {
                post_adverts(
                    State(api.clone()),
                    axum::body::Bytes::from(body.to_string()),
                )
                .await
            }
            Target::NodeInfo => {
                post_nodeinfo(
                    State(api.clone()),
                    axum::body::Bytes::from(body.to_string()),
                )
                .await
            }
            Target::Position => {
                post_position(
                    State(api.clone()),
                    axum::body::Bytes::from(body.to_string()),
                )
                .await
            }
        };
        let (parts, body) = resp.into_parts();
        let bytes = body.collect().await.expect("the body collects").to_bytes();
        (
            parts.status,
            serde_json::from_slice(&bytes).expect("a JSON answer"),
        )
    }

    /// The lines a diff actually moved: `+`/`-` minus the unified-diff header.
    fn moved_lines(diff: &str) -> Vec<&str> {
        diff.lines()
            .filter(|l| {
                (l.starts_with('+') || l.starts_with('-'))
                    && !l.starts_with("+++")
                    && !l.starts_with("---")
            })
            .collect()
    }

    /// MeshCore's `onAdvertRecv` drops a nameless advert and `Config::validate`
    /// refuses the file for the same reason, so an enable that would leave the
    /// block nameless is refused **before** the file moves: a 200 whose config the
    /// daemon then refuses to start with is worse than a refusal, and a 400 that
    /// carries a half-written `[mc_advertise]` would advertise a name the operator
    /// never chose. Meshtastic's `[nodeinfo]` has no such rule (`long_name`
    /// defaults to `[device] name`), so the same enable there still writes.
    #[tokio::test]
    async fn enabling_a_nameless_advert_is_refused_and_writes_nothing() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();

        let (status, v) = post(&api, Target::McAdvertise, r#"{"action":"enable"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        let err = v["error"].as_str().unwrap();
        assert!(err.contains("name"), "{err}");
        assert!(err.contains("nameless"), "{err}");
        assert_eq!(run.text(), before, "nothing was written");
        assert!(
            !run.text().contains("[mc_advertise]"),
            "no half-built block: {}",
            run.text()
        );

        // The same refusal for a `set` that turns it on with no name anywhere.
        let (status, v) = post(&api, Target::McAdvertise, r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(run.text(), before);

        // And not for the route whose name has a default.
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"action":"enable","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(true));
        let cfg: Config = toml::from_str(&run.text()).unwrap();
        assert!(cfg.nodeinfo.enabled, "{:?}", run.text());
    }

    #[tokio::test]
    async fn enable_creates_a_block_the_daemon_would_start_with() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"enable","name":"bench","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], json!(true));
        assert_eq!(d["written"], json!(run.path.display().to_string()));
        assert_eq!(d["restart_required"], json!(true));
        assert_eq!(d["matches_running"], json!(false), "the file moved");
        let on_disk = run.text();
        let cfg: Config = toml::from_str(&on_disk).unwrap();
        assert!(cfg.mc_advertise.enabled, "the block is enabled: {on_disk}");
        assert_eq!(
            cfg.mc_advertise.interval_s, 43200,
            "an enabled block with no interval keeps the default: one advert every 12 h"
        );
        assert_eq!(
            cfg.mc_advertise.name.as_deref(),
            Some("bench"),
            "the name that came with the enable is on air: {on_disk}"
        );
        assert!(
            on_disk.contains("[mc_advertise]"),
            "a real header, not a dotted key at the top of the file: {on_disk}"
        );
        assert_eq!(d["planned"]["enabled"], json!(true), "{d}");
        assert!(d["diff"].as_str().unwrap().contains("+enabled"), "{d}");
        assert!(d["backup"].is_string(), "a `.bak` was kept: {d}");
    }

    #[tokio::test]
    async fn disabling_a_missing_table_writes_nothing_and_asks_for_no_restart() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"disable","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], json!(false));
        assert_eq!(d["written"], Value::Null);
        assert_eq!(d["backup"], Value::Null);
        assert_eq!(
            d["restart_required"],
            json!(false),
            "a value that did not move cannot need a restart: {d}"
        );
        assert_eq!(d["restarting"], json!(false), "nothing was written: {d}");
        assert!(d["note"].as_str().unwrap().contains("already off"), "{d}");
        assert_eq!(run.text(), before, "no block was appended");
    }

    #[tokio::test]
    async fn a_request_that_moves_no_value_writes_nothing() {
        let armed =
            format!("{BASE}\n[mc_advertise]\nenabled = true\ninterval_s = 900\nname = \"bench\"\n");
        let run = Run::new(&armed);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"set","enabled":true,"interval_s":900,"name":"bench"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(false), "{v}");
        assert_eq!(v["data"]["diff"].as_str(), Some(""));
        assert_eq!(v["data"]["written"], Value::Null);
        assert_eq!(
            run.text(),
            armed.replace("__DIR__", &run.dir.display().to_string()),
            "the file is byte-identical, quoting and all"
        );
    }

    #[tokio::test]
    async fn a_toggle_with_no_carrier_is_dormant_not_a_400() {
        // No MeshCore slot in the plan: the advert is dormant, not invalid.
        // This is the shape that used to make removing a slot impossible.
        let mt_only = BASE.replace(
            r#"
[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
sf = 7
bw_khz = 62
cr = 5
"#,
            "",
        );
        let run = Run::new(&mt_only);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"set","enabled":true,"name":"bench","interval_s":900,"restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["planned"]["slot"], Value::Null, "{v}");
        assert_eq!(v["data"]["planned"]["slot_resolved"], Value::Null, "{v}");
        assert!(v["data"]["written"].is_string(), "{v}");
        assert!(v["data"]["new_toml"]
            .as_str()
            .is_some_and(|t| t.contains("[mc_advertise]")));
    }

    #[tokio::test]
    async fn the_toggle_never_serves_the_channel_key_that_sits_next_to_it() {
        // `[channel]` is the last table in the fixture, so the appended block
        // lands directly after the `psk_b64` line: the diff's context is the PSK.
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"action":"set","enabled":true,"long_name":"bench","short_name":"RPT","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = v["data"].as_object().unwrap();
        assert!(
            !moved_lines(v["data"]["diff"].as_str().unwrap())
                .iter()
                .any(|l| l.contains("psk_b64")),
            "the PSK line is context, and context is scrubbed:\n{}",
            v["data"]["diff"]
        );
        for key in ["new_toml", "diff"] {
            let text = d[key].as_str().unwrap();
            assert!(!text.contains(PSK_B64), "{key} leaked the PSK:\n{text}");
            assert!(
                text.contains("[redacted]"),
                "{key} should show that a value was there:\n{text}"
            );
        }
        // The file itself keeps the real key: scrubbing is about the answer.
        assert!(run.text().contains(PSK_B64));

        // A key *path* is not a secret and stays visible: it is how the operator
        // finds the identity file.
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"action":"set","key":"~/mynode.key","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(v["data"]["new_toml"]
            .as_str()
            .unwrap()
            .contains("~/mynode.key"));
        assert_eq!(v["data"]["planned"]["key"], json!("~/mynode.key"));
    }

    #[tokio::test]
    async fn a_name_the_air_would_rewrite_is_refused_before_the_file_moves() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();
        let long = "0123456789012345678901234567890123456789";
        for body in [
            r#"{"action":"set","name":"bad[name]"}"#.to_string(),
            r#"{"action":"set","name":"a,b"}"#.to_string(),
            r#"{"action":"set","name":"  "}"#.to_string(),
            format!(r#"{{"action":"set","name":"{long}"}}"#),
        ] {
            let (status, v) = post(&api, Target::McAdvertise, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {v}");
        }
        assert_eq!(run.text(), before, "nothing was written for a refused name");
    }

    #[tokio::test]
    async fn an_interval_outside_its_range_is_refused_and_says_the_floor() {
        let run = Run::new(BASE);
        let api = run.api();
        let before = run.text();
        let (status, v) = post(&api, Target::NodeInfo, r#"{"interval_s":60}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains(&NODEINFO_MIN_INTERVAL_S.to_string()),
            "{}",
            v["error"]
        );
        let (status, v) = post(&api, Target::McAdvertise, r#"{"interval_s":59}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains(&ADVERT_MIN_INTERVAL_S.to_string()),
            "{}",
            v["error"]
        );
        let (status, v) = post(&api, Target::McAdvertise, r#"{"interval_s":999999999999}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(run.text(), before, "a refused interval writes nothing");

        // And a legal one on both tables does write.
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"interval_s":3600,"restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(run.text().contains("interval_s = 3600"), "{}", run.text());

        // …and the bench's own cadence: 900 s sits above the route's 60 s floor
        // and far below the 3 h the dashboard offers, and it writes.
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"set","enabled":true,"interval_s":900,"name":"bench","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(run.text().contains("interval_s = 900"), "{}", run.text());

        // The two numbers, in one test: `summary` serves the picker's minimum
        // (`BROADCAST_MIN_PICKER_S`, 3 h) for all three tables, while the routes
        // above still take their own, lower floors (60 s / 1 h / 1 s). One
        // number for both would either offer the operator a cadence the identity
        // rules exist to prevent, or refuse the file that proves an advert on
        // air in minutes.
        let served = summary(&api.running);
        for table in ["mc_advertise", "nodeinfo", "position"] {
            assert_eq!(
                served[table]["interval_min_s"], BROADCAST_MIN_PICKER_S,
                "{table} serves the picker's minimum, not the route's floor"
            );
        }
    }

    #[tokio::test]
    async fn each_route_names_the_other_when_handed_its_field() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(&api, Target::McAdvertise, r#"{"short_name":"RP"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"]
            .as_str()
            .unwrap()
            .contains("/api/config/nodeinfo"));
        let (status, v) = post(&api, Target::NodeInfo, r#"{"name":"bench"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("/api/config/adverts"));
    }

    #[tokio::test]
    async fn a_toggle_action_writes_enabled_and_nothing_else() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"action":"enable","long_name":"sneaky"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("long_name"));
        assert!(!run.text().contains("sneaky"));

        // And the plain enable works, leaving `[device] name` as the name.
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"action":"enable","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let cfg: Config = toml::from_str(&run.text()).unwrap();
        assert!(cfg.nodeinfo.enabled);
        assert!(cfg.nodeinfo.long_name.is_none(), "the name stays derived");
        assert_eq!(cfg.nodeinfo.long_name_for(&cfg), "rustrepeater bench");
        assert_eq!(v["data"]["planned"]["name_from_device"], json!(true));
    }

    #[tokio::test]
    async fn moving_the_identity_key_is_a_warning_because_it_moves_the_node_id() {
        let armed = format!(
            "{BASE}\n[mc_advertise]\nenabled = true\nname = \"bench\"\nkey = \"~/one.key\"\n"
        );
        let run = Run::new(&armed);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"key":"~/two.key","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let warnings = v["data"]["warnings"].as_array().unwrap();
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap().contains("new identity")),
            "{warnings:?}"
        );

        // The same value again: not a warning and not a change, because the file
        // already holds it.
        let run2 = Run::new(&run.text());
        let api2 = run2.api();
        let (status, v) = post(
            &api2,
            Target::McAdvertise,
            r#"{"key":"~/two.key","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(false));
        assert!(v["data"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|w| !w.as_str().unwrap().contains("new identity")));
    }

    #[tokio::test]
    async fn a_run_with_no_file_of_its_own_is_refused_with_a_remedy() {
        let api = Run::api_without_file();
        let (status, v) = post(&api, Target::McAdvertise, r#"{"action":"enable"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(v["error"].as_str().unwrap().contains("/api/config/apply"));
    }

    #[tokio::test]
    async fn a_file_that_no_longer_parses_is_a_conflict_not_a_rewrite() {
        let run = Run::new(BASE);
        let api = run.api();
        // The run is armed from a good config; the file has since been broken.
        std::fs::write(&run.path, "[mc_advertise\nenabled = true\n").unwrap();
        let (status, v) = post(&api, Target::McAdvertise, r#"{"action":"enable"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(v["error"].as_str().unwrap().contains("no longer parses"));
        assert!(run.text().contains("[mc_advertise\n"), "untouched");
    }

    #[tokio::test]
    async fn an_unknown_action_and_an_empty_set_are_both_refused() {
        let run = Run::new(BASE);
        let api = run.api();
        for body in [
            r#"{"action":"toggle"}"#,
            r#"{"action":"set"}"#,
            r#"{"protocol":"meshtastic"}"#,
            r#"not json at all"#,
        ] {
            let (status, v) = post(&api, Target::McAdvertise, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {v}");
        }
        assert!(!run.text().contains("mc_advertise"), "nothing was written");
    }

    #[tokio::test]
    async fn an_edit_keeps_the_operators_own_bytes_everywhere_else() {
        // A comment on the block, a comment on a value, and a key order the
        // operator chose: `toml_edit` must move one value and leave the rest.
        let shaped = format!(
            "{BASE}\n# the bench's own identity\n[mc_advertise]\nname = \"bench\" # ours\n\
             interval_s = 900\nenabled = true\n"
        );
        let run = Run::new(&shaped);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"interval_s":1800,"restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let on_disk = run.text();
        assert!(on_disk.contains("# the bench's own identity"), "{on_disk}");
        assert!(
            on_disk.contains("# ours"),
            "the untouched line's comment: {on_disk}"
        );
        assert!(on_disk.contains("name = \"bench\""), "{on_disk}");
        assert!(on_disk.contains("interval_s = 1800"), "{on_disk}");
        // And the diff is one line each way, because only one line moved.
        let diff = v["data"]["diff"].as_str().unwrap();
        assert_eq!(
            moved_lines(diff),
            vec!["-interval_s = 900", "+interval_s = 1800"],
            "{diff}"
        );
    }

    #[tokio::test]
    async fn a_set_that_names_several_keys_creates_a_block_with_all_of_them() {
        let run = Run::new(BASE);
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"enabled":true,"interval_s":7200,"long_name":"bench repeater","short_name":"RPT","slot":"longfast-us","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let on_disk = run.text();
        let cfg: Config = toml::from_str(&on_disk).unwrap();
        assert!(cfg.nodeinfo.enabled, "{on_disk}");
        assert_eq!(cfg.nodeinfo.interval_s, 7200);
        assert_eq!(cfg.nodeinfo.long_name_for(&cfg), "bench repeater");
        assert_eq!(cfg.nodeinfo.short_name_for(&cfg), "RPT");
        assert_eq!(
            cfg.nodeinfo.slot_of(&cfg),
            Some(0),
            "the named Meshtastic slot"
        );
        // A name over firmware's cap is refused, not truncated into the file.
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"long_name":"0123456789012345678901234"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(!run.text().contains("0123456789012345678901234"));
    }

    #[tokio::test]
    async fn a_slot_outside_the_plan_is_written_and_warned_about_once() {
        // `Config::validate` refuses a `[nodeinfo]` on a *MeshCore* slot, but it
        // cannot refuse a name the plan simply has no row for: the operator may be
        // about to add it. So the route writes it and says what it means — and says
        // it once, because a value that did not move is not a warning.
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"slot":"elsewhere","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(true), "{v}");
        let warned: Vec<&str> = v["data"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap())
            .collect();
        assert!(
            warned
                .iter()
                .any(|w| w.contains("elsewhere") && w.contains("not in this plan")),
            "{warned:?}"
        );
        assert!(
            run.text().contains(r#"slot = "elsewhere""#),
            "{}",
            run.text()
        );

        // The same request again: the file already says it, so nothing moves and
        // the notice has nothing to warn about.
        let api = run.api();
        let (status, v) = post(
            &api,
            Target::NodeInfo,
            r#"{"slot":"elsewhere","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(false), "{v}");
        assert!(
            !v["data"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w.as_str().unwrap().contains("not in this plan")),
            "{v}"
        );
    }

    /// The note on a run whose advert schedule is **already firing**: the write
    /// does not retune it, so the answer must say the schedule keeps running
    /// rather than claiming there is no schedule. A live combined run produced
    /// exactly this contradiction — `sent = 1`, next frame 52 s out, and a note
    /// that said nothing was scheduled (the fact 38 class of error).
    #[tokio::test]
    async fn a_disable_on_a_run_that_is_advertising_names_the_schedule_it_leaves() {
        let armed =
            format!("{BASE}\n[mc_advertise]\nenabled = true\nname = \"bench\"\ninterval_s = 900\n");
        let run = Run::new(&armed);
        let api = run.api();
        api.shared.set_identity(IdentityView {
            meshcore: IdentitySide {
                enabled: true,
                armed: true,
                sent: 3,
                next_epoch: Some(crate::state::unix_now() + 47),
                ..Default::default()
            },
            ..Default::default()
        });

        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"disable","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(true), "{v}");
        let note = v["data"]["note"].as_str().unwrap();
        assert!(note.contains("restart to stop broadcasting"), "{note}");
        assert!(
            !note.contains("nothing is scheduled"),
            "a run that has advertised three times is scheduled: {note}"
        );
        // The countdown is the run's own timer, and only the switch-off has a
        // frame to name — an `enable` cannot promise a next epoch it did not set.
        assert!(note.contains("goes out in 4"), "countdown missing: {note}");
    }

    /// The same route on a run with no scheduler behind it (a monitor run, or a
    /// fabric radio whose slots belong to another board): the note says only
    /// what to do. The "; nothing is scheduled in this run" clause that used to
    /// hang off it was operator-reported on 2026-12-11 as "does not help the
    /// user" — on a write pending a restart it is the state the restart exists
    /// to change, and the card's not-armed badge carries the fact elsewhere.
    #[tokio::test]
    async fn a_disable_on_a_run_with_no_scheduler_says_only_what_to_do() {
        let armed =
            format!("{BASE}\n[mc_advertise]\nenabled = true\nname = \"bench\"\ninterval_s = 900\n");
        let run = Run::new(&armed);
        let api = run.api(); // no `set_identity`: `armed` is false

        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"disable","restart":false}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let note = v["data"]["note"].as_str().unwrap();
        assert_eq!(note, "restart to stop broadcasting", "{note}");

        // And an armed `enable` gets the same clause, without a countdown.
        let run = Run::new(BASE);
        let api = run.api();
        api.shared.set_identity(IdentityView {
            meshcore: IdentitySide {
                enabled: false,
                armed: true,
                ..Default::default()
            },
            ..Default::default()
        });
        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"enable","name":"bench"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let note = v["data"]["note"].as_str().unwrap();
        assert!(note.contains("restart to start broadcasting"), "{note}");
        assert!(
            !note.contains("goes out in"),
            "no frame to count down: {note}"
        );
    }

    // ---------------------------------------------------------------------
    // A write that moved the file reloads the run.
    //
    // The route still never touches the radio: it parks the same request
    // `POST /api/restart` parks, and the scan loop — which owns the radio — acts
    // on it at its own exit. What these tests grade is the parking and its
    // answer, not the exec: the parked `Target` on `Shared` is the whole
    // observable effect a route is allowed to have on the run.
    // ---------------------------------------------------------------------

    /// The default is the point of the change: an operator who moved a value wants
    /// the **run** to change, not only the file, so a body that says nothing about
    /// `restart` reloads. The answer says so in the field a page watches
    /// (`restarting`) and in the one word the note collapses to, because a clause
    /// reading `restart to start broadcasting` under a box that is already
    /// broadcasting the change contradicts itself.
    #[tokio::test]
    async fn a_changed_write_reloads_the_run_without_being_asked() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post_now(
            &api,
            Target::McAdvertise,
            r#"{"action":"enable","name":"bench"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], json!(true), "{d}");
        assert_eq!(d["restarting"], json!(true), "{d}");
        assert_eq!(d["note"], json!("restarting"), "{d}");
        // `restart_required` keeps its own meaning: THIS RUN is not yet armed from
        // the file. It is true here for the same reason the reload is parked, and
        // it will stay true for the few hundred milliseconds the handover takes.
        assert_eq!(d["restart_required"], json!(true), "{d}");
        assert!(run.text().contains("[mc_advertise]"), "the write landed");
        assert_eq!(
            api.shared.take_restart(),
            Some(crate::restart::Target::Same),
            "the loop is what reloads, and it was asked"
        );
    }

    /// The opt-out, graded as the same write: the file still moves and the answer
    /// still says `restart_required`, but nothing is parked, so a caller staging
    /// five writes gets one reload at the end instead of five radio gaps.
    #[tokio::test]
    async fn a_staged_write_writes_the_file_and_leaves_the_run_alone() {
        let run = Run::new(BASE);
        let api = run.api();

        let (status, v) = post(
            &api,
            Target::McAdvertise,
            r#"{"action":"enable","name":"bench"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], json!(true), "{d}");
        assert_eq!(d["restarting"], json!(false), "{d}");
        assert_eq!(
            d["note"],
            json!("restart to start broadcasting"),
            "the route's own clause survives the opt-out: {d}"
        );
        assert!(run.text().contains("[mc_advertise]"), "the write landed");
        assert_eq!(api.shared.take_restart(), None, "staged, not parked");
    }

    /// The no-op costs nothing. The file already said it, so there was no write,
    /// nothing to arm and — the reason this is a separate assertion from the two
    /// above — no reload either. A button pressed twice must not buy a radio gap.
    #[tokio::test]
    async fn a_write_that_changed_nothing_parks_no_restart() {
        let armed = format!(
            "{BASE}\n[mc_advertise]\nenabled = true\nname = \"bench\"\ninterval_s = 43200\n"
        );
        let run = Run::new(&armed);
        let api = run.api();
        let before = run.text();

        // Nothing named: the file already says exactly this, so `changed` is false
        // and no reload follows. Graded with the default `restart` in force, which
        // is the case that matters — a no-op must not reload even by accident.
        let (status, v) = post_now(&api, Target::McAdvertise, r#"{"name":"bench"}"#).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["changed"], json!(false), "{d}");
        assert_eq!(d["written"], Value::Null, "{d}");
        assert_eq!(d["restarting"], json!(false), "{d}");
        assert_eq!(d["note"], json!("the file already said this"), "{d}");
        assert_eq!(run.text(), before, "untouched");
        assert_eq!(api.shared.take_restart(), None, "a no-op never reloads");
    }
}
