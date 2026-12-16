//! Playback engine. A dedicated thread owns the audio source and a cpal output
//! stream; the UI talks to it over a channel and reads shared atomics.
//!
//! Data path: source (direct disc reads, cdparanoia or demo synth; 44.1 kHz stereo f32)
//!   -> optional linear resampler (if the output device isn't at 44.1 kHz)
//!   -> ring buffer -> cpal callback (volume, visualizer tap, position count).

pub mod source;

use std::collections::VecDeque;
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering::Relaxed,
};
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
    // Sent by the app from G6 on.
    #[allow(dead_code)]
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

pub struct Shared {
    state: AtomicU8,
    track_index: AtomicUsize,
    /// Source-domain frame the current playback run started at.
    base_frames: AtomicU64,
    /// Device-domain frames consumed by the output callback since then.
    dev_frames: AtomicU64,
    dev_rate: AtomicU32,
    /// False after a start/seek until PRIME_SECS are buffered (or the source
    /// ended); the output plays silence without consuming meanwhile.
    primed: AtomicBool,
    pub volume: AtomicU8,
    /// Frames of silence emitted while playing and primed (ring ran dry).
    underrun: AtomicU64,
    /// Recent output samples for the visualizers.
    pub viz: Mutex<VecDeque<(f32, f32)>>,
}

impl Shared {
    fn new(volume: u8) -> Self {
        Self {
            state: AtomicU8::new(State::Stopped as u8),
            track_index: AtomicUsize::new(0),
            base_frames: AtomicU64::new(0),
            dev_frames: AtomicU64::new(0),
            dev_rate: AtomicU32::new(SRC_RATE),
            primed: AtomicBool::new(false),
            volume: AtomicU8::new(volume),
            underrun: AtomicU64::new(0),
            viz: Mutex::new(VecDeque::with_capacity(VIZ_CAP)),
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

    /// State, track and position in one consistent read: the track index
    /// and the position always belong to each other, even while the output
    /// callback is switching tracks at a marker.
    ///
    /// Skeleton (pre-G5): plain separate loads, not yet consistent.
    pub fn snapshot(&self) -> Snapshot {
        let rate = self.dev_rate.load(Relaxed).max(1) as u64;
        let dev = self.dev_frames.load(Relaxed);
        Snapshot {
            state: self.state(),
            track_index: self.track_index.load(Relaxed),
            pos_frames: self.base_frames.load(Relaxed) + dev * SRC_RATE as u64 / rate,
        }
    }

    /// Playback position within the current track, in source (44.1 kHz) frames.
    pub fn pos_frames(&self) -> u64 {
        self.snapshot().pos_frames
    }

    /// Total frames of silence emitted while playing and primed since the
    /// player started (never reset). Non-zero means the buffer ran dry.
    // Read by tests now; by the G9 debug switch later.
    #[allow(dead_code)]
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
        let shared = Arc::new(Shared::new(volume.min(100)));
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
    // Pushed by the engine and consumed by render() from G4/G5 on.
    #[allow(dead_code)]
    pub markers: VecDeque<Marker>,
}

/// A track boundary inside the ring.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Marker {
    /// Output frames in `Ring::samples` before the boundary, counted from the
    /// front of the ring at the time of reading (the G4/G5 implementer may
    /// change this representation; it is private to this module).
    pub frames_ahead: u64,
    /// Track that starts at the boundary.
    pub track_index: usize,
}

impl Ring {
    fn clear(&mut self) {
        self.samples.clear();
        self.markers.clear();
    }
}

/// Fill one output block from the ring: volume, visualizer tap, position
/// count, track switch at markers, underrun count. `out` is interleaved with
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
    let mut consumed = 0u64;
    let mut silent = 0u64;
    for frame in out.chunks_mut(channels) {
        if ring.samples.len() >= 2 {
            let l = ring.samples.pop_front().unwrap_or(0.0) * gain;
            let r = ring.samples.pop_front().unwrap_or(0.0) * gain;
            if channels == 1 {
                frame[0] = (l + r) * 0.5;
            } else {
                frame[0] = l;
                frame[1] = r;
                for s in &mut frame[2..] {
                    *s = 0.0;
                }
            }
            if let Some(v) = viz.as_deref_mut() {
                if v.len() >= VIZ_CAP {
                    v.pop_front();
                }
                v.push_back((l, r));
            }
            consumed += 1;
        } else {
            frame.fill(0.0);
            silent += 1;
        }
    }
    if consumed > 0 {
        shared.dev_frames.fetch_add(consumed, Relaxed);
    }
    if silent > 0 {
        shared.underrun.fetch_add(silent, Relaxed);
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
pub(crate) struct Engine {
    shared: Arc<Shared>,
    ring: Arc<Mutex<Ring>>,
    etx: Sender<PlayerEvent>,
    factory: SourceFactory,
    /// Ring capacity and priming threshold, in interleaved device-rate samples.
    ring_cap: usize,
    prime_cap: usize,
    src: Option<Box<dyn source::AudioSource>>,
    eof: bool,
    rs: Resampler,
    src_buf: Vec<f32>,
    out_buf: Vec<f32>,
    /// Last `Cmd::Continue` value (sequential playback through boundaries).
    // Read by the boundary handling of G4/G7.
    #[allow(dead_code)]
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
            rs: Resampler::new(SRC_RATE, dev_rate),
            src_buf: vec![0f32; 8192],
            out_buf: Vec::with_capacity(16384),
            continue_run: false,
        }
    }

    /// Apply one command. `Cmd::Shutdown` is the caller's business (ignored).
    pub(crate) fn handle(&mut self, cmd: Cmd) {
        let shared = &self.shared;
        match cmd {
            Cmd::Play { spec, start_frame } => match (self.factory)(&spec, start_frame) {
                Ok(s) => {
                    self.src = Some(s);
                    self.eof = false;
                    self.rs.reset();
                    self.ring.lock().unwrap().clear();
                    shared.base_frames.store(start_frame, Relaxed);
                    shared.dev_frames.store(0, Relaxed);
                    shared.track_index.store(spec.first_track_index(), Relaxed);
                    shared.primed.store(false, Relaxed);
                    shared.set_state(State::Playing);
                }
                Err(e) => {
                    self.src = None;
                    shared.set_state(State::Stopped);
                    let _ = self.etx.send(PlayerEvent::Error(format!("{e:#}")));
                }
            },
            Cmd::TogglePause => match shared.state() {
                State::Playing => shared.set_state(State::Paused),
                State::Paused => shared.set_state(State::Playing),
                State::Stopped => {}
            },
            Cmd::Continue(on) => self.continue_run = on,
            Cmd::Stop => {
                self.src = None;
                self.eof = false;
                self.ring.lock().unwrap().clear();
                shared.base_frames.store(0, Relaxed);
                shared.dev_frames.store(0, Relaxed);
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
        let shared = &self.shared;
        let mut hungry = false;
        if shared.state() != State::Playing {
            return false;
        }
        if let Some(s) = self.src.as_mut().filter(|_| !self.eof) {
            let mut room = false;
            let mut got = false;
            for _ in 0..FILL_BATCH {
                room = self.ring.lock().unwrap().samples.len() < self.ring_cap;
                if !room {
                    break;
                }
                match s.read_frames(&mut self.src_buf) {
                    Ok(source::Read::Data(0)) => break,
                    Ok(source::Read::Data(frames)) => {
                        got = true;
                        self.out_buf.clear();
                        self.rs
                            .process(&self.src_buf[..frames * 2], &mut self.out_buf);
                        self.ring
                            .lock()
                            .unwrap()
                            .samples
                            .extend(self.out_buf.iter().copied());
                    }
                    // Skeleton (pre-G4): a boundary ends the run like Eof did
                    // before; G4 turns it into a marker.
                    Ok(source::Read::Boundary { .. }) | Ok(source::Read::Eof) => {
                        self.eof = true;
                        break;
                    }
                    Err(e) => {
                        self.src = None;
                        shared.set_state(State::Stopped);
                        let _ = self.etx.send(PlayerEvent::Error(format!("{e:#}")));
                        break;
                    }
                }
            }
            hungry = got && room && !self.eof && self.src.is_some();
            if !shared.primed.load(Relaxed)
                && (self.eof || self.ring.lock().unwrap().samples.len() >= self.prime_cap)
            {
                shared.primed.store(true, Relaxed);
            }
        }
        if self.eof && self.src.is_some() && self.ring.lock().unwrap().samples.is_empty() {
            self.src = None;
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
        let shared = Arc::new(Shared::new(100));
        let ring = Arc::new(Mutex::new(Ring::default()));
        let (etx, events) = channel();
        let engine = Engine::new(
            shared.clone(),
            ring.clone(),
            SRC_RATE,
            etx,
            frame_factory(chunk),
        );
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
            h.engine.step();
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
    #[ignore = "gapless: enabled in integration"]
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
