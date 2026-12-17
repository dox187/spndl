//! ASCII cover renderer (plan step C4): one sample per cell, luminance →
//! character ramp, foreground = the sample's colour at full brightness.

use super::{Glyph, Rendered, Rgb, Sampler};

/// Darkest to brightest.
pub const RAMP: &[char] = &[' ', '.', ':', '-', '=', '+', '*', '#', '%', '@'];

/// Rec. 709 luminance in `[0, 1]`.
pub fn luminance(c: Rgb) -> f32 {
    (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) / 255.0
}

/// Ramp character for a luminance in `[0, 1]`. Out-of-range values are
/// clamped and NaN maps to the darkest character.
pub fn ramp_char(lum: f32) -> char {
    let lum = if lum.is_nan() {
        0.0
    } else {
        lum.clamp(0.0, 1.0)
    };
    let idx = (lum * (RAMP.len() - 1) as f32).round() as usize;
    RAMP[idx.min(RAMP.len() - 1)]
}

/// Scale a colour so its brightest channel is 255; black stays black.
fn normalize(c: Rgb) -> Rgb {
    let max = c[0].max(c[1]).max(c[2]);
    if max == 0 {
        return c;
    }
    let scale = |v: u8| ((v as u32 * 255 + max as u32 / 2) / max as u32) as u8;
    [scale(c[0]), scale(c[1]), scale(c[2])]
}

/// Render `width x height` cells, sampling each cell at its centre
/// `((c + 0.5) / w, (r + 0.5) / h)`. An empty sample leaves the cell empty.
pub fn render(sampler: &dyn Sampler, width: u16, height: u16) -> Rendered {
    let mut out = Rendered::empty(width, height);
    for row in 0..height {
        for col in 0..width {
            let x = (col as f32 + 0.5) / width as f32;
            let y = (row as f32 + 0.5) / height as f32;
            if let Some(rgb) = sampler.sample(x, y) {
                out.cells[row as usize * width as usize + col as usize] = Some(Glyph {
                    ch: ramp_char(luminance(rgb)),
                    fg: normalize(rgb),
                    bg: None,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rank(ch: char) -> usize {
        RAMP.iter().position(|&c| c == ch).unwrap()
    }

    #[test]
    fn ramp_is_monotonic_and_covers_both_ends() {
        let mut prev = 0;
        for i in 0..=1000 {
            let r = rank(ramp_char(i as f32 / 1000.0));
            assert!(r >= prev, "ramp went backwards at {i}");
            prev = r;
        }
        assert_eq!(ramp_char(0.0), ' ');
        assert_eq!(ramp_char(1.0), '@');
        assert_eq!(ramp_char(-3.0), ' ');
        assert_eq!(ramp_char(7.0), '@');
        assert_eq!(ramp_char(f32::NAN), ' ');
    }

    #[test]
    fn luminance_orders_grays_and_matches_rec709() {
        assert_eq!(luminance([0, 0, 0]), 0.0);
        assert!((luminance([255, 255, 255]) - 1.0).abs() < 1e-5);
        assert!(luminance([0, 255, 0]) > luminance([255, 0, 0]));
        assert!(luminance([255, 0, 0]) > luminance([0, 0, 255]));
    }

    #[test]
    fn render_maps_luminance_to_density_and_normalizes_colour() {
        // Left half black, right half dim red.
        let s = |x: f32, _y: f32| -> Option<Rgb> {
            if x < 0.5 {
                Some([0, 0, 0])
            } else {
                Some([100, 0, 0])
            }
        };
        let r = render(&s, 4, 2);
        assert_eq!((r.width, r.height), (4, 2));
        let black = r.get(0, 0).unwrap();
        assert_eq!(black.ch, ' ');
        assert_eq!(black.fg, [0, 0, 0]);
        let red = r.get(3, 1).unwrap();
        assert_eq!(red.fg, [255, 0, 0]);
        assert!(rank(red.ch) > rank(black.ch));
    }

    #[test]
    fn render_samples_at_cell_centres_and_keeps_empty_cells() {
        use std::cell::RefCell;
        let seen = RefCell::new(Vec::new());
        let s = |x: f32, y: f32| -> Option<Rgb> {
            seen.borrow_mut().push((x, y));
            if x < 0.5 {
                None
            } else {
                Some([200, 200, 200])
            }
        };
        let r = render(&s, 2, 2);
        assert!(r.get(0, 0).is_none() && r.get(0, 1).is_none());
        assert!(r.get(1, 0).is_some() && r.get(1, 1).is_some());
        let seen = seen.into_inner();
        assert_eq!(
            seen,
            vec![(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
        );
    }

    #[test]
    fn render_zero_size_is_empty() {
        let s = |_: f32, _: f32| Some([1, 2, 3]);
        let r = render(&s, 0, 0);
        assert!(r.cells.is_empty());
    }
}
