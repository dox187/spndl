//! Shared HTTP helpers. One place builds the `ureq` agent (timeout and
//! User-Agent with the repository URL, which LRCLIB and MusicBrainz ask for),
//! and offers JSON, text and bounded-bytes GETs whose query parameters are
//! encoded by ureq's `.query()`.

// Callers land in later phases (lyrics, cover); drop this allow once they do.
#![allow(dead_code)]

use std::io::Read;
use std::time::Duration;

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

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .user_agent(USER_AGENT)
        .build()
}

fn get(url: &str, query: &[(&str, &str)]) -> Result<ureq::Response, NetError> {
    let mut req = agent().get(url);
    for (k, v) in query {
        req = req.query(k, v);
    }
    Ok(req.call()?)
}

/// GET `url` with the given query parameters (encoded by ureq) and parse the
/// body as JSON.
pub fn get_json(url: &str, query: &[(&str, &str)]) -> Result<serde_json::Value, NetError> {
    get(url, query)?
        .into_json()
        .map_err(|e| NetError::Body(e.to_string()))
}

/// GET `url` and return the body as text.
pub fn get_text(url: &str, query: &[(&str, &str)]) -> Result<String, NetError> {
    get(url, query)?
        .into_string()
        .map_err(|e| NetError::Body(e.to_string()))
}

/// GET `url` and return the body bytes. A body larger than `max_bytes` is an
/// error (`NetError::Body`), never a truncated success.
pub fn get_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, NetError> {
    read_limited(get(url, &[])?.into_reader(), max_bytes)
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
    fn not_found_is_only_404() {
        assert!(NetError::Status(404).is_not_found());
        assert!(!NetError::Status(503).is_not_found());
        assert!(!NetError::Transport("x".into()).is_not_found());
    }
}
