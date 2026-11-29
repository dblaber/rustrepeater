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
    /// Neighbour table (MT nodes heard + MC adverts decoded).
    #[serde(default)]
    pub neighbours: Vec<crate::neighbours::Neighbour>,
    /// `[mc_advertise]` schedule, present only when advertising is on.
    #[serde(default)]
    pub advert: Option<AdvertState>,
    /// `[nodeinfo]` schedule, present only when announcing is on.
    #[serde(default)]
    pub nodeinfo: Option<NodeInfoState>,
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
            }),
        };
        save(&path, &st).unwrap();
        let back = load(&path);
        assert_eq!(back.seen, st.seen);
        assert_eq!(back.log.len(), 1);
        assert_eq!(back.log[0].line, st.log[0].line);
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
        // corrupt file → fresh state, no panic
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&path).seen.is_empty());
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
        std::fs::remove_file(&path).ok();
    }

    /// The bench's own `state.json` was written before the neighbour rows grew
    /// `hops`/`direct_seen`. Refusing to read it would not merely lose the
    /// neighbour table: `load` treats an unparseable file as corrupt and starts
    /// the whole state fresh, which resets the dedup seen-cache — the thing that
    /// stops a restart from re-relaying everything it already relayed.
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
