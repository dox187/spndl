//! On-disk lyrics cache (L3): `lyrics/<disc_id>/<NN>.json` under the cache
//! root (see `crate::cache`). Every function takes the cache root so tests use
//! a temp dir.

use std::path::Path;

use super::{LyricsQuery, RawLyrics};

/// Negative entries expire after this many seconds (7 days).
pub const NEGATIVE_TTL_SECS: u64 = 7 * 24 * 3600;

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

/// Load an entry. `None` when missing, unreadable, expired (negative entries
/// only) or when the stored query (artist + title) differs from `query`.
/// `now_unix` is injected for tests.
pub fn load_in(
    _root: &Path,
    _disc_id: &str,
    _track_no: u32,
    _query: &LyricsQuery,
    _now_unix: u64,
) -> Option<Cached> {
    None
}

/// Store a hit, keeping an existing entry's `offset_ms` when the query is the same.
pub fn store_hit_in(
    _root: &Path,
    _disc_id: &str,
    _track_no: u32,
    _query: &LyricsQuery,
    _raw: &RawLyrics,
) {
}

/// Store a negative entry (`instrumental` false = not found).
pub fn store_negative_in(
    _root: &Path,
    _disc_id: &str,
    _track_no: u32,
    _query: &LyricsQuery,
    _instrumental: bool,
    _now_unix: u64,
) {
}

/// Persist the track's own offset inside its entry (no-op without an entry).
pub fn set_offset_in(_root: &Path, _disc_id: &str, _track_no: u32, _offset_ms: i32) {}
