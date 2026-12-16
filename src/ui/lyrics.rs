//! The lyrics pane (L5). Placement-agnostic: it renders into any `Rect`.

// Wired in by the keys/layout step; drop this allow once it is.
#![allow(dead_code)]

use ratatui::layout::Rect;
use ratatui::Frame;

use crate::lyrics::{LyricsKey, LyricsState};
use crate::theme::Theme;

/// Seconds that manual scrolling suspends automatic following in timed mode.
pub const FOLLOW_PAUSE_SECS: f32 = 5.0;

/// Lyrics wrapped to one pane width. Rebuilt only when the width or the lyrics
/// change, never every frame.
#[derive(Clone, Debug, Default)]
pub struct WrapCache {
    /// Inner width (columns) the rows were wrapped for.
    pub width: u16,
    /// Wrapped display rows, flattened.
    pub rows: Vec<WrappedRow>,
    /// `line_start[i]` = index in `rows` of the first row of lyric line `i`.
    pub line_start: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrappedRow {
    /// Index of the source `LyricLine`.
    pub line: usize,
    pub text: String,
}

/// Pane state kept in `App` across frames.
#[derive(Clone, Debug, Default)]
pub struct LyricsView {
    /// Track the displayed state belongs to.
    pub key: Option<LyricsKey>,
    pub state: LyricsState,
    pub wrap: WrapCache,
    /// Fractional first visible row (smooth-scrolled).
    pub scroll: f32,
    /// Seconds left of the manual-scroll pause (0 = following).
    pub follow_pause: f32,
    /// Global offset in ms from `lyrics_offset_ms`.
    pub global_offset_ms: i32,
}

impl LyricsView {
    /// Manual scroll by `rows` (negative = up). Plain mode: just moves; timed
    /// mode: also starts the follow pause.
    pub fn scroll_by(&mut self, _rows: i32) {}
    pub fn scroll_home(&mut self) {}
    pub fn scroll_end(&mut self) {}
    /// Reset for a new track (scroll to top, clear pause, drop the wrap cache).
    pub fn reset(&mut self, key: Option<LyricsKey>, state: LyricsState) {
        *self = LyricsView {
            key,
            state,
            global_offset_ms: self.global_offset_ms,
            ..Default::default()
        };
    }
}

/// Wrap `text` to `width` display columns with `unicode-width`.
pub fn wrap_text(text: &str, _width: usize) -> Vec<String> {
    vec![text.to_string()]
}

/// Draw the pane into `area`. `pos_ms` is the playback position in ms;
/// `dt_secs` the time since the previous frame (smooth scroll, pause timer).
pub fn draw(
    _f: &mut Frame,
    _view: &mut LyricsView,
    _theme: &Theme,
    _area: Rect,
    _pos_ms: i64,
    _dt_secs: f32,
) {
}
