//! `GET /api/spectrum`, its start/stop commands, and the live sweep stream.
//!
//! The handlers never touch the radio. The engine owns it and publishes
//! completed sweeps plus clearly marked in-progress snapshots; a client asks
//! for a mode switch through the same parked restart mechanism as survey mode.

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::broadcast::error::RecvError;

use super::Api;
use crate::server;

#[derive(Debug, Default, Deserialize)]
pub struct SpectrumQ {
    since: Option<u64>,
    n: Option<u64>,
}

/// Current plan and a cursor page of completed sweeps. With no `since`, the
/// newest page is returned; with `since`, rows are oldest first.
pub async fn spectrum(State(api): State<Arc<Api>>, Query(q): Query<SpectrumQ>) -> Response {
    let (rows, cursor, truncated) = api
        .shared
        .spectrum_rows(q.since, q.n.unwrap_or(64) as usize);
    let mut view = api.shared.spectrum_view();
    view.sweeps = rows;
    view.cursor = cursor;
    view.truncated = truncated;
    Json(json!({"ok": true, "data": view})).into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    /// Optional one-run analyzer method override. The saved config is never
    /// changed; an empty body starts the method already in `[spectrum]`.
    method: Option<String>,
}

fn command_response(v: Value) -> Response {
    let ok = v.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = if ok {
        StatusCode::OK
    } else {
        match v.get("code").and_then(Value::as_str) {
            Some("analyzing" | "scanning" | "fabric" | "not_analyzing") => StatusCode::CONFLICT,
            _ => StatusCode::BAD_REQUEST,
        }
    };
    (status, Json(v)).into_response()
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"ok": false, "error": message.into()})),
    )
        .into_response()
}

/// Start the dedicated analyzer. Configuration is read from `[spectrum]` by
/// the fresh process; an empty JSON object is accepted for scripted clients.
/// `{"method":"rssi"}`, `{"method":"cad"}`, `{"method":"both"}`, or
/// `{"method":"spectral-scan"}` asks for a one-run method override, without
/// editing the operator's configuration file.
pub async fn start(State(api): State<Arc<Api>>, body: axum::body::Bytes) -> Response {
    let request = if body.is_empty() {
        Start::default()
    } else {
        match serde_json::from_slice::<Start>(&body) {
            Ok(request) => request,
            Err(e) => {
                return bad_request(format!(
                    "invalid spectrum start request: {e}; expected an empty object or method=rssi|cad|both|spectral-scan"
                ));
            }
        }
    };
    if let Some(method) = request.method.as_deref() {
        if !matches!(method, "rssi" | "cad" | "both" | "spectral-scan") {
            return bad_request(format!(
                "invalid spectrum method {method:?}; expected rssi, cad, both or spectral-scan"
            ));
        }
        if method == "spectral-scan" {
            return command_response(server::dispatch(
                &api.shared,
                json!({"cmd": "spectrum", "action": "experimental"}),
            ));
        }
        return command_response(server::dispatch(
            &api.shared,
            json!({"cmd": "spectrum", "action": "method", "method": method}),
        ));
    }
    command_response(server::dispatch(
        &api.shared,
        json!({"cmd": "spectrum", "action": "start"}),
    ))
}

pub async fn stop(State(api): State<Arc<Api>>, _body: axum::body::Bytes) -> Response {
    command_response(server::dispatch(
        &api.shared,
        json!({"cmd": "spectrum", "action": "stop"}),
    ))
}

type Sink = futures_util::stream::SplitSink<WebSocket, Message>;

/// Live completed sweeps and partial snapshots. Subscription happens before
/// the backlog read, so a sweep arriving in between is deduplicated by cursor
/// rather than lost or shown twice. Partial snapshots use a separate message
/// and never advance the completed-sweep cursor. With no `since`, the retained
/// ring is drained from cursor zero; with a cursor, full pages are drained
/// before live delivery.
pub async fn stream(
    State(api): State<Arc<Api>>,
    ws: WebSocketUpgrade,
    Query(q): Query<SpectrumQ>,
) -> Response {
    let live = api.shared.subscribe_spectrum();
    ws.on_upgrade(move |socket| async move {
        pipe(api, socket, live, q).await;
    })
}

async fn pipe(
    api: Arc<Api>,
    socket: WebSocket,
    live: Option<tokio::sync::broadcast::Receiver<crate::spectrum::SpectrumSweep>>,
    q: SpectrumQ,
) {
    let (mut sink, mut incoming) = socket.split();
    let view = api.shared.spectrum_view();
    let page_cap = if view.plan.method == "spectral-scan" {
        crate::spectrum::EXPERIMENTAL_SPECTRUM_CAP
    } else {
        crate::spectrum::SPECTRUM_CAP
    };
    if !send(
        &mut sink,
        json!({
            "kind": "hello",
            "stream": "spectrum",
            "instance": view.instance,
            "seq": view.cursor,
            "version": crate::buildinfo::VERSION,
            "commit": crate::buildinfo::commit(),
            "commit_full": crate::buildinfo::commit_full(),
            "tag": crate::buildinfo::tag(),
            "built_epoch": crate::buildinfo::built_epoch(),
            "libs": crate::buildinfo::libs_view(),
            "radio": api.shared.radio,
            "mode": api.shared.mode_name(),
            "capacity": view.capacity,
            "retained": view.retained,
            "plan": view.plan,
            "current": view.current.clone(),
        }),
    )
    .await
    {
        return;
    }
    let Some(mut live) = live else {
        send(
            &mut sink,
            json!({"kind": "error", "error": "Spectrum stream unavailable"}),
        )
        .await;
        return;
    };

    let backlog = (q.n.unwrap_or(64).min(page_cap as u64) as usize).max(1);
    // Cursor zero is also the no-`since` case: drain everything retained,
    // including a sweep published between subscribing and this read. A
    // newest-page-only snapshot can omit that sweep when the ring is full.
    // Full pages advance only to their last returned row.
    let mut last = q.since.unwrap_or(0);
    loop {
        let previous = last;
        let (rows, cursor, truncated) = api.shared.spectrum_rows(Some(last), backlog);
        last = cursor;
        if truncated && !send(&mut sink, json!({"kind": "truncated", "before": last})).await {
            return;
        }
        if !rows.is_empty() {
            let batch: Vec<Value> = rows
                .iter()
                .map(|s| serde_json::to_value(s).unwrap_or(Value::Null))
                .collect();
            if !send(&mut sink, json!({"kind": "backlog", "events": batch})).await {
                return;
            }
        }
        if rows.len() < backlog || last == previous {
            break;
        }
    }

    loop {
        tokio::select! {
            ev = live.recv() => match ev {
                Ok(ev) => {
                    if ev.partial {
                        // Partial snapshots have seq = 0 and never enter the
                        // completed-sweep cursor domain. The client renders
                        // them as progress, not as another retained sweep.
                        if !send(&mut sink, json!({"kind": "partial", "event": ev})).await {
                            break;
                        }
                        continue;
                    }
                    if ev.seq <= last {
                        continue;
                    }
                    last = ev.seq;
                    if !send(&mut sink, serde_json::to_value(&ev).unwrap_or(Value::Null)).await {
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

async fn send(sink: &mut Sink, v: Value) -> bool {
    let Ok(text) = serde_json::to_string(&v) else {
        return true;
    };
    sink.send(Message::Text(text.into())).await.is_ok()
}

#[cfg(test)]
mod tests {
    use crate::web::tests::api;

    #[test]
    fn spectrum_history_is_bounded_and_cursor_ordered() {
        let a = api("");
        for i in 0..3 {
            a.shared.push_spectrum(crate::spectrum::SpectrumSweep {
                seq: 0,
                sweep_id: i,
                ts_ms: 0,
                method: "rssi".into(),
                freq_start_hz: 902_000_000,
                freq_end_hz: 902_000_000,
                step_hz: 250_000,
                bw_khz: 250,
                sf: 7,
                sync_word: 0x1424,
                bins: vec![],
                power_bins: None,
                center_freq_hz: None,
                note: None,
                partial: false,
                expected_bins: 0,
            });
        }
        let (rows, cursor, truncated) = a.shared.spectrum_rows(Some(1), 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].seq, 2);
        assert_eq!(rows[1].seq, 3);
        assert_eq!(cursor, 3);
        assert!(!truncated);
        assert!(!a.shared.spectrum_view().active);
        assert!(a.shared.spectrum_view().instance > 0);
    }

    #[test]
    fn cursor_pages_do_not_skip_unread_sweeps() {
        let a = api("");
        for i in 0..5 {
            a.shared.push_spectrum(crate::spectrum::SpectrumSweep {
                seq: 0,
                sweep_id: i,
                ts_ms: 0,
                method: "rssi".into(),
                freq_start_hz: 902_000_000,
                freq_end_hz: 902_000_000,
                step_hz: 250_000,
                bw_khz: 250,
                sf: 7,
                sync_word: 0x1424,
                bins: vec![],
                power_bins: None,
                center_freq_hz: None,
                note: None,
                partial: false,
                expected_bins: 0,
            });
        }
        let (first, cursor, truncated) = a.shared.spectrum_rows(Some(0), 2);
        assert!(!truncated);
        assert_eq!(first.iter().map(|s| s.seq).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(cursor, 2);
        let (second, cursor, _) = a.shared.spectrum_rows(Some(cursor), 2);
        assert_eq!(second.iter().map(|s| s.seq).collect::<Vec<_>>(), [3, 4]);
        assert_eq!(cursor, 4);
        let (third, cursor, _) = a.shared.spectrum_rows(Some(cursor), 2);
        assert_eq!(third.iter().map(|s| s.seq).collect::<Vec<_>>(), [5]);
        assert_eq!(cursor, 5);
        let (initial, cursor, _) = a.shared.spectrum_rows(None, 2);
        assert_eq!(initial.iter().map(|s| s.seq).collect::<Vec<_>>(), [4, 5]);
        assert_eq!(cursor, 5);
    }

    #[test]
    fn partial_snapshots_do_not_enter_history_or_advance_its_cursor() {
        let a = api("");
        let make = |partial| crate::spectrum::SpectrumSweep {
            seq: 99,
            sweep_id: 7,
            ts_ms: 0,
            method: "rssi".into(),
            freq_start_hz: 902_000_000,
            freq_end_hz: 902_250_000,
            step_hz: 250_000,
            bw_khz: 250,
            sf: 7,
            sync_word: 0x1424,
            bins: vec![],
            power_bins: None,
            center_freq_hz: None,
            note: None,
            partial,
            expected_bins: 2,
        };

        let mut live = a.shared.subscribe_spectrum().expect("spectrum fan-out");
        a.shared.push_spectrum_partial(make(true));
        let event = live.try_recv().expect("partial fan-out");
        assert!(event.partial);
        assert_eq!(event.seq, 0);
        let view = a.shared.spectrum_view();
        assert!(view.current.is_some_and(|s| s.partial));
        assert!(view.sweeps.is_empty());
        assert_eq!(view.cursor, 0);

        a.shared.push_spectrum(make(false));
        let view = a.shared.spectrum_view();
        assert!(view.current.is_none());
        assert_eq!(view.sweeps.len(), 1);
        assert_eq!(view.cursor, 1);
    }

    #[test]
    fn experimental_history_retains_multiple_center_cycles() {
        let a = api("");
        a.shared.spectrum_start(crate::config::SpectrumConf {
            method: "spectral-scan".into(),
            ..Default::default()
        });
        for i in 0u32..300 {
            a.shared.push_spectrum(crate::spectrum::SpectrumSweep {
                seq: 0,
                sweep_id: 1,
                ts_ms: u64::from(i),
                method: "spectral-scan".into(),
                freq_start_hz: 902_000_000,
                freq_end_hz: 902_000_000,
                step_hz: 250_000,
                bw_khz: 250,
                sf: 7,
                sync_word: 0x1424,
                bins: vec![],
                power_bins: Some(vec![0; 33]),
                center_freq_hz: Some(902_000_000 + (i % 105) * 250_000),
                note: None,
                partial: false,
                expected_bins: 0,
            });
        }
        let view = a.shared.spectrum_view();
        assert_eq!(view.capacity, crate::spectrum::EXPERIMENTAL_SPECTRUM_CAP);
        assert_eq!(view.sweeps.len(), 300);
        assert_eq!(view.retained, 300);
        let (rows, _, _) = a.shared.spectrum_rows(None, 4096);
        assert_eq!(rows.len(), 300);
    }
}
