//! The lyrics pane (L5). Placement-agnostic: it renders into any `Rect`.
//!
//! Timed lyrics keep the current line in the vertical middle of the pane and
//! glide toward it; plain lyrics scroll only by hand. All wrap and scroll maths
//! lives in small pure functions so it can be tested without a terminal.

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::lyrics::{LyricLine, Lyrics, LyricsKey, LyricsState};
use crate::theme::Theme;

/// Seconds that manual scrolling suspends automatic following in timed mode.
pub const FOLLOW_PAUSE_SECS: f32 = 5.0;

/// Speed of the smooth scroll: each frame closes `min(1, dt * SCROLL_RATE)` of
/// the remaining distance to the target.
const SCROLL_RATE: f32 = 8.0;

/// Below this distance (in rows) the scroll snaps to its target.
const SNAP_EPSILON: f32 = 0.01;

/// Glyph shown for an empty (instrumental break) lyric line.
const BREAK_GLYPH: &str = "♪";

/// Lyrics wrapped to one pane width. Rebuilt only when the width or the lyrics
/// change, never every frame.
#[derive(Clone, Debug, Default)]
pub struct WrapCache {
    /// Width (columns) the rows were wrapped for: the pane's inner width minus
    /// a one-column margin on each side.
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

impl WrapCache {
    /// Wrap every line of `lines` to `width` columns.
    pub fn build(lines: &[LyricLine], width: u16) -> WrapCache {
        let mut rows = Vec::with_capacity(lines.len());
        let mut line_start = Vec::with_capacity(lines.len());
        for (i, l) in lines.iter().enumerate() {
            line_start.push(rows.len());
            for text in wrap_text(&l.text, width as usize) {
                rows.push(WrappedRow { line: i, text });
            }
        }
        WrapCache {
            width,
            rows,
            line_start,
        }
    }

    /// Number of wrapped rows of lyric line `line` (0 when out of range).
    pub fn rows_of(&self, line: usize) -> usize {
        match self.line_start.get(line) {
            None => 0,
            Some(&start) => {
                let end = self
                    .line_start
                    .get(line + 1)
                    .copied()
                    .unwrap_or(self.rows.len());
                end - start
            }
        }
    }

    /// The row index that represents lyric line `line` for centring: the
    /// middle row of a multi-row line.
    pub fn center_row(&self, line: usize) -> usize {
        let start = self.line_start.get(line).copied().unwrap_or(0);
        start + self.rows_of(line).saturating_sub(1) / 2
    }

    fn is_valid_for(&self, width: u16, line_count: usize) -> bool {
        self.width == width && self.line_start.len() == line_count
    }
}

/// Pane state kept in `App` across frames.
#[derive(Clone, Debug, Default)]
pub struct LyricsView {
    /// Track the displayed state belongs to.
    pub key: Option<LyricsKey>,
    pub state: LyricsState,
    pub wrap: WrapCache,
    /// Fractional first visible row (smooth-scrolled). May be negative in
    /// timed mode so the first lines can sit in the middle of the pane.
    pub scroll: f32,
    /// Seconds left of the manual-scroll pause (0 = following).
    pub follow_pause: f32,
    /// Global offset in ms from `lyrics_offset_ms`.
    pub global_offset_ms: i32,
    /// Text rows visible at the last draw; scroll limits depend on it.
    viewport_rows: u16,
    /// `false` until the first timed draw after a reset, which snaps to the
    /// target instead of gliding in from row 0.
    primed: bool,
}

impl LyricsView {
    /// Manual scroll by `rows` (negative = up). Plain mode: just moves; timed
    /// mode: also starts the follow pause.
    pub fn scroll_by(&mut self, rows: i32) {
        self.scroll += rows as f32;
        self.after_manual_scroll();
    }

    /// Jump to the top. Timed mode also starts the follow pause.
    pub fn scroll_home(&mut self) {
        let (min, _) = self.scroll_bounds();
        self.scroll = min;
        self.after_manual_scroll();
    }

    /// Jump to the bottom. Timed mode also starts the follow pause.
    pub fn scroll_end(&mut self) {
        let (_, max) = self.scroll_bounds();
        self.scroll = max;
        self.after_manual_scroll();
    }

    /// Text rows visible at the last draw (the page size of PgUp / PgDn).
    pub fn page_rows(&self) -> u16 {
        self.viewport_rows
    }

    /// Reset for a new track (scroll to top, clear pause, drop the wrap cache).
    pub fn reset(&mut self, key: Option<LyricsKey>, state: LyricsState) {
        *self = LyricsView {
            key,
            state,
            global_offset_ms: self.global_offset_ms,
            viewport_rows: self.viewport_rows,
            ..Default::default()
        };
    }

    fn lyrics(&self) -> Option<&Lyrics> {
        match &self.state {
            LyricsState::Ready(l) if !l.lines.is_empty() => Some(l),
            _ => None,
        }
    }

    fn is_timed(&self) -> bool {
        self.lyrics().is_some_and(|l| l.synced)
    }

    fn scroll_bounds(&self) -> (f32, f32) {
        scroll_bounds(
            self.is_timed(),
            self.wrap.rows.len(),
            self.viewport_rows as usize,
        )
    }

    fn after_manual_scroll(&mut self) {
        let (min, max) = self.scroll_bounds();
        self.scroll = self.scroll.clamp(min, max);
        if self.is_timed() {
            self.follow_pause = FOLLOW_PAUSE_SECS;
        }
    }

    /// Rebuild the wrap cache when the width or the line count changed.
    fn ensure_wrap(&mut self, width: u16) {
        let count = match &self.state {
            LyricsState::Ready(l) => l.lines.len(),
            _ => 0,
        };
        if self.wrap.is_valid_for(width, count) {
            return;
        }
        self.wrap = match &self.state {
            LyricsState::Ready(l) => WrapCache::build(&l.lines, width),
            _ => WrapCache::default(),
        };
        self.wrap.width = width;
    }
}

/// Inclusive scroll range for `total` wrapped rows in a `height`-row viewport.
/// Plain: the top row of the last page is the maximum. Timed: any row may sit
/// in the middle, so the range extends half a page past both ends.
pub fn scroll_bounds(timed: bool, total: usize, height: usize) -> (f32, f32) {
    if timed {
        let half = height.saturating_sub(1) / 2;
        (-(half as f32), total.saturating_sub(1) as f32 - half as f32)
    } else {
        (0.0, total.saturating_sub(height) as f32)
    }
}

/// The scroll value that puts wrapped row `center_row` in the vertical middle.
pub fn target_scroll(center_row: usize, height: usize) -> f32 {
    center_row as f32 - (height.saturating_sub(1) / 2) as f32
}

/// One smoothing step: close `min(1, dt * 8)` of the distance to `target`.
pub fn approach(scroll: f32, target: f32, dt_secs: f32) -> f32 {
    let k = (dt_secs.max(0.0) * SCROLL_RATE).min(1.0);
    let next = scroll + (target - scroll) * k;
    if (target - next).abs() < SNAP_EPSILON {
        target
    } else {
        next
    }
}

/// Wrap `text` to `width` display columns with `unicode-width`. Words break at
/// whitespace; a word wider than the line is split between characters. An
/// empty (or all-blank) text gives one empty row. A width of 0 is treated as 1.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;

    for word in text.split_whitespace() {
        let word_w = UnicodeWidthStr::width(word);
        if word_w <= width {
            // Fits on a line of its own; join the current line when it still fits.
            if cur_w > 0 && cur_w + 1 + word_w > width {
                rows.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            if cur_w > 0 {
                cur.push(' ');
                cur_w += 1;
            }
            cur.push_str(word);
            cur_w += word_w;
        } else {
            // Too long for any line: start fresh and split it by characters.
            if cur_w > 0 {
                rows.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            for ch in word.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if cur_w + cw > width && cur_w > 0 {
                    rows.push(std::mem::take(&mut cur));
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
            }
        }
    }
    if !cur.is_empty() || rows.is_empty() {
        rows.push(cur);
    }
    rows
}

/// Offset shown in the title, e.g. `+0.3s`, `-1.25s`.
fn format_offset(ms: i32) -> String {
    let s = format!("{:+.2}", ms as f64 / 1000.0);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s}s")
}

/// The block title for the current state of `view`.
pub fn title(view: &LyricsView) -> String {
    match &view.state {
        LyricsState::Ready(l) if !l.lines.is_empty() => {
            let mode = if l.synced { "synced" } else { "plain" };
            let off = l.offset_ms.saturating_add(view.global_offset_ms);
            if off == 0 {
                format!(" ♪ LYRICS · {mode} ")
            } else {
                format!(" ♪ LYRICS · {mode} · {} ", format_offset(off))
            }
        }
        LyricsState::Loading => " ♪ LYRICS · searching ".to_string(),
        LyricsState::Instrumental => " ♪ LYRICS · instrumental ".to_string(),
        LyricsState::NoMeta => " ♪ LYRICS · no metadata ".to_string(),
        LyricsState::Error(_) => " ♪ LYRICS · error ".to_string(),
        LyricsState::NotFound | LyricsState::Ready(_) => " ♪ LYRICS · not found ".to_string(),
        LyricsState::Idle => " ♪ LYRICS ".to_string(),
    }
}

/// Message lines for the states that have no lyrics to show.
fn state_message(state: &LyricsState) -> Vec<String> {
    match state {
        LyricsState::Idle => vec!["Lyrics appear when a track plays".into()],
        LyricsState::Loading => vec!["Searching for lyrics…".into()],
        LyricsState::Ready(_) | LyricsState::NotFound => {
            vec!["No lyrics found for this track".into()]
        }
        LyricsState::Instrumental => vec!["♪ Instrumental ♪".into()],
        LyricsState::NoMeta => vec![
            "No track information for this disc".into(),
            "so lyrics are not searched".into(),
        ],
        LyricsState::Error(msg) => vec![
            "Lyrics lookup failed".into(),
            String::new(),
            if msg.is_empty() {
                "network error".into()
            } else {
                msg.clone()
            },
        ],
    }
}

/// Same look as the private `block` in `ui/mod.rs`, with a caller-built title.
fn block<'a>(theme: &Theme, title: String) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme.border))
        .title(Span::styled(
            title,
            Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
        ))
        .style(Style::new().bg(theme.bg))
}

/// Draw the pane into `area`. `pos_ms` is the playback position in ms WITHOUT
/// any offset (the track's and the global one are added here); `dt_secs` is
/// the time since the previous frame (smooth scroll, pause timer).
pub fn draw(
    f: &mut Frame,
    view: &mut LyricsView,
    theme: &Theme,
    area: Rect,
    pos_ms: i64,
    dt_secs: f32,
) {
    let blk = block(theme, title(view));
    let inner = blk.inner(area);
    f.render_widget(blk, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if view.lyrics().is_none() {
        draw_message(f, theme, inner, &view.state);
        return;
    }

    let height = inner.height as usize;
    view.viewport_rows = inner.height;
    view.ensure_wrap(inner.width.saturating_sub(2).max(1));

    let timed = view.is_timed();
    let (min, max) = view.scroll_bounds();
    let mut current: Option<usize> = None;

    if timed {
        let lyr = view.lyrics().expect("checked above");
        let total_off = lyr.offset_ms as i64 + view.global_offset_ms as i64;
        current = lyr.current_line(pos_ms + total_off);

        if view.follow_pause > 0.0 {
            view.follow_pause = (view.follow_pause - dt_secs.max(0.0)).max(0.0);
        } else {
            // Before the first line, hold the first line in the middle.
            let line = current.unwrap_or(0);
            let target = target_scroll(view.wrap.center_row(line), height).clamp(min, max);
            view.scroll = if view.primed {
                approach(view.scroll, target, dt_secs)
            } else {
                target
            };
            view.primed = true;
        }
    }
    view.scroll = view.scroll.clamp(min, max);

    let top = view.scroll.round() as i64;
    let mut out: Vec<Line> = Vec::with_capacity(height);
    for y in 0..height as i64 {
        let idx = top + y;
        let row = usize::try_from(idx)
            .ok()
            .and_then(|i| view.wrap.rows.get(i));
        match row {
            None => out.push(Line::raw("")),
            Some(r) => {
                let style = line_style(theme, timed, current, r.line);
                let text = if r.text.is_empty() {
                    BREAK_GLYPH
                } else {
                    &r.text
                };
                out.push(Line::from(Span::styled(text.to_string(), style)));
            }
        }
    }
    f.render_widget(Paragraph::new(out).alignment(Alignment::Center), inner);
}

/// Earlier lines dim, the current one accent + bold, later (and all plain) fg.
fn line_style(theme: &Theme, timed: bool, current: Option<usize>, line: usize) -> Style {
    if !timed {
        return Style::new().fg(theme.fg);
    }
    match current {
        Some(c) if line == c => Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
        Some(c) if line < c => Style::new().fg(theme.dim),
        _ => Style::new().fg(theme.fg),
    }
}

/// A short centred message (searching, not found, ...) in the middle of `inner`.
fn draw_message(f: &mut Frame, theme: &Theme, inner: Rect, state: &LyricsState) {
    let width = inner.width.saturating_sub(2).max(1) as usize;
    let mut rows: Vec<String> = Vec::new();
    for m in state_message(state) {
        rows.extend(wrap_text(&m, width));
    }
    rows.truncate(inner.height as usize);
    let pad = (inner.height as usize).saturating_sub(rows.len()) / 2;
    let mut out: Vec<Line> = vec![Line::raw(""); pad];
    out.extend(
        rows.into_iter()
            .map(|r| Line::from(Span::styled(r, Style::new().fg(theme.dim)))),
    );
    f.render_widget(Paragraph::new(out).alignment(Alignment::Center), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use ratatui::Terminal;

    fn theme() -> Theme {
        crate::theme::builtins().remove(0)
    }

    fn timed(n: usize) -> Lyrics {
        Lyrics {
            lines: (0..n)
                .map(|i| LyricLine {
                    at_ms: Some(i as u32 * 1000),
                    text: format!("line {i}"),
                })
                .collect(),
            synced: true,
            offset_ms: 0,
            source: "test".into(),
        }
    }

    fn plain(n: usize) -> Lyrics {
        Lyrics {
            lines: (0..n)
                .map(|i| LyricLine {
                    at_ms: None,
                    text: format!("line {i}"),
                })
                .collect(),
            synced: false,
            offset_ms: 0,
            source: "test".into(),
        }
    }

    fn view_with(l: Lyrics) -> LyricsView {
        let mut v = LyricsView::default();
        v.reset(None, LyricsState::Ready(l));
        v
    }

    fn render(
        view: &mut LyricsView,
        w: u16,
        h: u16,
        pos_ms: i64,
        dt: f32,
    ) -> ratatui::buffer::Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let t = theme();
        term.draw(|f| draw(f, view, &t, f.area(), pos_ms, dt))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn row_text(buf: &ratatui::buffer::Buffer, y: u16) -> String {
        // Without the border columns.
        (1..buf.area.width.saturating_sub(1))
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
            .trim()
            .to_string()
    }

    #[test]
    fn wrap_basic_words() {
        assert_eq!(wrap_text("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap_text("aaa bbb", 7), vec!["aaa bbb"]);
        assert_eq!(wrap_text("aaa bbb", 3), vec!["aaa", "bbb"]);
    }

    #[test]
    fn wrap_collapses_whitespace() {
        assert_eq!(wrap_text("  a   b  ", 10), vec!["a b"]);
    }

    #[test]
    fn wrap_empty_is_one_empty_row() {
        assert_eq!(wrap_text("", 10), vec![String::new()]);
        assert_eq!(wrap_text("   ", 10), vec![String::new()]);
    }

    #[test]
    fn wrap_long_word_splits() {
        assert_eq!(wrap_text("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap_text("x abcdefgh", 3), vec!["x", "abc", "def", "gh"]);
    }

    #[test]
    fn wrap_uses_display_width() {
        // Each CJK character is two columns wide.
        let rows = wrap_text("日本語日本語", 6);
        assert_eq!(rows, vec!["日本語", "日本語"]);
        for r in &rows {
            assert!(UnicodeWidthStr::width(r.as_str()) <= 6);
        }
        // A wide char wider than the line still terminates.
        assert_eq!(wrap_text("日本", 1), vec!["日", "本"]);
    }

    #[test]
    fn wrap_width_zero_does_not_panic() {
        assert_eq!(wrap_text("ab c", 0), vec!["a", "b", "c"]);
        assert_eq!(wrap_text("", 0), vec![String::new()]);
    }

    #[test]
    fn wrap_cache_line_starts() {
        let lines = vec![
            LyricLine {
                at_ms: None,
                text: "aaa bbb ccc".into(),
            },
            LyricLine {
                at_ms: None,
                text: String::new(),
            },
            LyricLine {
                at_ms: None,
                text: "dd".into(),
            },
        ];
        let c = WrapCache::build(&lines, 3);
        assert_eq!(c.line_start, vec![0, 3, 4]);
        assert_eq!(c.rows.len(), 5);
        assert_eq!(c.rows_of(0), 3);
        assert_eq!(c.rows_of(1), 1);
        assert_eq!(c.rows_of(2), 1);
        assert_eq!(c.center_row(0), 1);
        assert_eq!(c.rows[3].line, 1);
        assert_eq!(c.rows[4].text, "dd");
    }

    #[test]
    fn target_puts_row_in_the_middle() {
        // 9 visible rows: the middle one is index 4.
        assert_eq!(target_scroll(10, 9), 6.0);
        assert_eq!(target_scroll(0, 9), -4.0);
        // 10 rows: integer middle (index 4).
        assert_eq!(target_scroll(10, 10), 6.0);
        assert_eq!(target_scroll(3, 1), 3.0);
    }

    #[test]
    fn approach_moves_fraction_and_snaps() {
        let s = approach(0.0, 10.0, 0.05);
        assert!((s - 4.0).abs() < 1e-5, "{s}");
        // A long frame never overshoots.
        assert_eq!(approach(0.0, 10.0, 5.0), 10.0);
        // Within epsilon snaps exactly.
        assert_eq!(approach(9.995, 10.0, 0.001), 10.0);
        // Negative dt does not move backwards.
        assert_eq!(approach(2.0, 10.0, -1.0), 2.0);
    }

    #[test]
    fn bounds_plain_and_timed() {
        assert_eq!(scroll_bounds(false, 20, 5), (0.0, 15.0));
        assert_eq!(scroll_bounds(false, 3, 5), (0.0, 0.0));
        assert_eq!(scroll_bounds(true, 20, 5), (-2.0, 17.0));
        assert_eq!(scroll_bounds(true, 0, 5), (-2.0, -2.0));
    }

    #[test]
    fn plain_scroll_is_manual_and_clamped() {
        let mut v = view_with(plain(30));
        render(&mut v, 20, 7, 0, 0.016); // inner height 5
        assert_eq!(v.scroll, 0.0);
        v.scroll_by(3);
        assert_eq!(v.scroll, 3.0);
        assert_eq!(v.follow_pause, 0.0, "plain mode never pauses");
        v.scroll_by(-10);
        assert_eq!(v.scroll, 0.0);
        v.scroll_end();
        assert_eq!(v.scroll, 25.0);
        v.scroll_by(100);
        assert_eq!(v.scroll, 25.0);
        v.scroll_home();
        assert_eq!(v.scroll, 0.0);
        // Playback position does not move plain lyrics.
        render(&mut v, 20, 7, 60_000, 1.0);
        assert_eq!(v.scroll, 0.0);
    }

    #[test]
    fn timed_current_line_is_in_the_middle_and_styled() {
        let mut v = view_with(timed(20));
        let buf = render(&mut v, 20, 9, 7_500, 0.016); // inner height 7, middle = 3
        let mid = 1 + 3;
        assert_eq!(row_text(&buf, mid), "line 7");
        assert_eq!(row_text(&buf, mid - 1), "line 6");
        assert_eq!(row_text(&buf, mid + 1), "line 8");

        let t = theme();
        let at = |y: u16| {
            let x = (1..19).find(|&x| buf[(x, y)].symbol() != " ").unwrap();
            buf[(x, y)].clone()
        };
        let cur = at(mid);
        assert_eq!(cur.fg, t.accent);
        assert!(cur.modifier.contains(Modifier::BOLD));
        assert_eq!(at(mid - 1).fg, t.dim);
        assert_eq!(at(mid + 1).fg, t.fg);
    }

    #[test]
    fn timed_before_first_line_nothing_highlighted() {
        let mut l = timed(10);
        for (i, line) in l.lines.iter_mut().enumerate() {
            line.at_ms = Some(5_000 + i as u32 * 1_000);
        }
        let mut v = view_with(l);
        let buf = render(&mut v, 20, 9, 1_000, 0.016);
        let t = theme();
        let mut accents = 0;
        for y in 1..8 {
            for x in 0..20 {
                if buf[(x, y)].fg == t.accent && buf[(x, y)].symbol() != " " {
                    accents += 1;
                }
            }
        }
        assert_eq!(accents, 0);
        assert_eq!(row_text(&buf, 4), "line 0");
    }

    #[test]
    fn timed_scroll_glides_to_new_line() {
        let mut v = view_with(timed(40));
        render(&mut v, 20, 9, 0, 0.016); // primed on line 0
        let start = v.scroll;
        render(&mut v, 20, 9, 10_000, 0.016); // line 10 now current
        let target = target_scroll(10, 7);
        assert!(v.scroll > start && v.scroll < target, "{}", v.scroll);
        for _ in 0..100 {
            render(&mut v, 20, 9, 10_000, 0.05);
        }
        assert_eq!(v.scroll, target);
    }

    #[test]
    fn manual_scroll_pauses_following_then_resumes() {
        let mut v = view_with(timed(40));
        render(&mut v, 20, 9, 5_000, 0.016);
        let followed = v.scroll;
        v.scroll_by(15);
        assert_eq!(v.follow_pause, FOLLOW_PAUSE_SECS);
        let manual = v.scroll;
        assert_eq!(manual, followed + 15.0);

        // The highlight keeps tracking the song while paused, the scroll stays.
        let buf = render(&mut v, 20, 9, 8_000, 1.0);
        assert_eq!(v.scroll, manual);
        assert!((v.follow_pause - 4.0).abs() < 1e-4);
        let t = theme();
        let accent_rows: Vec<String> = (1..8)
            .filter(|&y| (0..20).any(|x| buf[(x, y)].fg == t.accent && buf[(x, y)].symbol() != " "))
            .map(|y| row_text(&buf, y))
            .collect();
        assert_eq!(accent_rows, Vec::<String>::new(), "line 8 is off-screen");

        // After the pause the scroll heads back to the current line.
        render(&mut v, 20, 9, 8_000, 5.0);
        assert_eq!(v.follow_pause, 0.0);
        render(&mut v, 20, 9, 8_000, 5.0);
        assert_eq!(v.scroll, target_scroll(8, 7));
    }

    #[test]
    fn timed_scroll_end_and_home_start_pause() {
        let mut v = view_with(timed(10));
        render(&mut v, 20, 9, 0, 0.016);
        v.scroll_end();
        assert_eq!(v.scroll, 9.0 - 3.0);
        assert_eq!(v.follow_pause, FOLLOW_PAUSE_SECS);
        v.scroll_home();
        assert_eq!(v.scroll, -3.0);
    }

    #[test]
    fn offsets_are_added_to_position() {
        let mut l = timed(10);
        l.offset_ms = 2_000;
        let mut v = view_with(l);
        v.global_offset_ms = 1_000;
        // 3 s + 2 s + 1 s = line 6.
        let buf = render(&mut v, 20, 9, 3_000, 0.016);
        assert_eq!(row_text(&buf, 4), "line 6");
    }

    #[test]
    fn long_lines_wrap_and_stay_one_current_line() {
        let l = Lyrics {
            lines: vec![
                LyricLine {
                    at_ms: Some(0),
                    text: "one two three four five six".into(),
                },
                LyricLine {
                    at_ms: Some(5_000),
                    text: "next".into(),
                },
            ],
            synced: true,
            ..Default::default()
        };
        let mut v = view_with(l);
        let buf = render(&mut v, 14, 9, 100, 0.016); // wrap width 10
        assert!(v.wrap.rows_of(0) >= 3);
        let t = theme();
        let accent_rows = (1..8)
            .filter(|&y| (0..14).any(|x| buf[(x, y)].fg == t.accent && buf[(x, y)].symbol() != " "))
            .count();
        assert_eq!(accent_rows, v.wrap.rows_of(0));
    }

    #[test]
    fn empty_line_shows_note_glyph() {
        let l = Lyrics {
            lines: vec![
                LyricLine {
                    at_ms: Some(0),
                    text: "a".into(),
                },
                LyricLine {
                    at_ms: Some(1_000),
                    text: String::new(),
                },
            ],
            synced: true,
            ..Default::default()
        };
        let mut v = view_with(l);
        let buf = render(&mut v, 20, 9, 1_500, 0.016);
        assert_eq!(row_text(&buf, 4), "♪");
    }

    #[test]
    fn wrap_cache_rebuilds_only_on_width_change() {
        let mut v = view_with(timed(5));
        render(&mut v, 20, 9, 0, 0.016);
        assert_eq!(v.wrap.width, 16);
        v.wrap.rows[0].text = "marker".into();
        render(&mut v, 20, 9, 0, 0.016);
        assert_eq!(v.wrap.rows[0].text, "marker", "cached across frames");
        render(&mut v, 30, 9, 0, 0.016);
        assert_eq!(v.wrap.width, 26);
        assert_eq!(v.wrap.rows[0].text, "line 0");
    }

    #[test]
    fn reset_clears_scroll_keeps_global_offset() {
        let mut v = view_with(plain(30));
        v.global_offset_ms = 250;
        render(&mut v, 20, 7, 0, 0.016);
        v.scroll_by(4);
        v.reset(None, LyricsState::Loading);
        assert_eq!(v.scroll, 0.0);
        assert_eq!(v.follow_pause, 0.0);
        assert!(v.wrap.rows.is_empty());
        assert_eq!(v.global_offset_ms, 250);
    }

    #[test]
    fn titles_per_state() {
        let mut v = view_with(timed(3));
        assert_eq!(title(&v), " ♪ LYRICS · synced ");
        v.global_offset_ms = 300;
        assert_eq!(title(&v), " ♪ LYRICS · synced · +0.3s ");
        if let LyricsState::Ready(l) = &mut v.state {
            l.offset_ms = -1_550;
        }
        assert_eq!(title(&v), " ♪ LYRICS · synced · -1.25s ");
        let v = view_with(plain(3));
        assert_eq!(title(&v), " ♪ LYRICS · plain ");
        for (s, want) in [
            (LyricsState::Loading, "searching"),
            (LyricsState::NotFound, "not found"),
            (LyricsState::Instrumental, "instrumental"),
            (LyricsState::NoMeta, "no metadata"),
            (LyricsState::Error("x".into()), "error"),
        ] {
            let mut v = LyricsView::default();
            v.reset(None, s);
            assert!(title(&v).contains(want), "{}", title(&v));
        }
    }

    #[test]
    fn state_texts_are_drawn() {
        for (s, want) in [
            (LyricsState::Loading, "Searching for lyrics"),
            (LyricsState::NotFound, "No lyrics found"),
            (LyricsState::Instrumental, "Instrumental"),
            (LyricsState::NoMeta, "No track information"),
            (LyricsState::Error("timeout".into()), "timeout"),
        ] {
            let mut v = LyricsView::default();
            v.reset(None, s);
            let buf = render(&mut v, 40, 9, 0, 0.016);
            let all: String = (0..9)
                .map(|y| row_text(&buf, y))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(all.contains(want), "missing {want:?} in\n{all}");
        }
    }

    #[test]
    fn tiny_areas_do_not_panic() {
        for (w, h) in [(0, 0), (1, 1), (2, 2), (3, 3), (5, 2)] {
            let mut v = view_with(timed(5));
            render(&mut v, w, h, 1_000, 0.016);
            let mut v = view_with(plain(5));
            render(&mut v, w, h, 1_000, 0.016);
            let mut v = LyricsView::default();
            v.reset(None, LyricsState::NoMeta);
            render(&mut v, w, h, 0, 0.016);
        }
    }

    #[test]
    fn background_is_theme_bg() {
        let mut v = view_with(timed(3));
        let buf = render(&mut v, 20, 9, 0, 0.016);
        assert_eq!(buf[(1, 1)].bg, theme().bg);
        assert_ne!(theme().bg, Color::Reset);
    }
}
