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
//! - `empty` is the bordered pane when the lower-left pane has nothing to
//!   show, and also the rows left over below a stacked cover + VU (if at
//!   least three: a border and one row).

use ratatui::layout::Rect;

use crate::config::{CoverView, LyricsMode};
use crate::ui::viz::{VizKind, VU_HEIGHT};

/// Rows of the now-playing box (borders included).
pub const NOW_PLAYING_HEIGHT: u16 = 8;

/// Least width the visualizer needs to stay beside the cover box.
pub const MIN_VIZ_WIDTH: u16 = 20;

/// Least height (borders included) the visualizer keeps under a stacked
/// cover box (other than VU, which uses [`VU_HEIGHT`]).
pub const MIN_VIZ_HEIGHT: u16 = 8;

/// Least number of lyrics text rows (inside the border) for `Split`.
pub const MIN_SPLIT_LYRICS_ROWS: u16 = 7;

/// Least height of the empty pane under a stacked cover + VU: a border and
/// one row. Fewer left-over rows stay blank rather than drawing a bare line.
const MIN_EMPTY_HEIGHT: u16 = 3;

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

/// The layout of one frame (see the module docs for the contract).
///
/// - Right column: [`right_column_width`] wide, full height. The track list
///   fills it with the lyrics off or in the lower-left pane; the lyrics fill
///   it in `Full`; in `Split` the track list gets its rows plus borders and
///   the lyrics the rest (`Split` without room, per [`split_available`],
///   is drawn as `Full`).
/// - Left column: the now-playing box ([`NOW_PLAYING_HEIGHT`] rows) over
///   the lower-left pane, arranged by [`lower_pane`].
pub fn plan(input: &LayoutInput) -> LayoutPlan {
    let area = input.area;
    let lyrics_lower = input.lyrics.is_on() && lyrics_in_lower(input.cover, input.viz);
    let lyrics_right = input.lyrics.is_on() && !lyrics_lower;

    let right_w = right_column_width(area.width, lyrics_right).min(area.width);
    let left = Rect::new(area.x, area.y, area.width - right_w, area.height);
    let right = Rect::new(left.right(), area.y, right_w, area.height);
    let np_h = NOW_PLAYING_HEIGHT.min(left.height);
    let now_playing = Rect::new(left.x, left.y, left.width, np_h);
    let lower = Rect::new(left.x, left.y + np_h, left.width, left.height - np_h);

    let mut out = LayoutPlan {
        now_playing,
        ..LayoutPlan::default()
    };

    // Right column.
    if !lyrics_right {
        out.tracks = Some(right);
    } else if input.lyrics == LyricsMode::Split && split_available(area, input.tracks) {
        let want = u16::try_from(input.tracks)
            .unwrap_or(u16::MAX)
            .saturating_add(2);
        let room = right.height.saturating_sub(MIN_SPLIT_LYRICS_ROWS + 2);
        let list_h = want.min(room);
        out.tracks = Some(Rect::new(right.x, right.y, right.width, list_h));
        out.lyrics = Some(Rect::new(
            right.x,
            right.y + list_h,
            right.width,
            right.height - list_h,
        ));
        out.lyrics_placement = Some(LyricsPlacement::Right);
    } else {
        out.lyrics = Some(right);
        out.lyrics_placement = Some(LyricsPlacement::Right);
    }

    // Lower-left pane.
    if lower.is_empty() {
        return out;
    }
    if lyrics_lower {
        out.lyrics = Some(lower);
        out.lyrics_placement = Some(LyricsPlacement::Lower);
        return out;
    }
    let (cover, visualizer, empty) = lower_pane(
        lower,
        cover_box_shown(input.cover, input.viz),
        input.viz,
        effective_ratio(input.cell_ratio),
    );
    out.cover = cover;
    out.visualizer = visualizer;
    out.empty = empty;
    out
}

/// The lower-left pane split into (cover box, visualizer, empty pane), per
/// the plan's "Lower-left arrangement" (A = cover box, B = visualizer):
/// - A + VU: always stacked. A is the largest pixel-square box that leaves
///   [`VU_HEIGHT`] rows under it, at the pane's top left; the VU strip is as
///   wide as A, directly below it. Rows left over below go to `empty`.
/// - A + another B: side by side if the full-height square leaves at least
///   [`MIN_VIZ_WIDTH`] columns; otherwise A is a square limited by the pane
///   width and by (pane height − [`MIN_VIZ_HEIGHT`]), and B gets the rows
///   below it at the full pane width.
/// - Only A: a square, centred. Only B: the whole pane. Neither: `empty`.
///
/// A cover box that would have no inner row is dropped (tiny panes).
fn lower_pane(
    pane: Rect,
    cover_on: bool,
    viz: VizKind,
    ratio: f64,
) -> (Option<Rect>, Option<Rect>, Option<Rect>) {
    let viz_on = viz != VizKind::Off;
    if !cover_on {
        return if viz_on {
            (None, Some(pane), None)
        } else {
            (None, None, Some(pane))
        };
    }
    if !viz_on {
        return match square(pane.width, pane.height, ratio) {
            Some((w, h)) => {
                let x = pane.x + (pane.width - w) / 2;
                let y = pane.y + (pane.height - h) / 2;
                (Some(Rect::new(x, y, w, h)), None, None)
            }
            None => (None, None, Some(pane)),
        };
    }

    if viz == VizKind::Vu {
        let Some((w, h)) = square(pane.width, pane.height.saturating_sub(VU_HEIGHT), ratio) else {
            return (None, Some(pane), None);
        };
        let cover = Rect::new(pane.x, pane.y, w, h);
        let vu = Rect::new(pane.x, cover.bottom(), w, VU_HEIGHT);
        let rest = pane.bottom() - vu.bottom();
        let empty =
            (rest >= MIN_EMPTY_HEIGHT).then(|| Rect::new(pane.x, vu.bottom(), pane.width, rest));
        return (Some(cover), Some(vu), empty);
    }

    // Side by side: the square at the pane's full height.
    let full_w = inner_width(pane.height.saturating_sub(2), ratio).saturating_add(2);
    if pane.height > 2 && u32::from(pane.width) >= u32::from(full_w) + u32::from(MIN_VIZ_WIDTH) {
        let cover = Rect::new(pane.x, pane.y, full_w, pane.height);
        let viz = Rect::new(cover.right(), pane.y, pane.width - full_w, pane.height);
        return (Some(cover), Some(viz), None);
    }
    // Stacked: the visualizer keeps at least MIN_VIZ_HEIGHT rows below.
    let Some((w, h)) = square(
        pane.width,
        pane.height.saturating_sub(MIN_VIZ_HEIGHT),
        ratio,
    ) else {
        return (None, Some(pane), None);
    };
    let cover = Rect::new(pane.x, pane.y, w, h);
    let viz = Rect::new(pane.x, cover.bottom(), pane.width, pane.height - h);
    (Some(cover), Some(viz), None)
}

/// Inner width of a pixel-square box `inner_h` rows tall.
fn inner_width(inner_h: u16, ratio: f64) -> u16 {
    (f64::from(inner_h) * ratio)
        .round()
        .min(f64::from(u16::MAX)) as u16
}

/// The largest pixel-square box (outer size, borders included) that fits in
/// `max_w` × `max_h`, or `None` if it would have no inner row.
fn square(max_w: u16, max_h: u16, ratio: f64) -> Option<(u16, u16)> {
    let room_w = max_w.saturating_sub(2);
    let by_width = (f64::from(room_w) / ratio).floor().min(f64::from(u16::MAX)) as u16;
    let inner_h = max_h.saturating_sub(2).min(by_width);
    if inner_h == 0 {
        return None;
    }
    let inner_w = inner_width(inner_h, ratio).min(room_w);
    if inner_w == 0 {
        return None;
    }
    Some((inner_w + 2, inner_h + 2))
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

    /// The four test terminals (width × height), minus the status line.
    const SIZES: [(u16, u16); 4] = [(80, 24), (120, 40), (90, 55), (200, 30)];
    const COVERS: [CoverView; 3] = [CoverView::Static, CoverView::Spin, CoverView::Off];
    const VIZ: [VizKind; 4] = [
        VizKind::Vu,
        VizKind::Spectrum,
        VizKind::CoverDisc,
        VizKind::Off,
    ];
    const LYRICS: [LyricsMode; 3] = [LyricsMode::Off, LyricsMode::Split, LyricsMode::Full];
    const RATIOS: [f64; 2] = [2.0, 2.3];

    fn input(w: u16, h: u16, lyrics: LyricsMode, cover: CoverView, viz: VizKind) -> LayoutInput {
        LayoutInput {
            area: Rect::new(0, 0, w, h - 1),
            lyrics,
            cover,
            viz,
            tracks: 12,
            cell_ratio: 2.0,
        }
    }

    fn rects(p: &LayoutPlan) -> Vec<(&'static str, Rect)> {
        [
            ("now_playing", Some(p.now_playing)),
            ("tracks", p.tracks),
            ("lyrics", p.lyrics),
            ("cover", p.cover),
            ("visualizer", p.visualizer),
            ("empty", p.empty),
        ]
        .into_iter()
        .filter_map(|(n, r)| r.map(|r| (n, r)))
        .collect()
    }

    fn assert_pixel_square(r: Rect, ratio: f64, ctx: &str) {
        let inner_w = f64::from(r.width - 2);
        let inner_h = f64::from(r.height - 2);
        assert!(inner_h >= 1.0, "{ctx}: cover {r:?} has no inner row");
        assert!(
            (inner_w - inner_h * ratio).abs() <= 0.5 + 1e-9,
            "{ctx}: cover {r:?} not pixel-square at {ratio}"
        );
    }

    /// Checks the whole contract for one input.
    fn check(input: &LayoutInput) -> LayoutPlan {
        let p = plan(input);
        let ctx = format!("{input:?}");
        let all = rects(&p);
        for (name, r) in &all {
            assert!(!r.is_empty(), "{ctx}: {name} {r:?} is empty");
            assert_eq!(
                r.intersection(input.area),
                *r,
                "{ctx}: {name} {r:?} leaves the area"
            );
        }
        for (i, (a, ra)) in all.iter().enumerate() {
            for (b, rb) in &all[i + 1..] {
                assert!(!ra.intersects(*rb), "{ctx}: {a} {ra:?} overlaps {b} {rb:?}");
            }
        }
        assert_eq!(p.lyrics.is_some(), p.lyrics_placement.is_some(), "{ctx}");
        assert_eq!(p.lyrics.is_some(), input.lyrics.is_on(), "{ctx}");
        if p.tracks.is_none() {
            assert_eq!(p.lyrics_placement, Some(LyricsPlacement::Right), "{ctx}");
        }
        let ratio = effective_ratio(input.cell_ratio);
        if let Some(c) = p.cover {
            assert_pixel_square(c, ratio, &ctx);
        }
        // Panes shown exactly as the settings say (the test sizes are big
        // enough for every pane).
        let a = cover_box_shown(input.cover, input.viz);
        let b = input.viz != VizKind::Off;
        assert_eq!(p.cover.is_some(), a, "{ctx}");
        assert_eq!(p.visualizer.is_some(), b, "{ctx}");
        let lower = lyrics_in_lower(input.cover, input.viz) && input.lyrics.is_on();
        assert_eq!(
            p.lyrics_placement == Some(LyricsPlacement::Lower),
            lower,
            "{ctx}"
        );
        if !a && !b && !input.lyrics.is_on() {
            assert!(
                p.empty.is_some(),
                "{ctx}: nothing to show needs the empty pane"
            );
        }
        // The right column is the full height, at the width the plan says.
        let right_w = right_column_width(input.area.width, input.lyrics.is_on() && !lower);
        for r in [p.tracks, p.lyrics.filter(|_| !lower)]
            .into_iter()
            .flatten()
        {
            assert_eq!(r.right(), input.area.right(), "{ctx}");
            assert_eq!(r.width, right_w, "{ctx}");
        }
        assert_eq!(p.now_playing.height, NOW_PLAYING_HEIGHT, "{ctx}");
        assert_eq!(p.now_playing.width, input.area.width - right_w, "{ctx}");
        // VU directly under the cover, as wide as it, left-aligned.
        if let (Some(c), Some(v), VizKind::Vu) = (p.cover, p.visualizer, input.viz) {
            assert_eq!(
                (v.x, v.y, v.width, v.height),
                (c.x, c.bottom(), c.width, VU_HEIGHT),
                "{ctx}"
            );
        }
        p
    }

    #[test]
    fn every_combination_keeps_the_contract() {
        for (w, h) in SIZES {
            for cover in COVERS {
                for viz in VIZ {
                    for lyrics in LYRICS {
                        for ratio in RATIOS {
                            for tracks in [1, 12, 40] {
                                let mut i = input(w, h, lyrics, cover, viz);
                                i.cell_ratio = ratio;
                                i.tracks = tracks;
                                check(&i);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn lower_left_pane_is_fully_used_when_one_pane_fills_it() {
        for (w, h) in SIZES {
            for lyrics in LYRICS {
                // Only the visualizer: the whole pane.
                let p = check(&input(w, h, lyrics, CoverView::Off, VizKind::Spectrum));
                let v = p.visualizer.unwrap();
                assert_eq!(v.y, NOW_PLAYING_HEIGHT);
                assert_eq!(v.bottom(), h - 1);
                assert_eq!(v.width, p.now_playing.width);
                // Neither, lyrics off: the empty pane is the whole pane.
                if lyrics == LyricsMode::Off {
                    let p = check(&input(w, h, lyrics, CoverView::Off, VizKind::Off));
                    assert_eq!(p.empty.unwrap(), v);
                }
            }
        }
    }

    #[test]
    fn cover_alone_is_a_centred_square() {
        for (w, h) in SIZES {
            for ratio in RATIOS {
                let mut i = input(w, h, LyricsMode::Off, CoverView::Static, VizKind::Off);
                i.cell_ratio = ratio;
                let p = check(&i);
                let c = p.cover.unwrap();
                let pane = Rect::new(
                    0,
                    NOW_PLAYING_HEIGHT,
                    p.now_playing.width,
                    h - 1 - NOW_PLAYING_HEIGHT,
                );
                // As large as fits: touches the pane on one axis.
                assert!(
                    c.width + 1 >= pane.width || c.height == pane.height,
                    "{c:?} in {pane:?}"
                );
                // Centred (within a cell of rounding).
                let dl = c.x - pane.x;
                let dr = pane.right() - c.right();
                assert!(dl.abs_diff(dr) <= 1, "{c:?} in {pane:?}");
                let dt = c.y - pane.y;
                let db = pane.bottom() - c.bottom();
                assert!(dt.abs_diff(db) <= 1, "{c:?} in {pane:?}");
                assert!(p.empty.is_none() && p.visualizer.is_none());
            }
        }
    }

    #[test]
    fn vu_is_always_stacked_under_the_cover() {
        for (w, h) in SIZES {
            for ratio in RATIOS {
                let mut i = input(w, h, LyricsMode::Off, CoverView::Spin, VizKind::Vu);
                i.cell_ratio = ratio;
                let p = check(&i);
                let c = p.cover.unwrap();
                let pane_h = h - 1 - NOW_PLAYING_HEIGHT;
                assert_eq!(c.y, NOW_PLAYING_HEIGHT);
                assert_eq!(c.x, 0);
                // Largest square: limited by the height left over the VU,
                // or by the pane width.
                assert!(
                    c.height + VU_HEIGHT == pane_h || c.width + 3 > p.now_playing.width,
                    "{c:?} at {w}x{h}"
                );
                // Left-over rows below go to the empty pane.
                let below = pane_h - c.height - VU_HEIGHT;
                assert_eq!(p.empty.is_some(), below >= MIN_EMPTY_HEIGHT);
            }
        }
    }

    #[test]
    fn exact_layout_at_80x24() {
        // Pane: 46 × 15. Cover + VU: 10-row square (8 inner rows × 2 = 16
        // columns), VU strip below.
        let p = check(&input(
            80,
            24,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Vu,
        ));
        assert_eq!(p.now_playing, Rect::new(0, 0, 46, 8));
        assert_eq!(p.tracks, Some(Rect::new(46, 0, 34, 23)));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 18, 10)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 18, 18, 5)));
        assert_eq!(p.empty, None);

        // Spectrum: the full-height square is 28 wide, leaving 18 < 20, so
        // stacked: the cover gets 15 - 8 = 7 rows, the spectrum the rest.
        let p = check(&input(
            80,
            24,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 12, 7)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 15, 46, 8)));
    }

    #[test]
    fn exact_layout_at_120x40() {
        // Pane: 86 × 31. Spectrum beside the full-height square: 29 inner
        // rows × 2 = 58 + 2 = 60 columns, 26 left for the visualizer.
        let p = check(&input(
            120,
            40,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 60, 31)));
        assert_eq!(p.visualizer, Some(Rect::new(60, 8, 26, 31)));
        // At ratio 2.3: round(29 × 2.3) = 67 + 2 = 69; 17 < 20 → stacked,
        // cover limited by 31 - 8 = 23 rows (21 inner, 48 columns + 2).
        let mut i = input(
            120,
            40,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
        );
        i.cell_ratio = 2.3;
        let p = check(&i);
        assert_eq!(p.cover, Some(Rect::new(0, 8, 50, 23)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 31, 86, 8)));
    }

    #[test]
    fn tall_narrow_window_stacks_and_leaves_empty_rows() {
        // 90 × 55: pane 56 × 46. The cover is limited by the width: 54
        // inner columns / 2 = 27 rows.
        let p = check(&input(
            90,
            55,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Vu,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 56, 29)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 37, 56, 5)));
        assert_eq!(p.empty, Some(Rect::new(0, 42, 56, 12)));
        // Another visualizer gets every row under the cover.
        let p = check(&input(
            90,
            55,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Scope,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 56, 29)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 37, 56, 17)));
        assert_eq!(p.empty, None);
    }

    #[test]
    fn wide_short_window_puts_the_visualizer_beside() {
        // 200 × 30: pane 166 × 21, cover 19 inner rows → 38 + 2 columns.
        let p = check(&input(
            200,
            30,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 40, 21)));
        assert_eq!(p.visualizer, Some(Rect::new(40, 8, 126, 21)));
        // VU stays under it: 16 rows (14 inner → 28 columns).
        let p = check(&input(
            200,
            30,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Vu,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 30, 16)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 24, 30, 5)));
        assert_eq!(p.empty, None);
    }

    #[test]
    fn split_gives_the_tracks_their_rows_and_the_lyrics_the_rest() {
        let mut i = input(
            120,
            40,
            LyricsMode::Split,
            CoverView::Static,
            VizKind::Spectrum,
        );
        i.tracks = 12;
        let p = check(&i);
        let w = right_column_width(120, true);
        assert_eq!(p.tracks, Some(Rect::new(120 - w, 0, w, 14)));
        assert_eq!(p.lyrics, Some(Rect::new(120 - w, 14, w, 25)));
        assert_eq!(p.lyrics_placement, Some(LyricsPlacement::Right));
        assert!(p.tracks_and_lyrics());

        // Exactly 7 lyrics text rows left: still split.
        i.tracks = 39 - 9 - 2;
        let p = check(&i);
        assert_eq!(p.lyrics.unwrap().height, MIN_SPLIT_LYRICS_ROWS + 2);
        // One track more: no room, drawn as full.
        i.tracks += 1;
        let p = check(&i);
        assert_eq!(p.tracks, None);
        assert_eq!(p.lyrics.unwrap().height, 39);
        assert!(!p.tracks_and_lyrics());
    }

    #[test]
    fn full_lyrics_take_the_right_column() {
        let p = check(&input(
            120,
            40,
            LyricsMode::Full,
            CoverView::Static,
            VizKind::Vu,
        ));
        let w = right_column_width(120, true);
        assert_eq!(p.tracks, None);
        assert_eq!(p.lyrics, Some(Rect::new(120 - w, 0, w, 39)));
        assert!(!p.tracks_and_lyrics());
    }

    #[test]
    fn lyrics_fill_an_otherwise_empty_lower_pane() {
        for lyrics in [LyricsMode::Split, LyricsMode::Full] {
            let p = check(&input(120, 40, lyrics, CoverView::Off, VizKind::Off));
            assert_eq!(p.lyrics_placement, Some(LyricsPlacement::Lower));
            assert_eq!(p.lyrics, Some(Rect::new(0, 8, 86, 31)));
            // The right column shows the full list at the track width.
            assert_eq!(p.tracks, Some(Rect::new(86, 0, 34, 39)));
            assert!(p.tracks_and_lyrics());
            assert!(p.empty.is_none() && p.cover.is_none() && p.visualizer.is_none());
        }
    }

    #[test]
    fn cover_disc_with_static_cover_hides_the_box() {
        let p = check(&input(
            120,
            40,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::CoverDisc,
        ));
        assert_eq!(p.cover, None);
        assert_eq!(p.visualizer, Some(Rect::new(0, 8, 86, 31)));
    }

    #[test]
    fn tiny_areas_do_not_panic_or_leave_the_area() {
        for w in [0, 1, 5, 19, 20, 30, 45] {
            for h in [0, 1, 3, 8, 9, 12, 14] {
                for cover in COVERS {
                    for viz in VIZ {
                        for lyrics in LYRICS {
                            let i = LayoutInput {
                                area: Rect::new(3, 2, w, h),
                                lyrics,
                                cover,
                                viz,
                                tracks: 4,
                                cell_ratio: f64::NAN,
                            };
                            let p = plan(&i);
                            let all = rects(&p);
                            for (name, r) in &all {
                                assert_eq!(r.intersection(i.area), *r, "{i:?}: {name}");
                            }
                            for (k, (a, ra)) in all.iter().enumerate() {
                                for (b, rb) in &all[k + 1..] {
                                    assert!(!ra.intersects(*rb), "{i:?}: {a} {b}");
                                }
                            }
                            if let Some(c) = p.cover {
                                assert_pixel_square(c, 2.0, &format!("{i:?}"));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn offset_areas_are_respected() {
        let mut i = input(120, 40, LyricsMode::Split, CoverView::Static, VizKind::Vu);
        i.area = Rect::new(5, 3, 120, 39);
        let p = check(&i);
        assert_eq!(p.now_playing.x, 5);
        assert_eq!(p.now_playing.y, 3);
        assert_eq!(p.cover.unwrap().y, 3 + NOW_PLAYING_HEIGHT);
    }
}
