//! Quarter-block cover renderer: every cell shows the best-fitting glyph of
//! the Unicode Block Elements range (U+2580–U+259F) in two true colours.
//!
//! A cell can show exactly two colours, foreground and background, and the
//! glyph decides which part of the cell gets which. The candidates are the
//! full block, the four halves, the ten quadrant patterns and the fourteen
//! eighth blocks (see [`GLYPHS`]); with the fg/bg swap they cover all 16
//! 2 × 2 patterns and every horizontal or vertical split in eighths. The
//! shades `░ ▒ ▓` are left out on purpose: with 24-bit colour a uniform
//! fg/bg mix is just another solid colour, which `█` gives exactly.
//!
//! **Sampling.** Each cell is an 8 × 8 grid of sub-samples, each one the
//! mean of 2 × 2 sampler points (an area average, so downscaling does not
//! alias). Glyph shapes are 64-bit masks over that grid (bit `row * 8 +
//! col`, row 0 at the top) in cell-relative fractions; the box is
//! pixel-square already ([`super::fit_square`]), so the cell ratio does not
//! enter the masks.
//!
//! **Fitting.** For a mask `M` the colours with the least squared error are
//! fixed: fg = the mean of the sub-samples under `M`, bg = the mean of the
//! rest. The error is then the total sum of squares minus the between-group
//! term, `Σ|x|² − |S_in|²/n_in − |S_out|²/n_out`, so it needs only the sums
//! and counts per mask ([`fit_error`]). Every candidate is tried and the
//! smallest error wins; ties go to the earlier glyph in [`GLYPHS`], so a
//! uniform cell is `█` in its exact colour. The distance is luma-weighted
//! (Rec. 601: 0.299 R, 0.587 G, 0.114 B per channel's squared error), so
//! the split follows the brightness edges the eye sees first.
//!
//! **Empty samples** (outside the disc, inside its hole). A sub-sample is
//! empty when more than half of its points are. When more than half of a
//! cell's sub-samples are empty, the cell is left untouched (theme
//! background). Otherwise every empty point counts as the theme background
//! colour (passed in), so the disc edge is fitted against the colour it is
//! drawn on and comes out round. When one colour group consists of empty
//! sub-samples only, it is drawn as the theme background itself (`bg:
//! None`), using the complementary glyph if that puts it in the background.

use super::{Glyph, Rendered, Rgb, Sampler};

/// Sub-samples per axis in a cell.
const GRID: usize = 8;
/// Sampler points per axis in a sub-sample.
const SUPER: usize = 2;
/// All 64 sub-samples.
const FULL: u64 = u64::MAX;
/// Per-channel weights of the squared colour distance (Rec. 601 luma).
const WEIGHTS: [f64; 3] = [0.299, 0.587, 0.114];

/// The sub-samples with `col ∈ [c0, c1)` and `row ∈ [r0, r1)`, in eighths of
/// the cell (row 0 at the top).
const fn rect(c0: usize, c1: usize, r0: usize, r1: usize) -> u64 {
    let mut m = 0u64;
    let mut r = r0;
    while r < r1 {
        let mut c = c0;
        while c < c1 {
            m |= 1 << (r * GRID + c);
            c += 1;
        }
        r += 1;
    }
    m
}

/// Lower `k` eighths of the cell.
const fn lower(k: usize) -> u64 {
    rect(0, GRID, GRID - k, GRID)
}

/// Left `k` eighths of the cell.
const fn left(k: usize) -> u64 {
    rect(0, k, 0, GRID)
}

const UL: u64 = rect(0, 4, 0, 4);
const UR: u64 = rect(4, 8, 0, 4);
const LL: u64 = rect(0, 4, 4, 8);
const LR: u64 = rect(4, 8, 4, 8);

/// Candidate glyphs and the sub-samples their foreground covers, in
/// tie-break order: full block first (a uniform cell is a solid colour),
/// then halves, quadrants and eighths.
pub const GLYPHS: [(char, u64); 29] = [
    ('\u{2588}', FULL), // █
    // halves
    ('\u{2580}', UL | UR), // ▀
    ('\u{2584}', LL | LR), // ▄
    ('\u{258C}', UL | LL), // ▌
    ('\u{2590}', UR | LR), // ▐
    // quadrants
    ('\u{2596}', LL),           // ▖
    ('\u{2597}', LR),           // ▗
    ('\u{2598}', UL),           // ▘
    ('\u{259D}', UR),           // ▝
    ('\u{259A}', UL | LR),      // ▚
    ('\u{259E}', UR | LL),      // ▞
    ('\u{2599}', UL | LL | LR), // ▙
    ('\u{259B}', UL | UR | LL), // ▛
    ('\u{259C}', UL | UR | LR), // ▜
    ('\u{259F}', UR | LL | LR), // ▟
    // lower eighths
    ('\u{2581}', lower(1)), // ▁
    ('\u{2582}', lower(2)), // ▂
    ('\u{2583}', lower(3)), // ▃
    ('\u{2585}', lower(5)), // ▅
    ('\u{2586}', lower(6)), // ▆
    ('\u{2587}', lower(7)), // ▇
    // left eighths
    ('\u{258F}', left(1)), // ▏
    ('\u{258E}', left(2)), // ▎
    ('\u{258D}', left(3)), // ▍
    ('\u{258B}', left(5)), // ▋
    ('\u{258A}', left(6)), // ▊
    ('\u{2589}', left(7)), // ▉
    // upper and right one-eighth
    ('\u{2594}', rect(0, GRID, 0, 1)),           // ▔
    ('\u{2595}', rect(GRID - 1, GRID, 0, GRID)), // ▕
];

/// The glyph whose foreground is exactly `mask`, if there is one.
fn glyph_for(mask: u64) -> Option<char> {
    GLYPHS.iter().find(|(_, m)| *m == mask).map(|(c, _)| *c)
}

/// One cell's sub-samples: channel values as sums of [`SUPER`]² points
/// (`0..=1020`), and which of them are empty.
struct Cell {
    px: [[u32; 3]; GRID * GRID],
    empty: u64,
}

/// Luma-weighted least-squares error of splitting `cell` by `mask`, from
/// sums and counts (see the module docs). An empty group adds nothing.
///
/// `total` and `sq` are the cell's per-channel sums and sums of squares.
/// The error is formed per channel before weighting, so a channel whose
/// groups are uniform gives exactly 0 (sums and squares are integers, exact
/// in `f64`) and a uniform cell ties on every mask.
fn fit_error(cell: &Cell, mask: u64, total: &[u64; 3], sq: &[f64; 3]) -> f64 {
    let n_in = mask.count_ones() as f64;
    let n_out = (GRID * GRID) as f64 - n_in;
    let s_in = group_sum(cell, mask);
    let mut err = 0.0;
    for ch in 0..3 {
        let a = s_in[ch] as f64;
        let b = (total[ch] - s_in[ch]) as f64;
        let mut t = 0.0;
        if n_in > 0.0 {
            t += a * a / n_in;
        }
        if n_out > 0.0 {
            t += b * b / n_out;
        }
        err += WEIGHTS[ch] * (sq[ch] - t);
    }
    err
}

/// Channel sums of the sub-samples under `mask`.
fn group_sum(cell: &Cell, mask: u64) -> [u64; 3] {
    let mut s = [0u64; 3];
    let mut m = mask;
    while m != 0 {
        let i = m.trailing_zeros() as usize;
        m &= m - 1;
        for (acc, v) in s.iter_mut().zip(cell.px[i]) {
            *acc += v as u64;
        }
    }
    s
}

/// The mean colour of `n` sub-samples whose channel sums are `s`.
fn mean(s: [u64; 3], n: u64) -> Rgb {
    let d = n * (SUPER * SUPER) as u64;
    s.map(|v| ((v + d / 2) / d) as u8)
}

/// Per-channel sums and sums of squares of all sub-samples.
fn moments(cell: &Cell) -> ([u64; 3], [f64; 3]) {
    let mut total = [0u64; 3];
    let mut sq = [0u64; 3];
    for p in &cell.px {
        for ch in 0..3 {
            let v = p[ch] as u64;
            total[ch] += v;
            sq[ch] += v * v;
        }
    }
    (total, sq.map(|v| v as f64))
}

/// The best glyph for `cell`, or `None` when more than half of it is empty.
fn fit(cell: &Cell) -> Option<Glyph> {
    if cell.empty.count_ones() as usize * 2 > GRID * GRID {
        return None;
    }
    let (total, sq) = moments(cell);
    let mut best = (f64::INFINITY, '\u{2588}', FULL);
    for &(ch, mask) in &GLYPHS {
        let e = fit_error(cell, mask, &total, &sq);
        if e < best.0 {
            best = (e, ch, mask);
        }
    }
    let (_, mut ch, mut mask) = best;
    // Keep an all-empty group in the background, where it is drawn as the
    // theme background itself.
    let fg_empty = mask & !cell.empty == 0;
    if fg_empty {
        if let Some(inv) = glyph_for(!mask) {
            ch = inv;
            mask = !mask;
        }
    }
    let s_in = group_sum(cell, mask);
    let n_in = mask.count_ones() as u64;
    let fg = mean(s_in, n_in);
    let n_out = (GRID * GRID) as u64 - n_in;
    let bg_empty = !mask & !cell.empty == 0;
    let bg = if n_out == 0 || bg_empty {
        None
    } else {
        let s_out = [0, 1, 2].map(|c| total[c] - s_in[c]);
        Some(mean(s_out, n_out))
    };
    Some(Glyph { ch, fg, bg })
}

/// Cells per worker below which [`render`] stays on the calling thread.
const CELLS_PER_THREAD: usize = 256;
/// Most worker threads [`render`] uses.
const MAX_THREADS: usize = 8;

/// Render `width × height` cells. Cell `(c, r)` covers `x ∈ [c/w, (c+1)/w)`
/// and `y ∈ [r/h, (r+1)/h)`; `bg` is the theme background, which empty
/// sampler points count as (see the module docs).
///
/// Each cell reads 256 sampler points, so a large box is split into bands
/// of rows rendered on scoped worker threads; the result does not depend
/// on the split.
pub fn render(sampler: &(dyn Sampler + Sync), width: u16, height: u16, bg: Rgb) -> Rendered {
    let mut out = Rendered::empty(width, height);
    if width == 0 || height == 0 {
        return out;
    }
    let (w, h) = (width as usize, height as usize);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = cores.min(MAX_THREADS).min(w * h / CELLS_PER_THREAD).max(1);
    if threads == 1 {
        render_rows(sampler, w, h, 0, &mut out.cells, bg);
        return out;
    }
    let rows_per_band = h.div_ceil(threads);
    std::thread::scope(|scope| {
        for (band, cells) in out.cells.chunks_mut(rows_per_band * w).enumerate() {
            scope.spawn(move || render_rows(sampler, w, h, band * rows_per_band, cells, bg));
        }
    });
    out
}

/// Fill `cells` (whole rows, row-major) starting at row `first` of a
/// `w × h` box.
fn render_rows(
    sampler: &dyn Sampler,
    w: usize,
    h: usize,
    first: usize,
    cells: &mut [Option<Glyph>],
    bg: Rgb,
) {
    let n = (GRID * SUPER) as f32;
    // Point offsets inside a cell, shared by all cells.
    let offs: [f32; GRID * SUPER] = std::array::from_fn(|i| (i as f32 + 0.5) / n);
    let mut cell = Cell {
        px: [[0; 3]; GRID * GRID],
        empty: 0,
    };
    for (k, slot) in cells.iter_mut().enumerate() {
        let (r, c) = (first + k / w, k % w);
        cell.empty = 0;
        for gy in 0..GRID {
            for gx in 0..GRID {
                let mut acc = [0u32; 3];
                let mut missing = 0;
                for sy in 0..SUPER {
                    let y = (r as f32 + offs[gy * SUPER + sy]) / h as f32;
                    for sx in 0..SUPER {
                        let x = (c as f32 + offs[gx * SUPER + sx]) / w as f32;
                        let rgb = sampler.sample(x, y).unwrap_or_else(|| {
                            missing += 1;
                            bg
                        });
                        for (a, v) in acc.iter_mut().zip(rgb) {
                            *a += v as u32;
                        }
                    }
                }
                let i = gy * GRID + gx;
                cell.px[i] = acc;
                if missing * 2 > SUPER * SUPER {
                    cell.empty |= 1 << i;
                }
            }
        }
        *slot = fit(&cell);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgb = [255, 0, 0];
    const BLUE: Rgb = [0, 0, 255];
    const BG: Rgb = [7, 8, 9];

    fn one(s: impl Fn(f32, f32) -> Option<Rgb> + Sync) -> Glyph {
        render(&s, 1, 1, BG).get(0, 0).expect("cell drawn")
    }

    /// The shape of `ch` at sub-sample `(col, row)`, derived from the
    /// Unicode names rather than from the mask constants.
    fn shape(ch: char, col: usize, row: usize) -> bool {
        let cp = ch as u32;
        let (top, l) = (row < 4, col < 4);
        match cp {
            0x2588 => true,
            0x2580 => top,
            0x2594 => row == 0,
            0x2595 => col == 7,
            0x2590 => !l,
            // LOWER ONE EIGHTH .. LOWER SEVEN EIGHTHS (and LOWER HALF)
            0x2581..=0x2587 => row >= 8 - (cp - 0x2580) as usize,
            // LEFT SEVEN EIGHTHS .. LEFT ONE EIGHTH (and LEFT HALF)
            0x2589..=0x258F => col < 8 - (cp - 0x2588) as usize,
            0x2596 => !top && l,
            0x2597 => !top && !l,
            0x2598 => top && l,
            0x259D => top && !l,
            0x259A => top == l,
            0x259E => top != l,
            0x2599 => !(top && !l),
            0x259B => !(!top && !l),
            0x259C => !(!top && l),
            0x259F => !(top && l),
            _ => panic!("unexpected glyph {ch:?}"),
        }
    }

    #[test]
    fn every_mask_matches_its_glyph_shape() {
        for &(ch, mask) in &GLYPHS {
            for row in 0..GRID {
                for col in 0..GRID {
                    let bit = mask >> (row * GRID + col) & 1 == 1;
                    assert_eq!(bit, shape(ch, col, row), "{ch:?} at ({col},{row})");
                }
            }
        }
        // All distinct, and no shades.
        for (i, a) in GLYPHS.iter().enumerate() {
            for b in &GLYPHS[i + 1..] {
                assert_ne!(a.1, b.1, "{:?} and {:?}", a.0, b.0);
            }
            assert!(!matches!(a.0, '\u{2591}'..='\u{2593}'));
        }
    }

    #[test]
    fn with_the_swap_all_sixteen_quadrant_patterns_are_covered() {
        let quads = [UL, UR, LL, LR];
        for p in 1u32..15 {
            let m = (0..4)
                .filter(|q| p >> q & 1 == 1)
                .fold(0, |m, q| m | quads[q]);
            assert!(glyph_for(m).is_some() || glyph_for(!m).is_some(), "{p:04b}");
        }
    }

    #[test]
    fn an_exact_quadrant_pattern_picks_that_quadrant() {
        // Upper-right quadrant red, the rest blue: ▝.
        let g = one(|x, y| Some(if x >= 0.5 && y < 0.5 { RED } else { BLUE }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{259D}', RED, Some(BLUE)));
        // Diagonal: ▚.
        let g = one(|x, y| Some(if (x < 0.5) == (y < 0.5) { RED } else { BLUE }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{259A}', RED, Some(BLUE)));
        // Three quadrants: ▟ and ▘ tie (one is the other swapped); the
        // earlier glyph in the list, ▘, wins.
        let g = one(|x, y| Some(if x < 0.5 && y < 0.5 { BLUE } else { RED }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2598}', BLUE, Some(RED)));
    }

    #[test]
    fn eighth_splits_pick_the_eighth_blocks() {
        let g = one(|_x, y| Some(if y >= 5.0 / 8.0 { RED } else { BLUE }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2583}', RED, Some(BLUE)));
        let g = one(|x, _y| Some(if x < 3.0 / 8.0 { RED } else { BLUE }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{258D}', RED, Some(BLUE)));
    }

    #[test]
    fn a_uniform_cell_is_a_full_block_in_its_exact_colour() {
        for c in [[0, 0, 0], [255, 255, 255], [17, 200, 99]] {
            let g = one(|_x, _y| Some(c));
            assert_eq!((g.ch, g.fg, g.bg), ('\u{2588}', c, None));
        }
    }

    #[test]
    fn inverse_patterns_work_through_the_swap() {
        // Upper 3/8 red, lower 5/8 blue: no "upper 3/8" glyph, so ▅ with
        // blue in front of red.
        let g = one(|_x, y| Some(if y < 3.0 / 8.0 { RED } else { BLUE }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2585}', BLUE, Some(RED)));
        // Right 6/8 red: ▎ (left 2/8) with blue in front.
        let g = one(|x, _y| Some(if x >= 2.0 / 8.0 { RED } else { BLUE }));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{258E}', BLUE, Some(RED)));
    }

    /// A small deterministic generator for the random cells.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
    }

    #[test]
    fn closed_form_error_equals_a_brute_force_reference() {
        let mut rng = Lcg(42);
        for _ in 0..50 {
            let mut cell = Cell {
                px: [[0; 3]; GRID * GRID],
                empty: 0,
            };
            for p in cell.px.iter_mut() {
                *p = [0; 3].map(|_| rng.next() % 1021);
            }
            let (total, sq) = moments(&cell);
            for &(ch, mask) in &GLYPHS {
                // Reference: the group means, then every sample's distance.
                let mut sums = [[0f64; 3]; 2];
                let mut counts = [0f64; 2];
                for (i, p) in cell.px.iter().enumerate() {
                    let g = (mask >> i & 1) as usize;
                    counts[g] += 1.0;
                    for c in 0..3 {
                        sums[g][c] += p[c] as f64;
                    }
                }
                let mut reference = 0.0;
                for (i, p) in cell.px.iter().enumerate() {
                    let g = (mask >> i & 1) as usize;
                    for c in 0..3 {
                        let d = p[c] as f64 - sums[g][c] / counts[g];
                        reference += WEIGHTS[c] * d * d;
                    }
                }
                let e = fit_error(&cell, mask, &total, &sq);
                assert!(
                    (e - reference).abs() <= 1e-6 * reference.max(1.0),
                    "{ch:?}: {e} vs {reference}"
                );
            }
        }
    }

    #[test]
    fn mostly_empty_cells_are_left_untouched() {
        // 5/8 of the cell empty.
        let s = |_x: f32, y: f32| (y >= 5.0 / 8.0).then_some(RED);
        assert!(render(&s, 1, 1, BG).get(0, 0).is_none());
        let none = |_x: f32, _y: f32| None;
        assert!(render(&none, 3, 3, BG).cells.iter().all(|c| c.is_none()));
    }

    #[test]
    fn empty_samples_count_as_the_theme_background() {
        // Upper 3/8 empty: fitted as a split against BG and drawn on the
        // theme background itself.
        let g = one(|_x, y| (y >= 3.0 / 8.0).then_some(RED));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2585}', RED, None));
        // Upper 1/8 empty: ▇ and ▔ tie; ▇ comes first and already has
        // the empty group behind it.
        let g = one(|_x, y| (y >= 1.0 / 8.0).then_some(BLUE));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2587}', BLUE, None));
        // Right 1/8 empty: ▕ (the empty part) loses the tie to ▉ anyway.
        let g = one(|x, _y| (x < 7.0 / 8.0).then_some(BLUE));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2589}', BLUE, None));
        // Lower 1/8 empty: only ▁ fits, and there is no upper-7/8 glyph to
        // swap to, so the empty part is drawn in front in the theme colour.
        let g = one(|_x, y| (y < 7.0 / 8.0).then_some(BLUE));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2581}', BG, Some(BLUE)));
        // Upper half empty with ▀ first in the list: swapped to ▄ so the
        // empty half is the background.
        let g = one(|_x, y| (y >= 0.5).then_some(RED));
        assert_eq!((g.ch, g.fg, g.bg), ('\u{2584}', RED, None));
        // Empty points really are BG in the fit: a BG-coloured picture with
        // an empty quadrant is one solid block.
        let g = one(|x, y| (!(x < 0.5 && y < 0.5)).then_some(BG));
        assert_eq!((g.ch, g.fg), ('\u{2588}', BG));
    }

    #[test]
    fn the_threaded_split_gives_the_same_picture() {
        let s = |x: f32, y: f32| {
            let (dx, dy) = (x - 0.5, y - 0.5);
            (dx * dx + dy * dy <= 0.25).then_some([(x * 255.0) as u8, (y * 255.0) as u8, 60])
        };
        let (w, h) = (61usize, 31usize);
        let threaded = render(&s, w as u16, h as u16, BG);
        let mut single = vec![None; w * h];
        render_rows(&s, w, h, 0, &mut single, BG);
        assert_eq!(threaded.cells, single);
    }

    #[test]
    fn render_has_the_requested_size() {
        let s = |_x: f32, _y: f32| Some(RED);
        for (w, h) in [(1u16, 1u16), (7, 3), (40, 20)] {
            let r = render(&s, w, h, BG);
            assert_eq!((r.width, r.height), (w, h));
            assert!(r.cells.iter().all(|c| c.is_some()));
        }
        assert!(render(&s, 0, 4, BG).cells.is_empty());
        assert!(render(&s, 4, 0, BG).cells.is_empty());
    }
}
