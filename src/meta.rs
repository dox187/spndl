//! Disc metadata: MusicBrainz first, CTDB as fallback, JSON cache in
//! ~/.cache/spndl/ keyed by disc ID. Lookups run on their own thread so the UI
//! never blocks on the network.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::cd::DiscInfo;
use crate::net::{self, NetError};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackMeta {
    pub title: String,
    /// Per-track artist when it differs from the album artist.
    pub artist: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiscMeta {
    pub artist: String,
    pub album: String,
    pub year: Option<String>,
    pub tracks: Vec<TrackMeta>,
    /// Where this came from: "musicbrainz", "ctdb", "demo" (or
    /// "gnudb" in cache files written by older versions).
    pub source: String,
    /// MusicBrainz release the metadata was taken from. Missing in cache files
    /// written by older versions.
    #[serde(default)]
    pub release_id: Option<String>,
    /// MusicBrainz release group of that release.
    #[serde(default)]
    pub release_group_id: Option<String>,
    /// Every release of the disc with a front cover on the Cover Art Archive
    /// (`cover-art-archive.front == true`), the chosen `release_id` first.
    #[serde(default)]
    pub cover_releases: Vec<String>,
}

/// Why a lookup produced no metadata. The distinction drives the retry policy:
/// only `Transport` is retried automatically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LookupError {
    /// The services answered but none knows this disc. Not retried automatically.
    NotFound(String),
    /// The network or a service failed (timeout, DNS, 5xx, bad body). Retried.
    Transport(String),
}

impl std::fmt::Display for LookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LookupError::NotFound(m) | LookupError::Transport(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for LookupError {}

/// Answer of a background lookup. Every event names the disc it was asked for
/// so a slow answer for a previous disc can be dropped by the receiver.
#[derive(Debug)]
pub enum MetaEvent {
    Loaded { disc_id: String, meta: DiscMeta },
    Failed { disc_id: String, error: LookupError },
}

impl MetaEvent {
    pub fn disc_id(&self) -> &str {
        match self {
            MetaEvent::Loaded { disc_id, .. } | MetaEvent::Failed { disc_id, .. } => disc_id,
        }
    }
}

/// Lookup state of the current disc, kept in `App`. Only meaningful while a
/// disc is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaState {
    /// A lookup is in flight.
    Looking,
    /// The last lookup failed with a transport error; the next automatic try
    /// is due at `next_at`. `attempt` counts the failed tries so far (1-based).
    Retrying { attempt: u32, next_at: Instant },
    /// Both services answered and none knows the disc. No automatic retry.
    NotFound,
    /// Metadata is applied (also the state in demo mode).
    Loaded,
}

/// Delay before the next automatic try after `attempt` failed tries
/// (1-based): 3 s, 10 s, 30 s, then 60 s for every later attempt.
pub fn retry_delay(attempt: u32) -> Duration {
    Duration::from_secs(match attempt {
        0 | 1 => 3,
        2 => 10,
        3 => 30,
        _ => 60,
    })
}

/// Start a lookup on its own thread. `skip_cache` ignores a cached answer
/// (the `m` key) but a fresh result is still written back to the cache.
pub fn spawn_lookup(disc: DiscInfo, tx: Sender<MetaEvent>, skip_cache: bool) {
    std::thread::Builder::new()
        .name("meta".into())
        .spawn(move || {
            let disc_id = disc.disc_id.clone();
            let msg = match lookup(&disc, skip_cache) {
                Ok(meta) => MetaEvent::Loaded { disc_id, meta },
                Err(error) => MetaEvent::Failed { disc_id, error },
            };
            let _ = tx.send(msg);
        })
        .ok();
}

fn cache_path(disc_id: &str) -> Option<PathBuf> {
    crate::cache::disc_meta_path(disc_id)
}

/// Cache first (unless `skip_cache`), then MusicBrainz, then ctdb.
///
/// `NotFound` is returned only when both services positively answered "no
/// match"; any transport-level failure on either side yields `Transport`.
pub fn lookup(disc: &DiscInfo, skip_cache: bool) -> Result<DiscMeta, LookupError> {
    let cache = cache_path(&disc.disc_id);
    lookup_with(
        cache.as_deref(),
        skip_cache,
        || musicbrainz(disc),
        || ctdb(disc),
    )
}

/// Like `lookup`, but with a MusicBrainz disc-ID response that was already
/// fetched (`--demo --disc-id` fetches it for the TOC), so MusicBrainz is not
/// asked a second time. Cache, migration and ctdb fallback rules are the same.
pub fn lookup_prefetched(
    disc: &DiscInfo,
    mb_json: &serde_json::Value,
) -> Result<DiscMeta, LookupError> {
    let cache = cache_path(&disc.disc_id);
    lookup_with(
        cache.as_deref(),
        false,
        || parse_musicbrainz(mb_json, disc),
        || ctdb(disc),
    )
}

/// The lookup logic with the cache location and both services injected, so it
/// can be tested without a network or the real cache directory.
fn lookup_with(
    cache: Option<&Path>,
    skip_cache: bool,
    mb: impl FnOnce() -> Result<DiscMeta, LookupError>,
    ctdb: impl FnOnce() -> Result<DiscMeta, LookupError>,
) -> Result<DiscMeta, LookupError> {
    let mut stale = None;
    if !skip_cache {
        if let Some(m) = cache.and_then(read_cache) {
            if needs_release_ids(&m) {
                // Cache entry from before release IDs were stored: ask
                // MusicBrainz once more (below) instead of using it as is.
                stale = Some(m);
            } else {
                return Ok(m);
            }
        }
    }
    if let Some(old) = stale {
        // Migration path (never falls through to ctdb): a fresh MusicBrainz
        // answer replaces the entry; "not found" or a transport failure keeps
        // the old entry valid.
        return match mb() {
            Ok(fresh) => {
                if let Some(p) = cache {
                    write_cache(p, &fresh);
                }
                Ok(fresh)
            }
            Err(_) => Ok(old),
        };
    }
    let (result, cacheable) = combine(mb(), ctdb);
    if let (Ok(meta), true, Some(p)) = (&result, cacheable, cache) {
        write_cache(p, meta);
    }
    result
}

/// Combine the MusicBrainz result with the ctdb fallback. Returns the final
/// result and whether it may be written to the cache:
/// - a MusicBrainz result is always cached;
/// - a ctdb result after MusicBrainz said "not found" is cached;
/// - a ctdb result after a MusicBrainz *transport* failure is not cached, so
///   MusicBrainz is asked again the next time the disc is inserted (F10).
fn combine(
    mb: Result<DiscMeta, LookupError>,
    ctdb: impl FnOnce() -> Result<DiscMeta, LookupError>,
) -> (Result<DiscMeta, LookupError>, bool) {
    let mb_err = match mb {
        Ok(m) => return (Ok(m), true),
        Err(e) => e,
    };
    match ctdb() {
        Ok(m) => {
            let cacheable = matches!(mb_err, LookupError::NotFound(_));
            (Ok(m), cacheable)
        }
        Err(gn_err) => {
            let msg = format!("musicbrainz: {mb_err}; ctdb: {gn_err}");
            let both_not_found = matches!(
                (&mb_err, &gn_err),
                (LookupError::NotFound(_), LookupError::NotFound(_))
            );
            let err = if both_not_found {
                LookupError::NotFound(msg)
            } else {
                LookupError::Transport(msg)
            };
            (Err(err), false)
        }
    }
}

/// A cached MusicBrainz entry written before release IDs were stored.
fn needs_release_ids(m: &DiscMeta) -> bool {
    m.source == "musicbrainz" && m.release_id.is_none()
}

fn read_cache(path: &Path) -> Option<DiscMeta> {
    let src = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&src).ok()
}

fn write_cache(path: &Path, meta: &DiscMeta) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(meta) {
        let _ = std::fs::write(path, json);
    }
}

/// Classify a request error: HTTP 404 is a definite "no match", everything
/// else (other statuses, DNS, timeouts, TLS, bad bodies...) is a transport
/// failure.
fn classify_http(service: &str, e: NetError) -> LookupError {
    match e {
        NetError::Status(404) => LookupError::NotFound(format!("{service}: not found")),
        NetError::Status(code) => LookupError::Transport(format!("{service}: HTTP {code}")),
        NetError::Transport(t) => LookupError::Transport(format!("{service}: {t}")),
        NetError::Body(b) => LookupError::Transport(format!("{service}: bad response: {b}")),
    }
}

// ---------------------------------------------------------------------------
// MusicBrainz
// ---------------------------------------------------------------------------

fn artist_credit(v: &serde_json::Value) -> Option<String> {
    let arr = v.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut s = String::new();
    for c in arr {
        s.push_str(c["name"].as_str().unwrap_or(""));
        s.push_str(c["joinphrase"].as_str().unwrap_or(""));
    }
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn musicbrainz(disc: &DiscInfo) -> Result<DiscMeta, LookupError> {
    let url = format!("https://musicbrainz.org/ws/2/discid/{}", disc.disc_id);
    let v = net::get_json(
        &url,
        &[
            ("fmt", "json"),
            ("inc", "artist-credits recordings release-groups"),
        ],
    )
    .map_err(|e| classify_http("musicbrainz", e))?;
    parse_musicbrainz(&v, disc)
}

/// Turn a MusicBrainz disc-id response into `DiscMeta`. An empty `releases`
/// list (or a release without usable tracks) is a definite "no match"; a body
/// without a `releases` array is a malformed answer, i.e. a transport error.
fn parse_musicbrainz(v: &serde_json::Value, disc: &DiscInfo) -> Result<DiscMeta, LookupError> {
    let not_found = |what: &str| LookupError::NotFound(format!("musicbrainz: {what}"));

    let releases = v["releases"].as_array().ok_or_else(|| {
        LookupError::Transport("musicbrainz: no releases field in response".into())
    })?;
    let release = releases
        .first()
        .ok_or_else(|| not_found("disc id not found"))?;

    let album = release["title"].as_str().unwrap_or("Audio CD").to_string();
    let album_artist =
        artist_credit(&release["artist-credit"]).unwrap_or_else(|| "Unknown Artist".into());
    let year = release["date"]
        .as_str()
        .and_then(|d| d.get(..4))
        .map(str::to_string);

    let empty = Vec::new();
    let media = release["media"].as_array().unwrap_or(&empty);
    let n_audio = disc.tracks.iter().filter(|t| !t.is_data).count();
    let medium = media
        .iter()
        .find(|m| {
            m["discs"]
                .as_array()
                .is_some_and(|ds| ds.iter().any(|d| d["id"].as_str() == Some(&disc.disc_id)))
        })
        .or_else(|| {
            media
                .iter()
                .find(|m| m["tracks"].as_array().is_some_and(|t| t.len() == n_audio))
        })
        .or_else(|| media.first())
        .ok_or_else(|| not_found("release has no media"))?;

    let mut tracks: Vec<(u64, TrackMeta)> = medium["tracks"]
        .as_array()
        .ok_or_else(|| not_found("medium has no tracks"))?
        .iter()
        .map(|t| {
            let pos = t["position"].as_u64().unwrap_or(0);
            let title = t["title"]
                .as_str()
                .or_else(|| t["recording"]["title"].as_str())
                .unwrap_or("Unknown")
                .to_string();
            let ta = artist_credit(&t["artist-credit"])
                .or_else(|| artist_credit(&t["recording"]["artist-credit"]))
                .filter(|a| *a != album_artist);
            (pos, TrackMeta { title, artist: ta })
        })
        .collect();
    tracks.sort_by_key(|(pos, _)| *pos);
    let tracks: Vec<TrackMeta> = tracks.into_iter().map(|(_, t)| t).collect();
    if tracks.is_empty() {
        return Err(not_found("no track list"));
    }

    let release_id = release["id"].as_str().map(str::to_string);
    let release_group_id = release["release-group"]["id"].as_str().map(str::to_string);
    let has_front = |r: &serde_json::Value| r["cover-art-archive"]["front"].as_bool() == Some(true);
    // Every release with a front cover; the chosen release goes first.
    let mut cover_releases: Vec<String> = Vec::new();
    if has_front(release) {
        cover_releases.extend(release_id.clone());
    }
    for r in releases {
        if let Some(id) = r["id"].as_str() {
            if has_front(r) && !cover_releases.iter().any(|c| c == id) {
                cover_releases.push(id.to_string());
            }
        }
    }

    Ok(DiscMeta {
        artist: album_artist,
        album,
        year,
        tracks,
        source: "musicbrainz".into(),
        release_id,
        release_group_id,
        cover_releases,
    })
}

// ---------------------------------------------------------------------------
// CTDB (CUETools database)
// ---------------------------------------------------------------------------

/// Answers a TOC with metadata from its copies of freedb, Discogs and
/// MusicBrainz, as XML. Needs no key, account or contact address; HTTP 404
/// means the disc is unknown.
const CTDB_URL: &str = "https://db.cue.tools/lookup2.php";
/// Fewest audio tracks for which an entry with merely similar track lengths is
/// believed. Such entries carry a `relevance`, exact matches do not. The number
/// itself says little: invented 1- and 2-track discs get wrong albums at 100,
/// a real 10-track disc got the right one at 15. Tried with random track
/// lengths, 4 tracks still matched wrong albums, 5 or more did not.
const CTDB_MIN_SIMILAR_TRACKS: usize = 7;

fn ctdb(disc: &DiscInfo) -> Result<DiscMeta, LookupError> {
    let toc = ctdb_toc(disc);
    let body = net::get_text(
        CTDB_URL,
        &[
            ("version", "3"),
            ("ctdb", "0"),
            ("fuzzy", "0"),
            ("metadata", "default"),
            ("toc", &toc),
        ],
    )
    .map_err(|e| classify_http("ctdb", e))?;
    parse_ctdb(&body, disc)
}

/// The TOC as CTDB wants it: the start of every track, data tracks with a
/// leading `-`, then the lead-out, joined with `:`.
fn ctdb_toc(disc: &DiscInfo) -> String {
    let mut toc = String::new();
    for t in &disc.tracks {
        let sign = if t.is_data { "-" } else { "" };
        toc.push_str(&format!("{sign}{}:", t.start_lba));
    }
    toc + &disc.lead_out_lba.to_string()
}

/// Turn a CTDB answer into `DiscMeta`: an exact match if there is one, else the
/// most similar entry on a disc with enough tracks to tell. Entries without a
/// title for every track are passed over.
fn parse_ctdb(body: &str, disc: &DiscInfo) -> Result<DiscMeta, LookupError> {
    let bad = |what: String| LookupError::Transport(format!("ctdb: bad response: {what}"));
    let doc = roxmltree::Document::parse(body).map_err(|e| bad(e.to_string()))?;
    let root = doc.root_element();
    if root.tag_name().name() != "ctdb" {
        return Err(bad(format!("<{}>", root.tag_name().name())));
    }
    let n_audio = disc.tracks.iter().filter(|t| !t.is_data).count();
    let mut entries: Vec<(u32, DiscMeta)> = root
        .children()
        .filter(|n| n.tag_name().name() == "metadata")
        .filter_map(|n| {
            let rank = match n.attribute("relevance") {
                None => u32::MAX,
                Some(_) if n_audio < CTDB_MIN_SIMILAR_TRACKS => return None,
                Some(r) => r.parse().unwrap_or(0),
            };
            Some((rank, ctdb_entry(n, disc)?))
        })
        .collect();
    // Stable: among equals the server's order stays.
    entries.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    match entries.into_iter().next() {
        Some((_, meta)) => Ok(meta),
        None => Err(LookupError::NotFound("ctdb: no match".into())),
    }
}

/// One `<metadata>` entry; `None` if its track list does not fit the disc.
fn ctdb_entry(entry: roxmltree::Node, disc: &DiscInfo) -> Option<DiscMeta> {
    let attr = |n: roxmltree::Node, name: &str| {
        n.attribute(name)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let named = |name: &'static str| {
        entry
            .children()
            .filter(move |n| n.tag_name().name() == name)
    };

    let artist = attr(entry, "artist").unwrap_or_else(|| "Unknown Artist".into());
    let mut tracks: Vec<TrackMeta> = named("track")
        .map(|t| TrackMeta {
            title: attr(t, "name").unwrap_or_else(|| "Unknown".into()),
            artist: attr(t, "artist").filter(|a| *a != artist),
        })
        .collect();
    // freedb entries name data tracks too; `DiscMeta` lists audio tracks only.
    if tracks.len() == disc.tracks.len() {
        let mut on_disc = disc.tracks.iter();
        tracks.retain(|_| on_disc.next().is_some_and(|t| !t.is_data));
    }
    let n_audio = disc.tracks.iter().filter(|t| !t.is_data).count();
    if tracks.is_empty() || tracks.len() != n_audio {
        return None;
    }

    // Name the release only if it has a cover: without IDs the cover is
    // searched by artist and album instead.
    let release_id = attr(entry, "id").filter(|_| {
        entry.attribute("source") == Some("musicbrainz") && named("coverart").next().is_some()
    });
    Some(DiscMeta {
        artist,
        album: attr(entry, "album").unwrap_or_else(|| "Audio CD".into()),
        year: attr(entry, "year"),
        tracks,
        source: "ctdb".into(),
        cover_releases: release_id.iter().cloned().collect(),
        release_id,
        release_group_id: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn meta(source: &str) -> DiscMeta {
        DiscMeta {
            artist: "Artist".into(),
            album: "Album".into(),
            year: None,
            tracks: vec![TrackMeta {
                title: "One".into(),
                artist: None,
            }],
            source: source.into(),
            ..Default::default()
        }
    }

    fn nf(s: &str) -> LookupError {
        LookupError::NotFound(s.into())
    }

    fn tr(s: &str) -> LookupError {
        LookupError::Transport(s.into())
    }

    /// Unique empty directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("spndl-meta-test-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn disc() -> DiscInfo {
        use crate::cd::TrackInfo;
        DiscInfo {
            tracks: vec![TrackInfo {
                number: 1,
                start_lba: 0,
                sectors: 15000,
                is_data: false,
            }],
            lead_out_lba: 15000,
            disc_id: "test-disc-id".into(),
        }
    }

    #[test]
    fn retry_delay_schedule() {
        let secs: Vec<u64> = (1..=6).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(secs, [3, 10, 30, 60, 60, 60]);
        assert_eq!(retry_delay(0).as_secs(), 3);
        assert!((1..20).all(|n| retry_delay(n) <= retry_delay(n + 1)));
    }

    #[test]
    fn lookup_error_display_prints_message() {
        assert_eq!(nf("nothing").to_string(), "nothing");
        assert_eq!(tr("boom").to_string(), "boom");
    }

    #[test]
    fn musicbrainz_empty_releases_is_not_found() {
        let v = serde_json::json!({ "releases": [] });
        assert!(matches!(
            parse_musicbrainz(&v, &disc()),
            Err(LookupError::NotFound(_))
        ));
    }

    #[test]
    fn musicbrainz_malformed_body_is_transport() {
        let v = serde_json::json!({ "error": "Service Unavailable" });
        assert!(matches!(
            parse_musicbrainz(&v, &disc()),
            Err(LookupError::Transport(_))
        ));
    }

    #[test]
    fn musicbrainz_release_is_parsed() {
        let v = serde_json::json!({ "releases": [{
            "title": "Album", "date": "1999-05-01",
            "artist-credit": [{ "name": "Band", "joinphrase": "" }],
            "media": [{ "tracks": [
                { "position": 2, "title": "Two" },
                { "position": 1, "title": "One" }
            ]}]
        }]});
        let m = parse_musicbrainz(&v, &disc()).unwrap();
        assert_eq!(m.artist, "Band");
        assert_eq!(m.year.as_deref(), Some("1999"));
        assert_eq!(m.tracks[0].title, "One");
        assert_eq!(m.source, "musicbrainz");
    }

    fn mb_fixture() -> serde_json::Value {
        serde_json::json!({ "releases": [
            {
                "id": "rel-a", "title": "Album", "date": "1999-05-01",
                "artist-credit": [{ "name": "Band", "joinphrase": "" }],
                "release-group": { "id": "rg-1" },
                "cover-art-archive": { "front": false, "back": false },
                "media": [{ "tracks": [{ "position": 1, "title": "One" }] }]
            },
            {
                "id": "rel-b", "title": "Album", "date": "2000",
                "release-group": { "id": "rg-1" },
                "cover-art-archive": { "front": true },
                "media": [{ "tracks": [{ "position": 1, "title": "One" }] }]
            },
            { "id": "rel-c", "cover-art-archive": { "front": true } },
            { "id": "rel-d" }
        ]})
    }

    #[test]
    fn musicbrainz_ids_and_cover_releases_are_read() {
        let m = parse_musicbrainz(&mb_fixture(), &disc()).unwrap();
        assert_eq!(m.release_id.as_deref(), Some("rel-a"));
        assert_eq!(m.release_group_id.as_deref(), Some("rg-1"));
        // The chosen release has no front cover, so only qualifying ones.
        assert_eq!(m.cover_releases, ["rel-b", "rel-c"]);

        // Chosen release with a front cover goes first, without duplicates.
        let mut v = mb_fixture();
        v["releases"][0]["cover-art-archive"]["front"] = serde_json::json!(true);
        let m = parse_musicbrainz(&v, &disc()).unwrap();
        assert_eq!(m.cover_releases, ["rel-a", "rel-b", "rel-c"]);
    }

    #[test]
    fn old_cache_json_without_new_fields_still_loads() {
        let tmp = TempDir::new("oldjson");
        let p = tmp.0.join("old.json");
        std::fs::write(
            &p,
            r#"{"artist":"A","album":"B","year":null,
                "tracks":[{"title":"T","artist":null}],"source":"musicbrainz"}"#,
        )
        .unwrap();
        let m = read_cache(&p).unwrap();
        assert_eq!(m.album, "B");
        assert_eq!(m.release_id, None);
        assert_eq!(m.release_group_id, None);
        assert!(m.cover_releases.is_empty());
    }

    #[test]
    fn old_musicbrainz_cache_is_migrated_once() {
        let tmp = TempDir::new("migrate");
        let p = tmp.0.join("disc.json");
        write_cache(&p, &meta("musicbrainz"));

        // Fresh answer overwrites the entry; ctdb is never asked.
        let fresh = DiscMeta {
            release_id: Some("rel-x".into()),
            ..meta("musicbrainz")
        };
        let m = lookup_with(
            Some(&p),
            false,
            || Ok(fresh),
            || panic!("ctdb must not be asked"),
        )
        .unwrap();
        assert_eq!(m.release_id.as_deref(), Some("rel-x"));
        assert_eq!(read_cache(&p).unwrap().release_id.as_deref(), Some("rel-x"));

        // Now complete: no further MusicBrainz call.
        lookup_with(
            Some(&p),
            false,
            || panic!("musicbrainz must not be asked"),
            || panic!("ctdb must not be asked"),
        )
        .unwrap();
    }

    #[test]
    fn old_musicbrainz_cache_survives_failed_migration() {
        let tmp = TempDir::new("migfail");
        let p = tmp.0.join("disc.json");
        write_cache(&p, &meta("musicbrainz"));
        for err in [tr("down"), nf("gone")] {
            let m = lookup_with(
                Some(&p),
                false,
                || Err(err),
                || panic!("ctdb must not be asked"),
            )
            .unwrap();
            assert_eq!(m.source, "musicbrainz");
            assert_eq!(read_cache(&p).unwrap().release_id, None);
        }
        // Other sources are never migrated.
        write_cache(&p, &meta("ctdb"));
        lookup_with(
            Some(&p),
            false,
            || panic!("musicbrainz must not be asked"),
            || panic!("ctdb must not be asked"),
        )
        .unwrap();
    }

    /// The disc of the answer below: 2 audio tracks, then a data track.
    fn ctdb_disc() -> DiscInfo {
        use crate::cd::TrackInfo;
        let track = |number, start_lba, sectors, is_data| TrackInfo {
            number,
            start_lba,
            sectors,
            is_data,
        };
        DiscInfo {
            tracks: vec![
                track(1, 0, 13297, false),
                track(2, 13297, 4565, false),
                track(3, 29262, 19170, true),
            ],
            lead_out_lba: 48432,
            disc_id: "test-disc-id".into(),
        }
    }

    /// Shaped like a real answer (db.cue.tools, 2026-12-24).
    fn ctdb_answer(entries: &str) -> String {
        format!(
            "<ctdb xmlns=\"http://db.cuetools.net/ns/mmd-1.0#\" \
             xmlns:ext=\"http://db.cuetools.net/ns/ext-1.0#\">\n <entry />\n{entries}</ctdb>\n"
        )
    }

    const CTDB_TWO: &str = "<track name=\"Desire\" />\
        <track artist=\"Guest\" name=\"I Still Haven&apos;t Found\" />";

    #[test]
    fn ctdb_toc_marks_data_tracks() {
        assert_eq!(ctdb_toc(&ctdb_disc()), "0:13297:-29262:48432");
        assert_eq!(ctdb_toc(&disc()), "0:15000");
    }

    #[test]
    fn ctdb_freedb_entry_is_parsed() {
        // freedb names the data track as well; it is left out.
        let m = parse_ctdb(
            &ctdb_answer(&format!(
                "<metadata album=\"A Tribute\" artist=\"Band\" genre=\"Rock\" \
                 id=\"rock/e10fbf0f\" source=\"freedb\" year=\"1999\">{CTDB_TWO}\
                 <track name=\"data\" /></metadata>"
            )),
            &ctdb_disc(),
        )
        .unwrap();
        assert_eq!((m.artist.as_str(), m.album.as_str()), ("Band", "A Tribute"));
        assert_eq!(m.year.as_deref(), Some("1999"));
        assert_eq!(m.source, "ctdb");
        assert_eq!(m.tracks.len(), 2);
        assert_eq!(m.tracks[0].artist, None);
        assert_eq!(m.tracks[1].title, "I Still Haven't Found");
        assert_eq!(m.tracks[1].artist.as_deref(), Some("Guest"));
        // A freedb ID is not a MusicBrainz release.
        assert_eq!(m.release_id, None);
        assert!(m.cover_releases.is_empty());
    }

    #[test]
    fn ctdb_musicbrainz_entry_names_the_cover_release() {
        let entry = |cover: &str| {
            ctdb_answer(&format!(
                "<metadata album=\"A\" artist=\"B\" id=\"rel-1\" source=\"musicbrainz\" \
                 year=\"\">{CTDB_TWO}{cover}</metadata>"
            ))
        };
        let with = parse_ctdb(&entry("<coverart primary=\"1\" uri=\"x\" />"), &ctdb_disc());
        let with = with.unwrap();
        assert_eq!(with.release_id.as_deref(), Some("rel-1"));
        assert_eq!(with.cover_releases, ["rel-1"]);
        assert_eq!(with.year, None);
        let without = parse_ctdb(&entry(""), &ctdb_disc()).unwrap();
        assert_eq!(without.release_id, None);
    }

    /// `<metadata>` with `n` tracks; no `relevance` means an exact match.
    fn ctdb_xml(album: &str, relevance: Option<u32>, n: usize) -> String {
        let rel = relevance.map_or(String::new(), |r| format!("relevance=\"{r}\""));
        let tracks = "<track name=\"T\" />".repeat(n);
        format!("<metadata album=\"{album}\" artist=\"B\" {rel}>{tracks}</metadata>")
    }

    fn audio_disc(n: usize) -> DiscInfo {
        let first = disc().tracks.remove(0);
        DiscInfo {
            tracks: vec![first; n],
            ..disc()
        }
    }

    #[test]
    fn ctdb_prefers_exact_then_most_similar() {
        let n = CTDB_MIN_SIMILAR_TRACKS;
        let get = |e: &[String]| parse_ctdb(&ctdb_answer(&e.concat()), &audio_disc(n));
        let low = ctdb_xml("Low", Some(15), n);
        let high = ctdb_xml("High", Some(60), n);
        let exact = ctdb_xml("Exact", None, n);
        let short = ctdb_xml("Short", None, n - 1);
        let album = |e: &[String]| get(e).unwrap().album;
        assert_eq!(album(&[low.clone(), high.clone(), exact]), "Exact");
        assert_eq!(album(&[low.clone(), high, short.clone()]), "High");
        assert_eq!(album(&[low]), "Low");
        for none in [vec![], vec![short]] {
            assert!(matches!(get(&none), Err(LookupError::NotFound(_))));
        }
    }

    #[test]
    fn ctdb_similar_entries_need_enough_tracks() {
        let n = CTDB_MIN_SIMILAR_TRACKS - 1;
        let get = |rel| parse_ctdb(&ctdb_answer(&ctdb_xml("A", rel, n)), &audio_disc(n));
        // Even 100 is only similar on a short disc.
        assert!(matches!(get(Some(100)), Err(LookupError::NotFound(_))));
        assert_eq!(get(None).unwrap().album, "A");
    }

    #[test]
    fn ctdb_malformed_body_is_transport() {
        for body in ["", "Not Found", "<html></html>", "<ctdb><metadata>"] {
            assert!(
                matches!(parse_ctdb(body, &disc()), Err(LookupError::Transport(_))),
                "{body:?}"
            );
        }
    }

    #[test]
    fn combine_error_classification() {
        let both_nf = combine(Err(nf("a")), || Err(nf("b"))).0;
        assert!(matches!(both_nf, Err(LookupError::NotFound(_))));
        let mb_transport = combine(Err(tr("a")), || Err(nf("b"))).0;
        assert!(matches!(mb_transport, Err(LookupError::Transport(_))));
        let gn_transport = combine(Err(nf("a")), || Err(tr("b"))).0;
        match gn_transport {
            Err(LookupError::Transport(m)) => {
                assert_eq!(m, "musicbrainz: a; ctdb: b");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cache_rule() {
        // MusicBrainz success: cached, ctdb never asked.
        let asked = Cell::new(false);
        let (r, cache) = combine(Ok(meta("musicbrainz")), || {
            asked.set(true);
            Ok(meta("ctdb"))
        });
        assert_eq!(r.unwrap().source, "musicbrainz");
        assert!(cache);
        assert!(!asked.get());

        // MusicBrainz said "not found", ctdb answered: cached.
        let (r, cache) = combine(Err(nf("x")), || Ok(meta("ctdb")));
        assert_eq!(r.unwrap().source, "ctdb");
        assert!(cache);

        // MusicBrainz transport failure, ctdb answered: shown, not cached.
        let (r, cache) = combine(Err(tr("x")), || Ok(meta("ctdb")));
        assert_eq!(r.unwrap().source, "ctdb");
        assert!(!cache);
    }

    #[test]
    fn lookup_writes_cache_per_rule() {
        let tmp = TempDir::new("rule");

        let p = tmp.0.join("mb.json");
        lookup_with(Some(&p), false, || Ok(meta("musicbrainz")), || Err(nf("x"))).unwrap();
        assert_eq!(read_cache(&p).unwrap().source, "musicbrainz");

        let p = tmp.0.join("nf.json");
        lookup_with(Some(&p), false, || Err(nf("x")), || Ok(meta("ctdb"))).unwrap();
        assert_eq!(read_cache(&p).unwrap().source, "ctdb");

        let p = tmp.0.join("tr.json");
        let m = lookup_with(Some(&p), false, || Err(tr("x")), || Ok(meta("ctdb"))).unwrap();
        assert_eq!(m.source, "ctdb");
        assert!(!p.exists());
    }

    #[test]
    fn cache_hit_skips_services_unless_skip_cache() {
        let tmp = TempDir::new("skip");
        let p = tmp.0.join("disc.json");
        write_cache(&p, &meta("cached"));

        // Normal lookup: the cache answers, services are not asked.
        let m = lookup_with(
            Some(&p),
            false,
            || panic!("musicbrainz must not be asked"),
            || panic!("ctdb must not be asked"),
        )
        .unwrap();
        assert_eq!(m.source, "cached");

        // skip_cache: the cache file is ignored and a fresh result replaces it.
        let m = lookup_with(Some(&p), true, || Ok(meta("musicbrainz")), || Err(nf("x"))).unwrap();
        assert_eq!(m.source, "musicbrainz");
        assert_eq!(read_cache(&p).unwrap().source, "musicbrainz");

        // skip_cache with a failing network: the stale cache is not returned.
        let r = lookup_with(Some(&p), true, || Err(tr("down")), || Err(tr("down")));
        assert!(matches!(r, Err(LookupError::Transport(_))));
    }
}
