//! `POST /api/config/channels` — **the channel table, write-only by design**.
//!
//! This route exists for one thing: editing a channel without ever handing a key
//! to the client. `action` picks the edit — `set` (the default, and the whole
//! v1 body) writes or generates a key and creates the row when the file has
//! none, `rename` moves a name, `remove` deletes a row. The last two touch no
//! secret at all, and neither may leak one either: the file still holds a key,
//! which is why the scrubbing below is applied to every action rather than only
//! to the one that writes. `GET /api/config/effective` carries the channel list
//! (hash, `key.ok`, `key.bytes`, `is_tx_default`) and is the only place a
//! channel is described; nothing here adds a read path.
//!
//! The pieces it is built from, so there is one obvious way to do each:
//!
//! * `toml_edit` — move the one value or row, keep every other byte of the
//!   document (a line-splicing rewrite cannot promise that for a table that may
//!   be interleaved, which is why `slots_api` refuses that case instead); an
//!   appended block is the only text this module writes by hand;
//! * `config_api::check(&text)` — parse + `Config::validate` on the candidate,
//!   so a MeshCore slot on Meshtastic's sync word (fact 30) is refused here the
//!   same way `POST /api/config/validate` refuses it;
//! * `config_api::write_toml(path, text, previous)` — the API's one write path
//!   (`.bak` at 0600, temp + rename, group/other bits dropped when the document
//!   holds a key);
//! * `slots_api::unified_diff` — the diff the operator reads.
//!
//! ## The answer is the file, with the secrets cut out of it
//!
//! `new_toml` and `diff` are what make this endpoint auditable from another
//! machine, and they are also the two texts that would otherwise carry the key:
//! the candidate file *is* the key, and the diff is the line it sits on. So both
//! are served with every secret-looking value replaced by `[redacted]` — the
//! same rule `GET /api/config` applies to the config it serves, applied to text
//! instead of to a parsed document. The diff is computed on the real texts, so
//! `changed` and the line positions are true and the operator still sees that
//! the key's line moved; only the value is gone. The file on disk gets the real
//! bytes. The same scrubbing covers the 400 path, because a TOML or serde
//! diagnostic quotes whatever it choked on.
//!
//! ## Who may write
//!
//! `[web] key_edits` (default `"loopback"`) gates the *peer*, not the credential:
//! a password authenticates without encrypting, so a key typed into a browser on a
//! LAN is readable by anything that can read a cleartext request. See
//! [`peer_gate`] for the one case the config cannot answer.
//!
//! ## What it does not do
//!
//! It never touches the radio: this is a file write. A write that moved the file
//! parks the cooperative reload on `Shared` — which is what the answer's
//! `restarting` reports — and `restart_required` is what a staged write
//! (`restart: false`) or a `[[radios]]` fabric run, the two cases that park
//! nothing, still has to do itself. One deliberate deviation from that summary
//! line: `changed` and `restart_required` are computed, not asserted — writing
//! the key a file already holds is a no-op, and claiming a restart is needed for
//! a file that did not move is this project's least favourite kind of lie
//! (compare `slots_api`: applying the same plan twice is a no-op).

use axum::extract::{ConnectInfo, Extension, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use rand_core::{OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use toml_edit::{Item, Table};

use super::config_api::{check, park_reload, reload_wanted, restart_note, summary, write_toml};
use super::slots_api::{disk_text, unified_diff};
use super::Api;
use crate::config::Config;

/// The airframes a channel can belong to — the two `Config::validate` accepts.
const PROTOCOLS: [&str; 2] = ["meshtastic", "meshcore"];
/// Key lengths both airframes accept (`Channel::psk`, `McChannel::secret`).
const KEY_BYTES: [usize; 2] = [16, 32];
/// Longest channel name this endpoint will write.
const MAX_NAME_CHARS: usize = 64;
/// What a secret's value is replaced with in the text this endpoint serves.
/// Kept inside the quotes it replaced, so `new_toml` still reads as TOML.
const REDACTED: &str = "[redacted]";
/// Key-name substrings whose value must never leave the process. This mirrors
/// `config_api::SECRET_HINTS` (private there, and the two lists must not drift):
/// matched as a substring of the lower-cased name, so it over-redacts on
/// purpose. `key` is deliberately *not* a hint — `[mc_advertise] key` is a path,
/// and hiding it makes a config unreadable without protecting anything.
const SECRET_HINTS: &[&str] = &[
    "psk",
    "secret",
    "token",
    "password",
    "passphrase",
    "apikey",
    "api_key",
    "private",
];

/// What to do with the named channel.
///
/// `action` is optional in the body and `set` is the default, which is what keeps
/// every body written before the channel table became editable working: `set` is
/// the whole v1 shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Write this channel's key, creating the entry when the file has none.
    Set,
    /// Move the entry's name; its key is not touched.
    Rename,
    /// Delete the entry.
    Remove,
}

/// The spellings `action` accepts, in the order the error names them.
const ACTIONS: [&str; 3] = ["set", "rename", "remove"];

impl Action {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "set" => Some(Self::Set),
            "rename" => Some(Self::Rename),
            "remove" => Some(Self::Remove),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Rename => "rename",
            Self::Remove => "remove",
        }
    }
}

/// The request body: one channel, named, and the action's own fields.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelBody {
    /// `meshtastic` (the single `[channel]`) or `meshcore` (`[[mc_channels]]`).
    protocol: String,
    /// The channel's name: matched against the file, never silently renamed.
    name: String,
    /// `set` (the default) | `rename` | `remove`.
    #[serde(default)]
    action: Option<String>,
    /// `rename`: what to call it. The key is not part of a rename.
    #[serde(default)]
    new_name: Option<String>,
    /// A key the operator holds: standard base64 for 16 or 32 bytes.
    #[serde(default)]
    secret_b64: Option<String>,
    /// Ask for a fresh key from the OS CSPRNG instead.
    #[serde(default)]
    generate: bool,
    /// Length of a generated key; only means anything with `generate`.
    #[serde(default)]
    bytes: Option<usize>,
    /// `mesh.proto.ChannelSettings.use_aead` (gap 10): `true` when this
    /// **Meshtastic** channel is AES-CCM, not AES-CTR. Absent means "do not
    /// touch it", which is why this is an `Option` and not a `bool` — a
    /// rekey must not silently clear a flag the operator set in a file they
    /// cannot see. MeshCore has no AEAD channel type, so a `true` there is
    /// refused rather than written into a table that cannot carry it.
    #[serde(default)]
    use_aead: Option<bool>,
    /// Absent means: reload the run with what was just written. `false` writes
    /// the file and leaves the run alone, for a caller staging several writes.
    #[serde(default = "reload_wanted")]
    restart: bool,
}

/// A validated request: the protocol, and one action with its own fields. Built
/// by [`plan`], so nothing downstream has to re-check what the body meant.
struct Plan {
    protocol: &'static str,
    action: Action,
    /// The channel the request names, trimmed.
    name: String,
    /// `rename` only.
    new_name: Option<String>,
    /// `set` only.
    key: Option<Key>,
    /// `set` only, Meshtastic only: what to do with `use_aead`. `None` leaves
    /// the key alone, which is what a plain rekey needs.
    use_aead: Option<bool>,
}

impl Plan {
    /// The name the entry has *after* this action: the new one for a rename, the
    /// same one otherwise. `None` for a remove, whose answer names the row that
    /// left instead of one that exists.
    fn written_name(&self) -> Option<&str> {
        match self.action {
            Action::Set => Some(self.name.as_str()),
            Action::Rename => self.new_name.as_deref(),
            Action::Remove => None,
        }
    }
}

/// The key this request amounts to, already base64'd for the file.
///
/// Deliberately *not* `Debug`: a `{:?}` that prints a key is how a key ends up in
/// a log line, and nothing here needs one.
struct Key {
    /// Canonical base64. A pasted key is re-encoded from its decoded bytes, so
    /// the file gets one spelling and the length check is about bytes, not text.
    value: String,
    /// Byte length — the only fact about the key this endpoint serves.
    len: usize,
    /// True when `OsRng` produced `value` and no client ever saw it.
    generated: bool,
}

/// A refusal about the *file*, not the request: the request was well-formed and
/// the file says no. Always a 409 — the client cannot fix it by re-posting.
enum Refusal {
    /// The file is in a shape this endpoint will not guess its way through.
    File(String),
    /// A name in the file disagrees with the request (`code` is the contract's).
    Conflict(&'static str, String),
}

/// What the rewrite did, beyond the new text.
struct Edit {
    /// The file as it will be written.
    new: String,
    /// The row a `remove` deleted, as the file held it: `{protocol, name, index}`.
    /// `None` for every other action, and the shape the answer echoes.
    removed: Option<Value>,
    /// Whether the row a send signs with went away. Only a remove can do that.
    tx_default_changed: bool,
}

/// `POST /api/config/channels` — one edit to the channel table, write-only.
///
/// `action` says which: `set` (the default) writes or generates a key and
/// creates the row when the file has none, `rename` moves a name, `remove`
/// deletes a row. Every one of them is the same flow — rewrite the file with
/// `toml_edit`, `check` the candidate, `write_toml` it — and every one of them
/// answers with the secrets cut out, because the file they just wrote still
/// holds one.
///
/// The peer arrives as `Option<Extension<ConnectInfo<..>>>`, not the
/// `Option<ConnectInfo<..>>` one would write first: in axum 0.8 an `Option<T>`
/// extractor needs `T: OptionalFromRequestParts`, which `ConnectInfo` does not
/// implement (`Extension` does), and the failure is a `Handler` bound error that
/// says nothing about any of that. `ConnectInfo` *is* stored as an extension by
/// `into_make_service_with_connect_info`, so this reads exactly what the server
/// wrote — and `None` still means "nobody told me", which is what [`peer_gate`]
/// has an answer for.
pub async fn post_channel(
    State(api): State<Arc<Api>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: axum::body::Bytes,
) -> Response {
    let req: ChannelBody = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                format!(
                    "body must be JSON {{\"protocol\", \"name\", an optional \"action\" \
                     ({}), and the action's own fields}}: {e}",
                    ACTIONS.join(" | ")
                ),
                None,
            )
        }
    };
    // The peer is asked before the request is interpreted: a network peer on a
    // `loopback` run is refused whether or not its body is any good, and it does
    // not get to learn what a valid one looks like.
    if let Some(refused) = peer_gate(&api, peer.map(|Extension(ci)| ci), "channel key") {
        return refused;
    }
    let plan = match plan(&req) {
        Ok(p) => p,
        Err((msg, code)) => return error(StatusCode::BAD_REQUEST, msg, code),
    };

    let Some(path) = api.running.source.as_deref() else {
        return error(
            StatusCode::CONFLICT,
            "this run has no config file: start it from one, or edit the file and use \
                 POST /api/config/apply",
            None,
        );
    };
    // The file on disk, not the text this run armed from: `apply` writes the file
    // and never reloads the loop, so the two can disagree, and the file is the one
    // about to be overwritten. The startup text is the fallback for a file that
    // has since gone, which is still a better answer than nothing.
    let base = match disk_text(&api) {
        Some(text) => text,
        None => match api.running_text.as_deref() {
            Some(text) => text.to_owned(),
            None => {
                return error(
                    StatusCode::CONFLICT,
                    "this run has no config file to write",
                    None,
                )
            }
        },
    };

    let edit = match rewrite(&base, path, &plan) {
        Ok(edit) => edit,
        Err(Refusal::Conflict(code, msg)) => return error(StatusCode::CONFLICT, msg, Some(code)),
        Err(Refusal::File(msg)) => return error(StatusCode::CONFLICT, msg, None),
    };
    let Edit {
        new,
        removed,
        tx_default_changed,
    } = edit;
    let new = new.as_str();
    // Everything secret in either text, longest first: the diff and the candidate
    // are served with these cut out. A rename or a remove touches no key, and the
    // file still holds one — so this is what keeps those answers clean too.
    let secrets = secrets_in(&base, new);
    let (changed, diff) = unified_diff(&base, new);

    let (cfg, mut warnings) = match check(new) {
        Ok(ok) => ok,
        Err(e) => {
            // The text to fix travels with the complaint (the same shape slots
            // use), scrubbed: a parse diagnostic quotes what it choked on.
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

    // `write_toml` asserts a `Some(previous)` is non-empty; an empty file has
    // nothing to back up, and `check` above is what refuses the result.
    let previous = (!base.is_empty()).then_some(base.as_str());
    let report = match write_toml(std::path::Path::new(path), new, previous) {
        Ok(report) => report,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e, None),
    };
    // What the action did to the air comes first: it is the part an operator has
    // to act on. The write's own notes (a tightened mode) follow.
    warnings.splice(0..0, action_warnings(&plan, &cfg, removed.as_ref()));
    if let Some(w) = report.warning {
        warnings.push(w);
    }

    // The read-side object, from `summary` itself rather than a second
    // implementation of the same three facts. Names are unique by construction
    // here (a MeshCore duplicate was refused, a rename onto a taken name was
    // refused), so protocol + name identifies exactly one row. A remove answers
    // `null`: the row it named is gone, and `removed` is what says so.
    let channel = match plan.written_name() {
        Some(name) => summary(&cfg)
            .get("channels")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row["protocol"] == plan.protocol && row["name"] == name)
            })
            .cloned()
            .unwrap_or(Value::Null),
        None => Value::Null,
    };

    let matches_running = match api.running_text.as_deref() {
        Some(t) => json!(t == new),
        None => Value::Null,
    };
    let restart_required = match api.running_text.as_deref() {
        // Nothing moved and the run is armed from exactly this text: there is no
        // restart to ask for. Anything else — a moved key, or a file that was
        // already ahead of the run — needs one.
        Some(t) => changed || t != new,
        None => true,
    };
    // One park, on the write path only: every refusal above returned before
    // `write_toml`, so nothing else here has a moved file to reload onto. The
    // write above is unconditional, so what `park_reload` has left to weigh is
    // whether the bytes moved and whether this caller wants the run to follow.
    let restarting = park_reload(&api, true, changed, req.restart);
    let key = plan.key.as_ref();
    let note = if changed {
        format!(
            "restart to {}",
            match plan.action {
                Action::Set => "bind the new key",
                Action::Rename => "bind the new name",
                Action::Remove => "drop the channel",
            }
        )
    } else {
        "the file already said this".to_string()
    };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "action": plan.action.as_str(),
                "written": report.written,
                "backup": report.backup,
                "restart_required": restart_required,
                "restarting": restarting,
                "changed": changed,
                "channel": channel,
                "removed": removed,
                "tx_default_changed": tx_default_changed,
                "bytes": key.map(|k| k.len),
                "generated": key.is_some_and(|k| k.generated),
                "new_toml": scrub(new, &secrets),
                "diff": scrub(&diff, &secrets),
                "warnings": warnings,
                "matches_running": matches_running,
                "note": restart_note(restarting, note),
            }
        })),
    )
        .into_response()
}

/// The flat error envelope every refusal in this endpoint uses. `code` is the
/// machine-readable half of the contract; it is omitted where the contract
/// leaves it out (a bad protocol or name, a refused candidate).
fn error(status: StatusCode, msg: impl Into<String>, code: Option<&'static str>) -> Response {
    let mut body = json!({"ok": false, "error": msg.into()});
    if let Some(c) = code {
        body["code"] = json!(c);
    }
    (status, Json(body)).into_response()
}

/// Who may write a secret. `what` names the thing the request carries in
/// cleartext, because the remedy sentence has to say what is crossing the wire:
/// `POST /api/config/channels` passes "channel key", `POST /api/config/mqtt`
/// passes "broker password". Both are one secret in a JSON body over a socket that
/// may not be a loopback one, and both have the same two answers.
///
/// `Some(Response)` is the refusal. With `[web] key_edits = "any"` (which
/// `Config::validate` only allows alongside a credential) anything reaches the write.
/// Otherwise the peer must be loopback.
///
/// The one case the config cannot answer is a request with no peer address at
/// all. `web::start` always serves with `into_make_service_with_connect_info`, so
/// in production there is one; a missing extension means a caller that built the
/// router itself (a `oneshot` test). The fallback is then the listener, which is
/// the next-best fact about reachability: a loopback bind cannot be reached from
/// off this host, so the address would add nothing; a wider bind can be, and
/// "I do not know who sent this" is read as the wider exposure — the same
/// reading [`crate::config::Web::binds_loopback`] gives an unparseable hostname.
pub(crate) fn peer_gate(
    api: &Api,
    peer: Option<ConnectInfo<SocketAddr>>,
    what: &str,
) -> Option<Response> {
    if api.running.web.allows_network_key_edits() {
        return None;
    }
    let loopback = match peer {
        Some(ConnectInfo(addr)) => addr.ip().is_loopback(),
        None => api.running.web.binds_loopback(),
    };
    if loopback {
        return None;
    }
    Some(error(
        StatusCode::FORBIDDEN,
        format!(
            concat!(
                "this run only accepts {} writes from a loopback peer ",
                "([web] key_edits = \"loopback\", the default). Forward the port instead of ",
                "widening the bind: `ssh -L 8090:127.0.0.1:8090 <host>` and post again — or, if a ",
                "{} crossing this network in cleartext is a trade you have accepted, set ",
                "[web] key_edits = \"any\" (it requires a credential and says so at startup)."
            ),
            what, what
        ),
        Some("not_loopback"),
    ))
}

/// What the body amounts to, or why it does not amount to anything. Structural
/// only: what a name *means* (the hash it feeds) is the mover's and `validate`'s
/// business, and the file's own answers are 409s, not 400s.
fn plan(req: &ChannelBody) -> Result<Plan, (String, Option<&'static str>)> {
    // Absent means `set`, which is the whole v1 body: a client written before the
    // table became editable posts exactly what it always did.
    let action = match req.action.as_deref().map(Action::parse) {
        None => Action::Set,
        Some(Some(a)) => a,
        Some(None) => {
            return Err((
                format!(
                    "action must be one of {} (or left out for \"set\"), not {:?}",
                    ACTIONS.join(" | "),
                    req.action
                ),
                Some("bad_request"),
            ))
        }
    };
    let protocol = PROTOCOLS.iter().find(|p| **p == req.protocol).copied();
    let Some(protocol) = protocol else {
        return Err((
            format!(
                "protocol must be one of {} — a channel belongs to one protocol",
                PROTOCOLS.join(" | ")
            ),
            None,
        ));
    };
    let name = checked_name(&req.name, "a channel")?;
    let mut new_name = None;
    let mut key = None;
    // Gap 10's flag rides the `set` action and only a Meshtastic row: a
    // MeshCore channel has no AEAD variant, and a `use_aead` on one is a body
    // that says something the airframe cannot carry.
    let use_aead = req.use_aead;
    if use_aead.is_some() {
        if protocol != "meshtastic" {
            return Err((
                "`use_aead` is Meshtastic only: MeshCore has no AEAD channel, so no \
                     peer would read it"
                    .into(),
                Some("bad_request"),
            ));
        }
        if action != Action::Set {
            return Err((
                "`use_aead` needs \"action\": \"set\": rename and remove never touch a \
                     cipher"
                    .into(),
                Some("bad_request"),
            ));
        }
    }
    match action {
        Action::Set => {
            if req.new_name.is_some() {
                return Err((
                    "`new_name` needs \"action\": \"rename\": `set` never renames — \
                         the Meshtastic hash is name ⊕ key"
                        .into(),
                    Some("bad_request"),
                ));
            }
            key = Some(key_material(req)?);
        }
        Action::Rename => {
            no_key(req, "rename")?;
            let target = checked_name(req.new_name.as_deref().unwrap_or(""), "a new name")?;
            if target == name {
                return Err((
                    format!("{name:?} is already the name — nothing to write"),
                    Some("bad_request"),
                ));
            }
            new_name = Some(target);
        }
        Action::Remove => {
            no_key(req, "remove")?;
            if req.new_name.is_some() {
                return Err((
                    "`new_name` needs \"action\": \"rename\"".into(),
                    Some("bad_request"),
                ));
            }
        }
    }
    Ok(Plan {
        protocol,
        action,
        name,
        new_name,
        key,
        use_aead,
    })
}

/// A name, trimmed and worth writing. Trimmed here, once: a name pasted with a
/// trailing space would otherwise become a second channel nobody asked for.
fn checked_name(raw: &str, what: &str) -> Result<String, (String, Option<&'static str>)> {
    let name = raw.trim().to_string();
    if name.is_empty() {
        return Err((
            format!("{what} needs a name: it selects the row, and for Meshtastic keys the hash"),
            None,
        ));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err((
            format!(
                "{what} must be at most {MAX_NAME_CHARS} characters, not {}",
                name.chars().count()
            ),
            None,
        ));
    }
    if name.chars().any(char::is_control) {
        return Err((format!("{what} must not contain control characters"), None));
    }
    Ok(name)
}

/// `rename` and `remove` move no secret, so they must not carry one: a body that
/// sends `secret_b64` alongside a rename is a client that believes it changed the
/// key, and saying "ok" to that would be the lie.
fn no_key(req: &ChannelBody, action: &str) -> Result<(), (String, Option<&'static str>)> {
    let mut sent = Vec::new();
    if req.secret_b64.is_some() {
        sent.push("secret_b64");
    }
    if req.generate {
        sent.push("generate");
    }
    if req.bytes.is_some() {
        sent.push("bytes");
    }
    if sent.is_empty() {
        return Ok(());
    }
    Err((
        format!(
            "`{action}` moves a name or a row, never a key — this body sent {}, and \
                 `{action}` leaves the key alone",
            sent.join(" + ")
        ),
        Some("bad_request"),
    ))
}

/// What an action did to the air, in the operator's terms. These come *before*
/// `check`'s own warnings and the mode note, because they are the part that needs
/// an answer from the human: a Meshtastic rename moves the hash every peer holds,
/// and a remove can take the row a send signs with.
fn action_warnings(plan: &Plan, cfg: &Config, removed: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    match plan.action {
        Action::Set => {}
        Action::Rename => {
            // Only Meshtastic's hash depends on the name (name ⊕ key). MeshCore's
            // derives from the secret alone, so a MeshCore rename moves nothing on
            // air and gets no warning — saying it did would train the operator to
            // ignore the one that matters.
            if plan.protocol != "meshtastic" {
                return out;
            }
            let Some(channel) = &cfg.channel else {
                return out;
            };
            match channel.psk() {
                Ok(psk) => out.push(format!(
                    "the hash moves {} -> {} (name ⊕ key): peers holding {:?} stop \
                         hearing it, and senders must be renamed too",
                    hex_hash(plan.name.as_bytes(), &psk),
                    hex_hash(channel.name.as_bytes(), &psk),
                    plan.name
                )),
                Err(e) => out.push(format!(
                    "the hash moves (name ⊕ key) — the current key is unreadable, so \
                         not from what ({e})"
                )),
            }
        }
        Action::Remove => {
            let Some(row) = removed else { return out };
            let name = row["name"].as_str().unwrap_or_default().to_string();
            let index = row["index"].as_u64().unwrap_or(0);
            if plan.protocol == "meshtastic" {
                if cfg.relay.default_channel {
                    out.push(
                        "the Meshtastic egress is now the built-in `LongFast` row (PSK \
                             #1, hash 0x08): no `[channel]` is left to edit"
                            .to_string(),
                    );
                } else {
                    out.push(
                        "Meshtastic sends are refused until a `[channel]` exists: \
                         `[relay] default_channel` is off, so there is no built-in `LongFast` \
                         fallback"
                            .to_string(),
                    );
                }
            } else if cfg.mc_channels.is_empty() {
                // The twin of the Meshtastic branch above: removing the last
                // `[[mc_channels]]` row does not stop a MeshCore send while the
                // published `Public` key is armed — it moves the egress to that
                // built-in row, which is on-air `0x11` and cannot be renamed or
                // removed. Saying "refused until one exists" would be a lie
                // about what the next run does.
                out.push(if cfg.relay.default_channel {
                    "the MeshCore egress is now the built-in `Public` row (hash 0x11): \
                         sends still leave, and no `[[mc_channels]]` row is left"
                        .to_string()
                } else {
                    "MeshCore sends are refused until a `[[mc_channels]]` row exists: \
                     `[relay] default_channel` is off, so there is no built-in `Public` \
                     fallback"
                        .to_string()
                });
            } else if index == 0 {
                out.push(format!(
                    "the MeshCore send default moves {name:?} -> {:?}: \
                         `mc_channels[0]` is file order, not a setting",
                    cfg.mc_channels[0].name
                ));
            }
        }
    }
    out
}

/// The two hex digits a frame header carries for (name, key).
fn hex_hash(name: &[u8], psk: &[u8]) -> String {
    format!(
        "{:02X}",
        rustmesh_meshtastic::crypto::channel_hash(name, psk)
    )
}

/// The key material: the operator's own bytes, or a fresh CSPRNG draw.
///
/// A generated value leaves this function only on its way into the file — that
/// is the whole reason the endpoint writes the file itself instead of handing
/// text back for `POST /api/config/apply`.
fn key_material(req: &ChannelBody) -> Result<Key, (String, Option<&'static str>)> {
    let has_secret = req.secret_b64.is_some();
    if has_secret == req.generate {
        return Err((
            format!(
                "send exactly one of `secret_b64` (a key you hold) or `\"generate\": true` — \
                 this request sent {}",
                if has_secret { "both" } else { "neither" }
            ),
            Some("bad_request"),
        ));
    }
    if has_secret {
        if req.bytes.is_some() {
            return Err((
                "`bytes` needs \"action\": \"generate\": a key you send has its own length".into(),
                Some("bad_request"),
            ));
        }
        let pasted = req.secret_b64.clone().unwrap_or_default();
        let protocol = req.protocol.as_str();
        // Meshtastic alone accepts a one-byte PSK: firmware's short index, whose
        // key is published. MeshCore's group secret has no such form, so a
        // 1-byte MeshCore key stays the mistake it has always been.
        let is_mt = protocol == "meshtastic";
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(pasted.trim())
            .map_err(|e| {
                (
                    format!(
                        "secret_b64 is not standard base64: {e} (a key copied out of an email \
                         may have a line break in it)"
                    ),
                    Some("bad_key"),
                )
            })?;
        if !KEY_BYTES.contains(&bytes.len()) && !(is_mt && bytes.len() == 1) {
            return Err((
                format!(
                    "a {protocol} channel key must decode to 16 or 32 bytes, not {}{}",
                    bytes.len(),
                    if is_mt {
                        " — a 1-byte key is also accepted, and means firmware's short PSK \
                         index: \"AQ==\" is #1, the published default"
                    } else {
                        ""
                    }
                ),
                Some("bad_key"),
            ));
        }
        return Ok(Key {
            value: base64::engine::general_purpose::STANDARD.encode(&bytes),
            len: bytes.len(),
            generated: false,
        });
    }
    let len = req.bytes.unwrap_or(32);
    if !KEY_BYTES.contains(&len) {
        return Err((
            format!("`bytes` must be one of 16 or 32, not {len}"),
            Some("bad_key"),
        ));
    }
    let mut bytes = vec![0u8; len];
    OsRng.fill_bytes(&mut bytes);
    Ok(Key {
        value: base64::engine::general_purpose::STANDARD.encode(&bytes),
        len,
        generated: true,
    })
}

/// Put the plan into the document: one value moved, one name moved, one row
/// dropped, or one block appended. Everything the request did not name keeps its
/// bytes, comments included — which is the whole reason this is `toml_edit` and
/// not a line-splicing rewrite.
fn rewrite(base: &str, path: &str, plan: &Plan) -> Result<Edit, Refusal> {
    let mut doc = base.parse::<toml_edit::DocumentMut>().map_err(|e| {
        Refusal::File(format!(
            "{path} no longer parses as TOML ({e}): fix the file, or write it with \
                 POST /api/config/apply"
        ))
    })?;
    let outcome = if plan.protocol == "meshtastic" {
        rewrite_mt(&mut doc, path, plan)
    } else {
        rewrite_mc(&mut doc, path, plan)
    };
    match outcome? {
        Outcome::Moved {
            removed,
            tx_default_changed,
        } => Ok(Edit {
            new: doc.to_string(),
            removed,
            tx_default_changed,
        }),
        // Appending by text and letting `check` re-parse the whole thing: a new
        // `[[mc_channels]]` only means what it says after the last table header,
        // and the parser is the only thing that knows where that is.
        Outcome::Append(block) => Ok(Edit {
            new: append_block(base, &block),
            removed: None,
            tx_default_changed: false,
        }),
    }
}

/// What a mover decided to do with the document. Splitting the decision from the
/// render is not ceremony: the mover holds `&mut` on the document, and
/// `doc.to_string()` needs it back.
enum Outcome {
    /// The document changed in place; render it.
    Moved {
        /// The row a `remove` deleted, as the file held it.
        removed: Option<Value>,
        /// Whether the row a send signs with went away with it.
        tx_default_changed: bool,
    },
    /// `set` found no such entry: append this block text to the file.
    Append(String),
}

/// The row a `remove` deleted, in the shape the answer echoes: enough to put it
/// back (`protocol` + `name` + a `set`) and to say where it sat.
fn row(protocol: &str, name: &str, index: usize) -> Value {
    json!({"protocol": protocol, "name": name, "index": index})
}

/// The name the single `[channel]` table holds, or `None` when the file has no
/// such table. A table with no `name` key cannot validate, so it reports as the
/// unnamed table it is and every action against it refuses rather than guessing.
fn mt_name(doc: &toml_edit::DocumentMut, path: &str) -> Result<Option<String>, Refusal> {
    match doc.as_table().get("channel") {
        Some(Item::Table(table)) => Ok(Some(
            table
                .get("name")
                .and_then(Item::as_str)
                .unwrap_or("")
                .to_string(),
        )),
        Some(_) => Err(Refusal::File(format!(
            "{path} has a `channel` that is not a `[channel]` table: this route will \
                 not restructure it"
        ))),
        None => Ok(None),
    }
}

/// The single `[channel]` table, for a caller that has just established it is
/// there and named what the request said. `mt_name` is that check; this is the
/// same lookup with a mutable borrow.
fn channel_table(doc: &mut toml_edit::DocumentMut) -> &mut Table {
    doc.as_table_mut()
        .get_mut("channel")
        .and_then(Item::as_table_mut)
        .expect("`mt_name` found the `[channel]` table")
}

/// The `[[mc_channels]]` blocks, for a caller that has just counted them.
fn mc_blocks(doc: &mut toml_edit::DocumentMut) -> &mut toml_edit::ArrayOfTables {
    doc.as_table_mut()
        .get_mut("mc_channels")
        .and_then(Item::as_array_of_tables_mut)
        .expect("`rewrite_mc` counted the `[[mc_channels]]` array")
}

/// The `[channel]` half of [`rewrite`]: set its key, rename it, or remove it.
fn rewrite_mt(
    doc: &mut toml_edit::DocumentMut,
    path: &str,
    plan: &Plan,
) -> Result<Outcome, Refusal> {
    let held = mt_name(doc, path)?;
    match plan.action {
        Action::Set => {
            let key = plan.key.as_ref().expect("plan() built a key for `set`");
            match held {
                Some(existing) => {
                    // The name is the other half of the channel hash (name ⊕ key),
                    // so a key write never moves it. It does, however, say how to
                    // move it on purpose: this is the same endpoint that renames.
                    if existing != plan.name {
                        return Err(Refusal::Conflict(
                            "name_mismatch",
                            format!(
                                "[channel] is named {existing:?}, not {:?}: a key \
                                     write never moves the name. Post \"action\": \
                                     \"rename\" with `new_name`.",
                                plan.name
                            ),
                        ));
                    }
                    put_str(channel_table(doc), "psk_b64", &key.value);
                    // Gap 10: the flag the operator asked for, or left alone.
                    // `put_bool` writes `use_aead = true|false` and removes the
                    // key on an absent request, so a plain rekey of a CTR
                    // channel never invents `use_aead = false` into a file the
                    // operator has not read.
                    if let Some(v) = plan.use_aead {
                        put_bool(channel_table(doc), "use_aead", v);
                    }
                    Ok(moved())
                }
                None => {
                    // A new `[channel]` block: same shape `[channel]` has in a
                    // file, with the AEAD flag only when it was asked for.
                    let mut text = format!(
                        "[channel]\nname = {}\npsk_b64 = {}",
                        quoted(&plan.name),
                        quoted(&key.value)
                    );
                    if let Some(v) = plan.use_aead {
                        text.push_str(&format!("\nuse_aead = {v}"));
                    }
                    text.push('\n');
                    Ok(Outcome::Append(text))
                }
            }
        }
        Action::Rename | Action::Remove => {
            let doing = match plan.action {
                Action::Rename => "rename",
                _ => "remove",
            };
            // Meshtastic has exactly one table, so "no such channel" has two
            // shapes — no table at all, and a table with a *different* name — and
            // both are a 409. The second one is the one that bites: a remove that
            // ignored the name would delete the only channel a node sends with
            // because the client asked about a name nobody typed.
            match held.as_deref() {
                Some(existing) if existing == plan.name => {}
                Some(existing) => {
                    return Err(Refusal::Conflict(
                        "no_such_channel",
                        format!(
                            "the file's `[channel]` is named {existing:?}, not {:?}, so there \
                             is no Meshtastic channel {:?} to {doing}",
                            plan.name, plan.name
                        ),
                    ))
                }
                None => {
                    return Err(Refusal::Conflict(
                        "no_such_channel",
                        format!(
                            "this file has no `[channel]` table, so there is no Meshtastic \
                             channel {:?} to {doing}. {}",
                            plan.name,
                            match plan.action {
                                Action::Rename => "post `\"action\": \"set\"` to create one",
                                _ => "there is nothing to remove",
                            }
                        ),
                    ))
                }
            }
            match plan.action {
                Action::Rename => {
                    let target = plan
                        .new_name
                        .as_deref()
                        .expect("plan() built a new_name for `rename`");
                    put_str(channel_table(doc), "name", target);
                    Ok(moved())
                }
                _ => {
                    doc.as_table_mut().remove("channel");
                    Ok(Outcome::Moved {
                        removed: Some(row("meshtastic", &plan.name, 0)),
                        // `[channel]` is the file's Meshtastic egress, so removing
                        // it moves the default — to the built-in `LongFast` row
                        // when armed, otherwise to nothing. `action_warnings`
                        // says what that means for sends.
                        tx_default_changed: true,
                    })
                }
            }
        }
    }
}

/// The `[[mc_channels]]` half of [`rewrite`]: set one block's key, rename it, or
/// remove it. A name that appears twice is refused by every action rather than
/// guessed at.
fn rewrite_mc(
    doc: &mut toml_edit::DocumentMut,
    path: &str,
    plan: &Plan,
) -> Result<Outcome, Refusal> {
    // Read the names first (an immutable pass), then mutate: the borrow checker
    // is not the reason, the answer is that "which block, and how many" is one
    // question and must be asked once.
    let names: Vec<Option<String>> = match doc.as_table().get("mc_channels") {
        Some(Item::ArrayOfTables(blocks)) => blocks
            .iter()
            .map(|b| b.get("name").and_then(Item::as_str).map(str::to_string))
            .collect(),
        Some(_) => {
            return Err(Refusal::File(format!(
                "{path} has an `mc_channels` that is not a `[[mc_channels]]` table: \
                     write that block once by hand"
            )))
        }
        None => Vec::new(),
    };
    let hits: Vec<usize> = names
        .iter()
        .enumerate()
        .filter(|(_, n)| n.as_deref() == Some(plan.name.as_str()))
        .map(|(i, _)| i)
        .collect();
    if hits.len() > 1 {
        return Err(Refusal::Conflict(
            "ambiguous_channel",
            format!(
                "{} `[[mc_channels]]` blocks share the name {:?} — one name cannot \
                     address two secrets. Merge them in the file.",
                hits.len(),
                plan.name
            ),
        ));
    }
    let missing = {
        let names = names
            .iter()
            .flatten()
            .map(|n| format!("{n:?}"))
            .collect::<Vec<_>>();
        let where_ = match names.len() {
            0 => " (this file has none)".to_string(),
            _ => format!(" — the file has {}", names.join(", ")),
        };
        // A remove of a name that is not there is not fixed by posting a `set`
        // with a different spelling, so the two actions get different advice.
        let way_out = match plan.action {
            Action::Remove => "there is nothing to remove".to_string(),
            _ => "post `\"action\": \"set\"` to create one".to_string(),
        };
        move || {
            Refusal::Conflict(
                "no_such_channel",
                format!(
                    "no `[[mc_channels]]` block is named {:?}{}: {way_out}",
                    plan.name, where_
                ),
            )
        }
    };
    match plan.action {
        Action::Set => {
            let key = plan.key.as_ref().expect("plan() built a key for `set`");
            match hits.first() {
                Some(&i) => {
                    put_str(
                        mc_blocks(doc)
                            .get_mut(i)
                            .expect("the index was just counted"),
                        "secret_b64",
                        &key.value,
                    );
                    Ok(moved())
                }
                None => Ok(Outcome::Append(mc_block(&plan.name, &key.value))),
            }
        }
        Action::Rename => {
            let target = plan
                .new_name
                .as_deref()
                .expect("plan() built a new_name for `rename`");
            let Some(&i) = hits.first() else {
                return Err(missing());
            };
            if names.iter().any(|n| n.as_deref() == Some(target)) {
                return Err(Refusal::Conflict(
                    "name_taken",
                    format!(
                        "the file already has a `[[mc_channels]]` named {target:?}: \
                             renaming {:?} to it would double one name. Remove or rename \
                             that row first.",
                        plan.name
                    ),
                ));
            }
            put_str(
                mc_blocks(doc)
                    .get_mut(i)
                    .expect("the index was just counted"),
                "name",
                target,
            );
            Ok(moved())
        }
        Action::Remove => {
            let Some(&i) = hits.first() else {
                return Err(missing());
            };
            mc_blocks(doc).remove(i);
            Ok(Outcome::Moved {
                removed: Some(row("meshcore", &plan.name, i)),
                // `mc_channels[0]` is the row a send signs with (file order), so
                // only the first row's removal moves the default.
                tx_default_changed: i == 0,
            })
        }
    }
}

/// A change made inside the document, with nothing removed.
fn moved() -> Outcome {
    Outcome::Moved {
        removed: None,
        tx_default_changed: false,
    }
}

/// The `[[mc_channels]]` form of an append, kept next to the keys it writes.
fn mc_block(name: &str, key_b64: &str) -> String {
    format!(
        "[[mc_channels]]\nname = {}\nsecret_b64 = {}\n",
        quoted(name),
        quoted(key_b64)
    )
}

/// Add a table block to the end of the document: a blank line before it, the
/// file's own trailing-newline habit respected.
fn append_block(base: &str, block: &str) -> String {
    let mut out = base.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(block);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Move one string value inside a table without disturbing the rest of the
/// document. An existing value is rewritten where it stands, keeping its own
/// decor — the ` = ` around it, the indentation, and any comment the operator
/// wrote beside it — so the diff moves exactly one line. A key the table does
/// not have is added to it.
fn put_str(table: &mut Table, key: &str, value: &str) {
    let mut new = toml_edit::Value::from(value);
    if let Some(Item::Value(old)) = table.get_mut(key) {
        // Whatever stood there (a string, or a key written as a number), the new
        // value wears its clothes: the line is the same line.
        *new.decor_mut() = old.decor().clone();
    }
    table.insert(key, Item::Value(new));
}

/// A boolean scalar, written the way a `[channel]` flag is read back:
/// `use_aead = true`. Keeps an existing line's decor like [`put_str`] does, so
/// the value changes and the file does not.
fn put_bool(table: &mut Table, key: &str, value: bool) {
    let mut new = toml_edit::Value::from(value);
    if let Some(Item::Value(old)) = table.get_mut(key) {
        *new.decor_mut() = old.decor().clone();
    }
    table.insert(key, Item::Value(new));
}

/// A TOML basic string, escapes and all — written through the parser's own idea
/// of quoting rather than `{:?}`, which Rust and TOML do not agree on.
fn quoted(s: &str) -> String {
    toml::to_string(s).unwrap_or_else(|_| format!("{s:?}"))
}

/// Every secret-looking string value in either text, longest first so a value
/// that happens to contain another is scrubbed in one piece.
///
/// `pub(crate)` because `advert_api` serves candidate text and diffs the same
/// way and must not keep a second copy of this rule (or of [`SECRET_HINTS`]).
pub(crate) fn secrets_in(base: &str, new: &str) -> Vec<String> {
    let mut out = Vec::new();
    for text in [base, new] {
        if let Ok(doc) = text.parse::<toml_edit::DocumentMut>() {
            collect_secrets(doc.as_table(), &mut out);
        }
    }
    out.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    out.dedup();
    out
}

fn is_secret(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    // The same exemption `config_api::is_secret` makes, and for the same reason:
    // `[mqtt] password_env = "RR_MQTT_PW"` names a variable, and fact 42 prints
    // that name on `/api/status` on purpose. Without this, `secrets_in` collected
    // the *name* and `scrub` cut it out of every `new_toml` and diff this route
    // served — so a writer that posted the candidate back would drop the line
    // that tells an operator where their password should come from.
    if k.ends_with("_env") {
        return false;
    }
    SECRET_HINTS.iter().any(|hint| k.contains(hint))
}

fn collect_secrets(table: &Table, out: &mut Vec<String>) {
    for (key, item) in table.iter() {
        match item {
            // A table is never itself a secret, but it is always walked: the
            // value is one key down (`[channel].psk_b64`).
            Item::Table(t) => collect_secrets(t, out),
            Item::ArrayOfTables(blocks) => {
                for block in blocks.iter() {
                    collect_secrets(block, out);
                }
            }
            Item::Value(v) => collect_value(key, v, out),
            Item::None => {}
        }
    }
}

fn collect_value(key: &str, value: &toml_edit::Value, out: &mut Vec<String>) {
    match value {
        toml_edit::Value::InlineTable(inner) => {
            for (k, v) in inner.iter() {
                collect_value(k, v, out);
            }
        }
        toml_edit::Value::Array(items) => {
            for v in items.iter() {
                collect_value(key, v, out);
            }
        }
        other => {
            // One exception to the key-name rule, and it belongs here rather than
            // in whichever route happens to serve the key: `[mqtt] url` is not a
            // secret-named key, but `mqtt://sue:hunter2@broker:1883` carries the
            // broker credential inside its value. `config_api::redact` strips the
            // same authority for the same reason; without this, a `new_toml` or a
            // diff whose context lines landed on that line would print a password.
            if key.eq_ignore_ascii_case("url") {
                if let Some(cred) = other.as_str().and_then(url_authority_secret) {
                    out.push(cred.to_string());
                }
            }
            if is_secret(key) {
                if let Some(s) = other.as_str() {
                    // An empty value is not a secret, and hiding it would make a
                    // missing key harder to notice than a redacted one.
                    if !s.is_empty() {
                        out.push(s.to_string());
                    }
                }
            }
        }
    }
}

/// The `user:password` authority of a URL, when it has one — the part of an
/// `[mqtt] url` value that is a secret even though the key is not called one.
/// `None` for a URL that names no user info, and for anything that is not a URL.
fn url_authority_secret(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, _) = rest.split_at(authority_end);
    let (user_info, host) = authority.rsplit_once('@')?;
    // A bare `mqtt://host` has no `@`; `mqtt://@host` has an empty authority, and
    // hiding nothing would only mangle the text.
    if user_info.is_empty() || host.is_empty() {
        return None;
    }
    Some(user_info)
}

/// Replace every secret value in a text with [`REDACTED`]. The quotes around it
/// stay, because the value was inside them: `psk_b64 = "[redacted]"` still reads
/// as TOML, which matters for a `new_toml` someone will read line by line.
pub(crate) fn scrub(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        out = out.replace(secret.as_str(), REDACTED);
    }
    out
}

#[cfg(test)]
mod tests {
    //! Graded on three things the contract promises: the **file** moves exactly
    //! one line (so the rewrite is surgical, not a re-render), the **answer**
    //! carries no key material in any encoding, and a **refusal** leaves the file
    //! byte for byte alone. The tests may read the file; the client may not.
    //! Every key here is synthetic.

    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    use crate::config::Config;
    use crate::server::Shared;
    use crate::web::router;

    static RUNS: AtomicUsize = AtomicUsize::new(0);

    /// A MeshCore file with two channels, a comment on each key line, and tables
    /// after the blocks: the three things a re-serialising editor destroys.
    const MC: &str = r#"
# rustrepeater — channels-api fixture
[device]
name = "channels-api-test"

[radio]
name = "bench-1"
backend = "sim"
[radio.sim]
medium = "channels-api-test"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[[mc_channels]]
name = "dmb"
secret_b64 = "AAAAAAAAAAAAAAAAAAAAAA=="   # 16 bytes of zeros

[[mc_channels]]
name = "public"
secret_b64 = "AgICAgICAgICAgICAgICAg=="   # 16 bytes of 0x02

[relay]
role = "client"

[web]
listen = "127.0.0.1:0"
"#;

    /// The same bench with a Meshtastic `[channel]` in the middle of the file, so
    /// an in-place move cannot be confused with an append.
    const MT: &str = r#"
[device]
name = "channels-api-test"

[radio]
backend = "sim"
[radio.sim]
medium = "channels-api-mt"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[channel]
name = "dmb"
psk_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="   # 0x00..0x1f

[relay]
role = "client"

[web]
listen = "127.0.0.1:0"
"#;

    /// The same bench before anyone gave it a channel.
    const MT_BARE: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "channels-api-bare"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[relay]
role = "client"

[web]
listen = "127.0.0.1:0"
"#;

    /// `[web] key_edits = "any"`: network peers may write keys. `validate` only
    /// allows that alongside a credential, so this fixture has one — and the tests
    /// therefore exercise the password gate for real.
    const ANY: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "channels-api-any"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[web]
listen = "127.0.0.1:0"
admin_password = "fixture-password"
key_edits = "any"
"#;

    /// A listener that leaves the host, with the default `key_edits`.
    const WIDE: &str = r#"
[radio]
backend = "sim"
[radio.sim]
medium = "channels-api-wide"

[slot]
name = "meshcore-us"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[web]
listen = "10.0.0.1:8090"
admin_password = "fixture-password"
"#;

    /// 32 bytes, 0x00..0x1f.
    const KEY32: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    /// What `MC`'s `dmb` channel already holds: 16 zero bytes.
    const MC_OLD: &str = "AAAAAAAAAAAAAAAAAAAAAA==";
    /// The other channel in `MC`, which no test asks about and which therefore
    /// must not move, and must not be served either.
    const MC_OTHER: &str = "AgICAgICAgICAgICAgICAg==";

    fn decode(text: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .expect("fixture base64")
    }
    fn hex(bytes: &[u8], upper: bool) -> String {
        bytes
            .iter()
            .map(|b| {
                if upper {
                    format!("{b:02X}")
                } else {
                    format!("{b:02x}")
                }
            })
            .collect()
    }

    fn tmp_dir() -> PathBuf {
        let preferred = PathBuf::from("/tmp/opencode");
        if preferred.is_dir() {
            preferred
        } else {
            std::env::temp_dir()
        }
    }

    /// A run that really was started from a config file: `Api::new` reads
    /// `running_text` back from `Config::source`, and this endpoint writes that
    /// file, so both halves can only be tested by having one.
    struct Run {
        path: PathBuf,
    }

    impl Run {
        fn new(text: &str) -> Self {
            let path = tmp_dir().join(format!(
                "rr-channels-{}-{}.toml",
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
            Arc::new(Api::new(shared, &cfg))
        }

        fn text(&self) -> String {
            std::fs::read_to_string(&self.path).expect("read the file back")
        }
        /// The file as bytes, because "the refusal did not touch it" is an
        /// assertion about bytes, not about a re-parsed document.
        fn bytes(&self) -> Vec<u8> {
            std::fs::read(&self.path).expect("read the file back")
        }
        fn backup(&self) -> PathBuf {
            PathBuf::from(format!("{}.bak", self.path.display()))
        }
        fn mode(&self) -> u32 {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&self.path)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777
        }
        fn set_mode(&self, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(mode))
                .expect("chmod the fixture");
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.backup());
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// The lines a diff says moved (no headers, no context).
    fn moved_lines(diff: &str) -> Vec<&str> {
        diff.lines()
            .filter(|l| {
                (l.starts_with('+') || l.starts_with('-'))
                    && !l.starts_with("+++")
                    && !l.starts_with("---")
            })
            .collect()
    }

    /// The line numbers two versions of a file disagree on, by index.
    fn moved_indexes(before: &str, after: &str) -> Vec<usize> {
        let b: Vec<&str> = before.lines().collect();
        let a: Vec<&str> = after.lines().collect();
        assert_eq!(
            a.len(),
            b.len(),
            "a line was added or removed: {} -> {}",
            b.len(),
            a.len()
        );
        (0..b.len()).filter(|i| a[*i] != b[*i]).collect()
    }

    fn local() -> Option<SocketAddr> {
        Some("127.0.0.1:5000".parse().expect("loopback"))
    }
    fn remote() -> Option<SocketAddr> {
        Some("10.0.0.7:5000".parse().expect("a network peer"))
    }

    /// `{"protocol": …, "name": …}` plus the caller's own keys.
    fn body(protocol: &str, name: &str, extra: Value) -> String {
        let mut out = json!({"protocol": protocol, "name": name});
        if let Some(map) = extra.as_object() {
            for (k, v) in map {
                out[k] = v.clone();
            }
        }
        out.to_string()
    }

    /// POST it. `password` is the admin password this repo's `[web]` fixtures ask
    /// for (`None` presents no credential at all), `peer` is the address the real
    /// server attaches. The third value is the **raw** body, because "the key is
    /// not in the answer" is a fact about bytes, not about a parsed `Value`.
    async fn post(
        api: Arc<Api>,
        text: &str,
        peer: Option<SocketAddr>,
    ) -> (StatusCode, Value, String) {
        send(api, text, peer, Some("fixture-password")).await
    }

    async fn send(
        api: Arc<Api>,
        text: &str,
        peer: Option<SocketAddr>,
        password: Option<&str>,
    ) -> (StatusCode, Value, String) {
        use base64::Engine as _;
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/config/channels")
            .header("content-type", "application/json");
        if let Some(pw) = password {
            let b64 = base64::engine::general_purpose::STANDARD.encode(format!("admin:{pw}"));
            builder = builder.header("authorization", format!("Basic {b64}"));
        }
        let mut request = builder
            .body(Body::from(text.to_string()))
            .expect("build the request");
        if let Some(addr) = peer {
            request.extensions_mut().insert(ConnectInfo(addr));
        }
        let res = router(api).oneshot(request).await.expect("the router");
        let status = res.status();
        let bytes = res.collect().await.expect("the body collects").to_bytes();
        let raw = String::from_utf8_lossy(&bytes).into_owned();
        (
            status,
            serde_json::from_str(&raw).unwrap_or(Value::Null),
            raw,
        )
    }

    /// Assert an answer carries none of a key: not the base64, not its bytes in
    /// hex, not even the first eight of either.
    fn assert_no_key(raw: &str, b64: &str, key: &[u8]) {
        assert!(!raw.contains(b64), "the base64 key is in the answer");
        let head = &key[..key.len().min(8)];
        for form in [hex(head, false), hex(head, true)] {
            assert!(!raw.contains(&form), "{form} is in the answer");
        }
    }

    // ---------------------------------------------------------------------
    // The write: one line moves, and the value never shows.
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn a_known_key_moves_one_line_and_is_never_shown() {
        let run = Run::new(MC);
        let before = run.text();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["generated"], false);
        assert_eq!(v["data"]["bytes"], 32);
        assert_eq!(
            v["data"]["restart_required"], true,
            "a new key is a new run"
        );
        assert_eq!(v["data"]["written"], run.path.display().to_string());
        assert_eq!(
            v["data"]["matches_running"], false,
            "the file now holds a key this run never armed"
        );
        assert!(v["data"]["note"]
            .as_str()
            .unwrap()
            .contains("restart to bind"));

        // The read-side object, derived from the key that was just written.
        let ch = &v["data"]["channel"];
        let key = decode(KEY32);
        assert_eq!(ch["protocol"], "meshcore");
        assert_eq!(ch["name"], "dmb");
        assert_eq!(ch["index"], 0);
        assert_eq!(ch["is_tx_default"], true, "mc_channels[0] is the egress");
        assert_eq!(ch["key"]["ok"], true);
        assert_eq!(ch["key"]["bytes"], 32);
        assert_eq!(ch["key"]["error"], Value::Null);
        assert_eq!(
            ch["hash"].as_str().expect("a 2-hex hash"),
            format!(
                "{:02X}",
                rustmesh_meshcore::channel::channel_hash_variants(&key).0
            )
        );

        // The diff moves exactly the key's line, and shows it moving without
        // showing the value on either side.
        let diff = v["data"]["diff"].as_str().expect("a diff");
        let moved = moved_lines(diff);
        assert_eq!(moved.len(), 2, "one line moved:\n{diff}");
        assert!(moved[0].starts_with("-secret_b64 = "), "{diff}");
        assert!(moved[1].starts_with("+secret_b64 = "), "{diff}");
        for line in &moved {
            assert!(line.contains(REDACTED), "the value is not redacted: {line}");
        }
        assert!(v["data"]["new_toml"]
            .as_str()
            .unwrap()
            .contains(&format!("secret_b64 = \"{REDACTED}\"")));

        // On disk, the same promise in bytes: one line, comment kept.
        let after = run.text();
        let moved = moved_indexes(&before, &after);
        assert_eq!(moved.len(), 1, "only the key line moved:\n{after}");
        let line = after.lines().nth(moved[0]).expect("the moved line");
        assert!(line.starts_with("secret_b64 = \""));
        assert!(line.contains(KEY32), "{line}");
        assert!(
            line.ends_with("# 16 bytes of zeros"),
            "the line's own comment stayed with it: {line}"
        );
        assert!(
            after.contains(&format!("secret_b64 = \"{MC_OTHER}\"   # 16 bytes of 0x02")),
            "the channel nobody touched moved:\n{after}"
        );
        assert!(after.contains("[relay]\nrole = \"client\""));
        assert!(after.contains("# rustrepeater — channels-api fixture"));
        check(&after).expect("the written file still parses and validates");

        // The backup is the file as it was.
        assert_eq!(
            std::fs::read_to_string(run.backup()).expect("a .bak"),
            before
        );

        // And the answer carries no key material: not the one it wrote, not the
        // ones it read past on the way.
        assert_no_key(&raw, KEY32, &key);
        assert_no_key(&raw, MC_OLD, &decode(MC_OLD));
        assert_no_key(&raw, MC_OTHER, &decode(MC_OTHER));
    }

    #[tokio::test]
    async fn a_generated_key_lands_on_disk_and_never_in_the_answer() {
        let run = Run::new(MC);
        let before = run.text();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshcore",
                "lab",
                json!({"generate": true, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["generated"], true);
        assert_eq!(v["data"]["bytes"], 32, "32 unless asked otherwise");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["restart_required"], true);
        let ch = &v["data"]["channel"];
        assert_eq!(ch["index"], 2, "appended after the file's two channels");
        assert_eq!(ch["is_tx_default"], false);
        assert_eq!(ch["key"]["ok"], true);
        assert_eq!(ch["key"]["bytes"], 32);
        let hash = ch["hash"].as_str().expect("a hash");
        assert_eq!(hash.len(), 2);
        assert_eq!(hash, hash.to_uppercase(), "two uppercase hex digits");

        let after = run.text();
        let cfg = check(&after)
            .expect("the appended file parses and validates")
            .0;
        assert_eq!(cfg.mc_channels.len(), 3);
        let added = cfg
            .mc_channels
            .iter()
            .find(|c| c.name == "lab")
            .expect("the new block");
        let secret = added.secret().expect("a usable key");
        assert_eq!(secret.len(), 32, "read back from disk");
        assert_eq!(
            added.secret_b64.as_deref(),
            Some(
                base64::engine::general_purpose::STANDARD
                    .encode(&secret)
                    .as_str()
            )
        );

        // Appended after the last table, where a header means what it says, and
        // the file that was there is still there byte for byte.
        assert!(after.starts_with(&before), "the old bytes moved:\n{after}");
        let tail = &after[before.len()..];
        assert!(
            tail.starts_with("\n[[mc_channels]]\nname = \"lab\"\nsecret_b64 = \""),
            "{tail:?}"
        );
        assert!(tail.ends_with("\"\n"));
        assert_eq!(after.matches("[[mc_channels]]").count(), 3);

        assert_no_key(
            &raw,
            added.secret_b64.as_deref().expect("a written key"),
            &secret,
        );
        assert!(v["data"]["new_toml"]
            .as_str()
            .unwrap()
            .contains(&format!("name = \"lab\"\nsecret_b64 = \"{REDACTED}\"")));
    }

    #[tokio::test]
    async fn a_generated_16_byte_meshtastic_key_replaces_the_psk_in_place() {
        let run = Run::new(MT);
        let before = run.text();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"generate": true, "bytes": 16, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["bytes"], 16);
        assert_eq!(v["data"]["generated"], true);
        assert_eq!(v["data"]["channel"]["key"]["bytes"], 16);
        assert_eq!(v["data"]["channel"]["is_tx_default"], true);

        let after = run.text();
        let cfg = check(&after).expect("the written file validates").0;
        let channel = cfg.channel.clone().expect("[channel] is still there");
        assert_eq!(channel.name, "dmb", "the name was not touched");
        let psk = channel.psk().expect("a usable PSK");
        assert_eq!(psk.len(), 16, "AES-128 as asked");
        assert_eq!(
            v["data"]["channel"]["hash"].as_str().unwrap(),
            format!(
                "{:02X}",
                rustmesh_meshtastic::crypto::channel_hash(b"dmb", &psk)
            )
        );

        // In place, not appended: one line, and still exactly one `[channel]`.
        assert_eq!(moved_indexes(&before, &after).len(), 1, "{after}");
        assert_eq!(after.matches("[channel]").count(), 1);
        assert!(after.contains("name = \"dmb\""));
        assert!(after.contains("[relay]\nrole = \"client\""));
        assert_no_key(&raw, &channel.psk_b64, &psk);
    }

    #[tokio::test]
    async fn a_meshtastic_channel_the_file_does_not_have_yet_is_appended() {
        let run = Run::new(MT_BARE);
        let before = run.text();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["channel"]["name"], "dmb");
        assert_eq!(v["data"]["channel"]["index"], 0);
        assert_eq!(v["data"]["channel"]["is_tx_default"], true);
        assert_eq!(v["data"]["channel"]["key"]["bytes"], 32);

        let after = run.text();
        let cfg = check(&after).expect("the appended file validates").0;
        assert_eq!(
            cfg.channel
                .clone()
                .expect("the appended table")
                .psk()
                .unwrap(),
            decode(KEY32)
        );
        assert!(after.starts_with(&before));
        assert!(after.ends_with(&format!(
            "\n[channel]\nname = \"dmb\"\npsk_b64 = \"{KEY32}\"\n"
        )));
        assert!(
            after.find("[channel]").unwrap() > after.find("[relay]").unwrap(),
            "the block landed after the last table"
        );
        assert_no_key(&raw, KEY32, &decode(KEY32));
    }

    /// A `[channel]` that names a channel but has no key line: the key is added
    /// *into that table*, not appended at the end of the file, and a key the
    /// parser never saw has no decor of its own — so this is the case where a
    /// hand-written ` = ` could go missing or land after the next header.
    #[tokio::test]
    async fn a_table_with_no_key_line_gets_one_inside_itself() {
        let run = Run::new(MT);
        let api = run.api();
        let keyless = MT.replace(
            "psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"   # 0x00..0x1f\n",
            "",
        );
        assert_ne!(keyless, MT, "the fixture's key line was not removed");
        std::fs::write(&run.path, &keyless).expect("strip the key line");
        let (status, v, raw) = post(
            api,
            &body(
                "meshtastic",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["channel"]["key"]["bytes"], 32);

        let after = run.text();
        let cfg = check(&after)
            .expect("the file with a key in it validates")
            .0;
        assert_eq!(
            cfg.channel.clone().expect("[channel]").psk().unwrap(),
            decode(KEY32)
        );
        let line = after
            .lines()
            .find(|l| l.starts_with("psk_b64 = "))
            .expect("the key line exists");
        assert!(line.ends_with(&format!("\"{KEY32}\"")), "{line}");
        assert!(
            after.find("psk_b64").unwrap() < after.find("[relay]").unwrap(),
            "the key went into [channel], not after [relay]:\n{after}"
        );
        assert_eq!(after.matches("[channel]").count(), 1);
        assert_no_key(&raw, KEY32, &decode(KEY32));
    }

    /// The documented deviation from the endpoint's own summary line: a key write
    /// that moves nothing says so, instead of asserting a restart.
    #[tokio::test]
    async fn writing_the_key_the_file_already_holds_is_a_no_op() {
        let run = Run::new(MC);
        let before = run.text();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"secret_b64": MC_OLD, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false);
        assert_eq!(v["data"]["diff"], "");
        assert_eq!(v["data"]["action"], "set", "the default is echoed back");
        assert_eq!(v["data"]["removed"], Value::Null, "a set removes nothing");
        assert_eq!(
            v["data"]["tx_default_changed"], false,
            "a key write never moves the row a send signs with"
        );
        assert_eq!(
            v["data"]["restart_required"], false,
            "nothing moved, so no run has to change"
        );
        assert_eq!(v["data"]["matches_running"], true);
        assert!(v["data"]["note"]
            .as_str()
            .unwrap()
            .contains("already said this"));
        assert_eq!(run.text(), before, "the file must not move");
        assert_no_key(&raw, MC_OLD, &decode(MC_OLD));
    }

    // ---------------------------------------------------------------------
    // Refusals: the file is the thing being asserted about.
    // ---------------------------------------------------------------------

    /// Every way this endpoint says *no* — and the promise that none of them
    /// touched the file. A 400 that also rewrote the config would be the worst
    /// kind of bug: the operator's file changed by a request that failed.
    #[tokio::test]
    async fn every_refusal_leaves_the_file_byte_for_byte_alone() {
        let duplicated = MC.replace("name = \"public\"", "name = \"dmb\"");
        assert_ne!(duplicated, MC, "the fixture's duplicate was not made");

        let cases: Vec<(&str, &str, String, StatusCode, Option<&str>)> = vec![
            (
                "a 15-byte key",
                MC,
                body(
                    "meshcore",
                    "dmb",
                    json!({"secret_b64": "AAAAAAAAAAAAAAAAAAAA"}),
                ),
                StatusCode::BAD_REQUEST,
                Some("bad_key"),
            ),
            (
                "not base64 at all",
                MC,
                body("meshcore", "dmb", json!({"secret_b64": "not base64 !!"})),
                StatusCode::BAD_REQUEST,
                Some("bad_key"),
            ),
            (
                "both key forms",
                MC,
                body(
                    "meshcore",
                    "dmb",
                    json!({"secret_b64": KEY32, "generate": true}),
                ),
                StatusCode::BAD_REQUEST,
                Some("bad_request"),
            ),
            (
                "neither key form",
                MC,
                body("meshcore", "dmb", Value::Null),
                StatusCode::BAD_REQUEST,
                Some("bad_request"),
            ),
            (
                "`bytes` with a key in hand",
                MC,
                body("meshcore", "dmb", json!({"secret_b64": KEY32, "bytes": 16})),
                StatusCode::BAD_REQUEST,
                Some("bad_request"),
            ),
            (
                "a key length nobody supports",
                MC,
                body("meshcore", "dmb", json!({"generate": true, "bytes": 24})),
                StatusCode::BAD_REQUEST,
                Some("bad_key"),
            ),
            (
                "an airframe that does not exist",
                MC,
                body("aprs", "dmb", json!({"generate": true})),
                StatusCode::BAD_REQUEST,
                None,
            ),
            (
                "no name",
                MC,
                body("meshcore", "   ", json!({"generate": true})),
                StatusCode::BAD_REQUEST,
                None,
            ),
            (
                "a body that is not JSON",
                MC,
                "[1,2,3]".into(),
                StatusCode::BAD_REQUEST,
                None,
            ),
            (
                "a key spelled `psk_b64`",
                MC,
                body("meshcore", "dmb", json!({"psk_b64": KEY32})),
                StatusCode::BAD_REQUEST,
                None,
            ),
            (
                "renaming the Meshtastic channel",
                MT,
                body("meshtastic", "public", json!({"secret_b64": KEY32})),
                StatusCode::CONFLICT,
                Some("name_mismatch"),
            ),
            (
                "a name the file has twice",
                &duplicated,
                body("meshcore", "dmb", json!({"secret_b64": KEY32})),
                StatusCode::CONFLICT,
                Some("ambiguous_channel"),
            ),
            (
                "a rename of a name the file has twice",
                &duplicated,
                body(
                    "meshcore",
                    "dmb",
                    json!({"action": "rename", "new_name": "third"}),
                ),
                StatusCode::CONFLICT,
                Some("ambiguous_channel"),
            ),
            (
                "a remove of a name the file has twice",
                &duplicated,
                body("meshcore", "dmb", json!({"action": "remove"})),
                StatusCode::CONFLICT,
                Some("ambiguous_channel"),
            ),
        ];
        for (what, fixture, text, want_status, want_code) in cases {
            let run = Run::new(fixture);
            let before = run.bytes();
            let (status, v, raw) = post(run.api(), &text, local()).await;
            assert_eq!(status, want_status, "{what}: {v}");
            assert_eq!(v["ok"], false, "{what}");
            assert!(v["error"].is_string(), "{what}: {v}");
            match want_code {
                Some(code) => assert_eq!(v["code"], code, "{what}: {v}"),
                None => assert!(v["code"].is_null(), "{what} invented a code: {v}"),
            }
            assert_eq!(run.bytes(), before, "{what} moved the file");
            assert!(
                !run.backup().exists(),
                "{what} wrote a backup without writing the file"
            );
            assert_no_key(&raw, KEY32, &decode(KEY32));
        }
    }

    /// A candidate the file accepts and `Config::validate` does not: the answer
    /// is the 400 `slots` uses — the text to fix and its diff — not a bare
    /// sentence, because the operator has to edit something. The realistic shape
    /// of this is an edit made in the file after the run started (the run's own
    /// config validated, or it would not be running), so that is how it is built.
    #[tokio::test]
    async fn a_candidate_that_fails_validation_comes_back_with_the_text_to_fix() {
        let run = Run::new(MC);
        let api = run.api();
        let edited = MC.replace("role = \"client\"", "role = \"client\"\nbogus = 1");
        std::fs::write(&run.path, &edited).expect("edit the file after startup");
        let (status, v, raw) = post(
            api,
            &body("meshcore", "dmb", json!({"secret_b64": KEY32})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("bogus"), "{v}");
        assert_eq!(v["changed"], true, "the key line really did move");
        let new = v["new_toml"].as_str().expect("the text to fix");
        assert!(new.contains("bogus = 1"));
        assert!(new.contains(&format!("secret_b64 = \"{REDACTED}\"")));
        assert!(!v["diff"].as_str().unwrap().is_empty());
        assert_eq!(
            run.bytes(),
            edited.as_bytes(),
            "a refused candidate is never written"
        );
        assert!(!run.backup().exists());
        assert_no_key(&raw, KEY32, &decode(KEY32));
    }

    /// A run with no file behind it cannot be asked to write one.
    #[tokio::test]
    async fn a_run_with_no_config_file_refuses_rather_than_inventing_one() {
        let mut cfg: Config = toml::from_str(MC).expect("the fixture parses");
        cfg.validate().expect("the fixture validates");
        cfg.source = None;
        let shared = Arc::new(Shared::new("web", vec![]));
        let api = Arc::new(Api::new(shared, &cfg));
        let (status, v, _) = post(
            api,
            &body("meshcore", "dmb", json!({"secret_b64": KEY32})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("no config file"),
            "{v}"
        );
    }

    /// The file the run armed from and the file on disk are different things, and
    /// this endpoint reads the disk. When the disk version is not TOML any more
    /// there is no table to move a key into, and guessing is not the answer.
    #[tokio::test]
    async fn a_file_that_no_longer_parses_is_refused_with_the_way_out() {
        let run = Run::new(MC);
        let api = run.api();
        let broken = MC.replace("[relay]\nrole = \"client\"", "[relay\nrole = \"client\"");
        std::fs::write(&run.path, &broken).expect("break the file");
        let (status, v, _) = post(
            api,
            &body("meshcore", "dmb", json!({"secret_b64": KEY32})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        let err = v["error"].as_str().expect("a reason");
        assert!(err.contains("no longer parses"), "{err}");
        assert!(
            err.contains("POST /api/config/apply"),
            "and the way out: {err}"
        );
        assert_eq!(
            run.text(),
            broken,
            "the broken file is still broken, unchanged"
        );
        assert!(!run.backup().exists());
    }

    // ---------------------------------------------------------------------
    // Who may write a key.
    // ---------------------------------------------------------------------

    /// The gate is about the *peer*, not the credential: a password over cleartext
    /// authenticates without encrypting, so on a run that listens beyond loopback
    /// a key posted from the network has already crossed it in cleartext.
    #[tokio::test]
    async fn a_network_peer_may_not_write_a_key_to_a_loopback_run() {
        let run = Run::new(WIDE);
        let before = run.bytes();
        let (status, v, raw) = post(
            run.api(),
            &body("meshcore", "dmb", json!({"generate": true})),
            remote(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["code"], "not_loopback");
        let err = v["error"].as_str().expect("a reason");
        assert!(err.contains("ssh -L"), "and the way to do it anyway: {err}");
        assert!(
            err.contains("key_edits"),
            "and the flag that would allow it: {err}"
        );
        assert_eq!(run.bytes(), before, "a refused peer writes nothing");
        assert!(
            !raw.contains("secret_b64"),
            "not even the shape of the file: {raw}"
        );
    }

    /// The same request from loopback is a write. This is the whole point of the
    /// gate: it is not a second login prompt, it is a different answer.
    #[tokio::test]
    async fn the_same_request_from_loopback_is_a_write_even_on_a_wide_bind() {
        let run = Run::new(WIDE);
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "lab",
                json!({"generate": true, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["channel"]["name"], "lab");
        assert!(run.text().contains("[[mc_channels]]"));
    }

    /// `[web] key_edits = "any"` is the operator saying the trade is acceptable.
    /// It requires a credential, so this also proves the password gate is real:
    /// without the header the request never reaches the write.
    #[tokio::test]
    async fn key_edits_any_lets_a_network_peer_write_and_still_asks_for_the_password() {
        let run = Run::new(ANY);
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "lab",
                json!({"generate": true, "restart": false}),
            ),
            remote(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["generated"], true);

        let run = Run::new(ANY);
        let before = run.bytes();
        let (status, v, _) = send(
            run.api(),
            &body("meshcore", "lab", json!({"generate": true})),
            remote(),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{v}");
        assert_eq!(
            run.bytes(),
            before,
            "an unauthenticated request writes nothing"
        );
    }

    /// A request with no peer address is only the test harness's problem in
    /// production (`web::start` always attaches one), so the fallback is the
    /// listener: a loopback bind cannot be reached from off-host, a wider one can.
    #[tokio::test]
    async fn a_request_with_no_peer_address_is_judged_by_the_listener() {
        let run = Run::new(MC);
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "lab",
                json!({"generate": true, "restart": false}),
            ),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(
            run.text().contains("[[mc_channels]]"),
            "a loopback bind needs no address"
        );

        let run = Run::new(WIDE);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &body("meshcore", "lab", json!({"generate": true})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["code"], "not_loopback");
        assert_eq!(run.bytes(), before);
    }

    // ---------------------------------------------------------------------
    // The file's mode, because the file now holds a key.
    // ---------------------------------------------------------------------

    #[tokio::test]
    async fn writing_a_key_into_a_world_readable_file_tightens_it_and_says_so() {
        let run = Run::new(MC);
        run.set_mode(0o644);
        assert_eq!(run.mode(), 0o644);
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(run.mode(), 0o600, "a key must not be group-readable");
        let warnings = v["data"]["warnings"].as_array().expect("warnings");
        assert!(
            warnings.iter().any(|w| {
                let w = w.as_str().unwrap_or_default();
                w.contains("644 -> 600")
            }),
            "the tightening is reported, not done silently: {warnings:?}"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(run.backup())
                .expect("the backup exists")
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "the backup holds the old key too"
        );
    }

    // ---------------------------------------------------------------------
    // The helpers, where a mistake would be silent.
    // ---------------------------------------------------------------------

    /// `scrub` is the only thing between the file and the wire, so it is tested
    /// against the shapes a config actually has: a value that contains another,
    /// an array, an inline table, and a nested table.
    #[test]
    fn every_secret_shaped_value_is_cut_out_of_the_text() {
        let text = r#"
[channel]
name = "dmb"
psk_b64 = "AAECAwQFBgcICQoLDA0ODw=="

[[mc_channels]]
name = "dmb"
secret_b64 = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8="

[web]
token = "s3cret-token"
listen = "127.0.0.1:8080"
psk_files = ["/etc/psk_a", "/etc/psk_b"]
inner = { apikey = "abc123", label = "harmless" }

[mc_advertise]
key = "/home/op/.config/rustrepeater/mc-identity.key"
"#;
        let secrets = secrets_in(text, text);
        let out = scrub(text, &secrets);
        for gone in [
            "AAECAwQFBgcICQoLDA0ODw==",
            KEY32,
            "s3cret-token",
            "abc123",
            "/etc/psk_a",
            "/etc/psk_b",
        ] {
            assert!(!out.contains(gone), "{gone} survived the scrub");
        }
        // What is not a secret stays, so the text is still readable as a config:
        // `key` is a path, `label` never matched a hint, and a value under a
        // non-secret key is a filename, not a key.
        assert!(out.contains("/home/op/.config/rustrepeater/mc-identity.key"));
        assert!(out.contains("label = \"harmless\""));
        assert!(out.contains("name = \"dmb\""));
        assert!(out.contains(&format!("psk_b64 = \"{REDACTED}\"")));
        assert!(out.contains(&format!("token = \"{REDACTED}\"")));
        // An array's items inherit the key's name, so a list of keys is redacted
        // item by item and the list itself survives.
        assert!(
            out.contains("psk_files = [\"[redacted]\", \"[redacted]\"]"),
            "{out}"
        );
        // The value that contains another is cut in one piece, not in two.
        assert!(!out.contains(&format!("{REDACTED}{REDACTED}")));
        text.parse::<toml_edit::DocumentMut>()
            .expect("the fixture is TOML");
        out.parse::<toml_edit::DocumentMut>()
            .expect("a scrubbed config is still TOML");
    }

    /// An empty value is not a secret: hiding it would make "no key here" harder
    /// to see than a redaction that says something was removed.
    #[test]
    fn an_empty_value_is_left_alone() {
        let text = "[channel]\nname = \"dmb\"\npsk_b64 = \"\"\n";
        assert!(secrets_in(text, text).is_empty());
        assert_eq!(scrub(text, &secrets_in(text, text)), text);
    }

    #[test]
    fn an_appended_block_respects_the_files_own_line_endings() {
        // No trailing newline, and one blank line already: both get one blank
        // line before the new table and exactly one newline after it.
        for (base, want) in [
            (
                "[relay]\nrole = \"client\"",
                "[relay]\nrole = \"client\"\n\n[x]\nk = 1\n",
            ),
            (
                "[relay]\nrole = \"client\"\n",
                "[relay]\nrole = \"client\"\n\n[x]\nk = 1\n",
            ),
            (
                "[relay]\nrole = \"client\"\n\n",
                "[relay]\nrole = \"client\"\n\n[x]\nk = 1\n",
            ),
        ] {
            assert_eq!(append_block(base, "[x]\nk = 1\n"), want, "{base:?}");
        }
    }

    /// A name with a quote in it must not be able to end its own string and
    /// start a new key — `{:?}` is not TOML, so this goes through the parser.
    #[test]
    fn a_nasty_name_is_written_as_one_string() {
        let nasty = "d\"mb\nx = \"pwned";
        let line = format!("name = {}\n", quoted(nasty));
        let doc = line.parse::<toml_edit::DocumentMut>().expect("valid TOML");
        assert_eq!(doc["name"].as_str().expect("one string"), nasty);
        assert_eq!(
            doc.as_table().len(),
            1,
            "the name wrote a second key: {line}"
        );
    }

    #[test]
    fn a_key_is_only_ever_16_or_32_bytes() {
        let req = |extra: Value| -> ChannelBody {
            let text = body("meshcore", "dmb", extra);
            serde_json::from_str(&text).expect("the fixture request parses")
        };
        assert_eq!(
            key_material(&req(json!({"generate": true}))).unwrap().len,
            32
        );
        assert_eq!(
            key_material(&req(json!({"generate": true, "bytes": 16})))
                .unwrap()
                .len,
            16
        );
        assert_eq!(
            key_material(&req(json!({"secret_b64": MC_OLD})))
                .unwrap()
                .len,
            16
        );
        // A pasted key with padding whitespace is the same key: what a mail
        // client does to a line-wrapped base64 string is not a different secret.
        let padded = key_material(&req(json!({"secret_b64": format!("  {KEY32}\n")}))).unwrap();
        assert_eq!(padded.value, KEY32);
        assert_eq!(padded.len, 32);
        assert!(!padded.generated);
        for (extra, code) in [
            (json!({"generate": true, "bytes": 8}), Some("bad_key")),
            (json!({"secret_b64": "AAAA"}), Some("bad_key")),
            (
                json!({"secret_b64": KEY32, "generate": true}),
                Some("bad_request"),
            ),
            (json!({}), Some("bad_request")),
        ] {
            let err = match key_material(&req(extra.clone())) {
                Ok(k) => panic!("{extra} was accepted: {} bytes", k.len),
                Err(e) => e,
            };
            assert_eq!(err.1, code, "{extra}");
        }
    }

    /// Two generated keys in a row are not the same key. A CSPRNG wired to a
    /// fixed seed would pass every other test here.
    #[tokio::test]
    async fn two_generated_keys_differ() {
        let run = Run::new(MC);
        let (status, a, _) = post(
            run.api(),
            &body(
                "meshcore",
                "one",
                json!({"generate": true, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{a}");
        let (status, b, _) = post(
            run.api(),
            &body(
                "meshcore",
                "two",
                json!({"generate": true, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{b}");
        let (first, second) = (
            check(&run.text())
                .unwrap()
                .0
                .mc_channels
                .iter()
                .find(|c| c.name == "one")
                .unwrap()
                .secret_b64
                .clone(),
            check(&run.text())
                .unwrap()
                .0
                .mc_channels
                .iter()
                .find(|c| c.name == "two")
                .unwrap()
                .secret_b64
                .clone(),
        );
        assert_ne!(first, second, "the same key twice is not a generated key");
        assert_ne!(first.as_deref(), Some(MC_OLD));
    }

    // ---------------------------------------------------------------------
    // rename: a name moves, the key does not.
    // ---------------------------------------------------------------------

    /// The warnings, as strings, because every assertion about them is about
    /// wording an operator reads.
    fn warnings(v: &Value) -> Vec<String> {
        v["data"]["warnings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|w| w.as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A Meshtastic rename moves the *air*: the channel hash is name ⊕ key, so
    /// every peer that holds the old hash stops hearing this node. The answer has
    /// to say so with both hashes, and the file must show that only the name line
    /// moved — the key line, its comment and the block's position included.
    #[tokio::test]
    async fn a_meshtastic_rename_moves_the_hash_and_says_so() {
        let run = Run::new(MT);
        let before = run.text();
        let psk = decode(KEY32);
        let old = hex(
            &[rustmesh_meshtastic::crypto::channel_hash(b"dmb", &psk)],
            true,
        );
        let new = hex(
            &[rustmesh_meshtastic::crypto::channel_hash(b"dmb-2", &psk)],
            true,
        );
        assert_ne!(old, new, "the fixture would not be testing anything");

        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"action": "rename", "new_name": "dmb-2", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["action"], "rename");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(v["data"]["channel"]["name"], "dmb-2");
        assert_eq!(
            v["data"]["channel"]["hash"].as_str().unwrap(),
            new,
            "the served hash is the new name's, not the old one's"
        );
        assert_eq!(v["data"]["removed"], Value::Null);
        assert_eq!(
            v["data"]["tx_default_changed"], false,
            "the row a send signs with is still there, under a new name"
        );
        assert_eq!(v["data"]["bytes"], Value::Null, "a rename has no key");
        assert_eq!(v["data"]["generated"], false);
        assert_eq!(v["data"]["restart_required"], true);
        let warns = warnings(&v);
        assert!(
            warns.iter().any(|w| w.contains(&format!("{old} -> {new}"))),
            "the warning must name both hashes: {warns:?}"
        );
        assert!(warns.iter().any(|w| w.contains("name ⊕ key")), "{warns:?}");

        let after = run.text();
        assert_eq!(
            moved_indexes(&before, &after),
            vec![before
                .lines()
                .position(|l| l.starts_with("name = \"dmb\""))
                .unwrap()],
            "only the name line moved:\n{after}"
        );
        assert!(
            after.contains(
                "psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"   # 0x00..0x1f"
            ),
            "the key line and its comment are byte-identical:\n{after}"
        );
        assert!(
            after.find("[channel]").unwrap() < after.find("[relay]").unwrap(),
            "the block kept its place in the file:\n{after}"
        );
        assert_eq!(after.matches("[channel]").count(), 1);
        let cfg = check(&after)
            .expect("the renamed channel still validates")
            .0;
        assert_eq!(cfg.channel.as_ref().map(|c| c.name.as_str()), Some("dmb-2"));
        assert_eq!(
            cfg.channel.unwrap().psk().unwrap(),
            psk,
            "the key is the key"
        );
        assert_no_key(&raw, KEY32, &psk);
    }

    /// A MeshCore rename moves nothing on air — its hash comes from the secret
    /// alone — so it gets no hash warning. Saying it did would train the operator
    /// to ignore the Meshtastic one.
    #[tokio::test]
    async fn a_meshcore_rename_moves_no_hash_and_warns_about_it() {
        let run = Run::new(MC);
        let before = run.text();
        let held = check(&before).unwrap().0;
        let old_hash = summary(&held)["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "public")
            .unwrap()["hash"]
            .as_str()
            .unwrap()
            .to_string();

        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshcore",
                "public",
                json!({"action": "rename", "new_name": "public-2", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["channel"]["name"], "public-2");
        assert_eq!(v["data"]["channel"]["index"], 1);
        assert_eq!(v["data"]["channel"]["is_tx_default"], false);
        assert_eq!(
            v["data"]["channel"]["hash"].as_str().unwrap(),
            old_hash,
            "a MeshCore hash comes from the secret, so a rename cannot move it"
        );
        assert!(
            !warnings(&v).iter().any(|w| w.contains("hash")),
            "no hash warning for an airframe whose hash did not move: {:?}",
            warnings(&v)
        );

        let after = run.text();
        assert_eq!(
            moved_indexes(&before, &after),
            vec![before
                .lines()
                .position(|l| l == "name = \"public\"")
                .unwrap()],
            "only the name line moved:\n{after}"
        );
        assert!(after.contains("secret_b64 = \"AgICAgICAgICAgICAgICAg==\"   # 16 bytes of 0x02"));
        assert!(
            after.contains("name = \"dmb\""),
            "the other row is untouched"
        );
        assert_no_key(&raw, MC_OTHER, &decode(MC_OTHER));
        assert_no_key(&raw, MC_OLD, &decode(MC_OLD));
    }

    /// A rename is not a merge: two blocks under one name is the shape this
    /// endpoint refuses to *read*, so it must not be allowed to write one either.
    #[tokio::test]
    async fn a_rename_onto_a_taken_name_is_refused() {
        let run = Run::new(MC);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"action": "rename", "new_name": "public"}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "name_taken");
        assert!(v["error"].as_str().unwrap().contains("\"public\""), "{v}");
        assert_eq!(run.bytes(), before, "a refused rename writes nothing");
        assert!(!run.backup().exists());
    }

    /// Renaming something the file does not have is a 409, and the answer names
    /// what *is* there — the operator's next question is always that one.
    #[tokio::test]
    async fn a_rename_of_a_name_the_file_does_not_have_is_refused() {
        for (what, fixture, protocol) in [
            ("a MeshCore row", MC, "meshcore"),
            ("a Meshtastic table", MT, "meshtastic"),
            ("a file with no channel at all", MT_BARE, "meshtastic"),
        ] {
            let run = Run::new(fixture);
            let before = run.bytes();
            let (status, v, _) = post(
                run.api(),
                &body(
                    protocol,
                    "not-in-this-file",
                    json!({"action": "rename", "new_name": "whatever"}),
                ),
                local(),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{what}: {v}");
            assert_eq!(v["code"], "no_such_channel", "{what}: {v}");
            assert_eq!(run.bytes(), before, "{what} moved the file");
            assert!(!run.backup().exists());
        }
        // The MeshCore refusal lists the rows the file does have.
        let run = Run::new(MC);
        let (_, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "not-in-this-file",
                json!({"action": "rename", "new_name": "whatever"}),
            ),
            local(),
        )
        .await;
        let err = v["error"].as_str().unwrap();
        assert!(
            err.contains("\"dmb\"") && err.contains("\"public\""),
            "{err}"
        );
    }

    /// A rename that would produce a name the file already holds is refused for
    /// Meshtastic too — there is only one `[channel]`, so the check there is that
    /// the *table's* name is the one being renamed from, and any other name is
    /// `no_such_channel` rather than a silent rename of a table nobody named.
    #[tokio::test]
    async fn a_meshtastic_rename_only_moves_the_table_that_is_there() {
        let run = Run::new(MT);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshtastic",
                "public",
                json!({"action": "rename", "new_name": "public-2", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "no_such_channel");
        assert!(
            v["error"].as_str().unwrap().contains("\"dmb\""),
            "the answer names the channel the file really has: {v}"
        );
        assert_eq!(run.bytes(), before);
    }

    // ---------------------------------------------------------------------
    // remove: a row goes away, and the answer says what that did to sends.
    // ---------------------------------------------------------------------

    /// `mc_channels[0]` is the row a send signs with, so removing it moves the
    /// default onto whatever is next — a fact about file order the operator has
    /// to be told, in the words of the row that took over.
    #[tokio::test]
    async fn removing_the_meshcore_default_moves_the_default() {
        let run = Run::new(MC);
        let before = run.text();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"action": "remove", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["action"], "remove");
        assert_eq!(v["data"]["changed"], true);
        assert_eq!(
            v["data"]["removed"],
            json!({"protocol": "meshcore", "name": "dmb", "index": 0})
        );
        assert_eq!(v["data"]["channel"], Value::Null, "the row is gone");
        assert_eq!(v["data"]["tx_default_changed"], true);
        assert_eq!(v["data"]["bytes"], Value::Null);
        assert_eq!(v["data"]["generated"], false);
        assert!(
            warnings(&v)
                .iter()
                .any(|w| w.contains("\"public\"") && w.contains("default")),
            "the answer has to name the row that took over: {:?}",
            warnings(&v)
        );

        let after = run.text();
        let cfg = check(&after).expect("the file with one row validates").0;
        assert_eq!(cfg.mc_channels.len(), 1);
        assert_eq!(cfg.mc_channels[0].name, "public");
        let rows = summary(&cfg)["channels"].as_array().unwrap().clone();
        let mc: Vec<&Value> = rows
            .iter()
            .filter(|c| c["protocol"] == "meshcore")
            .collect();
        // The file kept a row, so the built-in `Public` row is listed beside it
        // but does not take the egress: `mc_channels[0]` keeps it.
        assert_eq!(mc.len(), 2, "{mc:?}");
        assert_eq!(mc[0]["is_tx_default"], true, "the next row is the egress");
        assert_eq!(mc[0]["index"], 0);
        assert_eq!(mc[1]["builtin"], true);
        assert_eq!(mc[1]["is_tx_default"], false, "a file row owns the egress");
        assert!(
            !after.contains("name = \"dmb\""),
            "the block is gone:\n{after}"
        );
        assert!(after.contains("name = \"public\""));
        assert!(
            after.matches("[[mc_channels]]").count() == 1,
            "one header left:\n{after}"
        );
        assert!(
            after.find("[[mc_channels]]").unwrap() < after.find("[relay]").unwrap(),
            "the surviving block kept its place:\n{after}"
        );
        assert!(
            after.ends_with(&before[before.find("[relay]").unwrap()..]),
            "everything after the blocks is byte-identical:\n{after}"
        );
        // The other row's key, and its comment, are exactly where they were.
        assert!(after.contains("secret_b64 = \"AgICAgICAgICAgICAgICAg==\"   # 16 bytes of 0x02"));
        assert_no_key(&raw, MC_OLD, &decode(MC_OLD));
        assert_no_key(&raw, MC_OTHER, &decode(MC_OTHER));
    }

    /// Removing a row that is *not* the default leaves the default alone — the
    /// flag is about the send path, not about the file having changed.
    #[tokio::test]
    async fn removing_a_row_that_is_not_the_default_leaves_the_default() {
        let run = Run::new(MC);
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshcore",
                "public",
                json!({"action": "remove", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["removed"]["index"], 1);
        assert_eq!(v["data"]["tx_default_changed"], false);
        assert!(
            !warnings(&v).iter().any(|w| w.contains("default")),
            "nothing moved: {:?}",
            warnings(&v)
        );
        let cfg = check(&run.text()).unwrap().0;
        assert_eq!(cfg.mc_channels.len(), 1);
        assert_eq!(cfg.mc_channels[0].name, "dmb");
    }

    /// A Meshtastic `[channel]` remove leaves the protocol with the built-in
    /// `LongFast` TX row when `[relay] default_channel` is on, so the send
    /// default moves rather than disappearing. The candidate still has to
    /// validate: a run with no `[channel]` is legal and can send on `LongFast`,
    /// and the warning is what tells the operator that.
    #[tokio::test]
    async fn removing_the_only_meshtastic_file_row_leaves_the_builtin_public_row() {
        let run = Run::new(MT);
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"action": "remove", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            v["data"]["removed"],
            json!({"protocol": "meshtastic", "name": "dmb", "index": 0})
        );
        assert_eq!(v["data"]["channel"], Value::Null);
        assert_eq!(v["data"]["tx_default_changed"], true);
        assert!(
            warnings(&v)
                .iter()
                .any(|w| w.contains("LongFast") && w.contains("Meshtastic")),
            "{:?}",
            warnings(&v)
        );

        let after = run.text();
        let cfg = check(&after)
            .expect("a config with no [channel] is still a config")
            .0;
        assert!(cfg.channel.is_none());
        assert!(!after.contains("[channel]"), "{after}");
        assert!(!after.contains("psk_b64"), "the key left with the row");
        assert!(after.contains("[relay]"), "the rest of the file is intact");
        let armed = summary(&cfg);
        let rows = armed["channels"].as_array().unwrap();
        let mt: Vec<_> = rows
            .iter()
            .filter(|c| c["protocol"] == "meshtastic")
            .collect();
        assert_eq!(mt.len(), 1);
        assert_eq!(mt[0]["name"], "LongFast");
        assert_eq!(mt[0]["hash"], "08");
        assert_eq!(mt[0]["builtin"], true);
        assert_no_key(&raw, KEY32, &decode(KEY32));
    }

    /// The last MeshCore row is the interesting case: the answer must say the
    /// protocol is empty rather than name a successor that does not exist.
    #[tokio::test]
    async fn removing_the_last_meshcore_row_empties_the_protocol() {
        let run = Run::new(MC);
        for name in ["dmb", "public"] {
            let (status, v, _) = post(
                run.api(),
                &body(
                    "meshcore",
                    name,
                    json!({"action": "remove", "restart": false}),
                ),
                local(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{name}: {v}");
            assert_eq!(v["data"]["tx_default_changed"], true, "{name}");
        }
        let after = run.text();
        let cfg = check(&after)
            .expect("a config with no mc_channels is still a config")
            .0;
        assert!(cfg.mc_channels.is_empty());
        assert!(!after.contains("[[mc_channels]]"), "{after}");
        assert!(after.contains("[relay]"), "the rest of the file is intact");
        // And the row is really gone: a second remove is the 409, not a no-op.
        let (status, v, _) = post(
            run.api(),
            &body("meshcore", "public", json!({"action": "remove"})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "no_such_channel");
        assert!(
            v["error"].as_str().unwrap().contains("this file has none"),
            "{v}"
        );
    }

    /// Removing something the file does not have is a 409 for both airframes, and
    /// the file does not move. The Meshtastic cases are the one that matters:
    /// there is only one `[channel]` table, so a remove that matched on "is there
    /// a table?" instead of "is it *this* channel?" would delete a node's only
    /// egress because the client asked about a name nobody typed.
    #[tokio::test]
    async fn removing_a_name_the_file_does_not_have_is_refused() {
        for (what, fixture, protocol) in [
            ("a MeshCore row", MC, "meshcore"),
            ("a Meshtastic table", MT, "meshtastic"),
            ("a file with no channel at all", MT_BARE, "meshtastic"),
        ] {
            let run = Run::new(fixture);
            let before = run.bytes();
            let (status, v, _) = post(
                run.api(),
                &body(protocol, "not-in-this-file", json!({"action": "remove"})),
                local(),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{what}: {v}");
            assert_eq!(v["code"], "no_such_channel", "{what}: {v}");
            assert_eq!(run.bytes(), before, "{what} moved the file");
            assert!(!run.backup().exists());
        }
    }

    // ---------------------------------------------------------------------
    // The action field itself.
    // ---------------------------------------------------------------------

    /// An unknown `action` is a 400 that names the three that exist. The failure
    /// this guards against is a client whose `action` was silently ignored: a
    /// typo must not become a key write, and it must not become a no-op either.
    #[tokio::test]
    async fn an_unknown_action_names_the_ones_that_exist() {
        let run = Run::new(MC);
        let before = run.bytes();
        let (status, v, _) = post(
            run.api(),
            &body("meshcore", "dmb", json!({"action": "deleete"})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["code"], "bad_request");
        let err = v["error"].as_str().unwrap();
        for action in ACTIONS {
            assert!(err.contains(action), "{action} is not named: {err}");
        }
        assert!(err.contains("deleete"), "the bad spelling is quoted: {err}");
        assert_eq!(run.bytes(), before);
    }

    /// `set` is the default, so a v1 body — no `action` at all — still writes, and
    /// an explicit `"set"` is the same request. That is what keeps every client
    /// written before the table became editable working.
    #[tokio::test]
    async fn an_absent_action_is_set_and_an_explicit_one_is_the_same_request() {
        let implicit = Run::new(MC);
        let explicit = Run::new(MC);
        let (a, va, _) = post(
            implicit.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        let (b, vb, _) = post(
            explicit.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"action": "set", "secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(a, StatusCode::OK, "{va}");
        assert_eq!(b, StatusCode::OK, "{vb}");
        assert_eq!(va["data"]["action"], "set");
        assert_eq!(vb["data"]["action"], "set");
        assert_eq!(va["data"]["diff"], vb["data"]["diff"]);
        assert_eq!(implicit.text(), explicit.text());
    }

    /// A rename or a remove that carries key material is a client that believes
    /// it changed a key. Saying "ok" to that would be the lie, so the body is
    /// refused and the file is not touched.
    #[tokio::test]
    async fn an_action_that_carries_key_material_is_refused() {
        let cases: Vec<(&str, Value)> = vec![
            (
                "rename with a key",
                json!({"action": "rename", "new_name": "x", "secret_b64": KEY32}),
            ),
            (
                "rename with generate",
                json!({"action": "rename", "new_name": "x", "generate": true}),
            ),
            (
                "rename with bytes",
                json!({"action": "rename", "new_name": "x", "bytes": 16}),
            ),
            (
                "remove with a key",
                json!({"action": "remove", "secret_b64": KEY32}),
            ),
            (
                "remove with generate",
                json!({"action": "remove", "generate": true}),
            ),
            (
                "remove with a new name",
                json!({"action": "remove", "new_name": "x"}),
            ),
            (
                "set with a new name",
                json!({"secret_b64": KEY32, "new_name": "x"}),
            ),
        ];
        for (what, extra) in cases {
            let run = Run::new(MC);
            let before = run.bytes();
            let (status, v, _) = post(run.api(), &body("meshcore", "dmb", extra), local()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {v}");
            assert_eq!(v["code"], "bad_request", "{what}: {v}");
            assert_eq!(run.bytes(), before, "{what} moved the file");
            assert!(!run.backup().exists());
        }
    }

    /// A rename to the name it already has is not a change, and a rename to
    /// nothing is not a name. Both are 400s about the request, not 409s about the
    /// file, and neither writes.
    #[tokio::test]
    async fn a_rename_needs_a_new_name_that_is_new() {
        let same = Run::new(MC);
        let before = same.bytes();
        let (status, v, _) = post(
            same.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"action": "rename", "new_name": "dmb"}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["code"], "bad_request");
        assert_eq!(
            same.bytes(),
            before,
            "a rename to the same name writes nothing"
        );

        let long = "x".repeat(65);
        for (what, target) in [
            ("empty", "   "),
            ("a control character", "dmb\u{7}"),
            ("too long", long.as_str()),
        ] {
            let run = Run::new(MC);
            let before = run.bytes();
            let (status, v, _) = post(
                run.api(),
                &body(
                    "meshcore",
                    "dmb",
                    json!({"action": "rename", "new_name": target}),
                ),
                local(),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {v}");
            assert_eq!(run.bytes(), before, "{what} moved the file");
        }
    }

    /// A name with a quote in it is one string in the file, for a rename too: the
    /// new name goes through the same quoting as a written key's.
    #[tokio::test]
    async fn a_renamed_channel_with_a_nasty_name_is_still_one_table() {
        let run = Run::new(MT);
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"action": "rename", "new_name": "a\"b = c", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let cfg = check(&run.text()).expect("the quoted name parses").0;
        assert_eq!(cfg.channel.unwrap().name, "a\"b = c");
        assert_eq!(v["data"]["channel"]["name"], "a\"b = c");
    }

    /// A rename of a row whose key the file cannot decode still has to work: the
    /// hash warning cannot name the old hash, and says so rather than inventing
    /// one. The unreadable value is still a secret-shaped value, so it stays out
    /// of the answer.
    #[tokio::test]
    async fn a_rename_of_a_channel_with_an_undecodable_key_says_it_cannot_name_the_hash() {
        let broken = MT.replace(
            "psk_b64 = \"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=\"   # 0x00..0x1f",
            "psk_b64 = \"zzz not base64\"   # deliberately unreadable",
        );
        assert_ne!(broken, MT);
        let run = Run::new(&broken);
        let before = run.bytes();
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"action": "rename", "new_name": "dmb-2", "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(
            warnings(&v).iter().any(|w| w.contains("unreadable")),
            "{:?}",
            warnings(&v)
        );
        assert_eq!(v["data"]["channel"]["hash"], Value::Null);
        assert_eq!(v["data"]["channel"]["key"]["ok"], false);
        assert_eq!(v["data"]["channel"]["name"], "dmb-2");
        assert!(run.text().contains("name = \"dmb-2\""));
        assert!(
            run.text().contains("zzz not base64"),
            "the file keeps the operator's own bytes"
        );
        assert!(
            !raw.contains("zzz not base64"),
            "the unreadable value is still scrubbed: {raw}"
        );
        assert!(v["data"]["new_toml"].is_string());
        assert_ne!(before, run.bytes(), "the name line moved");
    }

    /// Gap 10's append half: a `set` that creates the `[channel]` block writes
    /// the flag inside it — the block is built by hand there, so it is the one
    /// place a wrong spelling would reach disk unvalidated.
    #[tokio::test]
    async fn a_new_channel_block_carries_the_aead_flag_when_asked() {
        let run = Run::new(MT_BARE);
        assert!(!run.text().contains("[channel]"), "the fixture has none");
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"secret_b64": KEY32, "use_aead": true, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true);
        let after = run.text();
        assert!(
            after.contains("[channel]"),
            "a block was appended:\n{after}"
        );
        assert!(
            after.contains("use_aead = true"),
            "the flag is inside the new block:\n{after}"
        );
        assert_eq!(after.matches("use_aead").count(), 1);
        // And re-parsing it yields a row whose hash is the AEAD one.
        let cfg: crate::config::Config = toml::from_str(&after).expect("the file parses");
        let keys = cfg.mt_keyring().expect("keyring");
        let row = keys.iter().find(|k| k.name == "dmb").expect("the row");
        assert!(row.use_aead);
    }

    /// The case the flagless-rekey rule exists for: a file that says **nothing**
    /// about `use_aead`, written by an operator who has not read this feature.
    /// A rekey must leave no line behind — `put_bool` is never called with
    /// `None`, so the file keeps its silence instead of gaining
    /// `use_aead = false` nobody asked for.
    #[tokio::test]
    async fn a_rekey_never_invents_a_use_aead_line() {
        let run = Run::new(MT);
        assert!(!run.text().contains("use_aead"), "the fixture is silent");
        // A *different* key, so the write really happens: the fixture's own key
        // would be a no-op and answer `changed: false` about a file it never
        // touched.
        let other = "ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=";
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"secret_b64": other, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "the key line moved");
        assert_eq!(
            v["data"]["channel"]["use_aead"], false,
            "serde default: absent reads as false"
        );
        assert!(
            !run.text().contains("use_aead"),
            "a flagless rekey wrote a flag:\n{}",
            run.text()
        );
    }

    /// Gap 10's write half: `use_aead` rides the `set` action and lands in the
    /// `[channel]` block as one line, and the row the answer echoes carries the
    /// flag so the editor can show it back. Meshtastic only — MeshCore has no
    /// AEAD channel, so asking for one there is a refusal, not a silent write.
    #[tokio::test]
    async fn a_use_aead_flag_is_written_and_read_back() {
        let run = Run::new(MT);
        let before = run.text();
        assert!(!before.contains("use_aead"), "the fixture has no flag");
        let (status, v, raw) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"secret_b64": KEY32, "use_aead": true, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["channel"]["use_aead"], true, "{v}");
        // The file now says it — and says it exactly once, on the channel.
        let after = run.text();
        assert_eq!(
            after.matches("use_aead").count(),
            1,
            "one flag, one line:\n{after}"
        );
        assert!(after.contains("use_aead = true"));
        assert_no_key(&raw, KEY32, &decode(KEY32));

        // A pure rekey with no flag leaves it alone: the operator's file is not
        // silently rewritten by a key-only write.
        let (status, v, _) = post(
            run.api(),
            &body(
                "meshtastic",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            v["data"]["channel"]["use_aead"], true,
            "an absent flag on a rekey keeps what the file said"
        );

        // MeshCore has no AEAD channel: the flag is refused, and the file does
        // not move.
        let mc = Run::new(MC);
        let before = mc.text();
        let (status, v, _) = post(
            mc.api(),
            &body(
                "meshcore",
                "dmb",
                json!({"secret_b64": KEY32, "use_aead": true}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("use_aead"), "{v}");
        assert_eq!(mc.text(), before, "a refused body writes nothing");
    }

    // ---------------------------------------------------------------------
    // The run follows a file that moved: the cooperative reload is part of the
    // write, not a second call the caller has to remember to make.
    // ---------------------------------------------------------------------

    /// A write that moved the key is the operator asking the **run** to change, not
    /// only the file, so the reload is parked without being asked for. Graded on
    /// `take_restart()` rather than on the note: the note is prose, and the parked
    /// request is the thing the scan loop acts on. The refusal that opens the test
    /// is the same route refusing to park anything — a 400 has no moved file to
    /// reload onto, and it is checked first so a park in front of it cannot hide.
    #[tokio::test]
    async fn a_changed_key_write_reloads_the_run_without_being_asked() {
        let run = Run::new(MC);
        let api = run.api();
        let (status, v, _) = post(
            api.clone(),
            &body("meshcore", "dmb", json!({"secret_b64": "not base64 !!"})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(api.shared.take_restart().is_none(), "{v} parked");

        let (status, v, _) = post(
            api.clone(),
            &body("meshcore", "dmb", json!({"secret_b64": KEY32})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["restarting"], true, "{v}");
        assert_eq!(v["data"]["note"], "restarting", "{v}");
        assert_eq!(
            api.shared.take_restart(),
            Some(crate::restart::Target::Same),
            "the cooperative reload is parked, not merely offered"
        );
        // And the file really is the one the re-exec'd image reads.
        assert!(
            run.text().contains(&format!("secret_b64 = \"{KEY32}\"")),
            "the key the run reloads onto is the one that was written"
        );
    }

    /// `restart: false` is the staging opt-out: the file write is graded exactly as
    /// it was before the reload existed — same line moved, same note, same
    /// `restart_required` — so a caller can make three edits and reload once.
    #[tokio::test]
    async fn a_staged_key_write_writes_the_file_and_leaves_the_run_alone() {
        let run = Run::new(MC);
        let api = run.api();
        let (status, v, _) = post(
            api.clone(),
            &body(
                "meshcore",
                "dmb",
                json!({"secret_b64": KEY32, "restart": false}),
            ),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], true, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["restart_required"], true, "{v}");
        assert_eq!(
            api.shared.take_restart(),
            None,
            "a staged write parks nothing"
        );
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap()
                .contains("restart to bind the new key"),
            "a staged write keeps the note that tells the operator to restart: {v}"
        );
        assert!(run.text().contains(&format!("secret_b64 = \"{KEY32}\"")));
    }

    /// A file that already held the key moves no byte, so there is nothing for a
    /// run to reload — `restarting` is false with `restart` left at its default,
    /// which is the case a page's button must not disappear over.
    #[tokio::test]
    async fn a_no_op_key_write_parks_no_reload() {
        let run = Run::new(MC);
        let before = run.bytes();
        let api = run.api();
        let (status, v, _) = post(
            api.clone(),
            &body("meshcore", "dmb", json!({"secret_b64": MC_OLD})),
            local(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], false, "{v}");
        assert_eq!(v["data"]["restarting"], false, "{v}");
        assert_eq!(v["data"]["note"], "the file already said this", "{v}");
        assert_eq!(api.shared.take_restart(), None, "a no-op parks nothing");
        assert_eq!(run.bytes(), before, "and the file does not move");
    }
}
