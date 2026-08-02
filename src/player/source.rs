//! Audio sources for the playback engine: cdparanoia (real disc) and the demo synth.
//! Both produce interleaved stereo f32 frames at 44.1 kHz.

use std::io::Read as IoRead;
use std::process::{Child, ChildStdout, Command, Stdio};

use anyhow::{Context, Result};

use crate::cd::FRAMES_PER_SECTOR;
use crate::demo;

pub enum Read {
    /// Frames written into the buffer (0 = nothing available right now, try again).
    Data(usize),
    Eof,
}

pub trait AudioSource: Send {
    fn read_frames(&mut self, buf: &mut [f32]) -> Result<Read>;
}

// ---------------------------------------------------------------------------

pub struct DemoSource {
    seed: u64,
    frame: u64,
    total: u64,
}

impl DemoSource {
    pub fn new(seed: u64, start_frame: u64, total_frames: u64) -> Self {
        Self {
            seed,
            frame: start_frame.min(total_frames),
            total: total_frames,
        }
    }
}

impl AudioSource for DemoSource {
    fn read_frames(&mut self, buf: &mut [f32]) -> Result<Read> {
        let want = buf.len() / 2;
        let left = (self.total - self.frame) as usize;
        let n = want.min(left);
        if n == 0 {
            return Ok(Read::Eof);
        }
        for i in 0..n {
            let (l, r) = demo::sample(self.seed, self.frame + i as u64);
            buf[2 * i] = l;
            buf[2 * i + 1] = r;
        }
        self.frame += n as u64;
        Ok(Read::Data(n))
    }
}

// ---------------------------------------------------------------------------

/// Rip-and-play: cdparanoia -r streams raw 16-bit LE stereo PCM to stdout and
/// we consume it. Seeking is handled by the engine respawning us at an offset.
pub struct ParanoiaSource {
    child: Child,
    stdout: ChildStdout,
    pending: Vec<u8>,
    eof: bool,
}

impl ParanoiaSource {
    pub fn new(device: &str, track: u8, start_sector_in_track: u32) -> Result<Self> {
        let span = if start_sector_in_track == 0 {
            format!("{track}-{track}")
        } else {
            let s = start_sector_in_track;
            let (min, sec, frm) = (s / (75 * 60), (s / 75) % 60, s % 75);
            format!("{track}[{min}:{sec:02}.{frm:02}]-{track}")
        };
        let mut child = Command::new("cdparanoia")
            .args(["-r", "-q", "-d", device, &span, "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .stdin(Stdio::null())
            .spawn()
            .context("failed to start cdparanoia — is it installed?")?;
        let stdout = child.stdout.take().context("cdparanoia stdout missing")?;
        Ok(Self {
            child,
            stdout,
            pending: Vec::with_capacity(32768),
            eof: false,
        })
    }
}

impl AudioSource for ParanoiaSource {
    fn read_frames(&mut self, buf: &mut [f32]) -> Result<Read> {
        let want_frames = buf.len() / 2;
        let want_bytes = want_frames * 4;

        // At most one blocking read per call so the engine's command loop
        // stays responsive even when the drive is slow.
        if self.pending.len() < want_bytes && !self.eof {
            let mut tmp = [0u8; 16384];
            let n = self.stdout.read(&mut tmp).context("read from cdparanoia")?;
            if n == 0 {
                self.eof = true;
            } else {
                self.pending.extend_from_slice(&tmp[..n]);
            }
        }

        let frames = (self.pending.len() / 4).min(want_frames);
        if frames == 0 {
            return if self.eof {
                Ok(Read::Eof)
            } else {
                Ok(Read::Data(0))
            };
        }
        for i in 0..frames {
            let b = &self.pending[i * 4..i * 4 + 4];
            let l = i16::from_le_bytes([b[0], b[1]]);
            let r = i16::from_le_bytes([b[2], b[3]]);
            buf[2 * i] = l as f32 / 32768.0;
            buf[2 * i + 1] = r as f32 / 32768.0;
        }
        self.pending.drain(..frames * 4);
        Ok(Read::Data(frames))
    }
}

impl Drop for ParanoiaSource {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum PlaySpec {
    Demo { seed: u64, total_frames: u64 },
    Cd { device: String, track: u8 },
}

pub fn create(spec: &PlaySpec, start_frame: u64) -> Result<Box<dyn AudioSource>> {
    match spec {
        PlaySpec::Demo { seed, total_frames } => {
            Ok(Box::new(DemoSource::new(*seed, start_frame, *total_frames)))
        }
        PlaySpec::Cd { device, track } => {
            let sector = (start_frame / FRAMES_PER_SECTOR) as u32;
            Ok(Box::new(ParanoiaSource::new(device, *track, sector)?))
        }
    }
}
