//! Disc ripping. spndl drives the classic external tools — cdparanoia + flac
//! for audio, dd/ddrescue for ISO images, cdrdao for raw BIN/CUE game discs,
//! dvdbackup for decrypted DVD-Video — and reports progress by watching the
//! bytes land in the output files. In demo mode audio rips synthesize real
//! FLACs and data rips are simulated, so the whole panel works with no drive.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::cd::{DataDisc, DataKind, DiscInfo};
use crate::demo;
use crate::meta::DiscMeta;

/// Raw CD audio bytes per sector (2352 = 588 frames × 4 bytes).
const RAW_SECTOR: u64 = 2352;
const DATA_SECTOR: u64 = 2048;

// ---------------------------------------------------------------------------
// What's in the drive, and how it can be ripped
// ---------------------------------------------------------------------------

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub enum RipTarget {
    /// An audio or mixed-mode CD (the disc spndl can also play).
    AudioCd {
        device: String,
        disc: DiscInfo,
        meta: Option<DiscMeta>,
        demo: bool,
    },
    /// A pure data disc: game/software CD or DVD, or a DVD-Video movie.
    Data {
        device: String,
        info: DataDisc,
        demo: bool,
    },
}

impl RipTarget {
    /// Game-ish discs get the platformer animation while ripping.
    pub fn is_game(&self) -> bool {
        match self {
            RipTarget::AudioCd { disc, .. } => disc.tracks.iter().any(|t| t.is_data),
            RipTarget::Data { info, .. } => {
                matches!(info.kind, DataKind::DataCd | DataKind::Dvd)
            }
        }
    }

    pub fn headline(&self) -> String {
        match self {
            RipTarget::AudioCd { disc, meta, .. } => {
                let what = match meta {
                    Some(m) => format!("{} — {}", m.artist, m.album),
                    None => "Audio CD".into(),
                };
                let n_data = disc.tracks.iter().filter(|t| t.is_data).count();
                if n_data > 0 {
                    format!(
                        "MIXED-MODE CD · {what} · {} audio + {n_data} data",
                        disc.audio_indices().len()
                    )
                } else {
                    format!("AUDIO CD · {what} · {} tracks", disc.tracks.len())
                }
            }
            RipTarget::Data { info, .. } => format!(
                "{} · {} · {}",
                info.kind.label(),
                info.label,
                fmt_bytes(info.size_bytes)
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    /// cdparanoia → flac, one tagged file per audio track.
    FlacTracks,
    /// ddrescue (or dd) → .iso byte copy.
    Iso,
    /// cdrdao --read-raw → .bin/.toc/.cue, the emulator-ready format.
    BinCue,
    /// dvdbackup -M → decrypted VIDEO_TS mirror (CSS removed via libdvdcss).
    DvdBackup,
}

pub struct MethodEntry {
    pub method: Method,
    pub title: String,
    pub detail: String,
    /// None = ready; Some(msg) says which tool to install.
    pub missing: Option<String>,
}

fn have(bin: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|d| {
        d.join(bin)
            .metadata()
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

fn need(demo: bool, bins: &[&str], pkg: &str) -> Option<String> {
    if demo {
        return None; // demo rips are simulated
    }
    let missing: Vec<&str> = bins.iter().copied().filter(|b| !have(b)).collect();
    if missing.is_empty() {
        None
    } else {
        Some(format!("needs {} — pacman -S {pkg}", missing.join(" + ")))
    }
}

fn bin_cue_entry(demo: bool, for_game: bool) -> MethodEntry {
    MethodEntry {
        method: Method::BinCue,
        title: "Raw BIN + CUE  (cdrdao)".into(),
        detail: if for_game {
            "exact raw copy — the format emulators want (PS1, Saturn, Sega CD…)".into()
        } else {
            "exact raw copy of the whole disc, burnable / emulator-ready".into()
        },
        missing: need(demo, &["cdrdao"], "cdrdao"),
    }
}

fn iso_entry(kind: DataKind) -> MethodEntry {
    let ddrescue = have("ddrescue");
    MethodEntry {
        method: Method::Iso,
        title: if ddrescue {
            "Disc image  (ddrescue → .iso)".into()
        } else {
            "Disc image  (dd → .iso)".into()
        },
        detail: match (kind, ddrescue) {
            (DataKind::DvdVideo, _) => {
                "byte copy; CSS stays, but mpv/VLC play it via libdvdcss".into()
            }
            (_, true) => "error-tolerant byte copy with a rescue map for retries".into(),
            (_, false) => "byte-for-byte copy (install ddrescue for scratched discs)".into(),
        },
        missing: None, // dd is always there
    }
}

/// The rip methods that make sense for this disc, best first.
pub fn methods_for(t: &RipTarget) -> Vec<MethodEntry> {
    match t {
        RipTarget::AudioCd { disc, demo, .. } => {
            let has_data = disc.tracks.iter().any(|t| t.is_data);
            let flac = MethodEntry {
                method: Method::FlacTracks,
                title: "FLAC tracks  (cdparanoia → flac)".into(),
                detail: "tagged lossless files, one per audio track".into(),
                missing: need(
                    false, // even demo rips run the real flac encoder
                    if *demo {
                        &["flac"]
                    } else {
                        &["cdparanoia", "flac"]
                    },
                    "cdparanoia flac",
                ),
            };
            if has_data {
                // Mixed mode = almost certainly a game disc: raw copy first.
                vec![bin_cue_entry(*demo, true), flac]
            } else {
                vec![flac, bin_cue_entry(*demo, false)]
            }
        }
        RipTarget::Data { info, demo, .. } => {
            let mut v = Vec::new();
            if info.kind == DataKind::DvdVideo {
                v.push(MethodEntry {
                    method: Method::DvdBackup,
                    title: "Decrypted VIDEO_TS  (dvdbackup)".into(),
                    detail: "CSS removed via libdvdcss — plays anywhere, HandBrake-ready".into(),
                    missing: need(*demo, &["dvdbackup"], "dvdbackup"),
                });
            }
            v.push(iso_entry(info.kind));
            if info.kind == DataKind::DataCd {
                v.push(bin_cue_entry(*demo, true));
            }
            v
        }
    }
}

// ---------------------------------------------------------------------------
// Progress + job handle
// ---------------------------------------------------------------------------

pub struct Progress {
    pub phase: String,
    pub done: u64,
    pub total: u64,
    /// Bytes per second, smoothed.
    pub speed: f64,
    pub dest: String,
    pub started: Instant,
    /// Some(...) once the job finished: Ok(summary) or Err(what went wrong).
    pub outcome: Option<Result<String, String>>,
}

pub struct RipJob {
    pub progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
}

impl RipJob {
    pub fn cancel(&self) {
        self.cancel.store(true, Relaxed);
    }

    pub fn finished(&self) -> bool {
        self.progress
            .lock()
            .map(|p| p.outcome.is_some())
            .unwrap_or(true)
    }
}

#[cfg(test)]
impl RipJob {
    /// A job that never ran anything, for tests that only need `job.is_some()`.
    pub fn idle_for_test() -> Self {
        RipJob {
            progress: Arc::new(Mutex::new(Progress {
                phase: "test".into(),
                done: 0,
                total: 0,
                speed: 0.0,
                dest: String::new(),
                started: Instant::now(),
                outcome: None,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

type Prog = Arc<Mutex<Progress>>;

fn set(p: &Prog, f: impl FnOnce(&mut Progress)) {
    if let Ok(mut g) = p.lock() {
        f(&mut g);
    }
}

pub fn start(target: RipTarget, method: Method, rip_dir: PathBuf) -> RipJob {
    let progress = Arc::new(Mutex::new(Progress {
        phase: "starting…".into(),
        done: 0,
        total: 0,
        speed: 0.0,
        dest: rip_dir.display().to_string(),
        started: Instant::now(),
        outcome: None,
    }));
    let cancel = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancel.clone());
    thread::spawn(move || {
        let r = run(&target, method, &rip_dir, &p, &c).map_err(|e| format!("{e:#}"));
        set(&p, |g| g.outcome = Some(r));
    });
    RipJob { progress, cancel }
}

fn run(target: &RipTarget, method: Method, rip_dir: &Path, p: &Prog, c: &Cancel) -> Result<String> {
    fs::create_dir_all(rip_dir).with_context(|| format!("create rip dir {}", rip_dir.display()))?;
    match (target, method) {
        (
            RipTarget::AudioCd {
                device,
                disc,
                meta,
                demo,
            },
            Method::FlacTracks,
        ) => rip_flac(device, disc, meta.as_ref(), *demo, rip_dir, p, c),
        (
            RipTarget::AudioCd {
                device,
                disc,
                meta,
                demo,
            },
            Method::BinCue,
        ) => {
            let name = meta
                .as_ref()
                .map(|m| format!("{} - {}", m.artist, m.album))
                .unwrap_or_else(|| format!("AudioCD-{}", short_id(&disc.disc_id)));
            let total = disc.lead_out_lba as u64 * RAW_SECTOR;
            rip_bincue(device, &name, total, *demo, rip_dir, p, c)
        }
        (RipTarget::Data { device, info, demo }, Method::Iso) => {
            rip_iso(device, info, *demo, rip_dir, p, c)
        }
        (RipTarget::Data { device, info, demo }, Method::BinCue) => {
            let total = info.size_bytes / DATA_SECTOR * RAW_SECTOR;
            rip_bincue(device, &info.label, total, *demo, rip_dir, p, c)
        }
        (RipTarget::Data { device, info, demo }, Method::DvdBackup) => {
            rip_dvdbackup(device, info, *demo, rip_dir, p, c)
        }
        _ => bail!("that method doesn't apply to this disc"),
    }
}

// ---------------------------------------------------------------------------
// Shared plumbing
// ---------------------------------------------------------------------------

type Cancel = Arc<AtomicBool>;

struct Meter {
    at: Instant,
    bytes: u64,
    speed: f64,
}

impl Meter {
    fn new(bytes: u64) -> Self {
        Self {
            at: Instant::now(),
            bytes,
            speed: 0.0,
        }
    }

    fn tick(&mut self, bytes: u64) -> f64 {
        let dt = self.at.elapsed().as_secs_f64();
        if dt >= 0.5 {
            let inst = (bytes.saturating_sub(self.bytes)) as f64 / dt;
            self.speed = if self.speed == 0.0 {
                inst
            } else {
                self.speed * 0.7 + inst * 0.3
            };
            self.at = Instant::now();
            self.bytes = bytes;
        }
        self.speed
    }
}

fn log_path(dir: &Path) -> PathBuf {
    dir.join(".spndl-rip.log")
}

fn log_file(dir: &Path) -> Stdio {
    File::options()
        .create(true)
        .append(true)
        .open(log_path(dir))
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null())
}

fn stderr_tail(dir: &Path) -> String {
    let Ok(s) = fs::read_to_string(log_path(dir)) else {
        return String::new();
    };
    let tail: Vec<&str> = s
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(2)
        .collect();
    tail.into_iter().rev().collect::<Vec<_>>().join(" · ")
}

fn cancelled(c: &Cancel) -> bool {
    c.load(Relaxed)
}

enum Watch {
    File(PathBuf),
    Dir(PathBuf),
}

impl Watch {
    fn bytes(&self) -> u64 {
        match self {
            Watch::File(p) => fs::metadata(p).map(|m| m.len()).unwrap_or(0),
            Watch::Dir(p) => dir_size(p),
        }
    }
}

fn dir_size(p: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(p) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Babysit a child process while tracking output growth. `base` is progress
/// already banked from earlier phases.
fn supervise(
    mut child: Child,
    watch: Watch,
    base: u64,
    what: &str,
    log_dir: &Path,
    p: &Prog,
    c: &Cancel,
) -> Result<()> {
    let mut meter = Meter::new(base);
    loop {
        if cancelled(c) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("cancelled");
        }
        let done = base + watch.bytes();
        let speed = meter.tick(done);
        set(p, |g| {
            g.done = if g.total > 0 { done.min(g.total) } else { done };
            g.speed = speed;
        });
        match child.try_wait().context("wait on child")? {
            Some(st) if st.success() => return Ok(()),
            Some(st) => {
                let tail = stderr_tail(log_dir);
                if tail.is_empty() {
                    bail!("{what} failed ({st})");
                }
                bail!("{what} failed: {tail}");
            }
            None => thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Demo data rips write nothing; they just animate the panel.
fn simulate(total: u64, label: &str, p: &Prog, c: &Cancel) -> Result<String> {
    let rate = (total as f64 / 9.0).max(1.0);
    set(p, |g| g.total = total);
    let start = Instant::now();
    loop {
        if cancelled(c) {
            bail!("cancelled");
        }
        let done = ((start.elapsed().as_secs_f64() * rate) as u64).min(total);
        set(p, |g| {
            g.done = done;
            g.speed = rate;
        });
        if done >= total {
            return Ok(format!("demo: simulated rip of {label} — nothing written"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | '\0' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let s = s.trim().trim_matches('.').trim().to_string();
    if s.is_empty() {
        "disc".into()
    } else {
        s
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// foo.iso, foo (2).iso, foo (3).iso…
fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}).{ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

pub fn fmt_bytes(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1.0 {
        format!("{gb:.2} GB")
    } else {
        format!("{:.0} MB", b as f64 / 1e6)
    }
}

// ---------------------------------------------------------------------------
// Audio → FLAC
// ---------------------------------------------------------------------------

fn rip_flac(
    device: &str,
    disc: &DiscInfo,
    meta: Option<&DiscMeta>,
    demo: bool,
    rip_dir: &Path,
    p: &Prog,
    c: &Cancel,
) -> Result<String> {
    let audio = disc.audio_indices();
    if audio.is_empty() {
        bail!("no audio tracks on this disc");
    }
    let (artist, album) = match meta {
        Some(m) => (m.artist.clone(), m.album.clone()),
        None => (
            "Unknown Artist".into(),
            format!("Audio CD {}", short_id(&disc.disc_id)),
        ),
    };
    let dir = rip_dir.join(sanitize(&format!("{artist} - {album}")));
    fs::create_dir_all(&dir)?;
    let total: u64 = audio
        .iter()
        .map(|&i| disc.tracks[i].sectors as u64 * RAW_SECTOR)
        .sum();
    set(p, |g| {
        g.total = total;
        g.dest = dir.display().to_string();
    });

    let mut base = 0u64;
    let mut meter = Meter::new(0);
    for (k, &i) in audio.iter().enumerate() {
        let t = &disc.tracks[i];
        let title = meta
            .and_then(|m| m.tracks.get(k))
            .map(|tm| tm.title.clone())
            .unwrap_or_else(|| format!("Track {:02}", t.number));
        let track_artist = meta
            .and_then(|m| m.tracks.get(k))
            .and_then(|tm| tm.artist.clone())
            .unwrap_or_else(|| artist.clone());
        set(p, |g| {
            g.phase = format!("track {:02}/{:02} — {title}", k + 1, audio.len())
        });

        let out = dir.join(sanitize(&format!("{:02} - {title}.flac", t.number)));
        let mut cmd = Command::new("flac");
        cmd.args([
            "--silent",
            "--force",
            "--force-raw-format",
            "--endian=little",
            "--sign=signed",
            "--channels=2",
            "--bps=16",
            "--sample-rate=44100",
        ]);
        cmd.arg("-T").arg(format!("TITLE={title}"));
        cmd.arg("-T").arg(format!("ARTIST={track_artist}"));
        cmd.arg("-T").arg(format!("ALBUM={album}"));
        cmd.arg("-T").arg(format!("ALBUMARTIST={artist}"));
        cmd.arg("-T").arg(format!("TRACKNUMBER={}", t.number));
        if let Some(y) = meta.and_then(|m| m.year.clone()) {
            cmd.arg("-T").arg(format!("DATE={y}"));
        }
        cmd.arg("-o").arg(&out).arg("-");
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(log_file(&dir));
        let mut flac = cmd.spawn().context("spawn flac")?;
        let mut sink = flac.stdin.take().expect("flac stdin");
        let track_bytes = t.sectors as u64 * RAW_SECTOR;

        let pumped: Result<()> = if demo {
            pump_demo(
                i as u64,
                t.total_frames(),
                &mut sink,
                base,
                p,
                c,
                &mut meter,
            )
        } else {
            let mut cdp = Command::new("cdparanoia")
                .args(["-r", "-q", "-d", device, &t.number.to_string(), "-"])
                .stdout(Stdio::piped())
                .stderr(log_file(&dir))
                .spawn()
                .context("spawn cdparanoia")?;
            let src = cdp.stdout.take().expect("cdparanoia stdout");
            let r = pump(src, &mut sink, base, p, c, &mut meter);
            match r {
                Ok(()) => {
                    let st = cdp.wait().context("wait cdparanoia")?;
                    if !st.success() {
                        Err(anyhow::anyhow!("cdparanoia failed: {}", stderr_tail(&dir)))
                    } else {
                        Ok(())
                    }
                }
                Err(e) => {
                    let _ = cdp.kill();
                    let _ = cdp.wait();
                    Err(e)
                }
            }
        };
        drop(sink);
        if let Err(e) = pumped {
            let _ = flac.kill();
            let _ = flac.wait();
            let _ = fs::remove_file(&out);
            return Err(e);
        }
        let st = flac.wait().context("wait flac")?;
        if !st.success() {
            bail!("flac failed on {title}: {}", stderr_tail(&dir));
        }
        base += track_bytes;
        set(p, |g| g.done = base);
    }
    let _ = fs::remove_file(log_path(&dir));
    Ok(format!("ripped {} tracks → {}", audio.len(), dir.display()))
}

fn pump(
    mut src: impl Read,
    dst: &mut impl Write,
    base: u64,
    p: &Prog,
    c: &Cancel,
    meter: &mut Meter,
) -> Result<()> {
    let mut buf = [0u8; 64 * 1024];
    let mut n = 0u64;
    loop {
        if cancelled(c) {
            bail!("cancelled");
        }
        let r = src.read(&mut buf).context("read from ripper")?;
        if r == 0 {
            return Ok(());
        }
        dst.write_all(&buf[..r]).context("write to flac")?;
        n += r as u64;
        let speed = meter.tick(base + n);
        set(p, |g| {
            g.done = base + n;
            g.speed = speed;
        });
    }
}

/// Demo audio rips synthesize the demo tracks and encode real FLAC files.
fn pump_demo(
    seed: u64,
    total_frames: u64,
    dst: &mut impl Write,
    base: u64,
    p: &Prog,
    c: &Cancel,
    meter: &mut Meter,
) -> Result<()> {
    const CHUNK_FRAMES: u64 = 16384;
    let mut buf = Vec::with_capacity((CHUNK_FRAMES * 4) as usize);
    let mut frame = 0u64;
    while frame < total_frames {
        if cancelled(c) {
            bail!("cancelled");
        }
        buf.clear();
        let end = (frame + CHUNK_FRAMES).min(total_frames);
        for f in frame..end {
            let (l, r) = demo::sample(seed, f);
            buf.extend_from_slice(&((l * 32767.0) as i16).to_le_bytes());
            buf.extend_from_slice(&((r * 32767.0) as i16).to_le_bytes());
        }
        dst.write_all(&buf).context("write to flac")?;
        frame = end;
        let done = base + frame * 4;
        let speed = meter.tick(done);
        set(p, |g| {
            g.done = done;
            g.speed = speed;
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Data discs
// ---------------------------------------------------------------------------

fn rip_iso(
    device: &str,
    info: &DataDisc,
    demo: bool,
    rip_dir: &Path,
    p: &Prog,
    c: &Cancel,
) -> Result<String> {
    let out = unique_path(rip_dir, &sanitize(&info.label), "iso");
    set(p, |g| {
        g.total = info.size_bytes;
        g.dest = out.display().to_string();
        g.phase = "reading disc image".into();
    });
    if demo {
        return simulate(info.size_bytes, &info.label, p, c);
    }
    let child = if have("ddrescue") {
        let map = out.with_extension("map");
        Command::new("ddrescue")
            .args(["-b", "2048"])
            .arg(device)
            .arg(&out)
            .arg(&map)
            .stdout(log_file(rip_dir))
            .stderr(log_file(rip_dir))
            .spawn()
            .context("spawn ddrescue")?
    } else {
        Command::new("dd")
            .arg(format!("if={device}"))
            .arg(format!("of={}", out.display()))
            .args(["bs=2048", "conv=noerror,sync"])
            .stdout(Stdio::null())
            .stderr(log_file(rip_dir))
            .spawn()
            .context("spawn dd")?
    };
    supervise(
        child,
        Watch::File(out.clone()),
        0,
        "disc image",
        rip_dir,
        p,
        c,
    )?;
    let _ = fs::remove_file(log_path(rip_dir));
    Ok(format!("wrote {}", out.display()))
}

fn rip_bincue(
    device: &str,
    name: &str,
    total: u64,
    demo: bool,
    rip_dir: &Path,
    p: &Prog,
    c: &Cancel,
) -> Result<String> {
    let stem = sanitize(name);
    let dir = rip_dir.join(&stem);
    fs::create_dir_all(&dir)?;
    set(p, |g| {
        g.total = total;
        g.dest = dir.display().to_string();
        g.phase = "raw read (bin/cue)".into();
    });
    if demo {
        return simulate(total, name, p, c);
    }
    let bin = dir.join(format!("{stem}.bin"));
    let toc = dir.join(format!("{stem}.toc"));
    let child = Command::new("cdrdao")
        .args(["read-cd", "--device", device, "--read-raw", "--datafile"])
        .arg(&bin)
        .arg(&toc)
        .stdout(log_file(&dir))
        .stderr(log_file(&dir))
        .spawn()
        .context("spawn cdrdao")?;
    supervise(child, Watch::File(bin.clone()), 0, "cdrdao", &dir, p, c)?;
    let cue = dir.join(format!("{stem}.cue"));
    let cue_note = if have("toc2cue") {
        let ok = Command::new("toc2cue")
            .arg(&toc)
            .arg(&cue)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            ".bin + .cue"
        } else {
            ".bin + .toc (cue conversion failed)"
        }
    } else {
        ".bin + .toc"
    };
    let _ = fs::remove_file(log_path(&dir));
    Ok(format!("wrote {cue_note} → {}", dir.display()))
}

fn rip_dvdbackup(
    device: &str,
    info: &DataDisc,
    demo: bool,
    rip_dir: &Path,
    p: &Prog,
    c: &Cancel,
) -> Result<String> {
    let name = sanitize(&info.label);
    let dir = rip_dir.join(&name);
    set(p, |g| {
        // The decrypted mirror is a little smaller than the raw disc.
        g.total = info.size_bytes;
        g.dest = dir.display().to_string();
        g.phase = "mirroring VIDEO_TS (decrypting)".into();
    });
    if demo {
        return simulate(info.size_bytes, &info.label, p, c);
    }
    let child = Command::new("dvdbackup")
        .args(["-M", "-i", device, "-o"])
        .arg(rip_dir)
        .args(["-n", &name])
        .stdout(log_file(rip_dir))
        .stderr(log_file(rip_dir))
        .spawn()
        .context("spawn dvdbackup")?;
    supervise(
        child,
        Watch::Dir(dir.clone()),
        0,
        "dvdbackup",
        rip_dir,
        p,
        c,
    )?;
    let _ = fs::remove_file(log_path(rip_dir));
    Ok(format!("mirrored VIDEO_TS → {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filenames() {
        assert_eq!(sanitize("AC/DC: Back in Black"), "AC-DC: Back in Black");
        assert_eq!(sanitize("  ..  "), "disc");
        assert_eq!(sanitize("plain"), "plain");
    }

    #[test]
    fn bytes_format() {
        assert_eq!(fmt_bytes(650_000_000), "650 MB");
        assert_eq!(fmt_bytes(4_700_000_000), "4.70 GB");
    }

    #[test]
    fn methods_match_disc_kind() {
        let dvd = RipTarget::Data {
            device: "/dev/sr0".into(),
            info: DataDisc {
                kind: DataKind::DvdVideo,
                label: "MOVIE".into(),
                size_bytes: 7_000_000_000,
            },
            demo: true,
        };
        let m = methods_for(&dvd);
        assert_eq!(m[0].method, Method::DvdBackup);
        assert!(m.iter().any(|e| e.method == Method::Iso));

        let cd = RipTarget::Data {
            device: "/dev/sr0".into(),
            info: DataDisc {
                kind: DataKind::DataCd,
                label: "GAME".into(),
                size_bytes: 650_000_000,
            },
            demo: true,
        };
        let m = methods_for(&cd);
        assert!(m.iter().any(|e| e.method == Method::BinCue));
        assert!(m.iter().all(|e| e.method != Method::DvdBackup));
    }
}
