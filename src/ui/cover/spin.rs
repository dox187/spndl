//! The spinning cover disc (`c` spin mode) in the text renderers (plan step
//! V3).
//!
//! Every frame is sampled through [`DiscSampler`] at the current angle and
//! converted as for the still cover. The angle is quantized to
//! [`SPIN_STEPS`] steps; each step is rendered once and kept in a
//! [`SpinCache`] until its [`SpinKey`] changes (resize, renderer, theme or
//! cover change), so after the first turn nothing is recomputed.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::disc::{frame_angle, frame_index, DiscSampler};
use super::{
    ascii, background_rgb, blit, braille, halfblock, is_light, quarterblock, CoverMode, Rendered,
    Rgb,
};
use crate::cover::Picture;
use crate::theme::Theme;

/// Angle steps per turn for the text renderers (3° apart).
pub const SPIN_STEPS: usize = 120;

/// What a cached set of spin frames depends on. `mode` is never `Kitty`
/// (kitty without frames uses the half-block stand-in).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpinKey {
    pub width: u16,
    pub height: u16,
    pub mode: CoverMode,
    pub theme: String,
    pub picture: u64,
}

/// Rendered angle steps of one [`SpinKey`]; dropped as a whole when the key
/// changes.
#[derive(Default)]
pub struct SpinCache {
    key: Option<SpinKey>,
    frames: Vec<Option<Rendered>>,
}

impl SpinCache {
    /// The rendering of `step` (`0..SPIN_STEPS`) for `key`, made by `render`
    /// the first time it is asked for.
    pub fn get_or_render(
        &mut self,
        key: SpinKey,
        step: usize,
        render: impl FnOnce() -> Rendered,
    ) -> &Rendered {
        if self.key.as_ref() != Some(&key) {
            self.key = Some(key);
            self.frames = vec![None; SPIN_STEPS];
        }
        let step = step % SPIN_STEPS;
        self.frames[step].get_or_insert_with(render)
    }

    /// Number of steps rendered for the current key.
    #[allow(dead_code)] // part of the cache API; the app itself only needs get/clear
    pub fn len(&self) -> usize {
        self.frames.iter().filter(|f| f.is_some()).count()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.frames.clear();
    }
}

/// Render one angle step of the disc into `width × height` cells.
/// `mode` Kitty is rendered as braille. `invert` is the braille threshold
/// for light themes, `bg` the theme background the quarter-block fit counts
/// empty samples as.
pub fn render_step(
    picture: &Picture,
    width: u16,
    height: u16,
    mode: CoverMode,
    invert: bool,
    bg: Rgb,
    step: usize,
) -> Rendered {
    let sampler = DiscSampler::new(&picture.image, frame_angle(step, SPIN_STEPS));
    match mode {
        CoverMode::Ascii => ascii::render(&sampler, width, height),
        // Plain colours, nothing to dither.
        CoverMode::Halfblock => halfblock::render(&sampler, width, height),
        // Best fit per cell; deterministic, so frames do not shimmer.
        CoverMode::Quarterblock => quarterblock::render(&sampler, width, height, bg),
        // Ordered dithering: a position-only threshold, so the dots do not
        // crawl from frame to frame the way error diffusion noise would.
        _ => braille::render(
            &sampler,
            width,
            height,
            braille::Options {
                dither: braille::Dither::Ordered,
                invert,
            },
        ),
    }
}

/// Draw the disc at `angle` into the fitted `square` with a text renderer
/// (`Kitty` = half-block stand-in), through `cache`.
pub fn draw(
    buf: &mut Buffer,
    square: Rect,
    theme: &Theme,
    picture: &Picture,
    mode: CoverMode,
    angle: f64,
    cache: &mut SpinCache,
) {
    if square.width == 0 || square.height == 0 {
        return;
    }
    let mode = if mode == CoverMode::Kitty {
        CoverMode::Halfblock
    } else {
        mode
    };
    let key = SpinKey {
        width: square.width,
        height: square.height,
        mode,
        theme: theme.name.clone(),
        picture: picture.id,
    };
    let step = frame_index(angle, SPIN_STEPS);
    let invert = is_light(theme);
    let bg = background_rgb(theme);
    let rendered = cache.get_or_render(key, step, || {
        render_step(picture, square.width, square.height, mode, invert, bg, step)
    });
    blit(buf, square, rendered, theme.bg);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::builtins;
    use image::RgbImage;
    use std::cell::Cell;

    const BG: Rgb = [10, 10, 20];

    fn picture(seed: u32) -> Picture {
        let img = RgbImage::from_fn(64, 48, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 5) as u8, (seed * 40 % 256) as u8])
        });
        Picture::new(img, None)
    }

    fn key(width: u16, mode: CoverMode, theme: &str, picture: u64) -> SpinKey {
        SpinKey {
            width,
            height: 5,
            mode,
            theme: theme.to_string(),
            picture,
        }
    }

    fn marker(n: u16) -> Rendered {
        Rendered::empty(n, 1)
    }

    #[test]
    fn a_step_is_rendered_once() {
        let mut cache = SpinCache::default();
        assert!(cache.is_empty());
        let calls = Cell::new(0);
        let k = key(10, CoverMode::Braille, "a", 1);
        for _ in 0..3 {
            let r = cache.get_or_render(k.clone(), 7, || {
                calls.set(calls.get() + 1);
                marker(3)
            });
            assert_eq!(r.width, 3);
        }
        assert_eq!(calls.get(), 1);
        assert_eq!(cache.len(), 1);
        cache.get_or_render(k.clone(), 8, || marker(4));
        assert_eq!(cache.len(), 2);
        // steps wrap around instead of indexing out of range
        let r = cache.get_or_render(k, 7 + SPIN_STEPS, || marker(9));
        assert_eq!(r.width, 3);
    }

    #[test]
    fn the_cache_is_dropped_when_the_key_changes() {
        let base = key(10, CoverMode::Braille, "a", 1);
        let changed = [
            key(11, CoverMode::Braille, "a", 1),
            SpinKey {
                height: 6,
                ..base.clone()
            },
            key(10, CoverMode::Ascii, "a", 1),
            key(10, CoverMode::Braille, "b", 1),
            key(10, CoverMode::Braille, "a", 2),
        ];
        for other in changed {
            let mut cache = SpinCache::default();
            cache.get_or_render(base.clone(), 0, || marker(1));
            cache.get_or_render(base.clone(), 1, || marker(1));
            assert_eq!(cache.len(), 2);
            let calls = Cell::new(0);
            cache.get_or_render(other.clone(), 0, || {
                calls.set(calls.get() + 1);
                marker(2)
            });
            assert_eq!(calls.get(), 1, "{other:?}");
            assert_eq!(cache.len(), 1, "old frames must be gone for {other:?}");
            // and back again: the first key starts over as well
            cache.get_or_render(base.clone(), 0, || {
                calls.set(calls.get() + 1);
                marker(1)
            });
            assert_eq!(calls.get(), 2);
        }
    }

    #[test]
    fn clear_empties_the_cache() {
        let mut cache = SpinCache::default();
        let k = key(10, CoverMode::Braille, "a", 1);
        cache.get_or_render(k.clone(), 3, || marker(1));
        cache.clear();
        assert!(cache.is_empty());
        let calls = Cell::new(0);
        cache.get_or_render(k, 3, || {
            calls.set(calls.get() + 1);
            marker(1)
        });
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn render_step_has_the_requested_size_in_every_mode() {
        let pic = picture(1);
        for mode in [
            CoverMode::Quarterblock,
            CoverMode::Halfblock,
            CoverMode::Braille,
            CoverMode::Ascii,
            CoverMode::Kitty,
        ] {
            let r = render_step(&pic, 12, 6, mode, false, BG, 5);
            assert_eq!((r.width, r.height), (12, 6), "{mode:?}");
            assert_eq!(r.cells.len(), 72);
        }
        let r = render_step(&pic, 0, 0, CoverMode::Braille, false, BG, 0);
        assert!(r.cells.is_empty());
    }

    #[test]
    fn render_step_shows_a_disc_with_a_hole() {
        let pic = picture(1);
        for mode in [
            CoverMode::Quarterblock,
            CoverMode::Halfblock,
            CoverMode::Braille,
            CoverMode::Ascii,
        ] {
            let r = render_step(&pic, 21, 11, mode, false, BG, 0);
            // corners are outside the disc, the middle of a side is on it
            assert!(r.get(0, 0).is_none(), "{mode:?} corner");
            assert!(r.get(20, 10).is_none(), "{mode:?} corner");
            assert!(r.get(15, 5).is_some(), "{mode:?} body");
            assert!(r.get(5, 5).is_some(), "{mode:?} body");
        }
    }

    #[test]
    fn halfblock_frames_differ_between_steps_and_use_both_colours() {
        let pic = picture(1);
        let a = render_step(&pic, 21, 11, CoverMode::Halfblock, false, BG, 0);
        let b = render_step(
            &pic,
            21,
            11,
            CoverMode::Halfblock,
            false,
            BG,
            SPIN_STEPS / 4,
        );
        assert_ne!(a, b);
        assert!(a
            .cells
            .iter()
            .flatten()
            .all(|g| g.ch == '\u{2580}' || g.ch == '\u{2584}'));
        assert!(a.cells.iter().flatten().any(|g| g.bg.is_some()));
    }

    #[test]
    fn quarterblock_frames_differ_between_steps_and_use_block_glyphs() {
        let pic = picture(1);
        let a = render_step(&pic, 21, 11, CoverMode::Quarterblock, false, BG, 0);
        let b = render_step(
            &pic,
            21,
            11,
            CoverMode::Quarterblock,
            false,
            BG,
            SPIN_STEPS / 4,
        );
        assert_ne!(a, b);
        let glyphs: Vec<char> = super::quarterblock::GLYPHS.iter().map(|g| g.0).collect();
        assert!(a.cells.iter().flatten().all(|g| glyphs.contains(&g.ch)));
        // The disc edge needs more than the two half blocks.
        assert!(a
            .cells
            .iter()
            .flatten()
            .any(|g| g.ch != '\u{2580}' && g.ch != '\u{2584}' && g.ch != '\u{2588}'));
        let again = render_step(&pic, 21, 11, CoverMode::Quarterblock, false, BG, 0);
        assert_eq!(a, again, "deterministic");
    }

    /// Timing of the quarter-block renderer; run in a release build:
    /// `cargo test --release -- --ignored --nocapture quarterblock_timing`.
    #[test]
    #[ignore]
    fn quarterblock_timing() {
        use std::time::Instant;
        let img = RgbImage::from_fn(600, 600, |x, y| {
            image::Rgb([
                (x * 7 % 256) as u8,
                (y * 3 % 256) as u8,
                ((x ^ y) % 256) as u8,
            ])
        });
        let pic = Picture::new(img, None);
        let (w, h) = (60, 30);
        let t = Instant::now();
        let still = super::quarterblock::render(
            &super::super::ImageSampler { image: &pic.image },
            w,
            h,
            BG,
        );
        let still_t = t.elapsed();
        let t = Instant::now();
        let one = render_step(&pic, w, h, CoverMode::Quarterblock, false, BG, 7);
        let disc_t = t.elapsed();
        let t = Instant::now();
        for step in 0..SPIN_STEPS {
            std::hint::black_box(render_step(
                &pic,
                w,
                h,
                CoverMode::Quarterblock,
                false,
                BG,
                step,
            ));
        }
        let turn_t = t.elapsed();
        let t = Instant::now();
        for step in 0..SPIN_STEPS {
            std::hint::black_box(render_step(
                &pic,
                w,
                h,
                CoverMode::Halfblock,
                false,
                BG,
                step,
            ));
        }
        let half_turn_t = t.elapsed();
        std::hint::black_box((still, one));
        println!(
            "quarterblock {w}x{h}: still {still_t:?}, one disc step {disc_t:?}, \
             {SPIN_STEPS}-step turn {turn_t:?} ({:?}/step); halfblock turn {half_turn_t:?}",
            turn_t / SPIN_STEPS as u32
        );
        assert!(turn_t / (SPIN_STEPS as u32) < std::time::Duration::from_millis(33));
    }

    #[test]
    fn braille_frames_differ_between_steps() {
        let pic = picture(1);
        let a = render_step(&pic, 21, 11, CoverMode::Braille, false, BG, 0);
        let b = render_step(&pic, 21, 11, CoverMode::Braille, false, BG, SPIN_STEPS / 4);
        assert_ne!(a, b);
    }

    #[test]
    fn render_step_is_deterministic() {
        let pic = picture(2);
        let a = render_step(&pic, 14, 7, CoverMode::Braille, false, BG, 33);
        let b = render_step(&pic, 14, 7, CoverMode::Braille, false, BG, 33);
        assert_eq!(a, b);
    }

    #[test]
    fn draw_fills_the_cache_by_step_and_stays_inside_the_square() {
        let theme = builtins().into_iter().next().unwrap();
        let pic = picture(3);
        let area = Rect::new(0, 0, 30, 12);
        let square = Rect::new(8, 1, 14, 7);
        let mut cache = SpinCache::default();
        let mut buf = Buffer::empty(area);
        let blank = buf.clone();
        draw(
            &mut buf,
            square,
            &theme,
            &pic,
            CoverMode::Braille,
            0.0,
            &mut cache,
        );
        assert_eq!(cache.len(), 1);
        // the same step again, and an angle that rounds to it, reuse the frame
        let near = frame_angle(0, SPIN_STEPS) + 0.4 * std::f64::consts::TAU / SPIN_STEPS as f64;
        draw(
            &mut buf,
            square,
            &theme,
            &pic,
            CoverMode::Braille,
            near,
            &mut cache,
        );
        assert_eq!(cache.len(), 1);
        // a quarter turn is another step
        draw(
            &mut buf,
            square,
            &theme,
            &pic,
            CoverMode::Braille,
            std::f64::consts::FRAC_PI_2,
            &mut cache,
        );
        assert_eq!(cache.len(), 2);
        // nothing outside the square was touched
        for y in 0..area.height {
            for x in 0..area.width {
                let inside = x >= square.x
                    && x < square.x + square.width
                    && y >= square.y
                    && y < square.y + square.height;
                if !inside {
                    assert_eq!(buf[(x, y)], blank[(x, y)], "({x},{y})");
                }
            }
        }
        // the square's corner is outside the disc: left empty
        assert_eq!(buf[(square.x, square.y)], blank[(square.x, square.y)]);
    }

    #[test]
    fn kitty_mode_uses_the_halfblock_stand_in() {
        let theme = builtins().into_iter().next().unwrap();
        let pic = picture(4);
        let square = Rect::new(0, 0, 14, 7);
        let mut cache = SpinCache::default();
        let mut buf = Buffer::empty(Rect::new(0, 0, 14, 7));
        draw(
            &mut buf,
            square,
            &theme,
            &pic,
            CoverMode::Kitty,
            1.0,
            &mut cache,
        );
        assert_eq!(cache.len(), 1);
        // asking again with Halfblock hits the same cached frame
        let calls = Cell::new(0);
        let k = SpinKey {
            width: 14,
            height: 7,
            mode: CoverMode::Halfblock,
            theme: theme.name.clone(),
            picture: pic.id,
        };
        cache.get_or_render(k, frame_index(1.0, SPIN_STEPS), || {
            calls.set(calls.get() + 1);
            marker(1)
        });
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn empty_squares_and_cache_survive_draw() {
        let theme = builtins().into_iter().next().unwrap();
        let pic = picture(5);
        let mut cache = SpinCache::default();
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 5));
        draw(
            &mut buf,
            Rect::new(0, 0, 0, 0),
            &theme,
            &pic,
            CoverMode::Ascii,
            0.0,
            &mut cache,
        );
        assert!(cache.is_empty());
        // a square bigger than the buffer is clipped by blit, not a panic
        draw(
            &mut buf,
            Rect::new(5, 2, 20, 10),
            &theme,
            &pic,
            CoverMode::Ascii,
            6.0,
            &mut cache,
        );
        assert_eq!(cache.len(), 1);
    }
}
