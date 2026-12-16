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
use crate::config::{Config, Settings};
use crate::demo::{self, DemoBackend};
use crate::meta::{self, DiscMeta, MetaEvent};
use crate::mpris::{self, MprisCmd, NowPlaying};
use crate::player::{Cmd, Paranoia, PlaySpec, Player, State, SRC_RATE};
use crate::resume::ResumeStore;
use crate::rip;
use crate::theme::{self, Theme};
use crate::ui;
use crate::ui::viz::{NowInfo, VizKind, VizState};

pub use crate::config::Repeat;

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
    pub rip: Option<RipPanel>,
    rip_dir: std::path::PathBuf,
    paranoia: Paranoia,
    pub show_help: bool,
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
        let viz_kind = VizKind::from_name(&cfg.visualizer).unwrap_or(VizKind::Spectrum);
        let player = Player::spawn(cfg.volume.min(100));
        let (meta_tx, meta_rx) = channel();

        let mpris_now = std::sync::Arc::new(std::sync::Mutex::new(NowPlaying::default()));
        let mpris_rx = if cfg.mpris {
            let (tx, rx) = channel();
            mpris::spawn(player.shared.clone(), mpris_now.clone(), tx);
            Some(rx)
        } else {
            None
        };

        let mut app = Self {
            device,
            demo,
            backend,
            drive_state: DriveState::NoDisc,
            disc: None,
            meta: None,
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
            saved: Settings::default(),
            jump: String::new(),
            last_seek: None,
            resume: ResumeStore::load(),
            pending_resume: None,
            mpris_rx,
            mpris_now,
            rip: None,
            rip_dir: cfg.rip_dir_path(),
            paranoia: Paranoia::from_name(&cfg.paranoia).unwrap_or(Paranoia::Off),
            show_help: false,
            status: None,
            frames: 0,
            should_quit: false,
        };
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
            self.drain_events();
            self.update_mpris_now();
            self.viz.update(&self.player.shared);
            terminal.draw(|f| ui::draw(f, &mut self))?;
            if event::poll(Duration::from_millis(33))? {
                loop {
                    match event::read()? {
                        Event::Key(k) if k.kind == KeyEventKind::Press => self.on_key(k),
                        _ => {}
                    }
                    if !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
        }
        self.save_resume(true);
        self.save_settings();
        if let Some(job) = self.rip.as_ref().and_then(|r| r.job.as_ref()) {
            job.cancel();
        }
        self.player.send(Cmd::Stop);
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
                let looking = !self.demo && self.disc.is_some();
                (
                    "Unknown Artist".into(),
                    if looking {
                        "Audio CD  (looking up…)".into()
                    } else {
                        "Audio CD".into()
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

    pub fn now_info(&self) -> NowInfo {
        let state = self.player.shared.state();
        NowInfo {
            playing: state != State::Stopped,
            paused: state == State::Paused,
            track_no: self.current.map(|i| self.track_number(i)),
            elapsed_secs: self.track_times().0,
            volume: self.volume(),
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
        self.current = None;
        self.selected = disc.audio_indices().first().copied().unwrap_or(0);
        self.meta = None;
        self.set_status(format!(
            "disc: {} tracks · {}",
            disc.audio_indices().len(),
            ui::fmt_time(disc.total_secs())
        ));
        if self.demo {
            self.meta = Some(demo::metadata());
        } else {
            meta::spawn_lookup(disc.clone(), self.meta_tx.clone());
        }
        self.pending_resume = self
            .resume
            .get(&disc.disc_id)
            .filter(|&(i, _)| disc.tracks.get(i).is_some_and(|t| !t.is_data));
        if let Some((i, frames)) = self.pending_resume {
            self.selected = i;
            self.set_status(format!(
                "c: resume track {} @ {}",
                disc.tracks[i].number,
                ui::fmt_time(frames / SRC_RATE as u64)
            ));
        }
        self.disc = Some(disc);
        self.rebuild_order();
    }

    fn on_disc_gone(&mut self) {
        self.player.send(Cmd::Stop);
        self.disc = None;
        self.meta = None;
        self.current = None;
        // A rip panel still choosing a method has lost its disc.
        if !self.rip_running() {
            self.rip = None;
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.player.events.try_recv() {
            match ev {
                crate::player::PlayerEvent::TrackEnded => self.on_track_ended(),
                crate::player::PlayerEvent::Error(e) => self.set_status(format!("⚠ {e}")),
            }
        }
        while let Ok(ev) = self.meta_rx.try_recv() {
            match ev {
                MetaEvent::Loaded(m) => {
                    self.set_status(format!("{} — {}  [{}]", m.artist, m.album, m.source));
                    self.meta = Some(m);
                }
                MetaEvent::Failed(e) => self.set_status(format!("no metadata: {e}")),
            }
        }
        while let Some(cmd) = self.mpris_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.on_mpris(cmd);
        }
    }

    fn on_mpris(&mut self, cmd: MprisCmd) {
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
                }
            }
            MprisCmd::SetLoop(s) => {
                self.repeat = match s.as_str() {
                    "Track" => Repeat::Track,
                    "Playlist" => Repeat::Disc,
                    _ => Repeat::Off,
                };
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
                }
            }
            None => NowPlaying {
                shuffle: self.shuffle,
                loop_status: self.repeat.mpris_label().to_string(),
                ..Default::default()
            },
        };
        if let Ok(mut now) = self.mpris_now.lock() {
            if *now != snap {
                *now = snap;
            }
        }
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

    fn play_spec(&self, i: usize) -> Option<PlaySpec> {
        let d = self.disc.as_ref()?;
        let t = d.tracks.get(i)?;
        if t.is_data {
            return None;
        }
        Some(if self.demo {
            PlaySpec::Demo {
                seed: i as u64,
                total_frames: t.total_frames(),
            }
        } else {
            PlaySpec::Cd {
                device: self.device.clone(),
                track: t.number,
                start_lba: t.start_lba,
                sectors: t.sectors,
                paranoia: self.paranoia,
            }
        })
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
        self.player.send(Cmd::Play {
            spec,
            track_index: i,
            start_frame,
        });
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
            KeyCode::Enter => {
                if self.jump.is_empty() {
                    self.play_index(self.selected);
                } else {
                    self.jump_to_typed();
                }
            }
            KeyCode::Char(' ') => self.toggle_play(),
            KeyCode::Char('c') => {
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
            KeyCode::Up | KeyCode::Char('k') => self.select_move(-1),
            KeyCode::Down | KeyCode::Char('j') => self.select_move(1),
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
                self.set_status(if self.shuffle {
                    "shuffle on"
                } else {
                    "shuffle off"
                });
            }
            KeyCode::Char('r') => {
                self.repeat = self.repeat.next();
                self.set_status(format!("repeat: {}", self.repeat.label()));
            }
            KeyCode::Char('t') => {
                self.theme_idx = (self.theme_idx + 1) % self.themes.len();
                let name = self.theme().name.clone();
                self.set_status(format!("theme: {name}"));
            }
            KeyCode::Char('v') => {
                self.viz.kind = self.viz.kind.next();
                self.set_status(format!("visualizer: {}", self.viz.kind.name()));
            }
            KeyCode::Char('e') => self.eject(),
            KeyCode::Char('R') => self.open_rip(),
            KeyCode::Char('D') if self.demo => {
                self.backend.demo_cycle();
                self.set_status("demo: swapping disc…");
            }
            _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
