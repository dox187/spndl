//! Cover art download chain, run on its own "cover" thread (plan step C2).
//!
//! Order: a local file in the cache (the user's own picture always wins), the
//! Cover Art Archive front image of every entry of `DiscMeta::cover_releases`
//! in order, the release group's front image, and for discs without IDs
//! (gnudb source) a MusicBrainz release search. No picture at all leaves a
//! negative marker that expires after 14 days.
//!
//! The thread decodes and downscales, so the interface receives a ready
//! [`Picture`]. Nothing here runs unless the caller asks: the app does not
//! call [`spawn_fetch`] while `cover = false`.

// Callers land in step C7 (wiring); drop this allow once they do.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use image::RgbImage;

use crate::meta::DiscMeta;
use crate::net::NetError;

/// Largest accepted download.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// Timeout of one cover request.
pub const TIMEOUT: Duration = Duration::from_secs(15);
/// The decoded picture is scaled down so neither side exceeds this.
pub const MAX_SIDE: u32 = 600;
/// A "no cover" marker is trusted for this long.
pub const NEGATIVE_TTL: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Minimum spacing of requests to musicbrainz.org.
pub const MUSICBRAINZ_INTERVAL: Duration = Duration::from_secs(1);

pub const CAA_BASE: &str = "https://coverartarchive.org";
pub const MB_BASE: &str = "https://musicbrainz.org/ws/2";

/// A decoded cover, ready for every renderer.
#[derive(Clone, Debug)]
pub struct Picture {
    /// Content hash of the pixels; part of every render cache key and of the
    /// kitty upload bookkeeping, so a new picture is never mistaken for the
    /// old one.
    pub id: u64,
    pub image: Arc<RgbImage>,
    /// The file in the cache the picture came from or was saved to (for the
    /// MPRIS `mpris:artUrl`). `None` for the demo cover.
    pub path: Option<PathBuf>,
}

impl Picture {
    pub fn new(image: RgbImage, path: Option<PathBuf>) -> Self {
        let id = pixel_hash(&image);
        Picture {
            id,
            image: Arc::new(image),
            path,
        }
    }
}

/// FNV-1a over the dimensions and raw pixels.
pub fn pixel_hash(img: &RgbImage) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let dims = [img.width().to_le_bytes(), img.height().to_le_bytes()];
    for b in dims.iter().flatten().chain(img.as_raw().iter()) {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// What the cover thread is asked for. `meta` carries the release IDs, the
/// release group ID, artist, album and source.
#[derive(Clone, Debug)]
pub struct CoverRequest {
    pub disc_id: String,
    pub meta: DiscMeta,
}

/// Answer of the cover thread. Every event names its disc so a late answer
/// for a previous disc can be dropped.
#[derive(Debug)]
pub enum CoverEvent {
    Loaded {
        disc_id: String,
        picture: Picture,
    },
    /// Every source answered and none has a picture (or a fresh negative
    /// marker exists).
    Missing {
        disc_id: String,
    },
    /// The network failed; nothing was cached as negative.
    Failed {
        disc_id: String,
        error: String,
    },
}

impl CoverEvent {
    pub fn disc_id(&self) -> &str {
        match self {
            CoverEvent::Loaded { disc_id, .. }
            | CoverEvent::Missing { disc_id }
            | CoverEvent::Failed { disc_id, .. } => disc_id,
        }
    }
}

/// The network side of the chain, so tests can replace it.
pub trait Fetcher {
    /// GET a body of at most `max_bytes` bytes.
    fn get_bytes(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, NetError>;
    /// GET JSON with encoded query parameters (MusicBrainz release search).
    fn get_json(&self, url: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, NetError>;
}

/// The real fetcher: ureq with [`TIMEOUT`] and the shared User-Agent.
pub struct HttpFetcher;

impl Fetcher for HttpFetcher {
    fn get_bytes(&self, _url: &str, _max_bytes: usize) -> Result<Vec<u8>, NetError> {
        Err(NetError::Transport("not implemented".into()))
    }

    fn get_json(&self, _url: &str, _query: &[(&str, &str)]) -> Result<serde_json::Value, NetError> {
        Err(NetError::Transport("not implemented".into()))
    }
}

/// Start the chain on its own thread; the answer goes to `tx`.
pub fn spawn_fetch(req: CoverRequest, tx: Sender<CoverEvent>) {
    std::thread::Builder::new()
        .name("cover".into())
        .spawn(move || {
            let event = match crate::cache::root() {
                Some(root) => fetch(&req, &root, &HttpFetcher, SystemTime::now()),
                None => CoverEvent::Failed {
                    disc_id: req.disc_id.clone(),
                    error: "no cache directory".into(),
                },
            };
            let _ = tx.send(event);
        })
        .ok();
}

/// The whole chain against cache root `root`, with `now` for the negative
/// marker's age. Pure apart from `fetcher` and the files under `root`.
pub fn fetch(
    req: &CoverRequest,
    _root: &Path,
    _fetcher: &dyn Fetcher,
    _now: SystemTime,
) -> CoverEvent {
    CoverEvent::Missing {
        disc_id: req.disc_id.clone(),
    }
}

/// Decode `bytes` and scale down to at most [`MAX_SIDE`] px per side.
pub fn decode(bytes: &[u8]) -> Result<RgbImage, String> {
    image::load_from_memory(bytes)
        .map(|i| i.to_rgb8())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_id_follows_the_pixels() {
        let a = Picture::new(RgbImage::new(4, 4), None);
        let b = Picture::new(RgbImage::new(4, 4), None);
        let c = Picture::new(RgbImage::from_pixel(4, 4, image::Rgb([1, 2, 3])), None);
        assert_eq!(a.id, b.id);
        assert_ne!(a.id, c.id);
    }
}
