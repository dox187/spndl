//! The screen layout as a pure function (PLAN-layout2.md, "Round 3", "l
//! cycle", "Lyrics in the lower-left pane").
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
//!   show.

use ratatui::layout::Rect;

use crate::config::{CoverView, LyricsMode};
use crate::ui::viz::{VizKind, VU_HEIGHT};

/// Rows of the now-playing box (borders included).
pub const NOW_PLAYING_HEIGHT: u16 = 8;

/// Largest share of the lower-left pane (of its width side by side, of its
/// height stacked) the cover box may take next to a visualizer other than
/// VU: the visualizer always keeps the rest.
pub const COVER_MAX_SHARE: f64 = 0.5;

/// Least width (borders included) the visualizer needs beside the cover box.
pub const MIN_VIZ_WIDTH: u16 = 20;

/// Least height (borders included) the visualizer needs under a stacked
/// cover box (other than VU, which uses [`VU_HEIGHT`]).
pub const MIN_VIZ_HEIGHT: u16 = 6;

/// Least number of lyrics text rows (inside the border) for `Split`.
pub const MIN_SPLIT_LYRICS_ROWS: u16 = 7;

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
    /// An empty bordered pane (lower-left pane with nothing to show).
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

/// Whether the lower-left pane gets a cover box: whenever the cover is on,
/// whatever the visualizer (the cover disc visualizer included: c and v are
/// independent).
pub fn cover_box_shown(cover: CoverView) -> bool {
    cover.is_on()
}

/// Whether lyrics that are on go to the lower-left pane: it would otherwise
/// be empty (no cover box, visualizer off).
pub fn lyrics_in_lower(cover: CoverView, viz: VizKind) -> bool {
    !cover_box_shown(cover) && viz == VizKind::Off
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
        cover_box_shown(input.cover),
        input.viz,
        effective_ratio(input.cell_ratio),
    );
    out.cover = cover;
    out.visualizer = visualizer;
    out.empty = empty;
    out
}

/// The lower-left pane split into (cover box, visualizer, empty pane), per
/// PLAN-layout2.md "Round 3" (A = cover box, B = visualizer):
/// - A + VU: stacked. A is the largest pixel-square box that fits the pane
///   width and (pane height − [`VU_HEIGHT`]), centred horizontally; the VU
///   strip is directly under it at the full pane width. The stack is centred
///   vertically when rows are left over.
/// - A + another B: B always gets at least half the pane. Side by side, A
///   is the largest pixel-square in a column of at most
///   [`COVER_MAX_SHARE`] of the pane width, at the pane's top-left corner
///   (the rows under it stay empty), and B gets every other column at full
///   height; stacked, A is the largest
///   pixel-square in a band of at most [`COVER_MAX_SHARE`] of the pane
///   height, centred horizontally, and B gets every other row at full
///   width. The orientation with the bigger A wins (a tie goes side by
///   side). An orientation that leaves B fewer than [`MIN_VIZ_WIDTH`]
///   columns / [`MIN_VIZ_HEIGHT`] rows is not used; with neither usable,
///   A is shown alone (tiny panes).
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
        return match centred_square(pane, ratio) {
            Some(c) => (Some(c), None, None),
            None => (None, None, Some(pane)),
        };
    }

    if viz == VizKind::Vu {
        let Some((w, h)) = square(pane.width, pane.height.saturating_sub(VU_HEIGHT), ratio) else {
            return (None, Some(pane), None);
        };
        let top = pane.y + (pane.height - h - VU_HEIGHT) / 2;
        let cover = Rect::new(pane.x + (pane.width - w) / 2, top, w, h);
        let vu = Rect::new(pane.x, cover.bottom(), pane.width, VU_HEIGHT);
        return (Some(cover), Some(vu), None);
    }

    // Side by side: the cover at the top of a column of at most half the
    // pane width.
    let side = square(share(pane.width), pane.height, ratio)
        .filter(|&(w, _)| pane.width - w >= MIN_VIZ_WIDTH)
        .map(|(w, h)| {
            let cover = Rect::new(pane.x, pane.y, w, h);
            let viz = Rect::new(pane.x + w, pane.y, pane.width - w, pane.height);
            (cover, viz)
        });
    // Stacked: the cover in a band of at most half the pane height.
    let stacked = square(pane.width, share(pane.height), ratio)
        .filter(|&(_, h)| pane.height - h >= MIN_VIZ_HEIGHT)
        .map(|(w, h)| {
            let cover = Rect::new(pane.x + (pane.width - w) / 2, pane.y, w, h);
            let viz = Rect::new(pane.x, pane.y + h, pane.width, pane.height - h);
            (cover, viz)
        });
    let pick = match (side, stacked) {
        (Some(a), Some(b)) => Some(if b.0.height > a.0.height { b } else { a }),
        (a, b) => a.or(b),
    };
    match pick {
        Some((cover, viz)) => (Some(cover), Some(viz), None),
        None => match centred_square(pane, ratio) {
            Some(c) => (Some(c), None, None),
            None => (None, Some(pane), None),
        },
    }
}

/// [`COVER_MAX_SHARE`] of `len` cells, rounded down.
fn share(len: u16) -> u16 {
    (f64::from(len) * COVER_MAX_SHARE).floor() as u16
}

/// The largest pixel-square box centred in `pane`, if it has an inner row.
fn centred_square(pane: Rect, ratio: f64) -> Option<Rect> {
    let (w, h) = square(pane.width, pane.height, ratio)?;
    let x = pane.x + (pane.width - w) / 2;
    let y = pane.y + (pane.height - h) / 2;
    Some(Rect::new(x, y, w, h))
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
    fn the_cover_box_follows_the_cover_setting_only() {
        assert!(cover_box_shown(CoverView::Static));
        assert!(cover_box_shown(CoverView::Spin));
        assert!(!cover_box_shown(CoverView::Off));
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
        let a = cover_box_shown(input.cover);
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
        let pane = lower_rect(input, &p);
        match (p.cover, p.visualizer) {
            // VU: a full-width strip directly under a horizontally centred
            // cover, the stack centred vertically.
            (Some(c), Some(v)) if input.viz == VizKind::Vu => {
                assert_eq!(
                    (v.x, v.y, v.width, v.height),
                    (pane.x, c.bottom(), pane.width, VU_HEIGHT),
                    "{ctx}"
                );
                let (dl, dr) = (c.x - pane.x, pane.right() - c.right());
                assert!(dl.abs_diff(dr) <= 1, "{ctx}: cover {c:?} not centred");
                let (dt, db) = (c.y - pane.y, pane.bottom() - v.bottom());
                assert!(dt.abs_diff(db) <= 1, "{ctx}: stack not centred");
                assert_eq!(p.empty, None, "{ctx}");
            }
            // Any other visualizer keeps at least half the pane.
            (Some(c), Some(v)) => {
                if v.y == pane.y {
                    // Beside: the cover at the pane's top-left corner.
                    assert_eq!((c.x, c.y), (pane.x, pane.y), "{ctx}: cover {c:?}");
                    assert_eq!((v.x, v.right()), (c.right(), pane.right()), "{ctx}");
                    assert_eq!(v.height, pane.height, "{ctx}");
                    assert!(v.width * 2 >= pane.width, "{ctx}: {v:?} in {pane:?}");
                    assert!(v.width >= MIN_VIZ_WIDTH, "{ctx}");
                } else {
                    assert_eq!((v.y, v.bottom()), (c.bottom(), pane.bottom()), "{ctx}");
                    assert_eq!(v.width, pane.width, "{ctx}");
                    assert!(v.height * 2 >= pane.height, "{ctx}: {v:?} in {pane:?}");
                    assert!(v.height >= MIN_VIZ_HEIGHT, "{ctx}");
                }
            }
            _ => {}
        }
        p
    }

    /// The lower-left pane of a plan: the left column under now-playing.
    fn lower_rect(input: &LayoutInput, p: &LayoutPlan) -> Rect {
        let a = input.area;
        Rect::new(
            a.x,
            a.y + NOW_PLAYING_HEIGHT,
            p.now_playing.width,
            a.height - NOW_PLAYING_HEIGHT,
        )
    }

    fn with_ratio(mut i: LayoutInput, ratio: f64) -> LayoutInput {
        i.cell_ratio = ratio;
        i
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
    fn vu_strip_is_full_width_under_a_centred_cover() {
        for (w, h) in SIZES {
            for ratio in RATIOS {
                let i = with_ratio(
                    input(w, h, LyricsMode::Off, CoverView::Spin, VizKind::Vu),
                    ratio,
                );
                let p = check(&i);
                let pane = lower_rect(&i, &p);
                let c = p.cover.unwrap();
                // Largest square: limited by the height left over the VU,
                // or by the pane width.
                assert!(
                    c.height + VU_HEIGHT == pane.height || c.width + 3 > pane.width,
                    "{c:?} in {pane:?}"
                );
                assert_eq!(p.visualizer.unwrap().width, pane.width);
                assert_eq!(p.empty, None);
            }
        }
    }

    #[test]
    fn exact_layout_at_80x24() {
        // Pane: 46 × 15. Cover + VU: 10-row square (8 inner rows × 2 = 16
        // columns) centred, the VU strip below it at the full pane width.
        let i = input(80, 24, LyricsMode::Off, CoverView::Static, VizKind::Vu);
        let p = check(&i);
        assert_eq!(p.now_playing, Rect::new(0, 0, 46, 8));
        assert_eq!(p.tracks, Some(Rect::new(46, 0, 34, 23)));
        assert_eq!(p.cover, Some(Rect::new(14, 8, 18, 10)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 18, 46, 5)));
        assert_eq!(p.empty, None);

        // Spectrum: a 23-column cover column holds a 22 × 12 cover (stacked
        // would only give 7 rows), at the top; the spectrum gets the
        // other 24 columns, more than half.
        let p = check(&input(
            80,
            24,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 22, 12)));
        assert_eq!(p.visualizer, Some(Rect::new(22, 8, 24, 15)));

        // Ratio 2.3: 19 inner columns over 8 rows for the VU stack; 21 × 9
        // inner beside the spectrum.
        let p = check(&with_ratio(i, 2.3));
        assert_eq!(p.cover, Some(Rect::new(13, 8, 20, 10)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 18, 46, 5)));
        let p = check(&with_ratio(
            input(
                80,
                24,
                LyricsMode::Off,
                CoverView::Static,
                VizKind::Spectrum,
            ),
            2.3,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 23, 11)));
        assert_eq!(p.visualizer, Some(Rect::new(23, 8, 23, 15)));
    }

    #[test]
    fn exact_layout_at_120x40() {
        // Pane: 86 × 31. The cover column is 43 wide: 20 inner rows × 2 =
        // 40 columns (+ borders), at the top; the spectrum gets 44.
        let i = input(
            120,
            40,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
        );
        let p = check(&i);
        assert_eq!(p.cover, Some(Rect::new(0, 8, 42, 22)));
        assert_eq!(p.visualizer, Some(Rect::new(42, 8, 44, 31)));
        // Ratio 2.3: 17 inner rows, round(17 × 2.3) = 39 columns.
        let p = check(&with_ratio(i, 2.3));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 41, 19)));
        assert_eq!(p.visualizer, Some(Rect::new(41, 8, 45, 31)));
    }

    #[test]
    fn acceptance_140x45_lyrics_split_puts_the_spectrum_beside() {
        for ratio in RATIOS {
            let i = with_ratio(
                input(
                    140,
                    45,
                    LyricsMode::Split,
                    CoverView::Static,
                    VizKind::Spectrum,
                ),
                ratio,
            );
            let p = check(&i);
            let pane = lower_rect(&i, &p);
            assert_eq!(pane, Rect::new(0, 8, 84, 36));
            let (c, v) = (p.cover.unwrap(), p.visualizer.unwrap());
            // Side by side, the cover at most half, the spectrum the rest.
            assert_eq!(v.y, pane.y);
            assert_eq!(v.height, pane.height);
            assert!(c.width <= pane.width / 2, "{c:?}");
            assert!(v.width >= pane.width / 2, "{v:?}");
            assert_eq!(c.width + v.width, pane.width);
            // The cover sits at the pane's top-left corner.
            assert_eq!((c.x, c.y), (pane.x, pane.y), "{c:?}");
        }
        let p = check(&input(
            140,
            45,
            LyricsMode::Split,
            CoverView::Static,
            VizKind::Spectrum,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 42, 22)));
        assert_eq!(p.visualizer, Some(Rect::new(42, 8, 42, 36)));
    }

    #[test]
    fn tall_narrow_window_stacks() {
        // 90 × 55: pane 56 × 46. Cover + VU: limited by the width (54
        // inner columns / 2 = 27 rows); the 34-row stack is centred.
        let p = check(&input(
            90,
            55,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Vu,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 14, 56, 29)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 43, 56, 5)));
        assert_eq!(p.empty, None);
        // Another visualizer: the cover band is at most 23 rows (21 inner
        // × 2 = 42 columns, centred); the scope gets the other 23 rows at
        // the full width.
        let i = input(90, 55, LyricsMode::Off, CoverView::Static, VizKind::Scope);
        let p = check(&i);
        assert_eq!(p.cover, Some(Rect::new(6, 8, 44, 23)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 31, 56, 23)));
        assert_eq!(p.empty, None);
        // Ratio 2.3: round(21 × 2.3) = 48 columns.
        let p = check(&with_ratio(i, 2.3));
        assert_eq!(p.cover, Some(Rect::new(3, 8, 50, 23)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 31, 56, 23)));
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
        // VU: a 16-row cover (14 inner → 28 columns) centred, the strip
        // under it across the whole pane.
        let p = check(&input(
            200,
            30,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Vu,
        ));
        assert_eq!(p.cover, Some(Rect::new(68, 8, 30, 16)));
        assert_eq!(p.visualizer, Some(Rect::new(0, 24, 166, 5)));
        assert_eq!(p.empty, None);
    }

    #[test]
    fn tiny_pane_shows_the_cover_alone() {
        // 30 × 10: beside leaves 16 columns, stacked leaves 5 rows.
        let pane = Rect::new(0, 0, 30, 10);
        let (c, v, e) = lower_pane(pane, true, VizKind::Spectrum, 2.0);
        assert_eq!(c, Some(Rect::new(6, 0, 18, 10)));
        assert_eq!((v, e), (None, None));
        // One more row: stacked gives the visualizer its 6 rows.
        let pane = Rect::new(0, 0, 30, 11);
        let (c, v, _) = lower_pane(pane, true, VizKind::Spectrum, 2.0);
        assert_eq!(c, Some(Rect::new(11, 0, 8, 5)));
        assert_eq!(v, Some(Rect::new(0, 5, 30, 6)));
    }

    #[test]
    fn visualizer_keeps_half_of_any_pane() {
        for w in 1..=120u16 {
            for h in 1..=60u16 {
                for ratio in RATIOS {
                    let pane = Rect::new(2, 3, w, h);
                    for viz in [VizKind::Spectrum, VizKind::CoverDisc, VizKind::Vu] {
                        let (c, v, e) = lower_pane(pane, true, viz, ratio);
                        let all: Vec<Rect> = [c, v, e].into_iter().flatten().collect();
                        for (k, r) in all.iter().enumerate() {
                            assert_eq!(r.intersection(pane), *r, "{pane:?} {viz:?}");
                            for o in &all[k + 1..] {
                                assert!(!r.intersects(*o), "{pane:?} {viz:?}");
                            }
                        }
                        if let Some(c) = c {
                            assert_pixel_square(c, ratio, &format!("{pane:?}"));
                        }
                        if let (Some(c), Some(v), false) = (c, v, viz == VizKind::Vu) {
                            let beside = v.y == pane.y && v.height == pane.height;
                            if beside {
                                assert!(v.width * 2 >= w && v.width >= MIN_VIZ_WIDTH);
                                assert_eq!(c.right(), v.x);
                                assert_eq!((c.x, c.y), (pane.x, pane.y));
                            } else {
                                assert!(v.height * 2 >= h && v.height >= MIN_VIZ_HEIGHT);
                                assert_eq!(c.bottom(), v.y);
                            }
                        }
                    }
                }
            }
        }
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
    fn static_cover_and_cover_disc_are_both_shown() {
        // Laid out like any other visualizer beside the cover.
        let p = check(&input(
            120,
            40,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::CoverDisc,
        ));
        assert_eq!(p.cover, Some(Rect::new(0, 8, 42, 22)));
        assert_eq!(p.visualizer, Some(Rect::new(42, 8, 44, 31)));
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
