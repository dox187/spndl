//! Cover disc geometry and the rotated sampler (plan step V2).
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

// Skeleton: parts are unused until the step lands; its owner removes this.
#![allow(dead_code)]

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
/// visualizer's inner `area`, given `cell_ratio` = cell height / width.
pub fn disc_rect(area: Rect, cell_ratio: f64) -> Rect {
    fit_square(area, cell_ratio)
}

/// The disc at `(x, y)` turned by `angle`: `None` outside the edge or inside
/// the hole, [`HUB_RGB`] in the hub ring, otherwise the cover's centre
/// square read (bilinear) at the position rotated back by `angle`.
///
/// Stub until V2 lands: always `None`.
pub fn disc_sample(image: &RgbImage, x: f32, y: f32, angle: f64) -> Option<Rgb> {
    let _ = (image, x, y, angle);
    None
}

/// [`disc_sample`] at a fixed angle, as a [`Sampler`] for the text
/// renderers (and per pixel for the kitty frames).
#[derive(Clone, Copy)]
pub struct DiscSampler<'a> {
    pub image: &'a RgbImage,
    pub angle: f64,
}

impl Sampler for DiscSampler<'_> {
    fn sample(&self, x: f32, y: f32) -> Option<Rgb> {
        disc_sample(self.image, x, y, self.angle)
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
