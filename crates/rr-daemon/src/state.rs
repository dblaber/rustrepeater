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
            }],
        };
        save(&path, &st).unwrap();
        let back = load(&path);
        assert_eq!(back.seen, st.seen);
        assert_eq!(back.log.len(), 1);
        assert_eq!(back.log[0].line, st.log[0].line);
        assert_eq!(back.neighbours.len(), 1);
        assert_eq!(back.neighbours[0].id, "mt:11223344");
        // corrupt file → fresh state, no panic
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&path).seen.is_empty());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn missing_file_starts_fresh() {
        let st = load("/nonexistent/rr-state.json");
        assert!(st.seen.is_empty());
        assert!(st.log.is_empty());
    }
}
