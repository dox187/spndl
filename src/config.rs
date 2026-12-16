//! ~/.config/spndl/config.toml — all fields optional; missing file means defaults.
//!
//! The app creates the file at first start ([`Config::ensure_file`]) and writes
//! the settings changed in the interface back into it ([`Config::save_changes`]).
//! Only the keys in [`Settings`] are ever written; everything else in the file
//! (comments, key order, unknown keys, `device`, ...) is left as the user wrote it.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Deserialize;

/// Repeat mode. Stored in the config as `repeat = "off" | "track" | "disc"`;
/// an unknown value reads as `Off` instead of failing the whole file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(from = "String")]
pub enum Repeat {
    #[default]
    Off,
    Track,
    Disc,
}

impl From<String> for Repeat {
    fn from(s: String) -> Self {
        Repeat::from_name(&s).unwrap_or_default()
    }
}

impl Repeat {
    pub fn next(self) -> Self {
        match self {
            Repeat::Off => Repeat::Track,
            Repeat::Track => Repeat::Disc,
            Repeat::Disc => Repeat::Off,
        }
    }

    /// Name shown in the status line; also the value written to the config.
    pub fn label(self) -> &'static str {
        match self {
            Repeat::Off => "off",
            Repeat::Track => "track",
            Repeat::Disc => "disc",
        }
    }

    pub fn mpris_label(self) -> &'static str {
        match self {
            Repeat::Off => "None",
            Repeat::Track => "Track",
            Repeat::Disc => "Playlist",
        }
    }

    /// Case-insensitive inverse of [`Repeat::label`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Repeat::Off),
            "track" => Some(Repeat::Track),
            "disc" => Some(Repeat::Disc),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// CD device path.
    pub device: String,
    /// Theme name (loose match, e.g. "hifi", "amber", "nord").
    pub theme: String,
    /// Startup volume, 0-100.
    pub volume: u8,
    /// Startup visualizer: "spectrum" | "vu" | "scope" | "disc".
    pub visualizer: String,
    /// Serve the MPRIS D-Bus interface (media keys, playerctl).
    pub mpris: bool,
    /// Where rips land ("~/" is expanded).
    pub rip_dir: String,
    /// Read verification while playing: "off" (direct drive reads) |
    /// "overlap" (cdparanoia -Y) | "full" (cdparanoia). Rips always use full.
    pub paranoia: String,
    /// Shuffle play order.
    pub shuffle: bool,
    /// Repeat mode: "off" | "track" | "disc".
    pub repeat: Repeat,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device: "/dev/sr0".into(),
            theme: "hifi".into(),
            volume: 80,
            visualizer: "spectrum".into(),
            mpris: true,
            rip_dir: "~/Discs".into(),
            paranoia: "off".into(),
            shuffle: false,
            repeat: Repeat::Off,
        }
    }
}

/// The settings the interface changes and the app writes back to the config.
/// Values are in the exact form written to the file:
/// - `theme`: the resolved theme's display name (`Theme::name`), which
///   `theme::find_theme` matches exactly on the next start;
/// - `visualizer`: `VizKind::name()`;
/// - `volume`: 0-100.
///
/// `device` is deliberately absent: it can come from `-d` on the command line
/// and is never written.
// Skeleton: remove once app.rs uses it (config-save app part).
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme: String,
    pub volume: u8,
    pub visualizer: String,
    pub shuffle: bool,
    pub repeat: Repeat,
}

impl Default for Settings {
    fn default() -> Self {
        Config::default().settings()
    }
}

impl Config {
    pub fn rip_dir_path(&self) -> PathBuf {
        if let Some(rest) = self.rip_dir.strip_prefix("~/") {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest);
            }
        }
        PathBuf::from(&self.rip_dir)
    }

    /// `$XDG_CONFIG_HOME/spndl/config.toml` (usually `~/.config/...`).
    pub fn path() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("spndl").join("config.toml"))
    }

    pub fn load() -> Self {
        match Self::path() {
            Some(path) => Self::load_from(&path),
            None => Self::default(),
        }
    }

    /// Reads `path`; a missing file means defaults, a bad one prints a warning
    /// and means defaults.
    pub fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(src) => toml::from_str(&src).unwrap_or_else(|e| {
                eprintln!("spndl: bad config {}: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// The saved-settings view of this config, as read from the file
    /// (theme and visualizer unresolved, volume clamped to 100).
    // Skeleton: remove once app.rs calls it (config-save app part).
    #[allow(dead_code)]
    pub fn settings(&self) -> Settings {
        Settings {
            theme: self.theme.clone(),
            volume: self.volume.min(100),
            visualizer: self.visualizer.clone(),
            shuffle: self.shuffle,
            repeat: self.repeat,
        }
    }

    /// F1: if `path` does not exist, create it (and its parent directory)
    /// with every key at its default and a one-line comment per key.
    /// An existing file is never touched. Returns `Ok(true)` if it was created.
    #[allow(dead_code)] // Skeleton: remove once app.rs calls it.
    pub fn ensure_file(path: &Path) -> Result<bool> {
        // Skeleton stub: the writer part implements this.
        let _ = path;
        Ok(false)
    }

    /// F2: write the keys whose value differs between `prev` (last saved)
    /// and `now` into the file at `path`. Re-reads the file from disk,
    /// edits it with `toml_edit` (comments, order and unknown keys kept),
    /// writes a temp file and renames it over the config. A file that does
    /// not parse is left untouched and an error is returned. A missing file
    /// is created holding just the changed keys. Returns `Ok(true)` if the
    /// file was written, `Ok(false)` if `prev == now` (nothing written).
    #[allow(dead_code)] // Skeleton: remove once app.rs calls it.
    pub fn save_changes(path: &Path, prev: &Settings, now: &Settings) -> Result<bool> {
        // Skeleton stub: the writer part implements this.
        let _ = (path, prev, now);
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_config_fills_defaults() {
        let c: Config = toml::from_str("volume = 55").unwrap();
        assert_eq!(c.volume, 55);
        assert_eq!(c.device, "/dev/sr0");
        assert_eq!(c.theme, "hifi");
        assert_eq!(c.paranoia, "off");
        assert!(!c.shuffle);
        assert_eq!(c.repeat, Repeat::Off);
    }

    #[test]
    fn shuffle_and_repeat_parse() {
        let c: Config = toml::from_str("shuffle = true\nrepeat = \"Disc\"").unwrap();
        assert!(c.shuffle);
        assert_eq!(c.repeat, Repeat::Disc);
        let c: Config = toml::from_str("repeat = \"track\"").unwrap();
        assert_eq!(c.repeat, Repeat::Track);
        // An unknown value falls back to off instead of rejecting the file.
        let c: Config = toml::from_str("repeat = \"sometimes\"\nvolume = 7").unwrap();
        assert_eq!(c.repeat, Repeat::Off);
        assert_eq!(c.volume, 7);
    }

    #[test]
    fn repeat_label_round_trips() {
        for r in [Repeat::Off, Repeat::Track, Repeat::Disc] {
            assert_eq!(Repeat::from_name(r.label()), Some(r));
        }
    }
}
