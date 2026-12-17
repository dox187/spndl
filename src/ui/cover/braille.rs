//! Braille cover renderer (plan step C5): `2 × 4` samples per cell, contrast
//! stretch, dithering to one bit, cell = `U+2800 | bits`.

use super::ascii::luminance;
use super::{Glyph, Rendered, Rgb, Sampler};

/// Dot bit for sub-position `(x, y)`, `x` in `0..2`, `y` in `0..4`.
pub const DOT_BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

/// How grey levels become dots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Dither {
    /// Error diffusion: best for a still picture.
    #[default]
    FloydSteinberg,
    /// Ordered (Bayer 8x8) dithering: the threshold depends only on the
    /// sample position, so a moving picture does not crawl with a different
    /// dot noise on every frame. Used by the spinning disc.
    Ordered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Options {
    pub dither: Dither,
    /// Light theme: a dot marks a dark sample instead of a bright one.
    pub invert: bool,
}

/// The braille character for a dot mask.
pub fn cell_char(bits: u8) -> char {
    char::from_u32(0x2800 | bits as u32).unwrap_or(' ')
}

/// Dot mask for a `2 × 4` on/off pattern, `on[x][y]`.
pub fn bits_of(on: &[[bool; 4]; 2]) -> u8 {
    let mut bits = 0;
    for (x, col) in on.iter().enumerate() {
        for (y, &v) in col.iter().enumerate() {
            if v {
                bits |= DOT_BITS[x][y];
            }
        }
    }
    bits
}

/// Contrast stretch uses these percentiles of the sample luminances, so a
/// single outlier pixel cannot flatten the picture.
const STRETCH_LOW: f32 = 0.02;
const STRETCH_HIGH: f32 = 0.98;
/// Below this luminance span the picture is flat and is left unstretched
/// (stretching would blow noise up to full contrast).
const MIN_SPAN: f32 = 1.0 / 64.0;

/// Render `width x height` cells (`2*width x 4*height` samples).
///
/// The sample grid is read through `sampler` (dot `(dx, dy)` of cell `(c, r)`
/// at `((2c+dx+0.5)/(2w), (4r+dy+0.5)/(4h))`), its luminance is stretched to
/// the full range, dithered to one bit, and packed into `U+2800 | bits`. The
/// foreground is the mean colour of the cell's non-empty samples; a cell
/// without any non-empty sample is `None`. With `opts.invert` a dot marks a
/// dark sample (light themes).
pub fn render(sampler: &dyn Sampler, width: u16, height: u16, opts: Options) -> Rendered {
    let mut out = Rendered::empty(width, height);
    if width == 0 || height == 0 {
        return out;
    }
    let (w, h) = (width as usize, height as usize);
    let (sw, sh) = (2 * w, 4 * h);

    let mut samples: Vec<Option<Rgb>> = Vec::with_capacity(sw * sh);
    for sy in 0..sh {
        let y = (sy as f32 + 0.5) / sh as f32;
        for sx in 0..sw {
            let x = (sx as f32 + 0.5) / sw as f32;
            samples.push(sampler.sample(x, y));
        }
    }

    let mut level: Vec<Option<f32>> = samples.iter().map(|s| s.map(luminance)).collect();
    stretch(&mut level);
    if opts.invert {
        for v in level.iter_mut().flatten() {
            *v = 1.0 - *v;
        }
    }
    let dots = match opts.dither {
        Dither::FloydSteinberg => floyd_steinberg(&level, sw, sh),
        Dither::Ordered => ordered(&level, sw, sh),
    };

    for r in 0..h {
        for c in 0..w {
            let mut on = [[false; 4]; 2];
            let mut sum = [0u32; 3];
            let mut n = 0u32;
            for (dx, col) in on.iter_mut().enumerate() {
                for (dy, dot) in col.iter_mut().enumerate() {
                    let i = (4 * r + dy) * sw + 2 * c + dx;
                    if let Some(rgb) = samples[i] {
                        *dot = dots[i];
                        for (acc, ch) in sum.iter_mut().zip(rgb) {
                            *acc += ch as u32;
                        }
                        n += 1;
                    }
                }
            }
            if n == 0 {
                continue;
            }
            let fg: Rgb = [
                ((sum[0] + n / 2) / n) as u8,
                ((sum[1] + n / 2) / n) as u8,
                ((sum[2] + n / 2) / n) as u8,
            ];
            out.cells[r * w + c] = Some(Glyph {
                ch: cell_char(bits_of(&on)),
                fg,
                bg: None,
            });
        }
    }
    out
}

/// Linear stretch of the luminances to `0..=1` between two percentiles.
fn stretch(level: &mut [Option<f32>]) {
    let mut sorted: Vec<f32> = level.iter().flatten().copied().collect();
    if sorted.is_empty() {
        return;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f32| sorted[((sorted.len() - 1) as f32 * q).round() as usize];
    let (lo, hi) = (at(STRETCH_LOW), at(STRETCH_HIGH));
    if hi - lo < MIN_SPAN {
        return;
    }
    for v in level.iter_mut().flatten() {
        *v = ((*v - lo) / (hi - lo)).clamp(0.0, 1.0);
    }
}

/// 8x8 Bayer threshold matrix (values `0..64`).
const BAYER8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// Ordered dithering: a sample is on when its level exceeds the Bayer
/// threshold at its grid position. Empty samples are never set.
fn ordered(level: &[Option<f32>], sw: usize, sh: usize) -> Vec<bool> {
    let mut dots = vec![false; sw * sh];
    for y in 0..sh {
        for x in 0..sw {
            let i = y * sw + x;
            if let Some(v) = level[i] {
                let threshold = (BAYER8[y % 8][x % 8] as f32 + 0.5) / 64.0;
                dots[i] = v > threshold;
            }
        }
    }
    dots
}

/// Floyd-Steinberg error diffusion (serpentine scan, threshold 0.5).
/// Empty samples are never set and neither receive nor emit error.
fn floyd_steinberg(level: &[Option<f32>], sw: usize, sh: usize) -> Vec<bool> {
    let mut work: Vec<f32> = level.iter().map(|v| v.unwrap_or(0.0)).collect();
    let mut dots = vec![false; sw * sh];
    for y in 0..sh {
        let forward = y % 2 == 0;
        for step in 0..sw {
            let x = if forward { step } else { sw - 1 - step };
            let i = y * sw + x;
            if level[i].is_none() {
                continue;
            }
            let old = work[i];
            let on = old >= 0.5;
            dots[i] = on;
            let err = old - if on { 1.0 } else { 0.0 };
            let dir: isize = if forward { 1 } else { -1 };
            let mut spread = |dx: isize, dy: usize, k: f32| {
                let nx = x as isize + dx;
                let ny = y + dy;
                if nx < 0 || nx >= sw as isize || ny >= sh {
                    return;
                }
                let j = ny * sw + nx as usize;
                if level[j].is_some() {
                    work[j] += err * k;
                }
            };
            spread(dir, 0, 7.0 / 16.0);
            spread(-dir, 1, 3.0 / 16.0);
            spread(0, 1, 5.0 / 16.0);
            spread(dir, 1, 1.0 / 16.0);
        }
    }
    dots
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: Rgb = [255, 255, 255];
    const BLACK: Rgb = [0, 0, 0];

    fn opts(invert: bool) -> Options {
        Options {
            dither: Dither::FloydSteinberg,
            invert,
        }
    }

    /// Sampler for a 1x1-cell render: `lit[dx][dy]` picks white or black.
    fn pattern(lit: [[bool; 4]; 2]) -> impl Fn(f32, f32) -> Option<Rgb> {
        move |x, y| {
            let dx = (x * 2.0) as usize;
            let dy = (y * 4.0) as usize;
            Some(if lit[dx][dy] { WHITE } else { BLACK })
        }
    }

    fn one_cell(lit: [[bool; 4]; 2], invert: bool) -> Glyph {
        render(&pattern(lit), 1, 1, opts(invert)).cells[0].expect("filled cell")
    }

    #[test]
    fn dot_bits_are_the_braille_layout() {
        assert_eq!(
            DOT_BITS,
            [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]]
        );
        let mut all = 0u8;
        for col in DOT_BITS {
            for b in col {
                assert_eq!(all & b, 0, "bits must be distinct");
                all |= b;
            }
        }
        assert_eq!(all, 0xFF);
        assert_eq!(cell_char(0), '\u{2800}');
        assert_eq!(cell_char(0xFF), '\u{28FF}');
    }

    #[test]
    fn each_single_dot_lands_on_its_bit() {
        for dx in 0..2 {
            for dy in 0..4 {
                let mut lit = [[false; 4]; 2];
                lit[dx][dy] = true;
                let g = one_cell(lit, false);
                assert_eq!(g.ch, cell_char(DOT_BITS[dx][dy]), "dot ({dx},{dy})");
            }
        }
    }

    #[test]
    fn known_patterns() {
        let left = [[true; 4], [false; 4]];
        assert_eq!(one_cell(left, false).ch, '\u{2847}');
        let right = [[false; 4], [true; 4]];
        assert_eq!(one_cell(right, false).ch, '\u{28B8}');
        let top = [[true, true, false, false]; 2];
        assert_eq!(one_cell(top, false).ch, '\u{281B}');
        assert_eq!(one_cell([[true; 4]; 2], false).ch, '\u{28FF}');
    }

    #[test]
    fn invert_marks_dark_samples() {
        let lit = [[true; 4], [false; 4]];
        let g = one_cell(lit, true);
        assert_eq!(g.ch, cell_char(0x08 | 0x10 | 0x20 | 0x80));
    }

    #[test]
    fn flat_pictures_are_not_stretched() {
        let flat = |c: Rgb| move |_: f32, _: f32| Some(c);
        let white = render(&flat(WHITE), 1, 1, opts(false)).cells[0].unwrap();
        assert_eq!(white.ch, '\u{28FF}');
        let black = render(&flat(BLACK), 1, 1, opts(false)).cells[0].unwrap();
        assert_eq!(black.ch, '\u{2800}');
        // inverted: a dark flat picture is all dots
        let black = render(&flat(BLACK), 1, 1, opts(true)).cells[0].unwrap();
        assert_eq!(black.ch, '\u{28FF}');
    }

    #[test]
    fn contrast_stretch_uses_the_full_range() {
        // dim picture: dark grey left half, mid grey right half
        let s = |x: f32, _: f32| {
            Some(if x < 0.5 {
                [60, 60, 60]
            } else {
                [100, 100, 100]
            })
        };
        let r = render(&s, 2, 1, opts(false));
        assert_eq!(r.cells[0].unwrap().ch, '\u{2800}');
        assert_eq!(r.cells[1].unwrap().ch, '\u{28FF}');
    }

    #[test]
    fn foreground_is_the_mean_of_the_samples() {
        let s = |x: f32, _: f32| Some(if x < 0.5 { [200, 0, 0] } else { [0, 100, 50] });
        let g = render(&s, 1, 1, opts(false)).cells[0].unwrap();
        assert_eq!(g.fg, [100, 50, 25]);
    }

    #[test]
    fn empty_samples_leave_empty_cells() {
        // right cell is empty, left cell has colour
        let s = |x: f32, _: f32| if x < 0.5 { Some([10, 200, 30]) } else { None };
        let r = render(&s, 2, 1, opts(false));
        assert!(r.get(0, 0).is_some());
        assert!(r.get(1, 0).is_none());
        // a half-empty cell averages only its present samples and sets no
        // dot for the empty ones
        let s = |x: f32, _: f32| if x < 0.5 { Some(WHITE) } else { None };
        let g = render(&s, 1, 1, opts(false)).cells[0].unwrap();
        assert_eq!(g.fg, WHITE);
        assert_eq!(g.ch, '\u{2847}');
    }

    #[test]
    fn mid_grey_dithers_to_about_half_the_dots() {
        let flat = |_: f32, _: f32| Some([128, 128, 128]);
        // flat input is not stretched, so 128 stays mid grey
        let r = render(&flat, 8, 4, opts(false));
        let dots: u32 = r
            .cells
            .iter()
            .flatten()
            .map(|g| (g.ch as u32 & 0xFF).count_ones())
            .sum();
        let total = 8 * 4 * 8;
        assert!(
            (total * 2 / 5..=total * 3 / 5).contains(&dots),
            "{dots}/{total}"
        );
    }

    #[test]
    fn bayer_matrix_is_a_permutation_of_0_to_63() {
        let mut seen = [false; 64];
        for row in BAYER8 {
            for v in row {
                assert!(!seen[v as usize], "duplicate {v}");
                seen[v as usize] = true;
            }
        }
        assert!(seen.iter().all(|&b| b));
    }

    fn ordered_opts() -> Options {
        Options {
            dither: Dither::Ordered,
            invert: false,
        }
    }

    #[test]
    fn ordered_dither_is_position_only_and_deterministic() {
        let grad = |x: f32, y: f32| {
            let v = ((x * 0.7 + y * 0.3) * 255.0) as u8;
            Some([v, v, v])
        };
        let a = render(&grad, 6, 3, ordered_opts());
        let b = render(&grad, 6, 3, ordered_opts());
        assert_eq!(a, b);
    }

    #[test]
    fn ordered_dither_flat_levels() {
        let flat = |c: Rgb| move |_: f32, _: f32| Some(c);
        let white = render(&flat(WHITE), 2, 2, ordered_opts());
        assert!(white.cells.iter().flatten().all(|g| g.ch == '\u{28FF}'));
        let black = render(&flat(BLACK), 2, 2, ordered_opts());
        assert!(black.cells.iter().flatten().all(|g| g.ch == '\u{2800}'));
        // mid grey: about half of the dots
        let mid = render(&flat([128, 128, 128]), 8, 4, ordered_opts());
        let dots: u32 = mid
            .cells
            .iter()
            .flatten()
            .map(|g| (g.ch as u32 & 0xFF).count_ones())
            .sum();
        let total = 8 * 4 * 8;
        assert!(
            (total * 2 / 5..=total * 3 / 5).contains(&dots),
            "{dots}/{total}"
        );
    }

    #[test]
    fn ordered_dither_never_sets_empty_samples() {
        let s = |x: f32, _: f32| if x < 0.5 { Some(WHITE) } else { None };
        let g = render(&s, 1, 1, ordered_opts()).cells[0].unwrap();
        assert_eq!(g.ch, '\u{2847}');
    }

    #[test]
    fn zero_sized_boxes_are_fine() {
        let s = |_: f32, _: f32| Some(WHITE);
        assert_eq!(render(&s, 0, 3, opts(false)).cells.len(), 0);
        assert_eq!(render(&s, 3, 0, opts(false)).cells.len(), 0);
    }
}
