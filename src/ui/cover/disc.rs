//! Geometry and rotated sampler of the spinning cover disc (`c` spin mode,
//! plan step V2).
//!
//! The disc is the cover's centre square with a circle cut out of it: the
//! circle touches the square's sides, a centre hole in a real CD's
//! proportion (15 mm in 120 mm, so [`HOLE_RADIUS`] of the radius) and a plain
//! hub ring out to [`HUB_RADIUS`]. Outside the circle and inside the hole the
//! sampler returns `None`, so the theme background shows through.
//!
//! Coordinates follow [`Sampler`]: `x`, `y` in `[0, 1)` across the fitted
//! square box (left to right, top to bottom); the box is square in pixels
//! (see [`disc_rect`]), so the disc stays round whatever the cell shape is.
//! The angle is in radians, positive = clockwise on screen: at a quarter
//! turn the cover's top-centre pixel shows at the right-centre of the disc.

use image::RgbImage;
use ratatui::layout::Rect;

use super::{fit_square, Rgb, Sampler};

/// Centre hole radius as a fraction of the disc radius (15 mm / 120 mm).
pub const HOLE_RADIUS: f32 = 0.125;

/// Outer radius of the plain hub ring around the hole, as a fraction of the
/// disc radius. A look-and-feel choice, not a measured value.
pub const HUB_RADIUS: f32 = 0.30;

/// Colour of the hub ring.
pub const HUB_RGB: Rgb = [200, 202, 208];

/// The box the disc is drawn into: the largest pixel-square box in the
/// cover box's inner `area`, given `cell_ratio` = cell height / width.
pub fn disc_rect(area: Rect, cell_ratio: f64) -> Rect {
    fit_square(area, cell_ratio)
}

/// Radius of the whole disc in box units (the circle touches the box's sides).
const DISC_RADIUS: f32 = 0.5;

/// Where the darker rim starts, as a fraction of the disc radius.
pub const RIM_START: f32 = 0.965;

/// Brightness factor of the rim (1.0 = no darkening).
pub const RIM_FACTOR: f32 = 0.78;

/// Direction of the highlight wedge's centre on screen, in radians from the
/// +x axis with y pointing down (upper left). The wedge stays put while the
/// picture turns.
pub const HIGHLIGHT_DIR: f32 = -2.35;

/// Half the angular width of the highlight wedge, in radians.
pub const HIGHLIGHT_HALF_WIDTH: f32 = 0.38;

/// How far the wedge's centre line blends toward white (0 = no highlight).
pub const HIGHLIGHT_STRENGTH: f32 = 0.16;

/// The disc at `(x, y)` turned by `angle`: `None` outside the edge or inside
/// the hole, [`HUB_RGB`] in the hub ring, otherwise the cover's centre
/// square read (bilinear) at the position rotated back by `angle`, with a
/// screen-fixed highlight wedge and a slightly darker rim.
///
/// Never panics: an empty image or a non-finite input gives `None`.
pub fn disc_sample(image: &RgbImage, x: f32, y: f32, angle: f64) -> Option<Rgb> {
    if !angle.is_finite() {
        return None;
    }
    disc_sample_turned(image, x, y, angle.sin() as f32, angle.cos() as f32)
}

/// Cosine of [`HIGHLIGHT_HALF_WIDTH`] less a safety margin: a direction
/// whose cosine to [`HIGHLIGHT_DIR`] is below this is surely outside the
/// wedge, so the `atan2` is skipped (the result is the same either way).
const HIGHLIGHT_SKIP_COS: f32 = 0.92;

/// [`disc_sample`] with the angle's sine and cosine already taken, so a
/// sampler at a fixed angle does not recompute them for every point.
fn disc_sample_turned(image: &RgbImage, x: f32, y: f32, sin: f32, cos: f32) -> Option<Rgb> {
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    let (w, h) = image.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let dx = x - 0.5;
    let dy = y - 0.5;
    let r = (dx * dx + dy * dy).sqrt();
    if r > DISC_RADIUS || r < HOLE_RADIUS * DISC_RADIUS {
        return None;
    }
    if r < HUB_RADIUS * DISC_RADIUS {
        return Some(HUB_RGB);
    }
    let u = 0.5 + cos * dx + sin * dy;
    let v = 0.5 - sin * dx + cos * dy;
    let mut rgb = bilinear_centre_square(image, u, v).map(f32::from);

    // Highlight: fixed in screen space, so computed from the unrotated x, y.
    let toward = (dx * HIGHLIGHT_DIR.cos() + dy * HIGHLIGHT_DIR.sin()) / r;
    let wedge = if toward < HIGHLIGHT_SKIP_COS {
        0.0
    } else {
        let diff = (dy.atan2(dx) - HIGHLIGHT_DIR + std::f32::consts::PI)
            .rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI;
        (1.0 - diff.abs() / HIGHLIGHT_HALF_WIDTH).max(0.0)
    };
    if wedge > 0.0 {
        let t = HIGHLIGHT_STRENGTH * wedge * wedge * (3.0 - 2.0 * wedge);
        for c in &mut rgb {
            *c += (255.0 - *c) * t;
        }
    }
    if r > RIM_START * DISC_RADIUS {
        for c in &mut rgb {
            *c *= RIM_FACTOR;
        }
    }
    Some(rgb.map(|c| c.round().clamp(0.0, 255.0) as u8))
}

/// Bilinear read of the image's centre square (side = the shorter edge) at
/// `(u, v)` in `[0, 1]`; positions outside are clamped to the edge.
fn bilinear_centre_square(image: &RgbImage, u: f32, v: f32) -> [u8; 3] {
    let (w, h) = image.dimensions();
    let side = w.min(h) as f32;
    let ox = (w as f32 - side) / 2.0;
    let oy = (h as f32 - side) / 2.0;
    let fx = (ox + u.clamp(0.0, 1.0) * side - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (oy + v.clamp(0.0, 1.0) * side - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let (p00, p10) = (image.get_pixel(x0, y0).0, image.get_pixel(x1, y0).0);
    let (p01, p11) = (image.get_pixel(x0, y1).0, image.get_pixel(x1, y1).0);
    let mut out = [0u8; 3];
    for (i, o) in out.iter_mut().enumerate() {
        let top = p00[i] as f32 + (p10[i] as f32 - p00[i] as f32) * tx;
        let bottom = p01[i] as f32 + (p11[i] as f32 - p01[i] as f32) * tx;
        *o = (top + (bottom - top) * ty).round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// [`disc_sample`] at a fixed angle, as a [`Sampler`] for the text
/// renderers. The angle's sine and cosine are taken once, in [`Self::new`].
#[derive(Clone, Copy)]
pub struct DiscSampler<'a> {
    image: &'a RgbImage,
    /// `None` for a non-finite angle (every sample is empty then).
    turn: Option<(f32, f32)>,
}

impl<'a> DiscSampler<'a> {
    pub fn new(image: &'a RgbImage, angle: f64) -> Self {
        let turn = angle
            .is_finite()
            .then(|| (angle.sin() as f32, angle.cos() as f32));
        DiscSampler { image, turn }
    }
}

impl Sampler for DiscSampler<'_> {
    fn sample(&self, x: f32, y: f32) -> Option<Rgb> {
        let (sin, cos) = self.turn?;
        disc_sample_turned(self.image, x, y, sin, cos)
    }
}

/// Index of the pre-rendered frame nearest to `angle` when one turn is cut
/// into `frames` equal steps; wraps around (a full turn is frame 0 again,
/// negative angles count backwards). `frames == 0` gives 0.
pub fn frame_index(angle: f64, frames: usize) -> usize {
    if frames == 0 || !angle.is_finite() {
        return 0;
    }
    let turn = angle.rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU;
    ((turn * frames as f64).round() as usize) % frames
}

/// The angle of frame `index` out of `frames` (inverse of [`frame_index`]).
pub fn frame_angle(index: usize, frames: usize) -> f64 {
    if frames == 0 {
        return 0.0;
    }
    (index % frames) as f64 * std::f64::consts::TAU / frames as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb as Px;
    use std::f64::consts::{FRAC_PI_2, PI, TAU};

    fn solid(w: u32, h: u32, rgb: Rgb) -> RgbImage {
        RgbImage::from_pixel(w, h, Px(rgb))
    }

    /// The highlight wedge as first written: `atan2` for every point.
    fn wedge_reference(dx: f32, dy: f32) -> f32 {
        let diff = (dy.atan2(dx) - HIGHLIGHT_DIR + std::f32::consts::PI)
            .rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI;
        (1.0 - diff.abs() / HIGHLIGHT_HALF_WIDTH).max(0.0)
    }

    #[test]
    fn skipping_the_atan2_never_changes_the_highlight() {
        // Wherever the shortcut skips, the reference wedge is zero.
        let n = 801;
        for j in 0..n {
            for i in 0..n {
                let dx = i as f32 / (n - 1) as f32 - 0.5;
                let dy = j as f32 / (n - 1) as f32 - 0.5;
                let r = (dx * dx + dy * dy).sqrt();
                if r < 1e-3 {
                    continue;
                }
                let toward = (dx * HIGHLIGHT_DIR.cos() + dy * HIGHLIGHT_DIR.sin()) / r;
                if toward < HIGHLIGHT_SKIP_COS {
                    assert_eq!(wedge_reference(dx, dy), 0.0, "({dx},{dy})");
                }
            }
        }
    }

    #[test]
    fn the_sampler_matches_disc_sample() {
        let img = RgbImage::from_fn(40, 30, |x, y| Px([(x * 6) as u8, (y * 8) as u8, 77]));
        for angle in [0.0, 0.7, 2.0, -1.3, 5.9] {
            let s = DiscSampler::new(&img, angle);
            for j in 0..50 {
                for i in 0..50 {
                    let (x, y) = (i as f32 / 49.0, j as f32 / 49.0);
                    assert_eq!(s.sample(x, y), disc_sample(&img, x, y, angle));
                }
            }
        }
        assert_eq!(DiscSampler::new(&img, f64::NAN).sample(0.8, 0.5), None);
    }

    #[test]
    fn mask_hole_hub_and_edge() {
        let img = solid(64, 64, [10, 120, 30]);
        // Along +x the highlight wedge is not involved.
        let at = |r: f32| disc_sample(&img, 0.5 + r, 0.5, 0.0);
        let hole = HOLE_RADIUS * 0.5;
        assert_eq!(at(hole - 0.002), None);
        assert!(at(hole + 0.002).is_some());
        assert_eq!(at(hole + 0.002), Some(HUB_RGB));
        let hub = HUB_RADIUS * 0.5;
        assert_eq!(at(hub - 0.002), Some(HUB_RGB));
        assert_ne!(at(hub + 0.002), Some(HUB_RGB));
        assert!(at(0.499).is_some());
        assert_eq!(at(0.501), None);
        // The corners of the box are outside the circle.
        assert_eq!(disc_sample(&img, 0.02, 0.02, 0.0), None);
        // Same on the other axes: the circle is round.
        assert!(disc_sample(&img, 0.5, 0.5 + 0.499, 0.3).is_some());
        assert_eq!(disc_sample(&img, 0.5, 0.5 - 0.501, 0.3), None);
    }

    #[test]
    fn disc_rect_is_pixel_square_in_narrow_and_wide_panes() {
        for ratio in [2.0, 2.3] {
            for (w, h) in [(20u16, 40u16), (12, 30), (80, 10), (100, 14), (40, 20)] {
                let area = Rect::new(1, 1, w, h);
                let r = disc_rect(area, ratio);
                let (pw, ph) = (r.width as f64, r.height as f64 * ratio);
                assert!(
                    (pw - ph).abs() <= ratio,
                    "{w}x{h} @ {ratio}: {pw} px wide vs {ph} px high"
                );
                // Inside the pane and centred.
                assert_eq!(r.intersection(area), r);
                assert!((r.x - area.x).abs_diff(area.right() - r.right()) <= 1);
                assert!((r.y - area.y).abs_diff(area.bottom() - r.bottom()) <= 1);
            }
        }
    }

    #[test]
    fn never_panics_on_bad_input() {
        let empty = RgbImage::new(0, 0);
        assert_eq!(disc_sample(&empty, 0.8, 0.5, 0.0), None);
        let img = solid(8, 8, [1, 2, 3]);
        assert_eq!(disc_sample(&img, f32::NAN, 0.5, 0.0), None);
        assert_eq!(disc_sample(&img, 0.8, f32::INFINITY, 0.0), None);
        assert_eq!(disc_sample(&img, 0.8, 0.5, f64::NAN), None);
        // Thin images: the centre square is as tall as the image.
        let thin = solid(40, 1, [9, 9, 9]);
        assert!(disc_sample(&thin, 0.8, 0.5, 1.0).is_some());
    }

    #[test]
    fn quarter_turn_maps_top_centre_to_right_centre() {
        // A red block at the cover's top-centre, grey elsewhere.
        let mut img = solid(100, 100, [90, 90, 90]);
        for py in 6..15 {
            for px in 46..55 {
                img.put_pixel(px, py, Px([255, 0, 0]));
            }
        }
        // Unrotated: the block is at the top, the right side is grey.
        let top = disc_sample(&img, 0.5, 0.1, 0.0).unwrap();
        assert!(top[0] > 200 && top[1] < 60, "{top:?}");
        let right = disc_sample(&img, 0.9, 0.5, 0.0).unwrap();
        assert!(right[0] < 120 && right[1] > 60, "{right:?}");
        // A quarter turn clockwise brings the block to the right.
        let right = disc_sample(&img, 0.9, 0.5, FRAC_PI_2).unwrap();
        assert!(right[0] > 200 && right[1] < 60, "{right:?}");
        // ... and the top now shows what was on the left (grey).
        let top = disc_sample(&img, 0.5, 0.1, FRAC_PI_2).unwrap();
        assert!(top[0] < 120 && top[1] > 60, "{top:?}");
        // A half turn puts it at the bottom.
        let bottom = disc_sample(&img, 0.5, 0.9, PI).unwrap();
        assert!(bottom[0] > 200 && bottom[1] < 60, "{bottom:?}");
    }

    #[test]
    fn full_turn_is_identity_and_centre_square_is_used() {
        // Wide image: red left third, green centre square, blue right third.
        let mut img = solid(120, 60, [0, 255, 0]);
        for py in 0..60 {
            for px in (0..30).chain(90..120) {
                img.put_pixel(px, py, Px([255, 0, 0]));
            }
        }
        let a = disc_sample(&img, 0.8, 0.45, 0.0);
        let b = disc_sample(&img, 0.8, 0.45, TAU);
        assert_eq!(a, b);
        // The disc's left/right edge reads the centre square, never the red.
        let edge = disc_sample(&img, 0.97, 0.5, 0.0).unwrap();
        assert!(edge[1] > 150 && edge[0] < 100, "{edge:?}");
    }

    #[test]
    fn highlight_stays_fixed_while_the_picture_turns() {
        let img = solid(64, 64, [60, 60, 60]);
        let (s, c) = (HIGHLIGHT_DIR.sin(), HIGHLIGHT_DIR.cos());
        let (hx, hy) = (0.5 + 0.35 * c, 0.5 + 0.35 * s);
        for angle in [0.0, 1.0, 2.5, 4.0] {
            let p = disc_sample(&img, hx, hy, angle).unwrap();
            assert!(p[0] > 60, "angle {angle}: {p:?}");
        }
        // Opposite the wedge nothing is brightened.
        let q = disc_sample(&img, 0.5 - 0.35 * c, 0.5 - 0.35 * s, 1.0).unwrap();
        assert_eq!(q, [60, 60, 60]);
    }

    #[test]
    fn rim_is_darker() {
        let img = solid(64, 64, [200, 200, 200]);
        let inner = disc_sample(&img, 0.5 + 0.4, 0.5, 0.0).unwrap();
        let rim = disc_sample(&img, 0.5 + 0.495, 0.5, 0.0).unwrap();
        assert!(rim[0] < inner[0]);
    }

    #[test]
    fn disc_rect_is_pixel_square() {
        let area = Rect::new(2, 3, 80, 20);
        let sq = disc_rect(area, 2.0);
        assert!(sq.width as f64 <= area.width as f64 && sq.height <= area.height);
        assert_eq!(sq.width, sq.height * 2);
    }

    #[test]
    fn frame_index_wraps_and_rounds() {
        assert_eq!(frame_index(0.0, 60), 0);
        assert_eq!(frame_index(TAU, 60), 0);
        assert_eq!(frame_index(TAU * 2.0 + 0.0, 60), 0);
        assert_eq!(frame_index(PI, 60), 30);
        assert_eq!(frame_index(-TAU / 60.0, 60), 59);
        assert_eq!(frame_index(-0.1, 120), 120 - 2);
        // Just short of a full turn rounds up to frame 0.
        assert_eq!(frame_index(TAU - 0.001, 60), 0);
        // Just past half a step rounds to the next frame.
        assert_eq!(frame_index(TAU / 60.0 * 0.51, 60), 1);
        assert_eq!(frame_index(TAU / 60.0 * 0.49, 60), 0);
        assert_eq!(frame_index(1.0, 0), 0);
        assert_eq!(frame_index(f64::NAN, 60), 0);
        for i in 0..60 {
            assert_eq!(frame_index(frame_angle(i, 60), 60), i);
        }
    }
}
