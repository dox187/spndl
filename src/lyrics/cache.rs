//! On-disk lyrics cache (L3): `lyrics/<disc_id>/<NN>.json` under the cache
//! root (see `crate::cache`). Every function takes the cache root so tests use
//! a temp dir. Failures to read or write are silent: the cache is an
//! optimisation, never a reason to break playback.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{LyricsQuery, RawLyrics};
use crate::cache::lyrics_path_in;

/// Negative entries expire after this many seconds (7 days).
pub const NEGATIVE_TTL_SECS: u64 = 7 * 24 * 3600;

/// Bumped when the file layout changes incompatibly; other versions are ignored.
const FORMAT_VERSION: u32 = 1;

/// A usable cache entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cached {
    /// Raw text found earlier, plus the track's own offset.
    Hit { raw: RawLyrics, offset_ms: i32 },
    /// Earlier lookup found nothing and is still younger than the TTL.
    NotFound,
    /// Earlier lookup said instrumental.
    Instrumental,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Hit,
    NotFound,
    Instrumental,
}

/// The JSON file.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    v: u32,
    kind: Kind,
    /// The query the entry was made for; a different one invalidates it.
    artist: String,
    title: String,
    /// Unix seconds when stored (drives the negative TTL).
    #[serde(default)]
    stored_at: u64,
    #[serde(default)]
    offset_ms: i32,
    #[serde(default)]
    synced: Option<String>,
    #[serde(default)]
    plain: Option<String>,
    #[serde(default)]
    source_id: Option<i64>,
    #[serde(default)]
    timing_untrusted: bool,
}

impl Entry {
    fn new(kind: Kind, query: &LyricsQuery, now_unix: u64) -> Self {
        Entry {
            v: FORMAT_VERSION,
            kind,
            artist: query.artist.clone(),
            title: query.title.clone(),
            stored_at: now_unix,
            offset_ms: 0,
            synced: None,
            plain: None,
            source_id: None,
            timing_untrusted: false,
        }
    }

    fn matches(&self, query: &LyricsQuery) -> bool {
        self.artist == query.artist && self.title == query.title
    }
}

fn read_entry(root: &Path, disc_id: &str, track_no: u32) -> Option<Entry> {
    let bytes = fs::read(lyrics_path_in(root, disc_id, track_no)).ok()?;
    let e: Entry = serde_json::from_slice(&bytes).ok()?;
    (e.v == FORMAT_VERSION).then_some(e)
}

/// Write via a temp file in the same directory and rename, so a crash never
/// leaves a half-written entry. Errors are ignored.
fn write_entry(root: &Path, disc_id: &str, track_no: u32, e: &Entry) {
    let path = lyrics_path_in(root, disc_id, track_no);
    let Some(dir) = path.parent() else { return };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(e) else {
        return;
    };
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("entry"),
        std::process::id()
    ));
    if fs::write(&tmp, bytes).is_err() || fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// Load an entry. `None` when missing, unreadable, expired (negative entries
/// only) or when the stored query (artist + title) differs from `query`.
/// `now_unix` is injected for tests.
pub fn load_in(
    root: &Path,
    disc_id: &str,
    track_no: u32,
    query: &LyricsQuery,
    now_unix: u64,
) -> Option<Cached> {
    let e = read_entry(root, disc_id, track_no)?;
    if !e.matches(query) {
        return None;
    }
    match e.kind {
        Kind::Hit => Some(Cached::Hit {
            raw: RawLyrics {
                synced: e.synced,
                plain: e.plain,
                source_id: e.source_id,
                timing_untrusted: e.timing_untrusted,
            },
            offset_ms: e.offset_ms,
        }),
        Kind::NotFound | Kind::Instrumental => {
            if now_unix.saturating_sub(e.stored_at) >= NEGATIVE_TTL_SECS {
                return None;
            }
            Some(if e.kind == Kind::Instrumental {
                Cached::Instrumental
            } else {
                Cached::NotFound
            })
        }
    }
}

/// Store a hit, keeping an existing entry's `offset_ms` when the query is the same.
pub fn store_hit_in(
    root: &Path,
    disc_id: &str,
    track_no: u32,
    query: &LyricsQuery,
    raw: &RawLyrics,
) {
    let keep = read_entry(root, disc_id, track_no)
        .filter(|old| old.matches(query))
        .map_or(0, |old| old.offset_ms);
    let mut e = Entry::new(Kind::Hit, query, 0);
    e.offset_ms = keep;
    e.synced = raw.synced.clone();
    e.plain = raw.plain.clone();
    e.source_id = raw.source_id;
    e.timing_untrusted = raw.timing_untrusted;
    write_entry(root, disc_id, track_no, &e);
}

/// Store a negative entry (`instrumental` false = not found).
pub fn store_negative_in(
    root: &Path,
    disc_id: &str,
    track_no: u32,
    query: &LyricsQuery,
    instrumental: bool,
    now_unix: u64,
) {
    let kind = if instrumental {
        Kind::Instrumental
    } else {
        Kind::NotFound
    };
    write_entry(root, disc_id, track_no, &Entry::new(kind, query, now_unix));
}

/// Persist the track's own offset inside its entry (no-op without an entry).
pub fn set_offset_in(root: &Path, disc_id: &str, track_no: u32, offset_ms: i32) {
    if let Some(mut e) = read_entry(root, disc_id, track_no) {
        if e.offset_ms != offset_ms {
            e.offset_ms = offset_ms;
            write_entry(root, disc_id, track_no, &e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("spndl-lyrics-cache-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn q(artist: &str, title: &str) -> LyricsQuery {
        LyricsQuery {
            artist: artist.into(),
            title: title.into(),
            album: "Album".into(),
            duration_secs: 200,
        }
    }

    fn raw() -> RawLyrics {
        RawLyrics {
            synced: Some("[00:01.00] la".into()),
            plain: Some("la".into()),
            source_id: Some(42),
            timing_untrusted: true,
        }
    }

    #[test]
    fn hit_roundtrip_and_path() {
        let root = temp_root("hit");
        let query = q("A", "T");
        assert_eq!(load_in(&root, "D-1", 3, &query, 0), None);
        store_hit_in(&root, "D-1", 3, &query, &raw());
        assert!(lyrics_path_in(&root, "D-1", 3).is_file());
        // A hit never expires.
        assert_eq!(
            load_in(&root, "D-1", 3, &query, u64::MAX / 2),
            Some(Cached::Hit {
                raw: raw(),
                offset_ms: 0
            })
        );
        // No temp files are left behind.
        let leftovers = fs::read_dir(lyrics_path_in(&root, "D-1", 3).parent().unwrap())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn different_query_invalidates() {
        let root = temp_root("query");
        store_hit_in(&root, "D", 1, &q("A", "T"), &raw());
        assert!(load_in(&root, "D", 1, &q("A", "T"), 0).is_some());
        assert_eq!(load_in(&root, "D", 1, &q("A", "T2"), 0), None);
        assert_eq!(load_in(&root, "D", 1, &q("B", "T"), 0), None);
        // Album and length do not take part in the check.
        let mut other = q("A", "T");
        other.album = "Other".into();
        other.duration_secs = 1;
        assert!(load_in(&root, "D", 1, &other, 0).is_some());
        store_negative_in(&root, "D", 2, &q("A", "T"), false, 10);
        assert_eq!(load_in(&root, "D", 2, &q("A", "X"), 10), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn negative_entries_expire_after_seven_days() {
        let root = temp_root("neg");
        let query = q("A", "T");
        store_negative_in(&root, "D", 1, &query, false, 1000);
        store_negative_in(&root, "D", 2, &query, true, 1000);
        assert_eq!(load_in(&root, "D", 1, &query, 1000), Some(Cached::NotFound));
        assert_eq!(
            load_in(&root, "D", 2, &query, 1000 + NEGATIVE_TTL_SECS - 1),
            Some(Cached::Instrumental)
        );
        assert_eq!(
            load_in(&root, "D", 1, &query, 1000 + NEGATIVE_TTL_SECS),
            None
        );
        assert_eq!(
            load_in(&root, "D", 2, &query, 1000 + NEGATIVE_TTL_SECS),
            None
        );
        // A clock that went backwards does not expire anything.
        assert_eq!(load_in(&root, "D", 1, &query, 5), Some(Cached::NotFound));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn offset_is_kept_per_track_and_across_rewrites() {
        let root = temp_root("offset");
        let query = q("A", "T");
        // No entry: no-op, no file created.
        set_offset_in(&root, "D", 1, 250);
        assert!(!lyrics_path_in(&root, "D", 1).exists());

        store_hit_in(&root, "D", 1, &query, &raw());
        set_offset_in(&root, "D", 1, -300);
        let Some(Cached::Hit { offset_ms, .. }) = load_in(&root, "D", 1, &query, 0) else {
            panic!("expected a hit");
        };
        assert_eq!(offset_ms, -300);

        // Re-storing for the same query keeps the offset...
        let mut newer = raw();
        newer.source_id = Some(43);
        store_hit_in(&root, "D", 1, &query, &newer);
        assert_eq!(
            load_in(&root, "D", 1, &query, 0),
            Some(Cached::Hit {
                raw: newer,
                offset_ms: -300
            })
        );
        // ...but a changed query starts from zero.
        store_hit_in(&root, "D", 1, &q("A", "Other"), &raw());
        assert_eq!(
            load_in(&root, "D", 1, &q("A", "Other"), 0),
            Some(Cached::Hit {
                raw: raw(),
                offset_ms: 0
            })
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_or_foreign_files_are_ignored() {
        let root = temp_root("corrupt");
        let query = q("A", "T");
        let path = lyrics_path_in(&root, "D", 1);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{ not json").unwrap();
        assert_eq!(load_in(&root, "D", 1, &query, 0), None);
        fs::write(&path, br#"{"v":99,"kind":"hit","artist":"A","title":"T"}"#).unwrap();
        assert_eq!(load_in(&root, "D", 1, &query, 0), None);
        // Setting an offset on garbage does not panic or rewrite it.
        set_offset_in(&root, "D", 1, 5);
        // A fresh store replaces the garbage.
        store_hit_in(&root, "D", 1, &query, &raw());
        assert!(load_in(&root, "D", 1, &query, 0).is_some());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unwritable_root_is_silent() {
        let root = temp_root("ro");
        // A file where the directory should be: create_dir_all fails.
        fs::write(root.join("lyrics"), b"x").unwrap();
        store_hit_in(&root, "D", 1, &q("A", "T"), &raw());
        store_negative_in(&root, "D", 1, &q("A", "T"), false, 0);
        set_offset_in(&root, "D", 1, 1);
        assert_eq!(load_in(&root, "D", 1, &q("A", "T"), 0), None);
        let _ = fs::remove_dir_all(&root);
    }
}
