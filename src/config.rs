//! ~/.config/spndl/config.toml — all fields optional; missing file means defaults.

use serde::Deserialize;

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
        }
    }
}

impl Config {
    pub fn rip_dir_path(&self) -> std::path::PathBuf {
        if let Some(rest) = self.rip_dir.strip_prefix("~/") {
            if let Some(home) = dirs::home_dir() {
                return home.join(rest);
            }
        }
        std::path::PathBuf::from(&self.rip_dir)
    }

    pub fn load() -> Self {
        let Some(dir) = dirs::config_dir() else {
            return Self::default();
        };
        let path = dir.join("spndl").join("config.toml");
        match std::fs::read_to_string(&path) {
            Ok(src) => toml::from_str(&src).unwrap_or_else(|e| {
                eprintln!("spndl: bad config {}: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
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
    }
}
