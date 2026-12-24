//! Cover art download chain, run on its own "cover" thread (plan step C2).
//!
//! Order: a local file in the cache (the user's own picture always wins), the
//! Cover Art Archive front image of every entry of `DiscMeta::cover_releases`
//! in order, the release group's front image, for discs without IDs (freedb
//! data from CTDB) a MusicBrainz release search, and last an iTunes album
//! search. No picture at all leaves a negative marker that expires after 14
//! days.
//!
//! The thread decodes and downscales, so the interface receives a ready
//! [`Picture`]. Nothing here runs unless the caller asks: the app does not
//! call [`spawn_fetch`] while `cover = false`.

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

pub const CAA_BASE: &str = "https://coverartarchive.org";
pub const MB_BASE: &str = "https://musicbrainz.org/ws/2";
/// Apple's public album search; needs no key.
pub const ITUNES_SEARCH: &str = "https://itunes.apple.com/search";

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
    /// GET JSON with encoded query parameters (MusicBrainz and iTunes search).
    fn get_json(&self, url: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, NetError>;
}

/// The real fetcher: [`crate::net`] with [`TIMEOUT`]. Requests to
/// musicbrainz.org are spaced process-wide by [`crate::net`] itself.
pub struct HttpFetcher;

impl Fetcher for HttpFetcher {
    fn get_bytes(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, NetError> {
        crate::net::get_bytes(url, max_bytes, TIMEOUT)
    }

    fn get_json(&self, url: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, NetError> {
        crate::net::get_json_timeout(url, query, TIMEOUT)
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

/// Larger local files than this are ignored (the user's own picture gets more
/// room than a download).
const LOCAL_MAX_BYTES: u64 = 32 * 1024 * 1024;
/// How many search results are tried against the Cover Art Archive.
const SEARCH_LIMIT: usize = 5;

fn covers_dir(root: &Path) -> PathBuf {
    root.join("covers")
}

/// `covers/<sanitized id>.<ext>`.
fn cover_file(root: &Path, disc_id: &str, ext: &str) -> PathBuf {
    covers_dir(root).join(format!("{}.{ext}", crate::cache::sanitize(disc_id)))
}

/// The negative marker file of a disc.
fn marker_path(root: &Path, disc_id: &str) -> PathBuf {
    cover_file(root, disc_id, "none")
}

/// The user's (or an earlier download's) picture, `.jpg` first, then `.png`.
fn local_picture(root: &Path, disc_id: &str) -> Option<Picture> {
    [
        crate::cache::cover_path_in(root, disc_id),
        cover_file(root, disc_id, "png"),
    ]
    .into_iter()
    .find_map(|path| {
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > LOCAL_MAX_BYTES {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        let image = decode(&bytes).ok()?;
        Some(Picture::new(image, Some(path)))
    })
}

fn unix_secs(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Is there a negative marker younger than [`NEGATIVE_TTL`] at `now`? Its age
/// comes from its content (unix seconds), falling back to the file's mtime.
fn marker_is_fresh(root: &Path, disc_id: &str, now: SystemTime) -> bool {
    let path = marker_path(root, disc_id);
    let Ok(meta) = std::fs::metadata(&path) else {
        return false;
    };
    let written = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .or_else(|| meta.modified().ok());
    match written {
        // A marker from the future (clock change) counts as fresh.
        Some(t) => now.duration_since(t).map_or(true, |age| age < NEGATIVE_TTL),
        None => false,
    }
}

fn write_marker(root: &Path, disc_id: &str, now: SystemTime) {
    let dir = covers_dir(root);
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(marker_path(root, disc_id), unix_secs(now).to_string());
    }
}

/// Save a downloaded picture next to where the user would put theirs, through
/// a temporary file so a half-written cover is never read. `None` when the
/// bytes are neither JPEG nor PNG or the write fails.
fn save_download(root: &Path, disc_id: &str, bytes: &[u8]) -> Option<PathBuf> {
    let ext = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Png => "png",
        _ => return None,
    };
    let dir = covers_dir(root);
    std::fs::create_dir_all(&dir).ok()?;
    let path = cover_file(root, disc_id, ext);
    let tmp = path.with_extension(format!("{ext}.part"));
    std::fs::write(&tmp, bytes).ok()?;
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    // An older downloaded cover of the other format must not shadow this one.
    let other = if ext == "jpg" { "png" } else { "jpg" };
    let _ = std::fs::remove_file(cover_file(root, disc_id, other));
    Some(path)
}

/// Outcome of trying one Cover Art Archive URL.
enum Attempt {
    Got(Picture),
    /// The archive has nothing (or nothing usable) there; try the next source.
    Nothing,
    /// Network trouble: stop and report it, cache nothing negative.
    Transient(String),
}

fn try_url(root: &Path, disc_id: &str, fetcher: &dyn Fetcher, url: &str) -> Attempt {
    match fetcher.get_bytes(url, MAX_BYTES) {
        Ok(bytes) => match decode(&bytes) {
            Ok(image) => {
                let path = save_download(root, disc_id, &bytes);
                Attempt::Got(Picture::new(image, path))
            }
            Err(_) => Attempt::Nothing,
        },
        Err(e) => classify(e),
    }
}

/// A missing resource or an unusable body is "nothing here"; transport errors,
/// rate limiting and server errors are transient.
fn classify(e: NetError) -> Attempt {
    match e {
        NetError::Status(c) if c < 500 && c != 429 => Attempt::Nothing,
        NetError::Body(_) => Attempt::Nothing,
        other => Attempt::Transient(other.to_string()),
    }
}

/// Does `meta` give the chain anything to ask for: a MusicBrainz ID, or an
/// artist and an album for the search?
fn is_searchable(meta: &DiscMeta) -> bool {
    meta.release_id.is_some()
        || meta.release_group_id.is_some()
        || !meta.cover_releases.is_empty()
        || (!meta.artist.trim().is_empty() && !meta.album.trim().is_empty())
}

/// Escape a value for a quoted Lucene phrase.
fn lucene_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// Release IDs from a MusicBrainz release search, best score first (ties keep
/// the server's order), at most [`SEARCH_LIMIT`].
fn search_release_ids(v: &serde_json::Value) -> Vec<String> {
    let mut hits: Vec<(i64, String)> = v["releases"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|r| {
                    let id = r["id"].as_str()?.to_string();
                    let score = r["score"]
                        .as_i64()
                        .or_else(|| r["score"].as_str().and_then(|s| s.parse().ok()))
                        .unwrap_or(0);
                    Some((score, id))
                })
                .collect()
        })
        .unwrap_or_default();
    hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    let mut ids: Vec<String> = Vec::new();
    for (_, id) in hits {
        if !ids.contains(&id) {
            ids.push(id);
        }
        if ids.len() == SEARCH_LIMIT {
            break;
        }
    }
    ids
}

/// A name reduced to what counts when comparing: lower-case letters and digits
/// ("Wu Tang Clan" equals "Wu-Tang Clan").
fn plain_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The artwork URL of the album in an iTunes search answer that has the disc's
/// artist, title and number of tracks. The search is loose (tribute albums,
/// deluxe editions, other artists), so nothing less is accepted.
fn itunes_artwork(v: &serde_json::Value, meta: &DiscMeta) -> Option<String> {
    let (artist, album) = (plain_name(&meta.artist), plain_name(&meta.album));
    if artist.is_empty() || album.is_empty() {
        return None;
    }
    let same = |r: &serde_json::Value, key: &str, want: &str| {
        r[key].as_str().is_some_and(|s| plain_name(s) == want)
    };
    let hit = v["results"].as_array()?.iter().find(|r| {
        same(r, "artistName", &artist)
            && same(r, "collectionName", &album)
            && r["trackCount"].as_u64() == Some(meta.tracks.len() as u64)
    })?;
    let url = hit["artworkUrl100"].as_str()?;
    // The size is part of the file name; 600 px is the most we keep.
    url.starts_with("https://")
        .then(|| url.replace("/100x100bb.", &format!("/{MAX_SIDE}x{MAX_SIDE}bb.")))
}

/// The whole chain against cache root `root`, with `now` for the negative
/// marker's age. Pure apart from `fetcher` and the files under `root`.
pub fn fetch(
    req: &CoverRequest,
    root: &Path,
    fetcher: &dyn Fetcher,
    now: SystemTime,
) -> CoverEvent {
    let disc_id = &req.disc_id;
    let missing = || CoverEvent::Missing {
        disc_id: disc_id.clone(),
    };
    let loaded = |picture| CoverEvent::Loaded {
        disc_id: disc_id.clone(),
        picture,
    };

    // 1. The local file always wins, even over a negative marker.
    if let Some(p) = local_picture(root, disc_id) {
        return loaded(p);
    }
    // 6 (checked early). A fresh marker means every source was asked already.
    if marker_is_fresh(root, disc_id, now) {
        return missing();
    }

    let meta = &req.meta;
    // Without IDs and without artist + album there is nothing to ask for
    // (metadata not known yet). Answer Missing but write no marker, so the
    // request made once the metadata arrives still goes out.
    if !is_searchable(meta) {
        return missing();
    }
    let mut urls: Vec<String> = Vec::new();
    // 2. Releases of the disc, in order.
    for id in &meta.cover_releases {
        urls.push(format!("{CAA_BASE}/release/{id}/front-500"));
    }
    // 3. The release group.
    if let Some(rg) = meta.release_group_id.as_deref().filter(|s| !s.is_empty()) {
        urls.push(format!("{CAA_BASE}/release-group/{rg}/front-500"));
    }

    let has_ids = meta.release_id.is_some()
        || meta.release_group_id.is_some()
        || !meta.cover_releases.is_empty();

    for url in &urls {
        match try_url(root, disc_id, fetcher, url) {
            Attempt::Got(p) => return loaded(p),
            Attempt::Nothing => {}
            Attempt::Transient(error) => {
                return CoverEvent::Failed {
                    disc_id: disc_id.clone(),
                    error,
                }
            }
        }
    }

    // 4. A disc without IDs (freedb data): search MusicBrainz by artist and album.
    if !has_ids && !meta.artist.trim().is_empty() && !meta.album.trim().is_empty() {
        let query = format!(
            "artist:{} AND release:{}",
            lucene_quote(meta.artist.trim()),
            lucene_quote(meta.album.trim())
        );
        let found = fetcher.get_json(
            &format!("{MB_BASE}/release"),
            &[("query", &query), ("fmt", "json"), ("limit", "5")],
        );
        match found {
            Ok(v) => {
                for id in search_release_ids(&v) {
                    let url = format!("{CAA_BASE}/release/{id}/front-500");
                    match try_url(root, disc_id, fetcher, &url) {
                        Attempt::Got(p) => return loaded(p),
                        Attempt::Nothing => {}
                        Attempt::Transient(error) => {
                            return CoverEvent::Failed {
                                disc_id: disc_id.clone(),
                                error,
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if let Attempt::Transient(error) = classify(e) {
                    return CoverEvent::Failed {
                        disc_id: disc_id.clone(),
                        error,
                    };
                }
            }
        }
    }

    // 5. Nothing in the archive: an iTunes album search.
    if !meta.artist.trim().is_empty() && !meta.album.trim().is_empty() {
        let term = format!("{} {}", meta.artist.trim(), meta.album.trim());
        let found = fetcher.get_json(
            ITUNES_SEARCH,
            &[
                ("term", &term),
                ("media", "music"),
                ("entity", "album"),
                ("limit", "25"),
            ],
        );
        let attempt = match found {
            Ok(v) => match itunes_artwork(&v, meta) {
                Some(url) => try_url(root, disc_id, fetcher, &url),
                None => Attempt::Nothing,
            },
            // Apple answers 403 when asked too often.
            Err(e @ NetError::Status(403)) => Attempt::Transient(e.to_string()),
            Err(e) => classify(e),
        };
        match attempt {
            Attempt::Got(p) => return loaded(p),
            Attempt::Nothing => {}
            Attempt::Transient(error) => {
                return CoverEvent::Failed {
                    disc_id: disc_id.clone(),
                    error,
                }
            }
        }
    }

    // 6. Nothing anywhere: remember it for 14 days.
    write_marker(root, disc_id, now);
    missing()
}

/// Decode `bytes` and scale down to at most [`MAX_SIDE`] px per side.
pub fn decode(bytes: &[u8]) -> Result<RgbImage, String> {
    let img = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    if img.width() == 0 || img.height() == 0 {
        return Err("empty picture".into());
    }
    let img = if img.width() > MAX_SIDE || img.height() > MAX_SIDE {
        img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    Ok(img.to_rgb8())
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

    use std::cell::RefCell;
    use std::collections::HashMap;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("spndl-cover-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn png(w: u32, h: u32, px: [u8; 3]) -> Vec<u8> {
        let img = RgbImage::from_pixel(w, h, image::Rgb(px));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    /// Answers by URL; everything not listed is a 404. Records every request.
    #[derive(Default)]
    struct Fake {
        bytes: HashMap<String, Result<Vec<u8>, NetError>>,
        json: Option<Result<serde_json::Value, NetError>>,
        itunes: Option<Result<serde_json::Value, NetError>>,
        log: RefCell<Vec<String>>,
    }

    impl Fetcher for Fake {
        fn get_bytes(&self, url: &str, _max: usize) -> Result<Vec<u8>, NetError> {
            self.log.borrow_mut().push(url.to_string());
            self.bytes
                .get(url)
                .cloned()
                .unwrap_or(Err(NetError::Status(404)))
        }

        fn get_json(
            &self,
            url: &str,
            query: &[(&str, &str)],
        ) -> Result<serde_json::Value, NetError> {
            self.log.borrow_mut().push(format!(
                "{url}?{}",
                query
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&")
            ));
            let answer = if url == ITUNES_SEARCH {
                &self.itunes
            } else {
                &self.json
            };
            answer.clone().unwrap_or(Err(NetError::Status(404)))
        }
    }

    fn with_json(json: Result<serde_json::Value, NetError>) -> Fake {
        Fake {
            json: Some(json),
            ..Default::default()
        }
    }

    fn meta(releases: &[&str], group: Option<&str>) -> DiscMeta {
        DiscMeta {
            artist: "Artist".into(),
            album: "Album".into(),
            year: None,
            tracks: vec![],
            source: "musicbrainz".into(),
            release_id: releases.first().map(|s| s.to_string()),
            release_group_id: group.map(str::to_string),
            cover_releases: releases.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn req(meta: DiscMeta) -> CoverRequest {
        CoverRequest {
            disc_id: "disc1".into(),
            meta,
        }
    }

    fn url(kind: &str, id: &str) -> String {
        format!("{CAA_BASE}/{kind}/{id}/front-500")
    }

    #[test]
    fn local_file_wins_without_any_request() {
        let root = temp_dir("local");
        let p = crate::cache::cover_path_in(&root, "disc1");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, png(8, 8, [9, 9, 9])).unwrap();
        let f = Fake::default();
        let ev = fetch(
            &req(meta(&["r1"], Some("g1"))),
            &root,
            &f,
            SystemTime::now(),
        );
        match ev {
            CoverEvent::Loaded { picture, .. } => {
                assert_eq!(picture.path.as_deref(), Some(p.as_path()))
            }
            other => panic!("{other:?}"),
        }
        assert!(f.log.borrow().is_empty());
    }

    #[test]
    fn local_png_is_found_too_and_beats_a_fresh_marker() {
        let root = temp_dir("localpng");
        let now = SystemTime::now();
        write_marker(&root, "disc1", now);
        std::fs::write(cover_file(&root, "disc1", "png"), png(8, 8, [1, 2, 3])).unwrap();
        let f = Fake::default();
        let ev = fetch(&req(meta(&[], None)), &root, &f, now);
        assert!(matches!(ev, CoverEvent::Loaded { .. }));
    }

    #[test]
    fn releases_are_tried_in_order_then_the_release_group() {
        let root = temp_dir("order");
        let mut f = Fake::default();
        f.bytes
            .insert(url("release-group", "g1"), Ok(png(10, 10, [5, 6, 7])));
        let ev = fetch(
            &req(meta(&["r1", "r2"], Some("g1"))),
            &root,
            &f,
            SystemTime::now(),
        );
        let CoverEvent::Loaded { picture, .. } = ev else {
            panic!("{ev:?}")
        };
        assert_eq!(
            *f.log.borrow(),
            [
                url("release", "r1"),
                url("release", "r2"),
                url("release-group", "g1")
            ]
        );
        // saved where the local lookup finds it next time
        let saved = picture.path.unwrap();
        assert_eq!(saved, cover_file(&root, "disc1", "png"));
        assert!(saved.exists());
    }

    #[test]
    fn first_release_with_a_picture_stops_the_chain() {
        let root = temp_dir("first");
        let mut f = Fake::default();
        f.bytes
            .insert(url("release", "r1"), Ok(png(10, 10, [5, 6, 7])));
        let ev = fetch(
            &req(meta(&["r1", "r2"], Some("g1"))),
            &root,
            &f,
            SystemTime::now(),
        );
        assert!(matches!(ev, CoverEvent::Loaded { .. }));
        assert_eq!(f.log.borrow().len(), 1);
    }

    #[test]
    fn downloaded_cover_is_reused_without_network() {
        let root = temp_dir("reuse");
        let mut f = Fake::default();
        f.bytes
            .insert(url("release", "r1"), Ok(png(10, 10, [5, 6, 7])));
        let r = req(meta(&["r1"], None));
        fetch(&r, &root, &f, SystemTime::now());
        let again = Fake::default();
        let ev = fetch(&r, &root, &again, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Loaded { .. }));
        assert!(again.log.borrow().is_empty());
    }

    #[test]
    fn ctdb_disc_searches_musicbrainz_best_score_first() {
        let root = temp_dir("search");
        let mut f = with_json(Ok(serde_json::json!({ "releases": [
            { "id": "low", "score": 40 },
            { "id": "high", "score": 100 },
            { "id": "mid", "score": 80 },
        ]})));
        f.bytes
            .insert(url("release", "mid"), Ok(png(10, 10, [1, 1, 1])));
        let mut m = meta(&[], None);
        m.source = "ctdb".into();
        m.artist = "The \"Band\"".into();
        let ev = fetch(&req(m), &root, &f, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Loaded { .. }));
        let log = f.log.borrow();
        assert!(log[0].starts_with(&format!(
            "{MB_BASE}/release?query=artist:\"The \\\"Band\\\"\" AND release:\"Album\""
        )));
        assert!(log[0].contains("fmt=json"));
        assert_eq!(log[1], url("release", "high"));
        assert_eq!(log[2], url("release", "mid"));
        assert_eq!(log.len(), 3);
    }

    #[test]
    fn disc_with_ids_is_never_searched() {
        let root = temp_dir("nosearch");
        let f = Fake::default();
        let ev = fetch(&req(meta(&["r1"], None)), &root, &f, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Missing { .. }));
        assert!(!f.log.borrow().iter().any(|l| l.starts_with(MB_BASE)));
    }

    #[test]
    fn nothing_found_writes_a_marker_that_stops_further_requests() {
        let root = temp_dir("marker");
        let now = SystemTime::now();
        let r = req(meta(&["r1"], Some("g1")));
        let f = Fake::default();
        assert!(matches!(
            fetch(&r, &root, &f, now),
            CoverEvent::Missing { .. }
        ));
        assert!(marker_path(&root, "disc1").exists());
        // The release, its group and the iTunes search.
        assert_eq!(f.log.borrow().len(), 3);
        let g = Fake::default();
        assert!(matches!(
            fetch(&r, &root, &g, now),
            CoverEvent::Missing { .. }
        ));
        assert!(g.log.borrow().is_empty());
    }

    /// Before the metadata arrives there is nothing to ask for: Missing, no
    /// request and no marker, so the later request with metadata still runs.
    #[test]
    fn unknown_metadata_asks_nothing_and_writes_no_marker() {
        let root = temp_dir("nometa");
        let now = SystemTime::now();
        let f = Fake::default();
        let r = req(DiscMeta::default());
        assert!(matches!(
            fetch(&r, &root, &f, now),
            CoverEvent::Missing { .. }
        ));
        assert!(f.log.borrow().is_empty());
        assert!(!marker_path(&root, "disc1").exists());
        // A local picture is still found without metadata.
        std::fs::create_dir_all(covers_dir(&root)).unwrap();
        std::fs::write(cover_file(&root, "disc1", "png"), png(4, 4, [1, 2, 3])).unwrap();
        assert!(matches!(
            fetch(&r, &root, &f, now),
            CoverEvent::Loaded { .. }
        ));
        assert!(f.log.borrow().is_empty());
    }

    #[test]
    fn marker_expires_after_14_days() {
        let root = temp_dir("expiry");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        write_marker(&root, "disc1", t0);
        let just_before = t0 + NEGATIVE_TTL - Duration::from_secs(1);
        let at_ttl = t0 + NEGATIVE_TTL;
        assert!(marker_is_fresh(&root, "disc1", just_before));
        assert!(!marker_is_fresh(&root, "disc1", at_ttl));

        // expired: the chain asks again and finds the cover
        let mut f = Fake::default();
        f.bytes
            .insert(url("release", "r1"), Ok(png(10, 10, [5, 6, 7])));
        let ev = fetch(&req(meta(&["r1"], None)), &root, &f, at_ttl);
        assert!(matches!(ev, CoverEvent::Loaded { .. }));
        assert_eq!(f.log.borrow().len(), 1);
    }

    #[test]
    fn marker_without_readable_content_falls_back_to_mtime() {
        let root = temp_dir("mtime");
        std::fs::create_dir_all(covers_dir(&root)).unwrap();
        std::fs::write(marker_path(&root, "disc1"), "garbage").unwrap();
        let now = SystemTime::now();
        assert!(marker_is_fresh(&root, "disc1", now));
        assert!(!marker_is_fresh(
            &root,
            "disc1",
            now + NEGATIVE_TTL + Duration::from_secs(60)
        ));
    }

    #[test]
    fn transport_failure_is_failed_and_leaves_no_marker() {
        let root = temp_dir("transport");
        let mut f = Fake::default();
        f.bytes.insert(
            url("release", "r1"),
            Err(NetError::Transport("timeout".into())),
        );
        let ev = fetch(
            &req(meta(&["r1", "r2"], Some("g1"))),
            &root,
            &f,
            SystemTime::now(),
        );
        assert!(matches!(ev, CoverEvent::Failed { .. }));
        assert!(!marker_path(&root, "disc1").exists());
        assert_eq!(f.log.borrow().len(), 1);
    }

    #[test]
    fn server_error_is_failed_but_404_and_junk_are_just_missing() {
        let root = temp_dir("kinds");
        let mut f = Fake::default();
        f.bytes
            .insert(url("release", "r1"), Err(NetError::Status(503)));
        let ev = fetch(&req(meta(&["r1"], None)), &root, &f, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Failed { .. }));

        let mut g = Fake::default();
        g.bytes
            .insert(url("release", "r1"), Ok(b"<html>not a picture".to_vec()));
        g.bytes
            .insert(url("release", "r2"), Err(NetError::Body("too big".into())));
        let ev = fetch(
            &req(meta(&["r1", "r2"], None)),
            &root,
            &g,
            SystemTime::now(),
        );
        assert!(matches!(ev, CoverEvent::Missing { .. }));
        assert_eq!(g.log.borrow().len(), 3);
        assert!(marker_path(&root, "disc1").exists());
    }

    #[test]
    fn failed_search_is_failed_without_marker() {
        let root = temp_dir("searchfail");
        let f = with_json(Err(NetError::Transport("dns".into())));
        let mut m = meta(&[], None);
        m.source = "ctdb".into();
        let ev = fetch(&req(m), &root, &f, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Failed { .. }));
        assert!(!marker_path(&root, "disc1").exists());
    }

    fn itunes_album(artist: &str, album: &str, tracks: u32, art: &str) -> serde_json::Value {
        serde_json::json!({
            "artistName": artist, "collectionName": album, "trackCount": tracks,
            "artworkUrl100": format!("https://img.example/{art}.jpg/100x100bb.jpg"),
        })
    }

    /// `meta()` with `n` tracks, as CTDB gives it (no IDs).
    fn ctdb_meta(artist: &str, album: &str, n: usize) -> DiscMeta {
        let track = crate::meta::TrackMeta {
            title: "T".into(),
            artist: None,
        };
        DiscMeta {
            artist: artist.into(),
            album: album.into(),
            tracks: vec![track; n],
            source: "ctdb".into(),
            ..meta(&[], None)
        }
    }

    #[test]
    fn itunes_is_asked_last_and_only_the_same_album_counts() {
        let root = temp_dir("itunes");
        let mut f = Fake {
            json: Some(Ok(
                serde_json::json!({ "releases": [{ "id": "r1", "score": 100 }] }),
            )),
            itunes: Some(Ok(serde_json::json!({ "results": [
                itunes_album("Studio Group", "Enter the Wu Tang", 12, "other-artist"),
                itunes_album("Wu-Tang Clan", "Enter the Wu-Tang (Deluxe)", 12, "other-title"),
                itunes_album("Wu-Tang Clan", "Enter the Wu-Tang", 9, "other-count"),
                itunes_album("Wu-Tang Clan", "Enter the Wu-Tang", 12, "right"),
            ]}))),
            ..Default::default()
        };
        let art = "https://img.example/right.jpg/600x600bb.jpg";
        f.bytes.insert(art.into(), Ok(png(10, 10, [4, 5, 6])));
        let r = req(ctdb_meta("Wu Tang Clan", "Enter the Wu Tang", 12));
        let ev = fetch(&r, &root, &f, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Loaded { .. }), "{ev:?}");
        let log = f.log.borrow();
        assert!(log[0].starts_with(MB_BASE));
        assert_eq!(log[1], url("release", "r1"));
        assert!(log[2].starts_with(ITUNES_SEARCH));
        assert!(log[2].contains("term=Wu Tang Clan Enter the Wu Tang&"));
        assert_eq!(log[3..], [art]);
    }

    #[test]
    fn itunes_without_the_album_is_missing() {
        let root = temp_dir("itunes-none");
        // Seen for a real disc: right title and track count, wrong artist.
        let f = Fake {
            itunes: Some(Ok(serde_json::json!({ "results": [
                itunes_album("Studio Sound Group", "A Tribute to U2", 15, "x"),
            ]}))),
            ..Default::default()
        };
        let r = req(ctdb_meta("U2", "A Tribute to U2", 15));
        let ev = fetch(&r, &root, &f, SystemTime::now());
        assert!(matches!(ev, CoverEvent::Missing { .. }));
        assert!(marker_path(&root, "disc1").exists());
        // Names without a letter or digit never match each other.
        let v = serde_json::json!({ "results": [itunes_album("!!!", "???", 1, "x")] });
        assert_eq!(itunes_artwork(&v, &ctdb_meta("***", "...", 1)), None);
    }

    #[test]
    fn itunes_rate_limit_is_failed_without_marker() {
        let root = temp_dir("itunes-403");
        for code in [403, 429, 503] {
            let f = Fake {
                itunes: Some(Err(NetError::Status(code))),
                ..Default::default()
            };
            let ev = fetch(&req(meta(&["r1"], None)), &root, &f, SystemTime::now());
            assert!(matches!(ev, CoverEvent::Failed { .. }), "{code}");
            assert!(!marker_path(&root, "disc1").exists());
        }
    }

    #[test]
    fn decode_scales_large_pictures_down_keeping_aspect() {
        let img = decode(&png(1200, 800, [10, 20, 30])).unwrap();
        assert_eq!((img.width(), img.height()), (600, 400));
        let small = decode(&png(100, 50, [10, 20, 30])).unwrap();
        assert_eq!((small.width(), small.height()), (100, 50));
        assert!(decode(b"nope").is_err());
    }

    #[test]
    fn search_ids_sort_by_score_dedupe_and_cap() {
        let v = serde_json::json!({ "releases": [
            { "id": "a", "score": "50" }, { "id": "b", "score": 90 }, { "id": "b", "score": 90 },
            { "id": "c", "score": 70 }, { "id": "d", "score": 60 }, { "id": "e", "score": 55 },
            { "id": "f", "score": 10 },
        ]});
        assert_eq!(search_release_ids(&v), ["b", "c", "d", "e", "a"]);
        assert!(search_release_ids(&serde_json::json!({})).is_empty());
    }
}
