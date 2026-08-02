//! Color themes: built-ins plus user themes from ~/.config/spndl/themes/*.toml.

use ratatui::style::Color;
use serde::Deserialize;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub bg: Color,
    pub fg: Color,
    pub accent: Color,
    pub dim: Color,
    pub border: Color,
    pub gradient: Vec<(u8, u8, u8)>,
}

impl Theme {
    /// Sample the visualizer gradient at t in [0, 1].
    pub fn gradient_at(&self, t: f32) -> Color {
        let g = &self.gradient;
        if g.is_empty() {
            return self.accent;
        }
        if g.len() == 1 {
            let (r, gg, b) = g[0];
            return Color::Rgb(r, gg, b);
        }
        let t = t.clamp(0.0, 1.0) * (g.len() - 1) as f32;
        let i = (t.floor() as usize).min(g.len() - 2);
        let f = t - i as f32;
        let (r0, g0, b0) = g[i];
        let (r1, g1, b1) = g[i + 1];
        let lerp = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f).round() as u8;
        Color::Rgb(lerp(r0, r1), lerp(g0, g1), lerp(b0, b1))
    }
}

fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn triple(hex: u32) -> (u8, u8, u8) {
    ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub fn builtins() -> Vec<Theme> {
    vec![
        Theme {
            name: "Hi-Fi Phosphor".into(),
            bg: rgb(0x020c04),
            fg: rgb(0x33ff66),
            accent: rgb(0x8dffb0),
            dim: rgb(0x1c6b33),
            border: rgb(0x22aa44),
            gradient: vec![
                triple(0x004416),
                triple(0x00c853),
                triple(0x69f0ae),
                triple(0xe8ffe8),
            ],
        },
        Theme {
            name: "Amber CRT".into(),
            bg: rgb(0x120900),
            fg: rgb(0xffb000),
            accent: rgb(0xffd75f),
            dim: rgb(0x8a5d00),
            border: rgb(0xcc8400),
            gradient: vec![
                triple(0x4a2b00),
                triple(0xff8f00),
                triple(0xffc046),
                triple(0xfff3d6),
            ],
        },
        Theme {
            name: "Vaporwave".into(),
            bg: rgb(0x14041f),
            fg: rgb(0xf5d0ff),
            accent: rgb(0x01f9f2),
            dim: rgb(0x6b4390),
            border: rgb(0xb5179e),
            gradient: vec![
                triple(0x3a0ca3),
                triple(0x7b2ff7),
                triple(0xf72585),
                triple(0x01f9f2),
            ],
        },
        Theme {
            name: "Nord".into(),
            bg: rgb(0x2e3440),
            fg: rgb(0xd8dee9),
            accent: rgb(0x88c0d0),
            dim: rgb(0x616e88),
            border: rgb(0x5e81ac),
            gradient: vec![
                triple(0x3b4252),
                triple(0x81a1c1),
                triple(0x88c0d0),
                triple(0x8fbcbb),
                triple(0xeceff4),
            ],
        },
        Theme {
            name: "Dracula".into(),
            bg: rgb(0x282a36),
            fg: rgb(0xf8f8f2),
            accent: rgb(0xbd93f9),
            dim: rgb(0x6272a4),
            border: rgb(0x6272a4),
            gradient: vec![
                triple(0x44475a),
                triple(0xbd93f9),
                triple(0xff79c6),
                triple(0xf1fa8c),
            ],
        },
    ]
}

/// TOML shape of a user theme file.
#[derive(Deserialize)]
struct ThemeFile {
    name: Option<String>,
    bg: String,
    fg: String,
    accent: String,
    dim: Option<String>,
    border: Option<String>,
    gradient: Option<Vec<String>>,
}

pub fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(s, 16).ok()?;
    Some(triple(n))
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (l(a.0, b.0), l(a.1, b.1), l(a.2, b.2))
}

pub fn parse_theme(toml_src: &str, fallback_name: &str) -> Option<Theme> {
    let tf: ThemeFile = toml::from_str(toml_src).ok()?;
    let bg = parse_hex(&tf.bg)?;
    let fg = parse_hex(&tf.fg)?;
    let accent = parse_hex(&tf.accent)?;
    let dim = tf
        .dim
        .as_deref()
        .and_then(parse_hex)
        .unwrap_or(mix(bg, fg, 0.45));
    let border = tf.border.as_deref().and_then(parse_hex).unwrap_or(accent);
    let gradient = match tf.gradient {
        Some(list) => {
            let g: Vec<_> = list.iter().filter_map(|s| parse_hex(s)).collect();
            if g.is_empty() {
                vec![mix(bg, accent, 0.4), accent, fg]
            } else {
                g
            }
        }
        None => vec![mix(bg, accent, 0.4), accent, fg],
    };
    Some(Theme {
        name: tf.name.unwrap_or_else(|| fallback_name.to_string()),
        bg: Color::Rgb(bg.0, bg.1, bg.2),
        fg: Color::Rgb(fg.0, fg.1, fg.2),
        accent: Color::Rgb(accent.0, accent.1, accent.2),
        dim: Color::Rgb(dim.0, dim.1, dim.2),
        border: Color::Rgb(border.0, border.1, border.2),
        gradient,
    })
}

fn load_user_themes(dir: &Path) -> Vec<Theme> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<_> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    paths.sort();
    for p in paths {
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "custom".into());
        if let Ok(src) = std::fs::read_to_string(&p) {
            if let Some(t) = parse_theme(&src, &stem) {
                out.push(t);
            }
        }
    }
    out
}

/// All available themes: built-ins first, then user themes.
pub fn all_themes() -> Vec<Theme> {
    let mut themes = builtins();
    if let Some(cfg) = dirs::config_dir() {
        themes.extend(load_user_themes(&cfg.join("spndl").join("themes")));
    }
    themes
}

/// Match a config name like "hifi" / "amber crt" against a theme, loosely.
pub fn find_theme(themes: &[Theme], wanted: &str) -> Option<usize> {
    let norm = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase()
    };
    let w = norm(wanted);
    if w.is_empty() {
        return None;
    }
    themes
        .iter()
        .position(|t| norm(&t.name) == w)
        .or_else(|| themes.iter().position(|t| norm(&t.name).starts_with(&w)))
        .or_else(|| themes.iter().position(|t| norm(&t.name).contains(&w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_parses() {
        assert_eq!(parse_hex("#ff8000"), Some((255, 128, 0)));
        assert_eq!(parse_hex("00ff00"), Some((0, 255, 0)));
        assert_eq!(parse_hex("#nope!!"), None);
        assert_eq!(parse_hex("#fff"), None);
    }

    #[test]
    fn gradient_endpoints() {
        let t = &builtins()[0];
        let lo = t.gradient_at(0.0);
        let hi = t.gradient_at(1.0);
        let (r, g, b) = t.gradient[0];
        assert_eq!(lo, Color::Rgb(r, g, b));
        let (r, g, b) = *t.gradient.last().unwrap();
        assert_eq!(hi, Color::Rgb(r, g, b));
    }

    #[test]
    fn theme_toml_parses() {
        let src = r##"
name = "Test"
bg = "#101010"
fg = "#e0e0e0"
accent = "#00ff9f"
gradient = ["#003322", "#00ff9f"]
"##;
        let t = parse_theme(src, "fallback").unwrap();
        assert_eq!(t.name, "Test");
        assert_eq!(t.gradient.len(), 2);
        assert_eq!(t.border, t.accent); // derived default
    }

    #[test]
    fn find_theme_loose() {
        let themes = builtins();
        assert_eq!(
            find_theme(&themes, "hifi").map(|i| &themes[i].name as &str),
            Some("Hi-Fi Phosphor")
        );
        assert!(find_theme(&themes, "amber").is_some());
        assert!(find_theme(&themes, "no-such-theme").is_none());
    }
}
