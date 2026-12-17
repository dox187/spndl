//! Shared HTTP helpers. One place builds the `ureq` agent (timeout and
//! User-Agent with the repository URL, which LRCLIB and MusicBrainz ask for),
//! and offers JSON, text and bounded-bytes GETs whose query parameters are
//! encoded by ureq's `.query()`.
//!
//! Every request to musicbrainz.org, from any thread (disc lookup, cover
//! search, `--disc-id`, cache migration), is spaced by at least
//! [`MUSICBRAINZ_INTERVAL`] process-wide, as MusicBrainz asks.

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Why a request failed. Kept free of `ureq` types so callers and tests do not
/// depend on the HTTP library.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetError {
    /// The server answered with an HTTP error status (404, 503, ...).
    Status(u16),
    /// The request never completed: DNS, connect, TLS, timeout.
    Transport(String),
    /// The answer arrived but its body was unreadable, not the expected format,
    /// or larger than allowed.
    Body(String),
}

impl NetError {
    pub fn is_not_found(&self) -> bool {
        matches!(self, NetError::Status(404))
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Status(code) => write!(f, "HTTP {code}"),
            NetError::Transport(m) => f.write_str(m),
            NetError::Body(m) => write!(f, "bad response: {m}"),
        }
    }
}

impl std::error::Error for NetError {}

impl From<ureq::Error> for NetError {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::Status(code, _) => NetError::Status(code),
            ureq::Error::Transport(t) => NetError::Transport(t.to_string()),
        }
    }
}

/// The User-Agent string sent with every request.
pub const USER_AGENT: &str = concat!(
    "spndl/",
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);

/// Timeout of a request when the caller does not choose one.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Minimum spacing of requests to musicbrainz.org.
pub const MUSICBRAINZ_INTERVAL: Duration = Duration::from_secs(1);

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(timeout)
        .user_agent(USER_AGENT)
        .build()
}

/// Whether `url` points at musicbrainz.org or one of its subdomains.
fn is_musicbrainz(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    host == "musicbrainz.org" || host.ends_with(".musicbrainz.org")
}

/// How long to wait before the next MusicBrainz request, given when the
/// previous one started.
fn throttle_wait(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |prev| {
        MUSICBRAINZ_INTERVAL.saturating_sub(now.saturating_duration_since(prev))
    })
}

/// When the last MusicBrainz request started.
static MB_LAST: Mutex<Option<Instant>> = Mutex::new(None);

/// Sleep until at least [`MUSICBRAINZ_INTERVAL`] has passed since the previous
/// MusicBrainz request, then record this one. The lock is held while sleeping,
/// so concurrent callers queue up behind each other.
fn musicbrainz_throttle() {
    let mut last = MB_LAST.lock().unwrap_or_else(|e| e.into_inner());
    let wait = throttle_wait(*last, Instant::now());
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
    *last = Some(Instant::now());
}

fn get(url: &str, query: &[(&str, &str)], timeout: Duration) -> Result<ureq::Response, NetError> {
    if is_musicbrainz(url) {
        musicbrainz_throttle();
    }
    let mut req = agent(timeout).get(url);
    for (k, v) in query {
        req = req.query(k, v);
    }
    Ok(req.call()?)
}

/// GET `url` with the given query parameters (encoded by ureq) and parse the
/// body as JSON, with [`DEFAULT_TIMEOUT`].
pub fn get_json(url: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, NetError> {
    get_json_timeout(url, query, DEFAULT_TIMEOUT)
}

/// [`get_json`] with an explicit timeout.
pub fn get_json_timeout(
    url: &str,
    query: &[(&str, &str)],
    timeout: Duration,
) -> Result<serde_json::Value, NetError> {
    get(url, query, timeout)?
        .into_json()
        .map_err(|e| NetError::Body(e.to_string()))
}

/// GET `url` and return the body as text, with [`DEFAULT_TIMEOUT`].
pub fn get_text(url: &str, query: &[(&str, &str)]) -> Result<String, NetError> {
    get(url, query, DEFAULT_TIMEOUT)?
        .into_string()
        .map_err(|e| NetError::Body(e.to_string()))
}

/// GET `url` and return the body bytes. A body larger than `max_bytes` is an
/// error (`NetError::Body`), never a truncated success.
pub fn get_bytes(url: &str, max_bytes: usize, timeout: Duration) -> Result<Vec<u8>, NetError> {
    read_limited(get(url, &[], timeout)?.into_reader(), max_bytes)
}

fn read_limited(reader: impl Read, max_bytes: usize) -> Result<Vec<u8>, NetError> {
    let mut buf = Vec::new();
    reader
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| NetError::Body(e.to_string()))?;
    if buf.len() > max_bytes {
        return Err(NetError::Body(format!("larger than {max_bytes} bytes")));
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_names_the_repository() {
        assert!(USER_AGENT.starts_with("spndl/"));
        assert!(USER_AGENT.contains("https://github.com/"));
    }

    #[test]
    fn read_limited_accepts_up_to_the_limit() {
        assert_eq!(read_limited(&b"abcd"[..], 4).unwrap(), b"abcd");
        assert!(matches!(
            read_limited(&b"abcde"[..], 4),
            Err(NetError::Body(_))
        ));
    }

    #[test]
    fn musicbrainz_urls_are_recognised_by_host() {
        assert!(is_musicbrainz("https://musicbrainz.org/ws/2/discid/x"));
        assert!(is_musicbrainz("https://MusicBrainz.org:443/ws/2"));
        assert!(is_musicbrainz("http://beta.musicbrainz.org/ws/2?x=1"));
        assert!(!is_musicbrainz("https://coverartarchive.org/release/x"));
        assert!(!is_musicbrainz(
            "https://lrclib.net/api/get?q=musicbrainz.org"
        ));
        assert!(!is_musicbrainz("https://notmusicbrainz.org/"));
        assert!(!is_musicbrainz("https://musicbrainz.org.evil.example/"));
    }

    #[test]
    fn throttle_waits_out_the_rest_of_the_interval() {
        let now = Instant::now();
        assert_eq!(throttle_wait(None, now), Duration::ZERO);
        let prev = now - Duration::from_millis(300);
        assert_eq!(throttle_wait(Some(prev), now), Duration::from_millis(700));
        let old = now - Duration::from_secs(5);
        assert_eq!(throttle_wait(Some(old), now), Duration::ZERO);
    }

    #[test]
    fn not_found_is_only_404() {
        assert!(NetError::Status(404).is_not_found());
        assert!(!NetError::Status(503).is_not_found());
        assert!(!NetError::Transport("x".into()).is_not_found());
    }
}
