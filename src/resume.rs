//! Remember playback position per disc (keyed by disc ID) so a re-inserted
//! disc can pick up where it left off. Stored beside the metadata cache in
//! ~/.cache/spndl/resume.json.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::player::SRC_RATE;

/// Don't rewrite the file for position drift smaller than this (5 s).
const WRITE_GRANULARITY_FRAMES: u64 = 5 * SRC_RATE as u64;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub track_index: usize,
    pub frames: u64,
    pub updated: u64,
}

pub struct ResumeStore {
    map: HashMap<String, Entry>,
    path: Option<PathBuf>,
}

impl ResumeStore {
    pub fn load() -> Self {
        let path = dirs::cache_dir().map(|d| d.join("spndl").join("resume.json"));
        let map = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self { map, path }
    }

    pub fn get(&self, disc_id: &str) -> Option<(usize, u64)> {
        self.map.get(disc_id).map(|e| (e.track_index, e.frames))
    }

    /// Record the position; persists only when it moved meaningfully (or
    /// `force`, e.g. on quit/eject).
    pub fn set(&mut self, disc_id: &str, track_index: usize, frames: u64, force: bool) {
        let significant = match self.map.get(disc_id) {
            Some(e) => {
                e.track_index != track_index
                    || e.frames.abs_diff(frames) >= WRITE_GRANULARITY_FRAMES
            }
            None => true,
        };
        if !significant && !force {
            return;
        }
        let updated = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.map.insert(
            disc_id.to_string(),
            Entry {
                track_index,
                frames,
                updated,
            },
        );
        self.persist();
    }

    /// Forget a disc (e.g. it played through to the end).
    pub fn remove(&mut self, disc_id: &str) {
        if self.map.remove(disc_id).is_some() {
            self.persist();
        }
    }

    fn persist(&self) {
        let Some(p) = &self.path else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(&self.map) {
            let _ = std::fs::write(p, json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn granularity_gate() {
        // No file path -> pure in-memory behaviour.
        let mut s = ResumeStore {
            map: HashMap::new(),
            path: None,
        };
        s.set("d", 2, 100_000, false);
        assert_eq!(s.get("d"), Some((2, 100_000)));
        // Tiny drift, not forced: entry unchanged.
        s.set("d", 2, 100_000 + 44_100, false);
        assert_eq!(s.get("d"), Some((2, 100_000)));
        // Forced write takes the new position.
        s.set("d", 2, 100_000 + 44_100, true);
        assert_eq!(s.get("d"), Some((2, 144_100)));
        // Track change is always significant.
        s.set("d", 3, 0, false);
        assert_eq!(s.get("d"), Some((3, 0)));
        s.remove("d");
        assert_eq!(s.get("d"), None);
    }
}
