//! Visualizers: spectrum analyzer, stereo VU meters, oscilloscope, an
//! ASCII Discman-style portable player with a spinning CD in its window, and
//! the spinning cover disc (plan phase 4). All of them tap the same
//! recent-sample buffer published by the player; every disc drawing shares
//! the spin angle kept in [`VizState`].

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
use unicode_width::UnicodeWidthStr;

use crate::player::Shared;
use crate::theme::Theme;

const FFT_SIZE: usize = 2048;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VizKind {
    Spectrum,
    Vu,
    Scope,
    Discman,
    /// The cover picture on a spinning disc (plan step V1). The picture
    /// case is drawn by `ui::draw_cover_disc`; [`VizState::render`] only
    /// draws the fallback disc (no cover, still loading, `cover = false`).
    CoverDisc,
    /// No visualizer: the lower-left pane goes to the cover box, the lyrics
    /// or an empty pane (see `ui::layout`). Draws nothing.
    Off,
}

impl VizKind {
    /// The plain `v` cycle: spectrum → vu → scope → discman → coverdisc →
    /// off → spectrum.
    pub fn next(self) -> Self {
        match self {
            VizKind::Spectrum => VizKind::Vu,
            VizKind::Vu => VizKind::Scope,
            VizKind::Scope => VizKind::Discman,
            VizKind::Discman => VizKind::CoverDisc,
            VizKind::CoverDisc => VizKind::Off,
            VizKind::Off => VizKind::Spectrum,
        }
    }

    /// A disc drawing that `cover = spin` makes redundant (discman,
    /// coverdisc).
    pub fn is_disc(self) -> bool {
        matches!(self, VizKind::Discman | VizKind::CoverDisc)
    }

    /// The `v` cycle, skipping discman and coverdisc when `skip_discs`
    /// (cover = spin).
    pub fn next_allowed(self, skip_discs: bool) -> Self {
        let mut k = self.next();
        while skip_discs && k.is_disc() {
            k = k.next();
        }
        k
    }

    /// `self` if allowed, otherwise the next allowed visualizer in the cycle
    /// (used when the cover switches to spin while a disc kind is active).
    /// `Off` is skipped too, so a visualizer stays on screen.
    pub fn allowed(self, skip_discs: bool) -> Self {
        if skip_discs && self.is_disc() {
            let mut k = self.next_allowed(true);
            if k == VizKind::Off {
                k = k.next_allowed(true);
            }
            k
        } else {
            self
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            VizKind::Spectrum => "spectrum",
            VizKind::Vu => "vu",
            VizKind::Scope => "scope",
            VizKind::Discman => "discman",
            VizKind::CoverDisc => "coverdisc",
            VizKind::Off => "off",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "spectrum" => Some(VizKind::Spectrum),
            "vu" => Some(VizKind::Vu),
            "scope" => Some(VizKind::Scope),
            "disc" | "discman" | "cd" => Some(VizKind::Discman),
            "coverdisc" | "cover-disc" | "cover_disc" => Some(VizKind::CoverDisc),
            "off" | "none" => Some(VizKind::Off),
            _ => None,
        }
    }
}

/// Outer height (borders included) of the compact VU strip: the L and R
/// bars on adjacent rows plus the scale row. `ui::layout` sizes the strip
/// under the cover box with it.
pub const VU_HEIGHT: u16 = 5;

/// Inner rows of the compact VU: L, R and the scale.
const VU_INNER_ROWS: u16 = VU_HEIGHT - 2;

/// Rows of the compact VU block inside `area` as `(l, r, scale)`: three
/// adjacent rows, vertically centred. `None` when `area` is too short.
fn vu_rows(area: Rect) -> Option<(u16, u16, u16)> {
    if area.height < VU_INNER_ROWS {
        return None;
    }
    let y0 = area.y + (area.height - VU_INNER_ROWS) / 2;
    Some((y0, y0 + 1, y0 + 2))
}

/// dB marks of the VU scale (the bar spans -48..0 dB).
const VU_SCALE_DB: [i32; 5] = [-48, -36, -24, -12, 0];

/// Scale labels for a bar `bar_w` cells wide: `(x offset, text)`, centred
/// on the mark and kept inside the bar; marks that would touch the previous
/// label are dropped.
fn vu_scale_labels(bar_w: u16) -> Vec<(u16, String)> {
    let mut out: Vec<(u16, String)> = Vec::new();
    if bar_w < 4 {
        return out;
    }
    let mut next_free = 0u16;
    for db in VU_SCALE_DB {
        let text = db.to_string();
        let len = text.len() as u16;
        if len > bar_w {
            continue;
        }
        let frac = (db + 48) as f32 / 48.0;
        let at = (frac * (bar_w - 1) as f32).round() as u16;
        let x = at.saturating_sub(len / 2).min(bar_w - len);
        if x < next_free {
            continue;
        }
        next_free = x + len + 1;
        out.push((x, text));
    }
    out
}

/// Spin speed of every disc drawing at full speed, in turns per second
/// (V4: one kitty frame of 60 per tick at 30 fps is half a turn per second).
pub const SPIN_REVS_PER_SEC: f64 = 0.5;

/// Time the spin takes to get from standing to full speed and back.
pub const SPIN_EASE_SECS: f32 = 0.5;

/// Facts the visualizer shows on the Discman LCD.
#[derive(Clone, Copy)]
pub struct NowInfo {
    /// Actually playing: false while paused or stopped.
    pub playing: bool,
    pub paused: bool,
    pub track_no: Option<u8>,
    pub elapsed_secs: u64,
    pub volume: u8,
    /// Cell height / width in pixels, for drawing round discs.
    pub cell_ratio: f64,
}

pub struct VizState {
    pub kind: VizKind,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    bars: Vec<f32>,
    peaks: Vec<f32>,
    vu_level: [f32; 2],
    vu_peak: [f32; 2],
    /// Spin angle in radians, `[0, TAU)`, clockwise on screen.
    angle: f64,
    /// Eased spin speed, `0.0` (standing) ..= `1.0` (full speed).
    spin: f32,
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
            spin: 0.0,
            samples: Vec::with_capacity(4096),
            last: Instant::now(),
            dt: 0.0,
        }
    }

    /// Copy the latest audio out of the player's tap and advance the spin;
    /// called once per frame. `spinning` is true only while the track is
    /// actually playing (not paused, not stopped).
    pub fn update(&mut self, shared: &Shared, spinning: bool) {
        let now = Instant::now();
        self.dt = (now - self.last).as_secs_f32().min(0.1);
        self.last = now;
        self.advance_spin(self.dt, spinning);
        if let Ok(v) = shared.viz.lock() {
            self.samples.clear();
            self.samples.extend(v.iter().copied());
        }
    }

    /// Ease the spin speed towards full (`spinning`) or standing over
    /// [`SPIN_EASE_SECS`], then turn the angle by `dt` at that speed.
    fn advance_spin(&mut self, dt: f32, spinning: bool) {
        let step = if SPIN_EASE_SECS > 0.0 {
            dt / SPIN_EASE_SECS
        } else {
            1.0
        };
        let target = if spinning { 1.0 } else { 0.0 };
        self.spin = if self.spin < target {
            (self.spin + step).min(target)
        } else {
            (self.spin - step).max(target)
        };
        let eased = smoothstep(self.spin) as f64;
        self.angle = (self.angle + dt as f64 * std::f64::consts::TAU * SPIN_REVS_PER_SEC * eased)
            .rem_euclid(std::f64::consts::TAU);
    }

    /// The shared spin angle in radians, `[0, TAU)`, clockwise on screen.
    pub fn angle(&self) -> f64 {
        self.angle
    }

    /// True while the disc turns at all (including the eased stop).
    pub fn is_spinning(&self) -> bool {
        self.spin > 0.0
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
            // Without a cover: the drawn disc, sized to the whole pane.
            VizKind::CoverDisc => draw_disc(
                buf,
                theme,
                area,
                self.angle,
                self.is_spinning(),
                info.cell_ratio,
            ),
            VizKind::Off => {}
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
        let Some((row_l, row_r, row_scale)) = vu_rows(area) else {
            return;
        };
        let rows = [row_l, row_r];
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
        for (x, text) in vu_scale_labels(bar_w) {
            buf.set_string(bar_x + x, row_scale, text, Style::new().fg(theme.dim));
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
        let spinning = self.is_spinning();
        if area.width < 30 || area.height < 11 {
            // Not enough room for the whole device: just the spinning disc.
            draw_disc(buf, theme, area, self.angle, spinning, info.cell_ratio);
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
        // Measured in display cells: the katakana are double width. A narrow
        // body drops them rather than letting the model name run into the badge.
        let dbb = "DBB◉";
        let dbb_x = bx + bw - 2 - dbb.width() as u16;
        let model = ["CD-P50 ／ スピンドル", "CD-P50"]
            .into_iter()
            .find(|m| bx + 8 + (m.width() as u16) < dbb_x)
            .unwrap_or("");
        buf.set_string(bx + 8, by + 1, model, dim);
        buf.set_string(dbb_x, by + 1, dbb, dim);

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
        draw_disc(buf, theme, win, self.angle, spinning, info.cell_ratio);
    }
}

/// `3t² - 2t³` on `[0, 1]`: soft start and soft stop of the spin.
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Half-axes of the disc in cells for a pane of `area`: the disc is a circle
/// in pixels, so its diameter is `min(width, height * cell_ratio)` pixel units
/// (one unit = one cell width) and the vertical half-axis is that many units
/// divided by the ratio again. Returns `(x_radius, y_radius)`.
fn disc_radii(area: Rect, cell_ratio: f64) -> (f64, f64) {
    let ratio = if cell_ratio.is_finite() && cell_ratio > 0.0 {
        cell_ratio
    } else {
        crate::ui::cover::DEFAULT_CELL_RATIO
    };
    let diameter = (area.width as f64).min(area.height as f64 * ratio);
    let xr = diameter / 2.0;
    (xr, xr / ratio)
}

/// Draw a spinning CD into `area`, always round in pixels (`cell_ratio` =
/// cell height / width) and centred, whatever shape `area` has. Iridescent
/// shimmer plus a bright sheen wedge that sweeps around while playing.
pub(crate) fn draw_disc(
    buf: &mut Buffer,
    theme: &Theme,
    area: Rect,
    angle: f64,
    playing: bool,
    cell_ratio: f64,
) {
    if area.width < 6 || area.height < 3 {
        return;
    }
    let (xr, yr) = disc_radii(area, cell_ratio);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Painted extent of the disc in pixel units: (width, height * ratio).
    fn painted_px(area: Rect, ratio: f64) -> (f64, f64) {
        let mut buf = Buffer::empty(area);
        let theme = crate::theme::builtins().remove(0);
        draw_disc(&mut buf, &theme, area, 0.0, false, ratio);
        let (mut x0, mut x1, mut y0, mut y1) = (u16::MAX, 0, u16::MAX, 0);
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                if buf[(x, y)].symbol() != " " {
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                    y0 = y0.min(y);
                    y1 = y1.max(y);
                }
            }
        }
        assert!(x0 <= x1 && y0 <= y1, "nothing painted in {area:?}");
        ((x1 - x0 + 1) as f64, (y1 - y0 + 1) as f64 * ratio)
    }

    #[test]
    fn disc_is_round_in_narrow_tall_and_wide_short_panes() {
        for ratio in [2.0, 2.3] {
            for (w, h) in [(20u16, 40u16), (12, 30), (80, 10), (100, 14), (40, 20)] {
                let area = Rect::new(3, 2, w, h);
                let (pw, ph) = painted_px(area, ratio);
                assert!(
                    (pw - ph).abs() <= ratio + 1.0,
                    "{w}x{h} @ {ratio}: {pw} px wide vs {ph} px high"
                );
                // Never stretched beyond the pane.
                assert!(pw <= w as f64 && ph <= h as f64 * ratio + 0.01);
            }
        }
    }

    #[test]
    fn disc_radii_fit_the_limiting_side() {
        // Narrow and tall: the width limits.
        let (xr, yr) = disc_radii(Rect::new(0, 0, 20, 40), 2.0);
        assert_eq!((xr, yr), (10.0, 5.0));
        // Wide and short: the height limits.
        let (xr, yr) = disc_radii(Rect::new(0, 0, 100, 10), 2.0);
        assert_eq!((xr, yr), (10.0, 5.0));
        // A bad ratio falls back to the default.
        assert_eq!(disc_radii(Rect::new(0, 0, 20, 40), f64::NAN), (10.0, 5.0));
    }

    #[test]
    fn cycle_and_names_include_the_cover_disc() {
        assert_eq!(VizKind::Discman.next(), VizKind::CoverDisc);
        assert_eq!(VizKind::CoverDisc.next(), VizKind::Off);
        assert_eq!(VizKind::Off.next(), VizKind::Spectrum);
        assert_eq!(VizKind::from_name("off"), Some(VizKind::Off));
        assert_eq!(VizKind::Scope.next_allowed(true), VizKind::Off);
        assert_eq!(VizKind::Scope.next_allowed(false), VizKind::Discman);
        assert_eq!(VizKind::Discman.allowed(true), VizKind::Spectrum);
        assert_eq!(VizKind::Vu.allowed(true), VizKind::Vu);
        assert_eq!(VizKind::CoverDisc.name(), "coverdisc");
        assert_eq!(VizKind::from_name("coverdisc"), Some(VizKind::CoverDisc));
        assert_eq!(VizKind::from_name("CoverDisc"), Some(VizKind::CoverDisc));
        // Every kind is reached from Spectrum and comes back.
        let mut k = VizKind::Spectrum;
        let mut seen = Vec::new();
        loop {
            seen.push(k);
            assert_eq!(VizKind::from_name(k.name()), Some(k));
            k = k.next();
            if k == VizKind::Spectrum {
                break;
            }
        }
        assert_eq!(seen.len(), 6);
    }

    #[test]
    fn v_cycle_order_and_skip() {
        use VizKind::*;
        let order = [Spectrum, Vu, Scope, Discman, CoverDisc, Off];
        for (i, k) in order.iter().enumerate() {
            assert_eq!(k.next(), order[(i + 1) % order.len()]);
        }
        // Skipping the discs jumps over both of them, never lands on one.
        let skipped: Vec<VizKind> = {
            let mut k = Spectrum;
            let mut v = Vec::new();
            for _ in 0..4 {
                k = k.next_allowed(true);
                v.push(k);
            }
            v
        };
        assert_eq!(skipped, vec![Vu, Scope, Off, Spectrum]);
        for k in order {
            assert!(!k.next_allowed(true).is_disc());
            assert_eq!(k.next_allowed(false), k.next());
        }
        assert!(Discman.is_disc() && CoverDisc.is_disc());
        assert!(!Off.is_disc() && !Vu.is_disc());
        // allowed(): untouched unless a disc kind is skipped.
        for k in order {
            assert_eq!(k.allowed(false), k);
            if !k.is_disc() {
                assert_eq!(k.allowed(true), k);
            }
        }
        assert_eq!(Discman.allowed(true), Spectrum);
        assert_eq!(CoverDisc.allowed(true), Spectrum);
        assert_eq!(Off.allowed(true), Off);
        assert_eq!(Discman.allowed(false), Discman);
        assert_eq!(VizKind::from_name("none"), Some(Off));
        assert_eq!(VizKind::from_name("OFF"), Some(Off));
    }

    fn test_theme() -> Theme {
        crate::theme::builtins().remove(0)
    }

    fn buf_text(buf: &Buffer, area: Rect) -> Vec<String> {
        (area.y..area.y + area.height)
            .map(|y| {
                (area.x..area.x + area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    fn info() -> NowInfo {
        NowInfo {
            playing: true,
            paused: false,
            track_no: Some(1),
            elapsed_secs: 0,
            volume: 100,
            cell_ratio: 2.0,
        }
    }

    #[test]
    fn off_draws_nothing() {
        let area = Rect::new(0, 0, 40, 12);
        let mut buf = Buffer::empty(area);
        let mut v = VizState::new(VizKind::Off);
        v.samples = vec![(0.5, 0.5); 4096];
        v.render(area, &mut buf, &test_theme(), info());
        assert_eq!(buf, Buffer::empty(area));
    }

    #[test]
    fn vu_height_is_borders_plus_three_rows() {
        assert_eq!(VU_HEIGHT, 5);
        assert_eq!(VU_INNER_ROWS, 3);
        assert_eq!(vu_rows(Rect::new(2, 7, 30, 3)), Some((7, 8, 9)));
        assert_eq!(vu_rows(Rect::new(2, 7, 30, 2)), None);
    }

    #[test]
    fn vu_rows_are_adjacent_and_centred() {
        for h in 3..=30u16 {
            let area = Rect::new(0, 4, 30, h);
            let (l, r, sc) = vu_rows(area).unwrap();
            assert_eq!((r, sc), (l + 1, l + 2));
            assert!(l >= area.y && sc < area.y + area.height);
            // Equal margins, the odd row going below.
            let top = l - area.y;
            let bottom = area.y + area.height - 1 - sc;
            assert!(bottom == top || bottom == top + 1, "h={h}");
        }
    }

    #[test]
    fn vu_scale_labels_fit_the_bar() {
        assert!(vu_scale_labels(3).is_empty());
        for w in 4..=80u16 {
            let labels = vu_scale_labels(w);
            assert!(!labels.is_empty(), "w={w}");
            let mut end = 0;
            for (x, t) in &labels {
                assert!(*x >= end, "overlap at w={w}");
                assert!(x + t.len() as u16 <= w, "outside the bar at w={w}");
                end = x + t.len() as u16;
            }
        }
        // Wide: every mark is there, 0 dB at the right edge.
        let wide = vu_scale_labels(60);
        assert_eq!(wide.len(), VU_SCALE_DB.len());
        assert_eq!(wide.last().map(|(x, t)| x + t.len() as u16), Some(60));
    }

    #[test]
    fn compact_vu_draws_three_rows_centred_in_a_tall_area() {
        let area = Rect::new(3, 2, 40, 13);
        let mut buf = Buffer::empty(area);
        let mut v = VizState::new(VizKind::Vu);
        v.samples = vec![(0.5, 0.25); 4096];
        v.render(area, &mut buf, &test_theme(), info());
        let rows = buf_text(&buf, area);
        let (l, r, sc) = vu_rows(area).unwrap();
        let idx = |y: u16| (y - area.y) as usize;
        assert!(rows[idx(l)].contains('L') && rows[idx(l)].contains('█'));
        assert!(rows[idx(r)].contains('R') && rows[idx(r)].contains('█'));
        assert!(rows[idx(sc)].contains("-48") && rows[idx(sc)].contains('0'));
        // Nothing outside those three rows.
        for (i, line) in rows.iter().enumerate() {
            let y = area.y + i as u16;
            if y != l && y != r && y != sc {
                assert!(line.trim().is_empty(), "row {i}: {line:?}");
            }
        }
    }

    #[test]
    fn compact_vu_fits_the_minimum_strip() {
        // The inner area under a cover box: VU_HEIGHT minus the borders.
        let area = Rect::new(0, 0, 30, VU_HEIGHT - 2);
        let mut buf = Buffer::empty(area);
        let mut v = VizState::new(VizKind::Vu);
        v.render(area, &mut buf, &test_theme(), info());
        let rows = buf_text(&buf, area);
        assert!(rows[0].contains('L'));
        assert!(rows[1].contains('R'));
        assert!(rows[2].contains("-48"));
    }

    #[test]
    fn spin_stands_while_not_playing() {
        let mut v = VizState::new(VizKind::CoverDisc);
        for _ in 0..30 {
            v.advance_spin(0.033, false);
        }
        assert_eq!(v.angle(), 0.0);
        assert!(!v.is_spinning());
    }

    #[test]
    fn spin_eases_in_and_out() {
        let mut v = VizState::new(VizKind::CoverDisc);
        // The first step after start turns less than a full-speed step.
        v.advance_spin(0.05, true);
        let first = v.angle();
        let full = 0.05 * std::f64::consts::TAU * SPIN_REVS_PER_SEC;
        assert!(first > 0.0 && first < full * 0.5, "{first} vs {full}");
        // After the ease time it runs at full speed.
        for _ in 0..20 {
            v.advance_spin(0.05, true);
        }
        let before = v.angle();
        v.advance_spin(0.05, true);
        let step = (v.angle() - before).rem_euclid(std::f64::consts::TAU);
        assert!((step - full).abs() < 1e-6, "{step} vs {full}");
        // Stopping keeps turning a little, then stands within the ease time.
        v.advance_spin(0.05, false);
        assert!(v.is_spinning());
        for _ in 0..10 {
            v.advance_spin(0.05, false);
        }
        assert!(!v.is_spinning());
        let still = v.angle();
        v.advance_spin(0.05, false);
        assert_eq!(v.angle(), still);
    }

    #[test]
    fn angle_wraps_into_one_turn() {
        let mut v = VizState::new(VizKind::Discman);
        for _ in 0..1000 {
            v.advance_spin(0.1, true);
            assert!((0.0..std::f64::consts::TAU).contains(&v.angle()));
        }
    }
}
