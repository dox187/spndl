//! Throwaway C1 trial: kitty Unicode placeholders through ratatui 0.29.
//!
//! Run it by hand in Ghostty and in Kitty (not inside tmux):
//!
//!     cargo run --example kitty_placeholder
//!
//! What to look at:
//! - Box A (one placeholder per cell) and box B (whole row in the first cell,
//!   the rest `set_skip`) should both show the same sharp gradient picture.
//! - Box C swaps two uploaded pictures by changing only the cells' foreground
//!   colour (the image ID). `s` starts/stops swapping at about 30 Hz; `y`
//!   wraps every draw in a synchronized update. Watch for flicker or tearing.
//! - `q` quits; the pictures must be gone from the screen afterwards.

use std::io::{self, Write};
use std::time::{Duration, Instant};

use base64::Engine;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Paragraph};

const PLACEHOLDER: char = '\u{10EEEE}';
/// First entries of kitty's rowcolumn-diacritics.txt.
const DIACRITICS: [char; 24] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
];

const ID_A: u32 = 0x5D_0A01;
const ID_B: u32 = 0x5D_0A02;
const COLS: u16 = 20;
const ROWS: u16 = 10;

fn picture(seed: u8) -> Vec<u8> {
    let img = image::RgbImage::from_fn(256, 256, |x, y| {
        let r = x as u8;
        let g = y as u8;
        let stripe = if ((x / 32) + (y / 32)) % 2 == 0 {
            255
        } else {
            60
        };
        let b = if seed == 0 { stripe } else { 255 - stripe };
        image::Rgb([r ^ seed, g, b])
    });
    let mut png = Vec::new();
    img.write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png encode");
    png
}

fn upload(out: &mut impl Write, id: u32, png: &[u8]) -> io::Result<()> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(4096).collect();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            write!(
                out,
                "\x1b_Ga=T,U=1,f=100,q=2,i={id},c={COLS},r={ROWS},m={more};"
            )?;
        } else {
            write!(out, "\x1b_Gm={more};")?;
        }
        out.write_all(chunk)?;
        out.write_all(b"\x1b\\")?;
    }
    out.flush()
}

fn delete(out: &mut impl Write, id: u32) -> io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
    out.flush()
}

fn cell(row: u16, col: u16) -> String {
    [
        PLACEHOLDER,
        DIACRITICS[row as usize],
        DIACRITICS[col as usize],
    ]
    .iter()
    .collect()
}

fn id_color(id: u32) -> Color {
    Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

/// Method A: every cell gets its own placeholder.
fn per_cell(buf: &mut Buffer, at: Rect, id: u32) {
    for r in 0..ROWS {
        for c in 0..COLS {
            buf[(at.x + c, at.y + r)]
                .set_symbol(&cell(r, c))
                .set_fg(id_color(id));
        }
    }
}

/// Method B (ratatui-image's): the whole row in the first cell, the rest skipped.
fn per_row(buf: &mut Buffer, at: Rect, id: u32) {
    for r in 0..ROWS {
        let row: String = (0..COLS).map(|c| cell(r, c)).collect();
        buf[(at.x, at.y + r)].set_symbol(&row).set_fg(id_color(id));
        for c in 1..COLS {
            buf[(at.x + c, at.y + r)].set_skip(true);
        }
    }
}

fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let mut out = io::stdout();
    upload(&mut out, ID_A, &picture(0))?;
    upload(&mut out, ID_B, &picture(0x80))?;

    let mut swapping = false;
    let mut sync = false;
    let mut frame: u64 = 0;
    let started = Instant::now();
    let result = loop {
        if sync {
            crossterm::execute!(out, BeginSynchronizedUpdate)?;
        }
        let drawn = terminal.draw(|f| {
            let text = format!(
                "A: per cell | B: row in first cell | C: swap  [s] swap={swapping} [y] sync={sync} [q] quit  t={:.0}s",
                started.elapsed().as_secs_f32()
            );
            f.render_widget(Paragraph::new(text), Rect::new(0, 0, f.area().width, 1));
            let a = Rect::new(1, 2, COLS + 2, ROWS + 2);
            let b = Rect::new(a.right() + 2, 2, COLS + 2, ROWS + 2);
            let c = Rect::new(b.right() + 2, 2, COLS + 2, ROWS + 2);
            for (rect, title) in [(a, " A "), (b, " B "), (c, " C ")] {
                f.render_widget(Block::bordered().title(title), rect);
            }
            let id_c = if swapping && frame % 2 == 1 { ID_B } else { ID_A };
            let buf = f.buffer_mut();
            let inner = |r: Rect| Rect::new(r.x + 1, r.y + 1, COLS, ROWS);
            if inner(c).right() <= buf.area.right() && inner(c).bottom() <= buf.area.bottom() {
                per_cell(buf, inner(a), ID_A);
                per_row(buf, inner(b), ID_A);
                per_cell(buf, inner(c), id_c);
            } else {
                buf.set_string(1, 1, "window too small", Style::new());
            }
        });
        if sync {
            crossterm::execute!(out, EndSynchronizedUpdate)?;
        }
        if let Err(e) = drawn {
            break Err(e);
        }
        frame += 1;
        if event::poll(Duration::from_millis(33))? {
            if let Event::Key(k) = event::read()? {
                if k.kind == KeyEventKind::Press {
                    match k.code {
                        KeyCode::Char('q') | KeyCode::Esc => break Ok(()),
                        KeyCode::Char('s') => swapping = !swapping,
                        KeyCode::Char('y') => sync = !sync,
                        _ => {}
                    }
                }
            }
        }
    };
    delete(&mut out, ID_A)?;
    delete(&mut out, ID_B)?;
    ratatui::restore();
    result
}
