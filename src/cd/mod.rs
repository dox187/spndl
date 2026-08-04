//! CD-level types and the backend trait implemented by the real drive and demo disc.

pub mod discid;
pub mod drive;
pub mod iso;

use anyhow::Result;

/// CD audio sectors per second.
pub const SECTORS_PER_SECOND: u32 = 75;
/// Stereo sample frames per CD sector (44100 / 75).
pub const FRAMES_PER_SECTOR: u64 = 588;
/// Standard 2-second lead-in offset added to LBA values in TOC math.
pub const LBA_OFFSET: u32 = 150;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackInfo {
    /// CD track number (1-based, as on the disc).
    pub number: u8,
    /// Absolute start LBA (kernel convention: track 1 usually starts at 0).
    pub start_lba: u32,
    /// Length in sectors.
    pub sectors: u32,
    pub is_data: bool,
}

impl TrackInfo {
    pub fn duration_secs(&self) -> u64 {
        self.sectors as u64 / SECTORS_PER_SECOND as u64
    }

    pub fn total_frames(&self) -> u64 {
        self.sectors as u64 * FRAMES_PER_SECTOR
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscInfo {
    pub tracks: Vec<TrackInfo>,
    pub lead_out_lba: u32,
    /// MusicBrainz disc ID (also the metadata cache key).
    pub disc_id: String,
    /// Classic CDDB/freedb 32-bit disc id, for the gnudb fallback.
    pub cddb_id: u32,
}

impl DiscInfo {
    pub fn audio_indices(&self) -> Vec<usize> {
        self.tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| !t.is_data)
            .map(|(i, _)| i)
            .collect()
    }

    pub fn total_secs(&self) -> u64 {
        self.tracks
            .iter()
            .filter(|t| !t.is_data)
            .map(|t| t.duration_secs())
            .sum()
    }

    /// Seconds of disc audio before track `idx` (for the disc-elapsed readout).
    pub fn secs_before(&self, idx: usize) -> u64 {
        self.tracks
            .iter()
            .take(idx)
            .filter(|t| !t.is_data)
            .map(|t| t.duration_secs())
            .sum()
    }
}

/// What kind of non-audio disc is loaded (rippable, not playable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataKind {
    /// Single-session data CD: PC game, software, photo CD…
    DataCd,
    /// Data DVD: DVD-ROM game, backup disc…
    Dvd,
    /// A movie: DVD with a VIDEO_TS directory.
    DvdVideo,
}

impl DataKind {
    pub fn label(self) -> &'static str {
        match self {
            DataKind::DataCd => "DATA CD",
            DataKind::Dvd => "DVD-ROM",
            DataKind::DvdVideo => "DVD-VIDEO",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataDisc {
    pub kind: DataKind,
    /// ISO 9660 volume label, or "UNTITLED".
    pub label: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug)]
pub enum DriveState {
    NoDrive,
    TrayOpen,
    NoDisc,
    /// Drive is busy spinning up / reading the TOC.
    NotReady,
    /// Device exists but can't be used (e.g. permissions).
    Error(String),
    Disc(DiscInfo),
    /// A data disc (game / software / movie) — rip it with `R`.
    Data(DataDisc),
}

impl DriveState {
    pub fn disc(&self) -> Option<&DiscInfo> {
        match self {
            DriveState::Disc(d) => Some(d),
            _ => None,
        }
    }
}

/// One trait so the app doesn't care whether a real drive or the demo disc is active.
pub trait DiscBackend: Send {
    fn poll(&mut self) -> DriveState;
    fn eject(&mut self) -> Result<()>;
    fn close_tray(&mut self) -> Result<()>;
    /// Demo backend only: swap in the next fake disc type (audio → game CD → …).
    fn demo_cycle(&mut self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disc() -> DiscInfo {
        DiscInfo {
            tracks: vec![
                TrackInfo {
                    number: 1,
                    start_lba: 0,
                    sectors: 75 * 60,
                    is_data: false,
                },
                TrackInfo {
                    number: 2,
                    start_lba: 75 * 60,
                    sectors: 75 * 90,
                    is_data: false,
                },
                TrackInfo {
                    number: 3,
                    start_lba: 75 * 150,
                    sectors: 75 * 30,
                    is_data: true,
                },
            ],
            lead_out_lba: 75 * 180,
            disc_id: "x".into(),
            cddb_id: 0,
        }
    }

    #[test]
    fn duration_math() {
        let d = disc();
        assert_eq!(d.tracks[0].duration_secs(), 60);
        assert_eq!(d.tracks[1].duration_secs(), 90);
        assert_eq!(d.total_secs(), 150); // data track excluded
        assert_eq!(d.secs_before(1), 60);
        assert_eq!(d.audio_indices(), vec![0, 1]);
        assert_eq!(d.tracks[0].total_frames(), 75 * 60 * 588);
    }
}
