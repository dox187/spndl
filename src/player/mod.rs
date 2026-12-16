//! Playback engine. A dedicated thread owns the audio source and a cpal output
//! stream; the UI talks to it over a channel and reads shared atomics.
//!
//! Data path: source (direct disc reads, cdparanoia or demo synth; 44.1 kHz stereo f32)
//!   -> optional linear resampler (if the output device isn't at 44.1 kHz)
//!   -> ring buffer -> cpal callback (volume, visualizer tap, position count).

pub mod source;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

pub use source::{Paranoia, PlaySpec};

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
    Play {
        spec: PlaySpec,
        track_index: usize,
        start_frame: u64,
    },
    TogglePause,
    Stop,
    Shutdown,
}

#[derive(Debug)]
pub enum PlayerEvent {
    TrackEnded,
    Error(String),
}

pub struct Shared {
    state: AtomicU8,
    pub track_index: AtomicUsize,
    /// Source-domain frame the current playback run started at.
    base_frames: AtomicU64,
    /// Device-domain frames consumed by the output callback since then.
    dev_frames: AtomicU64,
    dev_rate: AtomicU32,
    /// False after a start/seek until PRIME_SECS are buffered (or the source
    /// ended); the output plays silence without consuming meanwhile.
    primed: AtomicBool,
    pub volume: AtomicU8,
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

    /// Playback position within the current track, in source (44.1 kHz) frames.
    pub fn pos_frames(&self) -> u64 {
        let rate = self.dev_rate.load(Relaxed).max(1) as u64;
        let dev = self.dev_frames.load(Relaxed);
        self.base_frames.load(Relaxed) + dev * SRC_RATE as u64 / rate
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
        for fr in input.chunks_exact(2) {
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

fn build_stream(
    shared: Arc<Shared>,
    ring: Arc<Mutex<VecDeque<f32>>>,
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

    let cb_shared = shared.clone();
    let stream = device
        .build_output_stream(
            &config,
            move |out: &mut [f32], _| {
                if cb_shared.state() != State::Playing || !cb_shared.primed.load(Relaxed) {
                    out.fill(0.0);
                    return;
                }
                let vol = cb_shared.volume.load(Relaxed).min(100) as f32 / 100.0;
                let gain = vol * vol;
                // Blocking lock: the engine only holds it for a few µs (a len
                // check or one chunk copy). try_lock() here used to turn every
                // such collision into a whole period of silence.
                let mut ring = ring.lock().unwrap_or_else(|p| p.into_inner());
                let mut viz = cb_shared.viz.try_lock().ok();
                let mut consumed = 0u64;
                for frame in out.chunks_mut(channels) {
                    if ring.len() >= 2 {
                        let l = ring.pop_front().unwrap_or(0.0) * gain;
                        let r = ring.pop_front().unwrap_or(0.0) * gain;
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
                    }
                }
                if consumed > 0 {
                    cb_shared.dev_frames.fetch_add(consumed, Relaxed);
                }
            },
            move |err| {
                let _ = etx.send(PlayerEvent::Error(format!("audio stream: {err}")));
            },
            None,
        )
        .context("build audio output stream")?;
    stream.play().context("start audio output stream")?;
    Ok((stream, rate))
}

fn run_engine(rx: Receiver<Cmd>, etx: Sender<PlayerEvent>, shared: Arc<Shared>) {
    let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));

    // Keep the stream alive for the thread's lifetime. If audio setup fails the
    // UI still runs; the user just sees the error in the status line.
    let (_stream, dev_rate) = match build_stream(shared.clone(), ring.clone(), etx.clone()) {
        Ok((s, r)) => (Some(s), r),
        Err(e) => {
            let _ = etx.send(PlayerEvent::Error(format!("{e:#}")));
            (None, SRC_RATE)
        }
    };
    shared.dev_rate.store(dev_rate, Relaxed);

    // Ring capacity in interleaved device-rate samples.
    let ring_cap = dev_rate as usize * 2 * BUFFER_SECS;
    let prime_cap = dev_rate as usize * 2 * PRIME_SECS;
    ring.lock().unwrap().reserve(ring_cap + 16384);

    let mut src: Option<Box<dyn source::AudioSource>> = None;
    let mut eof = false;
    let mut rs = Resampler::new(SRC_RATE, dev_rate);
    let mut src_buf = vec![0f32; 8192];
    let mut out_buf: Vec<f32> = Vec::with_capacity(16384);
    // True while the source is delivering and the ring isn't full yet: poll
    // for commands without waiting so the fill continues at drive speed.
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
        hungry = false;
        match msg {
            Ok(Cmd::Play {
                spec,
                track_index,
                start_frame,
            }) => match source::create(&spec, start_frame) {
                Ok(s) => {
                    src = Some(s);
                    eof = false;
                    rs.reset();
                    ring.lock().unwrap().clear();
                    shared.base_frames.store(start_frame, Relaxed);
                    shared.dev_frames.store(0, Relaxed);
                    shared.track_index.store(track_index, Relaxed);
                    shared.primed.store(false, Relaxed);
                    shared.set_state(State::Playing);
                }
                Err(e) => {
                    src = None;
                    shared.set_state(State::Stopped);
                    let _ = etx.send(PlayerEvent::Error(format!("{e:#}")));
                }
            },
            Ok(Cmd::TogglePause) => match shared.state() {
                State::Playing => shared.set_state(State::Paused),
                State::Paused => shared.set_state(State::Playing),
                State::Stopped => {}
            },
            Ok(Cmd::Stop) => {
                src = None;
                eof = false;
                ring.lock().unwrap().clear();
                shared.base_frames.store(0, Relaxed);
                shared.dev_frames.store(0, Relaxed);
                shared.set_state(State::Stopped);
            }
            Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }

        if shared.state() == State::Playing {
            if let Some(s) = src.as_mut() {
                let mut room = false;
                let mut got = false;
                for _ in 0..FILL_BATCH {
                    room = ring.lock().unwrap().len() < ring_cap;
                    if !room {
                        break;
                    }
                    match s.read_frames(&mut src_buf) {
                        Ok(source::Read::Data(0)) => break,
                        Ok(source::Read::Data(frames)) => {
                            got = true;
                            out_buf.clear();
                            rs.process(&src_buf[..frames * 2], &mut out_buf);
                            ring.lock().unwrap().extend(out_buf.iter().copied());
                        }
                        Ok(source::Read::Eof) => {
                            eof = true;
                            break;
                        }
                        Err(e) => {
                            src = None;
                            shared.set_state(State::Stopped);
                            let _ = etx.send(PlayerEvent::Error(format!("{e:#}")));
                            break;
                        }
                    }
                }
                hungry = got && room && !eof && src.is_some();
                if !shared.primed.load(Relaxed)
                    && (eof || ring.lock().unwrap().len() >= prime_cap)
                {
                    shared.primed.store(true, Relaxed);
                }
            }
            if eof && src.is_some() && ring.lock().unwrap().is_empty() {
                src = None;
                eof = false;
                let _ = etx.send(PlayerEvent::TrackEnded);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
