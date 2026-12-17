//! The spinning cover disc (`c` spin mode) in kitty mode (plan step V4).
//! Only the cover box draws it; no visualizer shows the cover.
//!
//! [`FRAMES`] pre-rotated RGBA pictures (transparent hole and surroundings,
//! so a theme change needs no new upload), each its own image ID with a
//! virtual placement of the same box. The frame shown is chosen by the
//! foreground colour written into the box's placeholder cells
//! ([`crate::ui::kitty::draw_placeholder`]); switching frames sends no
//! picture data. The frame index comes from the shared spin angle
//! ([`crate::ui::cover::disc::frame_index`]), so a slow tick skips a frame
//! instead of slowing the disc.
//!
//! Frames are made lazily (rotation + PNG encoding + chunking on a worker
//! thread) the first time they are needed: the frame for the current angle
//! first, then a couple ahead of it. The UI thread only writes ready bytes in
//! [`KittyDisc::write_pending`], between two `terminal.draw()` calls.
//!
//! Terminal memory: frames × side × side × 4 ≤ [`BUDGET_BYTES`]
//! ([`frame_side_px`]). A new box size drops every frame and starts again
//! after [`kitty::RESIZE_DEBOUNCE`]. Over SSH the frame count is halved; with
//! [`KITTY_SPIN`] off (or `SPNDL_KITTY_SPIN=0` in the environment) the disc
//! stands still in kitty mode, for terminals where frame switching flickers.

use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use image::{RgbImage, RgbaImage};

use crate::cover::Picture;
use crate::ui::cover::disc;
use crate::ui::kitty;

/// Frames per turn (6° apart).
pub const FRAMES: usize = 60;

/// Upper bound for the terminal image storage of one frame set:
/// frames × side × side × 4 bytes.
pub const BUDGET_BYTES: u64 = 64 * 1024 * 1024;

/// The switch for terminals where frame switching flickers: `false` shows
/// the disc standing still in kitty mode (the text renderers still spin).
/// `SPNDL_KITTY_SPIN=0` (or `off`, `false`, `no`) does the same at run time.
pub const KITTY_SPIN: bool = true;

/// Environment variable that turns the kitty spin off without a rebuild.
pub const SPIN_ENV: &str = "SPNDL_KITTY_SPIN";

/// Frame side cap per cell column: the disc box is `cols` cells wide, and a
/// bitmap much wider than the box in pixels only costs transfer. Generous
/// enough for HiDPI cells.
pub const MAX_PX_PER_COL: u32 = 20;

/// Frame jobs queued on the worker at once. Small, so the worker never
/// works through a backlog of angles that have already gone by.
const MAX_IN_FLIGHT: usize = 3;

/// Frames requested per want(): the current one and this many − 1 ahead of
/// it in the direction of turning.
const LOOKAHEAD: usize = 3;

/// How the kitty disc moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpinPolicy {
    /// Pre-rotated frames, `frames` per turn.
    Spin { frames: usize },
    /// One frame, standing still.
    Still,
}

impl SpinPolicy {
    /// [`FRAMES`] locally; half of them over SSH (`SSH_CONNECTION` set);
    /// [`SpinPolicy::Still`] when [`KITTY_SPIN`] is off or [`SPIN_ENV`] says
    /// so.
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Self {
        Self::from_env_with(get, KITTY_SPIN)
    }

    fn from_env_with(get: &dyn Fn(&str) -> Option<String>, spin: bool) -> Self {
        let env_off = get(SPIN_ENV).is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        });
        if !spin || env_off {
            return SpinPolicy::Still;
        }
        let ssh = get("SSH_CONNECTION").is_some_and(|v| !v.trim().is_empty());
        if ssh {
            SpinPolicy::Spin { frames: FRAMES / 2 }
        } else {
            SpinPolicy::Spin { frames: FRAMES }
        }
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
pub fn render_frame(image: &RgbImage, side_px: u32, angle: f64) -> RgbaImage {
    let side = side_px.max(1) as f32;
    RgbaImage::from_fn(side_px, side_px, |px, py| {
        let x = (px as f32 + 0.5) / side;
        let y = (py as f32 + 0.5) / side;
        match disc::disc_sample(image, x, y, angle) {
            Some([r, g, b]) => image::Rgba([r, g, b, 255]),
            None => image::Rgba([0, 0, 0, 0]),
        }
    })
}

/// Encode `img` as an RGBA PNG (`f=100`); empty on failure (zero size).
pub fn encode_png_rgba(img: &RgbaImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    if img.write_to(&mut out, image::ImageFormat::Png).is_err() {
        return Vec::new();
    }
    out.into_inner()
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// One frame to make.
struct Job {
    gen: u64,
    index: usize,
    id: u32,
    cols: u16,
    rows: u16,
    side: u32,
    angle: f64,
    image: Arc<RgbImage>,
}

/// A made frame: the complete upload escape sequences (empty when the job
/// was skipped as stale or the encoding failed).
struct Done {
    gen: u64,
    index: usize,
    id: u32,
    bytes: Vec<u8>,
}

/// Rotation + PNG + chunking for one job.
fn make_frame(job: &Job) -> Vec<u8> {
    let png = encode_png_rgba(&render_frame(&job.image, job.side, job.angle));
    if png.is_empty() {
        return Vec::new();
    }
    kitty::upload_chunks(&png, job.id, job.cols, job.rows).concat()
}

fn worker(
    jobs: Receiver<Job>,
    done: Sender<Done>,
    current: Arc<AtomicU64>,
    ready: Arc<AtomicUsize>,
) {
    while let Ok(job) = jobs.recv() {
        // A job of a dropped set is answered at once, without work.
        let bytes = if job.gen == current.load(Ordering::Acquire) {
            make_frame(&job)
        } else {
            Vec::new()
        };
        // Counted before sending, so `ready` is never below the number of
        // results waiting in the channel.
        ready.fetch_add(1, Ordering::AcqRel);
        let msg = Done {
            gen: job.gen,
            index: job.index,
            id: job.id,
            bytes,
        };
        if done.send(msg).is_err() {
            break;
        }
    }
}

/// The worker's channel ends, made on the first want().
struct WorkerLink {
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

// ---------------------------------------------------------------------------
// Frame set
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Empty,
    /// Queued on the worker with this ID.
    InFlight(u32),
    /// Uploaded; drawable.
    Live(u32),
    /// The encoding failed; not tried again for this set.
    Failed,
}

/// The frames of one picture in one box.
struct FrameSet {
    picture: u64,
    image: Arc<RgbImage>,
    cols: u16,
    rows: u16,
    side: u32,
    gen: u64,
    /// No job is sent before this (resize debounce).
    start_at: Instant,
    slots: Vec<Slot>,
}

impl FrameSet {
    fn frames(&self) -> usize {
        self.slots.len()
    }

    fn matches(&self, picture: u64, cols: u16, rows: u16) -> bool {
        self.picture == picture && self.cols == cols && self.rows == rows
    }
}

/// Uploads, switches and deletes the kitty disc frames. Its image IDs never
/// collide with the still cover's ([`crate::ui::kitty::Kitty`]).
pub struct KittyDisc {
    policy: SpinPolicy,
    set: Option<FrameSet>,
    /// IDs to delete at the next write.
    stale: Vec<u32>,
    /// Generation of the current set; jobs of other generations are
    /// skipped by the worker and dropped on arrival.
    gen: u64,
    current_gen: Arc<AtomicU64>,
    /// Results sent by the worker and not yet received.
    ready: Arc<AtomicUsize>,
    /// Jobs sent and not yet received back (any generation).
    outstanding: usize,
    link: Option<WorkerLink>,
    /// The worker could not be started; frames are never made (the half-block
    /// spin stands in).
    worker_failed: bool,
    base: u32,
    counter: u32,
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
        Self::with_seed(policy, std::process::id())
    }

    /// IDs from the still cover's base (derived from `seed`, the pid) with
    /// bit 23 flipped, so the two ranges are disjoint.
    fn with_seed(policy: SpinPolicy, seed: u32) -> Self {
        let base = (seed.wrapping_mul(2_654_435_761) & kitty::MAX_ID) ^ 0x80_0000;
        KittyDisc {
            policy,
            set: None,
            stale: Vec::new(),
            gen: 0,
            current_gen: Arc::new(AtomicU64::new(0)),
            ready: Arc::new(AtomicUsize::new(0)),
            outstanding: 0,
            link: None,
            worker_failed: false,
            base,
            counter: 0,
        }
    }

    pub fn policy(&self) -> SpinPolicy {
        self.policy
    }

    fn next_id(&mut self) -> u32 {
        loop {
            let id = self.base.wrapping_add(self.counter) & kitty::MAX_ID;
            self.counter = self.counter.wrapping_add(1);
            let in_use = self.stale.contains(&id)
                || self.set.as_ref().is_some_and(|s| {
                    s.slots
                        .iter()
                        .any(|sl| matches!(sl, Slot::InFlight(x) | Slot::Live(x) if *x == id))
                });
            if id != 0 && !in_use {
                return id;
            }
        }
    }

    /// The image ID to draw for `picture_id` in a `cols` × `rows` box at
    /// `angle`: the frame for that angle if it is uploaded (else the nearest
    /// uploaded frame of the same set), `None` while no frame of exactly
    /// that box is uploaded (the half-block spin stands in).
    pub fn frame_id(&self, picture_id: u64, cols: u16, rows: u16, angle: f64) -> Option<u32> {
        let (cols, rows) = clamp(cols, rows);
        let set = self.set.as_ref()?;
        if !set.matches(picture_id, cols, rows) {
            return None;
        }
        let n = set.frames();
        let want = disc::frame_index(angle, n);
        // Search outwards from the wanted frame, behind first (the frame
        // just shown is the likeliest to be there).
        (0..=n / 2).find_map(|d| {
            [(want + n - d) % n, (want + d) % n]
                .into_iter()
                .find_map(|i| match set.slots[i] {
                    Slot::Live(id) => Some(id),
                    _ => None,
                })
        })
    }

    /// Ask for the frame set of `picture` in a `cols` × `rows` box, the
    /// frame for `angle` first. A new size drops the set and starts again
    /// after [`crate::ui::kitty::RESIZE_DEBOUNCE`]. Called after each draw.
    pub fn want(&mut self, picture: &Picture, cols: u16, rows: u16, angle: f64, now: Instant) {
        let (cols, rows) = clamp(cols, rows);
        let img_side = picture.image.width().min(picture.image.height());
        if cols == 0 || rows == 0 || img_side == 0 {
            return;
        }
        let same = self
            .set
            .as_ref()
            .is_some_and(|s| s.matches(picture.id, cols, rows));
        if !same {
            // Same picture, new box: wait for the size to settle. A new
            // picture (or the first one) starts at once.
            let resize = self.set.as_ref().is_some_and(|s| s.picture == picture.id);
            let start_at = if resize {
                now + kitty::RESIZE_DEBOUNCE
            } else {
                now
            };
            self.drop_set();
            let frames = self.policy().frames();
            let max_px = img_side.min(u32::from(cols) * MAX_PX_PER_COL);
            let side = frame_side_px(frames, BUDGET_BYTES, max_px).max(1);
            self.set = Some(FrameSet {
                picture: picture.id,
                image: Arc::clone(&picture.image),
                cols,
                rows,
                side,
                gen: self.gen,
                start_at,
                slots: vec![Slot::Empty; frames],
            });
        }
        self.dispatch(angle, now);
    }

    /// Queue the frame for `angle` and the next few, as far as the in-flight
    /// limit allows.
    fn dispatch(&mut self, angle: f64, now: Instant) {
        let Some(set) = &self.set else { return };
        if now < set.start_at || self.outstanding >= MAX_IN_FLIGHT {
            return;
        }
        let n = set.frames();
        let first = disc::frame_index(angle, n);
        let todo: Vec<usize> = (0..LOOKAHEAD.min(n))
            .map(|k| (first + k) % n)
            .filter(|&i| set.slots[i] == Slot::Empty)
            .collect();
        if todo.is_empty() || !self.ensure_worker() {
            return;
        }
        for index in todo {
            if self.outstanding >= MAX_IN_FLIGHT {
                break;
            }
            let id = self.next_id();
            let (Some(set), Some(link)) = (&mut self.set, &self.link) else {
                return;
            };
            let job = Job {
                gen: set.gen,
                index,
                id,
                cols: set.cols,
                rows: set.rows,
                side: set.side,
                angle: disc::frame_angle(index, n),
                image: Arc::clone(&set.image),
            };
            if link.jobs.send(job).is_err() {
                // The worker is gone (it panicked): stop trying.
                self.link = None;
                self.worker_failed = true;
                return;
            }
            set.slots[index] = Slot::InFlight(id);
            self.outstanding += 1;
        }
    }

    /// Start the worker if it is not running. False if it cannot run.
    fn ensure_worker(&mut self) -> bool {
        if self.link.is_some() {
            return true;
        }
        if self.worker_failed {
            return false;
        }
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done_rx) = mpsc::channel::<Done>();
        let current = Arc::clone(&self.current_gen);
        let ready = Arc::clone(&self.ready);
        let spawned = std::thread::Builder::new()
            .name("kitty-disc".into())
            .spawn(move || worker(job_rx, done_tx, current, ready));
        match spawned {
            Ok(_) => {
                self.link = Some(WorkerLink {
                    jobs: job_tx,
                    done: done_rx,
                });
                true
            }
            Err(_) => {
                self.worker_failed = true;
                false
            }
        }
    }

    /// Forget the current set: its uploaded frames are deleted at the next
    /// write, its queued jobs are skipped.
    fn drop_set(&mut self) {
        if let Some(set) = self.set.take() {
            for slot in set.slots {
                if let Slot::Live(id) = slot {
                    self.stale.push(id);
                }
            }
        }
        self.gen = self.gen.wrapping_add(1);
        self.current_gen.store(self.gen, Ordering::Release);
    }

    /// Whether [`KittyDisc::write_pending`] has something to do at `now`.
    pub fn has_pending(&self, now: Instant) -> bool {
        let _ = now;
        !self.stale.is_empty() || self.ready.load(Ordering::Acquire) > 0
    }

    /// Write ready frame uploads and due deletes to `out`. Call it only
    /// between two `terminal.draw()` calls. Never waits for the worker.
    pub fn write_pending(&mut self, out: &mut impl Write, now: Instant) -> std::io::Result<()> {
        let _ = now;
        // Deletes first: an ID may be reused right after it was freed.
        self.write_deletes(out)?;
        while let Some(link) = &self.link {
            let done = match link.done.try_recv() {
                Ok(d) => d,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // The worker died: no more frames, nothing pending.
                    self.link = None;
                    self.worker_failed = true;
                    self.outstanding = 0;
                    self.ready.store(0, Ordering::Release);
                    break;
                }
            };
            self.ready.fetch_sub(1, Ordering::AcqRel);
            self.outstanding = self.outstanding.saturating_sub(1);
            let Some(set) = &mut self.set else { continue };
            if done.gen != set.gen || set.slots.get(done.index) != Some(&Slot::InFlight(done.id)) {
                continue;
            }
            if done.bytes.is_empty() {
                set.slots[done.index] = Slot::Failed;
                continue;
            }
            kitty::register(done.id);
            set.slots[done.index] = Slot::Live(done.id);
            out.write_all(&done.bytes)?;
        }
        out.flush()
    }

    fn write_deletes(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        while let Some(id) = self.stale.pop() {
            kitty::unregister(id);
            out.write_all(&kitty::delete_command(id))?;
        }
        Ok(())
    }

    /// Delete every frame and forget pending work (cover change, disc
    /// removal, cover mode or renderer change, exit).
    pub fn clear(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        self.drop_set();
        self.write_deletes(out)?;
        out.flush()
    }
}

fn clamp(cols: u16, rows: u16) -> (u16, u16) {
    (cols.min(kitty::MAX_CELLS), rows.min(kitty::MAX_CELLS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    fn policy(pairs: &[(&str, &str)], spin: bool) -> SpinPolicy {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        SpinPolicy::from_env_with(&|k| map.get(k).cloned(), spin)
    }

    #[test]
    fn policy_from_env() {
        assert_eq!(policy(&[], true), SpinPolicy::Spin { frames: FRAMES });
        assert_eq!(
            policy(&[("SSH_CONNECTION", "10.0.0.1 5555 10.0.0.2 22")], true),
            SpinPolicy::Spin { frames: FRAMES / 2 }
        );
        assert_eq!(
            policy(&[("SSH_CONNECTION", "")], true),
            SpinPolicy::Spin { frames: FRAMES }
        );
        assert_eq!(policy(&[], false), SpinPolicy::Still);
        assert_eq!(policy(&[("SSH_CONNECTION", "x")], false), SpinPolicy::Still);
        for off in ["0", "off", "FALSE", "no"] {
            assert_eq!(policy(&[(SPIN_ENV, off)], true), SpinPolicy::Still);
        }
        assert_eq!(
            policy(&[(SPIN_ENV, "1")], true),
            SpinPolicy::Spin { frames: FRAMES }
        );
        assert_eq!(SpinPolicy::Still.frames(), 1);
        assert_eq!(SpinPolicy::Spin { frames: 0 }.frames(), 1);
        assert_eq!(SpinPolicy::Spin { frames: 60 }.frames(), 60);
    }

    /// V6: the memory budget picks a size under the limit, and the largest
    /// such size.
    #[test]
    fn memory_budget_picks_a_size_under_the_limit() {
        for frames in [1usize, 30, 60, 120] {
            let side = frame_side_px(frames, BUDGET_BYTES, u32::MAX) as u64;
            let cost = |s: u64| frames as u64 * s * s * 4;
            assert!(cost(side) <= BUDGET_BYTES, "{frames} frames, {side} px");
            assert!(cost(side + 1) > BUDGET_BYTES, "{frames} frames not tight");
        }
        let side = frame_side_px(FRAMES, BUDGET_BYTES, u32::MAX);
        assert!((500..=530).contains(&side), "{side}");
        // The cap wins when it is smaller.
        assert_eq!(frame_side_px(FRAMES, BUDGET_BYTES, 300), 300);
        assert_eq!(frame_side_px(0, BUDGET_BYTES, 10), 10);
    }

    #[test]
    fn frame_is_rgba_and_transparent_outside_the_disc() {
        let img = RgbImage::from_pixel(40, 30, image::Rgb([200, 10, 10]));
        let f = render_frame(&img, 32, 0.7);
        assert_eq!(f.dimensions(), (32, 32));
        // Corners are outside the circle, the centre is in the hole.
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31), (16, 16)] {
            assert_eq!(f.get_pixel(x, y)[3], 0, "({x},{y})");
        }
        // Never panics on an empty picture.
        let empty = render_frame(&RgbImage::new(0, 0), 8, 1.0);
        assert!(empty.pixels().all(|p| p[3] == 0));
        assert_eq!(render_frame(&img, 0, 0.0).dimensions(), (0, 0));
    }

    #[test]
    fn rgba_png_round_trips() {
        let img = RgbaImage::from_fn(5, 5, |x, y| {
            image::Rgba([x as u8, y as u8, 7, (x * 50) as u8])
        });
        let png = encode_png_rgba(&img);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let back = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(back, img);
        assert!(encode_png_rgba(&RgbaImage::new(0, 0)).is_empty());
    }

    #[test]
    fn ids_are_disjoint_from_the_still_cover() {
        for seed in [1u32, 4242, 99_999, u32::MAX] {
            let still_base = seed.wrapping_mul(2_654_435_761) & kitty::MAX_ID;
            let mut d = KittyDisc::with_seed(SpinPolicy::Still, seed);
            for _ in 0..200 {
                let id = d.next_id();
                assert_ne!(id, 0);
                assert!(id <= kitty::MAX_ID);
                assert_ne!(id & 0x80_0000, still_base & 0x80_0000);
            }
        }
    }

    fn picture(side: u32) -> Picture {
        Picture::new(
            RgbImage::from_fn(side, side, |x, y| image::Rgb([x as u8, y as u8, 99])),
            None,
        )
    }

    /// Write until `cond` holds or the worker took too long.
    fn pump(d: &mut KittyDisc, out: &mut Vec<u8>, now: Instant, cond: impl Fn(&KittyDisc) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !cond(d) {
            assert!(Instant::now() < deadline, "worker timed out");
            d.write_pending(out, now).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn count(hay: &[u8], needle: &[u8]) -> usize {
        hay.windows(needle.len()).filter(|w| *w == needle).count()
    }

    fn live_ids(d: &KittyDisc) -> Vec<u32> {
        d.set
            .as_ref()
            .map(|s| {
                s.slots
                    .iter()
                    .filter_map(|sl| match sl {
                        Slot::Live(id) => Some(*id),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn new_spawns_nothing_and_has_nothing_to_do() {
        let d = KittyDisc::with_policy(SpinPolicy::Spin { frames: FRAMES });
        assert!(d.link.is_none());
        assert!(!d.has_pending(Instant::now()));
        assert_eq!(d.frame_id(1, 10, 5, 0.0), None);
    }

    #[test]
    fn lazy_upload_current_frame_first() {
        let mut d = KittyDisc::with_seed(SpinPolicy::Spin { frames: 60 }, 7);
        let p = picture(48);
        let now = Instant::now();
        let angle = disc::frame_angle(10, 60);
        d.want(&p, 12, 6, angle, now);
        assert!(d.link.is_some(), "worker spawned on the first want");
        // Lazy: only a few frames are queued, the current one among them.
        let set = d.set.as_ref().unwrap();
        let queued = set
            .slots
            .iter()
            .filter(|s| matches!(s, Slot::InFlight(_)))
            .count();
        assert!((1..=MAX_IN_FLIGHT).contains(&queued));
        assert!(matches!(set.slots[10], Slot::InFlight(_)));
        assert!(set.side <= 48);
        assert_eq!(d.frame_id(p.id, 12, 6, angle), None);

        let mut out = Vec::new();
        pump(&mut d, &mut out, now, |d| live_ids(d).len() == queued);
        let id10 = d.frame_id(p.id, 12, 6, angle).expect("frame 10 live");
        let set = d.set.as_ref().unwrap();
        assert_eq!(set.slots[10], Slot::Live(id10));
        let keys = format!("a=T,U=1,f=100,q=2,i={id10},c=12,r=6,");
        assert_eq!(count(&out, keys.as_bytes()), 1);
        // Only the queued frames were sent.
        assert_eq!(count(&out, b"a=T,U=1"), queued);
        // An angle whose frame is not there yet: the nearest live one.
        let far = disc::frame_angle(30, 60);
        assert!(d.frame_id(p.id, 12, 6, far).is_some());
        // Another box or picture: nothing.
        assert_eq!(d.frame_id(p.id, 13, 6, angle), None);
        assert_eq!(d.frame_id(p.id ^ 1, 12, 6, angle), None);

        // Turning on asks for the next frames.
        d.want(&p, 12, 6, disc::frame_angle(20, 60), now);
        assert!(matches!(
            d.set.as_ref().unwrap().slots[20],
            Slot::InFlight(_)
        ));

        let live = live_ids(&d);
        let mut out = Vec::new();
        d.clear(&mut out).unwrap();
        assert_eq!(deleted_ids(&out).len(), live.len());
    }

    /// IDs named in delete commands.
    fn deleted_ids(out: &[u8]) -> Vec<u32> {
        let s = String::from_utf8_lossy(out);
        s.split("a=d,d=I,i=")
            .skip(1)
            .filter_map(|r| r.split(',').next()?.parse().ok())
            .collect()
    }

    #[test]
    fn clear_deletes_every_frame_and_drops_late_results() {
        let mut d = KittyDisc::with_seed(SpinPolicy::Spin { frames: 60 }, 11);
        let p = picture(32);
        let now = Instant::now();
        let mut out = Vec::new();
        // Fill several frames by walking the angle.
        for step in 0..8 {
            d.want(&p, 10, 5, disc::frame_angle(step, 60), now);
            pump(&mut d, &mut out, now, |d| d.outstanding == 0);
        }
        let live = live_ids(&d);
        assert!(live.len() >= 8, "{live:?}");
        // One more job in flight when clearing: its result must be dropped.
        d.want(&p, 10, 5, disc::frame_angle(40, 60), now);
        let mut out = Vec::new();
        d.clear(&mut out).unwrap();
        let mut deleted = deleted_ids(&out);
        deleted.sort_unstable();
        let mut expected = live.clone();
        expected.sort_unstable();
        assert_eq!(deleted, expected);
        assert_eq!(d.frame_id(p.id, 10, 5, 0.0), None);
        let mut out = Vec::new();
        pump(&mut d, &mut out, now, |d| d.outstanding == 0);
        assert_eq!(count(&out, b"a=T"), 0, "a late frame was uploaded");
        assert!(!d.has_pending(now));
        // Clearing again writes nothing.
        let mut out = Vec::new();
        d.clear(&mut out).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn resize_drops_the_set_and_waits_for_the_debounce() {
        let mut d = KittyDisc::with_seed(SpinPolicy::Spin { frames: 60 }, 3);
        let p = picture(32);
        let t0 = Instant::now();
        let mut out = Vec::new();
        d.want(&p, 10, 5, 0.0, t0);
        pump(&mut d, &mut out, t0, |d| d.outstanding == 0);
        let old = live_ids(&d);
        assert!(!old.is_empty());

        // New size: old frames go at the next write, nothing new is queued
        // before the debounce has passed.
        d.want(&p, 14, 7, 0.0, t0);
        assert_eq!(d.frame_id(p.id, 10, 5, 0.0), None);
        assert_eq!(d.frame_id(p.id, 14, 7, 0.0), None);
        assert!(d.has_pending(t0));
        let mut out = Vec::new();
        d.write_pending(&mut out, t0).unwrap();
        let mut deleted = deleted_ids(&out);
        deleted.sort_unstable();
        let mut old_sorted = old.clone();
        old_sorted.sort_unstable();
        assert_eq!(deleted, old_sorted);
        let t1 = t0 + Duration::from_millis(100);
        d.want(&p, 14, 7, 0.0, t1);
        assert_eq!(d.outstanding, 0, "queued before the debounce");
        // Still dragging: the wait starts again.
        d.want(&p, 16, 8, 0.0, t1);
        d.want(&p, 16, 8, 0.0, t1 + Duration::from_millis(100));
        assert_eq!(d.outstanding, 0);
        let t2 = t1 + kitty::RESIZE_DEBOUNCE;
        d.want(&p, 16, 8, 0.0, t2);
        assert!(d.outstanding > 0);
        let mut out = Vec::new();
        pump(&mut d, &mut out, t2, |d| d.outstanding == 0);
        let id = d.frame_id(p.id, 16, 8, 0.0).unwrap();
        assert!(!old.contains(&id));
        assert_eq!(count(&out, b"c=16,r=8"), live_ids(&d).len());

        // A new picture starts at once, no debounce.
        let q = picture(30);
        d.want(&q, 5, 3, 0.0, t2);
        assert!(d.outstanding > 0);
        let mut out = Vec::new();
        pump(&mut d, &mut out, t2, |d| d.outstanding == 0);
        d.clear(&mut Vec::new()).unwrap();
    }

    #[test]
    fn still_policy_uses_one_frame_for_every_angle() {
        let mut d = KittyDisc::with_seed(SpinPolicy::Still, 5);
        let p = picture(24);
        let now = Instant::now();
        d.want(&p, 8, 4, 1.234, now);
        let mut out = Vec::new();
        pump(&mut d, &mut out, now, |d| d.outstanding == 0);
        let id = d.frame_id(p.id, 8, 4, 0.0).unwrap();
        for a in [0.5, 2.0, 3.9, 6.2] {
            assert_eq!(d.frame_id(p.id, 8, 4, a), Some(id));
            d.want(&p, 8, 4, a, now);
        }
        assert_eq!(d.outstanding, 0, "still frame queued again");
        assert_eq!(count(&out, b"a=T"), 1);
        d.clear(&mut Vec::new()).unwrap();
    }

    #[test]
    fn oversized_box_is_clamped_like_the_still_cover() {
        let mut d = KittyDisc::with_seed(SpinPolicy::Still, 9);
        let p = picture(16);
        let now = Instant::now();
        d.want(&p, 1000, 400, 0.0, now);
        let mut out = Vec::new();
        pump(&mut d, &mut out, now, |d| d.outstanding == 0);
        let m = kitty::MAX_CELLS;
        assert!(d.frame_id(p.id, 1000, 400, 0.0).is_some());
        assert!(d.frame_id(p.id, m, m, 0.0).is_some());
        assert_eq!(count(&out, format!("c={m},r={m}").as_bytes()), 1);
        // Zero-sized boxes and empty pictures are ignored.
        let mut e = KittyDisc::with_seed(SpinPolicy::Still, 9);
        e.want(&p, 0, 4, 0.0, now);
        e.want(&Picture::new(RgbImage::new(0, 0), None), 4, 4, 0.0, now);
        assert!(e.set.is_none() && e.link.is_none());
        d.clear(&mut Vec::new()).unwrap();
    }
}
