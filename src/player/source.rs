//! Audio sources for the playback engine: direct disc reads, cdparanoia
//! (verified playback) and the demo synth. All produce interleaved stereo f32
//! frames at 44.1 kHz.

use std::fs::File;
use std::io::Read as IoRead;
use std::process::{Child, ChildStdout, Command, Stdio};

use anyhow::{Context, Result};

use crate::cd::drive::{self, RAW_SECTOR_BYTES};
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

/// How playback reads the disc (rips always use full cdparanoia).
///
/// `Off` reads the drive directly, a third of a second per request, like
/// fooyin, mpv, VLC or a hardware CD player. The cdparanoia modes verify what
/// they read, but cdparanoia also collects ~2.7 MB (16 s of audio) before it
/// writes anything, so the drive goes silent for seconds at a time and the
/// player has to ride that out from its buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paranoia {
    /// Direct CDROMREADAUDIO reads, no verification: steady and fast to start.
    Off,
    /// cdparanoia `-Y`: only cdda2wav-style overlap checking at read boundaries.
    Overlap,
    /// cdparanoia's default: full verification and retries.
    Full,
}

impl Paranoia {
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Some(Self::Off),
            "overlap" | "light" => Some(Self::Overlap),
            "full" | "on" => Some(Self::Full),
            _ => None,
        }
    }

    /// Whether this mode runs the external cdparanoia binary.
    pub fn uses_cdparanoia(self) -> bool {
        self != Self::Off
    }
}

/// 16-bit little-endian stereo PCM (CD-DA layout) to interleaved f32.
fn pcm_to_f32(bytes: &[u8], out: &mut [f32]) {
    for (o, b) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *o = i16::from_le_bytes(*b) as f32 / 32768.0;
    }
}

/// Sectors per direct read: ~1/3 s of audio. Small enough that the drive
/// streams steadily, big enough to keep per-request overhead low.
const DIRECT_CHUNK_SECTORS: u32 = 26;
/// Consecutive unreadable sectors (~2 s) before playback gives up.
const DIRECT_GIVE_UP_SECTORS: u32 = 150;

/// Plays straight off the disc with the kernel's CDROMREADAUDIO ioctl. No
/// verification, like a hardware player: an unreadable chunk is retried once,
/// then becomes silence instead of a stall.
pub struct DirectSource {
    file: File,
    next_lba: u32,
    end_lba: u32,
    chunk: Vec<u8>,
    /// Valid bytes in `chunk`, and how many of them were already handed out.
    filled: usize,
    pos: usize,
    bad_run: u32,
}

impl DirectSource {
    pub fn new(device: &str, start_lba: u32, end_lba: u32) -> Result<Self> {
        let file = drive::open_for_audio(device).with_context(|| format!("open {device}"))?;
        Ok(Self {
            file,
            next_lba: start_lba.min(end_lba),
            end_lba,
            chunk: vec![0; DIRECT_CHUNK_SECTORS as usize * RAW_SECTOR_BYTES],
            filled: 0,
            pos: 0,
            bad_run: 0,
        })
    }

    /// Read the next chunk into `self.chunk`; false at the end of the track.
    fn refill(&mut self) -> Result<bool> {
        if self.next_lba >= self.end_lba {
            return Ok(false);
        }
        let lba = self.next_lba;
        let n = (self.end_lba - lba).min(DIRECT_CHUNK_SECTORS);
        let bytes = n as usize * RAW_SECTOR_BYTES;
        let buf = &mut self.chunk[..bytes];
        let mut res = drive::read_audio_sectors(&self.file, lba, buf);
        if res.is_err() {
            res = drive::read_audio_sectors(&self.file, lba, buf);
        }
        match res {
            Ok(()) => self.bad_run = 0,
            Err(e) => {
                self.bad_run += n;
                if self.bad_run >= DIRECT_GIVE_UP_SECTORS {
                    anyhow::bail!("disc unreadable at sector {lba}: {e}");
                }
                buf.fill(0);
            }
        }
        self.next_lba += n;
        self.filled = bytes;
        self.pos = 0;
        Ok(true)
    }
}

impl AudioSource for DirectSource {
    fn read_frames(&mut self, buf: &mut [f32]) -> Result<Read> {
        if self.pos >= self.filled && !self.refill()? {
            return Ok(Read::Eof);
        }
        let frames = ((self.filled - self.pos) / 4).min(buf.len() / 2);
        pcm_to_f32(&self.chunk[self.pos..self.pos + frames * 4], buf);
        self.pos += frames * 4;
        Ok(Read::Data(frames))
    }
}

/// Verified playback: cdparanoia -r streams raw 16-bit LE stereo PCM to stdout
/// and we consume it. Seeking is handled by the engine respawning us at an offset.
pub struct ParanoiaSource {
    child: Child,
    stdout: ChildStdout,
    pending: Vec<u8>,
    eof: bool,
}

impl ParanoiaSource {
    pub fn new(
        device: &str,
        track: u8,
        start_sector_in_track: u32,
        paranoia: Paranoia,
    ) -> Result<Self> {
        let span = if start_sector_in_track == 0 {
            format!("{track}-{track}")
        } else {
            let s = start_sector_in_track;
            let (min, sec, frm) = (s / (75 * 60), (s / 75) % 60, s % 75);
            format!("{track}[{min}:{sec:02}.{frm:02}]-{track}")
        };
        let mut child = Command::new("cdparanoia")
            .args(["-r", "-q"])
            .args((paranoia == Paranoia::Overlap).then_some("-Y"))
            .args(["-d", device, &span, "-"])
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
        pcm_to_f32(&self.pending[..frames * 4], buf);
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
    Demo {
        seed: u64,
        total_frames: u64,
    },
    Cd {
        device: String,
        track: u8,
        /// Absolute start LBA and length of the track, from the TOC.
        start_lba: u32,
        sectors: u32,
        paranoia: Paranoia,
    },
}

pub fn create(spec: &PlaySpec, start_frame: u64) -> Result<Box<dyn AudioSource>> {
    match spec {
        PlaySpec::Demo { seed, total_frames } => {
            Ok(Box::new(DemoSource::new(*seed, start_frame, *total_frames)))
        }
        PlaySpec::Cd {
            device,
            track,
            start_lba,
            sectors,
            paranoia,
        } => {
            let skip = ((start_frame / FRAMES_PER_SECTOR) as u32).min(*sectors);
            Ok(if paranoia.uses_cdparanoia() {
                Box::new(ParanoiaSource::new(device, *track, skip, *paranoia)?)
            } else {
                Box::new(DirectSource::new(
                    device,
                    start_lba + skip,
                    start_lba + sectors,
                )?)
            })
        }
    }
}
