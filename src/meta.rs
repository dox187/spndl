//! Disc metadata: MusicBrainz first, gnudb (CDDB) as fallback, JSON cache in
//! ~/.cache/spndl/ keyed by disc ID. Lookups run on their own thread so the UI
//! never blocks on the network.

use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::cd::{DiscInfo, LBA_OFFSET};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackMeta {
    pub title: String,
    /// Per-track artist when it differs from the album artist.
    pub artist: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscMeta {
    pub artist: String,
    pub album: String,
    pub year: Option<String>,
    pub tracks: Vec<TrackMeta>,
    /// Where this came from: "musicbrainz", "gnudb", "demo".
    pub source: String,
}

#[derive(Debug)]
pub enum MetaEvent {
    Loaded(DiscMeta),
    Failed(String),
}

pub fn spawn_lookup(disc: DiscInfo, tx: Sender<MetaEvent>) {
    std::thread::Builder::new()
        .name("meta".into())
        .spawn(move || {
            let msg = match lookup(&disc) {
                Ok(m) => MetaEvent::Loaded(m),
                Err(e) => MetaEvent::Failed(format!("{e:#}")),
            };
            let _ = tx.send(msg);
        })
        .ok();
}

fn cache_path(disc_id: &str) -> Option<PathBuf> {
    let safe: String = disc_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(
        dirs::cache_dir()?
            .join("spndl")
            .join(format!("{safe}.json")),
    )
}

fn lookup(disc: &DiscInfo) -> Result<DiscMeta> {
    if let Some(p) = cache_path(&disc.disc_id) {
        if let Ok(src) = std::fs::read_to_string(&p) {
            if let Ok(m) = serde_json::from_str::<DiscMeta>(&src) {
                return Ok(m);
            }
        }
    }

    let meta = musicbrainz(disc)
        .or_else(|e1| gnudb(disc).map_err(|e2| anyhow!("musicbrainz: {e1:#}; gnudb: {e2:#}")))?;

    if let Some(p) = cache_path(&disc.disc_id) {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(&meta) {
            let _ = std::fs::write(&p, json);
        }
    }
    Ok(meta)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .user_agent(concat!(
            "spndl/",
            env!("CARGO_PKG_VERSION"),
            " (terminal CD player)"
        ))
        .build()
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

fn musicbrainz(disc: &DiscInfo) -> Result<DiscMeta> {
    let url = format!(
        "https://musicbrainz.org/ws/2/discid/{}?fmt=json&inc=artist-credits+recordings",
        disc.disc_id
    );
    let v: serde_json::Value = agent().get(&url).call()?.into_json()?;

    let releases = v["releases"]
        .as_array()
        .context("no releases in response")?;
    let release = releases
        .first()
        .context("disc id not found on MusicBrainz")?;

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
        .context("release has no media")?;

    let mut tracks: Vec<(u64, TrackMeta)> = medium["tracks"]
        .as_array()
        .context("medium has no tracks")?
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
        bail!("no track list on MusicBrainz");
    }

    Ok(DiscMeta {
        artist: album_artist,
        album,
        year,
        tracks,
        source: "musicbrainz".into(),
    })
}

// ---------------------------------------------------------------------------
// gnudb (classic CDDB protocol over HTTP)
// ---------------------------------------------------------------------------

fn gnudb(disc: &DiscInfo) -> Result<DiscMeta> {
    const BASE: &str = "http://gnudb.gnudb.org/~cddb/cddb.cgi";
    const HELLO: &str = "hello=spndl+localhost+spndl+0.1&proto=6";

    let n = disc.tracks.len();
    let offsets: Vec<String> = disc
        .tracks
        .iter()
        .map(|t| (t.start_lba + LBA_OFFSET).to_string())
        .collect();
    let total_secs = (disc.lead_out_lba + LBA_OFFSET) / 75;

    let query_url = format!(
        "{BASE}?cmd=cddb+query+{:08x}+{}+{}+{}&{HELLO}",
        disc.cddb_id,
        n,
        offsets.join("+"),
        total_secs
    );
    let body = agent().get(&query_url).call()?.into_string()?;
    let mut lines = body.lines();
    let first = lines.next().context("empty gnudb response")?;
    let code = first.split_whitespace().next().unwrap_or("");
    let (genre, id) = match code {
        "200" => {
            let mut w = first.split_whitespace().skip(1);
            (
                w.next().context("bad gnudb 200")?.to_string(),
                w.next().context("bad gnudb 200")?.to_string(),
            )
        }
        "210" | "211" => {
            let m = lines.next().context("gnudb multi-match but no entries")?;
            let mut w = m.split_whitespace();
            (
                w.next().context("bad gnudb match")?.to_string(),
                w.next().context("bad gnudb match")?.to_string(),
            )
        }
        _ => bail!("gnudb: no match ({first})"),
    };

    let read_url = format!("{BASE}?cmd=cddb+read+{genre}+{id}&{HELLO}");
    let body = agent().get(&read_url).call()?.into_string()?;

    let mut dtitle = String::new();
    let mut year = None;
    let mut titles: Vec<(u32, String)> = Vec::new();
    for line in body.lines() {
        if let Some(v) = line.strip_prefix("DTITLE=") {
            dtitle.push_str(v.trim_end());
        } else if let Some(v) = line.strip_prefix("DYEAR=") {
            let v = v.trim();
            if !v.is_empty() {
                year = Some(v.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("TTITLE") {
            if let Some((num, v)) = rest.split_once('=') {
                if let Ok(i) = num.parse::<u32>() {
                    match titles.iter_mut().find(|(n, _)| *n == i) {
                        Some((_, t)) => t.push_str(v.trim_end()),
                        None => titles.push((i, v.trim_end().to_string())),
                    }
                }
            }
        }
    }
    if titles.is_empty() {
        bail!("gnudb read returned no titles");
    }
    titles.sort_by_key(|(n, _)| *n);

    let (artist, album) = match dtitle.split_once(" / ") {
        Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
        None => ("Unknown Artist".into(), dtitle.trim().to_string()),
    };

    Ok(DiscMeta {
        artist,
        album,
        year,
        tracks: titles
            .into_iter()
            .map(|(_, title)| TrackMeta {
                title,
                artist: None,
            })
            .collect(),
        source: "gnudb".into(),
    })
}
