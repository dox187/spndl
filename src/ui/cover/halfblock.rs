//! Half-block cover renderer: every cell shows two vertically stacked
//! pixels. The upper half block `▀` is drawn in the top pixel's colour on
//! the bottom pixel's background, so a `w × h` box is a `w × 2h` picture in
//! 24-bit colour.
//!
//! The box is square in pixels (see [`super::fit_square`]) and the sampler
//! maps the unit square onto it, so the picture is not stretched at any cell
//! ratio; a half cell is `ratio / 2` cell widths tall, which is square at the
//! usual ratio of 2.

use super::{Glyph, Rendered, Rgb, Sampler};

/// Upper half block: foreground on top, background below.
pub const UPPER: char = '\u{2580}';
/// Lower half block: foreground below, background on top.
pub const LOWER: char = '\u{2584}';

/// Sub-samples per axis in each half cell. Their mean is the half cell's
/// colour (an area average, so downscaling does not alias).
const SUB: usize = 4;

/// The mean colour of the picture under the unit-square rectangle
/// `[x0, x1) × [y0, y1)`, or `None` when fewer than half of its sub-samples
/// are non-empty (outside the disc or inside its hole).
fn average(sampler: &dyn Sampler, x0: f32, x1: f32, y0: f32, y1: f32) -> Option<Rgb> {
    let mut sum = [0u32; 3];
    let mut n = 0u32;
    for j in 0..SUB {
        let y = y0 + (y1 - y0) * (j as f32 + 0.5) / SUB as f32;
        for i in 0..SUB {
            let x = x0 + (x1 - x0) * (i as f32 + 0.5) / SUB as f32;
            if let Some(rgb) = sampler.sample(x, y) {
                for (acc, ch) in sum.iter_mut().zip(rgb) {
                    *acc += ch as u32;
                }
                n += 1;
            }
        }
    }
    if n == 0 || (n as usize) * 2 < SUB * SUB {
        return None;
    }
    Some([
        ((sum[0] + n / 2) / n) as u8,
        ((sum[1] + n / 2) / n) as u8,
        ((sum[2] + n / 2) / n) as u8,
    ])
}

/// Render `width × height` cells (`width × 2*height` pixels).
///
/// Half cell `(c, half)` of row `r` covers `x ∈ [c/w, (c+1)/w)` and
/// `y ∈ [(2r+half)/(2h), (2r+half+1)/(2h))`. Both halves present: `▀` with
/// the top colour as foreground and the bottom colour as background. One
/// half empty: `▀` (or `▄`) in the other half's colour on the theme
/// background (`bg: None`). Both empty: the cell stays empty.
pub fn render(sampler: &dyn Sampler, width: u16, height: u16) -> Rendered {
    let mut out = Rendered::empty(width, height);
    if width == 0 || height == 0 {
        return out;
    }
    let (w, h) = (width as usize, height as usize);
    for r in 0..h {
        let top = (2 * r) as f32 / (2 * h) as f32;
        let mid = (2 * r + 1) as f32 / (2 * h) as f32;
        let bottom = (2 * r + 2) as f32 / (2 * h) as f32;
        for c in 0..w {
            let x0 = c as f32 / w as f32;
            let x1 = (c + 1) as f32 / w as f32;
            let up = average(sampler, x0, x1, top, mid);
            let down = average(sampler, x0, x1, mid, bottom);
            out.cells[r * w + c] = match (up, down) {
                (Some(u), Some(d)) => Some(Glyph {
                    ch: UPPER,
                    fg: u,
                    bg: Some(d),
                }),
                (Some(u), None) => Some(Glyph {
                    ch: UPPER,
                    fg: u,
                    bg: None,
                }),
                (None, Some(d)) => Some(Glyph {
                    ch: LOWER,
                    fg: d,
                    bg: None,
                }),
                (None, None) => None,
            };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::cover::{blit, fit_square};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    const RED: Rgb = [255, 0, 0];
    const GREEN: Rgb = [0, 255, 0];
    const BLUE: Rgb = [0, 0, 255];
    const WHITE: Rgb = [255, 255, 255];

    /// A 2 × 4 picture (two columns, four pixel rows) as a sampler.
    fn pic(px: [[Rgb; 2]; 4]) -> impl Fn(f32, f32) -> Option<Rgb> {
        move |x, y| Some(px[(y * 4.0) as usize][(x * 2.0) as usize])
    }

    #[test]
    fn a_known_picture_maps_to_foreground_and_background() {
        // 2 cells wide, 2 rows high: row 0 = pixel rows 0/1, row 1 = 2/3.
        let s = pic([[RED, GREEN], [BLUE, WHITE], [WHITE, BLUE], [GREEN, RED]]);
        let r = render(&s, 2, 2);
        let g = |c, row| r.get(c, row).unwrap();
        assert_eq!(
            (g(0, 0).ch, g(0, 0).fg, g(0, 0).bg),
            (UPPER, RED, Some(BLUE))
        );
        assert_eq!(
            (g(1, 0).ch, g(1, 0).fg, g(1, 0).bg),
            (UPPER, GREEN, Some(WHITE))
        );
        assert_eq!(
            (g(0, 1).ch, g(0, 1).fg, g(0, 1).bg),
            (UPPER, WHITE, Some(GREEN))
        );
        assert_eq!(
            (g(1, 1).ch, g(1, 1).fg, g(1, 1).bg),
            (UPPER, BLUE, Some(RED))
        );
    }

    #[test]
    fn cell_count_equals_the_box_size() {
        let s = |_x: f32, _y: f32| Some(RED);
        for (w, h) in [(1u16, 1u16), (7, 3), (40, 20)] {
            let r = render(&s, w, h);
            assert_eq!((r.width, r.height), (w, h));
            assert_eq!(r.cells.len(), w as usize * h as usize);
            assert!(r.cells.iter().all(|c| c.is_some()));
        }
        assert!(render(&s, 0, 5).cells.is_empty());
        assert!(render(&s, 5, 0).cells.is_empty());
    }

    #[test]
    fn empty_halves_keep_the_theme_background() {
        // Only the top quarter of the picture is filled (a 1 × 2 cell box).
        let top_only = |_x: f32, y: f32| (y < 0.25).then_some(RED);
        let r = render(&top_only, 1, 2);
        let g = r.get(0, 0).unwrap();
        assert_eq!((g.ch, g.fg, g.bg), (UPPER, RED, None));
        assert!(r.get(0, 1).is_none(), "both halves empty: untouched cell");
        // A cell whose top half is empty draws the lower block.
        let bottom_only = |_x: f32, y: f32| (y >= 0.5).then_some(BLUE);
        let g = render(&bottom_only, 1, 1).get(0, 0).unwrap();
        assert_eq!((g.ch, g.fg, g.bg), (LOWER, BLUE, None));
        // A fully empty sampler leaves every cell empty.
        let none = |_x: f32, _y: f32| None;
        assert!(render(&none, 4, 4).cells.iter().all(|c| c.is_none()));
    }

    #[test]
    fn empty_halves_show_the_theme_background_when_blitted() {
        let bottom_only = |_x: f32, y: f32| (y >= 0.5).then_some(BLUE);
        let r = render(&bottom_only, 1, 1);
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        blit(&mut buf, Rect::new(0, 0, 1, 1), &r, Color::Rgb(9, 9, 9));
        assert_eq!(buf[(0, 0)].symbol(), "\u{2584}");
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(0, 0, 255));
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(9, 9, 9));
    }

    #[test]
    fn a_half_cell_is_the_area_average_not_a_point_sample() {
        // Left half of the cell black, right half white: a point sample
        // would pick one of them, the average is the mid grey.
        let split = |x: f32, _y: f32| Some(if x < 0.5 { [0; 3] } else { WHITE });
        let g = render(&split, 1, 1).get(0, 0).unwrap();
        assert_eq!(g.fg, [128; 3]);
        assert_eq!(g.bg, Some([128; 3]));
    }

    #[test]
    fn the_picture_is_not_stretched_at_other_cell_ratios() {
        // A disc drawn through the sampler stays as wide as it is tall in
        // pixels for the boxes fit_square gives at ratios 2.0 and 2.3.
        let disc = |x: f32, y: f32| {
            let (dx, dy) = (x - 0.5, y - 0.5);
            (dx * dx + dy * dy <= 0.25).then_some(WHITE)
        };
        for ratio in [2.0f64, 2.3] {
            let sq = fit_square(Rect::new(0, 0, 60, 20), ratio);
            let r = render(&disc, sq.width, sq.height);
            let mut cols = (u16::MAX, 0u16);
            let mut rows = (u16::MAX, 0u16);
            for row in 0..r.height {
                for col in 0..r.width {
                    if r.get(col, row).is_some() {
                        cols = (cols.0.min(col), cols.1.max(col));
                        rows = (rows.0.min(row), rows.1.max(row));
                    }
                }
            }
            let width_px = (cols.1 - cols.0 + 1) as f64;
            let height_px = (rows.1 - rows.0 + 1) as f64 * ratio;
            assert!(
                (width_px / height_px - 1.0).abs() < 0.1,
                "ratio {ratio}: {width_px} x {height_px}"
            );
        }
    }
}
