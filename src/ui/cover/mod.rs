//! Shared cover module (plan step C3): renderer choice, the square cover box,
//! the sampler abstraction the text renderers read from, and their cache.
//!
//! The text renderers ([`ascii`], [`braille`], [`halfblock`], [`quarterblock`]) take a
//! [`Sampler`], not a
//! picture: the still cover passes [`ImageSampler`], the spinning cover disc
//! (`c` spin mode) passes a rotated, masked sampler. Both then share the same
//! converters.

pub mod ascii;
pub mod braille;
pub mod disc;
pub mod halfblock;
pub mod quarterblock;
pub mod spin;

use image::RgbImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use crate::config::CoverRenderer;
use crate::cover::Picture;
use crate::theme::Theme;

/// One colour sample, `[r, g, b]`.
pub type Rgb = [u8; 3];

/// The renderer actually in use (the config's `auto` is resolved).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CoverMode {
    Kitty,
    Quarterblock,
    Halfblock,
    Braille,
    Ascii,
}

impl CoverMode {
    /// The `C` cycle: kitty → quarterblock → halfblock → braille → ascii →
    /// kitty.
    pub fn next(self) -> Self {
        match self {
            CoverMode::Kitty => CoverMode::Quarterblock,
            CoverMode::Quarterblock => CoverMode::Halfblock,
            CoverMode::Halfblock => CoverMode::Braille,
            CoverMode::Braille => CoverMode::Ascii,
            CoverMode::Ascii => CoverMode::Kitty,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CoverMode::Kitty => "kitty",
            CoverMode::Quarterblock => "quarterblock",
            CoverMode::Halfblock => "halfblock",
            CoverMode::Braille => "braille",
            CoverMode::Ascii => "ascii",
        }
    }

    /// The config value that selects this mode explicitly.
    pub fn renderer(self) -> CoverRenderer {
        match self {
            CoverMode::Kitty => CoverRenderer::Kitty,
            CoverMode::Quarterblock => CoverRenderer::Quarterblock,
            CoverMode::Halfblock => CoverRenderer::Halfblock,
            CoverMode::Braille => CoverRenderer::Braille,
            CoverMode::Ascii => CoverRenderer::Ascii,
        }
    }

    /// `auto` → kitty when `kitty_auto` (detected, allow-listed, not under
    /// tmux), else half blocks (truecolour only, no graphics protocol
    /// needed; quarter blocks rely on the terminal drawing quadrants and
    /// eighths cleanly, so they are opt-in). An explicit choice is taken as
    /// is.
    pub fn resolve(renderer: CoverRenderer, kitty_auto: bool) -> Self {
        match renderer {
            CoverRenderer::Auto if kitty_auto => CoverMode::Kitty,
            CoverRenderer::Auto => CoverMode::Halfblock,
            CoverRenderer::Kitty => CoverMode::Kitty,
            CoverRenderer::Quarterblock => CoverMode::Quarterblock,
            CoverRenderer::Halfblock => CoverMode::Halfblock,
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
    crossterm::terminal::window_size()
        .ok()
        .and_then(|w| ratio_from_sizes(w.columns, w.rows, w.width, w.height))
        .unwrap_or(DEFAULT_CELL_RATIO)
}

/// The usual terminal cell is about twice as tall as it is wide.
pub(crate) const DEFAULT_CELL_RATIO: f64 = 2.0;

/// Cell height / cell width from the window size in cells and in pixels;
/// `None` when any of the four is zero (pixel sizes not reported).
fn ratio_from_sizes(columns: u16, rows: u16, width_px: u16, height_px: u16) -> Option<f64> {
    if columns == 0 || rows == 0 || width_px == 0 || height_px == 0 {
        return None;
    }
    let cell_w = width_px as f64 / columns as f64;
    let cell_h = height_px as f64 / rows as f64;
    let ratio = cell_h / cell_w;
    (ratio.is_finite() && ratio > 0.0).then_some(ratio)
}

/// The largest centred box inside `area` that is square in pixels, given
/// `cell_ratio` = cell height / cell width.
///
/// A cell is `cell_ratio` times as tall as it is wide, so a box `h` rows high
/// is square when it is about `h * cell_ratio` columns wide. A non-positive or
/// non-finite ratio is treated as 2.0. The result never exceeds `area` and is
/// empty when `area` is.
pub fn fit_square(area: Rect, cell_ratio: f64) -> Rect {
    let ratio = if cell_ratio.is_finite() && cell_ratio > 0.0 {
        cell_ratio
    } else {
        DEFAULT_CELL_RATIO
    };
    if area.width == 0 || area.height == 0 {
        return Rect::new(area.x, area.y, 0, 0);
    }
    let max_h = ((area.width as f64 / ratio).floor() as u16).clamp(1, area.height);
    let height = max_h;
    let width = ((height as f64 * ratio).round() as u16).clamp(1, area.width);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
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
    fn sample(&self, x: f32, y: f32) -> Option<Rgb> {
        let (w, h) = self.image.dimensions();
        if w == 0 || h == 0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let side = w.min(h);
        let (ox, oy) = ((w - side) / 2, (h - side) / 2);
        let pick = |t: f32| ((t.clamp(0.0, 1.0) * side as f32) as u32).min(side - 1);
        let p = self.image.get_pixel(ox + pick(x), oy + pick(y));
        Some(p.0)
    }
}

/// One rendered text cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub ch: char,
    pub fg: Rgb,
    /// Background colour; `None` = the theme background.
    pub bg: Option<Rgb>,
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
/// foreground and their own background (else `bg`), empty cells are left
/// untouched.
pub fn blit(buf: &mut Buffer, area: Rect, r: &Rendered, bg: Color) {
    let area = area.intersection(buf.area);
    let mut utf8 = [0u8; 4];
    for row in 0..r.height.min(area.height) {
        for col in 0..r.width.min(area.width) {
            let Some(g) = r.get(col, row) else { continue };
            let cell = &mut buf[(area.x + col, area.y + row)];
            cell.set_symbol(g.ch.encode_utf8(&mut utf8))
                .set_fg(Color::Rgb(g.fg[0], g.fg[1], g.fg[2]))
                .set_bg(g.bg.map_or(bg, |c| Color::Rgb(c[0], c[1], c[2])));
        }
    }
}

/// The theme background as a colour, if it is one the renderers can know.
fn theme_rgb(theme: &Theme) -> Option<Rgb> {
    match theme.bg {
        Color::Rgb(r, g, b) => Some([r, g, b]),
        Color::White => Some([255, 255, 255]),
        Color::Gray => Some([192, 192, 192]),
        _ => None,
    }
}

/// True when the theme's background is light (inverted braille threshold).
pub fn is_light(theme: &Theme) -> bool {
    theme_rgb(theme).is_some_and(|rgb| ascii::luminance(rgb) > 0.5)
}

/// The theme background that empty samples count as in the quarter-block
/// fit; black for a terminal-default background.
pub fn background_rgb(theme: &Theme) -> Rgb {
    theme_rgb(theme).unwrap_or([0, 0, 0])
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

/// Last text rendering (any mode but kitty), reused while its key stays the
/// same (the loop runs at about 30 frames per second).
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
///   [`crate::ui::kitty::draw_placeholder`]. With `None` the half-block
///   rendering stands in until the upload is there.
/// - Otherwise: `viz::draw_disc()` standing still with a caption.
///
/// Returns the fitted square, so the caller can ask the kitty module for an
/// upload of that size.
pub fn draw(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    state: &CoverState,
    mode: CoverMode,
    cache: &mut RenderCache,
    kitty_id: Option<u32>,
) -> Rect {
    let area = area.intersection(buf.area);
    let ratio = cell_ratio();
    match state {
        CoverState::Ready(picture) => {
            let square = fit_square(area, ratio);
            draw_ready(buf, square, theme, picture, mode, cache, kitty_id);
            square
        }
        other => draw_placeholder(buf, area, theme, other, ratio),
    }
}

/// Draw a picture into the fitted `square`.
fn draw_ready(
    buf: &mut Buffer,
    square: Rect,
    theme: &Theme,
    picture: &Picture,
    mode: CoverMode,
    cache: &mut RenderCache,
    kitty_id: Option<u32>,
) {
    if square.width == 0 || square.height == 0 {
        return;
    }
    if let (CoverMode::Kitty, Some(id)) = (mode, kitty_id) {
        crate::ui::kitty::draw_placeholder(buf, square, id);
        return;
    }
    // Kitty without a finished upload: half blocks stand in.
    let mode = if mode == CoverMode::Kitty {
        CoverMode::Halfblock
    } else {
        mode
    };
    let key = RenderKey {
        width: square.width,
        height: square.height,
        mode,
        theme: theme.name.clone(),
        picture: picture.id,
    };
    let rendered = cache.get_or_render(key, || {
        let sampler = ImageSampler {
            image: &picture.image,
        };
        match mode {
            CoverMode::Ascii => ascii::render(&sampler, square.width, square.height),
            CoverMode::Halfblock => halfblock::render(&sampler, square.width, square.height),
            CoverMode::Quarterblock => {
                quarterblock::render(&sampler, square.width, square.height, background_rgb(theme))
            }
            _ => braille::render(
                &sampler,
                square.width,
                square.height,
                braille::Options {
                    dither: braille::Dither::FloydSteinberg,
                    invert: is_light(theme),
                },
            ),
        }
    });
    blit(buf, square, rendered, theme.bg);
}

/// The caption under the standing-still disc while there is no picture.
fn caption(state: &CoverState) -> &'static str {
    match state {
        CoverState::Idle => "cover off",
        CoverState::Loading => "loading cover\u{2026}",
        CoverState::Missing => "no cover",
        CoverState::Ready(_) => "",
    }
}

/// `viz::draw_disc()` standing still plus a caption on the last row (when the
/// area has at least four rows, so the disc keeps three).
fn draw_placeholder(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    state: &CoverState,
    ratio: f64,
) -> Rect {
    if area.width == 0 || area.height == 0 {
        return area;
    }
    let with_caption = area.height >= 4;
    let disc_area = if with_caption {
        Rect::new(area.x, area.y, area.width, area.height - 1)
    } else {
        area
    };
    let square = fit_square(disc_area, ratio);
    crate::ui::viz::draw_disc(buf, theme, square, 0.0, false, ratio);
    if with_caption {
        let text: String = caption(state).chars().take(area.width as usize).collect();
        let len = text.chars().count() as u16;
        let x = area.x + (area.width - len) / 2;
        let y = area.y + area.height - 1;
        buf.set_string(x, y, text, Style::default().fg(theme.dim).bg(theme.bg));
    }
    square
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theme(bg: Color) -> Theme {
        let mut t = crate::theme::builtins().remove(0);
        t.bg = bg;
        t
    }

    fn picture(w: u32, h: u32) -> Picture {
        let img = RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, 90])
        });
        Picture::new(img, None)
    }

    fn pixel_aspect(r: Rect, ratio: f64) -> f64 {
        r.width as f64 / (r.height as f64 * ratio)
    }

    #[test]
    fn fit_square_is_square_in_pixels_and_centred() {
        for &(w, h, ratio) in &[
            (40u16, 20u16, 2.0f64),
            (80, 10, 2.0),
            (20, 30, 2.0),
            (50, 25, 2.3),
            (60, 20, 1.5),
            (100, 40, 2.0),
        ] {
            let area = Rect::new(3, 5, w, h);
            let sq = fit_square(area, ratio);
            assert!(sq.width <= area.width && sq.height <= area.height);
            assert!(sq.x >= area.x && sq.right() <= area.right());
            assert!(sq.y >= area.y && sq.bottom() <= area.bottom());
            // Within one cell of perfectly square.
            let err = (sq.width as f64 - sq.height as f64 * ratio).abs();
            assert!(err <= 1.0, "{w}x{h} @ {ratio}: {sq:?} off by {err}");
            // Centred, up to rounding.
            let dx = (sq.x - area.x) as i32 - (area.right() - sq.right()) as i32;
            let dy = (sq.y - area.y) as i32 - (area.bottom() - sq.bottom()) as i32;
            assert!(dx.abs() <= 1 && dy.abs() <= 1);
        }
    }

    #[test]
    fn fit_square_limited_by_the_right_axis() {
        // Wide area: height limits.
        let sq = fit_square(Rect::new(0, 0, 80, 10), 2.0);
        assert_eq!((sq.width, sq.height), (20, 10));
        assert_eq!(sq.x, 30);
        // Tall area: width limits.
        let sq = fit_square(Rect::new(0, 0, 20, 30), 2.0);
        assert_eq!((sq.width, sq.height), (20, 10));
        assert_eq!(sq.y, 10);
        // Exact fit.
        let a = Rect::new(2, 2, 40, 20);
        assert_eq!(fit_square(a, 2.0), a);
        assert!((pixel_aspect(sq, 2.0) - 1.0).abs() < 0.1);
    }

    #[test]
    fn fit_square_ratio_changes_the_box() {
        let area = Rect::new(0, 0, 60, 20);
        assert_eq!(fit_square(area, 2.0).width, 40);
        assert_eq!(fit_square(area, 1.0).width, 20);
        assert_eq!(fit_square(area, 3.0).width, 60);
    }

    #[test]
    fn fit_square_degenerate_inputs() {
        let empty = fit_square(Rect::new(4, 4, 0, 10), 2.0);
        assert_eq!((empty.width, empty.height), (0, 0));
        let empty = fit_square(Rect::new(4, 4, 10, 0), 2.0);
        assert_eq!((empty.width, empty.height), (0, 0));
        // Bad ratios fall back to 2.0.
        let a = Rect::new(0, 0, 40, 20);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(fit_square(a, bad), fit_square(a, 2.0));
        }
        // Tiny areas stay inside.
        let tiny = Rect::new(0, 0, 1, 1);
        assert_eq!(fit_square(tiny, 2.0), tiny);
        let narrow = fit_square(Rect::new(0, 0, 1, 9), 2.0);
        assert_eq!((narrow.width, narrow.height), (1, 1));
    }

    #[test]
    fn cell_ratio_from_pixel_sizes() {
        // 100x50 cells, 1000x1000 px: cells are 10 wide, 20 tall.
        assert_eq!(ratio_from_sizes(100, 50, 1000, 1000), Some(2.0));
        assert_eq!(ratio_from_sizes(100, 50, 0, 0), None);
        assert_eq!(ratio_from_sizes(100, 50, 1000, 0), None);
        assert_eq!(ratio_from_sizes(0, 0, 1000, 1000), None);
        assert!(cell_ratio() > 0.0);
    }

    #[test]
    fn image_sampler_uses_the_centre_square() {
        // 4x2 image: columns 1 and 2 form the centre square.
        let mut img = RgbImage::new(4, 2);
        for y in 0..2 {
            for x in 0..4 {
                img.put_pixel(x, y, image::Rgb([x as u8 * 10, y as u8 * 10, 0]));
            }
        }
        let s = ImageSampler { image: &img };
        assert_eq!(s.sample(0.0, 0.0), Some([10, 0, 0]));
        assert_eq!(s.sample(0.99, 0.0), Some([20, 0, 0]));
        assert_eq!(s.sample(0.0, 0.99), Some([10, 10, 0]));
        assert_eq!(s.sample(0.99, 0.99), Some([20, 10, 0]));
        // Out of range clamps instead of panicking.
        assert_eq!(s.sample(5.0, -5.0), Some([20, 0, 0]));
        assert_eq!(s.sample(f32::NAN, 0.0), None);
        let empty = RgbImage::new(0, 0);
        assert_eq!(ImageSampler { image: &empty }.sample(0.5, 0.5), None);
    }

    #[test]
    fn closures_are_samplers() {
        let s = |x: f32, _y: f32| (x < 0.5).then_some([1, 2, 3]);
        assert_eq!(Sampler::sample(&s, 0.1, 0.0), Some([1, 2, 3]));
        assert_eq!(Sampler::sample(&s, 0.9, 0.0), None);
    }

    #[test]
    fn blit_writes_glyphs_and_skips_empty_cells() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 3));
        buf[(2, 1)].set_symbol("x");
        let mut r = Rendered::empty(2, 2);
        r.cells[0] = Some(Glyph {
            ch: '@',
            fg: [1, 2, 3],
            bg: None,
        });
        r.cells[3] = Some(Glyph {
            ch: '\u{28FF}',
            fg: [9, 8, 7],
            bg: Some([4, 4, 4]),
        });
        blit(&mut buf, Rect::new(2, 1, 2, 2), &r, Color::Rgb(5, 5, 5));
        assert_eq!(buf[(2, 1)].symbol(), "@");
        assert_eq!(buf[(2, 1)].fg, Color::Rgb(1, 2, 3));
        assert_eq!(buf[(2, 1)].bg, Color::Rgb(5, 5, 5));
        assert_eq!(buf[(3, 2)].symbol(), "\u{28FF}");
        assert_eq!(buf[(3, 2)].bg, Color::Rgb(4, 4, 4), "own background wins");
        // Empty cells untouched.
        assert_eq!(buf[(3, 1)].symbol(), " ");
        assert_eq!(buf[(3, 1)].bg, Color::Reset);
    }

    #[test]
    fn blit_clips_to_the_buffer() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 3, 2));
        let mut r = Rendered::empty(5, 5);
        for c in r.cells.iter_mut() {
            *c = Some(Glyph {
                ch: '#',
                fg: [0, 0, 0],
                bg: None,
            });
        }
        blit(&mut buf, Rect::new(1, 1, 5, 5), &r, Color::Black);
        assert_eq!(buf[(2, 1)].symbol(), "#");
        assert_eq!(buf[(0, 0)].symbol(), " ");
    }

    #[test]
    fn light_and_dark_backgrounds() {
        assert!(is_light(&theme(Color::Rgb(250, 250, 245))));
        assert!(!is_light(&theme(Color::Rgb(10, 10, 20))));
        assert!(!is_light(&theme(Color::Reset)));
    }

    #[test]
    fn render_cache_reuses_until_the_key_changes() {
        let key = |w, theme: &str, picture| RenderKey {
            width: w,
            height: 4,
            mode: CoverMode::Braille,
            theme: theme.to_string(),
            picture,
        };
        let mut cache = RenderCache::default();
        let calls = std::cell::Cell::new(0);
        let go = |cache: &mut RenderCache, k: RenderKey| {
            cache.get_or_render(k, || {
                calls.set(calls.get() + 1);
                Rendered::empty(1, 1)
            });
        };
        go(&mut cache, key(8, "a", 1));
        go(&mut cache, key(8, "a", 1));
        go(&mut cache, key(9, "a", 1));
        go(&mut cache, key(9, "b", 1));
        go(&mut cache, key(9, "b", 2));
        go(&mut cache, key(9, "b", 2));
        assert_eq!(calls.get(), 4);
        cache.clear();
        go(&mut cache, key(9, "b", 2));
        assert_eq!(calls.get(), 5);
    }

    fn text_of(buf: &Buffer, row: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf[(x, row)].symbol().to_string())
            .collect()
    }

    #[test]
    fn not_ready_draws_the_still_disc_with_a_caption() {
        let th = theme(Color::Rgb(10, 10, 20));
        for (state, want) in [
            (CoverState::Idle, "cover off"),
            (CoverState::Loading, "loading cover\u{2026}"),
            (CoverState::Missing, "no cover"),
        ] {
            let area = Rect::new(0, 0, 40, 14);
            let mut buf = Buffer::empty(area);
            let mut cache = RenderCache::default();
            let sq = draw(
                &mut buf,
                area,
                &th,
                &state,
                CoverMode::Braille,
                &mut cache,
                None,
            );
            assert!(sq.width > 0 && sq.height > 0);
            assert!(sq.bottom() < area.bottom(), "caption row stays free");
            assert!(text_of(&buf, 13).contains(want), "{state:?}");
            // The disc put something on the screen.
            let drawn = (0..13).any(|y| text_of(&buf, y).trim() != "");
            assert!(drawn, "{state:?} drew no disc");
        }
    }

    #[test]
    fn not_ready_is_deterministic() {
        let th = theme(Color::Rgb(10, 10, 20));
        let area = Rect::new(0, 0, 30, 12);
        let mut a = Buffer::empty(area);
        let mut b = Buffer::empty(area);
        let mut cache = RenderCache::default();
        draw(
            &mut a,
            area,
            &th,
            &CoverState::Missing,
            CoverMode::Ascii,
            &mut cache,
            None,
        );
        draw(
            &mut b,
            area,
            &th,
            &CoverState::Missing,
            CoverMode::Ascii,
            &mut cache,
            None,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn ready_text_modes_fill_the_square() {
        let th = theme(Color::Rgb(10, 10, 20));
        let state = CoverState::Ready(picture(64, 48));
        let area = Rect::new(1, 1, 50, 14);
        for mode in [
            CoverMode::Quarterblock,
            CoverMode::Halfblock,
            CoverMode::Braille,
            CoverMode::Ascii,
            CoverMode::Kitty,
        ] {
            let mut buf = Buffer::empty(Rect::new(0, 0, 52, 16));
            let mut cache = RenderCache::default();
            let sq = draw(&mut buf, area, &th, &state, mode, &mut cache, None);
            assert_eq!(sq, fit_square(area, cell_ratio()));
            // Something was drawn inside the square and nothing outside it.
            let mut inside = 0;
            for y in 0..16 {
                for x in 0..52 {
                    let drawn = buf[(x, y)].symbol() != " ";
                    let in_sq = x >= sq.x && x < sq.right() && y >= sq.y && y < sq.bottom();
                    assert!(
                        !drawn || in_sq,
                        "{mode:?}: cell ({x},{y}) outside the square"
                    );
                    inside += drawn as u32;
                }
            }
            assert!(inside > 0, "{mode:?} drew nothing");
        }
    }

    #[test]
    fn ready_renders_are_cached_per_mode() {
        let th = theme(Color::Rgb(10, 10, 20));
        let state = CoverState::Ready(picture(32, 32));
        let area = Rect::new(0, 0, 40, 20);
        let mut buf = Buffer::empty(area);
        let mut cache = RenderCache::default();
        draw(
            &mut buf,
            area,
            &th,
            &state,
            CoverMode::Ascii,
            &mut cache,
            None,
        );
        let first = cache.entry.clone().expect("cached");
        assert_eq!(first.0.mode, CoverMode::Ascii);
        draw(
            &mut buf,
            area,
            &th,
            &state,
            CoverMode::Kitty,
            &mut cache,
            None,
        );
        // Kitty without an upload is the half-block stand-in.
        assert_eq!(cache.entry.as_ref().unwrap().0.mode, CoverMode::Halfblock);
        draw(
            &mut buf,
            area,
            &th,
            &state,
            CoverMode::Quarterblock,
            &mut cache,
            None,
        );
        assert_eq!(
            cache.entry.as_ref().unwrap().0.mode,
            CoverMode::Quarterblock
        );
    }

    #[test]
    fn kitty_with_an_id_writes_placeholders_not_text() {
        let th = theme(Color::Rgb(10, 10, 20));
        let state = CoverState::Ready(picture(32, 32));
        let area = Rect::new(0, 0, 40, 20);
        let mut buf = Buffer::empty(area);
        let mut cache = RenderCache::default();
        let sq = draw(
            &mut buf,
            area,
            &th,
            &state,
            CoverMode::Kitty,
            &mut cache,
            Some(7),
        );
        let cell = &buf[(sq.x, sq.y)];
        assert!(cell.symbol().starts_with(crate::ui::kitty::PLACEHOLDER));
        assert_eq!(cell.fg, crate::ui::kitty::id_color(7));
        assert!(cache.entry.is_none(), "no text rendering was made");
    }

    #[test]
    fn small_and_empty_areas_do_not_panic() {
        let th = theme(Color::Rgb(10, 10, 20));
        let mut cache = RenderCache::default();
        for state in [
            CoverState::Idle,
            CoverState::Loading,
            CoverState::Ready(picture(8, 8)),
        ] {
            for (w, h) in [(0, 0), (1, 1), (3, 2), (5, 3), (7, 4), (2, 30)] {
                let area = Rect::new(0, 0, w, h);
                let mut buf = Buffer::empty(area);
                draw(
                    &mut buf,
                    area,
                    &th,
                    &state,
                    CoverMode::Braille,
                    &mut cache,
                    None,
                );
            }
        }
    }
}
