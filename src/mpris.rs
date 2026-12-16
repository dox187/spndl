//! MPRIS (org.mpris.MediaPlayer2) D-Bus interface, so media keys, playerctl,
//! desktop shells and remote controllers can drive spndl. Runs on its own
//! thread; commands flow back to the app over a channel, state is read from
//! the player's shared atomics plus a snapshot the app keeps fresh.
//!
//! If there is no session bus (plain TTY on a server), this fails softly:
//! one status message, feature off.

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::player::{Shared, State, SRC_RATE};

pub const BUS_NAME: &str = "org.mpris.MediaPlayer2.spndl";
const PATH: &str = "/org/mpris/MediaPlayer2";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

#[derive(Debug)]
pub enum MprisCmd {
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// Relative seek in source frames.
    SeekFrames(i64),
    /// Absolute position (frames) within the given 1-based track number.
    SetPosition {
        track_number: u32,
        frames: u64,
    },
    SetVolume(f64),
    SetShuffle(bool),
    /// "None" | "Track" | "Playlist"
    SetLoop(String),
    Quit,
    /// Bus unavailable; carried up so the app can show why once.
    Unavailable(String),
}

/// Snapshot of what's playing, kept current by the app each frame.
#[derive(Clone, Default, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub length_secs: u64,
    pub track_number: Option<u32>,
    pub shuffle: bool,
    pub loop_status: String,
    /// `file://` URL of the cover in the cache, sent as `mpris:artUrl`.
    pub art_url: Option<String>,
}

fn us_to_frames(us: i64) -> i64 {
    (us as i128 * SRC_RATE as i128 / 1_000_000) as i64
}

struct Root {
    tx: Sender<MprisCmd>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}

    fn quit(&self) {
        let _ = self.tx.send(MprisCmd::Quit);
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> &str {
        "spndl"
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct PlayerIface {
    tx: Sender<MprisCmd>,
    shared: Arc<Shared>,
    now: Arc<Mutex<NowPlaying>>,
}

fn playback_status(shared: &Shared) -> &'static str {
    match shared.state() {
        State::Playing => "Playing",
        State::Paused => "Paused",
        State::Stopped => "Stopped",
    }
}

/// `file://` URL for a local path: absolute only, percent-encoded per RFC 3986
/// (unreserved characters and `/` stay literal). `None` for relative paths.
pub fn file_url(path: &std::path::Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    if !path.is_absolute() {
        return None;
    }
    let mut url = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                url.push(b as char)
            }
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    Some(url)
}

fn metadata_map(now: &NowPlaying) -> HashMap<String, OwnedValue> {
    let mut m = HashMap::new();
    let mut put = |k: &str, v: Value<'_>| {
        if let Ok(ov) = OwnedValue::try_from(v) {
            m.insert(k.to_string(), ov);
        }
    };
    let track_path = match now.track_number {
        Some(n) => format!("/org/spndl/track/{n}"),
        None => NO_TRACK.to_string(),
    };
    if let Ok(p) = ObjectPath::try_from(track_path) {
        put("mpris:trackid", Value::from(p));
    }
    if now.track_number.is_some() {
        put(
            "mpris:length",
            Value::from(now.length_secs as i64 * 1_000_000),
        );
        put("xesam:title", Value::from(now.title.clone()));
        put("xesam:album", Value::from(now.album.clone()));
        put("xesam:artist", Value::from(vec![now.artist.clone()]));
        if let Some(n) = now.track_number {
            put("xesam:trackNumber", Value::from(n as i32));
        }
        if let Some(url) = &now.art_url {
            put("mpris:artUrl", Value::from(url.clone()));
        }
    }
    m
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl PlayerIface {
    fn next(&self) {
        let _ = self.tx.send(MprisCmd::Next);
    }

    fn previous(&self) {
        let _ = self.tx.send(MprisCmd::Previous);
    }

    fn pause(&self) {
        let _ = self.tx.send(MprisCmd::Pause);
    }

    fn play_pause(&self) {
        let _ = self.tx.send(MprisCmd::PlayPause);
    }

    fn stop(&self) {
        let _ = self.tx.send(MprisCmd::Stop);
    }

    fn play(&self) {
        let _ = self.tx.send(MprisCmd::Play);
    }

    fn seek(&self, offset_us: i64) {
        let _ = self.tx.send(MprisCmd::SeekFrames(us_to_frames(offset_us)));
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position_us: i64) {
        if position_us < 0 {
            return;
        }
        if let Some(n) = track_id
            .as_str()
            .strip_prefix("/org/spndl/track/")
            .and_then(|s| s.parse::<u32>().ok())
        {
            let _ = self.tx.send(MprisCmd::SetPosition {
                track_number: n,
                frames: us_to_frames(position_us) as u64,
            });
        }
    }

    fn open_uri(&self, _uri: String) {}

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        playback_status(&self.shared)
    }

    #[zbus(property)]
    fn loop_status(&self) -> String {
        self.now
            .lock()
            .map(|n| n.loop_status.clone())
            .unwrap_or_else(|_| "None".into())
    }

    #[zbus(property)]
    fn set_loop_status(&self, s: String) {
        let _ = self.tx.send(MprisCmd::SetLoop(s));
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, _r: f64) {}

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.now.lock().map(|n| n.shuffle).unwrap_or(false)
    }

    #[zbus(property)]
    fn set_shuffle(&self, on: bool) {
        let _ = self.tx.send(MprisCmd::SetShuffle(on));
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        self.now
            .lock()
            .map(|n| metadata_map(&n))
            .unwrap_or_default()
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.shared.volume.load(Relaxed) as f64 / 100.0
    }

    #[zbus(property)]
    fn set_volume(&self, v: f64) {
        let _ = self.tx.send(MprisCmd::SetVolume(v));
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        (self.shared.pos_frames() as i128 * 1_000_000 / SRC_RATE as i128) as i64
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

/// How often the MPRIS thread re-checks state when nobody pokes it.
const POLL: Duration = Duration::from_millis(500);

/// Sleep until poked or `timeout` passes. Pokes that piled up while the
/// thread was busy collapse into one wake-up.
fn wait_wake(rx: &Receiver<()>, timeout: Duration) {
    match rx.recv_timeout(timeout) {
        Ok(()) => while rx.try_recv().is_ok() {},
        Err(RecvTimeoutError::Timeout) => {}
        // The app side is gone (shutting down): fall back to plain polling.
        Err(RecvTimeoutError::Disconnected) => std::thread::sleep(timeout),
    }
}

/// Serve MPRIS until the process exits. Also emits PropertiesChanged when the
/// visible state moves, so `playerctl --follow` and shell widgets update.
///
/// Returns a wake handle: send `()` after changing `now` and the thread
/// publishes the change at once instead of at its next 500 ms poll, so the
/// metadata switches together with the sound at a gapless track change.
pub fn spawn(shared: Arc<Shared>, now: Arc<Mutex<NowPlaying>>, tx: Sender<MprisCmd>) -> Sender<()> {
    let (wake_tx, wake_rx) = channel::<()>();
    std::thread::Builder::new()
        .name("mpris".into())
        .spawn(move || {
            let conn = zbus::blocking::connection::Builder::session()
                .and_then(|b| b.name(BUS_NAME))
                .and_then(|b| b.serve_at(PATH, Root { tx: tx.clone() }))
                .and_then(|b| {
                    b.serve_at(
                        PATH,
                        PlayerIface {
                            tx: tx.clone(),
                            shared: shared.clone(),
                            now: now.clone(),
                        },
                    )
                })
                .and_then(|b| b.build());
            let conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    let _ = tx.send(MprisCmd::Unavailable(e.to_string()));
                    return;
                }
            };

            let mut last_status = "";
            let mut last_now = NowPlaying::default();
            let mut last_vol = u8::MAX;
            loop {
                wait_wake(&wake_rx, POLL);
                let status = playback_status(&shared);
                let snap = now.lock().map(|n| n.clone()).unwrap_or_default();
                let vol = shared.volume.load(Relaxed);

                let mut changed: HashMap<&str, Value<'_>> = HashMap::new();
                if status != last_status {
                    changed.insert("PlaybackStatus", Value::from(status));
                    last_status = status;
                }
                if snap != last_now {
                    let meta = metadata_map(&snap);
                    let meta: HashMap<String, Value<'_>> =
                        meta.into_iter().map(|(k, v)| (k, Value::from(v))).collect();
                    changed.insert("Metadata", Value::from(meta));
                    changed.insert("Shuffle", Value::from(snap.shuffle));
                    changed.insert("LoopStatus", Value::from(snap.loop_status.clone()));
                    last_now = snap;
                }
                if vol != last_vol {
                    changed.insert("Volume", Value::from(vol as f64 / 100.0));
                    last_vol = vol;
                }
                if !changed.is_empty() {
                    let _ = conn.emit_signal(
                        Option::<&str>::None,
                        PATH,
                        "org.freedesktop.DBus.Properties",
                        "PropertiesChanged",
                        &("org.mpris.MediaPlayer2.Player", changed, Vec::<&str>::new()),
                    );
                }
            }
        })
        .ok();
    wake_tx
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn poke_wakes_the_thread_early() {
        let (tx, rx) = channel();
        tx.send(()).unwrap();
        let t = Instant::now();
        wait_wake(&rx, Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn poke_from_another_thread_interrupts_the_wait() {
        let (tx, rx) = channel();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            tx.send(()).unwrap();
            tx
        });
        let t = Instant::now();
        wait_wake(&rx, Duration::from_secs(5));
        assert!(t.elapsed() < Duration::from_secs(2));
        let _tx = h.join().unwrap();
    }

    #[test]
    fn without_a_poke_the_wait_times_out() {
        let (tx, rx) = channel::<()>();
        let t = Instant::now();
        wait_wake(&rx, Duration::from_millis(60));
        assert!(t.elapsed() >= Duration::from_millis(50));
        drop(tx);
    }

    #[test]
    fn many_pokes_collapse_into_one_wake() {
        let (tx, rx) = channel();
        for _ in 0..5 {
            tx.send(()).unwrap();
        }
        wait_wake(&rx, Duration::from_secs(5));
        assert!(rx.try_recv().is_err(), "queued pokes were not drained");
    }

    #[test]
    fn dropped_sender_falls_back_to_polling() {
        let (tx, rx) = channel::<()>();
        drop(tx);
        let t = Instant::now();
        wait_wake(&rx, Duration::from_millis(60));
        assert!(t.elapsed() >= Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn file_url_encodes_special_characters() {
        assert_eq!(
            file_url(Path::new("/home/u/.cache/spndl/covers/a b#c%é.jpg")).as_deref(),
            Some("file:///home/u/.cache/spndl/covers/a%20b%23c%25%C3%A9.jpg")
        );
        assert_eq!(
            file_url(Path::new("/tmp/plain-1_2.png")).as_deref(),
            Some("file:///tmp/plain-1_2.png")
        );
    }

    #[test]
    fn file_url_rejects_relative_paths() {
        assert_eq!(file_url(Path::new("covers/a.jpg")), None);
    }

    fn playing(art_url: Option<String>, track: Option<u32>) -> NowPlaying {
        NowPlaying {
            title: "T".into(),
            artist: "A".into(),
            album: "B".into(),
            length_secs: 10,
            track_number: track,
            art_url,
            ..Default::default()
        }
    }

    #[test]
    fn metadata_contains_art_url_when_set() {
        let url = "file:///tmp/c.jpg".to_string();
        let m = metadata_map(&playing(Some(url.clone()), Some(1)));
        let v = m.get("mpris:artUrl").expect("artUrl present");
        assert_eq!(<&str>::try_from(v).unwrap(), url);
    }

    #[test]
    fn metadata_omits_art_url_when_unset_or_no_track() {
        assert!(!metadata_map(&playing(None, Some(1))).contains_key("mpris:artUrl"));
        let m = metadata_map(&playing(Some("file:///tmp/c.jpg".into()), None));
        assert!(!m.contains_key("mpris:artUrl"));
    }
}
