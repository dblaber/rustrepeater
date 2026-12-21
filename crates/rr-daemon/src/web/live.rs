//! `GET /api/events` — the live stream, as a websocket.
//!
//! One fan-out per run ([`crate::server::Shared::attach_live`]), one subscription
//! per connection. The ordering rule that matters: **subscribe before reading
//! the backlog.** An event that arrives between the two is then sitting in the
//! subscription's queue and gets dropped by cursor below, so a client sees each
//! event exactly once — the alternative order loses events in the gap, and
//! reading the backlog after subscribing duplicates them.
//!
//! A client that falls behind does not silently lose data: the fan-out is bounded,
//! and when it overflows the client is told (`{"kind":"lag", …}`) so it can
//! resync from `/api/packets?since=<cursor>` instead of believing it saw
//! everything.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio::sync::broadcast::{self, error::RecvError};

use super::Api;
use crate::server::LogEvent;

/// `SplitSink` half of an upgraded socket, for [`send`].
type Sink = futures_util::stream::SplitSink<WebSocket, Message>;

/// `?kind=rx-mt,tx` (a filter), `?since=<seq>&n=<backlog>` (catch up from a
/// cursor). With no `since` the client gets live events only.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct EventsQ {
    kind: Option<String>,
    since: Option<u64>,
    n: Option<u64>,
}

/// The kinds a connection asked for. Empty means "everything" — an unfiltered
/// stream is the common case and must not be spelled `kind=`.
fn parse_kinds(raw: Option<&str>) -> BTreeSet<String> {
    raw.iter()
        .flat_map(|k| k.split(','))
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect()
}

fn keeps(kinds: &BTreeSet<String>, kind: &str) -> bool {
    kinds.is_empty() || kinds.contains(kind)
}

pub async fn events(
    State(api): State<Arc<Api>>,
    ws: WebSocketUpgrade,
    Query(q): Query<EventsQ>,
) -> Response {
    let kinds = parse_kinds(q.kind.as_deref());
    let backlog = q.n.unwrap_or(100).min(500) as usize;
    // Subscribed *before* the backlog read below — see the module comment.
    let live = api.shared.subscribe();
    ws.on_upgrade(move |socket| async move {
        pipe(api, socket, live, kinds, q.since, backlog).await;
    })
}

async fn pipe(
    api: Arc<Api>,
    socket: WebSocket,
    live: Option<broadcast::Receiver<LogEvent>>,
    kinds: BTreeSet<String>,
    since: Option<u64>,
    backlog: usize,
) {
    let (mut sink, mut incoming) = socket.split();
    if !send(
        &mut sink,
        json!({
            "kind": "hello",
            "seq": 0,
            "version": crate::buildinfo::VERSION,
            // The build facts travel with the handshake: a client that stays
            // connected across a daemon restart (a config write execs the same
            // binary) reads the new build from the new hello, and two dev
            // builds of one package version are told apart by the commit.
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
            "filter": kinds.iter().collect::<Vec<_>>(),
        }),
    )
    .await
    {
        return;
    }
    let Some(mut live) = live else {
        // No fan-out attached means nothing can ever arrive. Say so and hang up
        // instead of holding a socket that looks healthy and stays silent —
        // silence is the failure mode this project keeps being bitten by.
        send(
            &mut sink,
            json!({"kind": "error", "error": "live stream unavailable"}),
        )
        .await;
        return;
    };

    // Catch up first, then follow. `last` is the cursor both halves share.
    let mut last = since.unwrap_or(0);
    if since.is_some() {
        let (rows, truncated) = api.shared.events_after(last, backlog, None);
        let batch: Vec<Value> = rows
            .iter()
            .filter(|e| keeps(&kinds, &e.kind))
            .map(|e| {
                last = e.seq;
                serde_json::to_value(e).unwrap_or(Value::Null)
            })
            .collect();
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
                    // Already delivered from the backlog: the subscription
                    // started before that read, so it is in the queue too.
                    if ev.seq <= last {
                        continue;
                    }
                    last = ev.seq;
                    if keeps(&kinds, &ev.kind)
                        && !send(&mut sink, serde_json::to_value(&ev).unwrap_or(Value::Null)).await
                    {
                        break;
                    }
                }
                Err(RecvError::Lagged(n)) => {
                    // Never pretend the client saw them. It resyncs by cursor.
                    if !send(&mut sink, json!({"kind": "lag", "skipped": n, "cursor": last})).await {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            msg = incoming.next() => match msg {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                // Pings are answered by axum; a client may also send text, and
                // this API has no use for it. Ignored, not an error.
                Some(Ok(_)) => {}
            }
        }
    }
}

/// One JSON text frame. `false` means the socket is gone, which ends the stream:
/// a client that cannot be written to is no reason to hold a subscription open.
async fn send(sink: &mut Sink, v: Value) -> bool {
    let Ok(text) = serde_json::to_string(&v) else {
        return true;
    };
    sink.send(Message::Text(text.into())).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::tests::api;

    fn ev(seq: u64, kind: &str) -> LogEvent {
        LogEvent {
            seq,
            ts: 0,
            kind: kind.into(),
            line: format!("event {seq}"),
        }
    }

    #[test]
    fn the_kind_filter_is_exact_and_empty_means_everything() {
        let all = parse_kinds(None);
        assert!(keeps(&all, "rx-mt"));
        assert!(keeps(&all, "anything"));

        let some = parse_kinds(Some("rx-mt, tx ,,"));
        assert_eq!(some.len(), 2, "trimmed, empty entries dropped");
        assert!(keeps(&some, "tx"));
        assert!(!keeps(&some, "rx-mc"), "a filter must not match by prefix");
        assert!(!keeps(&some, "rx"));
    }

    #[tokio::test]
    async fn a_subscriber_sees_each_event_once_and_in_order() {
        // The ordering rule, at the level reachable without a socket: subscribe,
        // read the backlog, drain the subscription — no duplicates, no gap.
        let a = api("");
        let mut rx = a
            .shared
            .subscribe()
            .expect("web::start attached the fan-out");
        let (backlog, truncated) = a.shared.events_after(0, 100, None);
        assert!(!truncated);
        let mut seen: Vec<u64> = backlog.iter().map(|e| e.seq).collect();
        a.shared.push("rx-mt", "after subscribe");
        let live = rx.recv().await.expect("delivered");
        let last = seen.last().copied().unwrap_or(0);
        if live.seq > last {
            seen.push(live.seq);
        }
        assert_eq!(seen, vec![1, 2, 3], "each event exactly once, oldest first");
        assert_eq!(live.kind, "rx-mt");
    }

    #[test]
    fn events_serialise_with_their_cursor() {
        let v = serde_json::to_value(ev(7, "tx")).unwrap();
        assert_eq!(v["seq"], 7);
        assert_eq!(v["kind"], "tx");
        assert_eq!(v["line"], "event 7");
    }
}
