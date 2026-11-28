//! `POST /api/config/channels` — **one channel key, write-only by design**.
//!
//! This route exists for exactly one thing: setting or generating a channel key
//! without ever handing a key to the client. `GET /api/config/effective` carries
//! the channel list (hash, `key.ok`, `key.bytes`, `is_tx_default`) and is the
//! only place a channel is described; nothing here may add a read path.
//!
//! The pieces it is built from, so there is one obvious way to do each:
//!
//! * `config_api::check(&text)` — parse + `Config::validate` on the candidate;
//! * `toml_edit` — move the one value, keep every other byte of the document
//!   (a line-splicing rewrite cannot promise that for a table that may be
//!   interleaved, which is why `slots_api` refuses that case instead);
//! * `config_api::write_toml(path, text, previous)` — the API's one write path
//!   (`.bak` at 0600, temp + rename, group/other bits dropped when the document
//!   holds a key) — after which the answer is `restart_required: true`,
//!   because the scan loop keeps the config it armed with;
//! * `slots_api::unified_diff` — the diff the operator reads, which moves one
//!   line even though the value itself is never served.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::sync::Arc;

use super::Api;

/// TODO(channels): set/generate the key, write the file, answer the derived
/// hash. Until then the route is a loud 501 rather than a 404 that would read
/// as "this API has no such feature".
pub async fn post_channel(State(_api): State<Arc<Api>>, _body: axum::body::Bytes) -> Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        axum::Json(json!({
            "ok": false,
            "error": "channel key writes are not implemented on this build"
        })),
    )
        .into_response()
}
