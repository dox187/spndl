//! Demo mode: a fake disc plus a deterministic synthesizer so the whole app —
//! transport, visualizers, themes — works with no drive attached.

use std::f64::consts::TAU;
use std::sync::OnceLock;

use anyhow::{anyhow, bail, Context, Result};

use crate::cache;
use crate::cd::discid::cddb_disc_id;
use crate::cd::{
    DataDisc, DataKind, DiscBackend, DiscInfo, DriveState, TrackInfo, LBA_OFFSET,
    SECTORS_PER_SECOND,
};
use crate::lyrics::{LyricLine, Lyrics, LyricsState};
use crate::meta::{self, DiscMeta, TrackMeta};
use crate::net;

pub const DEMO_DISC_ID: &str = "demo";

const TRACKS: &[(&str, u32)] = &[
    ("Ultraviolet Drive", 167),
    ("Tape Hiss Heart", 213),
    ("Midnight Arcade", 245),
    ("Chrome Bloom", 192),
    ("Static Lullaby", 324),
    ("Vector Sunset", 178),
    ("Glass Motorway", 227),
    ("Analog Afterglow", 273),
    ("Phosphor Eyes", 185),
    ("Slow Rewind (Reprise)", 372),
];

/// A demo disc whose table of contents and metadata come from a real
/// MusicBrainz disc ID (`--demo --disc-id`). The sound stays the synthesizer.
pub struct RealDemoDisc {
    pub disc: DiscInfo,
    pub meta: DiscMeta,
}

static REAL_DISC: OnceLock<RealDemoDisc> = OnceLock::new();

/// Make `disc_info()` and `metadata()` answer with `real` for the rest of the
/// process. Only the first call has an effect.
pub fn set_real_disc(real: RealDemoDisc) {
    let _ = REAL_DISC.set(real);
}

/// `true` once `--disc-id` has set a real disc: its metadata is real, so its
/// lyrics are looked up for real too (the sound stays the synthesizer).
pub fn has_real_disc() -> bool {
    REAL_DISC.get().is_some()
}

/// Build the demo disc for a MusicBrainz disc ID: fetch the TOC from MusicBrainz,
/// then take the disc metadata through the normal lookup rules (cache, the same
/// MusicBrainz answer, gnudb).
/// If only the metadata lookup fails, placeholder titles are used so the demo
/// disc still plays.
pub fn fetch_real_disc(disc_id: &str) -> Result<RealDemoDisc> {
    if disc_id.is_empty() || cache::sanitize(disc_id) != disc_id {
        bail!("`{disc_id}` is not a valid MusicBrainz disc ID");
    }
    let url = format!("https://musicbrainz.org/ws/2/discid/{disc_id}");
    let json = net::get_json(
        &url,
        &[
            ("fmt", "json"),
            ("inc", "artist-credits recordings release-groups"),
        ],
    )
    .with_context(|| format!("MusicBrainz lookup of disc ID {disc_id}"))?;
    let disc = disc_from_musicbrainz_toc(&json, disc_id)?;

    // Reuse the answer for the metadata, so an uncached disc costs one request.
    let meta = match meta::lookup_prefetched(&disc, &json) {
        Ok(m) if m.tracks.len() == disc.tracks.len() => m,
        Ok(m) => {
            eprintln!(
                "spndl: metadata has {} tracks but the TOC has {}; using placeholder titles",
                m.tracks.len(),
                disc.tracks.len()
            );
            placeholder_meta(&disc)
        }
        Err(e) => {
            eprintln!("spndl: metadata lookup failed ({e}); using placeholder titles");
            placeholder_meta(&disc)
        }
    };
    Ok(RealDemoDisc { disc, meta })
}

fn placeholder_meta(disc: &DiscInfo) -> DiscMeta {
    DiscMeta {
        artist: "Unknown Artist".into(),
        album: disc.disc_id.clone(),
        tracks: (1..=disc.tracks.len())
            .map(|n| TrackMeta {
                title: format!("Track {n}"),
                artist: None,
            })
            .collect(),
        source: "demo".into(),
        ..Default::default()
    }
}

/// Turn the top-level `offsets` (absolute track start sectors, including the
/// 150-sector lead-in) and `sectors` (absolute lead-out sector) of a MusicBrainz
/// disc ID response into a `DiscInfo`. Track lengths are the differences between
/// consecutive offsets; the last track runs up to the lead-out.
pub fn disc_from_musicbrainz_toc(v: &serde_json::Value, disc_id: &str) -> Result<DiscInfo> {
    let offsets: Vec<u32> = v["offsets"]
        .as_array()
        .ok_or_else(|| anyhow!("musicbrainz response has no `offsets` list"))?
        .iter()
        .map(|o| {
            o.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| anyhow!("musicbrainz `offsets` holds a non-numeric entry"))
        })
        .collect::<Result<_>>()?;
    let lead_out = v["sectors"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| anyhow!("musicbrainz response has no numeric `sectors`"))?;
    if offsets.is_empty() || offsets.len() > 99 {
        bail!("musicbrainz returned {} track offsets", offsets.len());
    }
    if offsets[0] < LBA_OFFSET {
        bail!("first track offset {} is inside the lead-in", offsets[0]);
    }
    let strictly_increasing = offsets.windows(2).all(|w| w[0] < w[1]);
    if !strictly_increasing || *offsets.last().unwrap() >= lead_out {
        bail!("musicbrainz offsets are not increasing up to the lead-out");
    }

    let tracks: Vec<TrackInfo> = offsets
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = offsets.get(i + 1).copied().unwrap_or(lead_out);
            TrackInfo {
                number: (i + 1) as u8,
                start_lba: start - LBA_OFFSET,
                sectors: end - start,
                is_data: false,
            }
        })
        .collect();
    let lead_out_lba = lead_out - LBA_OFFSET;
    let starts: Vec<u32> = tracks.iter().map(|t| t.start_lba).collect();
    Ok(DiscInfo {
        cddb_id: cddb_disc_id(&starts, lead_out_lba),
        tracks,
        lead_out_lba,
        disc_id: disc_id.into(),
    })
}

pub fn disc_info() -> DiscInfo {
    if let Some(real) = REAL_DISC.get() {
        return real.disc.clone();
    }
    let mut tracks = Vec::with_capacity(TRACKS.len());
    let mut lba = 0u32;
    for (i, (_, secs)) in TRACKS.iter().enumerate() {
        let sectors = secs * SECTORS_PER_SECOND;
        tracks.push(TrackInfo {
            number: (i + 1) as u8,
            start_lba: lba,
            sectors,
            is_data: false,
        });
        lba += sectors;
    }
    DiscInfo {
        tracks,
        lead_out_lba: lba,
        disc_id: DEMO_DISC_ID.into(),
        cddb_id: 0,
    }
}

pub fn metadata() -> DiscMeta {
    if let Some(real) = REAL_DISC.get() {
        return real.meta.clone();
    }
    DiscMeta {
        artist: "Neon Ghost Choir".into(),
        album: "Polychrome Nights".into(),
        year: Some("1986".into()),
        tracks: TRACKS
            .iter()
            .map(|(title, _)| TrackMeta {
                title: (*title).into(),
                artist: None,
            })
            .collect(),
        source: "demo".into(),
        ..Default::default()
    }
}

/// Demo track whose lyrics come as plain text only (no timing).
const PLAIN_LYRICS_TRACK: usize = 4;
/// Demo track that is instrumental.
const INSTRUMENTAL_TRACK: usize = 8;
/// Beats between two lyric lines (one bar).
const BEATS_PER_LINE: u64 = 4;
/// Beats of intro before the first line.
const INTRO_BEATS: u64 = 8;
/// Lines per verse; a verse is followed by one empty (instrumental) slot.
const LINES_PER_VERSE: u64 = 4;
/// Generate lines up to this track time; longer real tracks just end early.
const LYRICS_SPAN_MS: u64 = 10 * 60 * 1000;

/// Fictional demo lines (no real songs).
const LYRIC_LINES: &[&str] = &[
    "Neon rain on an empty motorway",
    "I count the signals fading in the glass",
    "Chrome and violet where the daylight used to be",
    "Static hearts keep humming through the night",
    "We were only passing through the afterglow",
    "Rewind the sunset one more time for me",
    "Phosphor eyes and a pocketful of stars",
    "Every heartbeat lands exactly on the grid",
    "Hold the tape and let the hiss go on",
    "The arcade lights are calling us back home",
    "Vector hills beneath a pixel moon",
    "Slow the engine down, we have all the time",
    "A lullaby of static in the dark",
    "Keep your hands on the wheel, the road is long, and the city keeps singing our names",
    "Ultraviolet drive, take me somewhere new",
    "Echoes of a melody I almost knew",
];

/// Lyrics of demo track `track` (0-based index, the same one the synth is
/// seeded with), so every pane state can be shown offline. Timed lines land on
/// the track's beats (`params(track).bpm`), so the highlight steps with the
/// kick. Track 4 gives plain text only and track 8 is instrumental; other
/// indexes, including out-of-range ones, give timed text.
pub fn lyrics(track: usize) -> LyricsState {
    if track == INSTRUMENTAL_TRACK {
        return LyricsState::Instrumental;
    }
    let bpm = params(track as u64).bpm;
    let beat_ms = 60_000.0 / bpm;
    let seed = splitmix64(track as u64 ^ 0x6c79_7269_6373);
    let timed = track != PLAIN_LYRICS_TRACK;

    let mut lines = Vec::new();
    let mut slot: u64 = 0;
    let mut n: u64 = 0;
    loop {
        let beat = INTRO_BEATS + slot * BEATS_PER_LINE;
        let at = (beat as f64 * beat_ms).round() as u64;
        if at >= LYRICS_SPAN_MS {
            break;
        }
        let in_verse = slot % (LINES_PER_VERSE + 1);
        let text = if in_verse == LINES_PER_VERSE {
            String::new() // instrumental break between verses
        } else {
            let pick = splitmix64(seed.wrapping_add(n)) as usize % LYRIC_LINES.len();
            n += 1;
            LYRIC_LINES[pick].to_string()
        };
        lines.push(LyricLine {
            at_ms: timed.then_some(at as u32),
            text,
        });
        slot += 1;
    }
    LyricsState::Ready(Lyrics {
        lines,
        synced: timed,
        offset_ms: 0,
        source: "demo".into(),
    })
}

/// Side of the demo cover in pixels.
pub const COVER_SIZE: u32 = 512;

/// The demo disc's cover, drawn in code (gradient sky, striped sun, grid),
/// so every renderer has a picture without network.
pub fn cover() -> image::RgbImage {
    let size = COVER_SIZE as f32;
    let horizon = 0.62_f32;
    let mut img = image::RgbImage::new(COVER_SIZE, COVER_SIZE);
    for (px, py, pixel) in img.enumerate_pixels_mut() {
        let x = (px as f32 + 0.5) / size;
        let y = (py as f32 + 0.5) / size;
        let rgb = if y < horizon {
            cover_sky(x, y, horizon)
        } else {
            cover_ground(x, y, horizon)
        };
        *pixel = image::Rgb(rgb);
    }
    img
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn to_u8(c: [f32; 3]) -> [u8; 3] {
    [
        c[0].round().clamp(0.0, 255.0) as u8,
        c[1].round().clamp(0.0, 255.0) as u8,
        c[2].round().clamp(0.0, 255.0) as u8,
    ]
}

/// Sky gradient (deep violet to magenta) with a striped sun over it.
fn cover_sky(x: f32, y: f32, horizon: f32) -> [u8; 3] {
    let t = y / horizon;
    let mut c = lerp3([18.0, 8.0, 56.0], [255.0, 64.0, 140.0], t * t);
    let (cx, cy, r) = (0.5_f32, 0.40_f32, 0.26_f32);
    let (dx, dy) = (x - cx, y - cy);
    if dx * dx + dy * dy <= r * r {
        // Stripes widen toward the bottom of the sun; the top half stays solid.
        let k = (y - (cy - r)) / (2.0 * r); // 0 at the top of the sun, 1 at the bottom
        let solid = k < 0.45;
        let period = 0.045_f32;
        let phase = ((y - cy) / period).rem_euclid(1.0);
        let gap = ((k - 0.45) / 0.55).clamp(0.0, 1.0) * 0.6;
        if solid || phase >= gap {
            c = lerp3([255.0, 226.0, 80.0], [255.0, 96.0, 120.0], k);
        }
    }
    to_u8(c)
}

/// Dark floor with a perspective grid receding to the horizon.
fn cover_ground(x: f32, y: f32, horizon: f32) -> [u8; 3] {
    let depth = (y - horizon) / (1.0 - horizon); // 0 at the horizon, 1 at the bottom
    let base = lerp3([60.0, 16.0, 110.0], [10.0, 4.0, 32.0], depth);
    // Horizontal lines bunch up near the horizon (perspective).
    let z = 1.0 / (depth + 0.08);
    let row = (z * 1.5).rem_euclid(1.0);
    // Vertical lines fan out from a vanishing point at the horizon centre.
    let col = ((x - 0.5) * z * 2.0).rem_euclid(1.0);
    let line_w = 0.07 + 0.05 * (1.0 - depth);
    let on_line = row < line_w || col < line_w * 0.6;
    if on_line {
        to_u8(lerp3(base, [0.0, 230.0, 255.0], 0.9 - 0.4 * depth))
    } else {
        to_u8(base)
    }
}

/// Fake data discs so the rip panel is demoable too (cycle with `D`).
const DEMO_DATA: &[(DataKind, &str, u64)] = &[
    (DataKind::DataCd, "STARFALL_ARCADE", 681_574_400),
    (DataKind::DvdVideo, "POLYCHROME_THE_MOVIE", 7_346_913_280),
    (DataKind::Dvd, "STARFALL_ARCADE_2_DISC1", 4_182_441_984),
];

/// Demo drive backend; eject "opens the tray" so the empty states can be seen too.
pub struct DemoBackend {
    tray_open: bool,
    /// 0 = the audio disc, 1.. = DEMO_DATA discs.
    kind: usize,
    disc: DiscInfo,
}

impl DemoBackend {
    pub fn new() -> Self {
        Self {
            tray_open: false,
            kind: 0,
            disc: disc_info(),
        }
    }
}

impl DiscBackend for DemoBackend {
    fn poll(&mut self) -> DriveState {
        if self.tray_open {
            return DriveState::TrayOpen;
        }
        match self.kind {
            0 => DriveState::Disc(self.disc.clone()),
            k => {
                let (kind, label, size_bytes) = DEMO_DATA[k - 1];
                DriveState::Data(DataDisc {
                    kind,
                    label: label.into(),
                    size_bytes,
                })
            }
        }
    }

    fn eject(&mut self) -> anyhow::Result<()> {
        self.tray_open = true;
        Ok(())
    }

    fn close_tray(&mut self) -> anyhow::Result<()> {
        self.tray_open = false;
        Ok(())
    }

    fn demo_cycle(&mut self) {
        self.kind = (self.kind + 1) % (DEMO_DATA.len() + 1);
        self.tray_open = false;
    }
}

// ---------------------------------------------------------------------------
// Synth. sample(track, frame) is a pure function of its arguments so seeking
// is just "evaluate from a different frame".
// ---------------------------------------------------------------------------

struct Params {
    base: f64,
    bpm: f64,
    brightness: f64,
    pad_detune: f64,
}

pub(crate) fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

fn params(track: u64) -> Params {
    // Minor-ish roots so consecutive tracks feel related but distinct.
    const ROOTS: [f64; 10] = [
        110.00, 98.00, 123.47, 130.81, 146.83, 87.31, 164.81, 116.54, 103.83, 174.61,
    ];
    let h = splitmix64(track.wrapping_add(7));
    Params {
        base: ROOTS[(track % 10) as usize],
        bpm: 96.0 + (h % 48) as f64,
        brightness: 0.55 + (splitmix64(h) % 1000) as f64 / 2200.0,
        pad_detune: 1.0015 + (h % 7) as f64 * 0.0004,
    }
}

fn noise(n: u64) -> f64 {
    (splitmix64(n) >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
}

fn semis(base: f64, s: f64) -> f64 {
    base * (s / 12.0).exp2()
}

fn soft(x: f64) -> f32 {
    (x.tanh() * 0.85) as f32
}

/// One stereo frame of demo track `track` at absolute frame `frame` (44.1 kHz).
pub fn sample(track: u64, frame: u64) -> (f32, f32) {
    let p = params(track);
    let t = frame as f64 / 44100.0;
    let beat = t * p.bpm / 60.0;
    let bp = beat.fract();

    // Kick: falling-pitch sine burst on every beat.
    let kick = (TAU * (58.0 * bp - 36.0 * bp * bp)).sin() * (-bp * 7.0).exp() * 0.85;

    // Bassline: pattern over a 4-beat bar.
    let bar_step = (beat as u64) % 4;
    let bass_off = [0.0, 0.0, 7.0, 5.0][bar_step as usize];
    let bass_f = semis(p.base / 2.0, bass_off);
    let bass = (TAU * bass_f * t).sin() * 0.30 * (1.0 - 0.35 * bp);

    // Arpeggio: 16th notes cycling a minor add9 shape, detuned across channels.
    let step16 = (beat * 4.0) as u64;
    let arp_off = [0.0, 3.0, 7.0, 12.0, 14.0, 7.0][(step16 % 6) as usize];
    let arp_f = semis(p.base * 2.0, arp_off);
    let aenv = (-(beat * 4.0).fract() * 5.0).exp() * 0.22;
    let arp_l = (TAU * arp_f * t).sin() * aenv;
    let arp_r = (TAU * arp_f * 1.004 * t).sin() * aenv;

    // Pad: slow-swept chord partials — this is what makes the spectrum pretty.
    let sweep = 0.5 + 0.5 * (TAU * t / 13.0).sin();
    let pad = ((TAU * p.base * t).sin()
        + (TAU * semis(p.base, 3.0) * t).sin() * 0.8
        + (TAU * semis(p.base, 7.0) * p.pad_detune * t).sin() * 0.7
        + (TAU * p.base * 2.0 * t).sin() * 0.6 * sweep
        + (TAU * semis(p.base * 2.0, 3.0) * t).sin() * 0.4 * sweep)
        * 0.10;

    // Hats: offbeat 8ths of enveloped noise.
    let eighth = beat * 2.0;
    let henv = (-eighth.fract() * 22.0).exp() * if (eighth as u64) % 2 == 1 { 1.0 } else { 0.28 };
    let hat = noise(frame) * 0.11 * henv * p.brightness;

    let l = soft(kick + bass + pad + arp_l + hat);
    let r = soft(kick + bass + pad * 1.03 + arp_r + hat * 0.8);
    (l, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(track: usize) -> Lyrics {
        match lyrics(track) {
            LyricsState::Ready(l) => l,
            other => panic!("track {track}: expected Ready, got {other:?}"),
        }
    }

    #[test]
    fn demo_lyrics_land_on_beats() {
        for track in [0usize, 1, 2, 3, 5, 6, 7, 9, 10, 25] {
            let l = ready(track);
            assert!(l.synced && l.source == "demo" && l.offset_ms == 0);
            let beat_ms = 60_000.0 / params(track as u64).bpm;
            let mut prev = None;
            for line in &l.lines {
                let at = line.at_ms.expect("timed") as f64;
                let beats = at / beat_ms;
                assert!(
                    (beats - beats.round()).abs() < 0.01,
                    "track {track}: {at} ms is {beats} beats"
                );
                if let Some(p) = prev {
                    assert!(at > p, "strictly increasing");
                }
                prev = Some(at);
            }
            // Covers every demo track and has instrumental breaks.
            assert!(l.lines.last().unwrap().at_ms.unwrap() > 372_000);
            assert!(l.lines.iter().any(|x| x.text.is_empty()));
            assert!(l.lines.iter().any(|x| !x.text.is_empty()));
        }
    }

    #[test]
    fn demo_lyrics_plain_and_instrumental_tracks() {
        let l = ready(PLAIN_LYRICS_TRACK);
        assert!(!l.synced);
        assert!(l.lines.iter().all(|x| x.at_ms.is_none()));
        assert!(l.lines.iter().any(|x| !x.text.is_empty()));
        assert_eq!(lyrics(INSTRUMENTAL_TRACK), LyricsState::Instrumental);
    }

    #[test]
    fn demo_lyrics_are_deterministic_and_differ_per_track() {
        assert_eq!(lyrics(2), lyrics(2));
        assert_ne!(lyrics(2), lyrics(3));
    }

    #[test]
    fn demo_lyrics_first_line_follows_an_intro() {
        let l = ready(0);
        assert!(l.lines[0].at_ms.unwrap() > 0);
        assert!(!l.lines[0].text.is_empty());
    }

    /// The highlight steps on the beat: `current_line` moves to line `i`
    /// exactly at its beat and stays there until the next one.
    #[test]
    fn demo_lyrics_highlight_steps_with_current_line() {
        let l = ready(2);
        assert_eq!(l.current_line(0), None);
        let first = i64::from(l.lines[0].at_ms.unwrap());
        assert_eq!(l.current_line(first - 1), None);
        for i in 0..l.lines.len() - 1 {
            let at = i64::from(l.lines[i].at_ms.unwrap());
            let next = i64::from(l.lines[i + 1].at_ms.unwrap());
            assert_eq!(l.current_line(at), Some(i));
            assert_eq!(l.current_line(next - 1), Some(i));
        }
        assert_eq!(l.current_line(i64::MAX / 2), Some(l.lines.len() - 1));
    }

    #[test]
    fn cover_has_the_declared_size() {
        let img = cover();
        assert_eq!((img.width(), img.height()), (COVER_SIZE, COVER_SIZE));
    }

    #[test]
    fn cover_is_varied_and_deterministic() {
        let a = cover();
        let mut colours = std::collections::HashSet::new();
        for p in a.pixels() {
            colours.insert(p.0);
        }
        assert!(
            colours.len() > 64,
            "only {} distinct colours",
            colours.len()
        );
        // Sky, sun and floor all differ.
        assert_ne!(a.get_pixel(10, 10), a.get_pixel(256, 205));
        assert_ne!(a.get_pixel(256, 205), a.get_pixel(256, 500));
        assert_eq!(a, cover());
    }

    #[test]
    fn demo_disc_is_contiguous() {
        let d = disc_info();
        assert_eq!(d.tracks.len(), 10);
        for w in d.tracks.windows(2) {
            assert_eq!(w[0].start_lba + w[0].sectors, w[1].start_lba);
        }
        let last = d.tracks.last().unwrap();
        assert_eq!(last.start_lba + last.sectors, d.lead_out_lba);
        assert_eq!(d.tracks.len(), metadata().tracks.len());
    }

    /// Shape of the top-level TOC fields of a MusicBrainz disc ID response
    /// (releases omitted): 3 tracks, 150-sector lead-in included in the offsets.
    const TOC_FIXTURE: &str = r#"{
        "id": "FIXTURE-DISC-ID-0000000000-",
        "offset-count": 3,
        "offsets": [150, 18150, 47400],
        "sectors": 75000,
        "releases": []
    }"#;

    #[test]
    fn toc_offsets_become_track_lengths() {
        let v: serde_json::Value = serde_json::from_str(TOC_FIXTURE).unwrap();
        let d = disc_from_musicbrainz_toc(&v, "FIXTURE-DISC-ID-0000000000-").unwrap();
        assert_eq!(d.disc_id, "FIXTURE-DISC-ID-0000000000-");
        assert_eq!(d.lead_out_lba, 74_850);
        let got: Vec<(u8, u32, u32)> = d
            .tracks
            .iter()
            .map(|t| (t.number, t.start_lba, t.sectors))
            .collect();
        assert_eq!(
            got,
            vec![(1, 0, 18_000), (2, 18_000, 29_250), (3, 47_250, 27_600)]
        );
        assert!(d.tracks.iter().all(|t| !t.is_data));
        // Contiguous, ending exactly at the lead-out.
        let last = d.tracks.last().unwrap();
        assert_eq!(last.start_lba + last.sectors, d.lead_out_lba);
        // The disc length matches the MusicBrainz sectors minus the lead-in.
        assert_eq!(d.total_secs(), 74_850 / 75);
        assert_eq!(d.tracks[0].duration_secs(), 240);
        assert_ne!(d.cddb_id, 0);
    }

    #[test]
    fn toc_rejects_bad_responses() {
        let bad = [
            r#"{"sectors": 1000}"#,
            r#"{"offsets": [150]}"#,
            r#"{"offsets": [], "sectors": 1000}"#,
            r#"{"offsets": [10, 500], "sectors": 1000}"#,
            r#"{"offsets": [150, 150], "sectors": 1000}"#,
            r#"{"offsets": [150, 900], "sectors": 900}"#,
            r#"{"offsets": [150, "x"], "sectors": 900}"#,
        ];
        for b in bad {
            let v: serde_json::Value = serde_json::from_str(b).unwrap();
            assert!(disc_from_musicbrainz_toc(&v, "id").is_err(), "{b}");
        }
    }

    #[test]
    fn placeholder_meta_matches_track_count() {
        let v: serde_json::Value = serde_json::from_str(TOC_FIXTURE).unwrap();
        let d = disc_from_musicbrainz_toc(&v, "id").unwrap();
        let m = placeholder_meta(&d);
        assert_eq!(m.tracks.len(), 3);
        assert_eq!(m.tracks[1].title, "Track 2");
    }

    #[test]
    fn fetch_rejects_unsafe_disc_ids_without_network() {
        for id in ["", "a/b", "x?y=1", "a b", "../x"] {
            assert!(fetch_real_disc(id).is_err(), "{id}");
        }
    }

    #[test]
    fn synth_is_deterministic_and_bounded() {
        for &f in &[0u64, 1, 44100, 999_999] {
            let a = sample(3, f);
            let b = sample(3, f);
            assert_eq!(a, b);
            assert!(a.0.abs() <= 1.0 && a.1.abs() <= 1.0);
        }
    }
}
