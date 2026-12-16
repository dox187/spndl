//! Real CD drive backend: Linux cdrom ioctls on /dev/sr* via the nix crate.
//!
//! Ioctl numbers and structs are from <linux/cdrom.h>. These cover the TOC,
//! drive status, tray control and raw audio reads for playback
//! (`read_audio_sectors`, used by player::source::DirectSource).

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use anyhow::{Context, Result};
use nix::libc;
use nix::{ioctl_none_bad, ioctl_readwrite_bad, ioctl_write_int_bad};

use super::{discid, iso, DataDisc, DataKind, DiscBackend, DiscInfo, DriveState, TrackInfo};

const CDS_NO_DISC: i32 = 1;
const CDS_TRAY_OPEN: i32 = 2;
const CDS_DRIVE_NOT_READY: i32 = 3;
const CDS_DISC_OK: i32 = 4;
/// CDROM_DISC_STATUS results we care about; 101..=104 are the data flavors.
const CDS_AUDIO: i32 = 100;
const CDS_MIXED: i32 = 105;
/// Anything bigger than a CD can hold must be a DVD.
const DVD_THRESHOLD: u64 = 1_000_000_000;
/// CDSL_CURRENT: operate on the currently loaded slot.
const CDSL_CURRENT: libc::c_int = libc::c_int::MAX;
const CDROM_LEADOUT: u8 = 0xAA;
const CDROM_LBA: u8 = 0x01;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CdromTocHdr {
    trk0: u8,
    trk1: u8,
}

/// struct cdrom_tocentry with the addr union collapsed to the LBA arm
/// (same size/alignment: the union is {msf: 3 x u8, lba: i32}).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CdromTocEntry {
    track: u8,
    /// C bitfield `adr:4, ctrl:4` — adr is the low nibble on little-endian.
    adr_ctrl: u8,
    format: u8,
    lba: i32,
    datamode: u8,
}

/// struct cdrom_read_audio with the addr union collapsed to the LBA arm.
#[repr(C)]
struct CdromReadAudio {
    lba: i32,
    addr_format: u8,
    nframes: i32,
    buf: *mut u8,
}

/// Raw CD-DA bytes per sector (588 stereo frames × 4 bytes).
pub const RAW_SECTOR_BYTES: usize = 2352;
/// The kernel rejects CDROMREADAUDIO requests above CD_FRAMES (75) sectors.
pub const MAX_AUDIO_SECTORS: u32 = 75;

ioctl_readwrite_bad!(cdrom_read_tochdr, 0x5305, CdromTocHdr);
nix::ioctl_write_ptr_bad!(cdrom_read_audio, 0x530e, CdromReadAudio);
ioctl_readwrite_bad!(cdrom_read_tocentry, 0x5306, CdromTocEntry);
ioctl_none_bad!(cdrom_eject, 0x5309);
ioctl_none_bad!(cdrom_closetray, 0x5319);
ioctl_write_int_bad!(cdrom_drive_status, 0x5326);
ioctl_write_int_bad!(cdrom_disc_status, 0x5327);
// BLKGETSIZE64 = _IOR(0x12, 114, size_t): device size in bytes.
nix::ioctl_read_bad!(blk_getsize64, 0x80081272, u64);

pub struct CdDrive {
    device: String,
    /// The classified Disc/Data state, kept until the disc goes away.
    cached: Option<DriveState>,
}

impl CdDrive {
    pub fn new(device: String) -> Self {
        Self {
            device,
            cached: None,
        }
    }

    fn open(&self) -> std::io::Result<File> {
        // O_NONBLOCK lets us open the device with no disc loaded.
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.device)
    }

    /// Label and size a non-audio disc; decide CD vs DVD vs DVD-Video.
    fn classify_data(&self, fd: libc::c_int) -> DataDisc {
        let mut size = 0u64;
        unsafe { blk_getsize64(fd, &mut size) }.ok();
        let mut kind = if size > DVD_THRESHOLD {
            DataKind::Dvd
        } else {
            DataKind::DataCd
        };
        let mut label = String::new();
        // A fresh blocking fd for actual sector reads.
        if let Ok(mut f) = File::open(&self.device) {
            if let Some(pvd) = iso::read_pvd(&mut f) {
                label = pvd.volume_id.clone();
                if kind == DataKind::Dvd && iso::has_video_ts(&mut f, &pvd) {
                    kind = DataKind::DvdVideo;
                }
            }
        }
        if label.is_empty() {
            label = "UNTITLED".into();
        }
        DataDisc {
            kind,
            label,
            size_bytes: size,
        }
    }
}

impl DiscBackend for CdDrive {
    fn poll(&mut self) -> DriveState {
        let file = match self.open() {
            Ok(f) => f,
            Err(e) => {
                self.cached = None;
                return match e.kind() {
                    std::io::ErrorKind::NotFound => DriveState::NoDrive,
                    std::io::ErrorKind::PermissionDenied => DriveState::Error(format!(
                        "no permission to read {} (add yourself to the 'optical' group?)",
                        self.device
                    )),
                    _ => match e.raw_os_error() {
                        Some(libc::ENOMEDIUM) => DriveState::NoDisc,
                        _ => DriveState::NoDrive,
                    },
                };
            }
        };
        let fd = file.as_raw_fd();
        let status = unsafe { cdrom_drive_status(fd, CDSL_CURRENT) }.unwrap_or(-1);
        match status {
            CDS_DISC_OK => {
                if let Some(st) = &self.cached {
                    return st.clone();
                }
                let disc_kind = unsafe { cdrom_disc_status(fd, CDSL_CURRENT) }.unwrap_or(-1);
                let st = match disc_kind {
                    CDS_AUDIO | CDS_MIXED => match read_toc(fd) {
                        Ok(d) => DriveState::Disc(d),
                        // Disc present but TOC unreadable yet: still spinning up.
                        Err(_) => return DriveState::NotReady,
                    },
                    _ => DriveState::Data(self.classify_data(fd)),
                };
                self.cached = Some(st.clone());
                st
            }
            CDS_TRAY_OPEN => {
                self.cached = None;
                DriveState::TrayOpen
            }
            CDS_DRIVE_NOT_READY => DriveState::NotReady,
            CDS_NO_DISC => {
                self.cached = None;
                DriveState::NoDisc
            }
            // CDS_NO_INFO or ioctl failure: report as no disc rather than crash.
            _ => {
                self.cached = None;
                DriveState::NoDisc
            }
        }
    }

    fn eject(&mut self) -> Result<()> {
        let file = self
            .open()
            .with_context(|| format!("open {}", self.device))?;
        self.cached = None;
        unsafe { cdrom_eject(file.as_raw_fd()) }.context("CDROMEJECT ioctl")?;
        Ok(())
    }

    fn close_tray(&mut self) -> Result<()> {
        let file = self
            .open()
            .with_context(|| format!("open {}", self.device))?;
        unsafe { cdrom_closetray(file.as_raw_fd()) }.context("CDROMCLOSETRAY ioctl")?;
        Ok(())
    }
}

fn read_entry(fd: libc::c_int, track: u8) -> Result<CdromTocEntry> {
    let mut e = CdromTocEntry {
        track,
        format: CDROM_LBA,
        ..Default::default()
    };
    unsafe { cdrom_read_tocentry(fd, &mut e) }
        .with_context(|| format!("CDROMREADTOCENTRY track {track}"))?;
    Ok(e)
}

/// Open a drive for raw audio reads (O_NONBLOCK, like the status polling).
pub fn open_for_audio(device: &str) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(device)
}

/// Read whole audio sectors starting at `lba` into `buf`, whose length must be
/// a multiple of RAW_SECTOR_BYTES and at most MAX_AUDIO_SECTORS sectors.
/// Output is 16-bit little-endian interleaved stereo, exactly as on the disc.
pub fn read_audio_sectors(file: &File, lba: u32, buf: &mut [u8]) -> nix::Result<()> {
    let nframes = buf.len() / RAW_SECTOR_BYTES;
    assert!(
        buf.len().is_multiple_of(RAW_SECTOR_BYTES)
            && (1..=MAX_AUDIO_SECTORS as usize).contains(&nframes),
        "bad CDROMREADAUDIO buffer length {}",
        buf.len()
    );
    let req = CdromReadAudio {
        lba: lba as i32,
        addr_format: CDROM_LBA,
        nframes: nframes as i32,
        buf: buf.as_mut_ptr(),
    };
    // SAFETY: req.buf points at nframes * 2352 writable bytes that outlive the
    // call; the kernel copies at most that much into it.
    unsafe { cdrom_read_audio(file.as_raw_fd(), &req) }.map(|_| ())
}

/// Sectors between the last audio track and the data session on a CD-Extra.
const SESSION_GAP_SECTORS: u32 = 11400;

/// ctrl is the high nibble of adr_ctrl; bit 0x04 marks a data track.
fn is_data_entry(e: &CdromTocEntry) -> bool {
    (e.adr_ctrl >> 4) & 0x04 != 0
}

fn read_toc(fd: libc::c_int) -> Result<DiscInfo> {
    let mut hdr = CdromTocHdr::default();
    unsafe { cdrom_read_tochdr(fd, &mut hdr) }.context("CDROMREADTOCHDR")?;

    let mut entries = Vec::new();
    for t in hdr.trk0..=hdr.trk1 {
        entries.push(read_entry(fd, t)?);
    }
    let lead_out = read_entry(fd, CDROM_LEADOUT)?;
    let lead_out_lba = lead_out.lba.max(0) as u32;

    let mut tracks = Vec::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        let start = e.lba.max(0) as u32;
        let end = entries
            .get(i + 1)
            .map(|n| n.lba.max(0) as u32)
            .unwrap_or(lead_out_lba);
        let is_data = is_data_entry(e);
        let mut sectors = end.saturating_sub(start);
        // Enhanced CD (CD-Extra): the data track sits in a second session, and
        // the TOC gap before it (lead-out 6750 + lead-in 4500 + pregap 150) is
        // unreadable, not audio. cdparanoia applies the same correction.
        let next_is_data = entries.get(i + 1).is_some_and(is_data_entry);
        if !is_data && next_is_data && sectors > SESSION_GAP_SECTORS {
            sectors -= SESSION_GAP_SECTORS;
        }
        tracks.push(TrackInfo {
            number: e.track,
            start_lba: start,
            sectors,
            is_data,
        });
    }

    let lbas: Vec<u32> = tracks.iter().map(|t| t.start_lba).collect();
    let disc_id = discid::musicbrainz_disc_id(hdr.trk0, hdr.trk1, lead_out_lba, &lbas);
    let cddb_id = discid::cddb_disc_id(&lbas, lead_out_lba);

    Ok(DiscInfo {
        tracks,
        lead_out_lba,
        disc_id,
        cddb_id,
    })
}
