//! HTTP + websocket API (Phase 4 backend).
//!
//! The rule this module is built around: **the scan loop owns the radio.** The
//! engine reads the chip, times the dwells and charges the duty budget, so an
//! HTTP handler must never do any of those things. Everything here is either a
//! *reader* of the same views the companion socket serves ([`Shared`]) or a
//! writer of the same two parked requests (`send`, `shutdown`) that the loop
//! picks up between dwells. That is also why `POST /api/config/apply` answers
//! `restart_required` instead of pretending it retuned a live run, and why
//! [`slots_api`] hands back a diff and a candidate file instead of retuning one.
//!
//! The read endpoints are thin adapters over [`crate::server::dispatch`], so the
//! socket (`rr-cli ctl`) and the API cannot drift apart: one implementation,
//! two transports.
//!
//! Off by default: no `[web] listen`, no server. A bind outside loopback without
//! a token is refused by [`Config::validate`] — this API serves the config file
//! (redacted) and can ask for a transmit.

mod advert_api;
mod assets;
mod channels_api;
mod config_api;
mod live;
mod metrics_api;
mod mqtt_api;
mod openapi;
mod presets_api;
mod slots_api;
mod snoop_api;

use anyhow::{Context, Result};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, Method, StatusCode};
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
    ("/api/events", Method::GET),
    // The snoop ring (structured per-frame capture, its own cursor) as a page
    // and as a stream, and the per-minute metric buckets. Readers only, like
    // everything else here: the scan loop owns the radio.
    ("/api/snoop", Method::GET),
    ("/api/snoop/events", Method::GET),
    ("/api/metrics", Method::GET),
    ("/api/config", Method::GET),
    ("/api/config/effective", Method::GET),
    ("/api/config/validate", Method::POST),
    ("/api/config/apply", Method::POST),
    // Curated radio presets a slot editor pre-populates from (static data).
    ("/api/config/presets", Method::GET),
    // The scan plan as editable drafts, and the diff a new plan would make.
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
    // The bus: `[mqtt]`'s scalars, including the broker password, which is why
    // this route is peer-gated like the channel writer. No endpoint here serves
    // a credential — the file is the only place the password lands.
    ("/api/config/mqtt", Method::POST),
];

/// What a handler may reach: the engine's views, the config it is running, the
/// text that config was read from, and the token. Never the radio.
pub struct Api {
    pub shared: Arc<Shared>,
    /// The config the scan loop actually armed with. `apply` changes the file on
    /// disk, not this, until the process restarts — which is why `/api/config`
    /// reports whether the two agree.
    pub running: Arc<Config>,
    /// The file's text at load time, for that comparison (`None` when the run
    /// was not started from a file).
    pub running_text: Option<String>,
    token: Option<String>,
}

impl Api {
    fn new(shared: Arc<Shared>, cfg: &Config, token: Option<String>) -> Self {
        let running_text = cfg
            .source
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok());
        Self {
            shared,
            running: Arc::new(cfg.clone()),
            running_text,
            token,
        }
    }
}

/// Start the API when `[web] listen` is set. Bind errors are returned, not
/// swallowed into the server thread: a daemon that silently has no API because
/// the port is taken is a daemon someone will debug over SSH at 2 a.m.
pub fn start(cfg: &Config, shared: Arc<Shared>) -> Result<()> {
    let Some(listen) = cfg.web.listen.clone() else {
        return Ok(());
    };
    let token = cfg.web.resolve_token()?;
    let listener = std::net::TcpListener::bind(resolve_addr(&listen)?)
        .with_context(|| format!("binding web API {listen}"))?;
    let bound = listener
        .local_addr()
        .context("reading the web API's bound address")?;
    // `tokio::net::TcpListener::from_std` requires non-blocking mode.
    listener.set_nonblocking(true).ok();
    let api = Arc::new(Api::new(shared.clone(), cfg, token.clone()));
    // The live fan-out exists only while the API does; `push` skips it when it
    // does not, so a run without `[web]` pays nothing per event. The snoop
    // fan-out is attached the same way for the same reason: a daemon with no
    // API does not build frames nobody will read.
    let _ = shared.attach_live(cfg.web.live_capacity);
    let _ = shared.attach_snoop_live(cfg.web.live_capacity.max(64));
    println!(
        "web API: http://{bound}{} — REST + /api/events, contract at /openapi.json",
        if token.is_some() {
            " (bearer token required)"
        } else {
            " (no auth: loopback bind)"
        }
    );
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
    let auth = middleware::from_fn_with_state(api.clone(), require_token);
    let api_routes = Router::new()
        .route("/status", get(status))
        .route("/packets", get(packets))
        .route("/nodes", get(nodes))
        .route("/send", post(send))
        .route("/shutdown", post(shutdown))
        .route("/events", get(live::events))
        // The snoop ring: every heard frame as fields. Two routes, because the
        // page and the stream answer different questions (see
        // `web/snoop_api.rs`): the page is a cursor read with filters, the
        // stream is the same ring pushed as it fills.
        .route("/snoop", get(snoop_api::snoop))
        .route("/snoop/events", get(snoop_api::stream))
        .route("/metrics", get(metrics_api::metrics))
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
        .route("/config/mqtt", post(mqtt_api::post_mqtt))
        .route_layer(auth);
    Router::new()
        .route("/", get(index))
        .route("/openapi.json", get(openapi_json))
        .nest("/api", api_routes)
        .fallback(fallback)
        .with_state(api)
}

/// Bearer-token gate for `/api/*`. Unset token (only legal on a loopback bind,
/// per `Config::validate`) means no gate.
///
/// A websocket client cannot set a header, so `?token=` is accepted too. That is
/// a deliberate, documented trade: a query string can end up in a proxy's access
/// log, which is one more reason the token is required the moment the bind stops
/// being loopback.
async fn require_token(
    State(api): State<Arc<Api>>,
    req: axum::extract::Request,
    next: Next,
) -> Response {
    let Some(want) = &api.token else {
        return next.run(req).await;
    };
    let header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
                .unwrap_or(v)
                .to_string()
        });
    let query = req.uri().query().unwrap_or("").to_string();
    let presented = match header {
        Some(h) if !h.is_empty() => Some(h),
        _ => query_pairs(&query)
            .into_iter()
            .find(|(k, _)| k == "token")
            .map(|(_, v)| v),
    };
    if presented.is_some_and(|got| ct_eq(got.as_bytes(), want.as_bytes())) {
        return next.run(req).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"ok": false, "error": "missing or incorrect bearer token"})),
    )
        .into_response()
}

/// Constant-time compare: the token is a secret, and `==` on bytes leaks how
/// many leading bytes were right.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Minimal `application/x-www-form-urlencoded`-style split (the query half of a
/// URI, no percent-decoding needed for a token we compare byte for byte).
fn query_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_string(), v.to_string())
        })
        .collect()
}

/// Map a `dispatch` reply onto a status code. `ok:false` is the client's fault
/// unless it carries a code that says otherwise.
fn reply(v: Value) -> Response {
    let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = match (ok, v.get("code").and_then(Value::as_str)) {
        (true, _) => StatusCode::OK,
        (false, Some("monitor")) => StatusCode::CONFLICT,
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
        "version": env!("CARGO_PKG_VERSION"),
        "radio": api.shared.radio,
        "mode": if api.shared.is_monitor() { "monitor" } else { "run" },
        "authenticated": api.token.is_some(),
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
    Json(openapi::doc(api.token.is_some()))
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
}

async fn nodes(State(api): State<Arc<Api>>, Query(q): Query<NodesQ>) -> Response {
    let mut req = json!({"cmd": "nodes", "n": q.n.unwrap_or(50)});
    if let Some(n) = q.n {
        req["n"] = json!(n);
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
    reply(server::dispatch(&api.shared, cmd))
}

/// `POST /api/shutdown` — the cooperative stop, so the run still flushes its
/// state (Ctrl-C does not; see AGENTS "Commands").
async fn shutdown(State(api): State<Arc<Api>>) -> Response {
    reply(server::dispatch(&api.shared, json!({"cmd": "shutdown"})))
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

    /// Shared with `web::live::tests`: a run with views to read and no radio.
    pub(super) fn api(extra: &str) -> Arc<Api> {
        let c = cfg(extra);
        let shared = Arc::new(Shared::new("web", vec![]));
        shared.set_monitor(false);
        // `start` attaches the live fan-out; a test that reaches the streaming
        // path needs the same, since `subscribe()` is `None` without it.
        let _ = shared.attach_live(c.web.live_capacity);
        let _ = shared.attach_snoop_live(c.web.live_capacity.max(64));
        let api = Arc::new(Api::new(shared, &c, c.web.resolve_token().unwrap()));
        // A couple of events so the read endpoints have something to return.
        api.shared.push("rx-mt", "  rx from=AABBCCDD len=42");
        api.shared.push("rx-mc", "  mc GRP_TXT ch=dmb");
        api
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
        let doc = openapi::doc(false);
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
                        .uri(*path)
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
        let a = Arc::new(Api::new(shared, &c, None));
        let (status, v) = post(a.clone(), "/api/shutdown", "").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["stopping"], true);
        assert!(stop.requested());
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
    async fn a_token_gates_the_api_and_not_the_docs() {
        let a = api(r#"
[web]
listen = "127.0.0.1:0"
token = "s3cret-token"
"#);
        let (status, _) = get(a.clone(), "/api/status").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Header form.
        let res = router(a.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("authorization", "Bearer s3cret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        // Query form (a websocket handshake cannot set a header).
        let (status, _) = get(a.clone(), "/api/status?token=s3cret-token").await;
        assert_eq!(status, StatusCode::OK);
        // Wrong token, including a prefix of the right one.
        let (status, _) = get(a.clone(), "/api/status?token=s3cret").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // The contract is public: it contains no secrets and a client needs it
        // to learn that auth is required.
        let (status, doc) = get(a, "/openapi.json").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            doc["components"]["securitySchemes"]["bearerAuth"]["type"],
            "http"
        );
        assert!(doc["security"].is_array());
    }

    #[tokio::test]
    async fn nodes_lists_heard_neighbours() {
        let a = api("");
        a.shared.set_neighbours(vec![crate::neighbours::Neighbour {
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
        }]);
        let (status, v) = get(a, "/api/nodes?n=5").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["data"]["count"], 1);
        assert_eq!(v["data"]["nodes"][0]["id"], "mt:aabbccdd");
        assert_eq!(v["data"]["nodes"][0]["hops"], 0);
        assert_eq!(v["data"]["nodes"][0]["direct_seen"], 7);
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
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"), "a prefix is not a match");
    }
}
