//! Visualizers: spectrum analyzer, stereo VU meters, oscilloscope, and an
//! ASCII Discman-style portable player with a spinning CD in its window.
//! All of them tap the same recent-sample buffer published by the player.

use std::sync::Arc;
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine};
use ratatui::widgets::Widget;
use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::player::Shared;
use crate::theme::Theme;

const FFT_SIZE: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VizKind {
    Spectrum,
    Vu,
    Scope,
    Discman,
}

impl VizKind {
    pub fn next(self) -> Self {
        match self {
            VizKind::Spectrum => VizKind::Vu,
            VizKind::Vu => VizKind::Scope,
            VizKind::Scope => VizKind::Discman,
            VizKind::Discman => VizKind::Spectrum,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            VizKind::Spectrum => "spectrum",
            VizKind::Vu => "vu",
            VizKind::Scope => "scope",
            VizKind::Discman => "discman",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "spectrum" => Some(VizKind::Spectrum),
            "vu" => Some(VizKind::Vu),
            "scope" => Some(VizKind::Scope),
            "disc" | "discman" | "cd" => Some(VizKind::Discman),
            _ => None,
        }
    }
}

/// Facts the visualizer shows on the Discman LCD.
#[derive(Clone, Copy)]
pub struct NowInfo {
    pub playing: bool,
    pub paused: bool,
    pub track_no: Option<u8>,
    pub elapsed_secs: u64,
    pub volume: u8,
}

pub struct VizState {
    pub kind: VizKind,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    bars: Vec<f32>,
    peaks: Vec<f32>,
    vu_level: [f32; 2],
    vu_peak: [f32; 2],
    angle: f64,
    samples: Vec<(f32, f32)>,
    last: Instant,
    dt: f32,
}

impl VizState {
    pub fn new(kind: VizKind) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT_SIZE);
        let window = (0..FFT_SIZE)
            .map(|i| {
                let x = i as f32 / (FFT_SIZE - 1) as f32;
                0.5 - 0.5 * (std::f32::consts::TAU * x).cos()
            })
            .collect();
        Self {
            kind,
            fft,
            window,
            bars: Vec::new(),
            peaks: Vec::new(),
            vu_level: [0.0; 2],
            vu_peak: [0.0; 2],
            angle: 0.0,
            samples: Vec::with_capacity(4096),
            last: Instant::now(),
            dt: 0.0,
        }
    }

    /// Copy the latest audio out of the player's tap; called once per frame.
    pub fn update(&mut self, shared: &Shared) {
        let now = Instant::now();
        self.dt = (now - self.last).as_secs_f32().min(0.1);
        self.last = now;
        if let Ok(v) = shared.viz.lock() {
            self.samples.clear();
            self.samples.extend(v.iter().copied());
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, info: NowInfo) {
        if area.width < 4 || area.height < 3 {
            return;
        }
        match self.kind {
            VizKind::Spectrum => self.render_spectrum(area, buf, theme, info.playing),
            VizKind::Vu => self.render_vu(area, buf, theme, info.playing),
            VizKind::Scope => self.render_scope(area, buf, theme),
            VizKind::Discman => self.render_discman(area, buf, theme, info),
        }
    }

    // -- spectrum ----------------------------------------------------------

    fn analyze(&mut self, n_bars: usize, active: bool) {
        if self.bars.len() != n_bars {
            self.bars = vec![0.0; n_bars];
            self.peaks = vec![0.0; n_bars];
        }
        let mut new = vec![0.0f32; n_bars];
        if active && !self.samples.is_empty() {
            let mut fbuf: Vec<Complex<f32>> = Vec::with_capacity(FFT_SIZE);
            let start = self.samples.len().saturating_sub(FFT_SIZE);
            let slice = &self.samples[start..];
            let pad = FFT_SIZE - slice.len();
            for i in 0..FFT_SIZE {
                let s = if i < pad {
                    0.0
                } else {
                    let (l, r) = slice[i - pad];
                    (l + r) * 0.5
                };
                fbuf.push(Complex::new(s * self.window[i], 0.0));
            }
            self.fft.process(&mut fbuf);

            let f_min = 40.0f32;
            let f_max = 16000.0f32;
            let bin_hz = 44100.0 / FFT_SIZE as f32;
            for (b, v) in new.iter_mut().enumerate() {
                let lo = f_min * (f_max / f_min).powf(b as f32 / n_bars as f32);
                let hi = f_min * (f_max / f_min).powf((b + 1) as f32 / n_bars as f32);
                let b0 = ((lo / bin_hz) as usize).clamp(1, FFT_SIZE / 2 - 1);
                let b1 = ((hi / bin_hz).ceil() as usize).clamp(b0 + 1, FFT_SIZE / 2);
                let mut m = 0.0f32;
                for c in &fbuf[b0..b1] {
                    m = m.max(c.norm());
                }
                let db = 20.0 * (m * 2.0 / FFT_SIZE as f32 + 1e-9).log10();
                *v = ((db + 58.0) / 58.0).clamp(0.0, 1.0);
            }
        }
        // Smooth decay; peaks fall slower.
        for (i, v) in new.iter().enumerate() {
            self.bars[i] = v.max(self.bars[i] - 1.8 * self.dt);
            self.peaks[i] = self.bars[i].max(self.peaks[i] - 0.35 * self.dt);
        }
    }

    fn render_spectrum(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, active: bool) {
        let bar_w = 2u16;
        let n_bars = ((area.width / bar_w) as usize).clamp(4, 96);
        self.analyze(n_bars, active);
        let h = area.height as usize;
        let x0 = area.x + (area.width - n_bars as u16 * bar_w) / 2;
        const EIGHTHS: [&str; 9] = ["", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        for b in 0..n_bars {
            let x = x0 + b as u16 * bar_w;
            let level = self.bars[b] * (h as f32);
            let full = level.floor() as usize;
            let part = ((level - full as f32) * 8.0) as usize;
            for row in 0..h {
                let y = area.y + (h - 1 - row) as u16;
                let frac = row as f32 / h.max(1) as f32;
                let style = Style::new().fg(theme.gradient_at(frac));
                let sym = if row < full {
                    "█"
                } else if row == full && part > 0 {
                    EIGHTHS[part]
                } else {
                    continue;
                };
                buf.set_string(x, y, sym, style);
            }
            // Peak-hold marker.
            let p = (self.peaks[b] * h as f32).round() as usize;
            if p > full && p <= h {
                let y = area.y + (h - p) as u16;
                buf.set_string(x, y, "▔", Style::new().fg(theme.gradient_at(0.95)));
            }
        }
    }

    // -- VU meters ---------------------------------------------------------

    fn render_vu(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, active: bool) {
        // RMS + peak over the recent window, in dB mapped from -48..0.
        let mut lvl = [0.0f32; 2];
        if active && !self.samples.is_empty() {
            let n = self.samples.len().min(2048);
            let start = self.samples.len() - n;
            let (mut sl, mut sr) = (0.0f64, 0.0f64);
            for &(l, r) in &self.samples[start..] {
                sl += (l as f64) * (l as f64);
                sr += (r as f64) * (r as f64);
            }
            let to_unit = |ms: f64| {
                let db = 10.0 * (ms + 1e-12).log10();
                (((db + 48.0) / 48.0).clamp(0.0, 1.0)) as f32
            };
            lvl = [to_unit(sl / n as f64), to_unit(sr / n as f64)];
        }
        for (ch, v) in lvl.iter().enumerate() {
            self.vu_level[ch] = v.max(self.vu_level[ch] - 2.5 * self.dt);
            self.vu_peak[ch] = self.vu_level[ch].max(self.vu_peak[ch] - 0.3 * self.dt);
        }

        let bar_x = area.x + 4;
        let bar_w = area.width.saturating_sub(10);
        if bar_w < 4 {
            return;
        }
        let rows = [area.y + area.height / 3, area.y + 2 * area.height / 3];
        for (ch, label) in ["L", "R"].iter().enumerate() {
            let y = rows[ch];
            buf.set_string(
                area.x + 1,
                y,
                *label,
                Style::new().fg(theme.fg).add_modifier(Modifier::BOLD),
            );
            let filled = (self.vu_level[ch] * bar_w as f32).round() as u16;
            for i in 0..bar_w {
                let frac = i as f32 / bar_w as f32;
                let (sym, style) = if i < filled {
                    ("█", Style::new().fg(theme.gradient_at(frac)))
                } else {
                    ("░", Style::new().fg(theme.dim))
                };
                buf.set_string(bar_x + i, y, sym, style);
            }
            let peak = (self.vu_peak[ch] * (bar_w - 1) as f32).round() as u16;
            buf.set_string(
                bar_x + peak,
                y,
                "▌",
                Style::new()
                    .fg(theme.gradient_at(0.98))
                    .add_modifier(Modifier::BOLD),
            );
            let db = if self.vu_level[ch] > 0.0 {
                format!("{:>+5.1}", self.vu_level[ch] * 48.0 - 48.0)
            } else {
                "  -∞ ".into()
            };
            buf.set_string(bar_x + bar_w + 1, y, db, Style::new().fg(theme.dim));
        }
    }

    // -- oscilloscope ------------------------------------------------------

    fn render_scope(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let n = (area.width as usize * 2).clamp(16, self.samples.len().max(16));
        let start = self.samples.len().saturating_sub(n);
        let pts: Vec<(f32, f32)> = self.samples[start..].to_vec();
        let accent = theme.accent;
        let second = theme.gradient_at(0.35);
        let canvas = Canvas::default()
            .marker(Marker::Braille)
            .x_bounds([0.0, n.max(2) as f64 - 1.0])
            .y_bounds([-1.2, 1.2])
            .paint(move |ctx| {
                for w in pts.windows(2).enumerate() {
                    let (i, pair) = w;
                    let amp = 1.4f64;
                    ctx.draw(&CanvasLine {
                        x1: i as f64,
                        y1: (pair[0].1 as f64 * amp).clamp(-1.15, 1.15),
                        x2: (i + 1) as f64,
                        y2: (pair[1].1 as f64 * amp).clamp(-1.15, 1.15),
                        color: second,
                    });
                }
                for w in pts.windows(2).enumerate() {
                    let (i, pair) = w;
                    let amp = 1.4f64;
                    ctx.draw(&CanvasLine {
                        x1: i as f64,
                        y1: (pair[0].0 as f64 * amp).clamp(-1.15, 1.15),
                        x2: (i + 1) as f64,
                        y2: (pair[1].0 as f64 * amp).clamp(-1.15, 1.15),
                        color: accent,
                    });
                }
            });
        canvas.render(area, buf);
    }

    // -- Discman -----------------------------------------------------------

    fn render_discman(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, info: NowInfo) {
        if info.playing {
            // ~0.9 rev/s: fast enough to obviously spin, slow enough to track.
            self.angle += self.dt as f64 * std::f64::consts::TAU * 0.9;
        }
        if area.width < 30 || area.height < 11 {
            // Not enough room for the whole device: just the spinning disc.
            draw_disc(buf, theme, area, self.angle, info.playing);
            return;
        }

        let bw = area.width.clamp(30, 52);
        let bh = area.height.clamp(11, 16);
        let bx = area.x + (area.width - bw) / 2;
        let by = area.y + (area.height - bh) / 2;
        let border = Style::new().fg(theme.border);
        let dim = Style::new().fg(theme.dim);
        let fg = Style::new().fg(theme.fg);
        let accent = Style::new().fg(theme.accent).add_modifier(Modifier::BOLD);

        // Body shell.
        buf.set_string(
            bx,
            by,
            format!("╭{}╮", "─".repeat((bw - 2) as usize)),
            border,
        );
        for y in by + 1..by + bh - 1 {
            buf.set_string(bx, y, "│", border);
            buf.set_string(bx + bw - 1, y, "│", border);
        }
        buf.set_string(
            bx,
            by + bh - 1,
            format!("╰{}╯", "─".repeat((bw - 2) as usize)),
            border,
        );
        // Hinge nubs on the left edge.
        if bh >= 12 {
            buf.set_string(bx, by + 2, "╡", border);
            buf.set_string(bx, by + bh - 3, "╡", border);
        }

        // Brand line.
        buf.set_string(bx + 2, by + 1, "SPNDL", accent);
        buf.set_string(bx + 8, by + 1, "CD-P50 ／ スピンドル", dim);
        let dbb = "DBB◉";
        buf.set_string(bx + bw - 2 - dbb.len() as u16, by + 1, dbb, dim);

        // LCD strip. (Geometric shapes only — U+23xx media symbols render as
        // double-width emoji in many terminals and break the layout.)
        let state_glyph = if info.paused {
            "▮▮"
        } else if info.playing {
            "▶"
        } else {
            "■"
        };
        let lcd = format!(
            " TR {:02}  {:02}:{:02} {} ",
            info.track_no.unwrap_or(0),
            info.elapsed_secs / 60,
            info.elapsed_secs % 60,
            state_glyph
        );
        let lcd_style = Style::new().fg(theme.bg).bg(theme.accent);
        buf.set_string(bx + 2, by + 2, &lcd, lcd_style);
        let vol_blocks = (info.volume as u16 + 10) / 20;
        let vol: String = (0..5)
            .map(|i| if i < vol_blocks { '▮' } else { '▯' })
            .collect();
        buf.set_string(bx + bw - 11, by + 2, format!("VOL {vol}"), dim);

        // Buttons down the right side.
        let btns = [
            "◀◀",
            if info.playing && !info.paused {
                "▮▮"
            } else {
                "▶"
            },
            "▶▶",
            "▲",
        ];
        let btn_x = bx + bw - 6;
        let btn_y0 = by + 4;
        for (i, b) in btns.iter().enumerate() {
            let y = btn_y0 + (i as u16) * 2;
            if y < by + bh - 2 {
                let style = if i == 1 { accent } else { fg };
                buf.set_string(btn_x, y, format!("({b})"), style);
            }
        }

        // Bottom detail line.
        if bw > 34 {
            buf.set_string(bx + 2, by + bh - 2, "PHONES ⌾", dim);
            let open = "OPEN ▷";
            buf.set_string(bx + bw - 2 - open.len() as u16, by + bh - 2, open, dim);
        }

        // Disc window: everything left of the buttons, below the LCD.
        let win = Rect {
            x: bx + 2,
            y: by + 3,
            width: btn_x.saturating_sub(bx + 3),
            height: bh.saturating_sub(5),
        };
        draw_disc(buf, theme, win, self.angle, info.playing);
    }
}

/// Draw a spinning CD into `area`. Iridescent shimmer plus a bright sheen
/// wedge that sweeps around while playing.
pub(crate) fn draw_disc(buf: &mut Buffer, theme: &Theme, area: Rect, angle: f64, playing: bool) {
    if area.width < 6 || area.height < 3 {
        return;
    }
    let yr = (area.height as f64) / 2.0;
    // Terminal cells are ~2x taller than wide.
    let xr = (yr * 2.0).min(area.width as f64 / 2.0);
    let cx = area.x as f64 + area.width as f64 / 2.0;
    let cy = area.y as f64 + area.height as f64 / 2.0;

    for row in 0..area.height {
        for col in 0..area.width {
            let x = area.x + col;
            let y = area.y + row;
            let nx = (x as f64 + 0.5 - cx) / xr;
            let ny = (y as f64 + 0.5 - cy) / yr;
            let rr = (nx * nx + ny * ny).sqrt();
            if rr > 0.97 {
                continue;
            }
            let ang = ny.atan2(nx);
            let (sym, style) = if rr < 0.10 {
                // Spindle hole.
                (" ", Style::new())
            } else if rr < 0.22 {
                ("·", Style::new().fg(theme.dim))
            } else {
                // Circular "grain" from the local tangent direction.
                let tangent = ang + std::f64::consts::FRAC_PI_2;
                let q = ((tangent / std::f64::consts::PI * 4.0).rem_euclid(4.0)) as usize;
                let sym = ["─", "╲", "│", "╱"][q % 4];
                let rim = rr > 0.85;
                let idx = (ang - angle).rem_euclid(std::f64::consts::TAU);
                let sheen = (ang - angle).rem_euclid(std::f64::consts::PI);
                if playing && rim && !(0.30..=std::f64::consts::TAU - 0.30).contains(&idx) {
                    // Rotating index marker so the spin reads even without color.
                    (
                        "◆",
                        Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
                    )
                } else if rim {
                    (sym, Style::new().fg(theme.dim))
                } else if playing && !(0.28..=std::f64::consts::PI - 0.28).contains(&sheen) {
                    // Bright sheen wedge sweeping around.
                    (
                        sym,
                        Style::new()
                            .fg(theme.gradient_at(1.0))
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    // Iridescent shimmer that rotates with the disc.
                    let shimmer = ((ang * 3.0 + rr * 5.0 - angle).sin() * 0.5 + 0.5) as f32;
                    (sym, Style::new().fg(theme.gradient_at(shimmer * 0.85)))
                }
            };
            buf.set_string(x, y, sym, style);
        }
    }
}
