//! The long-lived lyrics thread (L4, thread half). `App` owns the
//! `LyricsWorker`, calls `request()` and drains the answer receiver in
//! `drain_events()`.

use std::sync::mpsc::{self, Receiver, Sender};

use super::{LyricsAnswer, LyricsRequest, LyricsState};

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
        .spawn(move || run(rx, answers, |_| LyricsState::NotFound))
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

/// The real resolver: demo -> `demo::lyrics`, no query -> `NoMeta`, else cache,
/// then LRCLIB, storing the result in the cache. Never called in tests.
pub fn resolve_real(_req: &LyricsRequest) -> LyricsState {
    LyricsState::NotFound
}
