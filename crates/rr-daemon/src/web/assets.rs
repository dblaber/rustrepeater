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
            "rustrepeater: dashboard bundle unavailable\n",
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
}
