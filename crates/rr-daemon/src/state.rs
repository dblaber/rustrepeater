//! State persistence: the seen-cache (dedup ring) and the companion
//! event log tail flush periodically to a JSON file (atomic tmp+rename)
//! and are reloaded at startup. `[state] path` in the config enables it.

use crate::server::LogEvent;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct StateFile {
    #[serde(default)]
    pub seen: Vec<(u32, u32, u64)>,
    #[serde(default)]
    pub log: Vec<LogEvent>,
    /// Neighbour table (MT nodes heard + MC adverts decoded) — the **legacy**
    /// shape: one row per hearing, no names. Still written and still read,
    /// because a file from an older daemon has only this, and a newer daemon
    /// reading it must not lose who it had heard. The merged rows, with the names
    /// and hardware each node announced, are the `nodes` rows of
    /// [`crate::neighbours::Store`], which is `flatten`ed into this file.
    #[serde(default)]
    pub neighbours: Vec<crate::neighbours::Neighbour>,
    /// The same table's merged rows, plus the relay-byte table. `flatten`ed, so
    /// the file has `nodes` and `relays` beside `seen` and `log` rather than a
    /// nested object, and a file written before either existed loads with both
    /// empty — which is what [`crate::neighbours::Store::restore`] merging (not
    /// replacing) is for.
    #[serde(default, flatten)]
    pub store: crate::neighbours::StoreState,
    /// `[mc_advertise]` schedule, present only when advertising is on.
    #[serde(default)]
    pub advert: Option<AdvertState>,
    /// `[nodeinfo]` schedule, present only when announcing is on.
    #[serde(default)]
    pub nodeinfo: Option<NodeInfoState>,
    /// `[position]` schedule, present only when a fixed position is published.
    #[serde(default)]
    pub position: Option<PositionState>,
    /// Per-entity schedules for the **many-identity** shape: one row per armed
    /// identity entity, keyed by its `id`. Legacy files have no `identities`
    /// array and read as empty; the three singleton fields above stay written
    /// and read for the legacy (implicit) entities so an old file loads and a
    /// new one round-trips. A run that declares `[[identities]]` rows writes
    /// both: the per-id rows here, and the legacy fields for any entity whose
    /// `id` equals a kind (the implicit/legacy shape).
    #[serde(default)]
    pub identities: Vec<IdentityState>,
    /// `[survey]` rows, present once a survey run has visited anything. The
    /// survey accumulates across bounded restarts, so the rows ride the same
    /// file the rest of the loop's books ride.
    #[serde(default)]
    pub survey: Option<Vec<crate::server::SurveyRow>>,
    /// The mode the last **mode-changing restart** ran as (`run` / `monitor`).
    /// A container's command names no mode, so a restart recalls this and
    /// resumes the operator's confirmed choice instead of the fresh-box default;
    /// the dashboard's mode switch is what writes it (see `main::remember_mode`).
    /// Absent = nothing confirmed yet = monitor. Only the two standing modes are
    /// ever written or recalled, so a corrupt or hand-edited file cannot boot a
    /// box into `survey` or `tx-test`.
    #[serde(default)]
    pub mode: Option<String>,
}

/// What `[mc_advertise]` has to remember between runs.
///
/// `last_ts` is the point: MeshCore stores the newest advert per node and
/// *rejects* a re-advert whose timestamp is not strictly newer, so a restart
/// that forgot it could emit a frame every peer silently drops. `next_epoch`
/// keeps the interval we already promised the net, and `sent` is the operator's
/// "did it actually go out?" counter across restarts.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct AdvertState {
    pub last_ts: u32,
    pub next_epoch: u64,
    pub sent: u64,
}

/// What `[position]` has to remember between runs.
///
/// The fields are [`NodeInfoState`]'s for the same reason: firmware dedups a
/// position by packet id, so the last one we sent must not be re-used after a
/// restart, and `next_epoch` keeps the interval we already promised the net — a
/// crash-loop must not turn a 6.1 h stationary cadence into a flood.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PositionState {
    pub sent: u64,
    pub last_id: u32,
    pub next_epoch: u64,
    /// Unix second of the last frame that really aired.
    ///
    /// Persisted rather than re-derived: a failed transmit also advances
    /// `next_epoch`, so `next_epoch - interval` would answer the *attempt*
    /// schedule and report a send that never happened. `None` with `sent: 0` is
    /// "never sent"; a state file written before this field existed reads as
    /// `None` beside a nonzero `sent`, which the API shows as unknown rather
    /// than inventing a time.
    #[serde(default)]
    pub last_epoch: Option<u64>,
}

/// What `[nodeinfo]` has to remember between runs.
///
/// The Meshtastic analogue of [`AdvertState`], and the fields differ for a
/// reason: a Meshtastic advert carries no timestamp a peer compares, so what
/// must survive a restart is the **packet id**. Firmware keeps a small cache of
/// recently received packet ids and a repeat reads as a replay — the broadcast
/// is dropped as a dupe and the operator sees an identity that stopped updating.
/// `next_epoch` keeps the interval we already promised the net (a restart must
/// not re-broadcast inside it, which is how a 4 h announcement becomes a 30 s
/// flood after a crash-loop), and `sent` is the operator's counter across
/// restarts.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct NodeInfoState {
    pub sent: u64,
    pub last_id: u32,
    pub next_epoch: u64,
    /// See [`PositionState::last_epoch`] — same field, same reason.
    #[serde(default)]
    pub last_epoch: Option<u64>,
}

/// What one **named identity entity** has to remember between runs — the
/// many-identity analogue of the three singleton state structs above, in one
/// row keyed by the entity's `id`.
///
/// The fields are the union of the three: `last_ts` is the MeshCore advert's
/// strictly-increasing timestamp (peers reject a re-advert that is not newer),
/// `last_id` is the Meshtastic packet id a peer dedups on, and `next_epoch` /
/// `sent` / `last_epoch` are the schedule, the operator's counter and the last
/// real send instant that every kind shares. A `nodeinfo`/`position` row leaves
/// `last_ts` at `0`; an `mc_advertise` row leaves `last_id` at `0`.
///
/// Not `Copy` (it carries the `id`/`kind` strings), unlike the three numeric
/// singleton structs it generalises.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IdentityState {
    /// The entity's `id` (see `Config::IdentityEntity`), so a restart maps each
    /// row back to the entity that wrote it.
    pub id: String,
    /// The entity's kind (`mc_advertise` / `nodeinfo` / `position`).
    pub kind: String,
    /// MeshCore advert timestamp (strictly increasing); `0` for other kinds.
    pub last_ts: u32,
    /// Meshtastic packet id (never reused); `0` for other kinds.
    pub last_id: u32,
    /// Unix second the next broadcast is due.
    pub next_epoch: u64,
    /// Broadcasts this entity has put on air (across restarts: restored).
    pub sent: u64,
    /// Unix second the last frame really aired; `None` before the first.
    #[serde(default)]
    pub last_epoch: Option<u64>,
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Load persisted state; a corrupt/missing file yields an empty state
/// (persistence must never block the radio loop).
pub fn load(path: &str) -> StateFile {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(st) => st,
            Err(e) => {
                eprintln!("state {path}: corrupt ({e}), starting fresh");
                StateFile::default()
            }
        },
        Err(_) => StateFile::default(),
    }
}

/// Atomic flush: write `path.tmp` then rename over the target.
pub fn save(path: &str, st: &StateFile) -> Result<()> {
    let tmp = format!("{path}.tmp");
    let text = serde_json::to_string(st).context("state serialize")?;
    std::fs::write(&tmp, text).with_context(|| format!("state write {tmp}"))?;
    std::fs::rename(&tmp, path).with_context(|| format!("state rename {path}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::LogEvent;

    #[test]
    fn roundtrip_and_corrupt_fallback() {
        let path = format!(
            "{}/rr-state-test-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        let st = StateFile {
            seen: vec![(1, 10, 12345), (2, 20, 12345)],
            log: vec![LogEvent {
                seq: 7,
                ts: 12345,
                kind: "rx-mt".into(),
                line: "  rx from=AABBCCDD len=42".into(),
            }],
            neighbours: vec![crate::neighbours::Neighbour {
                id: "mt:11223344".into(),
                proto: "meshtastic".into(),
                name: None,
                kind: None,
                heard: 3,
                last_seen: 12345,
                rssi: Some(-55),
                snr4: Some(20),
                lat: None,
                lon: None,
                hops: Some(0),
                direct_seen: 12_345,
            }],
            advert: Some(AdvertState {
                last_ts: 1_795_600_000,
                next_epoch: 1_795_607_200,
                sent: 4,
            }),
            nodeinfo: Some(NodeInfoState {
                sent: 2,
                last_id: 0x1234_5678,
                next_epoch: 1_795_603_600,
                last_epoch: Some(1_795_592_800),
            }),
            position: Some(PositionState {
                sent: 3,
                last_id: 0x0a0b_0c0d,
                next_epoch: 1_795_611_960,
                last_epoch: Some(1_795_590_000),
            }),
            survey: None,
            mode: Some("run".into()),
            identities: vec![crate::state::IdentityState {
                id: "bench".into(),
                kind: "nodeinfo".into(),
                last_ts: 0,
                last_id: 0x1234_5678,
                next_epoch: 1_795_603_600,
                sent: 2,
                last_epoch: Some(1_795_592_800),
            }],
            // The merged rows and the relay bytes ride beside the legacy array,
            // `flatten`ed into the same object: a file has `nodes` and `relays`,
            // not a nested `store` nobody asked for.
            store: crate::neighbours::StoreState {
                nodes: vec![crate::neighbours::NodeRow::new(
                    crate::neighbours::Neighbour {
                        id: "mt:11223344".into(),
                        proto: "meshtastic".into(),
                        name: Some("bench".into()),
                        heard: 3,
                        last_seen: 12345,
                        hops: Some(0),
                        direct_seen: 12_345,
                        ..Default::default()
                    },
                    crate::neighbours::NodeExtra {
                        short_name: Some("BN".into()),
                        first_seen: 12_000,
                        name_source: Some("mt-nodeinfo".into()),
                        // A cursor from this process: the file may keep it, and
                        // `Store::restore` is what takes it off again, because the
                        // snoop ring that answers it is not persisted.
                        name_seq: Some(4127),
                        via: vec![0xb4],
                        ..Default::default()
                    },
                )],
                relays: vec![crate::neighbours::Relay {
                    byte: 0xb4,
                    proto: "meshtastic".into(),
                    heard: 7,
                    first_seen: 12_000,
                    last_seen: 12_345,
                    positions: vec![0],
                    rssi: Some(-61),
                    snr4: Some(28),
                }],
            },
        };
        save(&path, &st).unwrap();
        let back = load(&path);
        assert_eq!(back.seen, st.seen);
        assert_eq!(back.log.len(), 1);
        assert_eq!(back.log[0].line, st.log[0].line);
        assert_eq!(back.store, st.store);
        assert_eq!(back.store.nodes[0].extra.short_name.as_deref(), Some("BN"));
        assert_eq!(back.store.relays[0].byte, 0xb4);
        // The cursor survives a restart: a client's `since=` must not be
        // pointed at an event that has been renumbered.
        assert_eq!(back.log[0].seq, 7);
        assert_eq!(back.neighbours.len(), 1);
        assert_eq!(back.neighbours[0].id, "mt:11223344");
        // The advert schedule survives verbatim: `last_ts` is what stops a
        // restart from emitting a timestamp peers reject as a replay.
        let adv = back.advert.expect("advert state round-trips");
        assert_eq!(adv.last_ts, 1_795_600_000);
        assert_eq!(adv.next_epoch, 1_795_607_200);
        assert_eq!(adv.sent, 4);
        // And so does the Meshtastic one. `last_id` is the field that matters
        // most: a reused packet id is dropped as a replay, and `next_epoch` is
        // what stops a crash-loop from re-broadcasting on every restart.
        let ni = back.nodeinfo.expect("nodeinfo state round-trips");
        assert_eq!(ni.sent, 2);
        assert_eq!(ni.last_id, 0x1234_5678);
        assert_eq!(ni.next_epoch, 1_795_603_600);
        // The send stamp survives too: a restart inside an interval reads it
        // back instead of showing the row as "never sent".
        assert_eq!(ni.last_epoch, Some(1_795_592_800));
        let p = back.position.expect("position state round-trips");
        assert_eq!(p.last_epoch, Some(1_795_590_000));
        assert_eq!(p.last_id, 0x0a0b_0c0d);
        // The per-entity rows ride beside the legacy fields: a named identity's
        // schedule survives a restart keyed by its id, so the scheduler can map
        // it back to the entity that wrote it.
        assert_eq!(back.identities.len(), 1);
        let id = &back.identities[0];
        assert_eq!(id.id, "bench");
        assert_eq!(id.kind, "nodeinfo");
        assert_eq!(id.last_id, 0x1234_5678);
        assert_eq!(id.next_epoch, 1_795_603_600);
        assert_eq!(id.sent, 2);
        assert_eq!(id.last_epoch, Some(1_795_592_800));
        // The remembered mode rides the same file: a restart whose command
        // names no mode recalls it and resumes the operator's confirmed choice.
        assert_eq!(back.mode.as_deref(), Some("run"));
        // corrupt file → fresh state, no panic
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&path).seen.is_empty());
        assert!(load(&path).mode.is_none());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn an_older_state_file_has_no_advert_or_nodeinfo_and_still_loads() {
        // Every config written before [mc_advertise] produces a state file
        // without that field, and every file written before [nodeinfo] lacks
        // this one; loading either must not fail or reset the seen cache.
        let path = format!(
            "{}/rr-state-adv-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        std::fs::write(&path, r#"{"seen":[[1,2,3]],"log":[],"neighbours":[]}"#).unwrap();
        let st = load(&path);
        assert_eq!(st.seen.len(), 1);
        assert!(st.advert.is_none());
        assert!(st.nodeinfo.is_none());
        // A file written before [[identities]] existed has no `identities`
        // array; it reads as empty, and the legacy fields stay the source.
        assert!(st.identities.is_empty());
        std::fs::remove_file(&path).ok();
    }

    /// The bench's own `state.json` was written before the neighbour rows grew
    /// `hops`/`direct_seen`. Refusing to read it would not merely lose the
    /// neighbour table: `load` treats an unparseable file as corrupt and starts
    /// the whole state fresh, which resets the dedup seen-cache — the thing that
    /// stops a restart from re-relaying everything it already relayed.
    #[test]
    fn the_merged_region_lives_beside_the_legacy_array_not_inside_it() {
        // Written by a run of this build, read by one of the next: the two regions
        // are siblings (`nodes`, `relays`), so an older daemon that knows only
        // `neighbours` still parses the file instead of falling back to empty.
        let path = format!(
            "{}/rr-state-merged-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        save(
            &path,
            &StateFile {
                seen: vec![],
                log: vec![],
                neighbours: vec![],
                advert: None,
                nodeinfo: None,
                position: None,
                survey: None,
                mode: None,
                identities: vec![],
                store: crate::neighbours::StoreState {
                    nodes: vec![crate::neighbours::NodeRow::new(
                        crate::neighbours::Neighbour {
                            id: "mc:00b40142".into(),
                            proto: "meshcore".into(),
                            name: Some("Corruptedstack Rep".into()),
                            heard: 2,
                            last_seen: 100,
                            ..Default::default()
                        },
                        Default::default(),
                    )],
                    relays: vec![],
                },
            },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(doc.get("nodes").is_some(), "nodes is a top-level key");
        assert!(doc.get("relays").is_some(), "relays is a top-level key");
        assert!(doc.get("store").is_none(), "no nested store object");
        let back = load(&path);
        assert_eq!(back.store.nodes.len(), 1);
        // This file's legacy array was empty, and it stays empty: the engine picks
        // one shape or the other, so nothing here needs the two to agree.
        assert!(back.neighbours.is_empty());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_state_file_with_no_merged_region_yet_still_loads() {
        // The file an older daemon wrote. The engine reads `store.nodes` to decide
        // which shape to restore, so a missing region has to be empty and not an
        // error — and the legacy rows are what puts the nodes back.
        let path = format!(
            "{}/rr-state-legacy-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        std::fs::write(
            &path,
            r#"{"seen":[],"log":[],"neighbours":[{"id":"mt:0000000a","proto":"meshtastic",
                 "proto_ignore":1,"heard":9,"last_seen":77,"rssi":-80,"snr4":12}]}"#,
        )
        .unwrap();
        let back = load(&path);
        assert!(back.store.nodes.is_empty());
        assert!(back.store.relays.is_empty());
        assert_eq!(back.neighbours.len(), 1);
        assert_eq!(back.neighbours[0].heard, 9);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_state_file_whose_neighbours_predate_the_hop_fields_still_loads() {
        let path = format!(
            "{}/rr-state-hops-{}.json",
            std::env::temp_dir().display(),
            std::process::id()
        );
        std::fs::write(
            &path,
            r#"{"seen":[[7,8,9]],"log":[],"neighbours":[{"id":"mt:AABBCCDD","proto":"meshtastic",
              "name":null,"kind":null,"heard":4,"last_seen":123,"rssi":-55,"snr4":20,
              "lat":null,"lon":null}]}"#,
        )
        .unwrap();
        let st = load(&path);
        assert_eq!(st.seen.len(), 1, "the seen cache survived");
        assert_eq!(st.neighbours.len(), 1);
        let n = &st.neighbours[0];
        assert_eq!(n.heard, 4);
        assert_eq!(n.hops, None, "unknown, which is not the same as direct");
        assert_eq!(n.direct_seen, 0, "we have never seen it at zero hops");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn missing_file_starts_fresh() {
        let st = load("/nonexistent/rr-state.json");
        assert!(st.seen.is_empty());
        assert!(st.log.is_empty());
    }
}
