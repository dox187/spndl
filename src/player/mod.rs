//! Playback engine. A dedicated thread owns the audio source and a cpal output
//! stream; the UI talks to it over a channel and reads shared atomics.
//!
//! Data path: source (direct disc reads, cdparanoia or demo synth; 44.1 kHz stereo f32)
//!   -> optional linear resampler (if the output device isn't at 44.1 kHz)
//!   -> ring buffer with track markers -> cpal callback (volume, visualizer
//!   tap, position count, track switch at markers).

mod dump;
pub mod source;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub use source::{Paranoia, PlaySpec, Segment, SourceKind};

pub const SRC_RATE: u32 = 44100;
/// Seconds of audio buffered ahead of the output. Optical drives hiccup now
/// and then (spin-up, re-seeks, a hard-to-read spot), and cdparanoia only
/// writes in ~16 s bursts with seconds of silence between them; the buffer has
/// to ride that out without an audible gap.
const BUFFER_SECS: usize = 5;
/// Audio buffered after a start or seek before the output begins consuming,
/// so the first moments of a track don't stutter while the drive settles.
const PRIME_SECS: usize = 1;
/// Source reads per engine pass while the buffer is filling, so commands
/// (skip, stop, seek) still get handled promptly during the initial fill.
const FILL_BATCH: usize = 8;
/// Samples of recent audio kept for the visualizers (~46 ms per 2048 frames).
const VIZ_CAP: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Stopped = 0,
    Playing = 1,
    Paused = 2,
}

#[derive(Debug)]
pub enum Cmd {
    /// Start a run (see `PlaySpec`) `start_frame` frames into its first
    /// segment. Clears the ring, resets the resampler and primes again.
    Play {
        spec: PlaySpec,
        start_frame: u64,
    },
    TogglePause,
    /// Sequential-playback switch (derived by the app from shuffle/repeat).
    /// `true`: play through the run's boundaries without a gap. `false`: stop
    /// reading at the next boundary and end the run there (`TrackEnded`); if
    /// the engine already read past a boundary, the ring is cut at the first
    /// marker (G7). Default until first sent: `false`.
    Continue(bool),
    Stop,
    Shutdown,
}

#[derive(Debug)]
pub enum PlayerEvent {
    /// The run is over: its last delivered frame has been played (the ring
    /// drained). With gapless playback this no longer fires at every track.
    TrackEnded,
    Error(String),
}

/// Track and position read together (see `Shared::snapshot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub state: State,
    /// Track index (into `DiscInfo::tracks`) of the frame last handed to the
    /// audio device.
    pub track_index: usize,
    /// Position within that track, in source (44.1 kHz) frames.
    pub pos_frames: u64,
}

/// Track and position counters, written by the output callback (at markers
/// and after every block) and by the engine (`Play`, `Stop`), always under
/// the ring lock first; read as one unit by `Shared::snapshot()`.
#[derive(Clone, Copy, Debug, Default)]
struct Pos {
    track_index: usize,
    /// Source-domain frame within `track_index` the device count started at.
    base_frames: u64,
    /// Device-domain frames consumed by the output callback since then.
    dev_frames: u64,
}

pub struct Shared {
    state: AtomicU8,
    /// Track and position; a tiny critical section, never held for long.
    pos: Mutex<Pos>,
    dev_rate: AtomicU32,
    /// False after a start/seek until PRIME_SECS are buffered (or the source
    /// ended); the output plays silence without consuming meanwhile.
    primed: AtomicBool,
    /// True once the run's source has delivered its last frame (end of run,
    /// a stop at a boundary or a cut). Silence after that is the run's end,
    /// not an underrun.
    src_done: AtomicBool,
    pub volume: AtomicU8,
    /// Frames of silence emitted while playing and primed (ring ran dry).
    underrun: AtomicU64,
    /// Recent output samples for the visualizers.
    pub viz: Mutex<VecDeque<(f32, f32)>>,
    /// G9 debug switch: consumed ring samples go to the dump writer thread.
    dump: Option<dump::DumpTx>,
}

impl Shared {
    fn new(volume: u8) -> Self {
        Self {
            state: AtomicU8::new(State::Stopped as u8),
            pos: Mutex::new(Pos::default()),
            dev_rate: AtomicU32::new(SRC_RATE),
            primed: AtomicBool::new(false),
            src_done: AtomicBool::new(false),
            volume: AtomicU8::new(volume),
            underrun: AtomicU64::new(0),
            viz: Mutex::new(VecDeque::with_capacity(VIZ_CAP)),
            dump: None,
        }
    }

    pub fn state(&self) -> State {
        match self.state.load(Relaxed) {
            1 => State::Playing,
            2 => State::Paused,
            _ => State::Stopped,
        }
    }

    fn set_state(&self, s: State) {
        self.state.store(s as u8, Relaxed);
    }

    fn lock_pos(&self) -> std::sync::MutexGuard<'_, Pos> {
        self.pos.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// State, track and position in one consistent read: the track index
    /// and the position always belong to each other, even while the output
    /// callback is switching tracks at a marker.
    pub fn snapshot(&self) -> Snapshot {
        let rate = self.dev_rate.load(Relaxed).max(1) as u64;
        let pos = *self.lock_pos();
        Snapshot {
            state: self.state(),
            track_index: pos.track_index,
            pos_frames: pos.base_frames + pos.dev_frames * SRC_RATE as u64 / rate,
        }
    }

    /// Playback position within the current track, in source (44.1 kHz) frames.
    pub fn pos_frames(&self) -> u64 {
        self.snapshot().pos_frames
    }

    /// Total frames of silence emitted while playing and primed since the
    /// player started (never reset). Non-zero means the buffer ran dry.
    /// Silence after a run's source has ended is not counted. (The G9 dump
    /// writes it to `<path>.underrun`; outside tests nothing reads this yet.)
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn underrun_frames(&self) -> u64 {
        self.underrun.load(Relaxed)
    }

    pub fn pos_secs(&self) -> f64 {
        self.pos_frames() as f64 / SRC_RATE as f64
    }
}

pub struct Player {
    tx: Sender<Cmd>,
    pub shared: Arc<Shared>,
    pub events: Receiver<PlayerEvent>,
    handle: Option<JoinHandle<()>>,
}

impl Player {
    pub fn spawn(volume: u8) -> Player {
        let (tx, rx) = channel();
        let (etx, events) = channel();
        let mut shared = Shared::new(volume.min(100));
        shared.dump = dump::from_env();
        let shared = Arc::new(shared);
        let shared2 = shared.clone();
        let handle = std::thread::Builder::new()
            .name("player".into())
            .spawn(move || run_engine(rx, etx, shared2))
            .expect("spawn player thread");
        Player {
            tx,
            shared,
            events,
            handle: Some(handle),
        }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

// ---------------------------------------------------------------------------

/// Linear resampler for when the output device won't do 44.1 kHz.
struct Resampler {
    /// Input frames advanced per output frame (in_rate / out_rate).
    step: f64,
    frac: f64,
    last: (f32, f32),
    primed: bool,
    passthrough: bool,
}

impl Resampler {
    fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            step: in_rate as f64 / out_rate.max(1) as f64,
            frac: 0.0,
            last: (0.0, 0.0),
            primed: false,
            passthrough: in_rate == out_rate,
        }
    }

    fn reset(&mut self) {
        self.frac = 0.0;
        self.primed = false;
        self.last = (0.0, 0.0);
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        for fr in input.as_chunks::<2>().0 {
            let cur = (fr[0], fr[1]);
            if !self.primed {
                self.primed = true;
                self.last = cur;
                continue;
            }
            while self.frac < 1.0 {
                let f = self.frac as f32;
                out.push(self.last.0 + (cur.0 - self.last.0) * f);
                out.push(self.last.1 + (cur.1 - self.last.1) * f);
                self.frac += self.step;
            }
            self.frac -= 1.0;
            self.last = cur;
        }
    }
}

/// The ring buffer between the engine thread and the output callback, under
/// one lock.
#[derive(Default)]
pub(crate) struct Ring {
    /// Interleaved stereo samples at the device rate.
    pub samples: VecDeque<f32>,
    /// Track boundaries waiting in `samples`, oldest first.
    pub markers: VecDeque<Marker>,
    /// Output frames popped from `samples` since the last `clear()`: the
    /// absolute frame number of the front of the ring.
    pub head: u64,
}

/// A track boundary inside the ring.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Marker {
    /// Absolute ring frame (see `Ring::head`) of the first frame of the new
    /// track: the boundary sits right before it.
    pub at: u64,
    /// Track that starts at the boundary.
    pub track_index: usize,
}

impl Ring {
    fn clear(&mut self) {
        self.samples.clear();
        self.markers.clear();
        self.head = 0;
    }

    /// Absolute ring frame just past the last buffered sample (where the
    /// next pushed frame lands).
    fn tail(&self) -> u64 {
        self.head + (self.samples.len() / 2) as u64
    }

    /// G7: drop everything from the first marker on (the samples of the
    /// buffered continuation and every later marker). Returns whether
    /// anything was cut.
    fn cut_at_first_marker(&mut self) -> bool {
        let Some(m) = self.markers.front().copied() else {
            return false;
        };
        let keep = (m.at.saturating_sub(self.head) * 2) as usize;
        self.samples.truncate(keep);
        self.markers.clear();
        true
    }
}

/// Fill one output block from the ring: visualizer tap (fed the samples
/// before the volume, so the volume never affects the visualizers), volume,
/// position count, track switch at markers, underrun count. `out` is interleaved with
/// `channels` channels (mono gets the L/R average, extra channels silence).
/// This is the whole body of the cpal callback.
pub(crate) fn render(shared: &Shared, ring: &Mutex<Ring>, out: &mut [f32], channels: usize) {
    if shared.state() != State::Playing || !shared.primed.load(Relaxed) {
        out.fill(0.0);
        return;
    }
    let vol = shared.volume.load(Relaxed).min(100) as f32 / 100.0;
    let gain = vol * vol;
    // Blocking lock: the engine only holds it for a few µs (a len check or
    // one chunk copy). try_lock() here used to turn every such collision into
    // a whole period of silence.
    let mut ring = ring.lock().unwrap_or_else(|p| p.into_inner());
    let mut viz = shared.viz.try_lock().ok();
    let mut dump = shared.dump.as_ref().map(|_| Vec::with_capacity(out.len()));
    // Frames consumed since the last track switch in this block (or since
    // the block started), and the track switched to, if any.
    let mut consumed = 0u64;
    let mut switched: Option<usize> = None;
    let mut silent = 0u64;
    for frame in out.chunks_mut(channels) {
        if ring.samples.len() >= 2 {
            // The frame at a marker is the first of a new track: switch
            // before counting it. Several markers can wait, but never two at
            // the same frame (a segment is at least one frame long); still,
            // take every marker that is due.
            while ring.markers.front().is_some_and(|m| m.at <= ring.head) {
                let m = ring.markers.pop_front().unwrap();
                switched = Some(m.track_index);
                consumed = 0;
            }
            let l = ring.samples.pop_front().unwrap_or(0.0);
            let r = ring.samples.pop_front().unwrap_or(0.0);
            ring.head += 1;
            if let Some(d) = dump.as_mut() {
                d.push(dump::to_s16(l));
                d.push(dump::to_s16(r));
            }
            if let Some(v) = viz.as_deref_mut() {
                if v.len() >= VIZ_CAP {
                    v.pop_front();
                }
                v.push_back((l, r));
            }
            let (l, r) = (l * gain, r * gain);
            if channels == 1 {
                frame[0] = (l + r) * 0.5;
            } else {
                frame[0] = l;
                frame[1] = r;
                for s in &mut frame[2..] {
                    *s = 0.0;
                }
            }
            consumed += 1;
        } else {
            frame.fill(0.0);
            silent += 1;
        }
    }
    // Still under the ring lock, so a concurrent Play/Stop (which resets the
    // position under the same lock) can't interleave with this update.
    if let Some(t) = switched {
        *shared.lock_pos() = Pos {
            track_index: t,
            base_frames: 0,
            dev_frames: consumed,
        };
    } else if consumed > 0 {
        shared.lock_pos().dev_frames += consumed;
    }
    drop(ring);
    if silent > 0 && !shared.src_done.load(Relaxed) {
        shared.underrun.fetch_add(silent, Relaxed);
    }
    if let (Some(tx), Some(d)) = (shared.dump.as_ref(), dump) {
        if !d.is_empty() {
            tx.send(d, shared.underrun.load(Relaxed));
        }
    }
}

fn build_stream(
    shared: Arc<Shared>,
    ring: Arc<Mutex<Ring>>,
    etx: Sender<PlayerEvent>,
) -> Result<(cpal::Stream, u32)> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .context("no audio output device found")?;

    // Prefer a native 44.1 kHz stereo f32 config; otherwise take the default
    // and resample into it.
    let mut config: Option<cpal::StreamConfig> = None;
    if let Ok(configs) = device.supported_output_configs() {
        for c in configs {
            if c.channels() >= 2
                && c.sample_format() == cpal::SampleFormat::F32
                && c.min_sample_rate().0 <= SRC_RATE
                && c.max_sample_rate().0 >= SRC_RATE
            {
                config = Some(c.with_sample_rate(cpal::SampleRate(SRC_RATE)).config());
                break;
            }
        }
    }
    let config = match config {
        Some(c) => c,
        None => {
            let def = device.default_output_config().context("no output config")?;
            if def.sample_format() != cpal::SampleFormat::F32 {
                anyhow::bail!("output device has no f32 config");
            }
            def.config()
        }
    };
    let rate = config.sample_rate.0;
    let channels = config.channels as usize;

    let stream = device
        .build_output_stream(
            &config,
            move |out: &mut [f32], _| render(&shared, &ring, out, channels),
            move |err| {
                let _ = etx.send(PlayerEvent::Error(format!("audio stream: {err}")));
            },
            None,
        )
        .context("build audio output stream")?;
    stream.play().context("start audio output stream")?;
    Ok((stream, rate))
}

/// Opens the audio source for a run; `source::create` in production, a
/// scripted source in tests.
pub(crate) type SourceFactory =
    Box<dyn FnMut(&PlaySpec, u64) -> Result<Box<dyn source::AudioSource>> + Send>;

/// The engine loop's state. `handle()` applies one command, `step()` does one
/// fill pass; the thread in `run_engine()` only feeds them.
///
/// Boundaries: a source never returns frames of two segments in one read, so
/// the part of a run before a boundary and the part after it always go
/// through the resampler as separate blocks, and the marker lands at the
/// exact output frame where the new track starts. Nothing is cleared, primed
/// or reset at a boundary (the resampler keeps its state, so the join is
/// continuous); only `Play` and `Stop` do that.
pub(crate) struct Engine {
    shared: Arc<Shared>,
    ring: Arc<Mutex<Ring>>,
    etx: Sender<PlayerEvent>,
    factory: SourceFactory,
    /// Ring capacity and priming threshold, in interleaved device-rate samples.
    ring_cap: usize,
    prime_cap: usize,
    src: Option<Box<dyn source::AudioSource>>,
    /// The source delivers nothing more for this run (its end, a stop at a
    /// boundary, or a cut); the ring drains into `TrackEnded`.
    eof: bool,
    /// A run is in progress and owes the app a `TrackEnded`.
    active: bool,
    rs: Resampler,
    src_buf: Vec<f32>,
    out_buf: Vec<f32>,
    /// Last `Cmd::Continue` value (sequential playback through boundaries).
    continue_run: bool,
}

impl Engine {
    pub(crate) fn new(
        shared: Arc<Shared>,
        ring: Arc<Mutex<Ring>>,
        dev_rate: u32,
        etx: Sender<PlayerEvent>,
        factory: SourceFactory,
    ) -> Self {
        shared.dev_rate.store(dev_rate, Relaxed);
        let ring_cap = dev_rate as usize * 2 * BUFFER_SECS;
        let prime_cap = dev_rate as usize * 2 * PRIME_SECS;
        ring.lock().unwrap().samples.reserve(ring_cap + 16384);
        Self {
            shared,
            ring,
            etx,
            factory,
            ring_cap,
            prime_cap,
            src: None,
            eof: false,
            active: false,
            rs: Resampler::new(SRC_RATE, dev_rate),
            src_buf: vec![0f32; 8192],
            out_buf: Vec::with_capacity(16384),
            continue_run: false,
        }
    }

    fn lock_ring(&self) -> std::sync::MutexGuard<'_, Ring> {
        self.ring.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The source is finished for this run: drop it and let the ring drain.
    fn end_reading(&mut self) {
        self.eof = true;
        self.src = None;
        self.shared.src_done.store(true, Relaxed);
    }

    /// Apply one command. `Cmd::Shutdown` is the caller's business (ignored).
    pub(crate) fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Play { spec, start_frame } => match (self.factory)(&spec, start_frame) {
                Ok(s) => {
                    self.src = Some(s);
                    self.eof = false;
                    self.active = true;
                    self.rs.reset();
                    let shared = &self.shared;
                    let mut ring = self.ring.lock().unwrap_or_else(|p| p.into_inner());
                    ring.clear();
                    *shared.lock_pos() = Pos {
                        track_index: spec.first_track_index(),
                        base_frames: start_frame,
                        dev_frames: 0,
                    };
                    shared.primed.store(false, Relaxed);
                    shared.src_done.store(false, Relaxed);
                    shared.set_state(State::Playing);
                }
                Err(e) => {
                    self.src = None;
                    self.active = false;
                    self.shared.set_state(State::Stopped);
                    let _ = self.etx.send(PlayerEvent::Error(format!("{e:#}")));
                }
            },
            Cmd::TogglePause => match self.shared.state() {
                State::Playing => self.shared.set_state(State::Paused),
                State::Paused => self.shared.set_state(State::Playing),
                State::Stopped => {}
            },
            Cmd::Continue(on) => {
                self.continue_run = on;
                // G7: the engine may already have read past a boundary. Cut
                // the ring there and drop the rest of the run, so the run
                // ends where sequential playback stopped being wanted.
                if !on && self.active && self.lock_ring().cut_at_first_marker() {
                    self.end_reading();
                }
            }
            Cmd::Stop => {
                self.src = None;
                self.eof = false;
                self.active = false;
                let shared = &self.shared;
                let mut ring = self.ring.lock().unwrap_or_else(|p| p.into_inner());
                ring.clear();
                let mut pos = shared.lock_pos();
                pos.base_frames = 0;
                pos.dev_frames = 0;
                drop(pos);
                shared.set_state(State::Stopped);
            }
            Cmd::Shutdown => {}
        }
    }

    /// One fill pass: up to FILL_BATCH source reads while the ring has room,
    /// priming, and the end-of-run check. Returns true while the source is
    /// delivering and the ring isn't full yet ("hungry": poll for commands
    /// without waiting so the fill continues at drive speed).
    pub(crate) fn step(&mut self) -> bool {
        let mut hungry = false;
        if self.shared.state() != State::Playing {
            return false;
        }
        if self.src.is_some() && !self.eof {
            let mut room = false;
            let mut got = false;
            for _ in 0..FILL_BATCH {
                room = self.lock_ring().samples.len() < self.ring_cap;
                if !room {
                    break;
                }
                let Some(s) = self.src.as_mut() else { break };
                match s.read_frames(&mut self.src_buf) {
                    Ok(source::Read::Data(0)) => break,
                    Ok(source::Read::Data(frames)) => {
                        got = true;
                        self.out_buf.clear();
                        self.rs
                            .process(&self.src_buf[..frames * 2], &mut self.out_buf);
                        self.lock_ring()
                            .samples
                            .extend(self.out_buf.iter().copied());
                    }
                    Ok(source::Read::Boundary { track_index }) => {
                        got = true;
                        if self.continue_run {
                            // Everything before the boundary is already in
                            // the ring (whole reads, resampled block by
                            // block), so the new track starts at the tail.
                            let mut ring = self.lock_ring();
                            let at = ring.tail();
                            ring.markers.push_back(Marker { at, track_index });
                        } else {
                            // Not sequential: end the run here, the old way.
                            self.end_reading();
                            break;
                        }
                    }
                    Ok(source::Read::Eof) => {
                        self.end_reading();
                        break;
                    }
                    Err(e) => {
                        self.src = None;
                        self.active = false;
                        self.shared.set_state(State::Stopped);
                        let _ = self.etx.send(PlayerEvent::Error(format!("{e:#}")));
                        break;
                    }
                }
            }
            hungry = got && room && !self.eof && self.src.is_some();
        }
        if self.active
            && !self.shared.primed.load(Relaxed)
            && (self.eof || self.lock_ring().samples.len() >= self.prime_cap)
        {
            self.shared.primed.store(true, Relaxed);
        }
        if self.active && self.eof && self.lock_ring().samples.is_empty() {
            self.active = false;
            self.eof = false;
            let _ = self.etx.send(PlayerEvent::TrackEnded);
        }
        hungry
    }
}

fn run_engine(rx: Receiver<Cmd>, etx: Sender<PlayerEvent>, shared: Arc<Shared>) {
    let ring: Arc<Mutex<Ring>> = Arc::new(Mutex::new(Ring::default()));

    // Keep the stream alive for the thread's lifetime. If audio setup fails the
    // UI still runs; the user just sees the error in the status line.
    let (_stream, dev_rate) = match build_stream(shared.clone(), ring.clone(), etx.clone()) {
        Ok((s, r)) => (Some(s), r),
        Err(e) => {
            let _ = etx.send(PlayerEvent::Error(format!("{e:#}")));
            (None, SRC_RATE)
        }
    };
    let mut engine = Engine::new(shared, ring, dev_rate, etx, Box::new(source::create));

    let mut hungry = false;
    loop {
        let msg = if hungry {
            rx.try_recv().map_err(|e| match e {
                TryRecvError::Empty => RecvTimeoutError::Timeout,
                TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
            })
        } else {
            rx.recv_timeout(Duration::from_millis(15))
        };
        match msg {
            Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(cmd) => engine.handle(cmd),
            Err(RecvTimeoutError::Timeout) => {}
        }
        hungry = engine.step();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- engine harness (G1/G2) -------------------------------------------

    /// Scripted source over a fake disc whose sample value (both channels) is
    /// the absolute frame number on the disc. Plays the run's segments in
    /// order, returning `Read::Boundary` between them and `Eof` after the last.
    struct FrameSource {
        /// (absolute start frame, length) per segment of the run.
        segs: Vec<(u64, u64, usize)>,
        seg: usize,
        /// Frames already handed out in the current segment.
        off: u64,
        /// Max frames per read (varies the chunking).
        chunk: usize,
        pending_boundary: bool,
    }

    impl source::AudioSource for FrameSource {
        fn read_frames(&mut self, buf: &mut [f32]) -> Result<source::Read> {
            if self.pending_boundary {
                self.pending_boundary = false;
                self.seg += 1;
                self.off = 0;
                return Ok(source::Read::Boundary {
                    track_index: self.segs[self.seg].2,
                });
            }
            let Some(&(start, len, _)) = self.segs.get(self.seg) else {
                return Ok(source::Read::Eof);
            };
            let left = len - self.off;
            if left == 0 {
                if self.seg + 1 < self.segs.len() {
                    self.pending_boundary = true;
                    return self.read_frames(buf);
                }
                return Ok(source::Read::Eof);
            }
            let n = (buf.len() / 2).min(self.chunk).min(left as usize);
            for i in 0..n {
                let v = (start + self.off + i as u64) as f32;
                buf[2 * i] = v;
                buf[2 * i + 1] = v;
            }
            self.off += n as u64;
            Ok(source::Read::Data(n))
        }
    }

    /// Track lengths of the fake disc, in frames. Track 2 is shorter than a
    /// callback block and track 3 shorter than the prime threshold; the total
    /// stays below 2^24 so every frame number is exact in f32.
    const DISC: &[u64] = &[70_001, 300, 20_000, 123_457, 50_000];

    fn disc_start(i: usize) -> u64 {
        DISC[..i].iter().sum()
    }

    fn run_spec(first: usize) -> PlaySpec {
        PlaySpec {
            kind: SourceKind::Demo,
            segments: (first..DISC.len())
                .map(|i| Segment {
                    track_index: i,
                    frames: DISC[i],
                })
                .collect(),
        }
    }

    fn frame_factory(chunk: usize) -> SourceFactory {
        Box::new(move |spec: &PlaySpec, start_frame: u64| {
            let mut segs: Vec<(u64, u64, usize)> = spec
                .segments
                .iter()
                .map(|s| (disc_start(s.track_index), s.frames, s.track_index))
                .collect();
            segs[0].0 += start_frame;
            segs[0].1 -= start_frame.min(segs[0].1);
            Ok(Box::new(FrameSource {
                segs,
                seg: 0,
                off: 0,
                chunk,
                pending_boundary: false,
            }) as Box<dyn source::AudioSource>)
        })
    }

    struct Harness {
        shared: Arc<Shared>,
        ring: Arc<Mutex<Ring>>,
        engine: Engine,
        events: Receiver<PlayerEvent>,
    }

    fn harness(chunk: usize) -> Harness {
        harness_at(chunk, SRC_RATE)
    }

    fn harness_at(chunk: usize, dev_rate: u32) -> Harness {
        harness_with(frame_factory(chunk), dev_rate)
    }

    fn harness_with(factory: SourceFactory, dev_rate: u32) -> Harness {
        let shared = Arc::new(Shared::new(100));
        let ring = Arc::new(Mutex::new(Ring::default()));
        let (etx, events) = channel();
        let engine = Engine::new(shared.clone(), ring.clone(), dev_rate, etx, factory);
        Harness {
            shared,
            ring,
            engine,
            events,
        }
    }

    /// Callback block sizes (frames), cycled.
    const BLOCKS: &[usize] = &[512, 1, 4096, 333, 64, 1024, 7, 2048, 441];

    /// Play the disc from track 0 the way the app does (Continue on, Play the
    /// run, and on `TrackEnded` play the run after the track that ended),
    /// collecting every output frame from the first prime on until `want`
    /// frames are collected. Returns the left channel of the output.
    fn play_through(h: &mut Harness, want: usize) -> Vec<f32> {
        h.engine.handle(Cmd::Continue(true));
        h.engine.handle(Cmd::Play {
            spec: run_spec(0),
            start_frame: 0,
        });
        let mut out = Vec::with_capacity(want);
        let mut started = false;
        let mut block = vec![0f32; 4096 * 2];
        for iter in 0..1_000_000usize {
            if out.len() >= want {
                break;
            }
            // Like run_engine(): keep filling while the engine is hungry.
            while h.engine.step() {}
            while let Ok(ev) = h.events.try_recv() {
                if let PlayerEvent::TrackEnded = ev {
                    let next = h.shared.snapshot().track_index + 1;
                    if next < DISC.len() {
                        h.engine.handle(Cmd::Play {
                            spec: run_spec(next),
                            start_frame: 0,
                        });
                    }
                }
            }
            started |= h.shared.primed.load(Relaxed);
            if !started {
                continue;
            }
            let n = BLOCKS[iter % BLOCKS.len()].min(want - out.len());
            let buf = &mut block[..n * 2];
            render(&h.shared, &h.ring, buf, 2);
            out.extend(buf.as_chunks::<2>().0.iter().map(|f| f[0]));
        }
        out
    }

    #[test]
    fn engine_plays_one_track_exactly() {
        // One track through the harness: same samples, same count, no
        // underrun, TrackEnded at the end.
        let mut h = harness(1000);
        h.engine.handle(Cmd::Play {
            spec: PlaySpec {
                kind: SourceKind::Demo,
                segments: vec![Segment {
                    track_index: 3,
                    frames: DISC[3],
                }],
            },
            start_frame: 1000,
        });
        let want = (DISC[3] - 1000) as usize;
        let mut out = Vec::new();
        let mut block = vec![0f32; 4096 * 2];
        let mut ended = false;
        for iter in 0..100_000usize {
            h.engine.step();
            if h.events.try_recv().is_ok() {
                ended = true;
                break;
            }
            if !h.shared.primed.load(Relaxed) || out.len() >= want {
                continue;
            }
            let n = BLOCKS[iter % BLOCKS.len()].min(want - out.len());
            let buf = &mut block[..n * 2];
            render(&h.shared, &h.ring, buf, 2);
            out.extend(buf.as_chunks::<2>().0.iter().map(|f| f[0]));
        }
        assert!(ended, "no TrackEnded");
        let expect: Vec<f32> = (0..want as u64)
            .map(|i| (disc_start(3) + 1000 + i) as f32)
            .collect();
        assert_eq!(out.len(), expect.len());
        assert!(out == expect, "output differs from the source");
        assert_eq!(h.shared.underrun_frames(), 0);
        let snap = h.shared.snapshot();
        assert_eq!(snap.track_index, 3);
        assert_eq!(snap.pos_frames, DISC[3]);
    }

    /// Requirement 7: the visualizer tap is fed before the volume. The same
    /// ring content gives an identical tap at any volume, while the output is
    /// scaled by the volume curve.
    #[test]
    fn visualizer_tap_ignores_the_volume() {
        let src: Vec<f32> = (0..64).map(|i| 0.01 + i as f32 * 0.01).collect();
        let mut reference: Option<Vec<(f32, f32)>> = None;
        for volume in [100u8, 30, 0] {
            let h = harness(1000);
            h.shared.volume.store(volume, Relaxed);
            h.shared.set_state(State::Playing);
            h.shared.primed.store(true, Relaxed);
            h.ring.lock().unwrap().samples.extend(src.iter().copied());
            let mut buf = vec![0f32; src.len()];
            render(&h.shared, &h.ring, &mut buf, 2);
            let tap: Vec<(f32, f32)> = h.shared.viz.lock().unwrap().iter().copied().collect();
            let want: Vec<(f32, f32)> = src.chunks(2).map(|c| (c[0], c[1])).collect();
            assert_eq!(tap, want, "volume {volume}: tap is the raw source");
            match &reference {
                Some(r) => assert_eq!(&tap, r, "volume {volume}: tap differs from volume 100"),
                None => reference = Some(tap),
            }
            let vol = volume as f32 / 100.0;
            let gain = vol * vol;
            for (o, s) in buf.iter().zip(&src) {
                assert_eq!(*o, s * gain, "volume {volume}: output is scaled");
            }
        }
    }

    #[test]
    fn render_outputs_silence_when_not_playing() {
        let h = harness(1000);
        h.ring.lock().unwrap().samples.extend([0.5f32; 64]);
        let mut buf = vec![1f32; 32];
        render(&h.shared, &h.ring, &mut buf, 2);
        assert!(buf.iter().all(|&s| s == 0.0));
        assert_eq!(h.ring.lock().unwrap().samples.len(), 64);
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    /// G2: the reference test. Tracks 0..n played in order through the engine,
    /// with varying callback block sizes and source chunk sizes, must give
    /// exactly one continuous read of the same range: same samples, same
    /// count, zero underrun frames.
    #[test]
    fn gapless_run_matches_continuous_read() {
        let total: u64 = DISC.iter().sum();
        for chunk in [4096usize, 588, 1000, 13] {
            let mut h = harness(chunk);
            let out = play_through(&mut h, total as usize);
            let expect: Vec<f32> = (0..total).map(|f| f as f32).collect();
            assert_eq!(out.len(), expect.len(), "chunk {chunk}: frame count");
            if let Some(i) = out.iter().zip(&expect).position(|(a, b)| a != b) {
                panic!(
                    "chunk {chunk}: first difference at output frame {i}: got {}, want {}",
                    out[i], expect[i]
                );
            }
            assert_eq!(h.shared.underrun_frames(), 0, "chunk {chunk}: underrun");
            let snap = h.shared.snapshot();
            assert_eq!(snap.track_index, DISC.len() - 1, "chunk {chunk}: track");
            assert_eq!(snap.pos_frames, DISC[DISC.len() - 1], "chunk {chunk}: pos");
        }
    }

    // -- G4/G5/G7/G10 engine tests ------------------------------------------

    /// Render `n` frames in one block; returns the left channel.
    fn render_n(h: &Harness, n: usize) -> Vec<f32> {
        let mut buf = vec![0f32; n * 2];
        render(&h.shared, &h.ring, &mut buf, 2);
        buf.as_chunks::<2>().0.iter().map(|f| f[0]).collect()
    }

    /// Fill until the ring is full (or the source has ended).
    fn fill(h: &mut Harness) {
        for _ in 0..10_000 {
            if !h.engine.step() {
                break;
            }
        }
    }

    /// Start a run with the given sequential switch and fill the ring.
    fn start(h: &mut Harness, cont: bool, first: usize, start_frame: u64) {
        h.engine.handle(Cmd::Continue(cont));
        h.engine.handle(Cmd::Play {
            spec: run_spec(first),
            start_frame,
        });
        fill(h);
        assert!(h.shared.primed.load(Relaxed));
    }

    /// Step and render `block`-frame blocks until `TrackEnded`; returns the
    /// output (including the silence of the block the ring drained in).
    fn run_until_ended(h: &mut Harness, block: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..100_000 {
            h.engine.step();
            if let Ok(ev) = h.events.try_recv() {
                assert!(matches!(ev, PlayerEvent::TrackEnded), "{ev:?}");
                return out;
            }
            if h.shared.primed.load(Relaxed) {
                out.extend(render_n(h, block));
            }
        }
        panic!("no TrackEnded");
    }

    fn ramp(from: u64, to: u64) -> Vec<f32> {
        (from..to).map(|f| f as f32).collect()
    }

    fn snap(h: &Harness) -> (usize, u64) {
        let s = h.shared.snapshot();
        (s.track_index, s.pos_frames)
    }

    #[test]
    fn continue_off_stops_at_the_boundary() {
        // Default (Continue never sent) is off: the run ends at the first
        // boundary the old way, no marker, no samples of track 1.
        let mut h = harness(1000);
        h.engine.handle(Cmd::Play {
            spec: run_spec(0),
            start_frame: 0,
        });
        let out = run_until_ended(&mut h, 4096);
        assert!(out.len() >= DISC[0] as usize);
        assert!(out[..DISC[0] as usize] == ramp(0, DISC[0])[..]);
        assert!(out[DISC[0] as usize..].iter().all(|&s| s == 0.0));
        assert_eq!(snap(&h), (0, DISC[0]));
        // Silence after the run ended is not an underrun.
        render_n(&h, 4096);
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn markers_wait_for_short_tracks_and_snapshot_is_frame_exact() {
        // Tracks 1 and 2 are shorter than the buffer: several markers wait at
        // once. Rendering one frame at a time, the snapshot always names the
        // track of the frame just handed out and its position in it.
        let mut h = harness(13);
        start(&mut h, true, 0, 0);
        let waiting: Vec<usize> = {
            let ring = h.ring.lock().unwrap();
            ring.markers.iter().map(|m| m.track_index).collect()
        };
        assert_eq!(waiting, vec![1, 2, 3, 4]);
        let track_of = |v: u64| (0..DISC.len()).rev().find(|&i| disc_start(i) <= v).unwrap();
        for f in 0..100_000u64 {
            h.engine.step();
            let v = render_n(&h, 1)[0];
            assert_eq!(v, f as f32);
            let t = track_of(f);
            assert_eq!(snap(&h), (t, f - disc_start(t) + 1), "frame {f}");
        }
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn continue_off_cuts_the_buffered_continuation_at_the_marker() {
        // G7: shuffle switched on while the next tracks are already in the
        // ring: the ring is cut at the first marker and the run ends there.
        let mut h = harness(1000);
        start(&mut h, true, 0, 0);
        assert!(!h.ring.lock().unwrap().markers.is_empty());
        let mut out = render_n(&h, 10_000);
        h.engine.handle(Cmd::Continue(false));
        {
            let ring = h.ring.lock().unwrap();
            assert!(ring.markers.is_empty());
            assert_eq!(ring.samples.len(), (DISC[0] as usize - 10_000) * 2);
        }
        assert!(h.engine.src.is_none(), "source not dropped");
        out.extend(run_until_ended(&mut h, 333));
        assert!(out[..DISC[0] as usize] == ramp(0, DISC[0])[..]);
        assert!(out[DISC[0] as usize..].iter().all(|&s| s == 0.0));
        assert_eq!(snap(&h), (0, DISC[0]));
        render_n(&h, 4096);
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn continue_off_after_the_marker_was_played_stops_at_the_next_one() {
        let mut h = harness(1000);
        start(&mut h, true, 0, 0);
        let mut out = render_n(&h, DISC[0] as usize + 10);
        assert_eq!(snap(&h), (1, 10));
        h.engine.handle(Cmd::Continue(false));
        // Track 1 plays to its end; the cut is at the marker of track 2.
        out.extend(run_until_ended(&mut h, 512));
        let end = disc_start(2) as usize;
        assert!(out[..end] == ramp(0, end as u64)[..]);
        assert!(out[end..].iter().all(|&s| s == 0.0));
        assert_eq!(snap(&h), (1, DISC[1]));
    }

    #[test]
    fn pause_across_a_boundary() {
        let mut h = harness(588);
        start(&mut h, true, 0, 0);
        let mut out = render_n(&h, DISC[0] as usize - 5);
        assert_eq!(snap(&h), (0, DISC[0] - 5));
        h.engine.handle(Cmd::TogglePause);
        assert!(!h.engine.step());
        for _ in 0..3 {
            assert!(render_n(&h, 512).iter().all(|&s| s == 0.0));
        }
        assert_eq!(snap(&h), (0, DISC[0] - 5));
        assert_eq!(h.shared.snapshot().state, State::Paused);
        h.engine.handle(Cmd::TogglePause);
        out.extend(render_n(&h, 9));
        assert!(out == ramp(0, DISC[0] + 4));
        assert_eq!(snap(&h), (1, 4));
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn play_and_stop_are_immediate() {
        // Seek or manual skip: a new Play drops the buffered audio and its
        // markers at once and switches the position right away.
        let mut h = harness(1000);
        start(&mut h, true, 0, 0);
        render_n(&h, 5000);
        h.engine.handle(Cmd::Play {
            spec: run_spec(3),
            start_frame: 500,
        });
        {
            let ring = h.ring.lock().unwrap();
            assert!(ring.samples.is_empty() && ring.markers.is_empty());
        }
        assert_eq!(snap(&h), (3, 500));
        assert!(!h.shared.primed.load(Relaxed));
        fill(&mut h);
        let out = render_n(&h, 100);
        assert!(out == ramp(disc_start(3) + 500, disc_start(3) + 600));
        assert_eq!(snap(&h), (3, 600));

        h.engine.handle(Cmd::Stop);
        assert_eq!(h.shared.state(), State::Stopped);
        assert!(h.ring.lock().unwrap().samples.is_empty());
        assert_eq!(snap(&h), (3, 0));
        assert!(render_n(&h, 64).iter().all(|&s| s == 0.0));
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn resampled_boundary_marker_sits_at_the_exact_output_frame() {
        // 48 kHz output: the marker lands where the resampled first segment
        // ends, and the join stays continuous (no resampler reset).
        let mut h = harness_at(1000, 48_000);
        start(&mut h, true, 0, 0);
        let mut rs = Resampler::new(SRC_RATE, 48_000);
        let mut seg0 = Vec::new();
        let input: Vec<f32> = (0..DISC[0]).flat_map(|f| [f as f32; 2]).collect();
        rs.process(&input, &mut seg0);
        let n0 = seg0.len() / 2;
        assert_eq!(h.ring.lock().unwrap().markers[0].at, n0 as u64);
        let mut out = render_n(&h, n0);
        assert_eq!(h.shared.snapshot().track_index, 0);
        out.extend(render_n(&h, 1));
        assert_eq!(snap(&h), (1, 0));
        out.extend(render_n(&h, 100));
        let step = SRC_RATE as f32 / 48_000.0;
        for w in out[n0 - 100..].windows(2) {
            let d = w[1] - w[0];
            assert!(
                (d - step).abs() < 0.02,
                "discontinuity: {} -> {}",
                w[0],
                w[1]
            );
        }
    }

    #[test]
    fn underrun_counts_silence_while_the_source_still_delivers() {
        let mut h = harness(1000);
        h.engine.handle(Cmd::Play {
            spec: run_spec(0),
            start_frame: 0,
        });
        while !h.shared.primed.load(Relaxed) {
            h.engine.step();
        }
        let buffered = h.ring.lock().unwrap().samples.len() / 2;
        render_n(&h, buffered + 2000);
        assert_eq!(h.shared.underrun_frames(), 2000);
    }

    // -- G10: whole path on a fake disc (TOC, run building, direct reads) ---

    use crate::cd::drive::RAW_SECTOR_BYTES;
    use crate::cd::{DiscInfo, TrackInfo, FRAMES_PER_SECTOR};

    /// Disc frame `f` as a sample pair: L = f % 30000 + 1, R = f / 30000, so
    /// every frame is unique and never (0, 0) (silence decodes to `None`).
    fn disc_pcm(f: u64) -> (i16, i16) {
        ((f % 30_000 + 1) as i16, (f / 30_000) as i16)
    }

    fn decode(l: f32, r: f32) -> Option<u64> {
        let (l, r) = ((l * 32768.0).round() as u64, (r * 32768.0).round() as u64);
        (l != 0).then(|| r * 30_000 + l - 1)
    }

    /// A drive over `disc_pcm`. Logs every read; sectors in `bad` fail.
    struct FakeDisc {
        bad: Vec<u32>,
        reads: Arc<Mutex<Vec<(u32, u32)>>>,
    }

    impl source::SectorDevice for FakeDisc {
        fn read_sectors(&mut self, lba: u32, buf: &mut [u8]) -> Result<()> {
            let n = (buf.len() / RAW_SECTOR_BYTES) as u32;
            self.reads.lock().unwrap().push((lba, n));
            if (lba..lba + n).any(|s| self.bad.contains(&s)) {
                anyhow::bail!("bad sector");
            }
            let first = lba as u64 * FRAMES_PER_SECTOR;
            for (i, fr) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (l, r) = disc_pcm(first + i as u64);
                fr[..2].copy_from_slice(&l.to_le_bytes());
                fr[2..].copy_from_slice(&r.to_le_bytes());
            }
            Ok(())
        }
    }

    /// The production direct-read run source over a `FakeDisc`.
    fn disc_factory(bad: Vec<u32>, reads: Arc<Mutex<Vec<(u32, u32)>>>) -> SourceFactory {
        Box::new(move |spec: &PlaySpec, start_frame: u64| {
            let SourceKind::Cd { start_lba, .. } = spec.kind else {
                panic!("not a disc spec");
            };
            let dev = FakeDisc {
                bad: bad.clone(),
                reads: reads.clone(),
            };
            Ok(Box::new(source::direct_run(
                dev,
                start_lba,
                &spec.segments,
                start_frame,
            )?) as Box<dyn source::AudioSource>)
        })
    }

    fn toc(tracks: &[(u8, u32, u32, bool)]) -> DiscInfo {
        let tracks: Vec<TrackInfo> = tracks
            .iter()
            .map(|&(number, start_lba, sectors, is_data)| TrackInfo {
                number,
                start_lba,
                sectors,
                is_data,
            })
            .collect();
        DiscInfo {
            lead_out_lba: tracks.last().map_or(0, |t| t.start_lba + t.sectors),
            tracks,
            disc_id: "test".into(),
            cddb_id: 0,
        }
    }

    /// The run the app plays from track `i` (`App::play_spec`, direct mode).
    fn disc_spec(d: &DiscInfo, i: usize) -> Option<PlaySpec> {
        let t = &d.tracks[i];
        Some(PlaySpec {
            kind: SourceKind::Cd {
                device: "fake".into(),
                start_lba: t.start_lba,
                first_track: t.number,
                paranoia: Paranoia::Off,
            },
            segments: crate::app::run_segments(d, i)?,
        })
    }

    struct DiscPlay {
        /// Decoded output frames from the first prime on (`None` = silence).
        out: Vec<Option<u64>>,
        /// Track index of every output frame (from the snapshot after it).
        tracks: Vec<usize>,
        /// Runs started (Plays sent).
        runs: usize,
    }

    /// Play `d` from track `first` the way the app does in order: Continue
    /// on, Play the run, and on `TrackEnded` Play the run of the next audio
    /// track after the one that ended, until the disc is over. Renders one
    /// frame at a time so every frame's track is known.
    fn play_disc(h: &mut Harness, d: &DiscInfo, first: usize) -> DiscPlay {
        h.engine.handle(Cmd::Continue(true));
        h.engine.handle(Cmd::Play {
            spec: disc_spec(d, first).unwrap(),
            start_frame: 0,
        });
        let mut p = DiscPlay {
            out: Vec::new(),
            tracks: Vec::new(),
            runs: 1,
        };
        let mut started = false;
        for _ in 0..10_000_000usize {
            while h.engine.step() {}
            if let Ok(ev) = h.events.try_recv() {
                assert!(matches!(ev, PlayerEvent::TrackEnded), "{ev:?}");
                let last = h.shared.snapshot().track_index;
                let next = (last + 1..d.tracks.len()).find(|&k| !d.tracks[k].is_data);
                match next.and_then(|k| disc_spec(d, k)) {
                    Some(spec) => {
                        p.runs += 1;
                        h.engine.handle(Cmd::Play {
                            spec,
                            start_frame: 0,
                        });
                    }
                    None => return p,
                }
            }
            started |= h.shared.primed.load(Relaxed);
            if started {
                let mut buf = [0f32; 2];
                render(&h.shared, &h.ring, &mut buf, 2);
                p.out.push(decode(buf[0], buf[1]));
                p.tracks.push(h.shared.snapshot().track_index);
            }
        }
        panic!("disc never ended");
    }

    fn frames_of(d: &DiscInfo, i: usize) -> std::ops::Range<u64> {
        let t = &d.tracks[i];
        t.start_lba as u64 * FRAMES_PER_SECTOR..(t.start_lba + t.sectors) as u64 * FRAMES_PER_SECTOR
    }

    /// Every logged read lies inside one of the half-open sector ranges `allowed`.
    fn assert_reads_within(reads: &Mutex<Vec<(u32, u32)>>, allowed: &[(u32, u32)]) {
        for &(lba, n) in reads.lock().unwrap().iter() {
            assert!(
                allowed.iter().any(|&(a, b)| a <= lba && lba + n <= b),
                "read of sectors {lba}..{} outside the audio tracks",
                lba + n
            );
        }
    }

    #[test]
    fn run_ends_at_a_data_track_and_the_next_audio_track_follows() {
        // Mixed-mode disc: audio 1-2, data 3, audio 4-5. Track 2 is shorter
        // than the prime threshold. The first run is tracks 1-2 (gapless,
        // no data sectors read), then the app plays the run 4-5.
        let d = toc(&[
            (1, 0, 40, false),
            (2, 40, 3, false),
            (3, 43, 50, true),
            (4, 93, 30, false),
            (5, 123, 20, false),
        ]);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let mut h = harness_with(disc_factory(vec![], reads.clone()), SRC_RATE);
        let p = play_disc(&mut h, &d, 0);
        assert_eq!(p.runs, 2);
        let got: Vec<u64> = p.out.iter().flatten().copied().collect();
        let want: Vec<u64> = [0, 1, 3, 4]
            .iter()
            .flat_map(|&i| frames_of(&d, i))
            .collect();
        assert!(got == want, "played frames differ from the audio tracks");
        // The first run is gapless: tracks 1 and 2 back to back from the
        // first output frame, and the track switches with the sound.
        let n01 = (43 * FRAMES_PER_SECTOR) as usize;
        assert!(p.out[..n01].iter().all(|f| f.is_some()));
        assert_eq!(p.tracks[n01 - 1], 1);
        assert_eq!(p.tracks[(40 * FRAMES_PER_SECTOR) as usize - 1], 0);
        assert_eq!(p.tracks[(40 * FRAMES_PER_SECTOR) as usize], 1);
        assert_reads_within(&reads, &[(0, 43), (93, 143)]);
        assert_eq!(h.shared.underrun_frames(), 0);
        assert_eq!(snap(&h), (4, 20 * FRAMES_PER_SECTOR));
    }

    #[test]
    fn cd_extra_run_plays_no_samples_from_the_session_gap() {
        // CD-Extra: audio session 1-3, then the data session after an
        // 11400-sector gap (read_toc already ended track 3 at the gap). One
        // gapless run over the audio session, nothing of the gap is read or
        // played, then the disc is over (the next track is data).
        let d = toc(&[
            (1, 0, 40, false),
            (2, 40, 25, false),
            (3, 65, 30, false),
            (4, 95 + 11_400, 100, true),
        ]);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let mut h = harness_with(disc_factory(vec![], reads.clone()), SRC_RATE);
        let p = play_disc(&mut h, &d, 0);
        assert_eq!(p.runs, 1);
        let n = (95 * FRAMES_PER_SECTOR) as usize;
        let want: Vec<Option<u64>> = (0..n as u64).map(Some).collect();
        assert!(
            p.out[..n] == want[..],
            "the audio session is not one continuous read"
        );
        assert!(p.out[n..].iter().all(|f| f.is_none()));
        assert_reads_within(&reads, &[(0, 95)]);
        assert_eq!(h.shared.underrun_frames(), 0);
        assert_eq!(snap(&h), (2, 30 * FRAMES_PER_SECTOR));
    }

    #[test]
    fn read_error_inside_a_track_is_silence_of_the_same_length() {
        // Sector 50 (inside track 2) is unreadable: its whole 26-sector chunk
        // (sectors 26..52, which straddles the boundary at 40) is silence,
        // the frame count is unchanged and the track switch stays at 40.
        let d = toc(&[(1, 0, 40, false), (2, 40, 30, false)]);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let mut h = harness_with(disc_factory(vec![50], reads.clone()), SRC_RATE);
        let p = play_disc(&mut h, &d, 0);
        assert_eq!(p.runs, 1);
        let sps = FRAMES_PER_SECTOR;
        let n = (70 * sps) as usize;
        let want: Vec<Option<u64>> = (0..n as u64)
            .map(|f| (!(26 * sps..52 * sps).contains(&f)).then_some(f))
            .collect();
        assert!(p.out[..n] == want[..], "silence moved or changed length");
        assert!(p.out[n..].iter().all(|f| f.is_none()));
        assert_eq!(p.tracks[(40 * sps) as usize - 1], 0);
        assert_eq!(p.tracks[(40 * sps) as usize], 1);
        assert_eq!(snap(&h), (1, 30 * sps));
        // A read error is silence from the source, not an underrun.
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn manual_skip_mid_run_is_immediate() {
        // Next track pressed while later tracks are buffered: the new run
        // replaces the ring at once, the old markers are gone, and the first
        // frame after priming is the new track's first frame.
        let mut h = harness(1000);
        start(&mut h, true, 0, 0);
        render_n(&h, 1234);
        assert!(!h.ring.lock().unwrap().markers.is_empty());
        h.engine.handle(Cmd::Play {
            spec: run_spec(1),
            start_frame: 0,
        });
        assert_eq!(snap(&h), (1, 0));
        assert!(h.ring.lock().unwrap().markers.is_empty());
        assert!(
            render_n(&h, 64).iter().all(|&s| s == 0.0),
            "old run still audible"
        );
        fill(&mut h);
        let out = render_n(&h, DISC[1] as usize + 10);
        assert!(out == ramp(disc_start(1), disc_start(2) + 10));
        assert_eq!(snap(&h), (2, 10));
        assert_eq!(h.shared.underrun_frames(), 0);
    }

    #[test]
    fn resampler_passthrough() {
        let mut rs = Resampler::new(44100, 44100);
        let mut out = Vec::new();
        rs.process(&[0.1, 0.2, 0.3, 0.4], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn resampler_upsamples_roughly() {
        let mut rs = Resampler::new(44100, 48000);
        let mut out = Vec::new();
        let input: Vec<f32> = (0..2000).map(|i| (i as f32 / 100.0).sin()).collect();
        rs.process(&input, &mut out);
        let in_frames = input.len() / 2;
        let out_frames = out.len() / 2;
        let expect = in_frames as f64 * 48000.0 / 44100.0;
        assert!(
            (out_frames as f64 - expect).abs() < 8.0,
            "{out_frames} vs {expect}"
        );
    }
}
