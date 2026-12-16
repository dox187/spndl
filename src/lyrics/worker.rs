//! The long-lived lyrics thread (L4, thread half). `App` owns the
//! `LyricsWorker`, calls `request()` and drains the answer receiver in
//! `drain_events()`.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{SystemTime, UNIX_EPOCH};

use super::cache::{self, Cached};
use super::{lrclib, Fetched, LyricsAnswer, LyricsQuery, LyricsRequest, LyricsState, RawLyrics};
use crate::net::NetError;

/// Handle to the lyrics thread. Dropping it ends the thread.
pub struct LyricsWorker {
    tx: Sender<LyricsRequest>,
}

impl LyricsWorker {
    /// Queue a request. The thread drains the queue and works only the newest.
    pub fn request(&self, req: LyricsRequest) {
        let _ = self.tx.send(req);
    }
}

/// Spawn the thread. Answers are sent on `answers`.
pub fn spawn(answers: Sender<LyricsAnswer>) -> LyricsWorker {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("lyrics".into())
        .spawn(move || run(rx, answers, resolve_real))
        .ok();
    LyricsWorker { tx }
}

/// Thread body, generic over the resolver so the "newest request wins" logic
/// is testable without network: block for one request, drain the rest, keep
/// the newest, resolve it, send the answer.
pub fn run(
    rx: Receiver<LyricsRequest>,
    answers: Sender<LyricsAnswer>,
    mut resolve: impl FnMut(&LyricsRequest) -> LyricsState,
) {
    while let Ok(mut req) = rx.recv() {
        while let Ok(newer) = rx.try_recv() {
            req = newer;
        }
        let state = resolve(&req);
        if answers
            .send(LyricsAnswer {
                key: req.key,
                state,
            })
            .is_err()
        {
            break;
        }
    }
}

/// Source label stored in `Lyrics::source`.
const SOURCE: &str = "lrclib";

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The real resolver: demo -> `demo::lyrics`, no query -> `NoMeta`, else cache,
/// then LRCLIB, storing the result in the cache. Never called in tests.
pub fn resolve_real(req: &LyricsRequest) -> LyricsState {
    if req.demo {
        return crate::demo::lyrics(req.key.track);
    }
    resolve_with(
        req,
        crate::cache::root().as_deref(),
        now_unix(),
        lrclib::fetch,
    )
}

/// The resolver with its environment injected (cache root, clock, network), so
/// the order and the caching rules are testable offline. Demo requests are
/// handled by the caller.
fn resolve_with(
    req: &LyricsRequest,
    root: Option<&Path>,
    now: u64,
    fetch: impl FnOnce(&LyricsQuery) -> Result<Fetched, NetError>,
) -> LyricsState {
    let Some(q) = req.query.as_ref() else {
        return LyricsState::NoMeta;
    };
    let disc = req.key.disc_id.as_str();
    if let Some(root) = root {
        match cache::load_in(root, disc, req.track_no, q, now) {
            Some(Cached::Hit { raw, offset_ms }) => return ready(raw, offset_ms),
            Some(Cached::NotFound) => return LyricsState::NotFound,
            Some(Cached::Instrumental) => return LyricsState::Instrumental,
            None => {}
        }
    }
    match fetch(q) {
        Ok(Fetched::Found(raw)) => {
            if let Some(root) = root {
                cache::store_hit_in(root, disc, req.track_no, q, &raw);
            }
            ready(raw, 0)
        }
        Ok(Fetched::Instrumental) => {
            if let Some(root) = root {
                cache::store_negative_in(root, disc, req.track_no, q, true, now);
            }
            LyricsState::Instrumental
        }
        Ok(Fetched::NotFound) => {
            if let Some(root) = root {
                cache::store_negative_in(root, disc, req.track_no, q, false, now);
            }
            LyricsState::NotFound
        }
        // Network trouble is transient: never cached.
        Err(e) => LyricsState::Error(e.to_string()),
    }
}

fn ready(raw: RawLyrics, offset_ms: i32) -> LyricsState {
    match raw.into_lyrics(offset_ms, SOURCE) {
        Some(l) => LyricsState::Ready(l),
        None => LyricsState::NotFound,
    }
}

/// Persist the track's own offset in its cache entry (the `[` `]` keys).
pub fn set_track_offset(disc_id: &str, track_no: u32, offset_ms: i32) {
    if let Some(root) = crate::cache::root() {
        cache::set_offset_in(&root, disc_id, track_no, offset_ms);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::LyricsKey;
    use std::cell::Cell;

    fn query() -> LyricsQuery {
        LyricsQuery {
            artist: "A".into(),
            title: "T".into(),
            album: String::new(),
            duration_secs: 200,
        }
    }

    fn req(track: usize, query: Option<LyricsQuery>, demo: bool) -> LyricsRequest {
        LyricsRequest {
            key: LyricsKey {
                disc_id: "d".into(),
                track,
            },
            track_no: track as u32 + 1,
            query,
            demo,
        }
    }

    fn plain_raw() -> RawLyrics {
        RawLyrics {
            plain: Some("one\ntwo".into()),
            ..Default::default()
        }
    }

    #[test]
    fn newest_request_wins() {
        let (tx, rx) = mpsc::channel();
        let (atx, arx) = mpsc::channel();
        for i in 0..3 {
            tx.send(req(i, None, false)).unwrap();
        }
        drop(tx);
        let mut log = Vec::new();
        run(rx, atx, |r| {
            log.push(r.key.track);
            LyricsState::NoMeta
        });
        assert_eq!(log, vec![2]);
        let answers: Vec<_> = arx.try_iter().collect();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0].key.track, 2);
        assert_eq!(answers[0].state, LyricsState::NoMeta);
    }

    #[test]
    fn exits_when_answer_receiver_is_gone() {
        let (tx, rx) = mpsc::channel();
        let (atx, arx) = mpsc::channel();
        drop(arx);
        tx.send(req(0, None, false)).unwrap();
        // Would block forever on the still-open `tx` if run() did not exit.
        run(rx, atx, |_| LyricsState::NotFound);
        drop(tx);
    }

    #[test]
    fn spawned_thread_answers_with_key() {
        let (atx, arx) = mpsc::channel();
        let w = spawn(atx);
        w.request(req(3, None, false));
        let a = arx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(a.key.track, 3);
        assert_eq!(a.state, LyricsState::NoMeta);
    }

    #[test]
    fn demo_never_touches_network_or_cache() {
        // A demo request carries a query, yet the answer is the demo's.
        let r = req(0, Some(query()), true);
        assert_eq!(resolve_real(&r), crate::demo::lyrics(0));
    }

    #[test]
    fn no_query_is_no_meta() {
        let r = req(0, None, false);
        let s = resolve_with(&r, None, 0, |_| panic!("no fetch without a query"));
        assert_eq!(s, LyricsState::NoMeta);
    }

    #[test]
    fn found_maps_to_ready_without_cache() {
        let r = req(0, Some(query()), false);
        let s = resolve_with(&r, None, 0, |_| Ok(Fetched::Found(plain_raw())));
        match s {
            LyricsState::Ready(l) => {
                assert_eq!(l.lines.len(), 2);
                assert_eq!(l.source, "lrclib");
                assert_eq!(l.offset_ms, 0);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn found_without_text_is_not_found() {
        let r = req(0, Some(query()), false);
        let s = resolve_with(&r, None, 0, |_| Ok(Fetched::Found(RawLyrics::default())));
        assert_eq!(s, LyricsState::NotFound);
    }

    #[test]
    fn fetch_outcomes_map_straight() {
        let r = req(0, Some(query()), false);
        assert_eq!(
            resolve_with(&r, None, 0, |_| Ok(Fetched::Instrumental)),
            LyricsState::Instrumental
        );
        assert_eq!(
            resolve_with(&r, None, 0, |_| Ok(Fetched::NotFound)),
            LyricsState::NotFound
        );
        match resolve_with(&r, None, 0, |_| Err(NetError::Status(503))) {
            LyricsState::Error(m) => assert!(m.contains("503")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn second_lookup_is_served_from_cache() {
        let dir = std::env::temp_dir().join(format!("spndl-lyrics-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = req(0, Some(query()), false);
        let first = resolve_with(&r, Some(&dir), 1000, |_| Ok(Fetched::Found(plain_raw())));
        assert!(matches!(first, LyricsState::Ready(_)));
        let second = resolve_with(&r, Some(&dir), 1001, |_| panic!("cache must answer"));
        assert_eq!(first, second);
        // A negative result is cached too; an error is not.
        let r2 = req(1, Some(query()), false);
        resolve_with(&r2, Some(&dir), 1000, |_| Ok(Fetched::NotFound));
        let s = resolve_with(&r2, Some(&dir), 1001, |_| panic!("cache must answer"));
        assert_eq!(s, LyricsState::NotFound);
        let r3 = req(2, Some(query()), false);
        resolve_with(&r3, Some(&dir), 1000, |_| Err(NetError::Status(500)));
        let calls = Cell::new(0);
        resolve_with(&r3, Some(&dir), 1001, |_| {
            calls.set(calls.get() + 1);
            Ok(Fetched::NotFound)
        });
        assert_eq!(calls.get(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
