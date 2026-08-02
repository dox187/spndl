//! All rendering. The layout: now-playing + visualizer on the left, track list
//! on the right, one status line at the bottom, overlays on top.

pub mod viz;

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, List, ListItem, Paragraph};
use ratatui::Frame;

use crate::app::App;
use crate::cd::DriveState;
use crate::player::State;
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

    if app.disc.is_some() {
        draw_main(f, app, &theme, main);
    } else {
        draw_empty(f, app, &theme, main);
    }
    draw_status(f, app, &theme, status);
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

fn draw_main(f: &mut Frame, app: &mut App, theme: &Theme, area: Rect) {
    let list_w = if area.width >= 72 { 34 } else { area.width / 3 };
    let [left, right] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(list_w)]).areas(area);
    let [np, vz] = Layout::vertical([Constraint::Length(8), Constraint::Min(4)]).areas(left);

    draw_now_playing(f, app, theme, np);
    draw_tracks(f, app, theme, right);

    // Visualizer pane.
    let vb = block(theme, format!(" ♫ {} ", app.viz.kind.name().to_uppercase()));
    let inner = vb.inner(vz);
    f.render_widget(vb, vz);
    let info = app.now_info();
    app.viz.render(inner, f.buffer_mut(), theme, info);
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
        DriveState::NoDisc => ("INSERT AN AUDIO CD".into(), "waiting for a disc…".into()),
        DriveState::NotReady => (format!("{spinner} READING DISC"), "hold on…".into()),
        DriveState::Error(e) => ("DRIVE ERROR".into(), e.clone()),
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
        viz::draw_disc(f.buffer_mut(), theme, art, app.frames as f64 * 0.01, false);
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
            "  ␣ play   n/p track   ←/→ seek   v viz   t theme   ? keys",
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

fn draw_help(f: &mut Frame, theme: &Theme, area: Rect) {
    const ROWS: &[(&str, &str, &str, &str)] = &[
        ("space", "play / pause", "s", "shuffle on/off"),
        ("enter", "play selected track", "r", "repeat off/track/disc"),
        ("x", "stop", "t", "next theme"),
        ("n / p", "next / previous track", "v", "next visualizer"),
        ("↑ / ↓", "select track", "e", "eject / close tray"),
        ("← / →", "seek ±5 s", "1-99↵", "jump to track number"),
        ("< / >", "seek ±30 s", "?", "toggle this help"),
        ("+ / -", "volume up / down", "q", "quit"),
        ("c", "resume saved position", "", ""),
    ];
    let w = 62.min(area.width.saturating_sub(2));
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
            Span::styled(format!("{k1:<7}"), key_style),
            Span::styled(format!("{d1:<23}"), Style::new().fg(theme.fg)),
            Span::styled(format!("{k2:<7}"), key_style),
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
