//! The dashboard, embedded into the daemon binary.
//!
//! The SPA is a plain static bundle (`ui/dist`, built by Vite) compiled into the
//! binary by `build.rs` — a daemon install is a single binary and a network
//! bind, with no node toolchain on the host. `GET /` serves it; every other
//! static path is served from the same directory; an unknown path inside the
//! SPA falls back to `index.html` (the client router owns that route), while an
//! unknown `/api/*` path answers a 404 JSON, never an HTML body that a client
//! would have to parse.

use axum::body::Bytes;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "$OUT_DIR/dist"]
struct StaticAssets;

const INDEX: &str = "index.html";

/// `index.html` from the embedded bundle. `Some(_)` always: `build.rs` writes a
/// placeholder when there is nothing to serve, so the fallback route can never
/// 404 on a fresh clone.
pub fn index() -> Option<(StatusCode, Bytes, &'static str)> {
    serve(INDEX)
}

/// Serve `<path>` from the embedded bundle. Returns `None` when the file does
/// not exist (the caller decides whether that is a fallback, a 404 or a JSON
/// error).
pub fn serve(path: &str) -> Option<(StatusCode, Bytes, &'static str)> {
    let clean = path.trim_start_matches('/');
    let asset = StaticAssets::get(clean)?;
    let data: Bytes = asset.data.to_vec().into();
    let content_type = content_type(clean);
    Some((StatusCode::OK, data, content_type))
}

/// The dashboard is the one surface that holds a bearer token and — once the
/// key endpoint is in use — a channel key. It executes its own bundle and
/// nothing else: **no `'unsafe-inline'` on `script-src`**, which is the half
/// that matters, and no framing. `style-src` keeps `'unsafe-inline'` only
/// because React writes `style=` attributes; a style attribute cannot execute.
/// `connect-src 'self'` is what lets the websocket open and refuses an origin
/// anybody else named.
///
/// `img-src` names **one** foreign host: `tile.openstreetmap.org`, for `/map`.
/// The map fetches its tiles in the browser, so the daemon still makes no
/// outbound request on the panel's behalf and the radio's host needs no internet
/// to serve this page. A named host and not `https:` is deliberate — a wildcard
/// would let a bundle ask a server of its choosing for pixels, and pixels are a
/// channel. `connect-src 'self'` still stops that bundle from *reading* anything
/// it fetched; a tile is displayed, never parsed. The page also has a tiles-off
/// mode (`localStorage rustrepeater.map.tiles`), and the map draws the same
/// markers either way.
const CSP: &str = "default-src 'self'; \
                   script-src 'self'; \
                   style-src 'self' 'unsafe-inline'; \
                   img-src 'self' data: https://tile.openstreetmap.org; \
                   font-src 'self'; \
                   connect-src 'self'; \
                   frame-ancestors 'none'; \
                   base-uri 'none'; \
                   form-action 'self'; \
                   object-src 'none'";

/// `no-referrer` was the first value here, and it broke `/map`: OpenStreetMap's
/// tile CDN refuses a request with no `Referer` — `x-blocked: No referer sent` —
/// and answers it with a 200-status "Access blocked" placeholder PNG, so the
/// browser never reports an error and the map just fills with grey tiles. The
/// policy therefore sends the **origin only** across origins: enough for their
/// filter (`http://host:port/`, never the path, never a query, so a token in a
/// `?auth=` never travels), and nothing about the daemon's routes leaves the
/// machine. Same-origin requests still get the full URL, which is the browser's
/// own default behaviour and stays inside the same daemon.
const REFERRER_POLICY: &str = "origin-when-cross-origin";

/// Response headers for an embedded asset. Hashed `/assets/*` bundles are
/// immutable (the name changes when the content changes); everything else —
/// index.html and the fixed-name public files — is always re-validated, so an
/// update is never invisible to a visitor whose browser holds a stale copy.
fn cache_header(path: &str) -> HeaderValue {
    let v = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    HeaderValue::from_static(v)
}

/// Map of file-type → MIME, by extension. Anything unknown is `application/octet-stream`
/// (a client that cannot read it is honest about it) rather than a guess that
/// lies about what it is.
fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        // The manifest is the browser's install document, not this crate's API
        // JSON: an installed-PWA check reads the media type, so it goes out as
        // its own type. Served `no-cache` like every fixed-name file, because a
        // manifest whose icon list moved must never sit stale in a browser.
        Some("webmanifest") => "application/manifest+json; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        Some("map") => "application/json",
        _ => "application/octet-stream",
    }
}

/// The whole static/SPA response for one path. An `api/` path is always a 404
/// JSON (never an HTML body); a known file is served with the right cache rule;
/// anything else is the SPA's `index.html` (the client router owns that route).
pub fn respond(path: &str) -> Response {
    let clean = path.trim_start_matches('/').to_string();
    if clean.starts_with("api/") || clean == "api" {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"ok": false, "error": "not found"}"#,
        )
            .into_response();
    }
    if clean.is_empty() {
        // `GET /` is served directly by the router (JSON vs HTML depends on
        // Accept); the fallback only sees unknown paths.
        return respond_index(&clean);
    }
    if let Some((status, body, ctype)) = serve(&clean) {
        return (
            status,
            [
                (header::CONTENT_TYPE, HeaderValue::from_str(ctype).unwrap()),
                (header::CACHE_CONTROL, cache_header(&clean)),
                (
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(CSP),
                ),
                (
                    header::X_CONTENT_TYPE_OPTIONS,
                    HeaderValue::from_static("nosniff"),
                ),
                (
                    header::REFERRER_POLICY,
                    HeaderValue::from_static(REFERRER_POLICY),
                ),
            ],
            body,
        )
            .into_response();
    }
    // Unknown path: the SPA owns it. Serve the bundle, never a blank 404 page.
    respond_index(&clean)
}

fn respond_index(_path: &str) -> Response {
    let Some((status, body, ctype)) = index() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "text/plain")],
            "rustrepeater: dashboard is not built\n",
        )
            .into_response();
    };
    (
        status,
        [
            (header::CONTENT_TYPE, HeaderValue::from_str(ctype).unwrap()),
            // index.html is always no-cache — an update must never sit invisible
            // to a visitor whose browser holds a stale bundle of the page shell.
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY")),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(CSP),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static(REFERRER_POLICY),
            ),
        ],
        body,
    )
        .into_response()
}

/// The same response, used by `GET /` when the client asked for an HTML page.
pub fn index_html() -> Response {
    respond_index(INDEX)
}

/// Serve the JSON index document instead of the dashboard.
pub fn index_json(body: Bytes) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether this binary embeds the real dashboard or `build.rs`'s placeholder.
    ///
    /// A missing `ui/dist` is a supported build (the API and the dashboard pages
    /// still answer, with a page that says how to build it), so the tests that
    /// grade the *bundle* — the PWA document, the pre-paint theme script — say so
    /// and stop rather than fail a fresh clone. `is_bundle()` is the only place
    /// that knows the placeholder's marker, so a test cannot mistake one for the
    /// other.
    fn bundle_is_built() -> bool {
        index().is_some_and(|(_, body, _)| {
            !String::from_utf8_lossy(&body).contains("Dashboard not built")
        })
    }

    #[test]
    fn unknown_api_paths_answer_json_404_not_html() {
        let res = respond("/api/does-not-exist");
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let ctype = res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(ctype.contains("application/json"), "{ctype}");
    }

    #[test]
    fn fallback_path_serves_the_bundle() {
        let res = respond("/nonexistent-spa-route");
        assert_eq!(res.status(), StatusCode::OK);
        let ctype = res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(ctype.contains("text/html"), "{ctype}");
    }

    /// The page that holds a bearer token — and, with key writes in play, a
    /// channel key — executes only its own bundle. This is checked on the page
    /// the operator actually loads, and on the fallback path a client router
    /// route lands on, because both go through `respond_index`.
    #[test]
    fn the_dashboard_carries_a_script_policy_and_refuses_framing() {
        for (what, res) in [
            ("index", index_html()),
            ("spa route", respond("/some/client/route")),
        ] {
            let csp = res
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap_or_else(|| panic!("{what}: no CSP header"))
                .to_str()
                .unwrap()
                .to_string();
            assert!(csp.contains("default-src 'self'"), "{what}: {csp}");
            assert!(csp.contains("frame-ancestors 'none'"), "{what}: {csp}");
            assert!(csp.contains("connect-src 'self'"), "{what}: {csp}");
            assert!(csp.contains("object-src 'none'"), "{what}: {csp}");
            let script = csp
                .split(';')
                .map(str::trim)
                .find(|d| d.starts_with("script-src"))
                .unwrap_or_else(|| panic!("{what}: no script-src in {csp}"));
            assert!(
                !script.contains("unsafe-inline"),
                "the script policy allows inline script: {what}: {script}"
            );
            assert!(script.contains("'self'"), "{what}: {script}");
            // The one foreign origin this page may reach is named, not opened.
            // `https:` or `*` would let the bundle ask any server for pixels; the
            // map's tiles are the only reason a foreign host is here at all.
            let img = csp
                .split(';')
                .map(str::trim)
                .find(|d| d.starts_with("img-src"))
                .unwrap_or_else(|| panic!("{what}: no img-src in {csp}"));
            for open in ["*", "https:", "http:"] {
                assert!(
                    !img.split_whitespace().any(|s| s == open),
                    "the image policy opens every host ({open}): {what}: {img}"
                );
            }
            assert!(img.contains("data:"), "{what}: {img}");
        }
    }

    /// `no-referrer` here silently broke `/map`: OpenStreetMap's tile CDN
    /// refuses a referer-less request with a 200-status "Access blocked"
    /// placeholder image, so the browser reports no error and nothing else in
    /// this suite would notice. The policy has to send *something* cross-origin,
    /// and the origin is the least it can send — a path or a query would carry
    /// the daemon's routes, or a `?auth=` credential, to a third party.
    #[test]
    fn the_referrer_policy_lets_the_map_tiles_load_without_leaking_a_path() {
        for (what, res) in [
            ("index", index_html()),
            ("spa route", respond("/some/client/route")),
            ("asset", respond(INDEX)),
        ] {
            let policy = res
                .headers()
                .get(header::REFERRER_POLICY)
                .unwrap_or_else(|| panic!("{what}: no Referrer-Policy header"))
                .to_str()
                .unwrap()
                .to_string();
            assert_eq!(policy, "origin-when-cross-origin", "{what}: {policy}");
            assert_ne!(
                policy, "no-referrer",
                "{what}: no-referrer makes tile.openstreetmap.org serve a blocked tile"
            );
        }
    }

    /// The PWA half of the bundle. Three things can silently break an install
    /// and none of them throws: a manifest that is served but is not valid JSON,
    /// an icon path the manifest names and the bundle does not hold (the
    /// browser's install check drops the app without a word), and an
    /// `index.html` that never names the manifest. So this grades the files the
    /// browser fetches, not the source tree: the manifest parses, every `src`
    /// resolves through the same `serve` the browser calls, one icon is
    /// maskable, and the shell's own HTML names the document.
    #[test]
    fn the_install_document_and_every_icon_it_names_are_in_the_bundle() {
        if !bundle_is_built() {
            // One literal: `eprintln!` takes a format string, not an expression.
            eprintln!("skipping the_install_document_and_every_icon_it_names_are_in_the_bundle: no built dashboard in this binary, only build.rs's placeholder — `cd ui && npm ci && npm run build` to grade it");
            return;
        }
        let (_, body, ctype) =
            serve("manifest.webmanifest").expect("manifest.webmanifest is not in the bundle");
        assert_eq!(ctype, "application/manifest+json; charset=utf-8");
        let doc: serde_json::Value =
            serde_json::from_slice(&body).expect("the manifest is not valid JSON");
        assert_eq!(
            doc["display"], "standalone",
            "an installed window must open as itself"
        );
        assert_eq!(doc["start_url"], "/");
        let icons = doc["icons"]
            .as_array()
            .expect("the manifest has no icons array");
        assert!(!icons.is_empty(), "the manifest lists no icons");
        let mut maskable = false;
        for icon in icons {
            let src = icon["src"].as_str().expect("an icon with no src");
            assert!(
                serve(src.trim_start_matches('/')).is_some(),
                "the manifest names {src} but the bundle does not hold it"
            );
            maskable |= icon["purpose"] == "maskable";
        }
        assert!(
            maskable,
            "no maskable icon: Android crops a maskable frame to its own shape"
        );

        let (_, html, _) = index().expect("the shell is not in the bundle");
        let html = String::from_utf8_lossy(&html);
        assert!(
            html.contains(r#"rel="manifest""#),
            "index.html does not name the manifest, so no browser reads this document"
        );
        assert!(
            html.contains("viewport-fit=cover"),
            "index.html lets the shell lay out under the notch and past the safe areas"
        );

        // The worker is what turns a manifest into an installable app, and its
        // type is part of the contract: a worker served as octet-stream is
        // refused outright.
        let (_, _, worker_type) = serve("sw.js").expect("the service worker is not in the bundle");
        assert!(
            worker_type.starts_with("text/javascript"),
            "a worker served as {worker_type} is refused by the browser"
        );
    }

    /// The theme's pre-paint half. The bundle cannot paint the first frame —
    /// a module is deferred, so a light machine would flash the dark palette
    /// for one frame, which is the one thing a light theme owes an operator not
    /// to do. `public/theme-init.js` is that frame's whole answer, and it only
    /// works while three things stay true: it is in the blocking `<head>`, it
    /// reads the same storage key `ui/src/theme.ts` writes, and the document
    /// declares both schemes so the UA's own controls follow.
    ///
    /// This is a source-level check on purpose. The failure it prevents is
    /// silent in a browser (a deferred script is deferred whether or not it is
    /// the right one), and the symptom is the flash, not an error.
    #[test]
    fn the_pre_paint_theme_script_is_blocking_and_reads_the_same_key() {
        if !bundle_is_built() {
            // One literal: `eprintln!` takes a format string, not an expression.
            eprintln!("skipping the_pre_paint_theme_script_is_blocking_and_reads_the_same_key: no built dashboard in this binary, only build.rs's placeholder — `cd ui && npm ci && npm run build` to grade it");
            return;
        }
        let (_, body, ctype) = serve("theme-init.js").expect("theme-init.js is not in the bundle");
        assert_eq!(ctype, "text/javascript; charset=utf-8");
        let script = String::from_utf8_lossy(&body);
        assert!(
            script.contains("rustrepeater.theme"),
            "the pre-paint script reads another key than ui/src/theme.ts stores"
        );
        assert!(
            script.contains("prefers-color-scheme: light"),
            "the pre-paint script asks the OS nothing"
        );
        assert!(
            script.contains("data-theme"),
            "the pre-paint script sets no attribute, so the palette never moves"
        );

        let (_, html, _) = index().expect("the shell is not in the bundle");
        let html = String::from_utf8_lossy(&html);
        let head = html
            .split_once("</head>")
            .map(|(h, _)| h)
            .expect("index.html has no </head>");
        // Blocking, or it is not pre-paint: `defer`/`async`/`type="module"`
        // each move the first paint before the script runs, which is the whole
        // bug this test exists to catch.
        let at = head
            .find(r#"<script src="/theme-init.js"></script>"#)
            .expect("index.html does not load theme-init.js");
        assert!(
            !head[at..].split('>').next().unwrap_or("").contains("defer")
                && !head[at..].split('>').next().unwrap_or("").contains("async"),
            "theme-init.js is deferred or async: the first frame paints the wrong palette"
        );
        assert!(
            html.contains(r#"content="dark light""#),
            "a single-scheme declaration pins the OS controls to one theme"
        );
    }

    /// Both PWA files keep a fixed name, so a browser must revalidate them: a
    /// cached manifest would hold an icon list this build no longer has, and a
    /// cached worker would keep serving a page past the update that replaced it.
    #[test]
    fn the_pwa_files_are_revalidated_never_snapshotted() {
        // `theme-init.js` is in `index.html`'s blocking path and is the half of
        // the theme that must not flash; a cached-stale copy would flash the
        // other palette on the next cold load.
        for path in ["manifest.webmanifest", "sw.js", "theme-init.js"] {
            let res = respond(path);
            assert_eq!(res.status(), StatusCode::OK, "{path}");
            let cache = res
                .headers()
                .get(header::CACHE_CONTROL)
                .unwrap_or_else(|| panic!("{path}: no Cache-Control"))
                .to_str()
                .unwrap()
                .to_string();
            assert_eq!(cache, "no-cache", "{path}");
        }
    }
}
