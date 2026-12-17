//! The screen layout as a pure function (PLAN-layout2.md, "Lower-left
//! arrangement", "l cycle", "Lyrics in the lower-left pane").
//!
//! [`plan`] maps a [`LayoutInput`] (the main area, i.e. the terminal minus
//! the status line, plus the display settings) to a [`LayoutPlan`]: one
//! optional [`Rect`] per pane. Drawing (`ui::draw_main`) only renders what
//! the plan says; the app asks [`split_available`] and [`lyrics_in_lower`]
//! for the `l` cycle and [`LayoutPlan::tracks_and_lyrics`] for Tab.
//!
//! The screen:
//!
//! ```text
//! ┌ now playing ─────────────┐┌ right column ┐
//! │ NOW_PLAYING_HEIGHT rows  ││ tracks       │
//! └──────────────────────────┘│ (+ lyrics in │
//! ┌ lower-left pane ─────────┐│  split, or   │
//! │ cover box / visualizer / ││  lyrics only │
//! │ lyrics / empty pane      ││  in full)    │
//! └──────────────────────────┘└──────────────┘
//! ```
//!
//! Contract of the output (every implementation must keep it):
//! - Every `Some` rect lies inside `input.area`, and no two of them overlap.
//! - Every rect is an *outer* rect: the pane draws its own rounded border
//!   inside it.
//! - The cover box is pixel-square inside its border: with `ratio` =
//!   [`effective_ratio`]`(cell_ratio)`, inner width ≈ inner height × ratio
//!   (rounded, never more than the space allows).
//! - `lyrics_placement` is `Some` exactly when `lyrics` is `Some`.
//! - `tracks` is `None` only when the lyrics take the whole right column
//!   (`LyricsMode::Full`, right placement).
//! - At most one of `visualizer` / `empty` / lower-placed `lyrics` fills the
//!   lower-left pane's remaining space; `empty` is also used for rows left
//!   over below a stacked cover + VU.

// SKELETON: parts of the API are used only once the parallel parts land;
// remove this at integration.
#![allow(dead_code)]

use ratatui::layout::{Constraint, Layout, Rect};

use crate::config::{CoverView, LyricsMode};
use crate::ui::viz::VizKind;

/// Rows of the now-playing box (borders included).
pub const NOW_PLAYING_HEIGHT: u16 = 8;

/// Least width the visualizer needs to stay beside the cover box.
pub const MIN_VIZ_WIDTH: u16 = 20;

/// Least height (borders included) the visualizer keeps under a stacked
/// cover box (other than VU, which uses [`VU_HEIGHT`]).
pub const MIN_VIZ_HEIGHT: u16 = 8;

/// Least number of lyrics text rows (inside the border) for `Split`.
pub const MIN_SPLIT_LYRICS_ROWS: u16 = 7;

// The compact VU strip's outer height is `crate::ui::viz::VU_HEIGHT`
// (owned by the visualizer module, which draws to it).

/// Everything the layout depends on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LayoutInput {
    /// The main area: the terminal minus the status line.
    pub area: Rect,
    pub lyrics: LyricsMode,
    pub cover: CoverView,
    pub viz: VizKind,
    /// Rows the track list needs: every track of the disc, data tracks
    /// included (borders not counted).
    pub tracks: usize,
    /// Cell height / cell width (`ui::cover::cell_ratio`); anything not
    /// finite and positive means 2.0.
    pub cell_ratio: f64,
}

/// Where the lyrics pane is drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LyricsPlacement {
    /// In the right column: under the track list (`Split`) or the whole
    /// column (`Full`).
    Right,
    /// In the lower-left pane, because the cover box and the visualizer are
    /// both off. `Split` and `Full` mean the same here.
    Lower,
}

/// The panes of one frame; `None` means the pane is not drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LayoutPlan {
    pub now_playing: Rect,
    pub tracks: Option<Rect>,
    pub lyrics: Option<Rect>,
    pub lyrics_placement: Option<LyricsPlacement>,
    /// The cover box (static picture or spinning disc, by `CoverView`).
    pub cover: Option<Rect>,
    pub visualizer: Option<Rect>,
    /// An empty bordered pane (lower-left pane with nothing to show, or the
    /// rows left over below a stacked cover + VU).
    pub empty: Option<Rect>,
}

impl LayoutPlan {
    /// Both the track list and the lyrics are visible: Tab switches focus.
    pub fn tracks_and_lyrics(&self) -> bool {
        self.tracks.is_some() && self.lyrics.is_some()
    }
}

/// `cell_ratio` if usable, otherwise 2.0.
pub fn effective_ratio(cell_ratio: f64) -> f64 {
    if cell_ratio.is_finite() && cell_ratio > 0.0 {
        cell_ratio
    } else {
        2.0
    }
}

/// Whether the lower-left pane gets a cover box: the cover is on and the
/// visualizer is not the cover disc, which already shows the picture.
pub fn cover_box_shown(cover: CoverView, viz: VizKind) -> bool {
    cover.is_on() && viz != VizKind::CoverDisc
}

/// Whether lyrics that are on go to the lower-left pane: it would otherwise
/// be empty (no cover box, visualizer off).
pub fn lyrics_in_lower(cover: CoverView, viz: VizKind) -> bool {
    !cover_box_shown(cover, viz) && viz == VizKind::Off
}

/// Width of the right column. `lyrics_right`: lyrics are shown in it (split
/// or full). The track list alone gets 34 columns (a third on narrow
/// terminals); with lyrics about 40 % of the terminal, 34–64 columns. The
/// left column always keeps at least 20.
pub fn right_column_width(total: u16, lyrics_right: bool) -> u16 {
    let list = if total >= 72 { 34 } else { total / 3 };
    if !lyrics_right {
        return list;
    }
    let want = (u32::from(total) * 2 / 5).clamp(34, 64) as u16;
    want.min(total.saturating_sub(20)).max(list)
}

/// Whether `LyricsMode::Split` fits in the right column of the main area
/// `area`: below a track list of `tracks` rows (plus borders) at least
/// [`MIN_SPLIT_LYRICS_ROWS`] lyrics text rows (plus borders) must remain.
/// Only meaningful for the right placement (see [`lyrics_in_lower`]).
pub fn split_available(area: Rect, tracks: usize) -> bool {
    let list = u32::try_from(tracks).unwrap_or(u32::MAX).saturating_add(2);
    let need = list.saturating_add(u32::from(MIN_SPLIT_LYRICS_ROWS) + 2);
    u32::from(area.height) >= need
}

/// The layout of one frame.
///
/// SKELETON: returns the pre-round-2 layout (lyrics, split or full, replace
/// the track list; the cover box beside the visualizer or alone). The
/// layout part replaces the body per the plan.
pub fn plan(input: &LayoutInput) -> LayoutPlan {
    let area = input.area;
    let lyrics_on = input.lyrics.is_on();
    let right_w = right_column_width(area.width, lyrics_on);
    let [left, right] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(right_w)]).areas(area);
    let [np, lower] =
        Layout::vertical([Constraint::Length(NOW_PLAYING_HEIGHT), Constraint::Min(4)]).areas(left);

    let mut out = LayoutPlan {
        now_playing: np,
        ..LayoutPlan::default()
    };
    if lyrics_on {
        out.lyrics = Some(right);
        out.lyrics_placement = Some(LyricsPlacement::Right);
    } else {
        out.tracks = Some(right);
    }

    let viz_on = input.viz != VizKind::Off;
    let (cover, viz) = split_lower(
        lower,
        cover_box_shown(input.cover, input.viz),
        input.cell_ratio,
    );
    out.cover = cover;
    if viz_on {
        out.visualizer = viz;
    } else {
        out.empty = viz;
    }
    out
}

/// Pre-round-2 split of the lower-left pane into (cover box, rest). With
/// the cover off the rest is all of it. With the cover on, the box is as
/// wide as a square of the pane's inner height (plus borders); the rest sits
/// beside it if at least [`MIN_VIZ_WIDTH`] columns remain, otherwise the
/// cover takes the whole pane.
fn split_lower(area: Rect, cover_on: bool, cell_ratio: f64) -> (Option<Rect>, Option<Rect>) {
    if !cover_on {
        return (None, Some(area));
    }
    let ratio = effective_ratio(cell_ratio);
    let inner_h = area.height.saturating_sub(2);
    let want = (inner_h as f64 * ratio).round().min(u16::MAX as f64) as u16;
    let cover_w = want.saturating_add(2).min(area.width);
    if area.width - cover_w >= MIN_VIZ_WIDTH {
        let [c, v] =
            Layout::horizontal([Constraint::Length(cover_w), Constraint::Min(0)]).areas(area);
        (Some(c), Some(v))
    } else {
        (Some(area), None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_column_widths_follow_the_plan() {
        // The track list stays at 34 (a third on narrow terminals).
        assert_eq!(right_column_width(80, false), 34);
        assert_eq!(right_column_width(200, false), 34);
        assert_eq!(right_column_width(60, false), 20);
        // Lyrics: about 40 %, between 34 and 64 columns.
        assert_eq!(right_column_width(80, true), 34);
        assert_eq!(right_column_width(100, true), 40);
        assert_eq!(right_column_width(140, true), 56);
        assert_eq!(right_column_width(200, true), 64);
        assert_eq!(right_column_width(400, true), 64);
        // The left column always keeps at least 20.
        assert_eq!(right_column_width(50, true), 30);
        assert!(right_column_width(30, true) <= 10);
        assert_eq!(right_column_width(0, true), 0);
    }

    #[test]
    fn split_needs_seven_lyrics_rows_under_the_tracks() {
        // 10 tracks: 12 rows of list, 9 rows of lyrics pane (7 + borders).
        assert!(split_available(Rect::new(0, 0, 120, 21), 10));
        assert!(!split_available(Rect::new(0, 0, 120, 20), 10));
        assert!(!split_available(Rect::new(0, 0, 120, 40), usize::MAX));
    }

    #[test]
    fn lyrics_go_lower_only_when_the_pane_would_be_empty() {
        assert!(lyrics_in_lower(CoverView::Off, VizKind::Off));
        assert!(!lyrics_in_lower(CoverView::Static, VizKind::Off));
        assert!(!lyrics_in_lower(CoverView::Spin, VizKind::Off));
        assert!(!lyrics_in_lower(CoverView::Off, VizKind::Vu));
        assert!(!lyrics_in_lower(CoverView::Static, VizKind::CoverDisc));
    }

    #[test]
    fn the_cover_disc_hides_the_cover_box() {
        assert!(!cover_box_shown(CoverView::Static, VizKind::CoverDisc));
        assert!(!cover_box_shown(CoverView::Off, VizKind::Spectrum));
        for kind in [
            VizKind::Spectrum,
            VizKind::Vu,
            VizKind::Scope,
            VizKind::Discman,
            VizKind::Off,
        ] {
            assert!(cover_box_shown(CoverView::Static, kind), "{kind:?}");
            assert!(cover_box_shown(CoverView::Spin, kind), "{kind:?}");
        }
    }

    #[test]
    fn bad_cell_ratio_falls_back_to_two() {
        assert_eq!(effective_ratio(0.0), 2.0);
        assert_eq!(effective_ratio(f64::NAN), 2.0);
        assert_eq!(effective_ratio(-1.0), 2.0);
        assert_eq!(effective_ratio(2.3), 2.3);
    }

    #[test]
    fn skeleton_plan_keeps_panes_inside_the_area() {
        let input = LayoutInput {
            area: Rect::new(0, 0, 120, 39),
            lyrics: LyricsMode::Off,
            cover: CoverView::Static,
            viz: VizKind::Spectrum,
            tracks: 12,
            cell_ratio: 2.0,
        };
        let p = plan(&input);
        for r in [p.tracks, p.cover, p.visualizer].into_iter().flatten() {
            assert_eq!(r.intersection(input.area), r);
        }
        assert!(p.lyrics.is_none() && p.lyrics_placement.is_none());
    }
}
