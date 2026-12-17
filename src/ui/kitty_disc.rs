//! The spinning cover disc in kitty mode (plan step V4).
//!
//! [`FRAMES`] pre-rotated RGBA pictures (transparent hole and surroundings,
//! so a theme change needs no new upload), each its own image ID with a
//! virtual placement of the same box. The frame shown is chosen by the
//! foreground colour written into the box's placeholder cells
//! ([`crate::ui::kitty::draw_placeholder`]); switching frames sends no
//! picture data. The frame index comes from the shared spin angle
//! ([`crate::ui::cover::disc::frame_index`]).
//!
//! Frames are made lazily (rotation + PNG encoding on a worker thread) the
//! first time they are needed; the UI thread only writes ready bytes in
//! [`KittyDisc::write_pending`], between two `terminal.draw()` calls.

// Skeleton: parts are unused until the step lands; its owner removes this.
#![allow(dead_code)]

use std::io::Write;
use std::time::Instant;

use image::{RgbImage, RgbaImage};

use crate::cover::Picture;

/// Frames per turn (6° apart).
pub const FRAMES: usize = 60;

/// Upper bound for the terminal image storage of one frame set:
/// frames × side × side × 4 bytes.
pub const BUDGET_BYTES: u64 = 64 * 1024 * 1024;

/// The switch for terminals where frame switching flickers: `false` shows
/// the disc standing still in kitty mode (the text renderers still spin).
pub const KITTY_SPIN: bool = true;

/// How the kitty disc moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpinPolicy {
    /// Pre-rotated frames, `frames` per turn.
    Spin { frames: usize },
    /// One frame, standing still.
    Still,
}

impl SpinPolicy {
    /// [`FRAMES`] locally; fewer frames (or standing) over SSH
    /// (`SSH_CONNECTION` set); [`SpinPolicy::Still`] when [`KITTY_SPIN`] is
    /// off.
    ///
    /// Stub until V4 lands: always the full frame count.
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let _ = get;
        SpinPolicy::Spin { frames: FRAMES }
    }

    /// Number of frames uploaded per turn (1 when standing).
    pub fn frames(self) -> usize {
        match self {
            SpinPolicy::Spin { frames } => frames.max(1),
            SpinPolicy::Still => 1,
        }
    }
}

/// The largest frame side in pixels, at most `max_px`, for which `frames`
/// RGBA frames fit in `budget_bytes`.
pub fn frame_side_px(frames: usize, budget_bytes: u64, max_px: u32) -> u32 {
    let per_frame = budget_bytes / (frames.max(1) as u64 * 4);
    let side = (per_frame as f64).sqrt().floor() as u64;
    (side.min(max_px as u64)) as u32
}

/// One frame: the disc of `image` at `angle`, `side_px` square, RGBA with
/// alpha 0 wherever [`crate::ui::cover::disc::disc_sample`] is empty.
///
/// Stub until V4 lands: fully transparent.
pub fn render_frame(image: &RgbImage, side_px: u32, angle: f64) -> RgbaImage {
    let _ = (image, angle);
    RgbaImage::new(side_px, side_px)
}

/// Uploads, switches and deletes the kitty disc frames. Its image IDs never
/// collide with the still cover's ([`crate::ui::kitty::Kitty`]).
pub struct KittyDisc {
    policy: SpinPolicy,
}

impl Default for KittyDisc {
    fn default() -> Self {
        Self::new()
    }
}

impl KittyDisc {
    /// Policy from the process environment. Spawns no thread yet.
    pub fn new() -> Self {
        Self::with_policy(SpinPolicy::from_env(&|k| std::env::var(k).ok()))
    }

    pub fn with_policy(policy: SpinPolicy) -> Self {
        KittyDisc { policy }
    }

    pub fn policy(&self) -> SpinPolicy {
        self.policy
    }

    /// The image ID to draw for `picture_id` in a `cols` × `rows` box at
    /// `angle`: the frame for that angle if it is uploaded (else the nearest
    /// uploaded frame of the same set), `None` while no frame of exactly
    /// that box is uploaded (the braille spin stands in).
    ///
    /// Stub until V4 lands: always `None`.
    pub fn frame_id(&self, picture_id: u64, cols: u16, rows: u16, angle: f64) -> Option<u32> {
        let _ = (picture_id, cols, rows, angle);
        None
    }

    /// Ask for the frame set of `picture` in a `cols` × `rows` box, the
    /// frame for `angle` first. A new size drops the set and starts again
    /// after [`crate::ui::kitty::RESIZE_DEBOUNCE`]. Called after each draw.
    ///
    /// Stub until V4 lands: does nothing.
    pub fn want(&mut self, picture: &Picture, cols: u16, rows: u16, angle: f64, now: Instant) {
        let _ = (picture, cols, rows, angle, now);
    }

    /// Whether [`KittyDisc::write_pending`] has something to do at `now`.
    pub fn has_pending(&self, now: Instant) -> bool {
        let _ = now;
        false
    }

    /// Write ready frame uploads and due deletes to `out`. Call it only
    /// between two `terminal.draw()` calls.
    pub fn write_pending(&mut self, out: &mut impl Write, now: Instant) -> std::io::Result<()> {
        let _ = now;
        out.flush()
    }

    /// Delete every frame and forget pending work (cover change, disc
    /// removal, renderer or visualizer change, exit).
    pub fn clear(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        out.flush()
    }
}
