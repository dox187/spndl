//! ~/.config/spndl/config.toml — all fields optional; missing file means defaults.
//!
//! The app creates the file at first start ([`Config::ensure_file`]) and writes
//! the settings changed in the interface back into it ([`Config::save_changes`]).
//! Only the keys in [`Settings`] are ever written; everything else in the file
//! (comments, key order, unknown keys, `device`, ...) is left as the user wrote it.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Value};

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

/// Cover renderer. Stored in the config as
/// `cover_renderer = "auto" | "kitty" | "quarterblock" | "halfblock" | "braille" |
/// "ascii"`; an unknown value reads as `Auto` instead of failing the whole file.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(from = "String")]
pub enum CoverRenderer {
    /// Kitty graphics if the terminal supports it, otherwise half blocks.
    #[default]
    Auto,
    Kitty,
    Quarterblock,
    Halfblock,
    Braille,
    Ascii,
}

impl From<String> for CoverRenderer {
    fn from(s: String) -> Self {
        CoverRenderer::from_name(&s).unwrap_or_default()
    }
}

impl CoverRenderer {
    /// Name shown in the status line; also the value written to the config.
    pub fn label(self) -> &'static str {
        match self {
            CoverRenderer::Auto => "auto",
            CoverRenderer::Kitty => "kitty",
            CoverRenderer::Quarterblock => "quarterblock",
            CoverRenderer::Halfblock => "halfblock",
            CoverRenderer::Braille => "braille",
            CoverRenderer::Ascii => "ascii",
        }
    }

    /// Case-insensitive inverse of [`CoverRenderer::label`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(CoverRenderer::Auto),
            "kitty" => Some(CoverRenderer::Kitty),
            "quarterblock" => Some(CoverRenderer::Quarterblock),
            "halfblock" => Some(CoverRenderer::Halfblock),
            "braille" => Some(CoverRenderer::Braille),
            "ascii" => Some(CoverRenderer::Ascii),
            _ => None,
        }
    }
}

/// A config value that may be an old-style boolean or a new-style string
/// (`cover = true` / `cover = "spin"`).
#[derive(Deserialize)]
#[serde(untagged)]
enum BoolOrString {
    Bool(bool),
    Str(String),
}

/// The lyrics display step, cycled by `l` (plan "l cycle"). Stored in the
/// config as `lyrics = "off" | "split" | "full"`; old `true` reads as
/// `Full`, old `false` as `Off`, an unknown string as `Off`.
///
/// - `Split`: lyrics under the track list in the right column (only offered
///   when `ui::layout::split_available` says there is room).
/// - `Full`: lyrics take the whole right column.
///
/// When the lower-left pane is empty (cover off, visualizer off) the lyrics
/// are drawn there instead, and `Split` and `Full` mean the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(from = "BoolOrString")]
pub enum LyricsMode {
    #[default]
    Off,
    Split,
    Full,
}

impl From<BoolOrString> for LyricsMode {
    fn from(v: BoolOrString) -> Self {
        match v {
            BoolOrString::Bool(true) => LyricsMode::Full,
            BoolOrString::Bool(false) => LyricsMode::Off,
            BoolOrString::Str(s) => LyricsMode::from_name(&s).unwrap_or_default(),
        }
    }
}

impl LyricsMode {
    /// The `l` cycle off → split → full → off; `Split` is skipped (off →
    /// full) when `split_available` is false.
    pub fn next(self, split_available: bool) -> Self {
        match self {
            LyricsMode::Off if split_available => LyricsMode::Split,
            LyricsMode::Off => LyricsMode::Full,
            LyricsMode::Split => LyricsMode::Full,
            LyricsMode::Full => LyricsMode::Off,
        }
    }

    /// Lyrics shown in any placement; lookups happen only while this holds.
    pub fn is_on(self) -> bool {
        self != LyricsMode::Off
    }

    /// Name shown in the status line; also the value written to the config.
    pub fn label(self) -> &'static str {
        match self {
            LyricsMode::Off => "off",
            LyricsMode::Split => "split",
            LyricsMode::Full => "full",
        }
    }

    /// Case-insensitive inverse of [`LyricsMode::label`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(LyricsMode::Off),
            "split" => Some(LyricsMode::Split),
            "full" => Some(LyricsMode::Full),
            _ => None,
        }
    }
}

/// What the cover box shows, cycled by `c`: the static picture, the
/// picture on a spinning disc, or nothing. Stored in the config as
/// `cover = "static" | "spin" | "off"`; old `true` reads as `Static`, old
/// `false` as `Off`, an unknown string as `Static`. `Off` also means nothing
/// is downloaded. The renderer (kitty / quarterblock / halfblock / braille /
/// ascii) is separate: `cover_renderer` and `ui::cover::CoverMode`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(from = "BoolOrString")]
pub enum CoverView {
    #[default]
    Static,
    Spin,
    Off,
}

impl From<BoolOrString> for CoverView {
    fn from(v: BoolOrString) -> Self {
        match v {
            BoolOrString::Bool(true) => CoverView::Static,
            BoolOrString::Bool(false) => CoverView::Off,
            BoolOrString::Str(s) => CoverView::from_name(&s).unwrap_or_default(),
        }
    }
}

impl CoverView {
    /// The `c` cycle static → spin → off → static.
    pub fn next(self) -> Self {
        match self {
            CoverView::Static => CoverView::Spin,
            CoverView::Spin => CoverView::Off,
            CoverView::Off => CoverView::Static,
        }
    }

    /// Cover shown in some form (and downloaded).
    pub fn is_on(self) -> bool {
        self != CoverView::Off
    }

    /// Name shown in the status line; also the value written to the config.
    pub fn label(self) -> &'static str {
        match self {
            CoverView::Static => "static",
            CoverView::Spin => "spin",
            CoverView::Off => "off",
        }
    }

    /// Case-insensitive inverse of [`CoverView::label`].
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "static" => Some(CoverView::Static),
            "spin" => Some(CoverView::Spin),
            "off" => Some(CoverView::Off),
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
    /// Startup visualizer: "spectrum" | "vu" | "scope" | "discman" | "off".
    /// An unknown name (the removed "coverdisc" included) loads as is and
    /// starts the default visualizer.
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
    /// Lyrics step: "off" | "split" | "full" (old `true` / `false` accepted);
    /// lookups happen only while lyrics are shown.
    pub lyrics: LyricsMode,
    /// Cover view: "static" | "spin" | "off" (old `true` / `false`
    /// accepted); "off" also means nothing is downloaded.
    pub cover: CoverView,
    /// Cover renderer: "auto" | "kitty" | "quarterblock" | "halfblock" | "braille" |
    /// "ascii".
    pub cover_renderer: CoverRenderer,
    /// Global lyrics sync offset in milliseconds, added to the playback
    /// position (positive: lyrics shown earlier).
    /// Set by hand only; never written back by the app.
    pub lyrics_offset_ms: i32,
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
            lyrics: LyricsMode::Off,
            cover: CoverView::Static,
            cover_renderer: CoverRenderer::Auto,
            lyrics_offset_ms: 0,
        }
    }
}

/// The settings the interface changes and the app writes back to the config.
/// Values are in the exact form written to the file:
/// - `theme`: the resolved theme's display name (`Theme::name`), which
///   `theme::find_theme` matches exactly on the next start;
/// - `visualizer`: `VizKind::name()`;
/// - `volume`: 0-100;
/// - `lyrics`: `LyricsMode::label`;
/// - `cover`: `CoverView::label`;
/// - `cover_renderer`: `CoverRenderer::label`.
///
/// `lyrics_offset_ms` is absent too: it is set by hand only.
///
/// `device` is deliberately absent: it can come from `-d` on the command line
/// and is never written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub theme: String,
    pub volume: u8,
    pub visualizer: String,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub lyrics: LyricsMode,
    pub cover: CoverView,
    pub cover_renderer: CoverRenderer,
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
    pub fn settings(&self) -> Settings {
        Settings {
            theme: self.theme.clone(),
            volume: self.volume.min(100),
            visualizer: self.visualizer.clone(),
            shuffle: self.shuffle,
            repeat: self.repeat,
            lyrics: self.lyrics,
            cover: self.cover,
            cover_renderer: self.cover_renderer,
        }
    }

    /// F1: if `path` does not exist, create it (and its parent directory)
    /// with every key at its default and a one-line comment per key.
    /// An existing file is never touched. Returns `Ok(true)` if it was created.
    pub fn ensure_file(path: &Path) -> Result<bool> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("cannot create {}", path.display())),
        };
        file.write_all(default_file_contents().as_bytes())
            .and_then(|()| file.sync_all())
            .with_context(|| format!("cannot write {}", path.display()))?;
        Ok(true)
    }

    /// F2: write the keys whose value differs between `prev` (last saved)
    /// and `now` into the file at `path`. Re-reads the file from disk,
    /// edits it with `toml_edit` (comments, order and unknown keys kept),
    /// writes a temp file and renames it over the config. A file that does
    /// not parse is left untouched and an error is returned. A missing file
    /// is created holding just the changed keys. Returns `Ok(true)` if the
    /// file was written, `Ok(false)` if `prev == now` (nothing written).
    pub fn save_changes(path: &Path, prev: &Settings, now: &Settings) -> Result<bool> {
        if prev == now {
            return Ok(false);
        }
        // Write through a symlinked config instead of replacing the link.
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let path = path.as_path();
        let src = match fs::read_to_string(path) {
            Ok(src) => src,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        let mut doc: DocumentMut = src
            .parse()
            .with_context(|| format!("does not parse: {}", path.display()))?;
        toml::from_str::<Config>(&src)
            .with_context(|| format!("not a valid config: {}", path.display()))?;

        if prev.theme != now.theme {
            set_key(&mut doc, "theme", now.theme.as_str());
        }
        if prev.volume != now.volume {
            set_key(&mut doc, "volume", i64::from(now.volume.min(100)));
        }
        if prev.visualizer != now.visualizer {
            set_key(&mut doc, "visualizer", now.visualizer.as_str());
        }
        if prev.shuffle != now.shuffle {
            set_key(&mut doc, "shuffle", now.shuffle);
        }
        if prev.repeat != now.repeat {
            set_key(&mut doc, "repeat", now.repeat.label());
        }
        if prev.lyrics != now.lyrics {
            set_key(&mut doc, "lyrics", now.lyrics.label());
        }
        if prev.cover != now.cover {
            set_key(&mut doc, "cover", now.cover.label());
        }
        if prev.cover_renderer != now.cover_renderer {
            set_key(&mut doc, "cover_renderer", now.cover_renderer.label());
        }

        write_atomic(path, doc.to_string().as_bytes())?;
        Ok(true)
    }
}

/// Column the per-key comments of a freshly created config start at.
const COMMENT_COLUMN: usize = 26;

/// The generated comment of every known key: `(key, current text, older
/// generated texts)`. The writer replaces an older generated comment with
/// the current one when it sets the key; any other comment is the user's
/// and stays.
const KEY_COMMENTS: [(&str, &str, &[&str]); 13] = [
    ("device", "CD device; -d overrides it for one run", &[]),
    ("theme", "t", &[]),
    ("volume", "+ / -", &[]),
    (
        "visualizer",
        "v: spectrum | vu | scope | discman | off",
        &[
            "v: spectrum | vu | scope | discman | coverdisc | off",
            "spectrum | vu | scope | discman",
            "spectrum | vu | scope | discman | coverdisc",
            "spectrum | vu | scope | discman | coverdisc | off",
            "v: spectrum | vu | scope | discman",
            "v: spectrum | vu | scope | discman | coverdisc",
        ],
    ),
    ("mpris", "media keys / playerctl over D-Bus", &[]),
    ("rip_dir", "where rips are saved", &[]),
    (
        "paranoia",
        "read check while playing: off | overlap | full",
        &[],
    ),
    ("shuffle", "s", &[]),
    ("repeat", "r: off | track | disc", &[]),
    (
        "lyrics",
        "l: off | split | full; lookups happen only while shown",
        &[
            "l: lyrics pane shown; lookups happen only while it is shown",
            "l: lyrics pane shown; lookups only while it is shown",
            "l: off | split | full; lookups only while shown",
        ],
    ),
    (
        "cover",
        "c: static | spin | off; off also means nothing is downloaded",
        &["a: cover shown; false also means nothing is downloaded"],
    ),
    (
        "cover_renderer",
        "C: auto | kitty | quarterblock | halfblock | braille | ascii",
        &[
            "A: auto | kitty | braille | ascii",
            "A: auto | kitty | halfblock | braille | ascii",
            "A: auto | kitty | quarterblock | halfblock | braille | ascii",
        ],
    ),
    (
        "lyrics_offset_ms",
        "global sync offset; set by hand only",
        &[],
    ),
];

/// The current generated comment of a known key.
fn key_comment(key: &str) -> Option<&'static str> {
    KEY_COMMENTS
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, current, _)| *current)
}

/// The config written by [`Config::ensure_file`]: every key at its default,
/// each with a comment naming the key that changes it (or what it is for).
fn default_file_contents() -> String {
    let d = Config::default();
    let values: [(&str, Value); 13] = [
        ("device", d.device.as_str().into()),
        ("theme", d.theme.as_str().into()),
        ("volume", i64::from(d.volume).into()),
        ("visualizer", d.visualizer.as_str().into()),
        ("mpris", d.mpris.into()),
        ("rip_dir", d.rip_dir.as_str().into()),
        ("paranoia", d.paranoia.as_str().into()),
        ("shuffle", d.shuffle.into()),
        ("repeat", d.repeat.label().into()),
        ("lyrics", d.lyrics.label().into()),
        ("cover", d.cover.label().into()),
        ("cover_renderer", d.cover_renderer.label().into()),
        ("lyrics_offset_ms", i64::from(d.lyrics_offset_ms).into()),
    ];
    let mut out = String::from(
        "# spndl settings. Created at first start; the app writes the settings\n\
         # changed in the interface back here. Comments and unknown keys are kept.\n\n",
    );
    for (key, value) in values {
        let line = format!("{key} = {}", value.decorated("", ""));
        let comment = key_comment(key).unwrap_or_default();
        out.push_str(&format!("{line:<COMMENT_COLUMN$}# {comment}\n"));
    }
    out
}

/// Sets top-level `key` to `value`, keeping the existing entry's position
/// and its decor (leading comments, trailing `# ...`). A missing key is
/// appended, so a config written by an older version gets a key the first
/// time that key changes.
///
/// For a known key the trailing comment is then tidied: an older generated
/// comment becomes the current one, a comment the user wrote keeps its text,
/// and either starts at the usual column.
fn set_key(doc: &mut DocumentMut, key: &str, value: impl Into<Value>) {
    let mut value = value.into();
    match doc.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            *value.decor_mut() = old.decor().clone();
            *old = value;
            refresh_comment(key, old);
        }
        None => {
            doc[key] = Item::Value(value);
        }
    }
}

/// See [`set_key`]: refreshes a stale generated trailing comment of a known
/// key and puts the comment at [`COMMENT_COLUMN`].
fn refresh_comment(key: &str, value: &mut Value) {
    let Some((_, current, stale)) = KEY_COMMENTS.iter().find(|(k, _, _)| *k == key) else {
        return;
    };
    let suffix = value
        .decor()
        .suffix()
        .and_then(|s| s.as_str())
        .unwrap_or_default();
    // Only a plain `   # text` suffix is touched.
    let Some(hash) = suffix.find('#') else {
        return;
    };
    if !suffix[..hash].trim().is_empty() || suffix.contains('\n') {
        return;
    }
    let text = suffix[hash + 1..].trim_end();
    let body = text.trim_start();
    let body = if stale.contains(&body) { current } else { body };
    let prefix_len = value
        .decor()
        .prefix()
        .and_then(|p| p.as_str())
        .map_or(0, str::len);
    let used =
        key.len() + " =".len() + prefix_len + value.clone().decorated("", "").to_string().len();
    let pad = " ".repeat(COMMENT_COLUMN.saturating_sub(used).max(1));
    let rest = if body.is_empty() {
        String::new()
    } else {
        format!(" {body}")
    };
    value.decor_mut().set_suffix(format!("{pad}#{rest}"));
}

/// Writes `bytes` to a temp file beside `path` and renames it over `path`.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    if let Some(dir) = dir {
        fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    let result = (|| -> Result<()> {
        let mut file =
            fs::File::create(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .with_context(|| format!("cannot write {}", tmp.display()))?;
        if let Ok(meta) = fs::metadata(path) {
            // Keep the user's permissions on the config.
            let _ = fs::set_permissions(&tmp, meta.permissions());
        }
        fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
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
        assert_eq!(c.lyrics, LyricsMode::Off);
        assert_eq!(c.cover, CoverView::Static);
        assert_eq!(c.cover_renderer, CoverRenderer::Auto);
        assert_eq!(c.lyrics_offset_ms, 0);
    }

    #[test]
    fn lyrics_and_cover_keys_parse() {
        let c: Config = toml::from_str(
            "lyrics = true\ncover = false\ncover_renderer = \"Braille\"\nlyrics_offset_ms = -250",
        )
        .unwrap();
        assert_eq!(c.lyrics, LyricsMode::Full);
        assert_eq!(c.cover, CoverView::Off);
        assert_eq!(c.cover_renderer, CoverRenderer::Braille);
        assert_eq!(c.lyrics_offset_ms, -250);
        // An unknown renderer falls back to auto instead of rejecting the file.
        let c: Config = toml::from_str("cover_renderer = \"sixel\"\nvolume = 9").unwrap();
        assert_eq!(c.cover_renderer, CoverRenderer::Auto);
        assert_eq!(c.volume, 9);
        for r in [
            CoverRenderer::Auto,
            CoverRenderer::Kitty,
            CoverRenderer::Quarterblock,
            CoverRenderer::Halfblock,
            CoverRenderer::Braille,
            CoverRenderer::Ascii,
        ] {
            assert_eq!(CoverRenderer::from_name(r.label()), Some(r));
        }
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
    fn old_boolean_lyrics_and_cover_still_load() {
        let c: Config = toml::from_str("lyrics = true\ncover = true").unwrap();
        assert_eq!(c.lyrics, LyricsMode::Full);
        assert_eq!(c.cover, CoverView::Static);
        let c: Config = toml::from_str("lyrics = false\ncover = false").unwrap();
        assert_eq!(c.lyrics, LyricsMode::Off);
        assert_eq!(c.cover, CoverView::Off);
    }

    #[test]
    fn string_lyrics_and_cover_parse() {
        let c: Config = toml::from_str("lyrics = \"Split\"\ncover = \"spin\"").unwrap();
        assert_eq!(c.lyrics, LyricsMode::Split);
        assert_eq!(c.cover, CoverView::Spin);
        let c: Config = toml::from_str("lyrics = \"full\"\ncover = \" OFF \"").unwrap();
        assert_eq!(c.lyrics, LyricsMode::Full);
        assert_eq!(c.cover, CoverView::Off);
        // Unknown strings fall back to the defaults instead of failing.
        let c: Config =
            toml::from_str("lyrics = \"half\"\ncover = \"wobble\"\nvolume = 4").unwrap();
        assert_eq!(c.lyrics, LyricsMode::Off);
        assert_eq!(c.cover, CoverView::Static);
        assert_eq!(c.volume, 4);
        for m in [LyricsMode::Off, LyricsMode::Split, LyricsMode::Full] {
            assert_eq!(LyricsMode::from_name(m.label()), Some(m));
        }
        for v in [CoverView::Static, CoverView::Spin, CoverView::Off] {
            assert_eq!(CoverView::from_name(v.label()), Some(v));
        }
    }

    #[test]
    fn visualizer_off_loads_and_saves() {
        let c: Config = toml::from_str("visualizer = \"off\"").unwrap();
        assert_eq!(c.visualizer, "off");
        assert_eq!(
            crate::ui::viz::VizKind::from_name(&c.visualizer),
            Some(crate::ui::viz::VizKind::Off)
        );
        let tmp = TempDir::new("vizoff");
        let path = tmp.config();
        Config::ensure_file(&path).unwrap();
        let prev = Settings::default();
        let now = Settings {
            visualizer: "off".into(),
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        assert_eq!(Config::load_from(&path).visualizer, "off");
    }

    #[test]
    fn save_changes_rewrites_old_booleans_as_strings() {
        let tmp = TempDir::new("oldbool");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "lyrics = true # l\ncover = true # a\n").unwrap();
        let prev = Config::load_from(&path).settings();
        assert_eq!(prev.lyrics, LyricsMode::Full);
        assert_eq!(prev.cover, CoverView::Static);
        let now = Settings {
            lyrics: LyricsMode::Split,
            cover: CoverView::Spin,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "lyrics = \"split\"          # l\ncover = \"spin\"            # a\n"
        );
    }

    #[test]
    fn lyrics_cycle_skips_split_without_room() {
        assert_eq!(LyricsMode::Off.next(true), LyricsMode::Split);
        assert_eq!(LyricsMode::Split.next(true), LyricsMode::Full);
        assert_eq!(LyricsMode::Full.next(true), LyricsMode::Off);
        assert_eq!(LyricsMode::Off.next(false), LyricsMode::Full);
        assert_eq!(LyricsMode::Split.next(false), LyricsMode::Full);
        assert_eq!(LyricsMode::Full.next(false), LyricsMode::Off);
        assert!(!LyricsMode::Off.is_on());
        assert!(LyricsMode::Split.is_on() && LyricsMode::Full.is_on());
    }

    #[test]
    fn cover_cycle_is_static_spin_off() {
        assert_eq!(CoverView::Static.next(), CoverView::Spin);
        assert_eq!(CoverView::Spin.next(), CoverView::Off);
        assert_eq!(CoverView::Off.next(), CoverView::Static);
        assert!(CoverView::Static.is_on() && CoverView::Spin.is_on());
        assert!(!CoverView::Off.is_on());
    }

    #[test]
    fn repeat_label_round_trips() {
        for r in [Repeat::Off, Repeat::Track, Repeat::Disc] {
            assert_eq!(Repeat::from_name(r.label()), Some(r));
        }
    }

    /// A unique temp directory, removed on drop. Never the real config.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU32, Ordering};
            static N: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "spndl-config-test-{tag}-{}-{}-{nanos}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        fn config(&self) -> PathBuf {
            self.0.join("spndl").join("config.toml")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn assert_is_default(c: &Config) {
        let d = Config::default();
        assert_eq!(c.device, d.device);
        assert_eq!(c.theme, d.theme);
        assert_eq!(c.volume, d.volume);
        assert_eq!(c.visualizer, d.visualizer);
        assert_eq!(c.mpris, d.mpris);
        assert_eq!(c.rip_dir, d.rip_dir);
        assert_eq!(c.paranoia, d.paranoia);
        assert_eq!(c.shuffle, d.shuffle);
        assert_eq!(c.repeat, d.repeat);
        assert_eq!(c.lyrics, d.lyrics);
        assert_eq!(c.cover, d.cover);
        assert_eq!(c.cover_renderer, d.cover_renderer);
        assert_eq!(c.lyrics_offset_ms, d.lyrics_offset_ms);
    }

    #[test]
    fn ensure_file_creates_defaults_that_round_trip() {
        let tmp = TempDir::new("create");
        let path = tmp.config();
        assert!(Config::ensure_file(&path).unwrap());
        let src = fs::read_to_string(&path).unwrap();
        // Strict parse: the created file must be valid as written.
        let parsed: Config = toml::from_str(&src).unwrap();
        assert_is_default(&parsed);
        assert_is_default(&Config::load_from(&path));
        // Every key, in order, each with a one-line comment.
        let keys: Vec<&str> = src
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                assert!(l.contains(" # "), "no comment on {l:?}");
                l.split('=').next().unwrap().trim()
            })
            .collect();
        assert_eq!(
            keys,
            [
                "device",
                "theme",
                "volume",
                "visualizer",
                "mpris",
                "rip_dir",
                "paranoia",
                "shuffle",
                "repeat",
                "lyrics",
                "cover",
                "cover_renderer",
                "lyrics_offset_ms"
            ]
        );
        assert!(src.contains("# t\n"));
        assert!(src.contains("# s\n"));
        assert!(src.contains("# r: off | track | disc\n"));
        assert!(src.contains("lyrics = \"off\" "));
        assert!(src.contains("cover = \"static\" "));
        assert!(src.contains("visualizer = \"spectrum\" "));
        assert!(src.contains("# v: spectrum | vu | scope | discman | off\n"));
        assert!(!src.contains("coverdisc"));
        assert!(src.contains("cover_renderer = \"auto\" "));
        assert!(src.contains("# C: auto | kitty | quarterblock | halfblock | braille | ascii\n"));
        assert!(!src.contains("# A:"));
        assert!(src.contains("# c: static | spin | off;"));
        assert!(src.contains("# l: off | split | full;"));
        assert!(src.contains("lyrics_offset_ms = 0 "));
    }

    #[test]
    fn save_changes_adds_new_keys_to_an_older_config() {
        let tmp = TempDir::new("older");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        // As written by a version that knew only the first nine keys.
        let original = "theme = \"hifi\"  # t\nvolume = 80 # + / -\nrepeat = \"off\" # r\n";
        fs::write(&path, original).unwrap();
        let prev = Settings::default();
        let now = Settings {
            lyrics: LyricsMode::Full,
            cover: CoverView::Off,
            cover_renderer: CoverRenderer::Kitty,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{original}lyrics = \"full\"\ncover = \"off\"\ncover_renderer = \"kitty\"\n")
        );
        let c = Config::load_from(&path);
        assert_eq!(c.lyrics, LyricsMode::Full);
        assert_eq!(c.cover, CoverView::Off);
        assert_eq!(c.cover_renderer, CoverRenderer::Kitty);
        // Changing one key later updates it in place and touches no other.
        let later = Settings {
            lyrics: LyricsMode::Split,
            ..now.clone()
        };
        assert!(Config::save_changes(&path, &now, &later).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{original}lyrics = \"split\"\ncover = \"off\"\ncover_renderer = \"kitty\"\n")
        );
    }

    #[test]
    fn quarterblock_parses_and_saves() {
        let c: Config = toml::from_str("cover_renderer = \"QuarterBlock\"").unwrap();
        assert_eq!(c.cover_renderer, CoverRenderer::Quarterblock);
        let tmp = TempDir::new("quarterblock");
        let path = tmp.config();
        Config::ensure_file(&path).unwrap();
        let created = fs::read_to_string(&path).unwrap();
        assert!(created.contains("auto | kitty | quarterblock | halfblock | braille | ascii"));
        let prev = Settings::default();
        let now = Settings {
            cover_renderer: CoverRenderer::Quarterblock,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let saved = fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("cover_renderer = \"quarterblock\" "),
            "{saved}"
        );
        assert_eq!(
            Config::load_from(&path).cover_renderer,
            CoverRenderer::Quarterblock
        );
        // and back to halfblock
        let back = Settings {
            cover_renderer: CoverRenderer::Halfblock,
            ..now.clone()
        };
        assert!(Config::save_changes(&path, &now, &back).unwrap());
        assert_eq!(
            Config::load_from(&path).cover_renderer,
            CoverRenderer::Halfblock
        );
    }

    #[test]
    fn lyrics_offset_is_never_written() {
        let tmp = TempDir::new("offset");
        let path = tmp.config();
        Config::ensure_file(&path).unwrap();
        let before = fs::read_to_string(&path).unwrap();
        let prev = Settings::default();
        let now = Settings {
            lyrics: LyricsMode::Full,
            ..prev.clone()
        };
        Config::save_changes(&path, &prev, &now).unwrap();
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            before.replace("lyrics = \"off\"  ", "lyrics = \"full\" ")
        );
        assert!(after.contains("lyrics_offset_ms = 0 "));
    }

    #[test]
    fn ensure_file_keeps_existing_file() {
        let tmp = TempDir::new("keep");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "volume = 3 # mine\n").unwrap();
        assert!(!Config::ensure_file(&path).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "volume = 3 # mine\n");
    }

    #[test]
    fn save_changes_updates_only_changed_keys() {
        let tmp = TempDir::new("save");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let original = "\
# my settings
theme = \"amber\"   # t, my favourite
future_key = [1, 2]  # unknown to this version

# loud
volume = 80 # + / -
visualizer = \"vu\"
";
        fs::write(&path, original).unwrap();
        let prev = Settings {
            theme: "amber".into(),
            ..Settings::default()
        };
        let now = Settings {
            volume: 35,
            shuffle: true,
            repeat: Repeat::Disc,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(
            written,
            "\
# my settings
theme = \"amber\"   # t, my favourite
future_key = [1, 2]  # unknown to this version

# loud
volume = 35               # + / -
visualizer = \"vu\"
shuffle = true
repeat = \"disc\"
"
        );
        let c = Config::load_from(&path);
        assert_eq!(c.volume, 35);
        assert!(c.shuffle);
        assert_eq!(c.repeat, Repeat::Disc);
        // No temp file left behind.
        assert!(!path.with_file_name("config.toml.tmp").exists());
    }

    #[test]
    fn save_changes_keeps_comments_of_created_file() {
        let tmp = TempDir::new("created");
        let path = tmp.config();
        Config::ensure_file(&path).unwrap();
        let before = fs::read_to_string(&path).unwrap();
        let prev = Settings::default();
        let now = Settings {
            theme: "Nord".into(),
            visualizer: "discman".into(),
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            before
                .replace("theme = \"hifi\"  ", "theme = \"Nord\"  ")
                .replace("visualizer = \"spectrum\" ", "visualizer = \"discman\"  ")
        );
        let c = Config::load_from(&path);
        assert_eq!(c.theme, "Nord");
        assert_eq!(c.visualizer, "discman");
        assert_eq!(c.device, "/dev/sr0");
    }

    #[test]
    fn an_old_coverdisc_visualizer_loads_and_is_rewritten_on_change() {
        let tmp = TempDir::new("coverdisc");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "visualizer = \"coverdisc\" # v: spectrum | vu | scope | discman | coverdisc | off\n\
             volume = 7\n",
        )
        .unwrap();
        // No parse error: the other keys keep their values.
        let c = Config::load_from(&path);
        assert_eq!(c.volume, 7);
        assert_eq!(c.visualizer, "coverdisc");
        assert_eq!(
            crate::ui::viz::VizKind::from_config(&c.visualizer),
            crate::ui::viz::VizKind::Spectrum
        );
        // Once the visualizer changes, the real name and the current comment
        // are written.
        let prev = c.settings();
        let now = Settings {
            visualizer: "vu".into(),
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            "visualizer = \"vu\"         # v: spectrum | vu | scope | discman | off\n\
             volume = 7\n"
        );
        assert!(!after.contains("coverdisc"));
    }

    /// A config as the older versions wrote it, with the stale comments.
    const STALE_FILE: &str = "theme = \"hifi\"  # t\n\
        visualizer = \"spectrum\" # v: spectrum | vu | scope | discman | coverdisc\n\
        lyrics = \"off\"  # l: lyrics pane shown; lookups happen only while it is shown\n\
        cover = \"spin\"  # a: cover shown; false also means nothing is downloaded\n\
        cover_renderer = \"auto\" # A: auto | kitty | halfblock | braille | ascii\n";

    #[test]
    fn save_changes_refreshes_stale_generated_comments() {
        let tmp = TempDir::new("stale");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, STALE_FILE).unwrap();
        let prev = Settings::default();
        let now = Settings {
            visualizer: "scope".into(),
            lyrics: LyricsMode::Split,
            cover: CoverView::Off,
            cover_renderer: CoverRenderer::Kitty,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            "theme = \"hifi\"  # t\n\
             visualizer = \"scope\"      # v: spectrum | vu | scope | discman | off\n\
             lyrics = \"split\"          # l: off | split | full; lookups happen only while shown\n\
             cover = \"off\"             # c: static | spin | off; off also means nothing is downloaded\n\
             cover_renderer = \"kitty\"  # C: auto | kitty | quarterblock | halfblock | braille | ascii\n"
        );
        // The file still parses and the comment column is the generated one.
        let c = Config::load_from(&path);
        assert_eq!(c.cover_renderer, CoverRenderer::Kitty);
        for line in after.lines().skip(1) {
            assert_eq!(line.find('#'), Some(COMMENT_COLUMN), "{line:?}");
        }
    }

    #[test]
    fn save_changes_keeps_user_written_comments() {
        let tmp = TempDir::new("usercomment");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "# mine\ncover_renderer = \"auto\" # my pick, do not touch\n\
             cover = \"spin\" # A: something I wrote myself\nvolume = 50\n",
        )
        .unwrap();
        let prev = Settings::default();
        let now = Settings {
            cover_renderer: CoverRenderer::Braille,
            cover: CoverView::Off,
            volume: 60,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let after = fs::read_to_string(&path).unwrap();
        // Text kept (the column is still tidied); an unknown value of a
        // different key is not mistaken for a stale comment.
        assert!(after.starts_with("# mine\n"), "{after}");
        assert!(
            after.contains("cover_renderer = \"braille\" # my pick, do not touch\n"),
            "{after}"
        );
        assert!(after.contains("# A: something I wrote myself\n"), "{after}");
        // A key without a comment stays without one.
        assert!(after.contains("volume = 60\n"), "{after}");
    }

    #[test]
    fn save_changes_refreshes_only_the_keys_it_writes() {
        let tmp = TempDir::new("onlywritten");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, STALE_FILE).unwrap();
        let prev = Settings::default();
        let now = Settings {
            theme: "Nord".into(),
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(
            after,
            STALE_FILE.replace("theme = \"hifi\"  ", "theme = \"Nord\"            ")
        );
    }

    #[test]
    fn every_stale_comment_is_distinct_from_the_current_one() {
        for (key, current, stale) in KEY_COMMENTS {
            assert!(!stale.contains(&current), "{key}");
        }
        // The renderer comment names C, never the freed A.
        assert!(key_comment("cover_renderer").unwrap().starts_with("C: "));
    }

    #[test]
    fn save_changes_leaves_unparsable_file_alone() {
        let tmp = TempDir::new("bad");
        let path = tmp.config();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let prev = Settings::default();
        let now = Settings {
            volume: 10,
            ..prev.clone()
        };
        // Not TOML at all, and valid TOML that is not a valid config.
        for bad in ["volume = = 5\n[[[", "volume = \"loud\" # oops\n"] {
            fs::write(&path, bad).unwrap();
            let err = Config::save_changes(&path, &prev, &now).unwrap_err();
            assert!(format!("{err:#}").contains("config.toml"), "{err:#}");
            assert_eq!(fs::read(&path).unwrap(), bad.as_bytes());
            assert!(!path.with_file_name("config.toml.tmp").exists());
        }
    }

    #[test]
    fn save_changes_writes_nothing_without_a_change() {
        let tmp = TempDir::new("same");
        let path = tmp.config();
        let s = Settings {
            volume: 42,
            ..Settings::default()
        };
        assert!(!Config::save_changes(&path, &s, &s.clone()).unwrap());
        assert!(!path.exists());
        assert!(!path.parent().unwrap().exists());
        // An existing (even unparsable) file is not read or touched either.
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "not [toml").unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(!Config::save_changes(&path, &s, &s).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "not [toml");
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn save_changes_creates_missing_file_with_changed_keys() {
        let tmp = TempDir::new("missing");
        let path = tmp.config();
        let prev = Settings::default();
        let now = Settings {
            volume: 55,
            ..prev.clone()
        };
        assert!(Config::save_changes(&path, &prev, &now).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "volume = 55\n");
    }
}
