//! LRCLIB client (L2): a pure scoring part and a thin HTTP layer on `crate::net`.

use serde::Deserialize;

use super::{Fetched, LyricsQuery};
use crate::net::NetError;

pub const BASE_URL: &str = "https://lrclib.net";

/// A timed text whose length differs from the CD track by more than this is
/// downgraded to plain text.
pub const MAX_TRUSTED_DIFF_SECS: f64 = 7.0;

/// One record of an LRCLIB response (`/api/get` returns one, `/api/search` a
/// list). Field names follow the API.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub track_name: String,
    #[serde(default)]
    pub artist_name: String,
    #[serde(default)]
    pub album_name: String,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(default)]
    pub plain_lyrics: Option<String>,
    #[serde(default)]
    pub synced_lyrics: Option<String>,
}

/// Lowercase, strip punctuation and collapse spaces, for title/artist matching.
pub fn normalize(s: &str) -> String {
    s.to_string()
}

/// Remove bracketed suffixes: "Song (Remastered 2011)" -> "Song".
pub fn clean_title(title: &str) -> String {
    title.to_string()
}

/// Score of `c` for `query` (higher is better, negative = reject): title and
/// artist match, length difference, bonus for `synced_lyrics`.
pub fn score(_query: &LyricsQuery, _c: &Candidate) -> f64 {
    0.0
}

/// Best acceptable candidate for `query`, or `None`.
pub fn pick<'a>(_query: &LyricsQuery, _candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    None
}

/// Convert a chosen candidate into `Fetched`, applying the instrumental flag
/// and the >7 s timing downgrade.
pub fn to_fetched(_query: &LyricsQuery, _c: &Candidate) -> Fetched {
    Fetched::NotFound
}

/// Full lookup: `/api/get`, then `/api/search`, then a search with the cleaned
/// title. Network errors other than 404 are returned as `Err`.
pub fn fetch(_query: &LyricsQuery) -> Result<Fetched, NetError> {
    Ok(Fetched::NotFound)
}
