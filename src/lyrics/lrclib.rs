//! LRCLIB client (L2): a pure scoring part and a thin HTTP layer on `crate::net`.
//!
//! The lookup logic lives in [`fetch_with`], which takes the HTTP getter as a
//! parameter so the whole flow (`/api/get`, `/api/search`, the cleaned-title
//! retry) is tested on fixed JSON without a network.

use serde::Deserialize;
use serde_json::Value;

use super::{Fetched, LyricsQuery, RawLyrics};
use crate::net::NetError;

pub const BASE_URL: &str = "https://lrclib.net";

/// A timed text whose length differs from the CD track by more than this is
/// downgraded to plain text.
pub const MAX_TRUSTED_DIFF_SECS: f64 = 7.0;

/// `/api/get` results are only accepted when the length is within this many
/// seconds of the CD track (the server applies the same tolerance).
const GET_TOLERANCE_SECS: f64 = 2.0;

/// Search candidates whose length differs by more than this are rejected
/// outright: with a gap this big it is a different recording.
const MAX_ACCEPT_DIFF_SECS: f64 = 20.0;

/// How many search results are looked at.
const SEARCH_LIMIT: usize = 20;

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
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    for ch in s.chars() {
        if ch == '&' {
            // "Simon & Garfunkel" == "Simon and Garfunkel"
            if !out.is_empty() && pending_space {
                out.push(' ');
            }
            out.push_str("and");
            pending_space = true;
        } else if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.extend(ch.to_lowercase());
        } else {
            // Apostrophes join ("don't" -> "dont"); everything else separates.
            if ch != '\'' && ch != '\u{2019}' {
                pending_space = true;
            }
        }
    }
    out
}

/// Remove bracketed suffixes: "Song (Remastered 2011)" -> "Song". Also drops a
/// trailing " - Remastered 2011" / " - Live" style dash suffix. Returns the
/// input unchanged (trimmed) when stripping would leave nothing.
pub fn clean_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    let mut depth = 0usize;
    for ch in title.chars() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let mut cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(i) = cleaned.rfind(" - ") {
        let tail = cleaned[i + 3..].to_lowercase();
        const MARKERS: [&str; 9] = [
            "remaster", "live", "version", "mono", "stereo", "edit", "mix", "demo", "radio",
        ];
        if MARKERS.iter().any(|m| tail.contains(m)) {
            cleaned.truncate(i);
        }
    }
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() {
        title.trim().to_string()
    } else {
        cleaned
    }
}

/// Score of `c` for `query` (higher is better, negative = reject): title and
/// artist match, length difference, bonus for `synced_lyrics`.
pub fn score(query: &LyricsQuery, c: &Candidate) -> f64 {
    // Title: exact (normalized) 40, equal once bracketed suffixes are gone 35.
    let qt = normalize(&query.title);
    let ct = normalize(&c.track_name);
    if qt.is_empty() || ct.is_empty() {
        return -1.0;
    }
    let title = if qt == ct {
        40.0
    } else if normalize(&clean_title(&query.title)) == normalize(&clean_title(&c.track_name)) {
        35.0
    } else {
        return -1.0;
    };

    // Artist: equal 30, one contains the other ("The Who" / "Who") 20.
    let qa = normalize(&query.artist);
    let ca = normalize(&c.artist_name);
    let artist = if qa.is_empty() || ca.is_empty() {
        // Nothing to compare (compilation without artist): neutral.
        10.0
    } else if qa == ca {
        30.0
    } else if padded(&qa).contains(&padded(&ca)) || padded(&ca).contains(&padded(&qa)) {
        20.0
    } else {
        return -1.0;
    };

    // Length: 20 for an exact match, falling by 2 per second; unknown = 5.
    let length = match (c.duration, query.duration_secs) {
        (Some(d), q) if q > 0 => {
            let diff = (d - f64::from(q)).abs();
            if diff > MAX_ACCEPT_DIFF_SECS {
                return -1.0;
            }
            20.0 - diff * 2.0
        }
        _ => 5.0,
    };

    let synced = if has_text(&c.synced_lyrics) {
        10.0
    } else {
        0.0
    };
    title + artist + length + synced
}

/// Surround with spaces so word-boundary containment works on normalized text.
fn padded(s: &str) -> String {
    format!(" {s} ")
}

fn has_text(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|t| !t.trim().is_empty())
}

/// Best acceptable candidate for `query`, or `None`. Ties keep the earlier one.
pub fn pick<'a>(query: &LyricsQuery, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    let mut best: Option<(&Candidate, f64)> = None;
    for c in candidates {
        let s = score(query, c);
        if s >= 0.0 && best.is_none_or(|(_, b)| s > b) {
            best = Some((c, s));
        }
    }
    best.map(|(c, _)| c)
}

/// Convert a chosen candidate into `Fetched`, applying the instrumental flag
/// and the >7 s timing downgrade.
pub fn to_fetched(query: &LyricsQuery, c: &Candidate) -> Fetched {
    if c.instrumental {
        return Fetched::Instrumental;
    }
    let synced = c
        .synced_lyrics
        .as_ref()
        .filter(|s| !s.trim().is_empty())
        .cloned();
    let plain = c
        .plain_lyrics
        .as_ref()
        .filter(|s| !s.trim().is_empty())
        .cloned();
    if synced.is_none() && plain.is_none() {
        return Fetched::NotFound;
    }
    let timing_untrusted = synced.is_some()
        && query.duration_secs > 0
        && c.duration
            .is_some_and(|d| (d - f64::from(query.duration_secs)).abs() > MAX_TRUSTED_DIFF_SECS);
    Fetched::Found(RawLyrics {
        synced,
        plain,
        source_id: c.id,
        timing_untrusted,
    })
}

/// Parse a `/api/search` answer (a JSON array). Records that do not parse are
/// skipped; anything that is not an array gives an empty list.
pub fn parse_candidates(v: &Value) -> Vec<Candidate> {
    v.as_array()
        .map(|a| {
            a.iter()
                .take(SEARCH_LIMIT)
                .filter_map(|e| serde_json::from_value(e.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// HTTP getter used by the lookup: `(url, query_params) -> JSON`.
pub type Getter<'a> = dyn FnMut(&str, &[(&str, &str)]) -> Result<Value, NetError> + 'a;

/// Full lookup: `/api/get`, then `/api/search`, then a search with the cleaned
/// title. Network errors other than 404 are returned as `Err`.
pub fn fetch(query: &LyricsQuery) -> Result<Fetched, NetError> {
    fetch_with(query, &mut crate::net::get_json)
}

/// [`fetch`] with the HTTP getter injected: `get(url, query_params)`.
pub fn fetch_with(query: &LyricsQuery, get: &mut Getter) -> Result<Fetched, NetError> {
    // 1. Exact lookup with the TOC length.
    let duration = query.duration_secs.to_string();
    let mut params = vec![
        ("artist_name", query.artist.as_str()),
        ("track_name", query.title.as_str()),
    ];
    if !query.album.is_empty() {
        params.push(("album_name", query.album.as_str()));
    }
    params.push(("duration", duration.as_str()));
    match get(&format!("{BASE_URL}/api/get"), &params) {
        Ok(v) => {
            let c: Candidate =
                serde_json::from_value(v).map_err(|e| NetError::Body(e.to_string()))?;
            let near = match c.duration {
                Some(d) if query.duration_secs > 0 => {
                    (d - f64::from(query.duration_secs)).abs() <= GET_TOLERANCE_SECS
                }
                _ => true,
            };
            if near {
                match to_fetched(query, &c) {
                    Fetched::NotFound => {}
                    other => return Ok(other),
                }
            }
        }
        Err(e) if e.is_not_found() => {}
        Err(e) => return Err(e),
    }

    // 2. Search by artist + title, scored by us.
    if let Some(f) = search(query, &query.title, get)? {
        return Ok(f);
    }

    // 3. Once more with the title stripped of "(Remastered 2011)" and the like.
    let cleaned = clean_title(&query.title);
    if cleaned != query.title {
        if let Some(f) = search(query, &cleaned, get)? {
            return Ok(f);
        }
    }
    Ok(Fetched::NotFound)
}

fn search(query: &LyricsQuery, title: &str, get: &mut Getter) -> Result<Option<Fetched>, NetError> {
    let params = [
        ("artist_name", query.artist.as_str()),
        ("track_name", title),
    ];
    let v = match get(&format!("{BASE_URL}/api/search"), &params) {
        Ok(v) => v,
        Err(e) if e.is_not_found() => return Ok(None),
        Err(e) => return Err(e),
    };
    let candidates = parse_candidates(&v);
    // A candidate without any text carries nothing; try the next best one.
    let mut usable: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| score(query, c) >= 0.0)
        .collect();
    usable.sort_by(|a, b| {
        score(query, b)
            .partial_cmp(&score(query, a))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for c in usable {
        match to_fetched(query, c) {
            Fetched::NotFound => continue,
            other => return Ok(Some(other)),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn q(artist: &str, title: &str, secs: u32) -> LyricsQuery {
        LyricsQuery {
            artist: artist.into(),
            title: title.into(),
            album: "Some Album".into(),
            duration_secs: secs,
        }
    }

    fn cand(title: &str, artist: &str, dur: f64, synced: bool) -> Candidate {
        Candidate {
            id: Some(1),
            track_name: title.into(),
            artist_name: artist.into(),
            album_name: String::new(),
            duration: Some(dur),
            instrumental: false,
            plain_lyrics: Some("la la".into()),
            synced_lyrics: synced.then(|| "[00:01.00] la la".to_string()),
        }
    }

    #[test]
    fn normalize_lowercases_strips_and_collapses() {
        assert_eq!(normalize("  Hello,   WORLD! "), "hello world");
        assert_eq!(normalize("Don't Stop"), "dont stop");
        assert_eq!(normalize("AC/DC"), "ac dc");
        assert_eq!(normalize("Simon & Garfunkel"), "simon and garfunkel");
        assert_eq!(normalize("Beyoncé"), "beyoncé");
        assert_eq!(normalize("!!!"), "");
    }

    #[test]
    fn clean_title_strips_bracketed_suffixes() {
        assert_eq!(clean_title("Song (Remastered 2011)"), "Song");
        assert_eq!(clean_title("Song [Live]"), "Song");
        assert_eq!(clean_title("Song (feat. X) [Live at Y]"), "Song");
        assert_eq!(clean_title("Song - Remastered 2011"), "Song");
        assert_eq!(clean_title("Song - 2011 Remaster"), "Song");
        assert_eq!(clean_title("Plain"), "Plain");
        assert_eq!(clean_title("Rock - Roll"), "Rock - Roll");
        assert_eq!(clean_title("(Intro)"), "(Intro)");
    }

    #[test]
    fn score_rejects_other_titles_and_artists() {
        let query = q("The Band", "Song", 200);
        assert!(score(&query, &cand("Song", "The Band", 200.0, true)) > 0.0);
        assert!(score(&query, &cand("Other", "The Band", 200.0, true)) < 0.0);
        assert!(score(&query, &cand("Song", "Someone Else", 200.0, true)) < 0.0);
        // Far too long: another recording.
        assert!(score(&query, &cand("Song", "The Band", 260.0, true)) < 0.0);
    }

    #[test]
    fn score_prefers_exact_title_closer_length_and_synced() {
        let query = q("The Band", "Song", 200);
        let exact = score(&query, &cand("Song", "The Band", 200.0, false));
        let remaster = score(&query, &cand("Song (Remastered)", "The Band", 200.0, false));
        assert!(exact > remaster && remaster > 0.0);
        let near = score(&query, &cand("Song", "The Band", 201.0, false));
        let far = score(&query, &cand("Song", "The Band", 208.0, false));
        assert!(exact > near && near > far);
        let synced = score(&query, &cand("Song", "The Band", 201.0, true));
        assert!(synced > near);
        // Artist containment is weaker than equality.
        let partial = score(&query, &cand("Song", "Band", 200.0, false));
        assert!(partial > 0.0 && partial < exact);
    }

    #[test]
    fn pick_chooses_best_by_length_among_search_results() {
        let query = q("The Band", "Song", 219);
        let list = vec![
            cand("Song", "The Band", 254.0, true),
            cand("Song", "The Band", 218.0, true),
            cand("Song", "The Band", 215.0, true),
            cand("Different", "The Band", 219.0, true),
        ];
        let best = pick(&query, &list).unwrap();
        assert_eq!(best.duration, Some(218.0));
        assert!(pick(&query, &[]).is_none());
        assert!(pick(&query, &[cand("Nope", "Nobody", 219.0, true)]).is_none());
    }

    #[test]
    fn to_fetched_flags_instrumental_and_trust() {
        let query = q("The Band", "Song", 200);
        let mut c = cand("Song", "The Band", 200.0, true);
        match to_fetched(&query, &c) {
            Fetched::Found(r) => {
                assert!(!r.timing_untrusted);
                assert_eq!(r.source_id, Some(1));
                assert!(r.synced.is_some() && r.plain.is_some());
            }
            other => panic!("{other:?}"),
        }
        // 7 s exactly is still trusted, 8 s is not.
        c.duration = Some(207.0);
        assert!(matches!(to_fetched(&query, &c), Fetched::Found(r) if !r.timing_untrusted));
        c.duration = Some(208.0);
        assert!(matches!(to_fetched(&query, &c), Fetched::Found(r) if r.timing_untrusted));
        // Plain-only text has nothing to distrust.
        c.synced_lyrics = None;
        assert!(matches!(to_fetched(&query, &c), Fetched::Found(r) if !r.timing_untrusted));
        c.plain_lyrics = Some("  ".into());
        assert_eq!(to_fetched(&query, &c), Fetched::NotFound);
        c.instrumental = true;
        assert_eq!(to_fetched(&query, &c), Fetched::Instrumental);
    }

    #[test]
    fn candidate_parses_real_shaped_json() {
        let v = json!({
            "id": 3396226, "name": "Song", "trackName": "Song", "artistName": "The Band",
            "albumName": "Album", "duration": 218.0, "instrumental": false,
            "hasWordSync": false, "plainLyrics": "a\nb",
            "syncedLyrics": "[00:16.64] a\n[00:20.00] b", "lyricsfile": null
        });
        let c: Candidate = serde_json::from_value(v).unwrap();
        assert_eq!(c.id, Some(3396226));
        assert_eq!(c.track_name, "Song");
        assert_eq!(c.duration, Some(218.0));
        assert!(!c.instrumental);
        assert!(c.synced_lyrics.unwrap().starts_with("[00:16.64]"));
        // Missing fields default.
        let c: Candidate = serde_json::from_value(json!({})).unwrap();
        assert!(c.track_name.is_empty() && c.duration.is_none());
    }

    #[test]
    fn parse_candidates_skips_junk_and_caps() {
        let v = json!([{"trackName": "A"}, 5, {"trackName": "B"}]);
        let c = parse_candidates(&v);
        assert_eq!(c.len(), 2);
        assert!(parse_candidates(&json!({"a": 1})).is_empty());
        let many: Vec<Value> = (0..30).map(|_| json!({"trackName": "x"})).collect();
        assert_eq!(parse_candidates(&Value::Array(many)).len(), SEARCH_LIMIT);
    }

    fn record(title: &str, dur: f64, instrumental: bool) -> Value {
        json!({
            "id": 7, "trackName": title, "artistName": "The Band", "albumName": "A",
            "duration": dur, "instrumental": instrumental,
            "plainLyrics": if instrumental { Value::Null } else { json!("la") },
            "syncedLyrics": if instrumental { Value::Null } else { json!("[00:01.00] la") },
        })
    }

    /// Scripted getter: records every call and answers by URL path.
    struct Script {
        calls: Vec<(String, Vec<(String, String)>)>,
        get: Result<Value, NetError>,
        searches: Vec<Result<Value, NetError>>,
    }

    impl Script {
        fn run(&mut self, query: &LyricsQuery) -> Result<Fetched, NetError> {
            let mut searches = std::mem::take(&mut self.searches).into_iter();
            let get_answer = self.get.clone();
            let calls = &mut self.calls;
            let mut getter = |url: &str, p: &[(&str, &str)]| {
                calls.push((
                    url.to_string(),
                    p.iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ));
                if url.ends_with("/api/get") {
                    get_answer.clone()
                } else {
                    searches.next().unwrap_or(Err(NetError::Status(404)))
                }
            };
            fetch_with(query, &mut getter)
        }
    }

    fn script(get: Result<Value, NetError>, searches: Vec<Result<Value, NetError>>) -> Script {
        Script {
            calls: vec![],
            get,
            searches,
        }
    }

    #[test]
    fn fetch_get_hit_sends_expected_params() {
        let query = q("The Band", "Song", 219);
        let mut s = script(Ok(record("Song", 218.0, false)), vec![]);
        let r = s.run(&query).unwrap();
        assert!(matches!(r, Fetched::Found(_)));
        assert_eq!(s.calls.len(), 1);
        let (url, params) = &s.calls[0];
        assert_eq!(url, "https://lrclib.net/api/get");
        let p = |k: &str| params.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(p("artist_name"), Some("The Band"));
        assert_eq!(p("track_name"), Some("Song"));
        assert_eq!(p("album_name"), Some("Some Album"));
        assert_eq!(p("duration"), Some("219"));
    }

    #[test]
    fn fetch_omits_empty_album() {
        let mut query = q("The Band", "Song", 219);
        query.album.clear();
        let mut s = script(Ok(record("Song", 219.0, false)), vec![]);
        s.run(&query).unwrap();
        assert!(s.calls[0].1.iter().all(|(k, _)| k != "album_name"));
    }

    #[test]
    fn fetch_get_instrumental() {
        let query = q("The Band", "Song", 219);
        let mut s = script(Ok(record("Song", 219.0, true)), vec![]);
        assert_eq!(s.run(&query).unwrap(), Fetched::Instrumental);
    }

    #[test]
    fn fetch_falls_back_to_search_on_404() {
        let query = q("The Band", "Song", 228);
        let results = json!([record("Song", 254.0, false), record("Song", 229.0, false)]);
        let mut s = script(Err(NetError::Status(404)), vec![Ok(results)]);
        match s.run(&query).unwrap() {
            Fetched::Found(r) => assert!(!r.timing_untrusted),
            other => panic!("{other:?}"),
        }
        assert_eq!(s.calls.len(), 2);
        assert!(s.calls[1].0.ends_with("/api/search"));
        // The search carries artist and title but no length.
        assert!(s.calls[1]
            .1
            .iter()
            .any(|(k, v)| k == "track_name" && v == "Song"));
    }

    #[test]
    fn fetch_get_with_wrong_length_goes_to_search() {
        let query = q("The Band", "Song", 219);
        let results = json!([record("Song", 219.0, false)]);
        let mut s = script(Ok(record("Song", 230.0, false)), vec![Ok(results)]);
        assert!(matches!(s.run(&query).unwrap(), Fetched::Found(_)));
        assert_eq!(s.calls.len(), 2);
    }

    #[test]
    fn fetch_downgrades_timing_when_best_differs_over_7s() {
        let query = q("The Band", "Song", 200);
        let results = json!([record("Song", 212.0, false)]);
        let mut s = script(Err(NetError::Status(404)), vec![Ok(results)]);
        match s.run(&query).unwrap() {
            Fetched::Found(r) => {
                assert!(r.timing_untrusted);
                let l = r.into_lyrics(0, "lrclib").unwrap();
                assert!(!l.synced, "must fall back to plain text");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn fetch_retries_search_with_cleaned_title() {
        let query = q("The Band", "Song (Remastered 2011)", 200);
        let results = json!([record("Song", 200.0, false)]);
        let mut s = script(Err(NetError::Status(404)), vec![Ok(json!([])), Ok(results)]);
        assert!(matches!(s.run(&query).unwrap(), Fetched::Found(_)));
        assert_eq!(s.calls.len(), 3);
        assert!(s.calls[2]
            .1
            .iter()
            .any(|(k, v)| k == "track_name" && v == "Song"));
    }

    #[test]
    fn fetch_not_found_when_nothing_matches() {
        let query = q("The Band", "Song", 200);
        let mut s = script(
            Err(NetError::Status(404)),
            vec![Ok(json!([record("Other", 200.0, false)]))],
        );
        assert_eq!(s.run(&query).unwrap(), Fetched::NotFound);
        // No cleaned retry when the title has nothing to clean.
        assert_eq!(s.calls.len(), 2);
    }

    #[test]
    fn fetch_returns_network_errors() {
        let query = q("The Band", "Song", 200);
        let mut s = script(Err(NetError::Transport("down".into())), vec![]);
        assert_eq!(s.run(&query), Err(NetError::Transport("down".into())));
        let mut s = script(Err(NetError::Status(404)), vec![Err(NetError::Status(503))]);
        assert_eq!(s.run(&query), Err(NetError::Status(503)));
        // A body that is not a record is an error, not "not found".
        let mut s = script(Ok(json!("garbage")), vec![]);
        assert!(matches!(s.run(&query), Err(NetError::Body(_))));
    }
}
