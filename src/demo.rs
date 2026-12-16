//! Demo mode: a fake disc plus a deterministic synthesizer so the whole app —
//! transport, visualizers, themes — works with no drive attached.

use std::f64::consts::TAU;

use crate::cd::{
    DataDisc, DataKind, DiscBackend, DiscInfo, DriveState, TrackInfo, SECTORS_PER_SECOND,
};
use crate::meta::{DiscMeta, TrackMeta};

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

pub fn disc_info() -> DiscInfo {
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
