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
    /// A track boundary inside the run: every frame handed out before this
    /// belongs to the previous segment, every frame after it to the segment
    /// of `track_index` (the track that *starts* here). Returned once per
    /// boundary, with nothing written into the buffer. Never returned before
    /// the first segment or after the last one (that is `Eof`).
    Boundary { track_index: usize },
    /// The whole run has been delivered.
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
/// Size of the byte buffer a `RunSource` hands to its PCM reader.
const PCM_BUF_BYTES: usize = DIRECT_CHUNK_SECTORS as usize * RAW_SECTOR_BYTES;

// ---------------------------------------------------------------------------
// Run sources: one PCM byte stream for the whole run, cut into segments.

/// A stream of raw CD-DA PCM (16-bit LE stereo) covering a whole run, without
/// any notion of tracks. `RunSource` cuts it up.
pub trait PcmReader: Send {
    /// Fill the front of `out` and return the number of bytes written. `0`
    /// means the stream has ended; the length need not be frame-aligned.
    fn read_pcm(&mut self, out: &mut [u8]) -> Result<usize>;
}

/// Turns a PCM stream into the segment-aware `AudioSource` protocol: it
/// hands out exactly `segments[k].frames` frames per segment (the first one
/// minus the start offset), returns one `Read::Boundary` between segments and
/// never mixes two segments in one read. The TOC lengths are authoritative:
/// if the stream ends early the rest is silence, and if it runs long the
/// excess is not read, so a boundary never moves.
pub struct RunSource<R: PcmReader> {
    reader: R,
    segments: Vec<Segment>,
    /// Segment currently being delivered, and the frames of it still owed.
    cur: usize,
    left: u64,
    buf: Vec<u8>,
    /// Unconsumed bytes are `buf[pos..filled]`.
    pos: usize,
    filled: usize,
    /// The reader returned end-of-stream.
    ended: bool,
}

impl<R: PcmReader> RunSource<R> {
    /// `start_frame` is an offset into the first segment. It must match what
    /// `reader` was positioned at (the caller rounds it to a whole sector).
    pub fn new(reader: R, segments: &[Segment], start_frame: u64) -> Self {
        let first = segments.first().map_or(0, |s| s.frames);
        Self {
            reader,
            segments: segments.to_vec(),
            cur: 0,
            left: first.saturating_sub(start_frame),
            buf: vec![0; PCM_BUF_BYTES],
            pos: 0,
            filled: 0,
            ended: false,
        }
    }

    /// One blocking read from the stream, keeping a trailing partial frame.
    fn refill(&mut self) -> Result<()> {
        let keep = self.filled - self.pos;
        self.buf.copy_within(self.pos..self.filled, 0);
        self.pos = 0;
        self.filled = keep;
        let n = self.reader.read_pcm(&mut self.buf[keep..])?;
        if n == 0 {
            self.ended = true;
        }
        self.filled += n;
        Ok(())
    }
}

impl<R: PcmReader> AudioSource for RunSource<R> {
    fn read_frames(&mut self, buf: &mut [f32]) -> Result<Read> {
        if self.left == 0 {
            if self.cur + 1 >= self.segments.len() {
                return Ok(Read::Eof);
            }
            self.cur += 1;
            self.left = self.segments[self.cur].frames;
            return Ok(Read::Boundary {
                track_index: self.segments[self.cur].track_index,
            });
        }
        let want = (buf.len() / 2).min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if want == 0 {
            return Ok(Read::Data(0));
        }
        if !self.ended && self.filled - self.pos < 4 {
            self.refill()?;
        }
        let avail = (self.filled - self.pos) / 4;
        let n = if avail > 0 {
            let n = want.min(avail);
            pcm_to_f32(&self.buf[self.pos..self.pos + n * 4], &mut buf[..n * 2]);
            self.pos += n * 4;
            n
        } else if self.ended {
            // The medium delivered less than the TOC promised: silence.
            buf[..want * 2].fill(0.0);
            want
        } else {
            return Ok(Read::Data(0));
        };
        self.left -= n as u64;
        Ok(Read::Data(n))
    }
}

/// Raw sector access for `DirectReader` (the drive in production, a fake in
/// tests).
pub trait SectorDevice: Send {
    fn read_sectors(&mut self, lba: u32, buf: &mut [u8]) -> Result<()>;
}

impl SectorDevice for File {
    fn read_sectors(&mut self, lba: u32, buf: &mut [u8]) -> Result<()> {
        drive::read_audio_sectors(self, lba, buf)
            .map_err(|e| anyhow::anyhow!("CDROMREADAUDIO at sector {lba}: {e}"))
    }
}

/// Plays straight off the disc with the kernel's CDROMREADAUDIO ioctl. No
/// verification, like a hardware player: an unreadable chunk is retried once,
/// then becomes silence instead of a stall. One handle serves the whole run
/// (`next_lba..end_lba`), so chunks may straddle segment boundaries.
pub struct DirectReader<D: SectorDevice> {
    dev: D,
    next_lba: u32,
    end_lba: u32,
    bad_run: u32,
}

impl<D: SectorDevice> DirectReader<D> {
    pub fn new(dev: D, start_lba: u32, end_lba: u32) -> Self {
        Self {
            dev,
            next_lba: start_lba.min(end_lba),
            end_lba,
            bad_run: 0,
        }
    }
}

impl<D: SectorDevice> PcmReader for DirectReader<D> {
    fn read_pcm(&mut self, out: &mut [u8]) -> Result<usize> {
        if self.next_lba >= self.end_lba {
            return Ok(0);
        }
        let lba = self.next_lba;
        let max = (out.len() / RAW_SECTOR_BYTES).min(DIRECT_CHUNK_SECTORS as usize) as u32;
        let n = (self.end_lba - lba).min(max);
        anyhow::ensure!(n > 0, "read buffer smaller than one sector");
        let buf = &mut out[..n as usize * RAW_SECTOR_BYTES];
        let mut res = self.dev.read_sectors(lba, buf);
        if res.is_err() {
            res = self.dev.read_sectors(lba, buf);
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
        Ok(buf.len())
    }
}

/// Verified playback: one cdparanoia process streams raw 16-bit LE stereo PCM
/// for the whole run to stdout. Seeking is handled by the engine respawning
/// the source at an offset.
pub struct ParanoiaReader {
    child: Child,
    stdout: ChildStdout,
}

impl ParanoiaReader {
    /// `first_track..=last_track` (TOC numbers), starting `start_sector_in_track`
    /// sectors into the first one.
    pub fn new(
        device: &str,
        first_track: u8,
        last_track: u8,
        start_sector_in_track: u32,
        paranoia: Paranoia,
    ) -> Result<Self> {
        let span = paranoia_span(first_track, last_track, start_sector_in_track);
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
        Ok(Self { child, stdout })
    }
}

/// cdparanoia span argument, e.g. `3-5` or `3[0:12.40]-5`.
fn paranoia_span(first_track: u8, last_track: u8, start_sector_in_track: u32) -> String {
    if start_sector_in_track == 0 {
        format!("{first_track}-{last_track}")
    } else {
        let s = start_sector_in_track;
        let (min, sec, frm) = (s / (75 * 60), (s / 75) % 60, s % 75);
        format!("{first_track}[{min}:{sec:02}.{frm:02}]-{last_track}")
    }
}

impl PcmReader for ParanoiaReader {
    fn read_pcm(&mut self, out: &mut [u8]) -> Result<usize> {
        // One blocking read; the pipe hands over whatever is available.
        self.stdout.read(out).context("read from cdparanoia")
    }
}

impl Drop for ParanoiaReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Demo run: the segments' synth sources chained back to back.
struct DemoRun {
    segments: Vec<Segment>,
    cur: usize,
    src: DemoSource,
}

impl DemoRun {
    fn new(segments: &[Segment], start_frame: u64) -> Self {
        let first = segments[0];
        Self {
            segments: segments.to_vec(),
            cur: 0,
            src: DemoSource::new(first.track_index as u64, start_frame, first.frames),
        }
    }
}

impl AudioSource for DemoRun {
    fn read_frames(&mut self, buf: &mut [f32]) -> Result<Read> {
        match self.src.read_frames(buf)? {
            Read::Eof if self.cur + 1 < self.segments.len() => {
                self.cur += 1;
                let seg = self.segments[self.cur];
                self.src = DemoSource::new(seg.track_index as u64, 0, seg.frames);
                Ok(Read::Boundary {
                    track_index: seg.track_index,
                })
            }
            other => Ok(other),
        }
    }
}

// ---------------------------------------------------------------------------

/// One track of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    /// Index into `DiscInfo::tracks` (not the TOC track number).
    pub track_index: usize,
    /// Length of the whole track in 44.1 kHz frames, from the TOC
    /// (`TrackInfo::total_frames()`). Authoritative: a source delivers exactly
    /// this many frames per segment (minus `start_frame` for the first one),
    /// padding with silence if the medium delivers less.
    pub frames: u64,
}

/// Where a run's audio comes from.
#[derive(Clone, Debug)]
pub enum SourceKind {
    /// Demo synth: segment `k` is `demo::sample(segments[k].track_index, f)`.
    Demo,
    Cd {
        device: String,
        /// Absolute LBA where the first segment (its index 01) starts.
        start_lba: u32,
        /// TOC track number of the first segment. The segments are contiguous
        /// audio tracks, so segment `k` is TOC track `first_track + k`.
        first_track: u8,
        paranoia: Paranoia,
    },
}

/// A run: the starting track plus the audio tracks that follow it without a
/// break on the disc (each segment starts at the sector where the previous one
/// ends). Always at least one segment.
#[derive(Clone, Debug)]
pub struct PlaySpec {
    pub kind: SourceKind,
    pub segments: Vec<Segment>,
}

impl PlaySpec {
    /// Track index of the first segment (where playback starts).
    pub fn first_track_index(&self) -> usize {
        self.segments.first().map(|s| s.track_index).unwrap_or(0)
    }
}

/// Open a source for the whole run `spec`, starting `start_frame` frames into
/// the first segment (rounded down to a whole sector for a disc).
pub fn create(spec: &PlaySpec, start_frame: u64) -> Result<Box<dyn AudioSource>> {
    let first = *spec.segments.first().context("empty play spec")?;
    match &spec.kind {
        SourceKind::Demo => Ok(Box::new(DemoRun::new(&spec.segments, start_frame))),
        SourceKind::Cd {
            device,
            start_lba,
            first_track,
            paranoia,
        } => {
            let first_sectors = first.frames / FRAMES_PER_SECTOR;
            let skip = (start_frame / FRAMES_PER_SECTOR).min(first_sectors);
            let start_frame = skip * FRAMES_PER_SECTOR;
            if paranoia.uses_cdparanoia() {
                let last_track = u8::try_from(*first_track as usize + spec.segments.len() - 1)
                    .context("run extends past track 255")?;
                let reader =
                    ParanoiaReader::new(device, *first_track, last_track, skip as u32, *paranoia)?;
                Ok(Box::new(RunSource::new(
                    reader,
                    &spec.segments,
                    start_frame,
                )))
            } else {
                let file =
                    drive::open_for_audio(device).with_context(|| format!("open {device}"))?;
                Ok(Box::new(direct_run(
                    file,
                    *start_lba,
                    &spec.segments,
                    start_frame,
                )?))
            }
        }
    }
}

/// The direct-read source of a run on `dev`: one reader from the sector of
/// `start_frame` (rounded down to a whole sector) in the first segment to the
/// end of the last segment (`start_lba` + the run's TOC sectors), so nothing
/// outside the run, such as a CD-Extra session gap, is ever read.
pub(crate) fn direct_run<D: SectorDevice>(
    dev: D,
    start_lba: u32,
    segments: &[Segment],
    start_frame: u64,
) -> Result<RunSource<DirectReader<D>>> {
    let first = *segments.first().context("empty play spec")?;
    let skip = (start_frame / FRAMES_PER_SECTOR).min(first.frames / FRAMES_PER_SECTOR);
    let total: u64 = segments.iter().map(|s| s.frames).sum();
    let end_lba = u32::try_from(start_lba as u64 + total / FRAMES_PER_SECTOR)
        .context("run extends past the addressable disc")?;
    let reader = DirectReader::new(dev, start_lba + skip as u32, end_lba);
    Ok(RunSource::new(reader, segments, skip * FRAMES_PER_SECTOR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// PCM where frame `f` of the run is (f, -f) as i16 (mod 2^16 wrap is
    /// avoided by keeping runs short).
    fn pcm_frames(range: std::ops::Range<u64>) -> Vec<u8> {
        let mut v = Vec::new();
        for f in range {
            v.extend_from_slice(&(f as i16).to_le_bytes());
            v.extend_from_slice(&(f as i16).wrapping_neg().to_le_bytes());
        }
        v
    }

    /// Hands out a byte stream in the given chunk sizes (to test unaligned
    /// and straddling reads), then ends.
    struct ChunkedPcm {
        data: Vec<u8>,
        pos: usize,
        chunks: VecDeque<usize>,
    }

    impl ChunkedPcm {
        fn new(data: Vec<u8>, chunks: &[usize]) -> Self {
            Self {
                data,
                pos: 0,
                chunks: chunks.iter().copied().collect(),
            }
        }
    }

    impl PcmReader for ChunkedPcm {
        fn read_pcm(&mut self, out: &mut [u8]) -> Result<usize> {
            let c = self.chunks.pop_front().unwrap_or(4096);
            let n = c.min(out.len()).min(self.data.len() - self.pos);
            out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    fn seg(track_index: usize, frames: u64) -> Segment {
        Segment {
            track_index,
            frames,
        }
    }

    #[derive(Debug, PartialEq)]
    enum Ev {
        Data(Vec<(i16, i16)>),
        Boundary(usize),
    }

    /// Drain a source with reads of `block` frames; merges consecutive data.
    fn drain(src: &mut dyn AudioSource, block: usize) -> Vec<Ev> {
        let mut out: Vec<Ev> = Vec::new();
        let mut buf = vec![0f32; block * 2];
        let mut spins = 0;
        loop {
            match src.read_frames(&mut buf).unwrap() {
                Read::Data(0) => {
                    spins += 1;
                    assert!(spins < 10_000, "source stuck");
                }
                Read::Data(n) => {
                    spins = 0;
                    let frames = (0..n).map(|i| {
                        (
                            (buf[2 * i] * 32768.0).round() as i16,
                            (buf[2 * i + 1] * 32768.0).round() as i16,
                        )
                    });
                    match out.last_mut() {
                        Some(Ev::Data(v)) => v.extend(frames),
                        _ => out.push(Ev::Data(frames.collect())),
                    }
                }
                Read::Boundary { track_index } => out.push(Ev::Boundary(track_index)),
                Read::Eof => return out,
            }
        }
    }

    fn expect(range: std::ops::Range<u64>) -> Ev {
        Ev::Data(
            range
                .map(|f| (f as i16, (f as i16).wrapping_neg()))
                .collect(),
        )
    }

    #[test]
    fn run_source_cuts_segments_with_one_boundary_each() {
        let segs = [seg(4, 100), seg(5, 50), seg(6, 70)];
        // Chunks straddle both boundaries and end mid-frame.
        let reader = ChunkedPcm::new(pcm_frames(0..220), &[37 * 4 + 1, 3, 1000, 500, 17]);
        let mut src = RunSource::new(reader, &segs, 0);
        // A block bigger than every segment: reads must still not span two.
        let evs = drain(&mut src, 300);
        assert_eq!(
            evs,
            [
                expect(0..100),
                Ev::Boundary(5),
                expect(100..150),
                Ev::Boundary(6),
                expect(150..220),
            ]
        );
    }

    #[test]
    fn run_source_start_offset_shortens_first_segment() {
        let segs = [seg(0, 100), seg(1, 40)];
        let reader = ChunkedPcm::new(pcm_frames(30..140), &[]);
        let mut src = RunSource::new(reader, &segs, 30);
        let evs = drain(&mut src, 16);
        assert_eq!(evs, [expect(30..100), Ev::Boundary(1), expect(100..140)]);
    }

    #[test]
    fn run_source_pads_short_delivery_without_moving_boundaries() {
        let segs = [seg(7, 100), seg(8, 50), seg(9, 30)];
        // Stream ends 20 frames into the second segment.
        let reader = ChunkedPcm::new(pcm_frames(0..120), &[]);
        let mut src = RunSource::new(reader, &segs, 0);
        let evs = drain(&mut src, 64);
        let silence = |n: usize| vec![(0i16, 0i16); n];
        assert_eq!(evs.len(), 5);
        assert_eq!(evs[0], expect(0..100));
        assert_eq!(evs[1], Ev::Boundary(8));
        let Ev::Data(second) = &evs[2] else { panic!() };
        assert_eq!(second.len(), 50);
        assert_eq!(second[..20], expect(100..120).into_data()[..]);
        assert_eq!(second[20..], silence(30)[..]);
        assert_eq!(evs[3], Ev::Boundary(9));
        assert_eq!(evs[4], Ev::Data(silence(30)));
    }

    #[test]
    fn run_source_ignores_a_stream_that_runs_long() {
        let segs = [seg(0, 10), seg(1, 10)];
        let reader = ChunkedPcm::new(pcm_frames(0..500), &[]);
        let mut src = RunSource::new(reader, &segs, 0);
        let evs = drain(&mut src, 64);
        assert_eq!(evs, [expect(0..10), Ev::Boundary(1), expect(10..20)]);
    }

    #[test]
    fn run_source_single_segment_has_no_boundary() {
        let segs = [seg(2, 25)];
        let reader = ChunkedPcm::new(pcm_frames(0..25), &[]);
        let mut src = RunSource::new(reader, &segs, 0);
        assert_eq!(drain(&mut src, 8), [expect(0..25)]);
    }

    #[test]
    fn run_source_eof_is_sticky_and_silent_stream_still_has_boundaries() {
        let segs = [seg(0, 6), seg(1, 6)];
        let reader = ChunkedPcm::new(Vec::new(), &[]);
        let mut src = RunSource::new(reader, &segs, 0);
        let evs = drain(&mut src, 4);
        assert_eq!(
            evs,
            [
                Ev::Data(vec![(0, 0); 6]),
                Ev::Boundary(1),
                Ev::Data(vec![(0, 0); 6])
            ]
        );
        let mut buf = [0f32; 8];
        assert!(matches!(src.read_frames(&mut buf).unwrap(), Read::Eof));
    }

    #[test]
    fn run_source_never_returns_data_across_a_boundary() {
        let segs = [seg(0, 13), seg(1, 13), seg(2, 13)];
        for block in 1..40 {
            let reader = ChunkedPcm::new(pcm_frames(0..39), &[5, 7, 100]);
            let mut src = RunSource::new(reader, &segs, 0);
            let evs = drain(&mut src, block);
            assert_eq!(
                evs,
                [
                    expect(0..13),
                    Ev::Boundary(1),
                    expect(13..26),
                    Ev::Boundary(2),
                    expect(26..39)
                ],
                "block {block}"
            );
        }
    }

    impl Ev {
        fn into_data(self) -> Vec<(i16, i16)> {
            match self {
                Ev::Data(v) => v,
                Ev::Boundary(_) => panic!("not data"),
            }
        }
    }

    // --- DirectReader with a fake drive --------------------------------

    /// Sector `lba` is filled with the frame numbers lba*588.. (as i16).
    struct FakeDrive {
        bad: Vec<u32>,
        /// Sectors that fail only on the first attempt.
        flaky: Vec<u32>,
        calls: std::sync::Arc<std::sync::Mutex<Vec<(u32, usize)>>>,
        seen: Vec<u32>,
    }

    impl FakeDrive {
        fn new() -> Self {
            Self {
                bad: vec![],
                flaky: vec![],
                calls: Default::default(),
                seen: vec![],
            }
        }
    }

    impl SectorDevice for FakeDrive {
        fn read_sectors(&mut self, lba: u32, buf: &mut [u8]) -> Result<()> {
            let n = buf.len() / RAW_SECTOR_BYTES;
            self.calls.lock().unwrap().push((lba, n));
            for s in lba..lba + n as u32 {
                if self.bad.contains(&s) {
                    anyhow::bail!("bad sector {s}");
                }
                if self.flaky.contains(&s) && !self.seen.contains(&s) {
                    self.seen.push(s);
                    anyhow::bail!("flaky sector {s}");
                }
            }
            let first = lba as u64 * FRAMES_PER_SECTOR;
            let bytes = pcm_frames(first..first + n as u64 * FRAMES_PER_SECTOR);
            buf.copy_from_slice(&bytes);
            Ok(())
        }
    }

    const SPS: u64 = FRAMES_PER_SECTOR;

    #[test]
    fn direct_run_reads_through_boundaries_on_one_handle() {
        // Segments of 30, 20 and 40 sectors: the 26-sector chunks straddle
        // both boundaries.
        let segs = [seg(1, 30 * SPS), seg(2, 20 * SPS), seg(3, 40 * SPS)];
        let reader = DirectReader::new(FakeDrive::new(), 0, 90);
        let mut src = RunSource::new(reader, &segs, 0);
        let evs = drain(&mut src, 1000);
        assert_eq!(evs.len(), 5);
        let Ev::Data(a) = &evs[0] else { panic!() };
        assert_eq!(a.len() as u64, 30 * SPS);
        assert_eq!(evs[1], Ev::Boundary(2));
        let Ev::Data(b) = &evs[2] else { panic!() };
        assert_eq!(b.len() as u64, 20 * SPS);
        assert_eq!(
            b[0],
            ((30 * SPS) as i16, ((30 * SPS) as i16).wrapping_neg())
        );
        assert_eq!(evs[3], Ev::Boundary(3));
        let Ev::Data(c) = &evs[4] else { panic!() };
        assert_eq!(c.len() as u64, 40 * SPS);
        assert_eq!(
            c[0],
            ((50 * SPS) as i16, ((50 * SPS) as i16).wrapping_neg())
        );
    }

    #[test]
    fn direct_run_start_offset_and_no_reads_past_the_run() {
        let segs = [seg(0, 10 * SPS), seg(1, 5 * SPS)];
        // start 4 sectors in: the reader starts at lba 100 + 4.
        let drive = FakeDrive::new();
        let calls = drive.calls.clone();
        let reader = DirectReader::new(drive, 104, 115);
        let mut src = RunSource::new(reader, &segs, 4 * SPS);
        let evs = drain(&mut src, 777);
        assert_eq!(evs.len(), 3);
        let Ev::Data(a) = &evs[0] else { panic!() };
        assert_eq!(a.len() as u64, 6 * SPS);
        assert_eq!(a[0].0, ((104 * SPS) as i16));
        let calls = calls.lock().unwrap();
        let last = calls.last().unwrap();
        assert!(last.0 + last.1 as u32 <= 115, "read past end: {last:?}");
        assert_eq!(calls[0].0, 104);
    }

    #[test]
    fn direct_read_error_is_silence_of_the_same_length() {
        let segs = [seg(0, 30 * SPS), seg(1, 10 * SPS)];
        let mut drive = FakeDrive::new();
        drive.bad = vec![27, 28]; // inside the second chunk, near the boundary
        let reader = DirectReader::new(drive, 0, 40);
        let mut src = RunSource::new(reader, &segs, 0);
        let evs = drain(&mut src, 500);
        assert_eq!(evs.len(), 3);
        let Ev::Data(a) = &evs[0] else { panic!() };
        let Ev::Data(b) = &evs[2] else { panic!() };
        assert_eq!(a.len() as u64, 30 * SPS);
        assert_eq!(b.len() as u64, 10 * SPS);
        assert_eq!(evs[1], Ev::Boundary(1));
        // The failing chunk (sectors 26..40) is silent as a whole; the
        // counts are unchanged and the boundary stays put.
        assert!(a[26 * SPS as usize..].iter().all(|f| *f == (0, 0)));
        assert!(b.iter().all(|f| *f == (0, 0)));
        assert_ne!(a[25 * SPS as usize + 10], (0, 0));
    }

    #[test]
    fn direct_retries_a_flaky_chunk_once() {
        let segs = [seg(0, 30 * SPS)];
        let mut drive = FakeDrive::new();
        drive.flaky = vec![3];
        let reader = DirectReader::new(drive, 0, 30);
        let mut src = RunSource::new(reader, &segs, 0);
        let evs = drain(&mut src, 4000);
        let Ev::Data(a) = &evs[0] else { panic!() };
        assert_eq!(a.len() as u64, 30 * SPS);
        // Second try succeeded: real data, not silence.
        assert_eq!(
            a[3 * SPS as usize],
            ((3 * SPS) as i16, ((3 * SPS) as i16).wrapping_neg())
        );
    }

    #[test]
    fn direct_gives_up_after_a_long_unreadable_stretch() {
        let segs = [seg(0, 300 * SPS)];
        let mut drive = FakeDrive::new();
        drive.bad = (0..300).collect();
        let reader = DirectReader::new(drive, 0, 300);
        let mut src = RunSource::new(reader, &segs, 0);
        let mut buf = vec![0f32; 2 * 4096];
        let mut sectors = 0u64;
        let err = loop {
            match src.read_frames(&mut buf) {
                Ok(Read::Data(n)) => sectors += n as u64 / SPS,
                Ok(_) => panic!("unexpected end"),
                Err(e) => break e,
            }
        };
        assert!(err.to_string().contains("unreadable"), "{err}");
        assert!(sectors < 150 + 26);
    }

    // --- demo run, paranoia span ---------------------------------------

    #[test]
    fn demo_run_chains_segments_with_boundaries() {
        let spec = PlaySpec {
            kind: SourceKind::Demo,
            segments: vec![seg(3, 1000), seg(4, 500), seg(5, 700)],
        };
        let mut src = create(&spec, 200).unwrap();
        let mut evs = Vec::new();
        let mut buf = vec![0f32; 2 * 300];
        let mut frames = [0u64; 3];
        let mut k = 0;
        loop {
            match src.read_frames(&mut buf).unwrap() {
                Read::Data(n) => frames[k] += n as u64,
                Read::Boundary { track_index } => {
                    evs.push(track_index);
                    k += 1;
                }
                Read::Eof => break,
            }
        }
        assert_eq!(evs, [4, 5]);
        assert_eq!(frames, [800, 500, 700]);
    }

    #[test]
    fn demo_run_samples_match_the_per_track_synth() {
        let spec = PlaySpec {
            kind: SourceKind::Demo,
            segments: vec![seg(1, 10), seg(2, 10)],
        };
        let mut src = create(&spec, 0).unwrap();
        let mut buf = vec![0f32; 2 * 10];
        assert!(matches!(src.read_frames(&mut buf).unwrap(), Read::Data(10)));
        assert!(matches!(
            src.read_frames(&mut buf).unwrap(),
            Read::Boundary { track_index: 2 }
        ));
        assert!(matches!(src.read_frames(&mut buf).unwrap(), Read::Data(10)));
        assert_eq!((buf[0], buf[1]), demo::sample(2, 0));
        assert_eq!((buf[18], buf[19]), demo::sample(2, 9));
        assert!(matches!(src.read_frames(&mut buf).unwrap(), Read::Eof));
    }

    #[test]
    fn paranoia_span_covers_the_run() {
        assert_eq!(paranoia_span(3, 3, 0), "3-3");
        assert_eq!(paranoia_span(2, 6, 0), "2-6");
        // 1 min 2 s 3 frames in: 60*75 + 2*75 + 3 sectors.
        assert_eq!(paranoia_span(2, 6, 60 * 75 + 2 * 75 + 3), "2[1:02.03]-6");
    }
}
