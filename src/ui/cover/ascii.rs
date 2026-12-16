//! ASCII cover renderer (plan step C4): one sample per cell, luminance →
//! character ramp, foreground = the sample's colour at full brightness.

use super::{Rendered, Sampler};

/// Darkest to brightest.
pub const RAMP: &[char] = &[' ', '.', ':', '-', '=', '+', '*', '#', '%', '@'];

/// Rec. 709 luminance in `[0, 1]`.
pub fn luminance(c: super::Rgb) -> f32 {
    (0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32) / 255.0
}

/// Ramp character for a luminance in `[0, 1]`.
pub fn ramp_char(_lum: f32) -> char {
    ' '
}

/// Render `width × height` cells, sampling each cell at its centre.
pub fn render(_sampler: &dyn Sampler, width: u16, height: u16) -> Rendered {
    Rendered::empty(width, height)
}
