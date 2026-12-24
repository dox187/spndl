//! Application state and event loop: keybindings, drive polling, track
//! sequencing (shuffle/repeat), and glue between the backend, player and UI.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use rand::seq::SliceRandom;
use ratatui::widgets::ListState;
use ratatui::DefaultTerminal;

use crate::cd::drive::CdDrive;
use crate::cd::{DiscBackend, DiscInfo, DriveState, FRAMES_PER_SECTOR};
use crate::config::{Config, CoverRenderer, CoverView, LyricsMode, Settings};
use crate::cover::{self, CoverEvent, CoverRequest, Picture};
use crate::demo::{self, DemoBackend};
use crate::lyrics::worker::{self as lyrics_worker, LyricsWorker};
use crate::lyrics::{LyricsAnswer, LyricsKey, LyricsQuery, LyricsRequest, LyricsState};
use crate::meta::{self, DiscMeta, LookupError, MetaEvent, MetaState};
use crate::mpris::{self, MprisCmd, NowPlaying};
use crate::player::{
    Cmd, Paranoia, PlaySpec, Player, Segment, Snapshot, SourceKind, State, SRC_RATE,
};
use crate::resume::ResumeStore;
use crate::rip;
use crate::theme::{self, Theme};
use crate::ui;
use crate::ui::cover::spin::SpinCache;
use crate::ui::cover::{CoverMode, CoverState, RenderCache};
use crate::ui::kitty::{Detection, Kitty};
use crate::ui::kitty_disc::KittyDisc;
use crate::ui::layout::{self, LayoutInput, LayoutPlan, LyricsPlacement};
use crate::ui::lyrics::LyricsView;
use crate::ui::viz::{NowInfo, VizKind, VizState};

pub use crate::config::Repeat;

/// Which list pane the scroll keys (↑ ↓ PgUp PgDn Home End) and Enter go
/// to. Tab toggles it only while the track list and the lyrics are both
/// visible (`LayoutPlan::tracks_and_lyrics`); entering split starts with
/// `Tracks`. Enter plays only with `Tracks`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Focus {
    #[default]
    Tracks,
    Lyrics,
}

/// The rip overlay: choosing a method, or watching a running job.
pub struct RipPanel {
    pub target: rip::RipTarget,
    pub methods: Vec<rip::MethodEntry>,
    pub sel: usize,
    pub job: Option<rip::RipJob>,
    /// First esc while running arms this; the second actually cancels.
    pub confirm_cancel: bool,
}

pub struct App {
    pub device: String,
    pub demo: bool,
    backend: Box<dyn DiscBackend>,
    pub drive_state: DriveState,
    pub disc: Option<DiscInfo>,
    pub meta: Option<DiscMeta>,
    /// Lookup state of the current disc (meaningful only while `disc` is Some).
    pub meta_state: MetaState,
    /// Failed lookup tries since the last success / new disc / manual `m`.
    meta_attempt: u32,
    meta_tx: Sender<MetaEvent>,
    meta_rx: Receiver<MetaEvent>,
    pub player: Player,
    pub themes: Vec<Theme>,
    pub theme_idx: usize,
    pub viz: VizState,
    pub selected: usize,
    pub list_state: ListState,
    /// Index (into disc.tracks) of the loaded/playing track.
    pub current: Option<usize>,
    pub shuffle: bool,
    /// Play order over audio track indices (shuffled when shuffle is on).
    order: Vec<usize>,
    pub repeat: Repeat,
    /// Where interface-changed settings are written back (None: no config dir).
    config_path: Option<PathBuf>,
    /// Settings as last written to (or read from) the config file.
    saved: Settings,
    /// Digits typed for a direct track jump.
    pub jump: String,
    /// Target of a just-issued seek, so rapid seeks accumulate instead of all
    /// computing from the same not-yet-updated position.
    last_seek: Option<(Instant, u64)>,
    resume: ResumeStore,
    /// Saved position for the current disc, offered until playback starts.
    pending_resume: Option<(usize, u64)>,
    mpris_rx: Option<Receiver<MprisCmd>>,
    mpris_now: std::sync::Arc<std::sync::Mutex<NowPlaying>>,
    /// Pokes the MPRIS thread after `mpris_now` changed (see `mpris::spawn`).
    mpris_wake: Option<Sender<()>>,
    /// A `Play` was just sent for this track; until the player's snapshot
    /// shows it (or the timeout passes) the snapshot is stale and ignored.
    awaiting_play: Option<(usize, Instant)>,
    pub rip: Option<RipPanel>,
    rip_dir: std::path::PathBuf,
    paranoia: Paranoia,
    pub show_help: bool,
    /// Lyrics step (`l`; config `lyrics`). Lookups happen only while it is
    /// not `Off`, whatever the placement.
    pub lyrics_mode: LyricsMode,
    /// The pane the scroll keys and Enter go to.
    pub focus: Focus,
    /// Lyrics come from `demo::lyrics` (offline): the plain demo disc. With
    /// `--disc-id` the metadata is real, so lyrics are looked up for real.
    lyrics_demo: bool,
    /// Pane state: the key and lyrics state of the shown track, scroll, wrap.
    pub lyrics_view: LyricsView,
    lyrics_worker: LyricsWorker,
    lyrics_rx: Receiver<LyricsAnswer>,
    /// What the pane was last synced to; a new request goes out only when
    /// this changes (seeks re-run `play_index_at()` on the same track).
    lyrics_sent: Option<LyricsAsk>,
    /// Time of the previous lyrics draw, for the smooth scroll.
    pub lyrics_last_draw: Option<Instant>,
    /// `cover`: what the cover box shows (`c`); covers are looked up while
    /// it is not `Off`.
    pub cover_view: CoverView,
    /// The main area (terminal minus status line) of the last draw; set by
    /// `ui::draw_main`, read by [`App::layout_input`] for key handling
    /// (split availability, Tab).
    pub main_area: ratatui::layout::Rect,
    /// `cover_renderer` as configured; `auto` until `C` picks one.
    pub cover_renderer: CoverRenderer,
    /// Kitty graphics with Unicode placeholders detected (feeds `auto`).
    kitty_auto: bool,
    /// Cover of the current disc.
    pub cover: CoverState,
    cover_tx: Sender<CoverEvent>,
    cover_rx: Receiver<CoverEvent>,
    /// Cover requests of the current disc still running.
    cover_pending: usize,
    cover_retry: CoverRetry,
    /// Cached text rendering (quarter block/half block/braille/ASCII) of the
    /// cover box.
    pub cover_cache: RenderCache,
    kitty: Kitty,
    /// The square the kitty cover was drawn into last frame (kitty mode with
    /// a picture only); the upload is made for exactly this size.
    pub cover_square: Option<ratatui::layout::Rect>,
    /// Cached text angle steps of the spinning cover (`c` spin mode, V3).
    pub spin_cache: SpinCache,
    /// Kitty frames of the spinning cover (`c` spin mode, V4).
    kitty_disc: KittyDisc,
    /// The square the kitty spinning cover was drawn into last frame (kitty
    /// mode with a picture only); its frames are made for exactly this size.
    pub disc_square: Option<ratatui::layout::Rect>,
    /// Cell height / cell width, refreshed on every resize.
    pub cell_ratio: f64,
    status: Option<(String, Instant)>,
    pub frames: u64,
    should_quit: bool,
}

impl App {
    pub fn new(cfg: Config, device: String, demo: bool, config_path: Option<PathBuf>) -> Self {
        let backend: Box<dyn DiscBackend> = if demo {
            Box::new(DemoBackend::new())
        } else {
            Box::new(CdDrive::new(device.clone()))
        };
        let themes = theme::all_themes();
        let theme_idx = theme::find_theme(&themes, &cfg.theme).unwrap_or(0);
        // The discman is not allowed while the cover spins. An unknown name
        // (the removed `coverdisc` included) starts with the default.
        let viz_kind = visualizer_for_cover(cfg.cover, VizKind::from_config(&cfg.visualizer));
        let player = Player::spawn(cfg.volume.min(100));
        let (meta_tx, meta_rx) = channel();
        let (lyrics_tx, lyrics_rx) = channel();
        let lyrics_worker = lyrics_worker::spawn(lyrics_tx);
        let mut lyrics_view = LyricsView::default();
        lyrics_view.global_offset_ms = cfg.lyrics_offset_ms;
        let (cover_tx, cover_rx) = channel();

        let mpris_now = std::sync::Arc::new(std::sync::Mutex::new(NowPlaying::default()));
        let (mpris_rx, mpris_wake) = if cfg.mpris {
            let (tx, rx) = channel();
            let wake = mpris::spawn(player.shared.clone(), mpris_now.clone(), tx);
            (Some(rx), Some(wake))
        } else {
            (None, None)
        };

        let mut app = Self {
            device,
            demo,
            backend,
            drive_state: DriveState::NoDisc,
            disc: None,
            meta: None,
            meta_state: MetaState::Looking,
            meta_attempt: 0,
            meta_tx,
            meta_rx,
            player,
            themes,
            theme_idx,
            viz: VizState::new(viz_kind),
            selected: 0,
            list_state: ListState::default(),
            current: None,
            shuffle: cfg.shuffle,
            order: Vec::new(),
            repeat: cfg.repeat,
            config_path,
            saved: cfg.settings(),
            jump: String::new(),
            last_seek: None,
            resume: ResumeStore::load(),
            pending_resume: None,
            mpris_rx,
            mpris_now,
            mpris_wake,
            awaiting_play: None,
            rip: None,
            rip_dir: cfg.rip_dir_path(),
            paranoia: Paranoia::from_name(&cfg.paranoia).unwrap_or(Paranoia::Off),
            show_help: false,
            lyrics_mode: cfg.lyrics,
            focus: Focus::Tracks,
            lyrics_demo: demo && !demo::has_real_disc(),
            lyrics_view,
            lyrics_worker,
            lyrics_rx,
            lyrics_sent: None,
            lyrics_last_draw: None,
            cover_view: cfg.cover,
            main_area: ratatui::layout::Rect::default(),
            cover_renderer: cfg.cover_renderer,
            kitty_auto: false,
            cover: CoverState::Idle,
            cover_tx,
            cover_rx,
            cover_pending: 0,
            cover_retry: CoverRetry::default(),
            cover_cache: RenderCache::default(),
            kitty: Kitty::new(),
            cover_square: None,
            spin_cache: SpinCache::default(),
            kitty_disc: KittyDisc::new(),
            disc_square: None,
            cell_ratio: ui::cover::cell_ratio(),
            status: None,
            frames: 0,
            should_quit: false,
        };
        // The engine defaults to "stop at the next boundary"; tell it the
        // actual sequencing mode, which comes from the saved shuffle/repeat
        // settings (shuffle off and repeat not one-track: play on).
        app.sync_continue();
        // Plain playback reads the drive directly; only verified playback
        // (paranoia = overlap/full) needs the external binary.
        if !demo && app.paranoia.uses_cdparanoia() && !cdparanoia_available() {
            app.set_status("⚠ cdparanoia not found — install it or set paranoia = \"off\"");
        }
        // Baseline for the settings writer: the resolved state, so nothing is
        // written until the user actually changes something.
        app.saved = app.current_settings();
        app
    }

    /// Show a message in the status line right after construction.
    pub fn with_status(mut self, msg: Option<String>) -> Self {
        if let Some(m) = msg {
            self.set_status(m);
        }
        self
    }

    /// Apply the startup kitty detection (made after `ratatui::init()`).
    pub fn with_kitty(mut self, detection: Detection) -> Self {
        self.kitty_auto = detection.auto_kitty();
        self
    }

    pub fn run(mut self, mut terminal: DefaultTerminal) -> Result<()> {
        let mut last_poll = Instant::now() - Duration::from_secs(2);
        let mut last_save = Instant::now();
        while !self.should_quit {
            // Own timer: also runs while a rip keeps the drive busy.
            if last_save.elapsed() >= Duration::from_secs(1) {
                self.save_settings();
                last_save = Instant::now();
            }
            // Don't poke the drive with ioctls while a rip has it busy.
            if !self.rip_running() && last_poll.elapsed() >= Duration::from_secs(1) {
                self.poll_drive();
                last_poll = Instant::now();
            }
            self.tick_meta();
            self.tick_cover();
            self.follow_player(false);
            self.drain_events();
            self.sync_lyrics();
            self.update_mpris_now();
            let spinning = self.now_info().playing;
            self.viz.update(&self.player.shared, spinning);
            terminal.draw(|f| ui::draw(f, &mut self))?;
            // Kitty bytes go out between two draws, never during one.
            self.sync_kitty();
            // The draw set `main_area`; the panes may have changed.
            self.sync_focus();
            if event::poll(Duration::from_millis(33))? {
                loop {
                    match event::read()? {
                        Event::Key(k) if k.kind == KeyEventKind::Press => self.on_key(k),
                        // The next draw resizes the buffer; the cover box
                        // also needs the new cell ratio.
                        Event::Resize(..) => self.cell_ratio = ui::cover::cell_ratio(),
                        _ => {}
                    }
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
        }
        self.follow_player(false);
        self.save_resume(true);
        self.save_settings();
        if let Some(job) = self.rip.as_ref().and_then(|r| r.job.as_ref()) {
            job.cancel();
        }
        self.player.send(Cmd::Stop);
        self.kitty_clear();
        self.kitty_disc_clear();
        Ok(())
    }

    fn rip_running(&self) -> bool {
        self.rip
            .as_ref()
            .and_then(|r| r.job.as_ref())
            .is_some_and(|j| !j.finished())
    }

    /// The settings the interface can change, as they stand now. The `-d`
    /// device is deliberately not part of this, so it is never saved.
    fn current_settings(&self) -> Settings {
        Settings {
            theme: self.theme().name.clone(),
            volume: self.volume(),
            visualizer: self.viz.kind.name().to_string(),
            shuffle: self.shuffle,
            repeat: self.repeat,
            lyrics: self.lyrics_mode,
            cover: self.cover_view,
            cover_renderer: self.cover_renderer,
        }
    }

    /// Write changed settings back to the config file (once a second and on
    /// quit). A write error goes to the status line.
    fn save_settings(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let now = self.current_settings();
        if let Some(err) = sync_settings(&path, &mut self.saved, now) {
            self.set_status(err);
        }
    }

    fn save_resume(&mut self, force: bool) {
        // Make sure `current` and the position belong to the same track.
        self.follow_player(false);
        if let (Some(d), Some(cur)) = (self.disc.as_ref(), self.current) {
            if self.player.shared.state() != State::Stopped {
                let frames = self.player.shared.pos_frames();
                self.resume.set(&d.disc_id.clone(), cur, frames, force);
            }
        }
    }

    // -- state the UI reads ------------------------------------------------

    pub fn theme(&self) -> &Theme {
        &self.themes[self.theme_idx]
    }

    pub fn volume(&self) -> u8 {
        self.player.shared.volume.load(Relaxed)
    }

    pub fn status_text(&self) -> Option<&str> {
        match &self.status {
            Some((msg, at)) if at.elapsed() < Duration::from_secs(4) => Some(msg),
            _ => None,
        }
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        let mut msg = msg.into();
        if msg.chars().count() > 70 {
            msg = msg.chars().take(69).collect::<String>() + "…";
        }
        self.status = Some((msg, Instant::now()));
    }

    pub fn track_number(&self, i: usize) -> u8 {
        self.disc
            .as_ref()
            .and_then(|d| d.tracks.get(i))
            .map(|t| t.number)
            .unwrap_or(0)
    }

    /// Metadata track lists cover audio tracks only, in disc order.
    fn meta_index(&self, i: usize) -> Option<usize> {
        let d = self.disc.as_ref()?;
        d.audio_indices().iter().position(|&x| x == i)
    }

    pub fn track_title(&self, i: usize) -> String {
        if let (Some(m), Some(mi)) = (&self.meta, self.meta_index(i)) {
            if let Some(t) = m.tracks.get(mi) {
                return t.title.clone();
            }
        }
        format!("Track {:02}", self.track_number(i))
    }

    pub fn track_artist(&self, i: usize) -> Option<String> {
        let mi = self.meta_index(i)?;
        self.meta.as_ref()?.tracks.get(mi)?.artist.clone()
    }

    pub fn album_line(&self) -> (String, String, Option<String>) {
        match &self.meta {
            Some(m) => (m.artist.clone(), m.album.clone(), m.year.clone()),
            None => {
                let state_text = if !self.demo && self.disc.is_some() {
                    meta_state_text(self.meta_state, Instant::now())
                } else {
                    None
                };
                (
                    "Unknown Artist".into(),
                    match state_text {
                        Some(t) => format!("Audio CD  ({t})"),
                        None => "Audio CD".into(),
                    },
                    None,
                )
            }
        }
    }

    /// (elapsed, total) seconds of the current track.
    pub fn track_times(&self) -> (u64, u64) {
        let Some((d, i)) = self.disc.as_ref().zip(self.current) else {
            return (0, 0);
        };
        let total = d.tracks[i].duration_secs();
        let elapsed = (self.player.shared.pos_secs() as u64).min(total);
        (elapsed, total)
    }

    pub fn disc_times(&self) -> (u64, u64) {
        let Some(d) = self.disc.as_ref() else {
            return (0, 0);
        };
        let (elapsed, _) = self.track_times();
        let before = self.current.map(|i| d.secs_before(i)).unwrap_or(0);
        (before + elapsed, d.total_secs())
    }

    /// The layout input for the current state and the main area of the
    /// last draw. Drawing and key handling both plan from this, so they
    /// agree on which panes are visible.
    pub fn layout_input(&self) -> LayoutInput {
        LayoutInput {
            area: self.main_area,
            lyrics: self.lyrics_mode,
            cover: self.cover_view,
            viz: self.viz.kind,
            tracks: self.disc.as_ref().map_or(0, |d| d.tracks.len()),
            cell_ratio: self.cell_ratio,
        }
    }

    pub fn now_info(&self) -> NowInfo {
        let state = self.player.shared.state();
        NowInfo {
            // Paused is not playing: the discs stand still while paused.
            playing: state == State::Playing,
            paused: state == State::Paused,
            track_no: self.current.map(|i| self.track_number(i)),
            elapsed_secs: self.track_times().0,
            volume: self.volume(),
            cell_ratio: self.cell_ratio,
        }
    }

    // -- drive & background events ----------------------------------------

    fn poll_drive(&mut self) {
        self.save_resume(false);
        let st = self.backend.poll();
        let new_disc = st.disc().cloned();
        let changed = match (&self.disc, &new_disc) {
            (Some(a), Some(b)) => a.disc_id != b.disc_id,
            (None, None) => false,
            _ => true,
        };
        if changed {
            match new_disc {
                Some(d) => self.on_new_disc(d),
                None => self.on_disc_gone(),
            }
        }
        self.drive_state = st;
    }

    fn on_new_disc(&mut self, disc: DiscInfo) {
        self.player.send(Cmd::Stop);
        self.reset_cover();
        self.current = None;
        self.selected = disc.audio_indices().first().copied().unwrap_or(0);
        self.meta = None;
        self.meta_attempt = 0;
        self.set_status(format!(
            "disc: {} tracks · {}",
            disc.audio_indices().len(),
            ui::fmt_time(disc.total_secs())
        ));
        if self.demo {
            self.meta = Some(demo::metadata());
            self.meta_state = MetaState::Loaded;
        } else {
            self.start_lookup(&disc, false);
        }
        self.pending_resume = self
            .resume
            .get(&disc.disc_id)
            .filter(|&(i, _)| disc.tracks.get(i).is_some_and(|t| !t.is_data));
        if let Some((i, frames)) = self.pending_resume {
            self.selected = i;
            self.set_status(format!(
                "u: resume track {} @ {}",
                disc.tracks[i].number,
                ui::fmt_time(frames / SRC_RATE as u64)
            ));
        }
        self.disc = Some(disc);
        self.rebuild_order();
        // A local picture shows at once; the request is repeated when the
        // metadata arrives (on_meta_applied).
        self.request_cover();
    }

    /// Start a background lookup for `disc` and enter `MetaState::Looking`.
    /// `skip_cache` is true for a manual retry (the `m` key). The single entry
    /// point for lookups: the `m` key and the retry timer both come through here.
    fn start_lookup(&mut self, disc: &DiscInfo, skip_cache: bool) {
        meta_transition(
            &mut self.meta_state,
            &mut self.meta_attempt,
            MetaInput::Started { manual: skip_cache },
            self.meta.is_some(),
            Instant::now(),
        );
        meta::spawn_lookup(disc.clone(), self.meta_tx.clone(), skip_cache);
    }

    /// Extension point called right after fresh metadata has been applied to
    /// `self.meta` (F8): the lyrics request (L4) and the cover request (C7) go
    /// out here; keep it as the one place that reacts to metadata arriving
    /// late.
    fn on_meta_applied(&mut self) {
        self.sync_lyrics();
        self.cover_retry = CoverRetry::default();
        self.request_cover();
    }

    // -- lyrics --------------------------------------------------------------

    /// What the pane should be showing right now (see [`lyrics_ask_for`]).
    fn lyrics_ask(&self) -> Option<LyricsAsk> {
        lyrics_ask_for(
            self.disc.as_ref(),
            self.current,
            self.meta.as_ref(),
            self.meta_state,
            self.demo,
        )
    }

    /// L4: bring the pane in line with the playing track. Called every loop
    /// iteration and when metadata arrives; it sends a request only while the
    /// pane is shown and only when the track, its query or the metadata state
    /// changed, so seeks and a pane that stays open cost nothing.
    fn sync_lyrics(&mut self) {
        if !self.lyrics_mode.is_on() {
            return;
        }
        let ask = self.lyrics_ask();
        if ask == self.lyrics_sent {
            return;
        }
        match &ask {
            None => self.lyrics_view.reset(None, LyricsState::Idle),
            Some(a) => match lyrics_action(a, self.lyrics_demo) {
                LyricsAction::Wait => self
                    .lyrics_view
                    .reset(Some(a.key.clone()), LyricsState::Loading),
                LyricsAction::Show(state) => self.lyrics_view.reset(Some(a.key.clone()), state),
                LyricsAction::Request(req) => {
                    self.lyrics_view
                        .reset(Some(a.key.clone()), LyricsState::Loading);
                    self.lyrics_worker.request(req);
                }
            },
        }
        self.lyrics_sent = ask;
    }

    /// Apply an answer from the lyrics thread if it is for the shown track.
    fn apply_lyrics_answer(&mut self, ans: LyricsAnswer) {
        if accepts_lyrics_answer(self.lyrics_view.key.as_ref(), &ans) {
            self.lyrics_view.reset(Some(ans.key), ans.state);
        }
    }

    /// The `l` key: off → split → full → off (split is skipped when the
    /// room under the track list is too small). Where the lyrics sit in the
    /// lower-left pane (no cover box, no visualizer) there is no split or
    /// full: the key toggles off ↔ on.
    fn toggle_lyrics(&mut self) {
        let tracks = self.disc.as_ref().map_or(0, |d| d.tracks.len());
        let next = next_lyrics_mode(
            self.lyrics_mode,
            layout::lyrics_in_lower(self.cover_view, self.viz.kind),
            layout::split_available(self.main_area, tracks),
        );
        self.lyrics_mode = next;
        if next == LyricsMode::Split {
            self.focus = Focus::Tracks;
        }
        if next.is_on() {
            // Showing the pane again retries a failed lookup.
            if matches!(self.lyrics_view.state, LyricsState::Error(_)) {
                self.lyrics_sent = None;
            }
            self.lyrics_last_draw = None;
            self.sync_lyrics();
        }
        self.sync_focus();
        // In the lower-left pane split and full look the same: just "on".
        let label = if next.is_on() && layout::lyrics_in_lower(self.cover_view, self.viz.kind) {
            "on"
        } else {
            next.label()
        };
        self.set_status(format!("lyrics: {label}"));
    }

    /// The layout plan for the current state and the last drawn main area.
    fn layout_plan(&self) -> LayoutPlan {
        layout::plan(&self.layout_input())
    }

    /// Focus is `Tracks` whenever the track list and the lyrics are not
    /// both visible.
    fn sync_focus(&mut self) {
        let both = self.layout_plan().tracks_and_lyrics();
        self.focus = effective_focus(self.focus, both);
    }

    /// The Tab key: switch the focused pane while both are visible.
    fn toggle_focus(&mut self) {
        if !self.layout_plan().tracks_and_lyrics() {
            return;
        }
        self.focus = match self.focus {
            Focus::Tracks => Focus::Lyrics,
            Focus::Lyrics => Focus::Tracks,
        };
        self.set_status(match self.focus {
            Focus::Tracks => "focus: tracks",
            Focus::Lyrics => "focus: lyrics",
        });
    }

    /// The pane the scroll keys act on right now.
    fn scroll_target(&self) -> Focus {
        scroll_target_for(&self.layout_plan(), self.focus)
    }

    /// ↑ ↓ PgUp PgDn Home End (and k / j) for the track list.
    fn on_track_scroll_key(&mut self, code: KeyCode) -> bool {
        let Some(d) = self.disc.as_ref() else {
            return false;
        };
        let n = d.tracks.len();
        let page = self
            .layout_plan()
            .tracks
            .map_or(1, |r| usize::from(r.height.saturating_sub(2)).max(1));
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.select_move(-1),
            KeyCode::Down | KeyCode::Char('j') => self.select_move(1),
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(page.saturating_sub(1).max(1))
            }
            KeyCode::PageDown => {
                self.selected =
                    (self.selected + page.saturating_sub(1).max(1)).min(n.saturating_sub(1))
            }
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = n.saturating_sub(1),
            _ => return false,
        }
        true
    }

    /// The `[` / `]` keys: shift the shown track's sync by `delta_ms` and save
    /// it in the track's cache entry (not in demo mode, which never caches).
    fn shift_lyrics_offset(&mut self, delta_ms: i32) {
        let LyricsState::Ready(l) = &mut self.lyrics_view.state else {
            self.set_status("no lyrics to shift");
            return;
        };
        if !l.synced {
            self.set_status("plain lyrics have no timing");
            return;
        }
        l.offset_ms = shifted_offset(l.offset_ms, delta_ms);
        let offset = l.offset_ms;
        if !self.lyrics_demo {
            if let Some(a) = &self.lyrics_sent {
                lyrics_worker::set_track_offset(&a.key.disc_id, a.track_no, offset);
            }
        }
        self.set_status(format!(
            "lyrics offset {:+.2} s (+ = earlier)",
            offset as f64 / 1000.0
        ));
    }

    /// Scroll keys while the lyrics pane is shown.
    fn on_lyrics_scroll_key(&mut self, code: KeyCode) -> bool {
        let page = i32::from(self.lyrics_view.page_rows().saturating_sub(1).max(1));
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.lyrics_view.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.lyrics_view.scroll_by(1),
            KeyCode::PageUp => self.lyrics_view.scroll_by(-page),
            KeyCode::PageDown => self.lyrics_view.scroll_by(page),
            KeyCode::Home => self.lyrics_view.scroll_home(),
            KeyCode::End => self.lyrics_view.scroll_end(),
            _ => return false,
        }
        true
    }

    /// Playback position for the lyrics pane in ms, without offsets; 0 unless
    /// the shown lyrics belong to the track the sound is on (see
    /// [`lyrics_pos_for`]).
    pub fn lyrics_pos_ms(&self) -> i64 {
        lyrics_pos_for(
            self.lyrics_view.key.as_ref(),
            self.current,
            self.player.shared.snapshot(),
        )
    }

    /// Retry timer: while the disc stays in the drive, re-run a failed lookup
    /// once its back-off has elapsed. Cheap; called every loop iteration.
    fn tick_meta(&mut self) {
        if self.demo {
            return;
        }
        let MetaState::Retrying { next_at, .. } = self.meta_state else {
            return;
        };
        if Instant::now() < next_at {
            return;
        }
        if let Some(disc) = self.disc.clone() {
            self.start_lookup(&disc, false);
        }
    }

    /// Run a failed cover lookup again once its back-off has elapsed.
    fn tick_cover(&mut self) {
        if self.cover_retry.take_due(Instant::now()) {
            self.request_cover();
        }
    }

    /// The `m` key: look the metadata up again, skipping the cache.
    fn manual_lookup(&mut self) {
        if self.demo {
            self.set_status("demo: metadata is fixed for this session");
            return;
        }
        let Some(disc) = self.disc.clone() else {
            self.set_status("no audio disc to look up");
            return;
        };
        self.start_lookup(&disc, true);
        self.set_status("looking up metadata…");
    }

    /// Apply a lookup result that belongs to the current disc.
    fn apply_meta_event(&mut self, ev: MetaEvent) {
        match ev {
            MetaEvent::Loaded { meta: m, .. } => {
                meta_transition(
                    &mut self.meta_state,
                    &mut self.meta_attempt,
                    MetaInput::Loaded,
                    true,
                    Instant::now(),
                );
                self.set_status(format!("{} — {}  [{}]", m.artist, m.album, m.source));
                refresh_rip_meta(&mut self.rip, &m);
                self.meta = Some(m);
                self.on_meta_applied();
            }
            MetaEvent::Failed { error, .. } => {
                let status = meta_transition(
                    &mut self.meta_state,
                    &mut self.meta_attempt,
                    MetaInput::Failed(&error),
                    self.meta.is_some(),
                    Instant::now(),
                );
                if let Some(text) = status {
                    self.set_status(text);
                }
                // A final "not found" turns a waiting lyrics pane into NoMeta.
                self.sync_lyrics();
            }
        }
    }

    fn on_disc_gone(&mut self) {
        self.player.send(Cmd::Stop);
        self.disc = None;
        self.meta = None;
        self.meta_state = MetaState::Looking;
        self.meta_attempt = 0;
        self.current = None;
        self.reset_cover();
        // A rip panel still choosing a method has lost its disc.
        if !self.rip_running() {
            self.rip = None;
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.player.events.try_recv() {
            match ev {
                crate::player::PlayerEvent::TrackEnded => {
                    // The run is over: `current` must be its last track
                    // before the sequencing decision below.
                    self.follow_player(true);
                    self.on_track_ended();
                }
                crate::player::PlayerEvent::Error(e) => self.set_status(format!("⚠ {e}")),
            }
        }
        while let Ok(ev) = self.meta_rx.try_recv() {
            // An answer for another disc (or for no disc) changes nothing.
            if accepts_meta_event(self.disc.as_ref().map(|d| d.disc_id.as_str()), &ev) {
                self.apply_meta_event(ev);
            }
        }
        while let Ok(ans) = self.lyrics_rx.try_recv() {
            self.apply_lyrics_answer(ans);
        }
        while let Ok(ev) = self.cover_rx.try_recv() {
            if self.disc.as_ref().map(|d| d.disc_id.as_str()) != Some(ev.disc_id()) {
                continue;
            }
            let failure = cover_transition(
                &mut self.cover,
                &mut self.cover_pending,
                self.cover_view.is_on(),
                ev,
            );
            if let Some(msg) = failure {
                if let Some(msg) = self.cover_retry.failed(msg, Instant::now()) {
                    self.set_status(msg);
                }
            }
        }
        while let Some(cmd) = self.mpris_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.on_mpris(cmd);
        }
    }

    fn on_mpris(&mut self, cmd: MprisCmd) {
        self.follow_player(false);
        match cmd {
            MprisCmd::PlayPause => self.toggle_play(),
            MprisCmd::Play => match self.player.shared.state() {
                State::Paused => self.player.send(Cmd::TogglePause),
                State::Stopped => self.toggle_play(),
                State::Playing => {}
            },
            MprisCmd::Pause => {
                if self.player.shared.state() == State::Playing {
                    self.player.send(Cmd::TogglePause);
                }
            }
            MprisCmd::Stop => {
                self.save_resume(true);
                self.stop();
            }
            MprisCmd::Next => self.next_track(),
            MprisCmd::Previous => self.prev_track(),
            MprisCmd::SeekFrames(df) => self.seek_rel_frames(df),
            MprisCmd::SetPosition {
                track_number,
                frames,
            } => {
                if let Some(cur) = self.current {
                    if self.track_number(cur) as u32 == track_number {
                        let max = self
                            .disc
                            .as_ref()
                            .and_then(|d| d.tracks.get(cur))
                            .map(|t| t.total_frames().saturating_sub(FRAMES_PER_SECTOR))
                            .unwrap_or(0);
                        self.play_index_at(cur, frames.min(max));
                    }
                }
            }
            MprisCmd::SetVolume(v) => {
                let pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
                self.player.shared.volume.store(pct, Relaxed);
            }
            MprisCmd::SetShuffle(on) => {
                if self.shuffle != on {
                    self.shuffle = on;
                    self.rebuild_order();
                    self.sync_continue();
                }
            }
            MprisCmd::SetLoop(s) => {
                self.repeat = match s.as_str() {
                    "Track" => Repeat::Track,
                    "Playlist" => Repeat::Disc,
                    _ => Repeat::Off,
                };
                self.sync_continue();
            }
            MprisCmd::Quit => self.should_quit = true,
            MprisCmd::Unavailable(e) => self.set_status(format!("mpris off: {e}")),
        }
    }

    /// Keep the MPRIS metadata snapshot in sync (cheap compare-and-set).
    fn update_mpris_now(&mut self) {
        if self.mpris_rx.is_none() {
            return;
        }
        let snap = match self.current {
            Some(i) => {
                let (artist, album, _) = self.album_line();
                NowPlaying {
                    title: self.track_title(i),
                    artist: self.track_artist(i).unwrap_or(artist),
                    album,
                    length_secs: self
                        .disc
                        .as_ref()
                        .and_then(|d| d.tracks.get(i))
                        .map(|t| t.duration_secs())
                        .unwrap_or(0),
                    track_number: Some(self.track_number(i) as u32),
                    shuffle: self.shuffle,
                    loop_status: self.repeat.mpris_label().to_string(),
                    art_url: self
                        .cover
                        .picture()
                        .and_then(|p| p.path.as_deref())
                        .and_then(mpris::file_url),
                }
            }
            None => NowPlaying {
                shuffle: self.shuffle,
                loop_status: self.repeat.mpris_label().to_string(),
                ..Default::default()
            },
        };
        let changed = match self.mpris_now.lock() {
            Ok(mut now) if *now != snap => {
                *now = snap;
                true
            }
            _ => false,
        };
        if changed {
            // Publish now instead of at the MPRIS thread's next poll.
            if let Some(wake) = &self.mpris_wake {
                let _ = wake.send(());
            }
        }
    }

    /// Follow the track the sound is on. A gapless run moves from track to
    /// track inside the player, so before each draw the app reads the
    /// player's snapshot and, if the track changed, moves `current`, the
    /// selection (only if it was on the old track), `last_seek` and the
    /// resume position along. `ended`: a `TrackEnded` just arrived, so the
    /// snapshot is read whatever the state.
    fn follow_player(&mut self, ended: bool) {
        let snap = self.player.shared.snapshot();
        let Some(new) = followed_track(
            self.current,
            snap,
            ended,
            &mut self.awaiting_play,
            Instant::now(),
        ) else {
            return;
        };
        let Some(d) = self.disc.as_ref().filter(|d| new < d.tracks.len()) else {
            return;
        };
        let old = self.current;
        self.current = Some(new);
        if old == Some(self.selected) {
            self.selected = new;
        }
        self.last_seek = None;
        let disc_id = d.disc_id.clone();
        self.resume.set(&disc_id, new, snap.pos_frames, false);
    }

    /// Tell the player whether to play through track boundaries.
    fn sync_continue(&self) {
        self.player
            .send(Cmd::Continue(continue_run(self.shuffle, self.repeat)));
    }

    // -- sequencing --------------------------------------------------------

    fn rebuild_order(&mut self) {
        self.order = self
            .disc
            .as_ref()
            .map(|d| d.audio_indices())
            .unwrap_or_default();
        if self.shuffle {
            self.order.shuffle(&mut rand::thread_rng());
        }
    }

    fn next_in_order(&self, cur: usize, wrap: bool) -> Option<usize> {
        let pos = self.order.iter().position(|&i| i == cur)?;
        if pos + 1 < self.order.len() {
            Some(self.order[pos + 1])
        } else if wrap {
            self.order.first().copied()
        } else {
            None
        }
    }

    fn prev_in_order(&self, cur: usize) -> Option<usize> {
        let pos = self.order.iter().position(|&i| i == cur)?;
        if pos > 0 {
            Some(self.order[pos - 1])
        } else {
            self.order.last().copied()
        }
    }

    fn on_track_ended(&mut self) {
        let Some(cur) = self.current else { return };
        match self.repeat {
            Repeat::Track => self.play_index(cur),
            rep => match self.next_in_order(cur, rep == Repeat::Disc) {
                Some(next) => self.play_index(next),
                None => {
                    self.player.send(Cmd::Stop);
                    self.current = None;
                    if let Some(d) = &self.disc {
                        self.resume.remove(&d.disc_id.clone());
                    }
                    self.set_status("end of disc");
                }
            },
        }
    }

    // -- transport ---------------------------------------------------------

    /// The run starting at track `i`: it extends over the following audio
    /// tracks that are contiguous on the disc (see `run_segments`).
    fn play_spec(&self, i: usize) -> Option<PlaySpec> {
        let d = self.disc.as_ref()?;
        let segments = run_segments(d, i)?;
        let kind = if self.demo {
            SourceKind::Demo
        } else {
            let t = &d.tracks[i];
            SourceKind::Cd {
                device: self.device.clone(),
                start_lba: t.start_lba,
                first_track: t.number,
                paranoia: self.paranoia,
            }
        };
        Some(PlaySpec { kind, segments })
    }

    fn play_index(&mut self, i: usize) {
        self.last_seek = None;
        self.play_index_at(i, 0);
    }

    fn play_index_at(&mut self, i: usize, start_frame: u64) {
        let Some(spec) = self.play_spec(i) else {
            self.set_status("that's a data track");
            return;
        };
        self.pending_resume = None;
        self.player.send(Cmd::Play { spec, start_frame });
        self.awaiting_play = Some((i, Instant::now()));
        self.current = Some(i);
        self.selected = i;
    }

    fn toggle_play(&mut self) {
        match self.current {
            Some(_) => self.player.send(Cmd::TogglePause),
            None => self.play_index(self.selected),
        }
    }

    fn stop(&mut self) {
        self.player.send(Cmd::Stop);
        self.current = None;
    }

    fn next_track(&mut self) {
        match self.current {
            Some(cur) => {
                if let Some(n) = self.next_in_order(cur, true) {
                    self.play_index(n);
                }
            }
            None => self.select_move(1),
        }
    }

    fn prev_track(&mut self) {
        match self.current {
            Some(cur) => {
                if self.player.shared.pos_secs() > 3.0 {
                    self.play_index_at(cur, 0);
                } else if let Some(p) = self.prev_in_order(cur) {
                    self.play_index(p);
                }
            }
            None => self.select_move(-1),
        }
    }

    fn seek(&mut self, dsecs: i64) {
        self.seek_rel_frames(dsecs * SRC_RATE as i64);
    }

    fn seek_rel_frames(&mut self, dframes: i64) {
        let Some((d, i)) = self.disc.as_ref().zip(self.current) else {
            return;
        };
        let total = d.tracks[i].total_frames() as i64;
        let pos = match self.last_seek {
            Some((at, frames)) if at.elapsed() < Duration::from_millis(400) => frames as i64,
            _ => self.player.shared.pos_frames() as i64,
        };
        let target = (pos + dframes).clamp(0, (total - FRAMES_PER_SECTOR as i64).max(0)) as u64;
        let was_paused = self.player.shared.state() == State::Paused;
        self.play_index_at(i, target);
        self.last_seek = Some((Instant::now(), target));
        if was_paused {
            self.player.send(Cmd::TogglePause);
        }
        let secs = target / SRC_RATE as u64;
        self.set_status(format!(
            "{} {}s → {}",
            if dframes < 0 { "«" } else { "»" },
            dframes.abs() / SRC_RATE as i64,
            ui::fmt_time(secs)
        ));
    }

    fn add_volume(&mut self, delta: i16) {
        let v = (self.volume() as i16 + delta).clamp(0, 100) as u8;
        self.player.shared.volume.store(v, Relaxed);
        self.set_status(format!("volume {v}%"));
    }

    fn select_move(&mut self, delta: i64) {
        let Some(d) = self.disc.as_ref() else { return };
        let n = d.tracks.len() as i64;
        if n == 0 {
            return;
        }
        self.selected = ((self.selected as i64 + delta).rem_euclid(n)) as usize;
    }

    fn jump_to_typed(&mut self) {
        let Ok(no) = self.jump.parse::<u8>() else {
            self.jump.clear();
            return;
        };
        self.jump.clear();
        let idx = self
            .disc
            .as_ref()
            .and_then(|d| d.tracks.iter().position(|t| t.number == no && !t.is_data));
        match idx {
            Some(i) => self.play_index(i),
            None => self.set_status(format!("no track {no}")),
        }
    }

    fn eject(&mut self) {
        let result = match &self.drive_state {
            DriveState::TrayOpen => {
                let r = self.backend.close_tray();
                if r.is_ok() {
                    self.set_status("closing tray…");
                }
                r
            }
            DriveState::NoDrive => {
                self.set_status("no drive to eject");
                Ok(())
            }
            _ => {
                self.save_resume(true);
                self.stop();
                let r = self.backend.eject();
                if r.is_ok() {
                    self.set_status("ejected");
                }
                r
            }
        };
        if let Err(e) = result {
            self.set_status(format!("⚠ eject: {e:#}"));
        }
    }

    // -- input -------------------------------------------------------------

    fn on_key(&mut self, key: KeyEvent) {
        self.follow_player(false);
        if self.show_help
            && !(key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.show_help = false;
            return;
        }
        if self.rip.is_some() {
            self.on_rip_key(key);
            return;
        }
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true
            }
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('m') => self.manual_lookup(),
            KeyCode::Char('l') => self.toggle_lyrics(),
            KeyCode::Tab => self.toggle_focus(),
            KeyCode::Char('[') => self.shift_lyrics_offset(-LYRICS_OFFSET_STEP_MS),
            KeyCode::Char(']') => self.shift_lyrics_offset(LYRICS_OFFSET_STEP_MS),
            code if self.disc.is_some()
                && self.scroll_target() == Focus::Lyrics
                && self.on_lyrics_scroll_key(code) => {}
            code if self.disc.is_some()
                && matches!(
                    code,
                    KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::Char('k')
                        | KeyCode::Char('j')
                        | KeyCode::PageUp
                        | KeyCode::PageDown
                        | KeyCode::Home
                        | KeyCode::End
                )
                && self.on_track_scroll_key(code) => {}
            KeyCode::Esc => {
                self.jump.clear();
                self.status = None;
            }
            KeyCode::Char(c @ '0'..='9') => {
                if self.jump.len() < 2 {
                    self.jump.push(c);
                } else {
                    self.jump = c.to_string();
                }
            }
            // Enter plays only with the track list focused (while both
            // panes are visible; otherwise the focus is on the tracks).
            KeyCode::Enter
                if effective_focus(self.focus, self.layout_plan().tracks_and_lyrics())
                    == Focus::Lyrics => {}
            KeyCode::Enter => {
                if self.jump.is_empty() {
                    self.play_index(self.selected);
                } else {
                    self.jump_to_typed();
                }
            }
            KeyCode::Char(' ') => self.toggle_play(),
            KeyCode::Char('u') => {
                if let Some((i, frames)) = self.pending_resume.take() {
                    let max = self
                        .disc
                        .as_ref()
                        .and_then(|d| d.tracks.get(i))
                        .map(|t| t.total_frames().saturating_sub(FRAMES_PER_SECTOR))
                        .unwrap_or(0);
                    self.play_index_at(i, frames.min(max));
                }
            }
            KeyCode::Char('x') => {
                self.save_resume(true);
                self.stop();
            }
            KeyCode::Char('n') => self.next_track(),
            KeyCode::Char('p') => self.prev_track(),
            KeyCode::Left => self.seek(if shift { -30 } else { -5 }),
            KeyCode::Right => self.seek(if shift { 30 } else { 5 }),
            KeyCode::Char('<') | KeyCode::Char(',') => self.seek(-30),
            KeyCode::Char('>') | KeyCode::Char('.') => self.seek(30),
            KeyCode::Char('+') | KeyCode::Char('=') => self.add_volume(5),
            KeyCode::Char('-') | KeyCode::Char('_') => self.add_volume(-5),
            KeyCode::Char('s') => {
                self.shuffle = !self.shuffle;
                self.rebuild_order();
                self.sync_continue();
                self.set_status(if self.shuffle {
                    "shuffle on"
                } else {
                    "shuffle off"
                });
            }
            KeyCode::Char('r') => {
                self.repeat = self.repeat.next();
                self.sync_continue();
                self.set_status(format!("repeat: {}", self.repeat.label()));
            }
            KeyCode::Char('t') => {
                self.theme_idx = (self.theme_idx + 1) % self.themes.len();
                let name = self.theme().name.clone();
                self.set_status(format!("theme: {name}"));
            }
            KeyCode::Char('v') => {
                let next = next_visualizer(self.cover_view, self.viz.kind);
                self.set_viz_kind(next);
                self.set_status(format!("visualizer: {}", self.viz.kind.name()));
            }
            KeyCode::Char('c') => self.cycle_cover(),
            KeyCode::Char('C') => self.next_cover_renderer(),
            KeyCode::Char('e') => self.eject(),
            KeyCode::Char('R') => self.open_rip(),
            KeyCode::Char('D') if self.demo => {
                self.backend.demo_cycle();
                self.set_status("demo: swapping disc…");
            }
            _ => {}
        }
    }

    // -- cover -------------------------------------------------------------

    /// Switch the visualizer kind. Nothing else follows: the cover, and the
    /// spinning cover's kitty frames, are independent of `v`.
    fn set_viz_kind(&mut self, kind: VizKind) {
        self.viz.kind = kind;
        self.sync_focus();
    }

    /// The renderer in use (`auto` resolved by the startup detection).
    pub fn cover_mode(&self) -> CoverMode {
        CoverMode::resolve(self.cover_renderer, self.kitty_auto)
    }

    /// The kitty image ID to draw for `picture_id` in a `cols` × `rows` box,
    /// once its upload is done.
    pub fn kitty_ready_id(&self, picture_id: u64, cols: u16, rows: u16) -> Option<u32> {
        self.kitty.ready_id(picture_id, cols, rows)
    }

    /// The kitty frame ID to draw for `picture_id` in a `cols` × `rows`
    /// spinning cover box at `angle`, once such a frame is uploaded.
    pub fn kitty_disc_id(&self, picture_id: u64, cols: u16, rows: u16, angle: f64) -> Option<u32> {
        self.kitty_disc.frame_id(picture_id, cols, rows, angle)
    }

    /// Look the current disc's cover up, unless it is off, already shown, or
    /// there is no disc. The plain demo disc gets the picture drawn in code
    /// and never touches the network; a `--disc-id` demo disc is real and is
    /// looked up like a real one.
    fn request_cover(&mut self) {
        if !self.cover_view.is_on() || matches!(self.cover, CoverState::Ready(_)) {
            return;
        }
        let Some(disc) = self.disc.as_ref() else {
            return;
        };
        if self.demo && disc.disc_id == demo::DEMO_DISC_ID {
            self.cover = CoverState::Ready(Picture::new(demo::cover(), None));
            return;
        }
        self.cover = CoverState::Loading;
        self.cover_pending += 1;
        self.cover_retry.due = None;
        cover::spawn_fetch(
            CoverRequest {
                disc_id: disc.disc_id.clone(),
                meta: self.meta.clone().unwrap_or_default(),
            },
            self.cover_tx.clone(),
        );
    }

    /// Forget the cover (new disc, disc gone) and delete its kitty image.
    fn reset_cover(&mut self) {
        self.cover = CoverState::Idle;
        self.cover_pending = 0;
        self.cover_retry = CoverRetry::default();
        self.cover_cache.clear();
        self.spin_cache.clear();
        self.kitty_clear();
        self.kitty_disc_clear();
    }

    /// Delete every kitty image. Only called outside `terminal.draw()`.
    fn kitty_clear(&mut self) {
        self.cover_square = None;
        let mut out = std::io::stdout().lock();
        if let Err(e) = self.kitty.clear(&mut out) {
            drop(out);
            self.set_status(format!("⚠ kitty: {e}"));
        }
    }

    /// Delete every kitty spinning cover frame. Only called outside
    /// `terminal.draw()`.
    fn kitty_disc_clear(&mut self) {
        self.disc_square = None;
        let mut out = std::io::stdout().lock();
        if let Err(e) = self.kitty_disc.clear(&mut out) {
            drop(out);
            self.set_status(format!("⚠ kitty: {e}"));
        }
    }

    /// The `c` key: static picture → spinning disc → off.
    fn cycle_cover(&mut self) {
        let next = self.cover_view.next();
        let prev = self.cover_view;
        self.cover_view = next;
        match next {
            CoverView::Static | CoverView::Spin => {
                if !prev.is_on() {
                    self.request_cover();
                }
                // The box changes between picture and disc: drop what was
                // uploaded for the old one.
                self.spin_cache.clear();
                self.kitty_clear();
                self.kitty_disc_clear();
                if next == CoverView::Spin {
                    // The discman is not offered while the cover spins.
                    let allowed = visualizer_for_cover(next, self.viz.kind);
                    if allowed != self.viz.kind {
                        self.set_viz_kind(allowed);
                    }
                }
            }
            CoverView::Off => {
                self.cover = CoverState::Idle;
                self.cover_retry = CoverRetry::default();
                self.spin_cache.clear();
                self.kitty_clear();
                self.kitty_disc_clear();
            }
        }
        self.sync_focus();
        self.set_status(format!("cover: {}", next.label()));
    }

    /// The `C` key (Shift+c): kitty → quarterblock → halfblock → braille → ascii, saved as
    /// an explicit choice.
    fn next_cover_renderer(&mut self) {
        let mode = self.cover_mode().next();
        self.cover_renderer = mode.renderer();
        if mode != CoverMode::Kitty {
            self.kitty_clear();
            self.kitty_disc_clear();
        }
        let note = if mode == CoverMode::Kitty && !self.kitty_auto {
            " (not detected, forced)"
        } else {
            ""
        };
        self.set_status(format!("cover renderer: {}{note}", mode.label()));
    }

    /// Ask for the kitty upload of the square drawn last frame and write
    /// whatever is due. Runs right after `terminal.draw()`.
    fn sync_kitty(&mut self) {
        let now = Instant::now();
        if self.cover_view.is_on() && self.cover_mode() == CoverMode::Kitty {
            if let (Some(p), Some(sq)) = (self.cover.picture(), self.cover_square) {
                self.kitty.want(p, sq.width, sq.height, now);
            }
        }
        if self.kitty.has_pending(now) {
            let mut out = std::io::stdout().lock();
            if let Err(e) = self.kitty.write_pending(&mut out, now) {
                drop(out);
                self.set_status(format!("⚠ kitty: {e}"));
            }
        }
        // The spinning cover's frames (V4), for the square drawn last frame.
        if wants_disc_frames(self.cover_view, self.cover_mode()) {
            if let (Some(p), Some(sq)) = (self.cover.picture(), self.disc_square) {
                let angle = self.viz.angle();
                self.kitty_disc.want(p, sq.width, sq.height, angle, now);
            }
        }
        if self.kitty_disc.has_pending(now) {
            let mut out = std::io::stdout().lock();
            if let Err(e) = self.kitty_disc.write_pending(&mut out, now) {
                drop(out);
                self.set_status(format!("⚠ kitty: {e}"));
            }
        }
    }

    // -- ripping -----------------------------------------------------------

    fn open_rip(&mut self) {
        let target = if let Some(d) = &self.disc {
            Some(rip::RipTarget::AudioCd {
                device: self.device.clone(),
                disc: d.clone(),
                meta: self.meta.clone(),
                demo: self.demo,
            })
        } else if let DriveState::Data(info) = &self.drive_state {
            Some(rip::RipTarget::Data {
                device: self.device.clone(),
                info: info.clone(),
                demo: self.demo,
            })
        } else {
            None
        };
        match target {
            Some(target) => {
                let methods = rip::methods_for(&target);
                self.rip = Some(RipPanel {
                    target,
                    methods,
                    sel: 0,
                    job: None,
                    confirm_cancel: false,
                });
            }
            None => self.set_status("nothing in the drive to rip"),
        }
    }

    fn on_rip_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if let Some(job) = self.rip.as_ref().and_then(|r| r.job.as_ref()) {
                job.cancel();
            }
            self.should_quit = true;
            return;
        }
        enum Act {
            None,
            Close,
            Start(rip::Method),
            Status(String),
        }
        let mut act = Act::None;
        let Some(panel) = self.rip.as_mut() else {
            return;
        };
        let running = panel.job.as_ref().map(|j| !j.finished());
        match running {
            // Choosing a method.
            None => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    panel.sel = panel.sel.checked_sub(1).unwrap_or(panel.methods.len() - 1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    panel.sel = (panel.sel + 1) % panel.methods.len();
                }
                KeyCode::Enter => {
                    let entry = &panel.methods[panel.sel];
                    act = match &entry.missing {
                        Some(msg) => Act::Status(format!("⚠ {msg}")),
                        None => Act::Start(entry.method),
                    };
                }
                KeyCode::Esc | KeyCode::Char('R') | KeyCode::Char('q') => act = Act::Close,
                _ => {}
            },
            // A job is running: only esc-esc (cancel) means anything.
            Some(true) => match key.code {
                KeyCode::Esc => {
                    if panel.confirm_cancel {
                        if let Some(job) = &panel.job {
                            job.cancel();
                        }
                    } else {
                        panel.confirm_cancel = true;
                    }
                }
                _ => panel.confirm_cancel = false,
            },
            // Finished: any key closes, surfacing the outcome in the status line.
            Some(false) => {
                if let Some(out) = panel
                    .job
                    .as_ref()
                    .and_then(|j| j.progress.lock().ok())
                    .and_then(|p| p.outcome.clone())
                {
                    act = Act::Status(match out {
                        Ok(msg) => format!("✓ {msg}"),
                        Err(e) => format!("✗ rip: {e}"),
                    });
                } else {
                    act = Act::Close;
                }
            }
        }
        match act {
            Act::None => {}
            Act::Close => self.rip = None,
            Act::Status(msg) => {
                // A status after a finished job also closes the panel.
                if matches!(running, Some(false)) {
                    self.rip = None;
                }
                self.set_status(msg);
            }
            Act::Start(method) => {
                self.save_resume(true);
                self.stop();
                let panel = self.rip.as_mut().expect("panel");
                panel.confirm_cancel = false;
                panel.job = Some(rip::start(
                    panel.target.clone(),
                    method,
                    self.rip_dir.clone(),
                ));
            }
        }
    }
}

/// Whether kitty frames of the spinning cover are wanted: only for the cover
/// box in spin mode with the kitty renderer.
fn wants_disc_frames(cover: CoverView, mode: CoverMode) -> bool {
    cover == CoverView::Spin && mode == CoverMode::Kitty
}

/// The one link between `c` and `v`: while the cover spins, the discman
/// visualizer (which would draw a second disc) is not offered.
/// `kind` itself if allowed, otherwise the next allowed one. Every other
/// cover state leaves the visualizer alone.
fn visualizer_for_cover(cover: CoverView, kind: VizKind) -> VizKind {
    kind.allowed(cover == CoverView::Spin)
}

/// The `v` key: the next visualizer in the cycle, skipping the discman only
/// while the cover spins.
fn next_visualizer(cover: CoverView, kind: VizKind) -> VizKind {
    kind.next_allowed(cover == CoverView::Spin)
}

/// The next `l` state. In the lower-left placement (`lower`) split and full
/// mean the same, so the key toggles off ↔ on; otherwise the cycle is off →
/// split → full → off, with split skipped when `split_ok` is false. A split
/// left over from a bigger window is drawn as full without room, so the key
/// then goes on to off, as from full.
fn next_lyrics_mode(cur: LyricsMode, lower: bool, split_ok: bool) -> LyricsMode {
    if lower || (cur == LyricsMode::Split && !split_ok) {
        if cur.is_on() {
            LyricsMode::Off
        } else {
            LyricsMode::Full
        }
    } else {
        cur.next(split_ok)
    }
}

/// `focus` as it applies to the visible panes: only while the track list
/// and the lyrics are both shown can the lyrics hold the focus.
fn effective_focus(focus: Focus, tracks_and_lyrics: bool) -> Focus {
    if tracks_and_lyrics {
        focus
    } else {
        Focus::Tracks
    }
}

/// Which pane ↑ ↓ PgUp PgDn Home End act on. With no lyrics pane the tracks
/// get them; when the lyrics fill the right column they do; otherwise the
/// focused pane.
fn scroll_target_for(plan: &LayoutPlan, focus: Focus) -> Focus {
    if plan.lyrics.is_none() {
        Focus::Tracks
    } else if plan.lyrics_placement == Some(LyricsPlacement::Right) && plan.tracks.is_none() {
        Focus::Lyrics
    } else {
        effective_focus(focus, plan.tracks_and_lyrics())
    }
}

/// The lookup query for track `i` of `disc`, from `meta`. `None` when there
/// is no metadata or the track is not in it: we never search for "Track 03".
/// The artist is the track artist, falling back to the album artist (this
/// matters on compilations).
fn lyrics_query_for(disc: &DiscInfo, meta: Option<&DiscMeta>, i: usize) -> Option<LyricsQuery> {
    let m = meta?;
    let t = disc.tracks.get(i).filter(|t| !t.is_data)?;
    let mi = disc.audio_indices().iter().position(|&x| x == i)?;
    let mt = m.tracks.get(mi)?;
    let artist = mt
        .artist
        .clone()
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| m.artist.clone());
    if artist.trim().is_empty() || mt.title.trim().is_empty() {
        return None;
    }
    Some(LyricsQuery {
        artist,
        title: mt.title.clone(),
        album: m.album.clone(),
        duration_secs: u32::try_from(t.duration_secs()).unwrap_or(u32::MAX),
    })
}

/// What the lyrics pane should be showing: the playing track, its query and
/// whether the disc's metadata is still being looked up. `None` when nothing
/// plays. Equal results mean "nothing changed", so a seek (which re-runs
/// `play_index_at()` on the same track) sends no new request.
fn lyrics_ask_for(
    disc: Option<&DiscInfo>,
    current: Option<usize>,
    meta: Option<&DiscMeta>,
    meta_state: MetaState,
    demo: bool,
) -> Option<LyricsAsk> {
    let (d, i) = disc.zip(current)?;
    let meta_pending = !demo
        && meta.is_none()
        && matches!(meta_state, MetaState::Looking | MetaState::Retrying { .. });
    Some(LyricsAsk {
        key: LyricsKey {
            disc_id: d.disc_id.clone(),
            track: i,
        },
        track_no: u32::from(d.tracks.get(i).map(|t| t.number).unwrap_or(0)),
        query: lyrics_query_for(d, meta, i),
        meta_pending,
    })
}

/// Step of the `[` / `]` lyrics sync keys.
const LYRICS_OFFSET_STEP_MS: i32 = 250;
/// Largest track offset the keys reach either way.
const LYRICS_OFFSET_MAX_MS: i32 = 60_000;

/// What the lyrics pane is synced to: the playing track, its lookup query and
/// whether the disc's metadata is still being looked up. A change of any part
/// means a new request (or a new local state).
#[derive(Clone, Debug, PartialEq, Eq)]
struct LyricsAsk {
    key: LyricsKey,
    track_no: u32,
    query: Option<LyricsQuery>,
    meta_pending: bool,
}

#[derive(Debug)]
enum LyricsAction {
    /// Metadata is still on its way: show "searching", ask nothing yet.
    Wait,
    /// Known without asking the thread.
    Show(LyricsState),
    /// Ask the lyrics thread.
    Request(LyricsRequest),
}

/// L4: what to do for a changed `ask`. Demo discs always go to the thread
/// (which answers from `demo::lyrics`, never the network); a disc without
/// usable metadata gets NoMeta once its lookup has finished.
fn lyrics_action(ask: &LyricsAsk, demo: bool) -> LyricsAction {
    let req = || LyricsRequest {
        key: ask.key.clone(),
        track_no: ask.track_no,
        query: ask.query.clone(),
        demo,
    };
    if demo || ask.query.is_some() {
        LyricsAction::Request(req())
    } else if ask.meta_pending {
        LyricsAction::Wait
    } else {
        LyricsAction::Show(LyricsState::NoMeta)
    }
}

/// L4: an answer is applied only while its track is still the shown one; an
/// answer for a track the user has already left is dropped. (Two answers for
/// the same track arrive in request order, so the newest one wins.)
fn accepts_lyrics_answer(shown: Option<&LyricsKey>, ans: &LyricsAnswer) -> bool {
    shown == Some(&ans.key)
}

/// The lyrics clock: position of `snap` in ms when the shown lyrics are for
/// the current track and the player's snapshot is on that track too, else 0.
/// Track and position are read as one unit because in a gapless run the
/// player crosses into the next track on its own (`current` follows only
/// before each draw), and right after a `Play` the snapshot can still show
/// the previous track; either way the position belongs to another track.
fn lyrics_pos_for(shown: Option<&LyricsKey>, current: Option<usize>, snap: Snapshot) -> i64 {
    match (shown, current) {
        (Some(k), Some(cur)) if k.track == cur && snap.track_index == cur => {
            (snap.pos_frames as f64 * 1000.0 / f64::from(SRC_RATE)) as i64
        }
        _ => 0,
    }
}

/// New track offset after a `[` / `]` press, kept within +-60 s.
fn shifted_offset(offset_ms: i32, delta_ms: i32) -> i32 {
    offset_ms
        .saturating_add(delta_ms)
        .clamp(-LYRICS_OFFSET_MAX_MS, LYRICS_OFFSET_MAX_MS)
}

/// F7: an answer is applied only while the disc it was asked for is still
/// the one in the drive.
fn accepts_meta_event(current_disc_id: Option<&str>, ev: &MetaEvent) -> bool {
    current_disc_id == Some(ev.disc_id())
}

/// Next lookup state after a failed try, given the number of failed tries so
/// far. Transport errors back off via `meta::retry_delay`; NotFound is final.
/// Returns the new state and the new failure counter.
fn state_after_failure(prev_attempt: u32, error: &LookupError, now: Instant) -> (MetaState, u32) {
    match error {
        LookupError::NotFound(_) => (MetaState::NotFound, 0),
        LookupError::Transport(_) => {
            let attempt = prev_attempt.saturating_add(1);
            (
                MetaState::Retrying {
                    attempt,
                    next_at: now + meta::retry_delay(attempt),
                },
                attempt,
            )
        }
    }
}

/// An input to the F6 lookup state machine of the current disc.
#[derive(Clone, Copy, Debug)]
enum MetaInput<'a> {
    /// A lookup was started; `manual` (the `m` key) resets the failure counter.
    Started { manual: bool },
    /// The lookup answered with metadata.
    Loaded,
    /// The lookup failed.
    Failed(&'a LookupError),
}

/// Failed cover lookups in a row after which only `m`, `c` or a new disc asks
/// again. Unlike the metadata a cover is not worth asking for all evening.
const COVER_TRIES: u32 = 5;

/// Automatic retry of a failed cover lookup, spaced like the metadata's.
#[derive(Debug, Default)]
struct CoverRetry {
    /// Failed tries since the last success / new metadata / new disc.
    attempt: u32,
    due: Option<Instant>,
}

impl CoverRetry {
    /// Schedule the next try after a failure. Returns the status text: only
    /// the first failure and giving up are worth a message.
    fn failed(&mut self, msg: String, now: Instant) -> Option<String> {
        self.attempt += 1;
        if self.attempt >= COVER_TRIES {
            self.due = None;
            return Some(msg);
        }
        self.due = Some(now + meta::retry_delay(self.attempt));
        (self.attempt == 1).then(|| format!("{msg}, retrying"))
    }

    /// Whether the scheduled try is due; it is then no longer scheduled.
    fn take_due(&mut self, now: Instant) -> bool {
        let due = self.due.is_some_and(|at| now >= at);
        if due {
            self.due = None;
        }
        due
    }
}

/// C7: apply a cover answer for the current disc. `pending` counts the
/// requests still running; a Missing or Failed answer only shows once none
/// is left (a request made before the metadata arrived answers Missing, the
/// one made after may still find a picture), and never replaces a picture.
/// While the cover is off answers are dropped. Returns a status-line text.
fn cover_transition(
    state: &mut CoverState,
    pending: &mut usize,
    cover_on: bool,
    ev: CoverEvent,
) -> Option<String> {
    *pending = pending.saturating_sub(1);
    if !cover_on {
        return None;
    }
    let keep = matches!(state, CoverState::Ready(_)) || *pending > 0;
    match ev {
        CoverEvent::Loaded { picture, .. } => {
            *state = CoverState::Ready(picture);
            None
        }
        CoverEvent::Missing { .. } => {
            if !keep {
                *state = CoverState::Missing;
            }
            None
        }
        CoverEvent::Failed { error, .. } => {
            if keep {
                return None;
            }
            *state = CoverState::Missing;
            Some(format!("cover: {error}"))
        }
    }
}

/// F6: advance the lookup state of the current disc. `have_meta` says whether
/// metadata is already shown (a failed manual refresh must not demote it).
/// Returns the status-line text for a failure, `None` otherwise.
fn meta_transition(
    state: &mut MetaState,
    attempt: &mut u32,
    input: MetaInput,
    have_meta: bool,
    now: Instant,
) -> Option<&'static str> {
    match input {
        MetaInput::Started { manual } => {
            if manual {
                *attempt = 0;
            }
            *state = MetaState::Looking;
            None
        }
        MetaInput::Loaded => {
            *attempt = 0;
            *state = MetaState::Loaded;
            None
        }
        MetaInput::Failed(error) if have_meta => {
            *attempt = 0;
            *state = MetaState::Loaded;
            Some(match error {
                LookupError::NotFound(_) => "metadata: not found, keeping current",
                LookupError::Transport(_) => "metadata: network error, keeping current",
            })
        }
        MetaInput::Failed(error) => {
            let (next, n) = state_after_failure(*attempt, error, now);
            *state = next;
            *attempt = n;
            Some(match error {
                LookupError::NotFound(_) => "metadata: not found, m to retry",
                LookupError::Transport(_) => "metadata: network error, retrying",
            })
        }
    }
}

/// F9: the parenthesised text of the album line while no metadata is known.
fn meta_state_text(state: MetaState, now: Instant) -> Option<String> {
    match state {
        MetaState::Looking => Some("looking up…".into()),
        MetaState::Retrying { next_at, .. } => {
            let left = next_at.saturating_duration_since(now);
            let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
            Some(format!("retrying in {} s…", secs.max(1)))
        }
        MetaState::NotFound => Some("not found, m to retry".into()),
        MetaState::Loaded => None,
    }
}

/// F8: late metadata also reaches an open rip panel, but only if its job has
/// not started (a running job keeps the snapshot it was started with).
fn refresh_rip_meta(rip: &mut Option<RipPanel>, new_meta: &DiscMeta) {
    if let Some(panel) = rip.as_mut().filter(|p| p.job.is_none()) {
        if let rip::RipTarget::AudioCd { meta, .. } = &mut panel.target {
            *meta = Some(new_meta.clone());
        }
    }
}

fn cdparanoia_available() -> bool {
    std::process::Command::new("cdparanoia")
        .arg("-V")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok()
}

/// Write `now` to the config at `path` if it differs from `saved`, then make
/// `now` the new baseline. On error the baseline still moves, so a broken file
/// does not cause a retry (and a fresh status message) every second; the next
/// real change tries again. Returns the status message on error.
fn sync_settings(path: &Path, saved: &mut Settings, now: Settings) -> Option<String> {
    if now == *saved {
        return None;
    }
    let res = Config::save_changes(path, saved, &now);
    *saved = now;
    res.err().map(|e| format!("⚠ config not saved: {e:#}"))
}

/// How long a stale player snapshot is ignored after a `Play`.
const PLAY_SETTLE: Duration = Duration::from_secs(1);

/// Whether the player should play through track boundaries: only when the
/// next track is simply the following one (no shuffle, no repeat-one).
/// `Repeat::Off` and `Repeat::Disc` both continue; the wrap from the last
/// track to the first is never inside a run (the run ends there).
fn continue_run(shuffle: bool, repeat: Repeat) -> bool {
    !shuffle && repeat != Repeat::Track
}

/// The segments of the gapless run that starts at track `i`: that track and
/// every following one while it is audio, numbered consecutively and starting
/// exactly where the previous one ends on the disc (a data track or the
/// CD-Extra session gap ends the run). `None` for a data or missing track.
pub(crate) fn run_segments(d: &DiscInfo, i: usize) -> Option<Vec<Segment>> {
    let first = d.tracks.get(i)?;
    if first.is_data {
        return None;
    }
    let mut segments = vec![Segment {
        track_index: i,
        frames: first.total_frames(),
    }];
    let mut prev = first;
    for (k, t) in d.tracks.iter().enumerate().skip(i + 1) {
        let contiguous = !t.is_data
            && t.number == prev.number.wrapping_add(1)
            && t.start_lba == prev.start_lba + prev.sectors;
        if !contiguous {
            break;
        }
        segments.push(Segment {
            track_index: k,
            frames: t.total_frames(),
        });
        prev = t;
    }
    Some(segments)
}

/// Decide whether `current` has to move to follow the player's snapshot.
/// Returns the new track, if any. While a `Play` is awaited the snapshot may
/// still show the old track, so it is ignored until it shows the awaited
/// one (or `PLAY_SETTLE` has passed). `ended` reads the snapshot whatever
/// the state (a finished run is not "playing" any more).
fn followed_track(
    current: Option<usize>,
    snap: Snapshot,
    ended: bool,
    awaiting: &mut Option<(usize, Instant)>,
    now: Instant,
) -> Option<usize> {
    let cur = current?;
    if !ended && snap.state == State::Stopped {
        return None;
    }
    if let Some((track, since)) = *awaiting {
        if snap.track_index == track || now.duration_since(since) >= PLAY_SETTLE {
            *awaiting = None;
        } else {
            return None;
        }
    }
    (snap.track_index != cur).then_some(snap.track_index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cd::TrackInfo;

    fn single_track_disc(id: &str) -> DiscInfo {
        DiscInfo {
            tracks: vec![TrackInfo {
                number: 1,
                start_lba: 0,
                sectors: 7500,
                is_data: false,
            }],
            lead_out_lba: 7500,
            disc_id: id.into(),
        }
    }

    fn meta(album: &str) -> DiscMeta {
        DiscMeta {
            artist: "Artist".into(),
            album: album.into(),
            year: None,
            tracks: Vec::new(),
            source: "musicbrainz".into(),
            ..Default::default()
        }
    }

    fn transport() -> LookupError {
        LookupError::Transport("timeout".into())
    }

    fn panel(m: Option<DiscMeta>, job: Option<rip::RipJob>) -> RipPanel {
        RipPanel {
            target: rip::RipTarget::AudioCd {
                device: "/dev/null".into(),
                disc: single_track_disc("a"),
                meta: m,
                demo: true,
            },
            methods: Vec::new(),
            sel: 0,
            job,
            confirm_cancel: false,
        }
    }

    fn panel_meta(p: &RipPanel) -> Option<&DiscMeta> {
        match &p.target {
            rip::RipTarget::AudioCd { meta, .. } => meta.as_ref(),
            _ => None,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("spndl-app-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sync_writes_changes_and_moves_baseline() {
        let dir = temp_dir("sync");
        let path = dir.join("config.toml");
        Config::ensure_file(&path).unwrap();
        let mut saved = Settings::default();
        let mut now = saved.clone();
        now.volume = 42;
        now.shuffle = true;
        assert_eq!(sync_settings(&path, &mut saved, now.clone()), None);
        assert_eq!(saved, now);
        let cfg = Config::load_from(&path);
        assert_eq!(cfg.volume, 42);
        assert!(cfg.shuffle);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// What `current_settings` writes must select the same theme and
    /// visualizer again on the next start.
    #[test]
    fn saved_theme_and_visualizer_round_trip() {
        let themes = theme::builtins();
        for (i, t) in themes.iter().enumerate() {
            assert_eq!(theme::find_theme(&themes, &t.name), Some(i), "{}", t.name);
        }
        for kind in [
            VizKind::Spectrum,
            VizKind::Vu,
            VizKind::Scope,
            VizKind::Discman,
            VizKind::Off,
        ] {
            assert_eq!(VizKind::from_name(kind.name()), Some(kind));
        }
    }

    #[test]
    fn sync_is_quiet_when_unchanged() {
        let dir = temp_dir("quiet");
        let path = dir.join("config.toml");
        let mut saved = Settings::default();
        assert_eq!(sync_settings(&path, &mut saved, Settings::default()), None);
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sync_reports_errors_and_does_not_retry() {
        let dir = temp_dir("err");
        let path = dir.join("config.toml");
        let broken = "volume = [unterminated\n";
        std::fs::write(&path, broken).unwrap();
        let mut saved = Settings::default();
        let mut now = saved.clone();
        now.volume = 10;
        let msg = sync_settings(&path, &mut saved, now.clone()).expect("error expected");
        assert!(msg.starts_with("⚠ config not saved:"), "{msg}");
        assert_eq!(saved, now);
        // Baseline moved: the same state is not retried.
        assert_eq!(sync_settings(&path, &mut saved, now), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_answer_is_dropped() {
        let ev = MetaEvent::Loaded {
            disc_id: "old".into(),
            meta: meta("Old"),
        };
        assert!(!accepts_meta_event(Some("new"), &ev));
        assert!(!accepts_meta_event(None, &ev));
        assert!(accepts_meta_event(Some("old"), &ev));
        let failed = MetaEvent::Failed {
            disc_id: "old".into(),
            error: transport(),
        };
        assert!(!accepts_meta_event(Some("new"), &failed));
        assert!(accepts_meta_event(Some("old"), &failed));
    }

    #[test]
    fn transport_failures_back_off_then_load_resets() {
        let now = Instant::now();
        // Looking + Transport -> Retrying attempt 1 (3 s).
        let (st, n) = state_after_failure(0, &transport(), now);
        assert_eq!(n, 1);
        assert_eq!(
            st,
            MetaState::Retrying {
                attempt: 1,
                next_at: now + Duration::from_secs(3)
            }
        );
        // The next failure -> attempt 2 (10 s).
        let (st, n) = state_after_failure(n, &transport(), now);
        assert_eq!(n, 2);
        assert_eq!(
            st,
            MetaState::Retrying {
                attempt: 2,
                next_at: now + Duration::from_secs(10)
            }
        );
        // Later attempts settle at 60 s.
        let (st, _) = state_after_failure(9, &transport(), now);
        assert_eq!(
            st,
            MetaState::Retrying {
                attempt: 10,
                next_at: now + Duration::from_secs(60)
            }
        );
    }

    #[test]
    fn state_machine_sequence() {
        let now = Instant::now();
        let mut st = MetaState::Looking;
        let mut n = 0;
        let start = |st: &mut MetaState, n: &mut u32, manual| {
            meta_transition(st, n, MetaInput::Started { manual }, false, now)
        };
        let fail = |st: &mut MetaState, n: &mut u32, e: &LookupError| {
            meta_transition(st, n, MetaInput::Failed(e), false, now)
        };

        // Looking + Transport -> Retrying attempt 1.
        start(&mut st, &mut n, false);
        assert_eq!(st, MetaState::Looking);
        assert_eq!(
            fail(&mut st, &mut n, &transport()),
            Some("metadata: network error, retrying")
        );
        assert!(matches!(st, MetaState::Retrying { attempt: 1, .. }));
        // Automatic retry keeps the counter; the next failure is attempt 2.
        start(&mut st, &mut n, false);
        assert_eq!(st, MetaState::Looking);
        fail(&mut st, &mut n, &transport());
        assert_eq!(
            st,
            MetaState::Retrying {
                attempt: 2,
                next_at: now + Duration::from_secs(10)
            }
        );
        // Loaded resets the counter.
        start(&mut st, &mut n, false);
        meta_transition(&mut st, &mut n, MetaInput::Loaded, true, now);
        assert_eq!(st, MetaState::Loaded);
        assert_eq!(n, 0);

        // A manual start from Retrying goes to Looking and resets the counter.
        let mut st = MetaState::Looking;
        let mut n = 0;
        fail(&mut st, &mut n, &transport());
        start(&mut st, &mut n, false);
        fail(&mut st, &mut n, &transport());
        assert_eq!(n, 2);
        start(&mut st, &mut n, true);
        assert_eq!((st, n), (MetaState::Looking, 0));
        fail(&mut st, &mut n, &transport());
        assert!(matches!(st, MetaState::Retrying { attempt: 1, .. }));

        // Looking + NotFound -> NotFound; `m` still works from there.
        let mut st = MetaState::Looking;
        let mut n = 0;
        let nf = LookupError::NotFound("none".into());
        assert_eq!(
            fail(&mut st, &mut n, &nf),
            Some("metadata: not found, m to retry")
        );
        assert_eq!(st, MetaState::NotFound);
        start(&mut st, &mut n, true);
        assert_eq!(st, MetaState::Looking);
    }

    #[test]
    fn failed_refresh_keeps_loaded_metadata() {
        let now = Instant::now();
        let mut st = MetaState::Loaded;
        let mut n = 0;
        meta_transition(
            &mut st,
            &mut n,
            MetaInput::Started { manual: true },
            true,
            now,
        );
        let msg = meta_transition(&mut st, &mut n, MetaInput::Failed(&transport()), true, now);
        assert_eq!(st, MetaState::Loaded);
        assert_eq!(msg, Some("metadata: network error, keeping current"));
        let nf = LookupError::NotFound("none".into());
        let msg = meta_transition(&mut st, &mut n, MetaInput::Failed(&nf), true, now);
        assert_eq!(st, MetaState::Loaded);
        assert_eq!(msg, Some("metadata: not found, keeping current"));
    }

    #[test]
    fn not_found_is_final() {
        let (st, n) = state_after_failure(2, &LookupError::NotFound("none".into()), Instant::now());
        assert_eq!(st, MetaState::NotFound);
        assert_eq!(n, 0);
    }

    #[test]
    fn rip_panel_target_refreshed_only_before_job_starts() {
        let new = meta("New");
        let mut open = Some(panel(None, None));
        refresh_rip_meta(&mut open, &new);
        let p = open.as_ref().unwrap();
        assert_eq!(panel_meta(p).map(|m| m.album.as_str()), Some("New"));
        assert!(p.target.headline().contains("Artist — New"));

        let mut running = Some(panel(None, Some(rip::RipJob::idle_for_test())));
        refresh_rip_meta(&mut running, &new);
        assert!(panel_meta(running.as_ref().unwrap()).is_none());

        let mut running = Some(panel(Some(meta("Old")), Some(rip::RipJob::idle_for_test())));
        refresh_rip_meta(&mut running, &new);
        assert_eq!(
            panel_meta(running.as_ref().unwrap()).map(|m| m.album.as_str()),
            Some("Old")
        );

        let mut none = None;
        refresh_rip_meta(&mut none, &new);
        assert!(none.is_none());
    }

    fn pic(v: u8) -> Picture {
        Picture::new(
            image::RgbImage::from_pixel(2, 2, image::Rgb([v, v, v])),
            None,
        )
    }

    fn loaded(v: u8) -> CoverEvent {
        CoverEvent::Loaded {
            disc_id: "d".into(),
            picture: pic(v),
        }
    }

    fn missing() -> CoverEvent {
        CoverEvent::Missing {
            disc_id: "d".into(),
        }
    }

    fn failed() -> CoverEvent {
        CoverEvent::Failed {
            disc_id: "d".into(),
            error: "timeout".into(),
        }
    }

    #[test]
    fn a_failed_cover_is_retried_a_few_times() {
        let t0 = Instant::now();
        let mut r = CoverRetry::default();
        assert!(!r.take_due(t0));
        assert_eq!(
            r.failed("cover: HTTP 503".into(), t0).as_deref(),
            Some("cover: HTTP 503, retrying")
        );
        assert!(!r.take_due(t0 + Duration::from_secs(2)));
        assert!(r.take_due(t0 + Duration::from_secs(3)));
        // Taken once, not again until the next failure.
        assert!(!r.take_due(t0 + Duration::from_secs(100)));
        for _ in 2..COVER_TRIES {
            assert_eq!(r.failed("x".into(), t0), None);
            assert!(r.due.is_some());
        }
        assert_eq!(r.failed("cover: x".into(), t0).as_deref(), Some("cover: x"));
        assert!(!r.take_due(t0 + Duration::from_secs(1000)));
    }

    #[test]
    fn cover_answer_sets_the_state() {
        let mut st = CoverState::Loading;
        let mut n = 1;
        assert_eq!(cover_transition(&mut st, &mut n, true, loaded(7)), None);
        assert_eq!(st.picture().map(|p| p.id), Some(pic(7).id));
        assert_eq!(n, 0);

        let mut st = CoverState::Loading;
        let mut n = 1;
        cover_transition(&mut st, &mut n, true, missing());
        assert!(matches!(st, CoverState::Missing));

        let mut st = CoverState::Loading;
        let mut n = 1;
        let msg = cover_transition(&mut st, &mut n, true, failed());
        assert!(matches!(st, CoverState::Missing));
        assert_eq!(msg.as_deref(), Some("cover: timeout"));
    }

    /// The early request (before metadata) answers Missing while the later
    /// one is still running: keep loading, then take the picture.
    #[test]
    fn early_missing_waits_for_the_later_request() {
        let mut st = CoverState::Loading;
        let mut n = 2;
        cover_transition(&mut st, &mut n, true, missing());
        assert!(matches!(st, CoverState::Loading));
        // The last answer decides.
        assert!(cover_transition(&mut st, &mut n, true, failed()).is_some());
        assert!(matches!(st, CoverState::Missing));
        let mut st = CoverState::Loading;
        let mut n = 2;
        cover_transition(&mut st, &mut n, true, missing());
        cover_transition(&mut st, &mut n, true, loaded(3));
        assert!(st.picture().is_some());
    }

    #[test]
    fn a_picture_is_never_replaced_by_missing_or_failed() {
        let mut st = CoverState::Ready(pic(1));
        let mut n = 0;
        cover_transition(&mut st, &mut n, true, missing());
        assert_eq!(cover_transition(&mut st, &mut n, true, failed()), None);
        assert_eq!(st.picture().map(|p| p.id), Some(pic(1).id));
        assert_eq!(n, 0, "the counter never underflows");
    }

    #[test]
    fn answers_are_dropped_while_the_cover_is_off() {
        let mut st = CoverState::Idle;
        let mut n = 1;
        assert_eq!(cover_transition(&mut st, &mut n, false, loaded(2)), None);
        assert!(matches!(st, CoverState::Idle));
        assert_eq!(n, 0);
    }

    #[test]
    fn saved_cover_renderer_round_trips() {
        for mode in [
            CoverMode::Kitty,
            CoverMode::Quarterblock,
            CoverMode::Halfblock,
            CoverMode::Braille,
            CoverMode::Ascii,
        ] {
            assert_eq!(CoverMode::resolve(mode.renderer(), false), mode);
            assert_eq!(CoverMode::resolve(mode.renderer(), true), mode);
        }
        assert_eq!(
            CoverMode::resolve(CoverRenderer::Auto, true),
            CoverMode::Kitty
        );
        assert_eq!(
            CoverMode::resolve(CoverRenderer::Auto, false),
            CoverMode::Halfblock
        );
    }

    #[test]
    fn the_cover_renderer_cycle_order() {
        let mut m = CoverMode::Kitty;
        let mut seen = Vec::new();
        for _ in 0..5 {
            m = m.next();
            seen.push(m);
        }
        assert_eq!(
            seen,
            [
                CoverMode::Quarterblock,
                CoverMode::Halfblock,
                CoverMode::Braille,
                CoverMode::Ascii,
                CoverMode::Kitty
            ]
        );
    }

    #[test]
    fn state_text_per_state() {
        let now = Instant::now();
        assert_eq!(
            meta_state_text(MetaState::Looking, now).as_deref(),
            Some("looking up…")
        );
        assert_eq!(
            meta_state_text(MetaState::NotFound, now).as_deref(),
            Some("not found, m to retry")
        );
        assert_eq!(meta_state_text(MetaState::Loaded, now), None);
        let retry = |secs_ms: u64| MetaState::Retrying {
            attempt: 2,
            next_at: now + Duration::from_millis(secs_ms),
        };
        assert_eq!(
            meta_state_text(retry(10_000), now).as_deref(),
            Some("retrying in 10 s…")
        );
        // Rounded up, never below 1 s, and no underflow once the time has passed.
        assert_eq!(
            meta_state_text(retry(9_100), now).as_deref(),
            Some("retrying in 10 s…")
        );
        assert_eq!(
            meta_state_text(retry(100), now).as_deref(),
            Some("retrying in 1 s…")
        );
        assert_eq!(
            meta_state_text(retry(0), now).as_deref(),
            Some("retrying in 1 s…")
        );
    }

    fn track(number: u8, start_lba: u32, sectors: u32, is_data: bool) -> TrackInfo {
        TrackInfo {
            number,
            start_lba,
            sectors,
            is_data,
        }
    }

    fn disc(tracks: Vec<TrackInfo>) -> DiscInfo {
        let lead_out_lba = tracks.last().map(|t| t.start_lba + t.sectors).unwrap_or(0);
        DiscInfo {
            tracks,
            lead_out_lba,
            disc_id: "test".into(),
        }
    }

    fn indices(segs: &[Segment]) -> Vec<usize> {
        segs.iter().map(|s| s.track_index).collect()
    }

    #[test]
    fn run_covers_the_rest_of_an_audio_disc() {
        let d = disc(vec![
            track(1, 0, 1000, false),
            track(2, 1000, 2000, false),
            track(3, 3000, 500, false),
        ]);
        let run = run_segments(&d, 0).unwrap();
        assert_eq!(indices(&run), vec![0, 1, 2]);
        assert_eq!(run[1].frames, 2000 * FRAMES_PER_SECTOR);
        assert_eq!(run[1].frames, d.tracks[1].total_frames());
        assert_eq!(indices(&run_segments(&d, 1).unwrap()), vec![1, 2]);
    }

    #[test]
    fn run_from_the_last_track_is_one_segment() {
        let d = disc(vec![track(1, 0, 1000, false), track(2, 1000, 700, false)]);
        let run = run_segments(&d, 1).unwrap();
        assert_eq!(indices(&run), vec![1]);
        assert_eq!(run[0].frames, 700 * FRAMES_PER_SECTOR);
    }

    #[test]
    fn run_stops_before_a_data_track() {
        // Mixed-mode disc: data track in the middle (still contiguous LBAs).
        let d = disc(vec![
            track(1, 0, 1000, false),
            track(2, 1000, 1000, false),
            track(3, 2000, 4000, true),
            track(4, 6000, 800, false),
        ]);
        assert_eq!(indices(&run_segments(&d, 0).unwrap()), vec![0, 1]);
        assert!(
            run_segments(&d, 2).is_none(),
            "a data track is not playable"
        );
        assert_eq!(indices(&run_segments(&d, 3).unwrap()), vec![3]);
    }

    #[test]
    fn run_stops_at_a_cd_extra_session_gap() {
        // CD-Extra: the data session starts after a gap, so the audio
        // session's last track ends where the gap begins; a stray audio-looking
        // entry past the gap must not join the run.
        let d = disc(vec![
            track(1, 0, 1000, false),
            track(2, 1000, 1000, false),
            track(3, 2000 + 11400, 500, false),
        ]);
        assert_eq!(indices(&run_segments(&d, 0).unwrap()), vec![0, 1]);
        assert_eq!(indices(&run_segments(&d, 2).unwrap()), vec![2]);
    }

    #[test]
    fn run_stops_when_track_numbers_skip() {
        let d = disc(vec![track(1, 0, 1000, false), track(3, 1000, 1000, false)]);
        assert_eq!(indices(&run_segments(&d, 0).unwrap()), vec![0]);
    }

    #[test]
    fn run_for_a_missing_track_is_none() {
        let d = disc(vec![track(1, 0, 1000, false)]);
        assert!(run_segments(&d, 5).is_none());
    }

    #[test]
    fn demo_disc_is_one_run() {
        let d = demo::disc_info();
        let run = run_segments(&d, 0).unwrap();
        assert_eq!(run.len(), d.tracks.len());
    }

    #[test]
    fn continue_follows_shuffle_and_repeat() {
        assert!(continue_run(false, Repeat::Off));
        assert!(continue_run(false, Repeat::Disc));
        assert!(!continue_run(false, Repeat::Track));
        assert!(!continue_run(true, Repeat::Off));
        assert!(!continue_run(true, Repeat::Disc));
        assert!(!continue_run(true, Repeat::Track));
    }

    fn snap(state: State, track_index: usize) -> Snapshot {
        Snapshot {
            state,
            track_index,
            pos_frames: 0,
        }
    }

    #[test]
    fn follow_moves_to_the_players_track() {
        let mut aw = None;
        let now = Instant::now();
        assert_eq!(
            followed_track(Some(1), snap(State::Playing, 2), false, &mut aw, now),
            Some(2)
        );
        assert_eq!(
            followed_track(Some(2), snap(State::Paused, 3), false, &mut aw, now),
            Some(3)
        );
        assert_eq!(
            followed_track(Some(2), snap(State::Playing, 2), false, &mut aw, now),
            None
        );
    }

    #[test]
    fn follow_ignores_stopped_and_idle() {
        let mut aw = None;
        let now = Instant::now();
        assert_eq!(
            followed_track(Some(1), snap(State::Stopped, 0), false, &mut aw, now),
            None
        );
        assert_eq!(
            followed_track(None, snap(State::Playing, 4), false, &mut aw, now),
            None
        );
        // After a finished run the state does not matter.
        assert_eq!(
            followed_track(Some(1), snap(State::Stopped, 5), true, &mut aw, now),
            Some(5)
        );
    }

    #[test]
    fn follow_waits_for_an_awaited_play() {
        let t0 = Instant::now();
        let mut aw = Some((4, t0));
        // The engine still reports the old track: not a track change.
        assert_eq!(
            followed_track(Some(4), snap(State::Playing, 1), false, &mut aw, t0),
            None
        );
        assert!(aw.is_some());
        // It caught up: the wait is over, nothing to move.
        assert_eq!(
            followed_track(Some(4), snap(State::Playing, 4), false, &mut aw, t0),
            None
        );
        assert!(aw.is_none());
        // A later boundary is followed again.
        assert_eq!(
            followed_track(Some(4), snap(State::Playing, 5), false, &mut aw, t0),
            Some(5)
        );
    }

    #[test]
    fn follow_gives_up_waiting_after_the_timeout() {
        let t0 = Instant::now();
        let mut aw = Some((4, t0));
        let later = t0 + PLAY_SETTLE + Duration::from_millis(1);
        assert_eq!(
            followed_track(Some(4), snap(State::Playing, 1), false, &mut aw, later),
            Some(1)
        );
        assert!(aw.is_none());
    }

    fn disc3(id: &str) -> DiscInfo {
        let t = |number: u8, start: u32, is_data: bool| TrackInfo {
            number,
            start_lba: start,
            sectors: 75 * 200,
            is_data,
        };
        DiscInfo {
            tracks: vec![t(1, 0, false), t(2, 15_000, false), t(3, 30_000, true)],
            lead_out_lba: 45_000,
            disc_id: id.into(),
        }
    }

    fn meta_tracks() -> DiscMeta {
        DiscMeta {
            artist: "Album Artist".into(),
            album: "The Album".into(),
            tracks: vec![
                crate::meta::TrackMeta {
                    title: "First".into(),
                    artist: None,
                },
                crate::meta::TrackMeta {
                    title: "Second".into(),
                    artist: Some("Guest".into()),
                },
            ],
            ..meta("The Album")
        }
    }

    #[test]
    fn lyrics_query_uses_track_artist_with_album_fallback() {
        let d = disc3("d");
        let m = meta_tracks();
        let q0 = lyrics_query_for(&d, Some(&m), 0).unwrap();
        assert_eq!(q0.artist, "Album Artist");
        assert_eq!(q0.title, "First");
        assert_eq!(q0.album, "The Album");
        assert_eq!(q0.duration_secs, 200);
        let q1 = lyrics_query_for(&d, Some(&m), 1).unwrap();
        assert_eq!(q1.artist, "Guest");
        assert_eq!(q1.title, "Second");
        // No metadata, a data track, or an index past the disc: no query.
        assert_eq!(lyrics_query_for(&d, None, 0), None);
        assert_eq!(lyrics_query_for(&d, Some(&m), 2), None);
        assert_eq!(lyrics_query_for(&d, Some(&m), 9), None);
        // Metadata without the track (short list) or with a blank title.
        let mut short = meta_tracks();
        short.tracks.truncate(1);
        assert_eq!(lyrics_query_for(&d, Some(&short), 1), None);
        short.tracks[0].title = "  ".into();
        assert_eq!(lyrics_query_for(&d, Some(&short), 0), None);
    }

    #[test]
    fn lyrics_ask_is_stable_across_seeks_and_changes_with_track_or_meta() {
        let d = disc3("d");
        let m = meta_tracks();
        let ask = |cur, meta: Option<&DiscMeta>, st| lyrics_ask_for(Some(&d), cur, meta, st, false);
        // Nothing playing / no disc: nothing to show.
        assert_eq!(ask(None, Some(&m), MetaState::Loaded), None);
        assert_eq!(
            lyrics_ask_for(None, Some(0), Some(&m), MetaState::Loaded, false),
            None
        );
        // A seek re-runs play_index_at on the same track: the ask is equal.
        let a = ask(Some(0), Some(&m), MetaState::Loaded).unwrap();
        assert_eq!(ask(Some(0), Some(&m), MetaState::Loaded), Some(a.clone()));
        assert_eq!(
            a.key,
            LyricsKey {
                disc_id: "d".into(),
                track: 0
            }
        );
        assert_eq!(a.track_no, 1);
        assert!(!a.meta_pending);
        // Another track, or the same index on another disc, differs.
        assert_ne!(ask(Some(1), Some(&m), MetaState::Loaded), Some(a.clone()));
        let other = disc3("e");
        assert_ne!(
            lyrics_ask_for(Some(&other), Some(0), Some(&m), MetaState::Loaded, false),
            Some(a.clone())
        );
        // Metadata arriving late changes the ask (pending -> query).
        let before = ask(Some(0), None, MetaState::Looking).unwrap();
        assert!(before.meta_pending);
        assert_eq!(before.query, None);
        assert_ne!(Some(before), ask(Some(0), Some(&m), MetaState::Loaded));
        // Retrying is still pending; a final NotFound is not.
        let retry = MetaState::Retrying {
            attempt: 1,
            next_at: Instant::now(),
        };
        assert!(ask(Some(0), None, retry).unwrap().meta_pending);
        assert!(
            !ask(Some(0), None, MetaState::NotFound)
                .unwrap()
                .meta_pending
        );
        // Demo metadata is fixed, so it is never pending.
        assert!(
            !lyrics_ask_for(Some(&d), Some(0), None, MetaState::Looking, true)
                .unwrap()
                .meta_pending
        );
    }

    #[test]
    fn lyrics_action_per_ask() {
        let d = disc3("d");
        let m = meta_tracks();
        let with_meta =
            lyrics_ask_for(Some(&d), Some(1), Some(&m), MetaState::Loaded, false).unwrap();
        match lyrics_action(&with_meta, false) {
            LyricsAction::Request(r) => {
                assert_eq!(r.key, with_meta.key);
                assert_eq!(r.track_no, 2);
                assert_eq!(r.query.as_ref().map(|q| q.title.as_str()), Some("Second"));
                assert!(!r.demo);
            }
            other => panic!("expected a request, got {other:?}"),
        }
        let pending = lyrics_ask_for(Some(&d), Some(0), None, MetaState::Looking, false).unwrap();
        assert!(matches!(lyrics_action(&pending, false), LyricsAction::Wait));
        let unknown = lyrics_ask_for(Some(&d), Some(0), None, MetaState::NotFound, false).unwrap();
        assert!(matches!(
            lyrics_action(&unknown, false),
            LyricsAction::Show(LyricsState::NoMeta)
        ));
        // Demo always asks the thread (which answers offline from demo::lyrics).
        match lyrics_action(&unknown, true) {
            LyricsAction::Request(r) => assert!(r.demo),
            other => panic!("expected a request, got {other:?}"),
        }
    }

    #[test]
    fn stale_lyrics_answer_is_dropped() {
        let key = |disc: &str, track| LyricsKey {
            disc_id: disc.into(),
            track,
        };
        let ans = LyricsAnswer {
            key: key("d", 1),
            state: LyricsState::NotFound,
        };
        assert!(accepts_lyrics_answer(Some(&key("d", 1)), &ans));
        assert!(!accepts_lyrics_answer(Some(&key("d", 2)), &ans));
        assert!(!accepts_lyrics_answer(Some(&key("e", 1)), &ans));
        assert!(!accepts_lyrics_answer(None, &ans));
    }

    /// The demo answer goes through the real worker thread and comes back
    /// with the key of the newest request.
    #[test]
    fn demo_request_round_trips_through_the_worker() {
        let (tx, rx) = channel();
        let worker = lyrics_worker::spawn(tx);
        let d = disc3("demo");
        let ask = lyrics_ask_for(Some(&d), Some(1), None, MetaState::Looking, true).unwrap();
        let LyricsAction::Request(req) = lyrics_action(&ask, true) else {
            panic!("demo must ask the thread");
        };
        worker.request(req);
        let ans = rx.recv_timeout(Duration::from_secs(5)).expect("answer");
        assert_eq!(ans.key, ask.key);
        assert_eq!(ans.state, demo::lyrics(1));
    }

    #[test]
    fn lyrics_clock_reads_track_and_position_from_one_snapshot() {
        let key = |track| LyricsKey {
            disc_id: "d".into(),
            track,
        };
        let at = |track_index, secs: u64| Snapshot {
            state: State::Playing,
            track_index,
            pos_frames: secs * SRC_RATE as u64,
        };
        assert_eq!(lyrics_pos_for(Some(&key(1)), Some(1), at(1, 12)), 12_000);
        // Gapless: the player already plays track 2, `current` still says 1;
        // that position belongs to track 2, not to the shown lyrics.
        assert_eq!(lyrics_pos_for(Some(&key(1)), Some(1), at(2, 0)), 0);
        // Right after a Play of track 3 the snapshot still shows track 1.
        assert_eq!(lyrics_pos_for(Some(&key(3)), Some(3), at(1, 95)), 0);
        // Lyrics of another track, or nothing playing.
        assert_eq!(lyrics_pos_for(Some(&key(0)), Some(1), at(1, 12)), 0);
        assert_eq!(lyrics_pos_for(None, Some(1), at(1, 12)), 0);
        assert_eq!(lyrics_pos_for(Some(&key(1)), None, at(1, 12)), 0);
    }

    #[test]
    fn offset_steps_and_clamps() {
        assert_eq!(shifted_offset(0, LYRICS_OFFSET_STEP_MS), 250);
        assert_eq!(shifted_offset(250, -LYRICS_OFFSET_STEP_MS), 0);
        assert_eq!(shifted_offset(0, -LYRICS_OFFSET_STEP_MS), -250);
        assert_eq!(shifted_offset(59_900, 250), LYRICS_OFFSET_MAX_MS);
        assert_eq!(shifted_offset(-59_900, -250), -LYRICS_OFFSET_MAX_MS);
        assert_eq!(shifted_offset(i32::MAX, 250), LYRICS_OFFSET_MAX_MS);
    }

    // -- layout round 2: cycles and key routing ------------------------------

    fn plan_for(
        w: u16,
        h: u16,
        lyrics: LyricsMode,
        cover: CoverView,
        viz: VizKind,
        tracks: usize,
    ) -> LayoutPlan {
        layout::plan(&LayoutInput {
            area: ratatui::layout::Rect::new(0, 0, w, h),
            lyrics,
            cover,
            viz,
            tracks,
            cell_ratio: 2.0,
        })
    }

    #[test]
    fn l_cycles_off_split_full_off() {
        let mut m = LyricsMode::Off;
        let mut seen = Vec::new();
        for _ in 0..4 {
            m = next_lyrics_mode(m, false, true);
            seen.push(m);
        }
        assert_eq!(
            seen,
            [
                LyricsMode::Split,
                LyricsMode::Full,
                LyricsMode::Off,
                LyricsMode::Split
            ]
        );
    }

    #[test]
    fn l_skips_split_when_unavailable() {
        assert_eq!(
            next_lyrics_mode(LyricsMode::Off, false, false),
            LyricsMode::Full
        );
        assert_eq!(
            next_lyrics_mode(LyricsMode::Full, false, false),
            LyricsMode::Off
        );
        // A split left over from a bigger window is drawn as full, so the
        // next press turns the lyrics off instead of seeming to do nothing.
        assert_eq!(
            next_lyrics_mode(LyricsMode::Split, false, false),
            LyricsMode::Off
        );
        assert_eq!(
            next_lyrics_mode(LyricsMode::Split, false, true),
            LyricsMode::Full
        );
    }

    #[test]
    fn l_toggles_in_the_lower_placement() {
        assert_eq!(
            next_lyrics_mode(LyricsMode::Off, true, true),
            LyricsMode::Full
        );
        assert_eq!(
            next_lyrics_mode(LyricsMode::Full, true, true),
            LyricsMode::Off
        );
        assert_eq!(
            next_lyrics_mode(LyricsMode::Split, true, true),
            LyricsMode::Off
        );
        // The placement rule the key uses.
        assert!(layout::lyrics_in_lower(CoverView::Off, VizKind::Off));
        assert!(!layout::lyrics_in_lower(CoverView::Static, VizKind::Off));
        assert!(!layout::lyrics_in_lower(CoverView::Off, VizKind::Vu));
    }

    #[test]
    fn c_cycles_static_spin_off() {
        let mut c = CoverView::Static;
        let mut seen = Vec::new();
        for _ in 0..3 {
            c = c.next();
            seen.push(c);
        }
        assert_eq!(seen, [CoverView::Spin, CoverView::Off, CoverView::Static]);
    }

    /// Every visualizer kind, in the `v` order.
    const ALL_VIZ: [VizKind; 5] = [
        VizKind::Spectrum,
        VizKind::Vu,
        VizKind::Scope,
        VizKind::Discman,
        VizKind::Off,
    ];

    /// The kinds `v` visits from spectrum, five presses, under `cover`.
    fn v_presses(cover: CoverView) -> Vec<VizKind> {
        let mut k = VizKind::Spectrum;
        (0..5)
            .map(|_| {
                k = next_visualizer(cover, k);
                k
            })
            .collect()
    }

    #[test]
    fn v_cycle_without_spin_is_the_full_one() {
        use VizKind::*;
        for cover in [CoverView::Static, CoverView::Off] {
            assert_eq!(
                v_presses(cover),
                [Vu, Scope, Discman, Off, Spectrum],
                "{cover:?}"
            );
        }
    }

    #[test]
    fn v_skips_the_discman_while_the_cover_spins() {
        use VizKind::*;
        assert_eq!(v_presses(CoverView::Spin), [Vu, Scope, Off, Spectrum, Vu]);
        for k in ALL_VIZ {
            assert_ne!(next_visualizer(CoverView::Spin, k), Discman, "{k:?}");
        }
        // Switching the cover to spin moves the discman on to the next
        // visualizer (not off), others stay.
        assert_eq!(visualizer_for_cover(CoverView::Spin, Discman), Spectrum);
        assert_eq!(visualizer_for_cover(CoverView::Spin, Off), Off);
        assert_eq!(visualizer_for_cover(CoverView::Spin, Vu), Vu);
    }

    #[test]
    fn c_and_v_are_independent_except_for_the_spin_skip() {
        use CoverView::{Off, Spin, Static};
        // A visualizer survives any cover state, except the discman under a
        // spinning cover.
        for cover in [Static, Spin, Off] {
            for k in ALL_VIZ {
                let got = visualizer_for_cover(cover, k);
                if cover == Spin && k == VizKind::Discman {
                    assert!(!got.is_disc() && got != VizKind::Off, "{cover:?} {k:?}");
                } else {
                    assert_eq!(got, k, "{cover:?} {k:?}");
                }
            }
        }
        // With a static or no cover the v cycle is the plain one.
        for cover in [Static, Off] {
            for k in ALL_VIZ {
                assert_eq!(next_visualizer(cover, k), k.next(), "{cover:?} {k:?}");
            }
        }
        // Cycling the cover through all its states: a static cover keeps the
        // discman, spin moves it to spectrum, which then stays.
        let mut cover = Static;
        let mut viz = VizKind::Discman;
        assert_eq!(visualizer_for_cover(cover, viz), viz);
        cover = cover.next();
        assert_eq!(cover, Spin);
        viz = visualizer_for_cover(cover, viz);
        assert_eq!(viz, VizKind::Spectrum);
        for _ in 0..2 {
            cover = cover.next();
            assert_eq!(visualizer_for_cover(cover, viz), viz);
        }
    }

    #[test]
    fn kitty_disc_frames_only_for_the_spinning_cover() {
        let modes = [
            CoverMode::Kitty,
            CoverMode::Quarterblock,
            CoverMode::Halfblock,
            CoverMode::Braille,
            CoverMode::Ascii,
        ];
        // A static (or no) cover never wants disc frames, whatever the
        // renderer.
        for cover in [CoverView::Static, CoverView::Off] {
            for mode in modes {
                assert!(!wants_disc_frames(cover, mode), "{cover:?} {mode:?}");
            }
        }
        // The spinning cover wants them in kitty mode only.
        assert!(wants_disc_frames(CoverView::Spin, CoverMode::Kitty));
        for mode in &modes[1..] {
            assert!(!wants_disc_frames(CoverView::Spin, *mode), "{mode:?}");
        }
    }

    #[test]
    fn a_spinning_cover_config_starts_without_the_discman() {
        let dir = temp_dir("spin-start");
        let path = dir.join("config.toml");
        for viz in ["discman", "coverdisc"] {
            std::fs::write(&path, format!("cover = \"spin\"\nvisualizer = \"{viz}\"\n")).unwrap();
            let cfg = Config::load_from(&path);
            assert_eq!(cfg.cover, CoverView::Spin, "{viz}");
            // The same choice App::new makes at startup.
            let kind = visualizer_for_cover(cfg.cover, VizKind::from_config(&cfg.visualizer));
            assert_eq!(kind, VizKind::Spectrum, "{viz}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn focus_only_lives_while_both_panes_are_visible() {
        assert_eq!(effective_focus(Focus::Lyrics, true), Focus::Lyrics);
        assert_eq!(effective_focus(Focus::Lyrics, false), Focus::Tracks);
        assert_eq!(effective_focus(Focus::Tracks, true), Focus::Tracks);
        // Split with enough room: both visible, Tab applies.
        let p = plan_for(
            120,
            40,
            LyricsMode::Split,
            CoverView::Static,
            VizKind::Spectrum,
            3,
        );
        assert!(p.tracks_and_lyrics());
        // Full and off: Tab has nothing to switch.
        let p = plan_for(
            120,
            40,
            LyricsMode::Full,
            CoverView::Static,
            VizKind::Spectrum,
            3,
        );
        assert!(!p.tracks_and_lyrics());
        let p = plan_for(
            120,
            40,
            LyricsMode::Off,
            CoverView::Static,
            VizKind::Spectrum,
            3,
        );
        assert!(!p.tracks_and_lyrics());
        // Lyrics in the lower-left pane beside the full track list.
        let p = plan_for(120, 40, LyricsMode::Full, CoverView::Off, VizKind::Off, 3);
        assert!(p.tracks_and_lyrics());
    }

    #[test]
    fn scroll_keys_route_by_focus() {
        let cv = CoverView::Static;
        let viz = VizKind::Spectrum;
        // No lyrics: the tracks, whatever the stored focus says.
        let p = plan_for(120, 40, LyricsMode::Off, cv, viz, 3);
        assert_eq!(scroll_target_for(&p, Focus::Lyrics), Focus::Tracks);
        // Full in the right column: the lyrics always get the keys.
        let p = plan_for(120, 40, LyricsMode::Full, cv, viz, 3);
        assert_eq!(scroll_target_for(&p, Focus::Tracks), Focus::Lyrics);
        assert_eq!(scroll_target_for(&p, Focus::Lyrics), Focus::Lyrics);
        // Split: the focused pane.
        let p = plan_for(120, 40, LyricsMode::Split, cv, viz, 3);
        assert_eq!(scroll_target_for(&p, Focus::Tracks), Focus::Tracks);
        assert_eq!(scroll_target_for(&p, Focus::Lyrics), Focus::Lyrics);
        // Lyrics below the left column: the focused pane as well.
        let p = plan_for(120, 40, LyricsMode::Full, CoverView::Off, VizKind::Off, 3);
        assert_eq!(scroll_target_for(&p, Focus::Tracks), Focus::Tracks);
        assert_eq!(scroll_target_for(&p, Focus::Lyrics), Focus::Lyrics);
    }
}
