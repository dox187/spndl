//! The spinning cover disc in the text renderers (plan step V3).
//!
//! Every frame is sampled through [`DiscSampler`] at the current angle and
//! converted as for the still cover. The angle is quantized to
//! [`SPIN_STEPS`] steps; each step is rendered once and kept in a
//! [`SpinCache`] until its [`SpinKey`] changes (resize, renderer, theme or
//! cover change), so after the first turn nothing is recomputed.

// Skeleton: parts are unused until the step lands; its owner removes this.
#![allow(dead_code)]

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::disc::{frame_angle, frame_index, DiscSampler};
use super::{ascii, blit, braille, is_light, CoverMode, Rendered};
use crate::cover::Picture;
use crate::theme::Theme;

/// Angle steps per turn for braille and ASCII (3° apart).
pub const SPIN_STEPS: usize = 120;

/// What a cached set of spin frames depends on. `mode` is never `Kitty`
/// (kitty without frames uses the braille stand-in).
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
    pub fn len(&self) -> usize {
        self.frames.iter().filter(|f| f.is_some()).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.frames.clear();
    }
}

/// Render one angle step of the disc into `width × height` cells.
/// `mode` Kitty is rendered as braille.
pub fn render_step(
    picture: &Picture,
    width: u16,
    height: u16,
    mode: CoverMode,
    invert: bool,
    step: usize,
) -> Rendered {
    let sampler = DiscSampler {
        image: &picture.image,
        angle: frame_angle(step, SPIN_STEPS),
    };
    match mode {
        CoverMode::Ascii => ascii::render(&sampler, width, height),
        // Stub until V3 lands: Floyd-Steinberg; V3 switches to ordered.
        _ => braille::render(
            &sampler,
            width,
            height,
            braille::Options {
                dither: braille::Dither::FloydSteinberg,
                invert,
            },
        ),
    }
}

/// Draw the disc at `angle` into the fitted `square` with the braille or
/// ASCII renderer (`Kitty` = braille stand-in), through `cache`.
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
        CoverMode::Braille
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
    let rendered = cache.get_or_render(key, step, || {
        render_step(picture, square.width, square.height, mode, invert, step)
    });
    blit(buf, square, rendered, theme.bg);
}
