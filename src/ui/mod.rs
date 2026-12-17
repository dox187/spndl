//! All rendering. The layout: now-playing + visualizer on the left, track list
//! on the right, one status line at the bottom, overlays on top.

pub mod cover;
pub mod kitty;
pub mod kitty_disc;
pub mod lyrics;
pub mod platformer;
pub mod viz;

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, Paragraph};
use ratatui::Frame;

use crate::app::{App, RipPanel};
use crate::cd::DriveState;
use crate::player::State;
use crate::rip;
use crate::theme::Theme;

pub fn fmt_time(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

pub fn draw(f: &mut Frame, app: &mut App) {
    app.frames = app.frames.wrapping_add(1);
    let theme = app.theme().clone();
    let area = f.area();
    f.render_widget(
        Block::new().style(Style::new().bg(theme.bg).fg(theme.fg)),
        area,
    );
    let [main, status] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);

    // Set again below only if the kitty cover (or cover disc) is drawn
    // this frame.
    let prev_square = app.cover_square.take();
    let prev_disc_square = app.disc_square.take();
    if app.disc.is_some() {
        draw_main(f, app, &theme, main, prev_square, prev_disc_square);
    } else {
        draw_empty(f, app, &theme, main);
    }
    draw_status(f, app, &theme, status);
    if let Some(panel) = &app.rip {
        draw_rip(f, &theme, panel, main, app.frames);
    }
    if app.show_help {
        draw_help(f, &theme, area);
    }
}

fn block<'a>(theme: &Theme, title: String) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(theme.border))
        .title(Span::styled(
            title,
            Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
        ))
        .style(Style::new().bg(theme.bg))
}

fn draw_main(
    f: &mut Frame,
    app: &mut App,
    theme: &Theme,
    area: Rect,
    prev_square: Option<Rect>,
    prev_disc_square: Option<Rect>,
) {
    let right_w = crate::app::right_column_width(area.width, app.lyrics_on);
    let [left, right] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(right_w)]).areas(area);
    let [np, vz] = Layout::vertical([Constraint::Length(8), Constraint::Min(4)]).areas(left);

    draw_now_playing(f, app, theme, np);
    if app.lyrics_on {
        let now = std::time::Instant::now();
        let dt = app
            .lyrics_last_draw
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.0);
        app.lyrics_last_draw = Some(now);
        let pos_ms = app.lyrics_pos_ms();
        lyrics::draw(f, &mut app.lyrics_view, theme, right, pos_ms, dt);
    } else {
        draw_tracks(f, app, theme, right);
    }

    // Lower-left pane: cover box and visualizer (plan 3.3). The cover disc
    // already shows the picture, so it hides the cover box and takes the
    // whole pane.
    let cover_disc = app.viz.kind == viz::VizKind::CoverDisc;
    let (cover_area, viz_area) = split_lower(
        vz,
        cover_box_shown(app.cover_on, app.viz.kind),
        app.cell_ratio,
    );
    if let Some(ca) = cover_area {
        draw_cover(f, app, theme, ca, prev_square);
    }
    if let Some(va) = viz_area {
        let vb = block(theme, format!(" ♫ {} ", app.viz.kind.name().to_uppercase()));
        let inner = vb.inner(va);
        f.render_widget(vb, va);
        if cover_disc && app.cover.picture().is_some() {
            draw_cover_disc(f, app, theme, inner, prev_disc_square);
        } else {
            let info = app.now_info();
            app.viz.render(inner, f.buffer_mut(), theme, info);
        }
    }
}

/// The cover disc visualizer with a picture (V1–V4). `inner` is the
/// visualizer's inner area; `prev_disc_square` is where the kitty disc went
/// last frame (its frames are made for that size). Kitty draws the frame for
/// the current angle once one is uploaded; until then, and in the other
/// modes, the braille/ASCII spin is drawn. Without a picture the caller uses
/// `VizState::render`, which draws `viz::draw_disc()`.
fn draw_cover_disc(
    f: &mut Frame,
    app: &mut App,
    theme: &Theme,
    inner: Rect,
    prev_disc_square: Option<Rect>,
) {
    let Some(picture) = app.cover.picture().cloned() else {
        return;
    };
    let mode = app.cover_mode();
    let angle = app.viz.angle();
    let square = cover::disc::disc_rect(inner.intersection(f.area()), app.cell_ratio);
    let kitty_id = match (mode, prev_disc_square) {
        (cover::CoverMode::Kitty, Some(sq)) if sq == square => {
            app.kitty_disc_id(picture.id, sq.width, sq.height, angle)
        }
        _ => None,
    };
    if let Some(id) = kitty_id {
        kitty::draw_placeholder(f.buffer_mut(), square, id);
    } else {
        cover::spin::draw(
            f.buffer_mut(),
            square,
            theme,
            &picture,
            mode,
            angle,
            &mut app.spin_cache,
        );
    }
    if mode == cover::CoverMode::Kitty {
        app.disc_square = Some(square);
    }
}

/// Whether the lower-left pane gets a separate cover box: only with the
/// cover on and a visualizer other than the cover disc, which already shows
/// the picture (plan 3.3, V5).
fn cover_box_shown(cover_on: bool, kind: viz::VizKind) -> bool {
    cover_on && kind != viz::VizKind::CoverDisc
}

/// Least width the visualizer needs to stay beside the cover box.
const MIN_VIZ_WIDTH: u16 = 20;

/// Split the lower-left pane into (cover box, visualizer). With the cover off
/// the visualizer gets all of it. With the cover on, the box is as wide as a
/// square of the pane's inner height (plus borders); the visualizer sits
/// beside it if at least [`MIN_VIZ_WIDTH`] columns remain, otherwise the
/// cover takes the whole pane.
fn split_lower(area: Rect, cover_on: bool, cell_ratio: f64) -> (Option<Rect>, Option<Rect>) {
    if !cover_on {
        return (None, Some(area));
    }
    let ratio = if cell_ratio.is_finite() && cell_ratio > 0.0 {
        cell_ratio
    } else {
        2.0
    };
    let inner_h = area.height.saturating_sub(2);
    let want = (inner_h as f64 * ratio).round().min(u16::MAX as f64) as u16;
    let cover_w = want.saturating_add(2).min(area.width);
    if area.width - cover_w >= MIN_VIZ_WIDTH {
        let [c, v] =
            Layout::horizontal([Constraint::Length(cover_w), Constraint::Min(0)]).areas(area);
        (Some(c), Some(v))
    } else {
        (Some(area), None)
    }
}

/// The cover box. `prev_square` is where the kitty cover went last frame:
/// the upload is made for that size, so it is drawn once that upload is done.
fn draw_cover(f: &mut Frame, app: &mut App, theme: &Theme, area: Rect, prev_square: Option<Rect>) {
    let mode = app.cover_mode();
    let b = block(theme, format!(" ◫ COVER · {} ", mode.label()));
    let inner = b.inner(area);
    f.render_widget(b, area);
    let picture_id = app.cover.picture().map(|p| p.id);
    let kitty_id = match (mode, picture_id, prev_square) {
        (cover::CoverMode::Kitty, Some(pid), Some(sq)) => {
            app.kitty_ready_id(pid, sq.width, sq.height)
        }
        _ => None,
    };
    let square = cover::draw(
        f.buffer_mut(),
        inner,
        theme,
        &app.cover,
        mode,
        &mut app.cover_cache,
        kitty_id,
    );
    if mode == cover::CoverMode::Kitty && picture_id.is_some() {
        app.cover_square = Some(square);
    }
}

fn draw_now_playing(f: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let b = block(theme, " ◉ NOW PLAYING ".into());
    let inner = b.inner(area);
    f.render_widget(b, area);
    if inner.height < 6 || inner.width < 20 {
        return;
    }
    let [l_head, l_title, _, l_prog, l_times, l_flags] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let (artist, album, year) = app.album_line();
    let mut head = vec![
        Span::styled(
            artist,
            Style::new().fg(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ── ", Style::new().fg(theme.dim)),
        Span::styled(album, Style::new().fg(theme.fg)),
    ];
    if let Some(y) = year {
        head.push(Span::styled(format!("  ({y})"), Style::new().fg(theme.dim)));
    }
    f.render_widget(Paragraph::new(Line::from(head)), l_head);

    let title_line = match app.current {
        Some(i) => {
            let no = app.track_number(i);
            let mut spans = vec![
                Span::styled(
                    format!("{no:02} "),
                    Style::new().fg(theme.dim).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    app.track_title(i),
                    Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
                ),
            ];
            if let Some(ta) = app.track_artist(i) {
                spans.push(Span::styled(
                    format!("  · {ta}"),
                    Style::new().fg(theme.dim),
                ));
            }
            Line::from(spans)
        }
        None => Line::from(Span::styled(
            "stopped — pick a track and press enter",
            Style::new().fg(theme.dim),
        )),
    };
    f.render_widget(Paragraph::new(title_line), l_title);

    // Progress bar, hand-drawn so it can wear the gradient.
    let (elapsed, total) = app.track_times();
    let w = l_prog.width as usize;
    let ratio = if total > 0 {
        (elapsed as f64 / total as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let knob = ((w as f64 - 1.0) * ratio).round() as usize;
    let buf = f.buffer_mut();
    for i in 0..w {
        let (sym, style) = if i < knob {
            ("━", Style::new().fg(theme.gradient_at(i as f32 / w as f32)))
        } else if i == knob && app.current.is_some() {
            (
                "◉",
                Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
            )
        } else {
            ("─", Style::new().fg(theme.dim))
        };
        buf.set_string(l_prog.x + i as u16, l_prog.y, sym, style);
    }

    let (disc_elapsed, disc_total) = app.disc_times();
    let times = Line::from(vec![
        Span::styled(
            format!("{} / {}", fmt_time(elapsed), fmt_time(total)),
            Style::new().fg(theme.fg),
        ),
        Span::styled(
            format!("  -{}", fmt_time(total.saturating_sub(elapsed))),
            Style::new().fg(theme.dim),
        ),
        Span::styled(
            format!(
                "   disc {} / {}",
                fmt_time(disc_elapsed),
                fmt_time(disc_total)
            ),
            Style::new().fg(theme.dim),
        ),
    ]);
    f.render_widget(Paragraph::new(times), l_times);

    let state = app.player.shared.state();
    let state_glyph = match state {
        State::Playing => "▶ playing",
        State::Paused => "▮▮ paused",
        State::Stopped => "■ stopped",
    };
    let vol = app.volume();
    let vol_bar: String = (0..10)
        .map(|i| {
            if (i as u16) < (vol as u16 + 5) / 10 {
                '▮'
            } else {
                '▯'
            }
        })
        .collect();
    let mut flags = vec![
        Span::styled(state_glyph, Style::new().fg(theme.accent)),
        Span::styled(
            format!("   vol {vol_bar} {vol:>3}%"),
            Style::new().fg(theme.fg),
        ),
    ];
    flags.push(Span::styled(
        format!("   ⇄ {}", if app.shuffle { "on" } else { "off" }),
        if app.shuffle {
            Style::new().fg(theme.accent)
        } else {
            Style::new().fg(theme.dim)
        },
    ));
    let rep = app.repeat.label();
    flags.push(Span::styled(
        format!("   ⟳ {rep}"),
        if app.repeat == crate::app::Repeat::Off {
            Style::new().fg(theme.dim)
        } else {
            Style::new().fg(theme.accent)
        },
    ));
    f.render_widget(Paragraph::new(Line::from(flags)), l_flags);
}

fn draw_tracks(f: &mut Frame, app: &mut App, theme: &Theme, area: Rect) {
    let Some(disc) = app.disc.clone() else { return };
    let n_audio = disc.audio_indices().len();
    let b = block(
        theme,
        format!(" TRACKS ({} · {}) ", n_audio, fmt_time(disc.total_secs())),
    );
    let inner_w = b.inner(area).width as usize;
    let items: Vec<ListItem> = disc
        .tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let playing = app.current == Some(i);
            let marker = if playing { "▶" } else { " " };
            let title = if t.is_data {
                "(data track)".to_string()
            } else {
                app.track_title(i)
            };
            let dur = fmt_time(t.duration_secs());
            let avail = inner_w.saturating_sub(11).max(4);
            let title: String = if title.chars().count() > avail {
                let mut s: String = title.chars().take(avail.saturating_sub(1)).collect();
                s.push('…');
                s
            } else {
                title
            };
            let pad = avail.saturating_sub(title.chars().count());
            let base = if t.is_data {
                Style::new().fg(theme.dim)
            } else if playing {
                Style::new().fg(theme.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(theme.fg)
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{marker} "), base),
                Span::styled(format!("{:>2} ", t.number), Style::new().fg(theme.dim)),
                Span::styled(title, base),
                Span::styled(
                    format!("{} {dur}", " ".repeat(pad)),
                    Style::new().fg(theme.dim),
                ),
            ]))
        })
        .collect();
    let list = List::new(items).block(b).highlight_style(
        Style::new()
            .bg(theme.dim)
            .fg(theme.bg)
            .add_modifier(Modifier::BOLD),
    );
    app.list_state.select(Some(app.selected));
    f.render_stateful_widget(list, area, &mut app.list_state);
}

fn draw_empty(f: &mut Frame, app: &mut App, theme: &Theme, area: Rect) {
    let b = block(theme, " ░▒▓ SPNDL ▓▒░ ".into());
    let inner = b.inner(area);
    f.render_widget(b, area);

    let spinner = ['◐', '◓', '◑', '◒'][(app.frames / 8 % 4) as usize];
    let (title, hint) = match &app.drive_state {
        DriveState::NoDrive => (
            "NO CD DRIVE FOUND".to_string(),
            format!(
                "looking for {} — connect a drive, or run `spndl --demo`",
                app.device
            ),
        ),
        DriveState::TrayOpen => ("TRAY OPEN".into(), "press  e  to close the tray".into()),
        DriveState::NoDisc => ("INSERT A DISC".into(), "waiting for a disc…".into()),
        DriveState::NotReady => (format!("{spinner} READING DISC"), "hold on…".into()),
        DriveState::Error(e) => ("DRIVE ERROR".into(), e.clone()),
        DriveState::Data(d) => (
            format!("{} · {}", d.kind.label(), d.label),
            format!("{} — press  R  to rip it", rip::fmt_bytes(d.size_bytes)),
        ),
        DriveState::Disc(_) => return,
    };

    if inner.height >= 12 {
        let art_h = (inner.height - 6).min(11);
        let art_w = (art_h * 4).min(inner.width.saturating_sub(2));
        let art = Rect {
            x: inner.x + (inner.width - art_w) / 2,
            y: inner.y + (inner.height - art_h - 4) / 2,
            width: art_w,
            height: art_h,
        };
        viz::draw_disc(
            f.buffer_mut(),
            theme,
            art,
            app.frames as f64 * 0.01,
            false,
            app.cell_ratio,
        );
        let ty = art.y + art.height + 1;
        centered_text(f, theme, ty, inner, &title, true);
        centered_text(f, theme, ty + 2, inner, &hint, false);
    } else {
        let ty = inner.y + inner.height / 2;
        centered_text(f, theme, ty.saturating_sub(1), inner, &title, true);
        centered_text(f, theme, ty + 1, inner, &hint, false);
    }
}

fn centered_text(f: &mut Frame, theme: &Theme, y: u16, bounds: Rect, text: &str, strong: bool) {
    if y >= bounds.y + bounds.height {
        return;
    }
    let style = if strong {
        Style::new().fg(theme.accent).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(theme.dim)
    };
    let line = Rect {
        x: bounds.x,
        y,
        width: bounds.width,
        height: 1,
    };
    f.render_widget(
        Paragraph::new(Span::styled(text.to_string(), style)).alignment(Alignment::Center),
        line,
    );
}

fn draw_status(f: &mut Frame, app: &App, theme: &Theme, area: Rect) {
    let left = Line::from(vec![
        Span::styled(
            " SPNDL ",
            Style::new()
                .fg(theme.bg)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if app.lyrics_on {
                "  ␣ play   n/p track   ↑↓ scroll   [/] sync   l tracks   ? keys"
            } else {
                "  ␣ play   n/p track   l lyrics   a cover   R rip   v viz   t theme   ? keys"
            },
            Style::new().fg(theme.dim),
        ),
    ]);
    f.render_widget(Paragraph::new(left), area);

    let mut right: Vec<Span> = Vec::new();
    if !app.jump.is_empty() {
        right.push(Span::styled(
            format!(" » track {}▏", app.jump),
            Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(msg) = app.status_text() {
        right.push(Span::styled(
            format!(" {msg} "),
            Style::new().fg(theme.bg).bg(theme.border),
        ));
    }
    right.push(Span::styled(
        format!(" {} ▸ {} ", app.theme().name, app.viz.kind.name()),
        Style::new().fg(theme.dim),
    ));
    f.render_widget(
        Paragraph::new(Line::from(right)).alignment(Alignment::Right),
        area,
    );
}

fn draw_rip(f: &mut Frame, theme: &Theme, panel: &RipPanel, area: Rect, tick: u64) {
    let w = 72.min(area.width.saturating_sub(2));
    let dim = Style::new().fg(theme.dim);
    let strong = Style::new().fg(theme.accent).add_modifier(Modifier::BOLD);

    // Shorten $HOME to ~ in destinations.
    let tidy = |p: &str| -> String {
        match dirs::home_dir() {
            Some(h) => p.replacen(&h.display().to_string(), "~", 1),
            None => p.to_string(),
        }
    };
    let trim = |s: String, max: usize| -> String {
        if s.chars().count() > max {
            let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
            t.push('…');
            t
        } else {
            s
        }
    };
    let max = w.saturating_sub(2) as usize;

    let mut lines: Vec<Line> = vec![Line::default()];
    lines.push(Line::from(Span::styled(
        trim(format!("  {}", panel.target.headline()), max),
        Style::new().fg(theme.fg).add_modifier(Modifier::BOLD),
    )));

    let prog = panel.job.as_ref().and_then(|j| j.progress.lock().ok());
    let mut scene_row: Option<u16> = None;
    match prog {
        None => {
            // Method chooser.
            lines.push(Line::default());
            for (i, m) in panel.methods.iter().enumerate() {
                let sel = i == panel.sel;
                let marker = if sel { "▸ " } else { "  " };
                let title_style = match (&m.missing, sel) {
                    (Some(_), _) => dim,
                    (None, true) => strong,
                    (None, false) => Style::new().fg(theme.fg),
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("  {marker}"), strong),
                    Span::styled(m.title.clone(), title_style),
                ]));
                let detail = m
                    .missing
                    .clone()
                    .map(|s| format!("⚠ {s}"))
                    .unwrap_or_else(|| m.detail.clone());
                lines.push(Line::from(Span::styled(
                    trim(format!("      {detail}"), max),
                    if m.missing.is_some() {
                        Style::new().fg(theme.border)
                    } else {
                        dim
                    },
                )));
            }
            lines.push(Line::default());
            lines.push(
                Line::from(Span::styled("↑/↓ choose · enter start · esc close", dim))
                    .alignment(Alignment::Center),
            );
        }
        Some(p) => {
            lines.push(Line::default());
            match &p.outcome {
                None => {
                    // Game rips get a self-playing platformer to watch;
                    // blank lines reserve its rows, drawn after the popup.
                    if panel.target.is_game() {
                        scene_row = Some(lines.len() as u16);
                        lines.extend((0..platformer::HEIGHT).map(|_| Line::default()));
                        lines.push(Line::default());
                    }
                    lines.push(Line::from(Span::styled(
                        trim(format!("  {}", p.phase), max),
                        Style::new().fg(theme.fg),
                    )));
                    // Gradient gauge.
                    let gw = (w as usize).saturating_sub(12).max(10);
                    let ratio = if p.total > 0 {
                        (p.done as f64 / p.total as f64).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let filled = (gw as f64 * ratio).round() as usize;
                    let mut spans = vec![Span::raw("  ")];
                    for i in 0..gw {
                        spans.push(if i < filled {
                            Span::styled(
                                "█",
                                Style::new().fg(theme.gradient_at(i as f32 / gw as f32)),
                            )
                        } else {
                            Span::styled("░", dim)
                        });
                    }
                    spans.push(Span::styled(format!(" {:>3.0}%", ratio * 100.0), strong));
                    lines.push(Line::from(spans));
                    let eta = if p.speed > 1.0 && p.total > p.done {
                        fmt_time(((p.total - p.done) as f64 / p.speed) as u64)
                    } else {
                        "--:--".into()
                    };
                    lines.push(Line::from(Span::styled(
                        format!(
                            "  {} / {}   ·   {}/s   ·   {} elapsed   ·   eta {eta}",
                            rip::fmt_bytes(p.done),
                            rip::fmt_bytes(p.total),
                            rip::fmt_bytes(p.speed as u64),
                            fmt_time(p.started.elapsed().as_secs()),
                        ),
                        dim,
                    )));
                    lines.push(Line::default());
                    lines.push(Line::from(Span::styled(
                        trim(format!("  → {}", tidy(&p.dest)), max),
                        dim,
                    )));
                    lines.push(Line::default());
                    lines.push(
                        Line::from(if panel.confirm_cancel {
                            Span::styled("really cancel? esc again", strong)
                        } else {
                            Span::styled("esc cancel", dim)
                        })
                        .alignment(Alignment::Center),
                    );
                }
                Some(out) => {
                    let (glyph, msg, style) = match out {
                        Ok(m) => ("✓", m.clone(), strong),
                        Err(e) => ("✗", e.clone(), Style::new().fg(theme.border)),
                    };
                    lines.push(Line::from(Span::styled(
                        trim(format!("  {glyph} {}", tidy(&msg)), max),
                        style,
                    )));
                    lines.push(Line::default());
                    lines.push(
                        Line::from(Span::styled("any key to close", dim))
                            .alignment(Alignment::Center),
                    );
                }
            }
        }
    }

    let h = (lines.len() as u16 + 3).min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(lines)
            .block(block(theme, " ⭘ RIP DISC ".into()))
            .style(Style::new().bg(theme.bg)),
        popup,
    );
    if let Some(row) = scene_row {
        let scene = Rect {
            x: popup.x + 2,
            y: popup.y + 1 + row,
            width: popup.width.saturating_sub(4),
            height: platformer::HEIGHT,
        };
        // Skip if the popup got height-clamped and the scene wouldn't fit.
        if scene.y + scene.height < popup.y + popup.height {
            platformer::draw(f.buffer_mut(), theme, scene, tick);
        }
    }
}

fn draw_help(f: &mut Frame, theme: &Theme, area: Rect) {
    const ROWS: &[(&str, &str, &str, &str)] = &[
        ("space", "play / pause", "s", "shuffle on/off"),
        ("enter", "play selected track", "r", "repeat off/track/disc"),
        ("x", "stop", "t", "next theme"),
        (
            "n / p",
            "next / previous track",
            "v",
            "visualizer / cover disc",
        ),
        ("↑ / ↓", "select track / scroll", "e", "eject / close tray"),
        ("← / →", "seek ±5 s", "1-99↵", "jump to track number"),
        ("< / >", "seek ±30 s", "?", "toggle this help"),
        ("+ / -", "volume up / down", "q", "quit"),
        (
            "c",
            "resume saved position",
            "R",
            "rip disc (audio/game/movie)",
        ),
        ("m", "look metadata up again", "D", "demo: cycle disc type"),
        (
            "l",
            "track list / lyrics",
            "[ / ]",
            "lyrics sync -/+ 0.25 s",
        ),
        (
            "PgUp/Dn",
            "scroll lyrics a page",
            "Home/End",
            "lyrics top / bottom",
        ),
        ("a", "cover on / off", "A", "cover / disc renderer"),
    ];
    let w = 72.min(area.width.saturating_sub(2));
    let h = (ROWS.len() as u16 + 4).min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    f.render_widget(Clear, popup);
    let b = block(theme, " KEYS ".into());
    let key_style = Style::new().fg(theme.accent).add_modifier(Modifier::BOLD);
    let mut lines = vec![Line::default()];
    for (k1, d1, k2, d2) in ROWS {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{k1:<8}"), key_style),
            Span::styled(format!("{d1:<23}"), Style::new().fg(theme.fg)),
            Span::styled(format!("{k2:<9}"), key_style),
            Span::styled(d2.to_string(), Style::new().fg(theme.fg)),
        ]));
    }
    lines.push(Line::default());
    lines.push(
        Line::from(Span::styled(
            "press any key to close",
            Style::new().fg(theme.dim),
        ))
        .alignment(Alignment::Center),
    );
    f.render_widget(
        Paragraph::new(lines)
            .block(b)
            .style(Style::new().bg(theme.bg)),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_off_leaves_the_whole_pane_to_the_visualizer() {
        let area = Rect::new(0, 8, 60, 12);
        assert_eq!(split_lower(area, false, 2.0), (None, Some(area)));
    }

    #[test]
    fn cover_and_visualizer_side_by_side_when_wide_enough() {
        // 10 inner rows at ratio 2 -> 20 columns + 2 borders.
        let area = Rect::new(0, 8, 60, 12);
        let (c, v) = split_lower(area, true, 2.0);
        assert_eq!(c, Some(Rect::new(0, 8, 22, 12)));
        assert_eq!(v, Some(Rect::new(22, 8, 38, 12)));
        // Exactly 20 columns left still fits.
        let area = Rect::new(0, 0, 42, 12);
        let (_, v) = split_lower(area, true, 2.0);
        assert_eq!(v.map(|v| v.width), Some(20));
    }

    #[test]
    fn cover_takes_the_pane_when_the_visualizer_would_be_too_narrow() {
        let area = Rect::new(0, 0, 41, 12);
        assert_eq!(split_lower(area, true, 2.0), (Some(area), None));
        // A huge ratio never overflows the pane.
        assert_eq!(split_lower(area, true, 1e9), (Some(area), None));
    }

    #[test]
    fn the_cover_disc_hides_the_cover_box_and_takes_the_whole_pane() {
        use viz::VizKind;
        let area = Rect::new(0, 8, 60, 12);
        assert!(!cover_box_shown(true, VizKind::CoverDisc));
        assert!(!cover_box_shown(false, VizKind::CoverDisc));
        assert_eq!(
            split_lower(area, cover_box_shown(true, VizKind::CoverDisc), 2.0),
            (None, Some(area))
        );
        for kind in [
            VizKind::Spectrum,
            VizKind::Vu,
            VizKind::Scope,
            VizKind::Discman,
        ] {
            assert!(cover_box_shown(true, kind), "{kind:?}");
            assert!(!cover_box_shown(false, kind), "{kind:?}");
        }
    }

    #[test]
    fn the_disc_square_is_round_inside_the_whole_pane() {
        // The visualizer's inner area of a 60 x 12 pane is 58 x 10; at cell
        // ratio 2 the disc is 20 x 10 cells (pixel-square), centred.
        let inner = Rect::new(1, 9, 58, 10);
        let sq = cover::disc::disc_rect(inner, 2.0);
        assert_eq!((sq.width, sq.height), (20, 10));
        assert!(sq.x >= inner.x && sq.right() <= inner.right());
        assert!(sq.y >= inner.y && sq.bottom() <= inner.bottom());
    }

    #[test]
    fn bad_cell_ratio_falls_back_to_two() {
        let area = Rect::new(0, 0, 80, 12);
        assert_eq!(split_lower(area, true, 0.0), split_lower(area, true, 2.0));
        assert_eq!(
            split_lower(area, true, f64::NAN),
            split_lower(area, true, 2.0)
        );
    }
}
