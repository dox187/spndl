//! Shared cover module (plan step C3): renderer choice, the square cover box,
//! the sampler abstraction the text renderers read from, and their cache.
//!
//! The text renderers ([`ascii`], [`braille`]) take a [`Sampler`], not a
//! picture: the still cover passes [`ImageSampler`], the spinning cover disc
//! of phase 4 passes a rotated, masked sampler. Both then share the same
//! converters.

// Callers land in step C7 (wiring); drop this allow once they do.
#![allow(dead_code)]

pub mod ascii;
pub mod braille;

use image::RgbImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::config::CoverRenderer;
use crate::cover::Picture;
use crate::theme::Theme;

/// One colour sample, `[r, g, b]`.
pub type Rgb = [u8; 3];

/// The renderer actually in use (the config's `auto` is resolved).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoverMode {
    Kitty,
    Braille,
    Ascii,
}

impl CoverMode {
    /// The `A` cycle: kitty → braille → ascii → kitty.
    pub fn next(self) -> Self {
        match self {
            CoverMode::Kitty => CoverMode::Braille,
            CoverMode::Braille => CoverMode::Ascii,
            CoverMode::Ascii => CoverMode::Kitty,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CoverMode::Kitty => "kitty",
            CoverMode::Braille => "braille",
            CoverMode::Ascii => "ascii",
        }
    }

    /// The config value that selects this mode explicitly.
    pub fn renderer(self) -> CoverRenderer {
        match self {
            CoverMode::Kitty => CoverRenderer::Kitty,
            CoverMode::Braille => CoverRenderer::Braille,
            CoverMode::Ascii => CoverRenderer::Ascii,
        }
    }

    /// `auto` → kitty when `kitty_auto` (detected, allow-listed, not under
    /// tmux), else braille. An explicit choice is taken as is.
    pub fn resolve(renderer: CoverRenderer, kitty_auto: bool) -> Self {
        match renderer {
            CoverRenderer::Auto if kitty_auto => CoverMode::Kitty,
            CoverRenderer::Auto => CoverMode::Braille,
            CoverRenderer::Kitty => CoverMode::Kitty,
            CoverRenderer::Braille => CoverMode::Braille,
            CoverRenderer::Ascii => CoverMode::Ascii,
        }
    }
}

/// Cover state of the current disc, kept in `App`.
#[derive(Clone, Debug, Default)]
pub enum CoverState {
    /// Nothing asked (no disc, or `cover = false`).
    #[default]
    Idle,
    Loading,
    Ready(Picture),
    /// No picture exists, or the lookup failed.
    Missing,
}

impl CoverState {
    pub fn picture(&self) -> Option<&Picture> {
        match self {
            CoverState::Ready(p) => Some(p),
            _ => None,
        }
    }
}

/// Cell height / cell width in pixels from `crossterm::terminal::window_size()`;
/// 2.0 when the terminal does not report pixel sizes.
pub fn cell_ratio() -> f64 {
    2.0
}

/// The largest centred box inside `area` that is square in pixels, given
/// `cell_ratio` = cell height / cell width.
pub fn fit_square(area: Rect, _cell_ratio: f64) -> Rect {
    area
}

/// Colour at a position in the box, or `None` for "empty" (the theme
/// background shows through). `x` and `y` run over `[0, 1)` across the box,
/// left to right and top to bottom; the box is square in pixels, so the unit
/// square maps onto it without distortion.
pub trait Sampler {
    fn sample(&self, x: f32, y: f32) -> Option<Rgb>;
}

impl<F: Fn(f32, f32) -> Option<Rgb>> Sampler for F {
    fn sample(&self, x: f32, y: f32) -> Option<Rgb> {
        self(x, y)
    }
}

/// The still cover: a plain scaled lookup into the picture's centre square.
pub struct ImageSampler<'a> {
    pub image: &'a RgbImage,
}

impl Sampler for ImageSampler<'_> {
    fn sample(&self, _x: f32, _y: f32) -> Option<Rgb> {
        None
    }
}

/// One rendered text cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub ch: char,
    pub fg: Rgb,
}

/// Output of a text renderer: `width × height` cells, row-major, `None` =
/// empty cell (theme background).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rendered {
    pub width: u16,
    pub height: u16,
    pub cells: Vec<Option<Glyph>>,
}

impl Rendered {
    pub fn empty(width: u16, height: u16) -> Self {
        Rendered {
            width,
            height,
            cells: vec![None; width as usize * height as usize],
        }
    }

    pub fn get(&self, col: u16, row: u16) -> Option<Glyph> {
        if col >= self.width || row >= self.height {
            return None;
        }
        self.cells[row as usize * self.width as usize + col as usize]
    }
}

/// Copy `r` into `buf` at `area`'s top-left; glyphs get their colour as
/// foreground and `bg` as background, empty cells are left untouched.
pub fn blit(_buf: &mut Buffer, _area: Rect, _r: &Rendered, _bg: Color) {}

/// True when the theme's background is light (inverted braille threshold).
pub fn is_light(_theme: &Theme) -> bool {
    false
}

/// Cache key of a text rendering.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderKey {
    pub width: u16,
    pub height: u16,
    pub mode: CoverMode,
    pub theme: String,
    pub picture: u64,
}

/// Last braille/ASCII rendering, reused while its key stays the same (the
/// loop runs at about 30 frames per second).
#[derive(Default)]
pub struct RenderCache {
    entry: Option<(RenderKey, Rendered)>,
}

impl RenderCache {
    pub fn get_or_render(
        &mut self,
        key: RenderKey,
        render: impl FnOnce() -> Rendered,
    ) -> &Rendered {
        let hit = matches!(&self.entry, Some((k, _)) if *k == key);
        if !hit {
            self.entry = Some((key, render()));
        }
        &self.entry.as_ref().expect("just filled").1
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }
}

/// Draw the cover pane content into `area` (inner area, no border).
///
/// - `Ready` + Braille/Ascii: cached text rendering in the fitted square.
/// - `Ready` + Kitty with `kitty_id = Some(id)` (an upload matching the
///   fitted square's size exists): placeholder cells via
///   [`crate::ui::kitty::draw_placeholder`]. With `None` the braille
///   rendering stands in until the upload is there.
/// - Otherwise: `viz::draw_disc()` standing still with a caption.
///
/// Returns the fitted square, so the caller can ask the kitty module for an
/// upload of that size.
pub fn draw(
    _buf: &mut Buffer,
    area: Rect,
    _theme: &Theme,
    _state: &CoverState,
    _mode: CoverMode,
    _cache: &mut RenderCache,
    _kitty_id: Option<u32>,
) -> Rect {
    area
}
