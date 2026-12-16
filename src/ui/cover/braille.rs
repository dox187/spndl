//! Braille cover renderer (plan step C5): `2 × 4` samples per cell, contrast
//! stretch, dithering to one bit, cell = `U+2800 | bits`.

use super::{Rendered, Sampler};

/// Dot bit for sub-position `(x, y)`, `x` in `0..2`, `y` in `0..4`.
pub const DOT_BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

/// How grey levels become dots. Phase 4 adds `Ordered` (Bayer) for the
/// spinning disc.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Dither {
    #[default]
    FloydSteinberg,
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

/// Render `width × height` cells (`2·width × 4·height` samples).
pub fn render(_sampler: &dyn Sampler, width: u16, height: u16, _opts: Options) -> Rendered {
    Rendered::empty(width, height)
}
