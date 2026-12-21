//! `GET /api/snoop` and `GET /api/snoop/events` — every frame the receiver
//! heard, in the structured form the dashboard draws.
//!
//! Two things make this a separate surface from `/api/packets` rather than a
//! filter on it. First, retention: the event ring is 200 prose lines, which is
//! right for "what just happened" and useless for "show me every message of the
//! afternoon", so the snoop ring is its own, larger ring with its own cursor.
//! Second, content: a snoop row is *fields*, not a formatted line, because the
//! page has to sort by source, group by channel and show the plaintext only
//! where a channel actually opened the frame.
//!
//! The rule the rest of the API obeys still applies here: this handler only
//! reads [`crate::server::Shared`]. The scan loop owns the radio, and a page that wants a
//! frame heard differently changes the config and restarts.
//!
//! Plaintext appears only for frames an armed channel decrypted. There is no
//! option that would decrypt more, because there is no key in this process that
//! the operator did not put there.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use super::Api;
use crate::server::{SnoopEntry, SnoopFilter, SNOOP_CAP};
use std::sync::Arc;

/// A row is kept when every filter it is measured against agrees. An absent
/// filter keeps everything — an unfiltered read is the common case and must not
/// be spelled `protocol=&kind=&decoded=`.
fn keeps(f: &SnoopFilter, e: &SnoopEntry) -> bool {
    f.protocol.as_deref().is_none_or(|p| e.protocol == p)
        && f.kind.as_deref().is_none_or(|k| e.kind == k)
        && f.packet
            .as_deref()
            .is_none_or(|p| e.packet.as_deref() == Some(p))
        && (!f.decoded_only || e.decoded)
}

impl SnoopFilter {
    fn from_query(q: SnoopQ) -> Self {
        // The config spells protocols `meshtastic`/`meshcore`; the CLI and the
        // slot table spell them `mt`/`mc`, and both are typed by hand into a
        // query string often enough that accepting either is cheaper than
        // documenting one as an error.
        let protocol = q.protocol.as_deref().map(|p| {
            match p {
                "mt" => "meshtastic",
                "mc" => "meshcore",
                other => other,
            }
            .to_string()
        });
        Self {
            since: q.since,
            // Capped by the ring, not by a smaller page limit: the dashboard's
            // "all" retention is exactly "everything the daemon kept", and the
            // response says how many that was.
            n: q.n.unwrap_or(200).clamp(1, SNOOP_CAP as u64) as usize,
            protocol,
            decoded_only: q
                .decoded
                .is_some_and(|d| matches!(d.as_str(), "1" | "true" | "yes")),
            kind: q.kind,
            // Trimmed but never case-folded: firmware's labels are enum names,
            // and two labels that differ only in case are not the same packet.
            packet: q
                .packet
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
        }
    }
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct SnoopQ {
    since: Option<u64>,
    n: Option<u64>,
    protocol: Option<String>,
    /// `"1"`, `"true"`, `"yes"` — only frames a channel decrypted.
    decoded: Option<String>,
    /// `text` | `position` | `nodeinfo` | `routing` | `traceroute` | `waypoint`
    /// | `telemetry` | `admin` | `advert` | `frame` | `packet`.
    kind: Option<String>,
    /// Firmware's exact packet/frame label, matched after trimming.
    packet: Option<String>,
}

/// `GET /api/snoop?since=&n=&protocol=&decoded=&kind=&packet=` — newest `n` by
/// default,
/// or everything after a cursor (oldest first) when `since` is given.
///
/// `truncated` is true only in the cursor form, when the ring has already
/// evicted the row after the caller's cursor — the same "never let a client
/// believe it saw everything" rule the event stream follows.
pub async fn snoop(State(api): State<Arc<Api>>, Query(q): Query<SnoopQ>) -> Response {
    let f = SnoopFilter::from_query(q);
    let (rows, cursor, truncated) = api.shared.snoop_rows(&f);
    Json(json!({
        "ok": true,
        "data": {
            "events": rows,
            "cursor": cursor,
            "count": rows.len(),
            "truncated": truncated,
            "retained": api.shared.snoop_retained(),
            "capacity": SNOOP_CAP,
            "heard": api.shared.snoop_count(),
        }
    }))
    .into_response()
}

/// `GET /api/snoop/events` — the snoop ring as a websocket.
///
/// Same contract as `/api/events`, because the ordering problem is identical:
/// subscribe *before* reading the backlog, follow by cursor, and say `lag` when
/// a slow client's queue overflowed rather than letting it render a gap as a
/// quiet afternoon.
pub async fn stream(
    State(api): State<Arc<Api>>,
    ws: WebSocketUpgrade,
    Query(q): Query<SnoopQ>,
) -> Response {
    let filter = SnoopFilter::from_query(q.clone());
    let live = api.shared.subscribe_snoop();
    ws.on_upgrade(move |socket| async move {
        pipe(api, socket, live, filter).await;
    })
}

/// `SplitSink` half of an upgraded socket, for [`send`].
type Sink = futures_util::stream::SplitSink<WebSocket, Message>;

async fn pipe(
    api: Arc<Api>,
    socket: WebSocket,
    live: Option<tokio::sync::broadcast::Receiver<SnoopEntry>>,
    filter: SnoopFilter,
) {
    let (mut sink, mut incoming) = socket.split();
    if !send(
        &mut sink,
        json!({
            "kind": "hello",
            "stream": "snoop",
            "seq": 0,
            "version": crate::buildinfo::VERSION,
            // The same build facts the events hello and `/api/status` carry.
            "commit": crate::buildinfo::commit(),
            "commit_full": crate::buildinfo::commit_full(),
            "tag": crate::buildinfo::tag(),
            "built_epoch": crate::buildinfo::built_epoch(),
            "libs": crate::buildinfo::libs_view(),
            "radio": api.shared.radio,
            "mode": if api.shared.is_survey() {
                "survey"
            } else if api.shared.is_monitor() {
                "monitor"
            } else {
                "run"
            },
            "capacity": SNOOP_CAP,
            "retained": api.shared.snoop_retained(),
            // Rows this run has ever recorded, ring evictions included: a client
            // that opens onto `retained < heard` must be able to tell a young
            // daemon from an overflowing one without asking REST first.
            "heard": api.shared.snoop_count(),
            "filter": {
                "protocol": filter.protocol,
                "kind": filter.kind,
                "packet": filter.packet.clone(),
                "decoded": filter.decoded_only,
            },
        }),
    )
    .await
    {
        return;
    }
    let Some(mut live) = live else {
        // No fan-out means nothing can arrive; say so instead of holding a
        // socket that looks healthy and stays silent.
        send(
            &mut sink,
            json!({"kind": "error", "error": "Packet stream unavailable"}),
        )
        .await;
        return;
    };

    // Catch up first, then follow. The subscription was made before this read,
    // so anything that lands during it is in the queue and is dropped below by
    // cursor rather than shown twice.
    let mut last = filter.since.unwrap_or(0);
    if filter.since.is_some() {
        let (rows, cursor, truncated) = api.shared.snoop_rows(&filter);
        let batch: Vec<Value> = rows
            .iter()
            .map(|e| serde_json::to_value(e).unwrap_or(Value::Null))
            .collect();
        last = cursor;
        if truncated && !send(&mut sink, json!({"kind": "truncated", "before": last})).await {
            return;
        }
        if !batch.is_empty() && !send(&mut sink, json!({"kind": "backlog", "events": batch})).await
        {
            return;
        }
    }

    loop {
        tokio::select! {
            ev = live.recv() => match ev {
                Ok(ev) => {
                    if ev.seq <= last {
                        continue;
                    }
                    last = ev.seq;
                    if keeps(&filter, &ev)
                        && !send(&mut sink, serde_json::to_value(&ev).unwrap_or(Value::Null)).await
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    if !send(&mut sink, json!({"kind": "lag", "skipped": n, "cursor": last})).await {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            msg = incoming.next() => match msg {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(_)) => {}
            }
        }
    }
}

/// One JSON text frame. `false` means the socket is gone.
async fn send(sink: &mut Sink, v: Value) -> bool {
    let Ok(text) = serde_json::to_string(&v) else {
        return true;
    };
    sink.send(Message::Text(text.into())).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Shared;

    fn entry(seq: u64, protocol: &str, kind: &str, decoded: bool) -> SnoopEntry {
        let mut e = SnoopEntry::new(protocol, "slot", 40);
        e.kind = kind.into();
        e.decoded = decoded;
        e.text = decoded.then(|| format!("hello {seq}"));
        e
    }

    fn shared_with(n: usize) -> Shared {
        let s = Shared::default();
        for i in 0..n {
            let decoded = i % 2 == 0;
            let proto = if i % 3 == 0 { "meshcore" } else { "meshtastic" };
            s.push_snoop(entry(
                0,
                proto,
                if decoded { "text" } else { "frame" },
                decoded,
            ));
        }
        s
    }

    #[tokio::test]
    async fn the_ring_is_newest_first_and_the_cursor_is_oldest_first() {
        let s = shared_with(5);
        let f = SnoopFilter {
            n: 3,
            ..Default::default()
        };
        let (rows, cursor, truncated) = s.snoop_rows(&f);
        assert_eq!(rows.len(), 3, "page size respected");
        assert_eq!(
            rows.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![3, 4, 5],
            "newest n, still oldest first so a list can append"
        );
        assert_eq!(cursor, 5);
        assert!(!truncated);

        let f = SnoopFilter {
            since: Some(2),
            n: 10,
            ..Default::default()
        };
        let (rows, cursor, _) = s.snoop_rows(&f);
        assert_eq!(
            rows.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert_eq!(cursor, 5, "the client's next cursor");
    }

    #[tokio::test]
    async fn filters_apply_to_both_forms_of_the_read() {
        let s = shared_with(9);
        let f = SnoopFilter {
            n: 100,
            protocol: Some("meshcore".into()),
            ..Default::default()
        };
        let (rows, _, _) = s.snoop_rows(&f);
        assert!(rows.iter().all(|e| e.protocol == "meshcore"));
        assert_eq!(rows.len(), 3, "every third row");

        let f = SnoopFilter {
            n: 100,
            decoded_only: true,
            ..Default::default()
        };
        let (rows, _, _) = s.snoop_rows(&f);
        assert_eq!(rows.len(), 5, "every other row decrypted");
        assert!(rows.iter().all(|e| e.text.is_some()));

        let f = SnoopFilter {
            n: 100,
            kind: Some("advert".into()),
            ..Default::default()
        };
        assert!(s.snoop_rows(&f).0.is_empty(), "no adverts in this fixture");
    }

    #[tokio::test]
    async fn a_cursor_read_reports_what_the_ring_evicted() {
        let s = shared_with(SNOOP_CAP + 100);
        assert_eq!(s.snoop_retained(), SNOOP_CAP, "the ring is bounded");
        assert_eq!(s.snoop_count(), (SNOOP_CAP + 100) as u64, "and it says so");
        // A full page, read oldest first: the first row is the oldest survivor.
        let all = s.snoop_rows(&SnoopFilter {
            n: SNOOP_CAP,
            ..Default::default()
        });
        let oldest = all.0[0].seq;
        assert_eq!(oldest, 101, "the first 100 were evicted");
        // A cursor from before the eviction must be answered with `truncated`,
        // never with a page that quietly starts at the oldest surviving row.
        let f = SnoopFilter {
            since: Some(oldest - 20),
            n: SNOOP_CAP,
            ..Default::default()
        };
        let (rows, cursor, truncated) = s.snoop_rows(&f);
        assert!(
            truncated,
            "the rows between the cursor and the ring were lost"
        );
        assert_eq!(rows[0].seq, oldest, "the page starts at what survives");
        assert_eq!(cursor, all.1);
        assert_eq!(
            rows.len(),
            SNOOP_CAP,
            "a page may be as large as the ring, not smaller"
        );
        // A cursor at the newest row is not a loss, it is being current.
        let (_, _, t) = s.snoop_rows(&SnoopFilter {
            since: Some(all.1),
            ..Default::default()
        });
        assert!(!t);
    }

    #[test]
    fn the_protocol_aliases_are_the_two_spellings_we_use_everywhere() {
        let q = SnoopQ {
            protocol: Some("mt".into()),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).protocol.as_deref(),
            Some("meshtastic")
        );
        let q = SnoopQ {
            protocol: Some("mc".into()),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).protocol.as_deref(),
            Some("meshcore")
        );
        let q = SnoopQ {
            protocol: Some("meshcore".into()),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).protocol.as_deref(),
            Some("meshcore"),
            "the long form is already the stored value"
        );
    }

    #[test]
    fn the_page_size_is_bounded_by_the_ring_not_by_a_smaller_limit() {
        let q = SnoopQ {
            n: Some(100_000),
            ..Default::default()
        };
        assert_eq!(SnoopFilter::from_query(q).n, SNOOP_CAP);
        let q = SnoopQ {
            n: Some(0),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).n,
            1,
            "a zero page would silently answer nothing"
        );
    }

    #[test]
    fn decoded_is_a_flag_not_a_string_comparison() {
        for yes in ["1", "true", "yes"] {
            let q = SnoopQ {
                decoded: Some(yes.into()),
                ..Default::default()
            };
            assert!(SnoopFilter::from_query(q).decoded_only, "{yes}");
        }
        for no in ["0", "false", "", "maybe"] {
            let q = SnoopQ {
                decoded: Some(no.into()),
                ..Default::default()
            };
            assert!(!SnoopFilter::from_query(q).decoded_only, "{no}");
        }
    }

    #[test]
    fn the_packet_filter_is_exact_after_trimming() {
        let q = SnoopQ {
            packet: Some("  TEXT_MESSAGE_APP \n".into()),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).packet.as_deref(),
            Some("TEXT_MESSAGE_APP")
        );
        let q = SnoopQ {
            packet: Some("   ".into()),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).packet,
            None,
            "an empty packet query is no filter at all"
        );
        let q = SnoopQ {
            packet: Some("text_message_app".into()),
            ..Default::default()
        };
        assert_eq!(
            SnoopFilter::from_query(q).packet.as_deref(),
            Some("text_message_app"),
            "matching is exact; the case is not folded"
        );
    }

    #[test]
    fn packet_filter_keeps_only_rows_with_that_label() {
        let s = Shared::default();
        let mut pos = SnoopEntry::new("meshtastic", "slot", 40);
        pos.packet = Some("POSITION_APP".into());
        pos.kind = "position".into();
        let mut tel = SnoopEntry::new("meshtastic", "slot", 40);
        tel.packet = Some("TELEMETRY_APP".into());
        tel.kind = "telemetry".into();
        let frame = SnoopEntry::new("meshtastic", "slot", 40);
        s.push_snoop(pos);
        s.push_snoop(tel);
        s.push_snoop(frame);

        let f = SnoopFilter {
            n: 10,
            packet: Some("POSITION_APP".into()),
            ..Default::default()
        };
        let rows = s.snoop_rows(&f).0;
        assert_eq!(rows.len(), 1, "the absent label is not a wildcard");
        assert_eq!(rows[0].packet.as_deref(), Some("POSITION_APP"));
        assert!(
            keeps(&f, &rows[0]),
            "the live stream applies the same filter"
        );
        assert!(
            !keeps(
                &SnoopFilter {
                    packet: Some("TELEMETRY_APP".into()),
                    ..Default::default()
                },
                &rows[0]
            ),
            "a position row is not a telemetry row"
        );
    }
}
