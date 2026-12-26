//! HTTP + websocket API (Phase 4 backend).
//!
//! The rule this module is built around: **the scan loop owns the radio.** The
//! engine reads the chip, times the dwells and charges the duty budget, so an
//! HTTP handler must never do any of those things. Everything here is either a
//! *reader* of the same views the companion socket serves ([`Shared`]) or a
//! writer of the same two parked requests (`send`, `shutdown`) that the loop
//! picks up between dwells. That is also why every config write answers both
//! `restart_required` (this run has not armed the file yet) and `restarting`
//! (whether this write parked the reload that will), instead of pretending it
//! retuned a live run, and why [`slots_api`] hands back a diff and a candidate
//! file instead of retuning one.
//!
//! The read endpoints are thin adapters over [`crate::server::dispatch`], so the
//! socket (`rmesh ctl`) and the API cannot drift apart: one implementation,
//! two transports.
//!
//! Off by default: no `[web] listen`, no server. A credential is *wanted* outside
//! loopback — this API serves the config file (redacted) and can ask for a
//! transmit — but a listener that holds none answers every request, because
//! refusing one there would claim an authentication the daemon never performed.

mod advert_api;
mod assets;
mod channels_api;
pub(crate) mod config_api;
mod identities_api;
mod live;
mod mc_path_api;
mod mc_relay_api;
mod metrics_api;
mod mqtt_api;
mod noise_api;
mod openapi;
mod packet_api;
mod password_api;
mod phy_api;
mod presets_api;
mod radio_api;
mod relay_api;
mod scan_api;
pub(crate) mod slots_api;
mod snoop_api;
mod spectrum_api;

use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;

use crate::config::Config;
use crate::server;
use crate::server::Shared;

/// Every route the API serves, with its method. `openapi.rs` documents exactly
/// this list and a test walks both against the live router, so the contract and
/// the handlers cannot drift apart silently (the class of bug where the docs
/// promise `/api/scan` and nothing answers).
pub const ROUTES: &[(&str, Method)] = &[
    ("/", Method::GET),
    ("/openapi.json", Method::GET),
    ("/api/status", Method::GET),
    ("/api/packets", Method::GET),
    ("/api/nodes", Method::GET),
    ("/api/send", Method::POST),
    ("/api/shutdown", Method::POST),
    // The cooperative restart, parked like `send` and `shutdown`: the loop
    // exits at the top of its next iteration — state flush + MQTT goodbye —
    // and the process re-execs itself with the same argv. The request itself
    // never kills the process.
    ("/api/restart", Method::POST),
    // The run's mode: RX only <-> relaying, parked like `restart` because a mode
    // switch is a re-exec, not a radio command. A scan run and a fabric member
    // refuse it, and the answer names which.
    ("/api/mode", Method::POST),
    ("/api/events", Method::GET),
    // The snoop ring (structured per-frame capture, its own cursor) as a page
    // and as a stream, and the per-minute metric buckets. Readers only, like
    // everything else here: the scan loop owns the radio.
    ("/api/snoop", Method::GET),
    ("/api/snoop/events", Method::GET),
    // One row of that ring, opened: the frame's own bytes plus what it **is**
    // (the port name, the text, the addressing) from `crate::viewer`. The
    // parameter is a snoop cursor or `latest` — see `web/packet_api.rs`.
    ("/api/snoop/packet/{seq}", Method::GET),
    // LoRa CRC/header failures: a separate bounded ring, never the decoded
    // snoop feed. The viewer reads captured bytes without touching the radio.
    ("/api/phy/failures", Method::GET),
    ("/api/metrics", Method::GET),
    // The channel-condition read: the background floor, the packet cadence and
    // the channel usage per slot. A reader of the rings the scan loop fills —
    // there is no "go and measure now" endpoint, because that would be this
    // thread doing radio work (see `web/noise_api.rs`).
    ("/api/noise", Method::GET),
    // The survey run's table: what each frequency/SF/bandwidth combination
    // has been sampled and heard. A reader of the rows the survey loop
    // reports — the same rule as `/api/noise`, there is no "go and sample
    // now" endpoint.
    ("/api/scan", Method::GET),
    // Start and stop a scan from the dashboard. `start` is the same parked
    // request `rmesh ctl scan-start` parks — the loop-top hook exits
    // cooperatively and the process re-execs as a survey run — plus the one
    // thing only the HTTP side can do: write the `[survey]` grid the file is
    // missing, through the config API's single write path.
    ("/api/scan/start", Method::POST),
    ("/api/scan/stop", Method::POST),
    // Dedicated RX-only spectrum analyzer: current plan/history, mode switch,
    // and the completed/partial-sweep websocket. Readers never touch the radio.
    ("/api/spectrum", Method::GET),
    ("/api/spectrum/events", Method::GET),
    ("/api/spectrum/start", Method::POST),
    ("/api/spectrum/stop", Method::POST),
    ("/api/config", Method::GET),
    ("/api/config/effective", Method::GET),
    ("/api/config/validate", Method::POST),
    ("/api/config/apply", Method::POST),
    // Curated radio presets a slot editor pre-populates from (static data).
    ("/api/config/presets", Method::GET),
    // The scan plan as editable drafts, and the diff a new plan would make. The
    // POST writes it: the same `[slot]`/`[[slots]]` region splice `apply` used to
    // be handed, through the same single write path, answering `restart_required`.
    ("/api/config/slots", Method::GET),
    ("/api/config/slots", Method::POST),
    // Write one channel key. Write-only by design: no endpoint ever serves a
    // key, and this is the only route that writes a file *without* handing the
    // text back for a separate apply — a key generated here must never travel
    // to the client at all.
    ("/api/config/channels", Method::POST),
    // The two scheduled broadcasts, switched from the dashboard: `[mc_advertise]`
    // (signed MeshCore adverts, fact 23) and `[nodeinfo]` (signed Meshtastic
    // nodeinfo). Both write the one config file and answer `restart_required`;
    // neither serves a key, because `key` in those tables is a path.
    ("/api/config/adverts", Method::POST),
    ("/api/config/nodeinfo", Method::POST),
    // A fixed position: the coordinates an operator typed in, published as a
    // Meshtastic POSITION_APP frame on firmware's own stationary interval, and
    // folded into the signed MeshCore advert. Same write path and same gate as
    // the two broadcasts above.
    ("/api/config/position", Method::POST),
    // The named identity entities a slot can carry: add/set/enable/disable/
    // remove. Same write path and gate as the two broadcasts above.
    ("/api/config/identities", Method::POST),
    // Send an identity advert NOW instead of on its timer. A parked request, not
    // a live retune: the scan loop owns the radio, and the frame has to leave
    // through `emit_frame` or it never reaches the air (fact 32).
    ("/api/advert", Method::POST),
    // The bus: `[mqtt]`'s scalars, including the broker password, which is why
    // this route is peer-gated like the channel writer. No endpoint here serves
    // a credential — the file is the only place the password lands.
    ("/api/config/mqtt", Method::POST),
    // The one bit that decides whether a heard MeshCore frame may leave at all.
    // It carries no secret, so it is not gated; it writes one key and answers
    // `restart_required` like every other file edit the scan loop arms later.
    ("/api/config/mc_relay", Method::POST),
    // The flood-path hash size this node declares when it originates a
    // MeshCore flood. One key, no secret, same write path.
    ("/api/config/mc_path_size", Method::POST),
    // The receive mechanism: `[relay] scan`, CAD probing (the default) or
    // time-sliced dwell. One key, no secret, same write path.
    ("/api/config/relay", Method::POST),
    // The MeshToad RX LED pulse: `[radio] rx_led_pulse_ms`, CH341 only.
    // One key, no secret, same write path.
    ("/api/config/radio", Method::POST),
    // The credential itself. The one write here that takes effect without a
    // restart, because a password belongs to the listener and not to the scan
    // loop — and therefore the one write that has to check the password it is
    // replacing from the *body*, not only from the header that got it here.
    ("/api/config/password", Method::POST),
];

/// What a handler may reach: the engine's views, the config it is running, the
/// text that config was read from, and the admin password. Never the radio.
pub struct Api {
    pub shared: Arc<Shared>,
    /// The config the scan loop armed with. `apply` changes the file on disk, not
    /// this, until the process restarts — which is why `/api/config` reports
    /// whether the two agree.
    pub running: Arc<Config>,
    /// The file's text at load time, for that comparison (`None` when the run was
    /// not started from a file).
    pub running_text: Option<String>,
    /// The one credential: the admin password, with its verification cache in
    /// front of it. Behind a lock so `POST /api/config/password` can swap it into
    /// the **running** listener the moment it writes the file — otherwise an
    /// operator changes a password and is then locked out of a daemon still
    /// checking the old one, or still checking nothing. Cloned as an `Arc` so a
    /// request never holds the lock across an Argon2 verification.
    admin: std::sync::RwLock<Arc<crate::auth::Verifier>>,
    /// `Some` when this run has a file the password route may rewrite. `None` for
    /// a fabric's derived config: the route refuses there rather than writing
    /// somewhere the operator did not name.
    pub config_path: Option<std::path::PathBuf>,
}

impl Api {
    fn new(shared: Arc<Shared>, cfg: &Config) -> Self {
        let running_text = cfg
            .source
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok());
        // Built from the same config the listener was armed with, so the gate
        // cannot disagree with the file. [`start`] resolves this once already and
        // refuses to bind if it fails, so a failure here means a caller that built
        // an `Api` without going through `start` — a test, or a future embedded
        // start. Saying so beats a listener that quietly asks for no password.
        let admin = match cfg.web.resolve_admin_secret() {
            Ok(secret) => crate::auth::Verifier::new(secret),
            Err(e) => {
                eprintln!("web API: no admin password ({e:#})");
                crate::auth::Verifier::new(None)
            }
        };
        Self {
            shared,
            running: Arc::new(cfg.clone()),
            running_text,
            admin: std::sync::RwLock::new(Arc::new(admin)),
            config_path: cfg.source.as_ref().map(std::path::PathBuf::from),
        }
    }

    /// The verifier this listener is using **now**.
    fn admin(&self) -> Arc<crate::auth::Verifier> {
        // A poisoned lock means some handler panicked while swapping; the verifier
        // inside is still a valid value, and turning every later request into a 500
        // because an unrelated route panicked is not a failure mode to design in.
        self.admin.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Install a new admin credential in the running listener. The password route
    /// calls this **after** the file write succeeds, so file and listener agree in
    /// that order and in no other.
    pub(crate) fn set_admin(&self, secret: Option<crate::auth::AdminSecret>) {
        let mut w = self.admin.write().unwrap_or_else(|p| p.into_inner());
        *w = Arc::new(crate::auth::Verifier::new(secret));
    }

    /// Does this listener ask for a credential at all? A 401 only makes sense
    /// when it does, and the startup banner says what is armed.
    fn asks_for_something(&self) -> bool {
        self.admin().password_configured()
    }

    /// Which credentials the contract may claim — the password, or nothing —
    /// derived from what this listener actually holds, because a document that
    /// advertises a door that is not there is worse than one that says nothing.
    fn credential_claims(&self) -> Vec<openapi::Credential> {
        if self.admin().password_configured() {
            vec![openapi::Credential::Basic]
        } else {
            Vec::new()
        }
    }
}

/// What the listener asks for, in the line the operator reads at startup — and in
/// which form the password is held, because `argon2id` and `plaintext` are
/// different things to have committed to a repo. The value is never in here.
fn credential_note(admin: Option<&crate::auth::AdminSecret>) -> String {
    match admin {
        Some(secret) => format!(" (admin password ({}) required: Basic auth)", secret.kind()),
        None => " (no password set: open to whoever can reach this bind)".into(),
    }
}

/// Start the API when `[web] listen` is set. Bind errors are returned, not
/// swallowed into the server thread: a daemon that silently has no API because
/// the port is taken is a daemon someone will debug over SSH at 2 a.m.
pub fn start(cfg: &Config, shared: Arc<Shared>) -> Result<()> {
    let Some(listen) = cfg.web.listen.clone() else {
        return Ok(());
    };
    // Resolved here, not inside `Api::new`, because a named environment variable
    // that is not set is a refused start, not a listener that quietly asks for no
    // password: an operator who points at `$RR_ADMIN_PASSWORD` expects it to be
    // read, and an API that silently opened because it was not is the worst
    // outcome of a typo.
    let admin_secret = cfg.web.resolve_admin_secret()?;
    if admin_secret.is_none() && cfg.web.admin_password_env.is_some() {
        // Unreachable (`resolve_admin_secret` errors on that case), but the
        // invariant is worth stating where the credential is built.
        anyhow::bail!("[web] admin_password_env resolved to nothing");
    }
    let listener = std::net::TcpListener::bind(resolve_addr(&listen)?)
        .with_context(|| format!("binding web API {listen}"))?;
    let bound = listener
        .local_addr()
        .context("reading the web API's bound address")?;
    // `tokio::net::TcpListener::from_std` requires non-blocking mode.
    listener.set_nonblocking(true).ok();
    let api = Arc::new(Api::new(shared.clone(), cfg));
    // The live fan-out exists only while the API does; `push` skips it when it
    // does not, so a run without `[web]` pays nothing per event. The snoop
    // fan-out is attached the same way for the same reason: a daemon with no
    // API does not build frames nobody will read.
    let _ = shared.attach_live(cfg.web.live_capacity);
    let _ = shared.attach_snoop_live(cfg.web.live_capacity.max(64));
    let _ = shared.attach_spectrum_live(cfg.web.live_capacity.max(64));
    println!(
        "web API: http://{bound}{} — REST + /api/events, contract at /openapi.json",
        credential_note(admin_secret.as_ref())
    );
    // What the listener is really comparing, said out loud. A plaintext value may
    // have come from the file (the common case, and the one `Config::load` tightens
    // the mode of) or from the variable the file names, and the remedy differs: only
    // the first is something `passwd` or the dashboard can rewrite.
    if admin_secret.as_ref().is_some_and(|s| s.is_plaintext()) {
        if cfg.web.admin_password_in_file() {
            println!(
                "web API: [web] admin_password is in the config file as cleartext — run \
                 `rustrepeater passwd {}` to replace it with an Argon2id hash \
                 (the file's mode is tightened to 0600 while it is there)",
                cfg.source.as_deref().unwrap_or("<config file>")
            );
        } else {
            println!(
                "web API: the admin password is compared exactly as the environment gave it \
                 ([web] admin_password_env) — `rustrepeater passwd <config.toml>` writes an \
                 Argon2id hash that is verified instead"
            );
        }
    }
    if let Some(note) = cfg.web.open_api_note() {
        println!("WARNING: {note}");
    }
    if cfg.web.allows_network_key_edits() {
        // One line, and it is a warning rather than a note: [web] key_edits =
        // "any" is the one way a channel key can cross a cleartext network
        // here, and an operator who set it three configs ago needs the run log
        // to keep saying so.
        println!(
            "web API: key edits ENABLED for network peers ([web] key_edits = \"any\") — a \
             channel key crosses this listener in cleartext unless a TLS proxy is in front"
        );
    }
    std::thread::Builder::new()
        .name("rr-web".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                eprintln!("web API stopped: no tokio runtime");
                return;
            };
            rt.block_on(async move {
                let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
                    eprintln!("web API stopped: could not hand the listener to tokio");
                    return;
                };
                if let Err(e) = axum::serve(
                    listener,
                    router(api).into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                {
                    eprintln!("web API stopped: {e}");
                }
            });
        })
        .context("spawning the web API thread")?;
    Ok(())
}

/// `"host:port"` → an address. An IP literal avoids the resolver entirely (the
/// common case, and it keeps a typo in `listen` from blocking startup on DNS).
fn resolve_addr(listen: &str) -> Result<SocketAddr> {
    if let Ok(a) = listen.parse::<SocketAddr>() {
        return Ok(a);
    }
    let addrs: Vec<SocketAddr> = listen
        .to_socket_addrs()
        .with_context(|| format!("resolving [web] listen {listen:?}"))?
        .collect();
    addrs
        .into_iter()
        .next()
        .with_context(|| format!("[web] listen {listen:?} resolved to nothing"))
}

/// The router, with state attached. Split out from [`start`] so the whole API is
/// testable with `tower::ServiceExt::oneshot` and no socket at all.
pub fn router(api: Arc<Api>) -> Router {
    let auth = middleware::from_fn_with_state(api.clone(), require_credential);
    let api_routes = Router::new()
        .route("/status", get(status))
        .route("/packets", get(packets))
        .route("/nodes", get(nodes))
        .route("/send", post(send))
        .route("/shutdown", post(shutdown))
        .route("/restart", post(restart))
        .route("/mode", post(mode))
        .route("/events", get(live::events))
        // The snoop ring: every heard frame as fields. Two routes, because the
        // page and the stream answer different questions (see
        // `web/snoop_api.rs`): the page is a cursor read with filters, the
        // stream is the same ring pushed as it fills.
        .route("/snoop", get(snoop_api::snoop))
        .route("/snoop/events", get(snoop_api::stream))
        .route("/snoop/packet/{seq}", get(packet_api::packet))
        .route("/phy/failures", get(phy_api::failures))
        .route("/metrics", get(metrics_api::metrics))
        .route("/noise", get(noise_api::noise))
        .route("/scan", get(scan_api::scan))
        .route("/scan/start", post(scan_api::post_start))
        .route("/scan/stop", post(scan_api::post_stop))
        .route("/spectrum", get(spectrum_api::spectrum))
        .route("/spectrum/events", get(spectrum_api::stream))
        .route("/spectrum/start", post(spectrum_api::start))
        .route("/spectrum/stop", post(spectrum_api::stop))
        .route("/config", get(config_api::get_config))
        .route("/config/effective", get(config_api::effective))
        .route("/config/validate", post(config_api::validate))
        .route("/config/apply", post(config_api::apply))
        .route("/config/presets", get(presets_api::presets))
        .route(
            "/config/slots",
            get(slots_api::get_slots).post(slots_api::post_slots),
        )
        .route("/config/channels", post(channels_api::post_channel))
        // The two scheduled broadcasts. Both write the config file and answer
        // `restart_required`; neither touches `Shared`, because the scan loop owns
        // the radio and a schedule started mid-run would be a second owner of the
        // transmit path (see `web/advert_api.rs`).
        .route("/config/adverts", post(advert_api::post_adverts))
        .route("/config/nodeinfo", post(advert_api::post_nodeinfo))
        .route("/config/position", post(advert_api::post_position))
        .route("/config/identities", post(identities_api::post_identities))
        // The credential itself. Unlike every other write here, this one cannot
        // be gated on a credential the operator is about to lose, so it checks the
        // current password from the body before it changes anything.
        .route("/config/password", post(password_api::post_password))
        .route("/advert", post(advert))
        // The bus: `[mqtt]`'s scalars, including the broker password. Only a body
        // that actually carries one is peer-gated like the channel writer: the gate
        // exists to keep a credential off a cleartext link, and a topic root or a
        // variable *name* has none. No endpoint here serves a credential — the
        // file is the only place the password lands.
        .route("/config/mqtt", post(mqtt_api::post_mqtt))
        // MeshCore relay: one key, written through the same file path and
        // validated by the same startup check. No secret in the body, so no
        // peer gate: `key_edits` exists to keep a PSK/broker credential off a
        // cleartext link, and this route carries neither.
        .route("/config/mc_relay", post(mc_relay_api::post_mc_relay))
        // Flood-path hash size: `[mc_relay] path_hash_size`, the size this
        // node declares when it originates a flood. No secret in the body.
        .route("/config/mc_path_size", post(mc_path_api::post_mc_path_size))
        // Receive mechanism: `[relay] scan`, one key with an outsized effect —
        // CAD probing (the default, yayrf's shape) or time-sliced dwell. No
        // secret in the body, so no peer gate.
        .route("/config/relay", post(relay_api::post_relay))
        // RX LED pulse: `[radio] rx_led_pulse_ms`, CH341 only — the
        // validate refusal is where a non-CH341 file learns that.
        // No secret in the body, so no peer gate.
        .route("/config/radio", post(radio_api::post_radio))
        .route_layer(auth);
    Router::new()
        .route("/", get(index))
        .route("/openapi.json", get(openapi_json))
        .nest("/api", api_routes)
        .fallback(fallback)
        .with_state(api)
}

/// The auth gate for `/api/*` (the whole nested router carries it, so nothing here
/// needs to know the route table).
///
/// One credential: the **admin password**, as HTTP Basic, because that is what a
/// browser can offer without a bespoke login endpoint and what `curl -u` sends.
/// With none configured the API serves unauthenticated — `Web::open_api_note`
/// says that out loud at startup, because a credential over cleartext
/// authenticates without encrypting and so was never what made a wide bind safe.
/// (The bearer token this used to also accept is gone: a second door onto the
/// same rooms, and it cost the dashboard a second login field.)
///
/// A credential is read from the query **only on a websocket handshake**, which
/// cannot set headers: a URL is what a proxy and an access log record, so the same
/// password in one is a different exposure than in a header.
///
/// A refusal is `401` **with no `WWW-Authenticate` header, on purpose.** A
/// `fetch()` that receives a `Basic` challenge makes the browser open its own
/// credentials dialog, and this dashboard already has a sign-in surface — so the
/// operator got two prompts for one password, and the browser's half caches a
/// credential the page cannot clear. The schemes are still named, in
/// `x-auth-methods` and in the error text, which is what a script reads.
/// It never says which half was wrong beyond what the client already knows it sent.
async fn require_credential(
    State(api): State<Arc<Api>>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    if !api.asks_for_something() {
        return next.run(req).await;
    }
    let upgrading = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    let mut header: Option<String> = None;
    if let Some(v) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        header = Some(v.to_string());
    }
    let query = req.uri().query().unwrap_or("").to_string();

    // Basic: header always, query (`?auth=<base64>`) on a handshake.
    let basic = auth_scheme_value(header.as_deref(), "basic")
        .or_else(|| upgrading.then(|| query_value(&query, "auth")).flatten());
    if let Some(b64) = basic {
        let Some((user, password)) = decode_basic(&b64) else {
            return unauthorized(
                &api,
                "that Basic credential is not base64 of `user:password`",
            );
        };
        if !username_is_admin(&user) {
            return unauthorized(
                &api,
                "this API has one account: use `admin` as the user, or leave it empty",
            );
        }
        // Argon2id, believed for a few minutes afterwards (`auth::Verifier`), which
        // is why a page that polls every second does not burn a core hashing.
        return if api.admin().verify(&password) {
            next.run(req).await
        } else {
            unauthorized(&api, "the admin password is not the one this daemon has")
        };
    }

    unauthorized(
        &api,
        "no credential: this daemon asks for its admin password as HTTP Basic \
         (`Authorization: Basic base64(admin:<password>)`, or `curl -u admin:…`)",
    )
}

/// The single account this API has: `admin`, or empty (what `curl -u :hunter2`
/// sends). Any other name is refused rather than treated as an alias, so a typo in
/// the user half is a `401` and not a mystery.
fn username_is_admin(user: &str) -> bool {
    // Case-insensitive, because this field is a person's keyboard, not a protocol
    // negotiation: an uppercase `ADMIN` is a caps-lock typo, and the *password* is
    // the credential. Anything else is a different account this API does not have.
    user.is_empty() || user.eq_ignore_ascii_case("admin")
}

/// The value behind `scheme `, case-insensitively per RFC 7235: `"Basic abc"` →
/// `Some("abc")`. Anything else is `None` — a bare value with no scheme, or a
/// scheme this listener does not hold (a stale `Bearer` client is the common
/// one), which is a client that has not offered the password rather than one
/// whose password was wrong.
fn auth_scheme_value(header: Option<&str>, scheme: &str) -> Option<String> {
    let value = header?;
    let (got, rest) = value.split_once(char::is_whitespace)?;
    if !got.eq_ignore_ascii_case(scheme) {
        return None;
    }
    let rest = rest.trim();
    (!rest.is_empty()).then(|| rest.to_string())
}

/// Decode `base64("user:password")`. Not valid base64, not UTF-8, or no `:` → no
/// credential at all: a client that mangles its own header gets a `401` like any
/// other. The colon rule is RFC 7617's — the first colon separates, and the password
/// may contain more.
fn decode_basic(b64: &str) -> Option<(String, String)> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (user, password) = text.split_once(':')?;
    Some((user.to_string(), password.to_string()))
}

/// The `401` every refusal shares: the same envelope shape as the rest of the API,
/// plus `x-auth-methods` naming the schemes **this** listener can check.
///
/// Deliberately no `WWW-Authenticate` (see [`require_credential`]): a challenge is what
/// makes a browser open its own credentials dialog, and this daemon already ships
/// a sign-in surface. A machine client does not need the challenge either — the
/// schemes are in the header and in the error text, and `/openapi.json` declares
/// the same list.
fn unauthorized(api: &Api, reason: &str) -> Response {
    let methods = auth_method_list(api);
    let mut headers = HeaderMap::new();
    if !methods.is_empty() {
        // A listener that arms nothing never reaches this function, so the value
        // is always at least one scheme name — plain ASCII either way.
        if let Ok(value) = HeaderValue::from_str(&methods.join(", ")) {
            headers.insert(HeaderName::from_static("x-auth-methods"), value);
        }
    }
    (
        StatusCode::UNAUTHORIZED,
        headers,
        Json(json!({
            "ok": false,
            "error": reason,
            "auth_methods": methods,
        })),
    )
        .into_response()
}

/// The schemes this listener holds: `["Basic"]`, or empty when no password is
/// armed. Derived from the same claims `/openapi.json` publishes, so the two
/// cannot disagree about which doors exist.
fn auth_method_list(api: &Api) -> Vec<&'static str> {
    api.credential_claims()
        .iter()
        .map(|c| match c {
            openapi::Credential::Basic => "Basic",
        })
        .collect()
}

/// Minimal `application/x-www-form-urlencoded`-style split (the query half of a
/// URI, no percent-decoding needed for a base64 blob we compare byte for byte).
fn query_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_string(), v.to_string())
        })
        .collect()
}

/// The value of one query key, with `%XX` unescaped. `+` is deliberately left
/// alone: a bearer token and a base64 blob are both compared byte for byte, and the
/// form-encoding rule that turns `+` into a space would corrupt either. So a client
/// that needs a literal `+` sends `%2B`, and one that sends a raw `+` keeps it.
fn query_value(q: &str, key: &str) -> Option<String> {
    query_pairs(q)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| pct_unescape(&v))
}

/// `%41` → `A`. Invalid escapes are passed through rather than rejected: a
/// credential that cannot be decoded is a `401` from the compare, which is the
/// honest answer, whereas a parse error here would be a mystery to the client.
fn pct_unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    if !bytes.contains(&b'%') {
        return s.to_string();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &s[i + 1..i + 3];
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    // The credential is a token or base64, both ASCII; invalid UTF-8 is no
    // credential, and `String::from_utf8` says so by returning the lossy form which
    // then fails the compare.
    String::from_utf8_lossy(&out).into_owned()
}

/// Map a `dispatch` reply onto a status code. `ok:false` is the client's fault
/// unless it carries a code that says otherwise.
fn reply(v: Value) -> Response {
    let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = match (ok, v.get("code").and_then(Value::as_str)) {
        (true, _) => StatusCode::OK,
        (false, Some("monitor" | "survey" | "spectrum" | "analyzing" | "scanning" | "fabric")) => {
            StatusCode::CONFLICT
        }
        (false, _) => StatusCode::BAD_REQUEST,
    };
    (status, Json(v)).into_response()
}

/// `GET /` — the dashboard when the client asks for an HTML page (this is what
/// a browser does), otherwise a machine-readable index. The JSON form exists
/// so `curl http://host:port/` still tells you what this is and what it can do.
async fn index(
    State(api): State<Arc<Api>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    let wants_html = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/html"));
    if wants_html {
        return assets::index_html();
    }
    let routes: Vec<Value> = ROUTES
        .iter()
        .map(|(path, m)| json!({"method": m.as_str(), "path": path}))
        .collect();
    let body = serde_json::to_vec(&json!({
        "name": "rustrepeater",
        "version": crate::buildinfo::VERSION,
        // The same build facts `/api/status` answers — the index is the first
        // thing a machine client reads, so it says which build this is too.
        "commit": crate::buildinfo::commit(),
        "commit_full": crate::buildinfo::commit_full(),
        "tag": crate::buildinfo::tag(),
        "built_epoch": crate::buildinfo::built_epoch(),
        "libs": crate::buildinfo::libs_view(),
        "radio": api.shared.radio,
        "mode": api.shared.mode_name(),
        // Either credential opens the API, so either one makes this true — the
        // same rule `config_api::summary` states, and the same token-only mistake
        // it records making: a password-guarded listener is not an open one.
        "authenticated": api.asks_for_something(),
        "routes": routes,
        "openapi": "/openapi.json",
    }))
    .unwrap_or_else(|_| b"{}".to_vec());
    assets::index_json(Bytes::from(body))
}

/// Unknown paths: the SPA owns them (`/api/*` 404s with JSON and never HTML).
async fn fallback(req: axum::extract::Request) -> axum::response::Response {
    let path = req.uri().path().to_string();
    assets::respond(&path)
}

async fn openapi_json(State(api): State<Arc<Api>>) -> Json<Value> {
    Json(openapi::doc(&api.credential_claims()))
}

async fn status(State(api): State<Arc<Api>>) -> Response {
    reply(server::dispatch(&api.shared, json!({"cmd": "status"})))
}

#[derive(Debug, Default, Deserialize)]
struct PacketsQ {
    n: Option<u64>,
    since: Option<u64>,
    kind: Option<String>,
}

/// `GET /api/packets?n=&kind=&since=` — newest-first by default; with `since`,
/// oldest-first from a cursor plus `truncated` when the ring already evicted
/// what came next.
async fn packets(State(api): State<Arc<Api>>, Query(q): Query<PacketsQ>) -> Response {
    let mut req = json!({"cmd": "packets", "n": q.n.unwrap_or(50)});
    if let Some(since) = q.since {
        req["since"] = json!(since);
    }
    if let Some(kind) = &q.kind {
        req["kind"] = json!(kind);
    }
    reply(server::dispatch(&api.shared, req))
}

#[derive(Debug, Default, Deserialize)]
struct NodesQ {
    n: Option<u64>,
    /// `1` (or `ever`) keeps only nodes heard at zero relays; `0` or absent is all
    /// of them. Anything else is refused: a page that misspells the filter should
    /// find out now, not be handed the unfiltered list it did not ask for.
    direct_only: Option<String>,
    /// `meshtastic`/`mt` or `meshcore`/`mc` narrows to one airframe; `all`,
    /// `both` or absent keeps both. Same refuse-a-misspelling rule as
    /// `direct_only`.
    protocol: Option<String>,
}

/// `GET /api/nodes?n=&direct_only=&protocol=` — the merged neighbour table: every
/// node this run has heard, with the name it announced (and which packet
/// announced it), the hardware and role it claimed, whether its last frame
/// arrived at zero relays, and the relay bytes it was heard through. Plus
/// `relays[]`: every relay byte this air has carried, with the named nodes each
/// byte could be. `protocol` narrows both tables — a relay byte means something
/// only within one protocol's addressing (fact 29).
async fn nodes(State(api): State<Arc<Api>>, Query(q): Query<NodesQ>) -> Response {
    let mut req = json!({"cmd": "nodes", "n": q.n.unwrap_or(200)});
    if let Some(d) = &q.direct_only {
        if crate::neighbours::Direct::from_query(d).is_none() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": format!(
                    "direct_only wants 1 (last frame at zero relays), ever (heard direct \
                     at some point) or 0; got {d:?}"
                )})),
            )
                .into_response();
        }
        req["direct_only"] = json!(d);
    }
    if let Some(p) = &q.protocol {
        if crate::neighbours::Airframe::from_query(p).is_none() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": format!(
                    "protocol wants meshtastic (or mt), meshcore (or mc), all or both; \
                     got {p:?}"
                )})),
            )
                .into_response();
        }
        req["protocol"] = json!(p);
    }
    reply(server::dispatch(&api.shared, req))
}

/// `POST /api/send` `{"text": "...", "protocol": "meshtastic"|"meshcore"}`.
/// Parks the request; the scan loop transmits it between dwells. Refused (409)
/// in monitor mode.
async fn send(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            // A 200 with `ok:false` is how this endpoint would look healthy to a
            // client that only checks the status code.
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": format!("send wants JSON: {e}")})),
            )
                .into_response();
        }
    };
    let mut cmd = json!({"cmd": "send"});
    if let Some(text) = req.get("text") {
        cmd["text"] = text.clone();
    }
    if let Some(p) = req.get("protocol") {
        cmd["protocol"] = p.clone();
    }
    // Passed through untouched: `dispatch` resolves the name against the rows
    // the scan loop armed and refuses one it does not have, so this handler does
    // not need to know which channels exist — and cannot invent a default.
    if let Some(c) = req.get("channel") {
        cmd["channel"] = c.clone();
    }
    reply(server::dispatch(&api.shared, cmd))
}

/// `POST /api/shutdown` — the cooperative stop, so the run still flushes its
/// state (Ctrl-C does not; see AGENTS "Commands").
async fn shutdown(State(api): State<Arc<Api>>) -> Response {
    reply(server::dispatch(&api.shared, json!({"cmd": "shutdown"})))
}

/// `POST /api/advert` — send an identity advert now instead of on its timer.
///
/// Parked, not executed: `dispatch("advert")` sets the same kind of one-shot
/// request `send` and `shutdown` use, because the scan loop owns the radio and
/// only `emit_frame` reaches the air (fact 32). The body may name `protocol`
/// (`meshcore` | `meshtastic` | `both`, default `both`); the loop refuses an
/// airframe this run never armed rather than pretending it queued a frame.
async fn advert(State(api): State<Arc<Api>>, body: Bytes) -> Response {
    let mut cmd = json!({"cmd": "advert"});
    if body.is_empty() {
        // No body is a real request ("send whatever this run has armed"), so it
        // is not a 400.
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => {
                if let Some(p) = v.get("protocol") {
                    cmd["protocol"] = p.clone();
                }
            }
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"ok": false, "error": format!(
                        "advert wants JSON with an optional protocol \
                         (meshcore | meshtastic | both): {e}"
                    )})),
                )
                    .into_response();
            }
        }
    }
    reply(server::dispatch(&api.shared, cmd))
}

/// `POST /api/restart` — parks the request like `send` and `shutdown`: the
/// scan loop owns the radio, so the restart happens at the top of its next
/// iteration — the loop exits cooperatively (state flush + MQTT goodbye) and
/// the process re-execs itself with the same argv. The request itself never
/// kills the process.
async fn restart(State(api): State<Arc<Api>>) -> Response {
    reply(server::dispatch(&api.shared, json!({"cmd": "restart"})))
}

/// `POST /api/mode` — park a mode switch (`monitor` <-> `run`). Like `restart`
/// this never touches the radio: the loop leaves at the top of its next
/// iteration, flushes state, says good-bye on the bus and re-execs as the mode
/// asked for. A scan run refuses (stop it first) and a fabric refuses (one
/// process, many radios).
async fn mode(State(api): State<Arc<Api>>, body: Bytes) -> Response {
    // An absent or malformed body is not a panic and not a silent `monitor`: the
    // dispatch's own `target` refusal names what it wanted.
    let target = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("target").cloned())
        .unwrap_or(Value::Null);
    reply(server::dispatch(
        &api.shared,
        json!({"cmd": "mode", "target": target}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    const BASE: &str = r#"
[device]
name = "web-bench"

[radio]
backend = "sim"
[radio.sim]
medium = "web-api-test"
node = 0
speed = 50

[slot]
name = "longfast"
protocol = "meshtastic"
freq_hz = 906875000
bw_khz = 250
sf = 11
cr = 5
"#;

    fn cfg(extra: &str) -> Config {
        let c: Config = toml::from_str(&format!("{BASE}{extra}")).expect("parses");
        c.validate().expect("validates");
        c
    }

    /// A run with views to read and no radio, **empty**: the web fixtures minus
    /// the rows [`api`] seeds. A test about "this run has heard nothing" cannot
    /// use the seeded one and subtract, because then it would be testing its own
    /// subtraction.
    pub(super) fn bare(extra: &str) -> Arc<Api> {
        let c = cfg(extra);
        let shared = Arc::new(Shared::new("web", vec![]));
        shared.set_monitor(false);
        // `start` attaches the live fan-out; a test that reaches the streaming
        // path needs the same, since `subscribe()` is `None` without it.
        let _ = shared.attach_live(c.web.live_capacity);
        let _ = shared.attach_snoop_live(c.web.live_capacity.max(64));
        let _ = shared.attach_spectrum_live(c.web.live_capacity.max(64));
        // Whatever credential the fixture's `[web]` table names is what the
        // listener is armed with — `None` for the fixtures that name none, which
        // is the point of several of them.
        Arc::new(Api::new(shared, &c))
    }

    /// Shared with `web::live::tests`: [`bare`] plus a couple of rows, so the
    /// read endpoints have something to return and the route-answers test can
    /// prove `/api/snoop/packet/1` exists (an empty ring answers 404, which is
    /// the right answer for a run that has heard nothing but says nothing about
    /// whether the route is mounted).
    pub(super) fn api(extra: &str) -> Arc<Api> {
        let api = bare(extra);
        api.shared.push("rx-mt", "  rx from=AABBCCDD len=42");
        api.shared.push("rx-mc", "  mc GRP_TXT ch=dmb");
        api.shared.push_snoop(snoop_row());
        api
    }

    /// A snoop row the read endpoints can be pointed at. Cursor 1, because
    /// `push_snoop` assigns it.
    fn snoop_row() -> crate::server::SnoopEntry {
        let mut e = crate::server::SnoopEntry::new("meshtastic", "longfast", 42);
        e.kind = "frame".into();
        e.from = Some("!aabbccdd".into());
        e
    }

    /// A documented path with a `{param}` is asked for with a real value: the
    /// document names the parameter, the test requests an instance of it.
    pub(super) fn sample_uri(path: &str) -> String {
        if let Some(rest) = path.strip_suffix('}') {
            if let Some(i) = rest.find('{') {
                return format!("{}1", &path[..i]);
            }
        }
        path.to_string()
    }

    #[test]
    fn a_parameterised_route_is_asked_for_with_a_real_value() {
        assert_eq!(sample_uri("/api/snoop/packet/{seq}"), "/api/snoop/packet/1");
        assert_eq!(sample_uri("/api/status"), "/api/status");
    }

    async fn get(api: Arc<Api>, uri: &str) -> (StatusCode, Value) {
        let res = router(api)
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        (status, body_json(res).await)
    }

    async fn post(api: Arc<Api>, uri: &str, body: &str) -> (StatusCode, Value) {
        let res = router(api)
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(uri)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        (status, body_json(res).await)
    }

    async fn body_json(res: axum::response::Response) -> Value {
        use http_body_util::BodyExt;
        let bytes = res.collect().await.expect("body collects").to_bytes();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    #[test]
    fn every_route_is_documented_and_the_doc_only_lists_real_routes() {
        let doc = openapi::doc(&[]);
        let paths = doc["paths"].as_object().expect("paths object");
        let documented: std::collections::BTreeSet<String> = paths
            .iter()
            .flat_map(|(p, m)| {
                m.as_object()
                    .into_iter()
                    .flat_map(move |ops| ops.keys().map(move |verb| format!("{verb} {p}")))
            })
            .collect();
        let routed: std::collections::BTreeSet<String> = ROUTES
            .iter()
            .map(|(p, m)| format!("{} {p}", m.as_str().to_lowercase()))
            .collect();
        assert_eq!(documented, routed, "openapi.json and ROUTES must agree");
    }

    #[tokio::test]
    async fn every_route_answers_and_another_method_is_405() {
        let api = api("");
        for (path, method) in ROUTES {
            let res = router(api.clone())
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method.clone())
                        .uri(sample_uri(path))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_ne!(res.status(), StatusCode::NOT_FOUND, "{method} {path} 404s");
        }
        // `/api/events` is a websocket: a plain GET without the upgrade headers
        // is refused, not answered with 200 and an empty body — a client would
        // read that as "the stream is empty", the failure mode this project
        // keeps being bitten by.
        let res = router(api.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        // A documented path with the wrong verb is 405, not a silent 200.
        let res = router(api)
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn status_and_index_report_mode_and_slots() {
        let a = api("");
        a.shared.set_monitor(true);
        let (status, v) = get(a.clone(), "/api/status").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["radio"], "web");
        assert_eq!(v["data"]["monitor"], true);
        assert_eq!(v["data"]["events"], 2);
        let (_, idx) = get(a, "/").await;
        assert_eq!(idx["mode"], "monitor");
        assert_eq!(idx["routes"].as_array().unwrap().len(), ROUTES.len());
    }

    #[tokio::test]
    async fn packets_supports_newest_first_cursors_and_kind_filters() {
        let a = api("");
        let (_, v) = get(a.clone(), "/api/packets?n=1").await;
        let events = v["data"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "newest first, capped");
        assert!(events[0]["line"].as_str().unwrap().contains("mc GRP_TXT"));
        // The newest-first page still hands back the cursor, so a client's
        // first poll is also where its websocket starts.
        assert_eq!(v["data"]["cursor"], 2);

        let (_, v) = get(a.clone(), "/api/packets?since=1").await;
        assert_eq!(v["data"]["events"].as_array().unwrap().len(), 1);
        assert_eq!(v["data"]["cursor"], 2);
        assert_eq!(v["data"]["truncated"], false);

        let (_, v) = get(a.clone(), "/api/packets?kind=rx-mc").await;
        let events = v["data"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], "rx-mc");
    }

    #[tokio::test]
    async fn send_is_parked_and_monitor_mode_refuses_it() {
        let a = api("");
        let (status, v) = post(
            a.clone(),
            "/api/send",
            r#"{"text":"hello","protocol":"meshtastic"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["queued"], true);
        let req = a.shared.take_tx().expect("parked for the scan loop");
        assert_eq!(req.text, "hello");

        // The same call against a monitor run is a 409, and nothing is parked.
        a.shared.set_monitor(true);
        let (status, v) = post(a.clone(), "/api/send", r#"{"text":"hello"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(v["code"], "monitor");
        assert!(
            a.shared.take_tx().is_none(),
            "refused at the door, not parked"
        );

        let (status, _) = post(a, "/api/send", "not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn shutdown_asks_the_loop_to_leave() {
        let stop = crate::engine::Stop::default();
        let shared = Arc::new(Shared::with_stop("web", Vec::new(), stop.clone()));
        let c = cfg("");
        let a = Arc::new(Api::new(shared, &c));
        let (status, v) = post(a.clone(), "/api/shutdown", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["stopping"], true);
        assert!(stop.requested());
    }

    #[tokio::test]
    async fn restart_parks_the_request_for_the_loop() {
        let shared = Arc::new(Shared::new("web", Vec::new()));
        let c = cfg("");
        let a = Arc::new(Api::new(shared.clone(), &c));
        let (status, v) = post(a, "/api/restart", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["queued"], true);
        assert!(
            matches!(shared.take_restart(), Some(crate::restart::Target::Same)),
            "taking it is the API: the loop's hook either acts on the target or refuses it"
        );
        // It parks the request; it does not stop the loop — the engine hook
        // owns the exit, the flush and the re-exec.
        assert!(!shared.stop_requested());
    }

    #[tokio::test]
    async fn root_serves_the_dashboard_to_a_browser_and_json_to_curl() {
        let a = api("");
        let res = router(a.clone())
            .oneshot(
                Request::builder()
                    .uri("/")
                    .header("accept", "text/html")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let ctype = res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(ctype.contains("text/html"), "{ctype}");
        // A bare client (curl) still gets the machine-readable index.
        let (_, body) = get(a, "/").await;
        assert_eq!(body["name"], "rustrepeater");
    }

    #[tokio::test]
    async fn a_password_gates_the_api_and_not_the_docs() {
        let hash = crate::auth::cheap_hash("s3cret-panel");
        let a = api(&format!(
            r#"
[web]
listen = "127.0.0.1:0"
admin_password_hash = "{hash}"
"#
        ));
        let (status, _) = get(a.clone(), "/api/status").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Header form.
        let res = router(a.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("authorization", basic("admin", "s3cret-panel"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        // A presentation this listener cannot check is refused, not ignored: the
        // door is the password, and `Bearer` names no scheme it holds.
        let (status, _) = header_get(
            a.clone(),
            "/api/status",
            "authorization",
            "Bearer s3cret-panel",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Query form, on the one request it is allowed on: a websocket handshake
        // cannot set a header.
        let status = upgrade(a.clone(), "/api/status?auth=YWRtaW46czNjcmV0LXBhbmVs").await;
        assert_eq!(status, StatusCode::OK);
        // Wrong password, including a prefix of the right one.
        let status = upgrade(a.clone(), "/api/status?auth=YWRtaW46czNjcmV0").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // The contract is public: it contains no secrets and a client needs it
        // to learn that auth is required.
        let (status, doc) = get(a, "/openapi.json").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            doc["components"]["securitySchemes"]["basicAuth"]["type"],
            "http"
        );
        assert!(doc["security"].is_array());
    }

    #[tokio::test]
    async fn a_query_credential_is_honoured_on_a_websocket_upgrade_only() {
        // Credentials in a URL get logged — by proxies, by access logs, by browser
        // history — so the shortcut exists only for the handshake that cannot set
        // a header. The same value on a plain GET is not a credential.
        let hash = crate::auth::cheap_hash("panel-open");
        let a = api(&format!(
            r#"
[web]
listen = "127.0.0.1:0"
admin_password_hash = "{hash}"
"#
        ));
        let (status, body) = get(a.clone(), "/api/status?auth=YWRtaW46cGFuZWwtb3Blbg==").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            body["error"]
                .as_str()
                .unwrap_or_default()
                .starts_with("no credential"),
            "{body}"
        );
        let status = upgrade(a.clone(), "/api/status?auth=YWRtaW46cGFuZWwtb3Blbg==").await;
        assert_eq!(status, StatusCode::OK);
        let status = upgrade(a.clone(), "/api/status?auth=YWRtaW46bm9wZQ==").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // `?token=` is not a credential at all any more: the bearer token is gone
        // from the schema, so a stale client that still sends one is simply not
        // authenticated rather than being silently compared against the password.
        let status = upgrade(a.clone(), "/api/status?token=panel-open").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // A percent-escape is read, so a `+` in a password can travel as `%2B`
        // instead of becoming a space on the way through the parser.
        let plus = crate::auth::cheap_hash("a+b");
        let plus = api(&format!(
            "[web]\nlisten = \"127.0.0.1:0\"\nadmin_password_hash = \"{plus}\"\n"
        ));
        // `admin:a+b` base64s to `YWRtaW46YSti`, whose `+` must arrive escaped.
        assert_eq!(
            upgrade(plus.clone(), "/api/status?auth=YWRtaW46YSti").await,
            StatusCode::OK
        );
        // `admin:a b` — the `+` read as a space — is a different password.
        assert_eq!(
            upgrade(plus, "/api/status?auth=YWRtaW46YSAi").await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn the_admin_password_is_a_credential_on_its_own() {
        // No token at all: the password is the whole door, presented as Basic.
        let hash = crate::auth::cheap_hash("panel-open");
        let a = api(&format!(
            r#"
[web]
listen = "127.0.0.1:0"
admin_password_hash = "{hash}"
"#
        ));
        for user in ["admin", ""] {
            let res = with_auth(a.clone(), "/api/status", &basic(user, "panel-open")).await;
            assert_eq!(res.status(), StatusCode::OK, "user {user:?}");
        }
        // A refusal never challenges: `WWW-Authenticate: Basic` is what makes a
        // browser open its own credentials dialog on top of this daemon's sign-in
        // page, which is the double prompt the operator reported. The schemes are
        // still named for a client that wants to know what to send.
        let res = with_auth(a.clone(), "/api/status", &basic("admin", "wrong")).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(
            res.headers().get(header::WWW_AUTHENTICATE).is_none(),
            "a challenge would pop the browser's own auth box"
        );
        assert_eq!(
            res.headers()
                .get("x-auth-methods")
                .unwrap()
                .to_str()
                .unwrap(),
            "Basic",
            "this listener holds a password and nothing else"
        );
        // A bearer token this listener was never given does not open it either.
        let (status, _) = header_get(a.clone(), "/api/status", "authorization", "Bearer x").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // The contract claims the one credential that works here, and not the
        // other one.
        let (_, doc) = get(a, "/openapi.json").await;
        assert_eq!(
            doc["components"]["securitySchemes"]["basicAuth"]["type"],
            "http"
        );
        assert!(doc["components"]["securitySchemes"]
            .get("bearerAuth")
            .is_none());
    }

    #[tokio::test]
    async fn basic_accepts_the_admin_user_and_nothing_else() {
        let a = guarded().await;
        let cases: Vec<(String, StatusCode)> = vec![
            (basic("admin", "panel-open"), StatusCode::OK),
            (basic("", "panel-open"), StatusCode::OK),
            (basic("ADMIN", "panel-open"), StatusCode::OK),
            (basic("root", "panel-open"), StatusCode::UNAUTHORIZED),
            (basic("admin", "panel-open "), StatusCode::UNAUTHORIZED),
            (basic("admin", ""), StatusCode::UNAUTHORIZED),
            // Not base64 of `user:password`…
            ("Basic not base64!!".into(), StatusCode::UNAUTHORIZED),
            // …and base64 of something that is not `user:password`.
            (basic_str("strongnocolon"), StatusCode::UNAUTHORIZED),
        ];
        for (presented, want) in cases {
            let res = with_auth(a.clone(), "/api/status", &presented).await;
            assert_eq!(res.status(), want, "{presented:?}");
        }
    }

    /// The two halves of one rule: a listener that holds a password refuses a
    /// bare client without challenging it, and a listener that holds nothing
    /// answers a bare client **and** a client that offers something it cannot
    /// check — refusing there would claim an authentication that never happened.
    #[tokio::test]
    async fn a_refusal_never_challenges_and_an_open_listener_never_pretends() {
        let a = guarded().await;
        let res = router(a.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            res.headers()
                .get("x-auth-methods")
                .unwrap()
                .to_str()
                .unwrap(),
            "Basic",
            "one credential, one scheme named"
        );
        assert!(
            res.headers().get(header::WWW_AUTHENTICATE).is_none(),
            "a challenge is a second login screen, drawn by the browser"
        );
        // A listener with no credential answers, and ignores one that is offered:
        // it has nothing to compare it against, and refusing would be a lie about
        // having authenticated the caller. `Web::open_api_note` is what tells the
        // operator this door is open, at startup.
        let a = api("[web]\nlisten = \"127.0.0.1:0\"\n");
        let (status, _) =
            header_get(a.clone(), "/api/status", "authorization", "Bearer whatever").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = header_get(
            a,
            "/api/status",
            "authorization",
            &basic("admin", "whatever"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// A listener with a password, which is the only credential shape this daemon
    /// has: the human's, presented as Basic.
    async fn guarded() -> Arc<Api> {
        let hash = crate::auth::cheap_hash("panel-open");
        api(&format!(
            r#"
[web]
listen = "127.0.0.1:0"
admin_password_hash = "{hash}"
"#
        ))
    }

    fn basic(user: &str, password: &str) -> String {
        basic_str(&format!("{user}:{password}"))
    }

    /// A raw `Authorization` value from a pre-encoded credential string, so a
    /// test can present something that is *not* `user:password`.
    fn basic_str(raw: &str) -> String {
        use base64::Engine;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        )
    }

    async fn with_auth(a: Arc<Api>, uri: &str, auth: &str) -> axum::response::Response {
        router(a)
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", auth)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn header_get(a: Arc<Api>, uri: &str, name: &str, value: &str) -> (StatusCode, Value) {
        let res = router(a)
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header(name, value)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        (res.status(), body_json(res).await)
    }

    /// The request shape a websocket handshake has: an `Upgrade: websocket` and no
    /// way to set `Authorization`. The path is a plain GET route rather than
    /// `/api/events`, because `oneshot` has no socket to hand over to a real
    /// upgrade — the gate runs before routing, so what is under test is whether
    /// the query credential was believed, and the answer is the status the handler
    /// (200) or the gate (401) produced.
    async fn upgrade(a: Arc<Api>, uri: &str) -> StatusCode {
        router(a)
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("connection", "upgrade")
                    .header("upgrade", "websocket")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .status()
    }

    #[tokio::test]
    async fn nodes_lists_heard_neighbours() {
        let a = api("");
        let hearing = crate::neighbours::Neighbour {
            id: "mt:aabbccdd".into(),
            proto: "meshtastic".into(),
            name: None,
            kind: None,
            heard: 1,
            last_seen: 10,
            rssi: Some(-70),
            snr4: Some(40),
            lat: None,
            lon: None,
            // The dashboard's "direct" column is built from these two, so the
            // REST shape has to carry them: `hops: 0` is "this antenna heard it".
            hops: Some(0),
            direct_seen: 7,
        };
        a.shared
            .set_neighbours(vec![crate::neighbours::NodeRow::new(
                hearing,
                crate::neighbours::NodeExtra {
                    short_name: Some("AB".into()),
                    name_source: Some("mt-nodeinfo".into()),
                    // A packet the ring does not hold: the route must answer null
                    // rather than offer a link to a frame it cannot produce.
                    name_seq: Some(99),
                    ..Default::default()
                },
            )]);
        let (status, v) = get(a.clone(), "/api/nodes?n=5").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["count"], 1);
        assert_eq!(v["data"]["nodes"][0]["id"], "mt:aabbccdd");
        assert_eq!(v["data"]["nodes"][0]["hops"], 0);
        assert_eq!(v["data"]["nodes"][0]["direct_seen"], 7);
        assert_eq!(v["data"]["nodes"][0]["short_name"], "AB");
        assert_eq!(v["data"]["nodes"][0]["direct"], true);
        assert!(v["data"]["nodes"][0]["name_packet"].is_null());
        assert!(v["data"]["nodes"][0]["last_packet"].is_null());
        assert_eq!(v["data"]["relays"].as_array().unwrap().len(), 0);
        assert!(v["data"]["relays_note"].is_string());
        // A filter the daemon does not know is a 400, not an unfiltered list.
        assert_eq!(
            get(a, "/api/nodes?direct_only=maybe").await.0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn query_pairs_and_constant_time_compare() {
        assert_eq!(
            query_pairs("a=1&token=abc&kind=rx-mt"),
            vec![
                ("a".to_string(), "1".to_string()),
                ("token".to_string(), "abc".to_string()),
                ("kind".to_string(), "rx-mt".to_string())
            ]
        );
        assert!(crate::auth::ct_eq(b"abc", b"abc"));
        assert!(!crate::auth::ct_eq(b"abc", b"abd"));
        assert!(
            !crate::auth::ct_eq(b"abc", b"ab"),
            "a prefix is not a match"
        );
    }
}
