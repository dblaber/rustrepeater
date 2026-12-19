//! `GET /api/snoop/packet/<seq>` — one heard frame, and what it means.
//!
//! The snoop list row answers "what came over the air"; this answers "what was
//! it". Same ring, one row deeper: the frame's own bytes and the plaintext a
//! channel key opened, plus [`crate::viewer`]'s interpretation of them.
//!
//! What it does **not** do is read anything the ring does not hold. The ring
//! keeps the heard bytes and the opened plaintext because the MQTT publisher
//! needs both to put a frame on the bus the way firmware does; this route shows
//! them, and that is the whole of its authority. A frame that no key opened has
//! no plaintext to serve and gets the daemon's own reason instead — the same
//! sentence the feed shows, never a blank panel that reads like a bug in the
//! reader's config.
//!
//! It is a **reader** of [`server::Shared`] like every other route here: no
//! radio, no decryption, no second decode path that could disagree with the scan
//! loop's.

use crate::server;
use crate::viewer;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::sync::Arc;

use super::Api;

/// `GET /api/snoop/packet/<seq>` — `seq` is a snoop cursor, or `latest` for the
/// newest row the ring holds.
///
/// `latest` exists because the neighbour page wants "the last packet this node
/// was heard in" and must not guess a cursor to ask for one; it takes the same
/// optional filters as the list (`slot`, `protocol`, `kind`, `decoded`, `ch`,
/// `node`, `since`) so a link from a filtered feed lands on a row that feed
/// could have shown.
pub async fn packet(
    Path(which): Path<String>,
    State(api): State<Arc<Api>>,
    q: axum::extract::Query<Filters>,
) -> Response {
    let detail = match which.trim() {
        "latest" => api.shared.snoop_latest(|e| q.matches(e)),
        n => match n.parse::<u64>() {
            Ok(seq) => api.shared.snoop_detail(seq),
            Err(_) => {
                // A cursor that is not a number is the caller's mistake, and a 200
                // carrying `ok: false` is how a client learns to ignore this route's
                // status code forever.
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "code": "bad_seq",
                        "error": format!(
                            "Packet reference {which:?} is neither a packet cursor nor `latest`"
                        ),
                    })),
                )
                    .into_response();
            }
        },
    };
    let Some(detail) = detail else {
        // The contract this route was agreed with is `404 { error: "aged_out" }`: a
        // cursor the ring no longer holds is the *expected* answer once retention
        // moves on, and a client needs one stable word to branch on rather than a
        // sentence it has to pattern-match. The specifics ride beside it in `note`,
        // because "aged_out" alone is the next question the operator asks — and
        // "this run never heard that frame" is a different answer from "it aged
        // out", so the two are not collapsed into one claim.
        let retained = api.shared.snoop_retained();
        let heard = api.shared.snoop_count() as usize;
        let (_, cursor, _) = api.shared.snoop_rows(&server::SnoopFilter {
            since: None,
            n: 1,
            protocol: None,
            kind: None,
            packet: None,
            decoded_only: false,
        });
        let note = if heard == 0 {
            "this run has not heard a packet yet".to_string()
        } else {
            format!(
                "the retained packet history holds {retained} of the {heard} packets recorded this run (newest \
                 cursor {cursor}){}",
                if heard > retained {
                    ", so older packets have been evicted"
                } else {
                    ", and nothing has been evicted — this run never held that packet"
                }
            )
        };
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "ok": false,
                "code": "aged_out",
                "error": "aged_out",
                "note": note,
                "cursor": cursor,
                "retained": retained,
                "heard": heard,
            })),
        )
            .into_response();
    };
    let view = viewer::view(&detail.entry, detail.plain.as_deref());
    let mut data = match serde_json::to_value(&detail) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": format!("packet: {e}")})),
            )
                .into_response()
        }
    };
    data["view"] = view;
    // The cursor is inside the flattened row; repeat it at the top so a link
    // like `/snoop?packet=41` can confirm it landed on the row it asked for.
    data["seq"] = json!(detail.entry.seq);
    Json(json!({"ok": true, "data": data})).into_response()
}

/// The list filters, reused here so `latest` cannot land on a row the caller's
/// own feed would have hidden.
#[derive(Debug, Default, serde::Deserialize)]
pub struct Filters {
    pub slot: Option<String>,
    pub protocol: Option<String>,
    pub kind: Option<String>,
    pub ch: Option<String>,
    pub node: Option<String>,
    pub decoded: Option<bool>,
    pub since: Option<u64>,
}

impl Filters {
    fn matches(&self, e: &server::SnoopEntry) -> bool {
        self.slot.as_deref().is_none_or(|s| e.slot == s)
            && self.protocol.as_deref().is_none_or(|p| e.protocol == p)
            && self.kind.as_deref().is_none_or(|k| e.kind == k)
            && self.ch.as_deref().is_none_or(|c| {
                e.channel
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(c))
                    || e.channel_hash
                        .map(|h| format!("{h:02x}") == c.trim_start_matches("0x"))
                        .unwrap_or(false)
            })
            && self.node.as_deref().is_none_or(|want| {
                let want = want.trim_start_matches('!').to_ascii_lowercase();
                [e.from.as_deref(), e.to.as_deref(), e.name.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|id| id.trim_start_matches('!').to_ascii_lowercase() == want)
                    || e.path
                        .as_deref()
                        .is_some_and(|p| p.to_ascii_lowercase().contains(&want))
            })
            && self.decoded.is_none_or(|d| e.decoded == d)
            && self.since.is_none_or(|s| e.seq > s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use serde_json::Value;
    use tower::ServiceExt;

    /// A run with views to read and no radio, shared with the other endpoint
    /// tests. It arrives holding one snoop row (cursor 1), so a test that pushes
    /// its own row must expect cursor 2.
    fn api() -> Arc<Api> {
        crate::web::tests::api("")
    }

    /// The same run with an **empty** snoop ring, for the 404 that must not
    /// claim a frame aged out of a run that never heard one. Same fixture as
    /// [`api`], one row short — the `bare` builder is the only place the sim
    /// seed is written.
    fn empty() -> Arc<Api> {
        crate::web::tests::bare("")
    }

    async fn read(api: &Arc<Api>, uri: &str) -> (StatusCode, Value) {
        let res = axum::Router::new()
            .route("/api/snoop/packet/{seq}", get(packet))
            .with_state(api.clone())
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).expect("a JSON body, always"),
        )
    }

    /// A Meshtastic row a channel key opened: the `Data` message the engine
    /// stores as the plaintext (`portnum = TEXT_MESSAGE_APP`, payload `"ping"`),
    /// with the ciphertext the ring keeps beside it.
    fn opened() -> server::SnoopEntry {
        let mut e = server::SnoopEntry::new("meshtastic", "longfast", 58);
        e.kind = "text".into();
        e.decoded = true;
        e.channel = Some("dmb".into());
        e.channel_hash = Some(0x78);
        e.from = Some("F00D1A2B".into());
        e.to = Some("FFFFFFFF".into());
        e.portnum = Some(1);
        e.text = Some("ping".into());
        e.hops = Some(5);
        e.hop_start = Some(7);
        e.raw = Some(vec![0xa5; 42]);
        e.decoded_payload = Some(rustmesh_meshtastic::crypto::data_packet(1, b"ping"));
        e
    }

    #[tokio::test]
    async fn a_row_the_ring_holds_answers_the_row_and_what_it_means() {
        let api = api();
        api.shared.push_snoop(opened());
        let (status, v) = read(&api, "/api/snoop/packet/2").await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["ok"], true);
        // The row itself, at the same level, so a client that already has the
        // list row does not have to reach into a second object for the header.
        assert_eq!(v["data"]["seq"], 2);
        assert_eq!(v["data"]["slot"], "longfast");
        assert_eq!(v["data"]["channel"], "dmb");
        // And the interpretation: the port by NAME, and the text.
        assert_eq!(v["data"]["view"]["port"]["name"], "TEXT_MESSAGE_APP");
        assert_eq!(v["data"]["view"]["content"]["text"], "ping");
        assert!(
            v["data"]["view"]["summary"]
                .as_str()
                .unwrap()
                .contains("text message"),
            "{}",
            v["data"]["view"]["summary"]
        );
    }

    #[tokio::test]
    async fn the_bytes_are_still_answered_beside_the_view() {
        // The viewer is the point of this route; the hex is the escape hatch. A
        // route that showed only the interpretation would be a viewer an operator
        // cannot debug a strange frame with, and one that showed only hex is the
        // thing the viewer replaced.
        let api = api();
        api.shared.push_snoop(opened());
        let (_, v) = read(&api, "/api/snoop/packet/2").await;
        assert_eq!(v["data"]["view"]["content"]["text"], "ping");
        assert!(
            v["data"]["raw_hex"]
                .as_str()
                .is_some_and(|h| h.chars().all(|c| c == 'a' || c == '5')),
            "the ciphertext as heard: {}",
            v["data"]["raw_hex"]
        );
        assert!(v["data"]["plain_hex"].is_string(), "the opened bytes");
        assert!(
            v["data"]["view"]["structure"].is_array(),
            "the field tree is still there: {}",
            v["data"]["view"]["structure"]
        );
    }

    #[tokio::test]
    async fn a_frame_no_key_opened_shows_the_hash_it_wanted_and_no_plaintext() {
        let mut e = opened();
        e.kind = "frame".into();
        e.decoded = false;
        e.channel = None;
        e.channel_hash = Some(0x08);
        e.tried_default = true;
        e.portnum = None;
        e.text = None;
        e.decoded_payload = None;
        let api = api();
        api.shared.push_snoop(e);
        let (status, v) = read(&api, "/api/snoop/packet/2").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            v["data"]["plain_hex"].is_null(),
            "a frame that never opened has no plaintext to serve"
        );
        assert!(
            !v["data"]["raw_hex"].is_null(),
            "and it does have the bytes it heard"
        );
        let reason = v["data"]["view"]["reason"].as_str().unwrap();
        assert!(reason.contains("0x08"), "{reason}");
        assert!(reason.contains("default key"), "{reason}");
    }

    #[tokio::test]
    async fn a_cursor_the_ring_no_longer_holds_answers_aged_out() {
        let api = api();
        api.shared.push_snoop(opened());
        let (status, v) = read(&api, "/api/snoop/packet/9999").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
        assert_eq!(v["ok"], false);
        // The one word the contract promises, and the specifics beside it.
        assert_eq!(v["error"], "aged_out");
        assert_eq!(v["code"], "aged_out");
        assert!(
            v["note"]
                .as_str()
                .unwrap()
                .contains("never held that packet"),
            "nothing has aged out in this fixture, and the note must not claim it did: {}",
            v["note"]
        );
        assert_eq!(v["retained"], 2, "the fixture row plus ours");
    }

    #[tokio::test]
    async fn a_run_that_has_heard_nothing_says_so_instead_of_aged_out() {
        // "It aged out" about a daemon that has never heard a frame is a lie about
        // the past, so the note says what is true. The code stays one word.
        let api = empty();
        let (status, v) = read(&api, "/api/snoop/packet/1").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(v["error"], "aged_out");
        assert!(
            v["note"].as_str().unwrap().contains("not heard a packet"),
            "{}",
            v["note"]
        );
    }

    #[tokio::test]
    async fn a_cursor_that_is_not_a_number_is_a_bad_request() {
        let api = api();
        let (status, v) = read(&api, "/api/snoop/packet/not-a-cursor").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(v["ok"], false);
        assert_eq!(v["code"], "bad_seq");
    }

    #[tokio::test]
    async fn latest_answers_the_newest_row_and_a_filter_narrows_it() {
        let api = api();
        api.shared.push_snoop(opened());
        let mut other = opened();
        other.protocol = "meshcore".into();
        other.slot = "meshcore-us".into();
        api.shared.push_snoop(other);

        let (_, v) = read(&api, "/api/snoop/packet/latest").await;
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["seq"], 3, "the newest row");
        assert_eq!(v["data"]["protocol"], "meshcore");

        let (_, v) = read(&api, "/api/snoop/packet/latest?protocol=meshtastic").await;
        assert_eq!(
            v["data"]["seq"], 2,
            "the newest row that feed could have shown"
        );

        let (_, v) = read(&api, "/api/snoop/packet/latest?slot=nothing-heard-this").await;
        assert_eq!(v["error"], "aged_out", "no row matches, so nothing to open");
    }
}
