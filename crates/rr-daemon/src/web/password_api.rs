//! `POST /api/config/password` — change the admin password from the dashboard.
//!
//! This is the one write in the API whose subject is the credential the request
//! is gated by, and that shapes all three of its rules:
//!
//! * **The body carries the current password** whenever one exists. A header-only
//!   gate cannot answer "did the person holding a signed-in browser also type the
//!   password they are replacing?" — and a hijacked session should not be able to
//!   take the daemon over quietly. When no password is set yet (the first-run
//!   case) there is nothing to confirm, and a `current` is refused as a mistake
//!   rather than accepted as a formality.
//! * **The running listener is updated too.** Every other config writer here can
//!   honestly answer `restart_required`, because a schedule or a slot plan belongs
//!   to the scan loop. A password belongs to the *listener*, so leaving it stale
//!   would either lock the operator out of a live daemon or leave a daemon
//!   accepting a password the file says is gone. The order is hash → validate the
//!   candidate file → write → swap the verifier, so the file and the listener can
//!   only ever agree in that order.
//! * **The new password is never echoed**, and neither is the hash: the value
//!   lands in a key named `admin_password_hash`, which every writer's scrubber
//!   already classifies as a secret, so the diff and `new_toml` this route returns
//!   carry `[redacted]` on that line.
//!
//! The hash itself is `crate::auth`'s — the same Argon2id parameters
//! `rustrepeater passwd` uses, so a password set from a browser and one set from
//! the CLI are indistinguishable in the file.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;

use super::channels_api::{scrub, secrets_in};
use super::config_api::write_toml;
use super::slots_api::{disk_text, unified_diff};
use super::Api;
use crate::auth;

/// The shortest password this route accepts. Not a strength policy: a five-
/// character password on a listener that may be bound to `0.0.0.0` is a mistake
/// rather than a preference, and the cost of typing one more character is nil.
/// `rustrepeater passwd` has no floor — an operator scripting a lab config knows
/// what they are doing — because that path is the scripted one and this is the
/// human one.
const MIN_PASSWORD_LEN: usize = 6;

/// `POST /api/config/password`, body `{"current": "…", "password": "…"}`.
///
/// Answers the same write envelope as every other config writer
/// (`written`/`backup`/`changed`/`restart_required`/`matches_running`/`diff`/
/// `new_toml`) plus two fields that are true only here: `password_set` and
/// `now_enforced` — the running listener is checking the new value from this
/// response on, which is why `restart_required` is `false`.
pub(crate) async fn post_password(
    State(api): State<Arc<Api>>,
    body: axum::body::Bytes,
) -> Response {
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                format!("this route wants a JSON body: {e}"),
                None,
            )
        }
    };
    // An unknown key is refused rather than ignored: a client that posts
    // `new_password` and gets a `200` would believe the password had changed.
    if let Some(unknown) = req
        .as_object()
        .and_then(|o| o.keys().find(|k| *k != "current" && *k != "password"))
        .cloned()
    {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!("unknown field {unknown:?}: this route takes `current` and `password`"),
            Some("unknown_field"),
        );
    }
    let want = match req.get("password").and_then(|v| v.as_str()) {
        Some(p) => p.trim().to_string(),
        None => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "`password` is the new password, as a string".into(),
                Some("need_password"),
            )
        }
    };
    let current = req.get("current").and_then(|v| v.as_str()).unwrap_or("");

    // Confirm the credential being replaced — but only when the gate itself may
    // not have been the caller's knowledge. A listener with no password cannot
    // confirm one, and demanding an empty string there would be theatre.
    if api.asks_for_something() {
        if current.is_empty() {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "`current` must hold the password this daemon uses now. This route changes the \
                 credential it just authenticated you with, so it asks for the old one."
                    .into(),
                Some("need_current"),
            );
        }
        if !api.admin().verify(current) {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "`current` is not the password this daemon has".to_string(),
                Some("bad_current"),
            );
        }
    } else if !current.is_empty() {
        return refuse(
            StatusCode::BAD_REQUEST,
            "this daemon has no password yet, so there is nothing to confirm: send `password` \
             alone"
                .into(),
            Some("no_current_needed"),
        );
    }

    if want.len() < MIN_PASSWORD_LEN {
        return refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "a password shorter than {MIN_PASSWORD_LEN} characters is not a credential on a \
                 listener that can be bound to every interface"
            ),
            Some("too_short"),
        );
    }
    let path =
        match api.config_path.as_ref() {
            Some(p) => p.clone(),
            None => return refuse(
                StatusCode::CONFLICT,
                "this run was not started from a config file, so there is nothing to write the \
                 password into. Run `rustrepeater passwd <config.toml>` against the file you \
                 start from."
                    .into(),
                Some("no_file"),
            ),
        };
    // The file on disk is the base, never `api.running_text` — the rule every
    // writer here follows, because `apply` writes the file without reloading the
    // loop and the operator may have edited it by hand since startup.
    let base = match disk_text(&api) {
        Some(t) => t,
        None => {
            return refuse(
                StatusCode::CONFLICT,
                format!(
                    "cannot read {} — the file this run started from is gone",
                    path.display()
                ),
                Some("unreadable"),
            )
        }
    };
    // A file the operator broke by hand is refused **before** any value rule or
    // any edit, the way `[mc_advertise]`'s writer refuses: the broken parse is
    // true whatever this request asked for, and answering `not_a_table` (which is
    // what `set_admin_hash`'s own parse error would say) blames the shape of
    // `[web]` for a missing bracket three tables earlier.
    if let Err(e) = base.parse::<toml_edit::DocumentMut>() {
        return refuse(
            StatusCode::CONFLICT,
            format!(
                "the config on disk no longer parses, so there is nothing to edit: {}. Nothing \
                 was written; fix the file or use POST /api/config/apply to replace it",
                super::slots_api::one_line(&e.to_string())
            ),
            Some("unreadable"),
        );
    }

    // A password the file's own hash already accepts is **not a change**, and
    // `changed` from a text diff cannot answer that: hashing the same password
    // twice mints a fresh salt, so a byte comparison reports a move in a file
    // whose meaning is identical, and the route would roll a `.bak` and rewrite
    // the credential on every repeated click. So the question is asked the way a
    // verifier asks it — does the credential in the file accept this password? —
    // and it is asked before the KDF runs, which is also why a duplicate POST
    // costs nothing. Only `admin_password_hash` counts: a file whose credential
    // is still the cleartext `admin_password` *is* changed by this write, because
    // `set_admin_hash` removes that line, and `Config::validate` refuses a file
    // stating both.
    if let Some(stored) = super::advert_api::file_value(&base, "web", "admin_password_hash")
        .and_then(|h| auth::AdminSecret::from_hash(&h).ok())
    {
        if stored.check(&want) {
            // The listener is armed with the file's hash, which it may not have
            // been: a run that started with the cleartext line, or with no
            // credential at all and a file since edited by hand, ends this call
            // checking exactly what the file says.
            api.set_admin(Some(stored));
            return (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "data": {
                        "written": null,
                        "backup": null,
                        "changed": false,
                        "password_set": true,
                        "now_enforced": true,
                        "restart_required": false,
                        "matches_running": super::advert_api::matches_running(&api, &base),
                        "new_toml": super::advert_api::scrub_base(&base),
                        "diff": "",
                        "warnings": [],
                        "note": format!(
                            "{} already held this password: nothing was written, no `.bak`, and \
                             the running listener checks it",
                            path.display()
                        ),
                    }
                })),
            )
                .into_response();
        }
    }

    // The KDF runs only now: a password the file already accepts returned above,
    // so the expensive path is taken exactly when something is about to be
    // written.
    let hash = match auth::hash_password(&want) {
        Ok(h) => h,
        Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"), None),
    };
    let new_text = match crate::passwd::set_admin_hash(&base, &hash) {
        Ok(t) => t,
        Err(e) => return refuse(StatusCode::CONFLICT, format!("{e:#}"), Some("not_a_table")),
    };
    let secrets = secrets_in(&base, &new_text);
    // Grade the candidate exactly the way `apply` does — a file that stops being
    // a config this daemon can run is not written, and the refusal still shows the
    // text so the operator can see what the route tried to do.
    if let Err(e) = super::config_api::check(&new_text) {
        let (changed, diff) = unified_diff(&base, &new_text);
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("the password was not written: the resulting config is refused — {e}"),
                "code": "invalid",
                "data": {
                    "written": null,
                    "changed": changed,
                    "new_toml": scrub(&new_text, &secrets),
                    "diff": scrub(&diff, &secrets),
                    "restart_required": true,
                }
            })),
        )
            .into_response();
    }

    let (changed, diff_raw) = unified_diff(&base, &new_text);
    let new_toml = scrub(&new_text, &secrets);
    let diff = scrub(&diff_raw, &secrets);
    let secret = auth::AdminSecret::from_hash(&hash).expect("we hashed it ourselves");
    // The file held the password in the clear, so the note says the line the
    // operator wrote is gone: `set_admin_hash` removed it, and `Config::validate`
    // refuses a file that states both, so that is not a cosmetic difference.
    let cleared_cleartext = super::advert_api::file_value(&base, "web", "admin_password").is_some();
    // The listener is armed below: in the no-op branch before it returns, and in
    // the write branch only after the file says so — a crash between the two must
    // not leave a listener whose credential no file describes. That ordering is
    // why `restart_required` is false in both answers.

    if !changed {
        api.set_admin(Some(secret));
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "data": {
                    "written": null,
                    "backup": null,
                    "changed": false,
                    "password_set": true,
                    "now_enforced": true,
                    "restart_required": false,
                    "matches_running": super::advert_api::matches_running(&api, &base),
                    "new_toml": new_toml,
                    "diff": "",
                    "warnings": [],
                    "note": format!(
                        "{} already held this password: nothing was written, and the running \
                         listener already checks it",
                        path.display()
                    ),
                }
            })),
        )
            .into_response();
    }

    let report = match write_toml(&path, &new_text, Some(&base)) {
        Ok(r) => r,
        Err(e) => {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("writing {}: {e}", path.display()),
                Some("write"),
            )
        }
    };
    // Only after the file says it: a crash between the two must not leave a
    // listener whose credential no file describes.
    api.set_admin(Some(secret));

    let mut warnings = Vec::new();
    if let Some(w) = report.warning {
        warnings.push(w);
    }
    if cleared_cleartext {
        warnings.push(
            "removed [web] admin_password from the file: the hash replaces the cleartext, and a \
             file that states both is refused."
                .to_string(),
        );
    }
    if super::advert_api::file_value(&base, "web", "admin_password_env").is_some() {
        // `resolve_admin_secret` puts the hash first, so writing one shadows the
        // variable this file also names. That is the precedence the operator wants
        // when they set a dashboard password, but it is silent, so it is not left
        // unsaid: the way back to the variable is to delete the hash.
        warnings.push(
            "[web] admin_password_env is still in the file and the hash now outranks it: this \
             password is the credential. Delete admin_password_hash to hand the credential back \
             to the variable."
                .to_string(),
        );
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "data": {
                "written": report.written,
                "backup": report.backup,
                "changed": true,
                "password_set": true,
                "now_enforced": true,
                // The one config write here that needs no restart: the credential
                // belongs to the listener, and `set_admin` above moved the listener.
                // `matches_running` keeps its usual meaning — file vs the text this
                // run loaded — so it is `false` here, the file being ahead by exactly
                // this line, and the note is what stops the two flags reading as a
                // contradiction.
                "restart_required": false,
                "matches_running": super::advert_api::matches_running(&api, &new_text),
                "new_toml": new_toml,
                "diff": diff,
                "warnings": warnings,
                "note": "the running listener checks the new password from this response on: no \
                         restart. A page that was signed in with the old password must offer the \
                         new one from here on — `matches_running` is false only because the file \
                         now holds a line this run did not load, not because anything is \
                         pending.",
            }
        })),
    )
        .into_response()
}

/// A refusal that writes nothing. No candidate text is served here, so there is
/// nothing to scrub and nothing to `secret_loss`-check.
fn refuse(status: StatusCode, error: String, code: Option<&str>) -> Response {
    let mut body = json!({"ok": false, "error": error});
    if let Some(c) = code {
        body["code"] = json!(c);
    }
    (status, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Shared;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    /// The shape a first-run daemon is in: two slots, a loopback listener, no
    /// credential of any kind, and a `[mc_advertise]` identity so the file has a
    /// key-path-shaped key the scrubber must not mistake for a secret.
    const OPEN: &str = r#"
[device]
name = "pwtest"

[radio]
backend = "sim"
[radio.sim]
medium = "pw"

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5

[[slots]]
name = "meshcore"
protocol = "meshcore"
freq_hz = 910525000
bw_khz = 62
sf = 7
cr = 5

[mc_advertise]
enabled = true
name = "bench"
key = "__DIR__/mc-identity.key"

[web]
listen = "127.0.0.1:0"
"#;

    /// A temp dir with a config file in it, removed on drop.
    struct Run {
        path: std::path::PathBuf,
        dir: std::path::PathBuf,
    }
    /// One counter so two tests in one process never share a directory.
    static RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    impl Run {
        fn new(text: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "rr-pwapi-{}-{}",
                std::process::id(),
                RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("config.toml");
            std::fs::write(&path, text.replace("__DIR__", &dir.display().to_string()))
                .expect("write the config file");
            Self { path, dir }
        }

        fn api(&self) -> Arc<Api> {
            let cfg = crate::config::load(&self.path).expect("the fixture loads and validates");
            let shared = Arc::new(Shared::new("web", vec![]));
            shared.set_monitor(false);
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

    /// What a browser would send for this password.
    fn basic(pw: &str) -> String {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("admin:{pw}"))
        )
    }

    /// `POST /api/config/password` **through the router**, so the gate is part of
    /// the grade: `credential` is what the caller presents, exactly as a client
    /// would present it.
    async fn post(api: Arc<Api>, body: &str, credential: Option<String>) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method("POST")
            .uri("/api/config/password")
            .header("content-type", "application/json");
        if let Some(c) = credential {
            b = b.header("authorization", c);
        }
        let res = super::super::router(api)
            .oneshot(b.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn status_code(api: Arc<Api>, credential: Option<String>) -> StatusCode {
        let mut b = Request::builder().method("GET").uri("/api/status");
        if let Some(c) = credential {
            b = b.header("authorization", c);
        }
        super::super::router(api)
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    /// The first-run case: no password exists, so the first write creates one,
    /// needs no confirmation, and is enforced by the live listener immediately —
    /// the anonymous door closes without a restart.
    #[tokio::test]
    async fn a_run_with_no_password_sets_one_and_starts_enforcing_it() {
        let run = Run::new(OPEN);
        let api = run.api();
        assert_eq!(
            status_code(api.clone(), None).await,
            StatusCode::OK,
            "nothing is armed yet"
        );
        let (status, v) = post(api.clone(), r#"{"password":"bench-2026"}"#, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["written"], json!(run.path.display().to_string()));
        assert_eq!(d["changed"], json!(true));
        assert_eq!(d["password_set"], json!(true));
        assert_eq!(
            d["restart_required"],
            json!(false),
            "the credential is the listener's, not the loop's: {d}"
        );
        assert_eq!(d["now_enforced"], json!(true));
        assert!(d["backup"].is_string(), "a `.bak` was kept: {d}");

        let on_disk = run.text();
        assert!(
            on_disk.contains("admin_password_hash"),
            "the hash went into the file: {on_disk}"
        );
        assert!(
            !on_disk.contains("bench-2026"),
            "the password itself is nowhere in the file"
        );
        assert!(
            on_disk.contains("key = \""),
            "the MeshCore key *path* survived untouched: {on_disk}"
        );
        let cfg: crate::config::Config = toml::from_str(&on_disk).expect("still parses");
        assert!(cfg.web.admin_password_hash.is_some());
        assert_eq!(
            on_disk.lines().filter(|l| l.starts_with("[web]")).count(),
            1,
            "the appended [web] table did not duplicate the fixture's"
        );
        // What the client was shown: a diff with the hash redacted, and no secret.
        let shown = v["data"].to_string();
        assert!(
            !shown.contains("bench-2026"),
            "the response never echoes the password: {shown}"
        );
        assert!(
            !shown.contains("$argon2"),
            "nor the hash it computed: {shown}"
        );
        // And `now_enforced` is the truth, checked the way a client would.
        assert_eq!(
            status_code(api.clone(), None).await,
            StatusCode::UNAUTHORIZED,
            "the anonymous door closed with no restart"
        );
        assert_eq!(
            status_code(api.clone(), Some(basic("wrong-thing"))).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_code(api.clone(), Some(basic("bench-2026"))).await,
            StatusCode::OK
        );
    }

    /// Changing a password needs the one being replaced, at the route as well as
    /// at the gate, and a refusal leaves the file byte-identical.
    #[tokio::test]
    async fn changing_a_password_requires_the_current_one() {
        let seed = {
            let run = Run::new(OPEN);
            let api = run.api();
            let (s, v) = post(api.clone(), r#"{"password":"first-pass"}"#, None).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            run.text()
        };
        let run = Run::new(&seed);
        let api = run.api();
        let before = run.text();

        // Authenticated at the gate by the old password, but the route still wants
        // it in the body — that is the point of the field.
        let (status, v) = post(
            api.clone(),
            r#"{"password":"second-pass"}"#,
            Some(basic("first-pass")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{v}");
        assert_eq!(v["code"], "need_current");
        assert_eq!(run.text(), before, "no confirmation, no write");

        let (status, v) = post(
            api.clone(),
            r#"{"current":"not-it","password":"second-pass"}"#,
            Some(basic("first-pass")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{v}");
        assert_eq!(v["code"], "bad_current");
        assert_eq!(run.text(), before, "a wrong `current` writes nothing");

        // A caller who never had the password cannot reach the route at all.
        let (status, _) = post(
            api.clone(),
            r#"{"current":"first-pass","password":"second-pass"}"#,
            Some(basic("guess")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "the gate is first");
        assert_eq!(run.text(), before);

        let (status, v) = post(
            api.clone(),
            r#"{"current":"first-pass","password":"second-pass"}"#,
            Some(basic("first-pass")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["changed"], json!(true));
        assert!(
            !v["data"].to_string().contains("second-pass"),
            "the response never echoes the new password"
        );
        assert!(
            !v["data"].to_string().contains("$argon2"),
            "nor the hash: {}",
            v["data"]["diff"]
        );
        assert_eq!(
            status_code(api.clone(), Some(basic("first-pass"))).await,
            StatusCode::UNAUTHORIZED,
            "the replaced password stops working with no restart"
        );
        assert_eq!(
            status_code(api, Some(basic("second-pass"))).await,
            StatusCode::OK
        );
        let cfg: crate::config::Config = toml::from_str(&run.text()).unwrap();
        assert!(
            cfg.web.admin_password.is_none(),
            "the hash replaces the cleartext, which validate would refuse beside it"
        );
    }

    /// A cleartext `[web] admin_password` is replaced by the hash, the same thing
    /// `passwd` does — otherwise a file with both is refused by `validate` and
    /// this route could never improve it.
    #[tokio::test]
    async fn a_cleartext_password_is_replaced_by_the_hash() {
        let run = Run::new(&format!("{}\nadmin_password = \"old\"\n", OPEN));
        let api = run.api();
        let (status, v) = post(
            api.clone(),
            r#"{"current":"old","password":"hashed-now"}"#,
            Some(basic("old")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let on_disk = run.text();
        assert!(on_disk.contains("admin_password_hash"), "{on_disk}");
        assert!(
            !on_disk.contains("old"),
            "the cleartext is gone from the file: {on_disk}"
        );
        assert!(
            v["data"]["note"]
                .as_str()
                .unwrap_or_default()
                .contains("cleartext")
                || v["data"]["warnings"]
                    .as_array()
                    .is_some_and(|w| !w.is_empty()),
            "the route says it removed the cleartext: {}",
            v["data"]
        );
        assert_eq!(
            status_code(api, Some(basic("hashed-now"))).await,
            StatusCode::OK
        );
    }

    /// A run with no file behind it cannot be written, and says so instead of
    /// inventing a path.
    #[tokio::test]
    async fn a_run_with_no_file_refuses_instead_of_guessing() {
        let mut cfg: crate::config::Config = toml::from_str(OPEN).unwrap();
        cfg.validate().expect("the fixture validates");
        cfg.source = None;
        let api = Arc::new(Api::new(Arc::new(Shared::new("web", vec![])), &cfg));
        let (status, v) = post(api, r#"{"password":"bench-2026"}"#, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "no_file");
    }

    /// The floor, a `current` the first run does not need, and a body this route
    /// does not understand. All three refuse without touching the file.
    #[tokio::test]
    async fn a_short_password_and_a_stray_field_are_refused() {
        let run = Run::new(OPEN);
        let api = run.api();
        let before = run.text();
        for (body, code) in [
            (r#"{"password":"abc"}"#, "too_short"),
            (
                r#"{"password":"bench-2026","current":"something"}"#,
                "no_current_needed",
            ),
            (r#"{"new_password":"bench-2026"}"#, "unknown_field"),
            (r#"{"password":7}"#, "need_password"),
        ] {
            let (status, v) = post(api.clone(), body, None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {v}");
            assert_eq!(v["code"], code, "{body} -> {v}");
        }
        assert_eq!(run.text(), before, "nothing was written by any refusal");
        assert!(
            !run.text().contains("admin_password"),
            "not even a table was appended"
        );
    }

    /// A file the operator broke by hand is refused **before** any write, so a
    /// stale browser tab cannot overwrite a hand edit with a rebuilt table.
    #[tokio::test]
    async fn a_file_that_no_longer_parses_is_refused_before_the_write() {
        let run = Run::new(OPEN);
        std::fs::write(&run.path, "[web\nlisten = ").unwrap();
        // The run itself is armed from the good config it loaded at startup; only
        // the file has since been broken. `source` has to point at the file,
        // because reading it is exactly what this route is about to do.
        let mut good: crate::config::Config = toml::from_str(OPEN).unwrap();
        good.source = Some(run.path.display().to_string());
        let api = Arc::new(Api::new(Arc::new(Shared::new("web", vec![])), &good));
        let (status, v) = post(api, r#"{"password":"bench-2026"}"#, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "unreadable");
        assert_eq!(
            std::fs::read_to_string(&run.path).unwrap(),
            "[web\nlisten = ",
            "the broken file is still broken, unchanged"
        );
    }

    /// `[web]` written as an inline table is refused rather than reinterpreted —
    /// the same rule `passwd` refuses with, shared through `set_admin_hash`.
    #[tokio::test]
    async fn an_inline_web_table_is_refused_not_flattened() {
        let run = Run::new(&format!(
            "web = {{ listen = \"127.0.0.1:0\" }}\n{}",
            OPEN.replace("[web]\nlisten = \"127.0.0.1:0\"\n", "")
        ));
        let api = run.api();
        let before = run.text();
        let (status, v) = post(api, r#"{"password":"bench-2026"}"#, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "not_a_table");
        assert_eq!(run.text(), before);
    }

    /// Posting the password the file already holds writes nothing and keeps the
    /// listener armed with it: the answer to "is this the password?" that does not
    /// rewrite a file or spin a new hash into a `.bak`.
    #[tokio::test]
    async fn setting_the_password_the_file_already_holds_writes_nothing() {
        let run = Run::new(OPEN);
        let api = run.api();
        let (s, v) = post(api.clone(), r#"{"password":"steady-one"}"#, None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let before = run.text();
        let (status, v) = post(
            api.clone(),
            r#"{"current":"steady-one","password":"steady-one"}"#,
            Some(basic("steady-one")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["written"], json!(null));
        assert_eq!(v["data"]["changed"], json!(false));
        assert_eq!(v["data"]["backup"], json!(null), "no `.bak` for nothing");
        assert_eq!(v["data"]["diff"], json!(""));
        assert_eq!(run.text(), before, "byte for byte the same file");
        assert_eq!(
            status_code(api, Some(basic("steady-one"))).await,
            StatusCode::OK
        );
    }
}
