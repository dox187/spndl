//! Lyrics: data model, LRC parsing, the LRCLIB client, the on-disk cache and
//! the background worker. The pane that shows them lives in `ui::lyrics`.
//!
//! Module layout (each file has one owner while the parts are built in
//! parallel):
//! - `lrc`    : LRC / plain text parser and `current_line` (pure)
//! - `lrclib` : scoring of LRCLIB candidates (pure) + thin HTTP layer
//! - `cache`  : `~/.cache/spndl/lyrics/<disc_id>/<NN>.json`
//! - `worker` : the long-lived lyrics thread and its request/answer channels

// Callers (App, the pane) land in later steps; drop this allow once they do.
#![allow(dead_code)]

pub mod cache;
pub mod lrc;
pub mod lrclib;
pub mod worker;

/// One displayed line. `at_ms` is `None` for plain (untimed) text. An empty
/// `text` is a kept instrumental break (the pane shows it as `♪`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LyricLine {
    pub at_ms: Option<u32>,
    pub text: String,
}

/// Parsed lyrics of one track.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lyrics {
    /// Timed lines are sorted by `at_ms`; plain lines keep their order.
    pub lines: Vec<LyricLine>,
    /// `true` when every line carries `at_ms`.
    pub synced: bool,
    /// The track's own sync offset in ms (`[` / `]` keys), added to the
    /// playback position by the pane. The LRC `[offset:]` tag is NOT stored
    /// here: the parser applies it to `at_ms` directly.
    pub offset_ms: i32,
    /// Where the text came from, e.g. "lrclib", "demo".
    pub source: String,
}

impl Lyrics {
    /// Index of the line being sung at `pos_ms` (already including every
    /// offset): the last line with `at_ms <= pos_ms`. `None` before the first
    /// line or when the lyrics are not synced.
    pub fn current_line(&self, pos_ms: i64) -> Option<usize> {
        lrc::current_line(&self.lines, pos_ms)
    }
}

/// What the lyrics pane shows. Kept in `App`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LyricsState {
    /// No request made yet (pane never shown, or no track).
    #[default]
    Idle,
    Loading,
    Ready(Lyrics),
    /// LRCLIB flags the track as instrumental (or the demo track is).
    Instrumental,
    NotFound,
    /// The disc has no usable metadata; we never search for "Track 03".
    NoMeta,
    /// Network or service failure; the message is shown in the pane.
    Error(String),
}

/// Identifies a lookup: the disc and the 0-based track index on it. `App`
/// sends a request only when this key changes (seeks call `play_index_at()`
/// too) and drops an answer whose key is no longer the current one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LyricsKey {
    pub disc_id: String,
    /// 0-based index into `DiscInfo::tracks` (the same index `App::current` uses).
    pub track: usize,
}

/// The metadata a lookup is made from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricsQuery {
    /// Track artist, already falling back to the album artist (`track_artist(i)`).
    pub artist: String,
    pub title: String,
    /// Album title; may be empty.
    pub album: String,
    /// Track length from the TOC in whole seconds.
    pub duration_secs: u32,
}

/// A request to the lyrics thread.
#[derive(Clone, Debug)]
pub struct LyricsRequest {
    pub key: LyricsKey,
    /// 1-based track number on the disc (`TrackInfo::number`); names the cache file.
    pub track_no: u32,
    /// `None` = no usable metadata, the answer is `LyricsState::NoMeta`.
    pub query: Option<LyricsQuery>,
    /// Demo disc: answer from `demo::lyrics(key.track)`, never the network or cache.
    pub demo: bool,
}

/// The thread's answer. Always carries the key of the request it answers.
#[derive(Clone, Debug)]
pub struct LyricsAnswer {
    pub key: LyricsKey,
    /// `Ready`, `Instrumental`, `NotFound`, `NoMeta` or `Error` (never
    /// `Idle`/`Loading`; those are set by `App` when it sends the request).
    pub state: LyricsState,
}

/// Raw text found for a track, before parsing. The cache stores this form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawLyrics {
    /// LRC text with timestamps, if any was found.
    pub synced: Option<String>,
    /// Plain text, if any was found.
    pub plain: Option<String>,
    /// The source's ID of the record (LRCLIB `id`), when known.
    pub source_id: Option<i64>,
    /// `true` when a timed text exists but its length differs from the CD
    /// track by more than 7 s, so only `plain` may be used (L2 step 3).
    pub timing_untrusted: bool,
}

/// Result of an LRCLIB lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fetched {
    Found(RawLyrics),
    Instrumental,
    NotFound,
}

impl RawLyrics {
    /// Parse into displayable lyrics: timed text when present and trusted,
    /// otherwise plain text. `None` when there is no text at all.
    pub fn into_lyrics(self, offset_ms: i32, source: &str) -> Option<Lyrics> {
        let mut l = match (&self.synced, &self.plain) {
            (Some(s), _) if !self.timing_untrusted => lrc::parse(s),
            (_, Some(p)) => lrc::plain(p),
            (Some(s), None) => lrc::plain(&lrc::strip_to_plain(s)),
            (None, None) => return None,
        };
        if l.lines.is_empty() {
            return None;
        }
        l.offset_ms = offset_ms;
        l.source = source.to_string();
        Some(l)
    }
}
