//! Kitty graphics renderer with Unicode placeholders (plan step C6).
//!
//! The picture is uploaded once per box size as a virtual placement
//! (`a=T,U=1`); the ratatui buffer then gets ordinary cells holding
//! `U+10EEEE` + a row diacritic + a column diacritic, with the image ID as
//! 24-bit foreground colour. Popups cover such cells like any text.
//!
//! Protocol facts checked against
//! <https://sw.kovidgoyal.net/kitty/graphics-protocol/> on 2026-12-17:
//! - command: `ESC _ G <keys> ; <base64 payload> ESC \`;
//! - `a=T` transmit and display, `a=q` query, `a=d` delete; `f=100` PNG;
//! - `U=1` creates a virtual placement of `c` columns × `r` rows;
//! - `i`: image ID, 1..=4294967295; with placeholders the foreground colour
//!   carries it (24 bits in true colour; a third diacritic would carry the
//!   high byte, which spndl avoids by keeping IDs ≤ 0xFFFFFF);
//! - chunking: base64 chunks of at most 4096 bytes, all but the last a
//!   multiple of 4, `m=1` on every chunk but the last, `m=0` on the last;
//!   only the first chunk carries the full key set, later ones only `m`
//!   (and optionally `q`);
//! - `q=1` suppresses OK replies, `q=2` suppresses failures too;
//! - `a=d,d=i` deletes placements, `d=I` also frees the image data;
//! - row/column diacritics: `rowcolumn-diacritics.txt`, entry n = number n
//!   (U+0305 = 0, U+030D = 1, U+030E = 2, ...); missing diacritics may be
//!   inferred from the cell to the left, spndl always writes both.
//!
//! C1 decision: a cell holding the three-codepoint symbol passes through
//! ratatui 0.29's `Buffer` unchanged and is counted one cell wide (see the
//! tests), so every cell gets its own placeholder symbol; the
//! `ratatui-image` fallback (whole row in the first cell + `set_skip`) is not
//! needed.

use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use image::RgbImage;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

use crate::cover::Picture;

/// The placeholder character.
pub const PLACEHOLDER: char = '\u{10EEEE}';

/// Row/column diacritics, entry n encodes number n. The complete table of
/// `rowcolumn-diacritics.txt` (297 entries); a box is limited to this many
/// rows and columns.
pub const DIACRITICS: [char; 297] = [
    '\u{0305}',
    '\u{030D}',
    '\u{030E}',
    '\u{0310}',
    '\u{0312}',
    '\u{033D}',
    '\u{033E}',
    '\u{033F}',
    '\u{0346}',
    '\u{034A}',
    '\u{034B}',
    '\u{034C}',
    '\u{0350}',
    '\u{0351}',
    '\u{0352}',
    '\u{0357}',
    '\u{035B}',
    '\u{0363}',
    '\u{0364}',
    '\u{0365}',
    '\u{0366}',
    '\u{0367}',
    '\u{0368}',
    '\u{0369}',
    '\u{036A}',
    '\u{036B}',
    '\u{036C}',
    '\u{036D}',
    '\u{036E}',
    '\u{036F}',
    '\u{0483}',
    '\u{0484}',
    '\u{0485}',
    '\u{0486}',
    '\u{0487}',
    '\u{0592}',
    '\u{0593}',
    '\u{0594}',
    '\u{0595}',
    '\u{0597}',
    '\u{0598}',
    '\u{0599}',
    '\u{059C}',
    '\u{059D}',
    '\u{059E}',
    '\u{059F}',
    '\u{05A0}',
    '\u{05A1}',
    '\u{05A8}',
    '\u{05A9}',
    '\u{05AB}',
    '\u{05AC}',
    '\u{05AF}',
    '\u{05C4}',
    '\u{0610}',
    '\u{0611}',
    '\u{0612}',
    '\u{0613}',
    '\u{0614}',
    '\u{0615}',
    '\u{0616}',
    '\u{0617}',
    '\u{0657}',
    '\u{0658}',
    '\u{0659}',
    '\u{065A}',
    '\u{065B}',
    '\u{065D}',
    '\u{065E}',
    '\u{06D6}',
    '\u{06D7}',
    '\u{06D8}',
    '\u{06D9}',
    '\u{06DA}',
    '\u{06DB}',
    '\u{06DC}',
    '\u{06DF}',
    '\u{06E0}',
    '\u{06E1}',
    '\u{06E2}',
    '\u{06E4}',
    '\u{06E7}',
    '\u{06E8}',
    '\u{06EB}',
    '\u{06EC}',
    '\u{0730}',
    '\u{0732}',
    '\u{0733}',
    '\u{0735}',
    '\u{0736}',
    '\u{073A}',
    '\u{073D}',
    '\u{073F}',
    '\u{0740}',
    '\u{0741}',
    '\u{0743}',
    '\u{0745}',
    '\u{0747}',
    '\u{0749}',
    '\u{074A}',
    '\u{07EB}',
    '\u{07EC}',
    '\u{07ED}',
    '\u{07EE}',
    '\u{07EF}',
    '\u{07F0}',
    '\u{07F1}',
    '\u{07F3}',
    '\u{0816}',
    '\u{0817}',
    '\u{0818}',
    '\u{0819}',
    '\u{081B}',
    '\u{081C}',
    '\u{081D}',
    '\u{081E}',
    '\u{081F}',
    '\u{0820}',
    '\u{0821}',
    '\u{0822}',
    '\u{0823}',
    '\u{0825}',
    '\u{0826}',
    '\u{0827}',
    '\u{0829}',
    '\u{082A}',
    '\u{082B}',
    '\u{082C}',
    '\u{082D}',
    '\u{0951}',
    '\u{0953}',
    '\u{0954}',
    '\u{0F82}',
    '\u{0F83}',
    '\u{0F86}',
    '\u{0F87}',
    '\u{135D}',
    '\u{135E}',
    '\u{135F}',
    '\u{17DD}',
    '\u{193A}',
    '\u{1A17}',
    '\u{1A75}',
    '\u{1A76}',
    '\u{1A77}',
    '\u{1A78}',
    '\u{1A79}',
    '\u{1A7A}',
    '\u{1A7B}',
    '\u{1A7C}',
    '\u{1B6B}',
    '\u{1B6D}',
    '\u{1B6E}',
    '\u{1B6F}',
    '\u{1B70}',
    '\u{1B71}',
    '\u{1B72}',
    '\u{1B73}',
    '\u{1CD0}',
    '\u{1CD1}',
    '\u{1CD2}',
    '\u{1CDA}',
    '\u{1CDB}',
    '\u{1CE0}',
    '\u{1DC0}',
    '\u{1DC1}',
    '\u{1DC3}',
    '\u{1DC4}',
    '\u{1DC5}',
    '\u{1DC6}',
    '\u{1DC7}',
    '\u{1DC8}',
    '\u{1DC9}',
    '\u{1DCB}',
    '\u{1DCC}',
    '\u{1DD1}',
    '\u{1DD2}',
    '\u{1DD3}',
    '\u{1DD4}',
    '\u{1DD5}',
    '\u{1DD6}',
    '\u{1DD7}',
    '\u{1DD8}',
    '\u{1DD9}',
    '\u{1DDA}',
    '\u{1DDB}',
    '\u{1DDC}',
    '\u{1DDD}',
    '\u{1DDE}',
    '\u{1DDF}',
    '\u{1DE0}',
    '\u{1DE1}',
    '\u{1DE2}',
    '\u{1DE3}',
    '\u{1DE4}',
    '\u{1DE5}',
    '\u{1DE6}',
    '\u{1DFE}',
    '\u{20D0}',
    '\u{20D1}',
    '\u{20D4}',
    '\u{20D5}',
    '\u{20D6}',
    '\u{20D7}',
    '\u{20DB}',
    '\u{20DC}',
    '\u{20E1}',
    '\u{20E7}',
    '\u{20E9}',
    '\u{20F0}',
    '\u{2CEF}',
    '\u{2CF0}',
    '\u{2CF1}',
    '\u{2DE0}',
    '\u{2DE1}',
    '\u{2DE2}',
    '\u{2DE3}',
    '\u{2DE4}',
    '\u{2DE5}',
    '\u{2DE6}',
    '\u{2DE7}',
    '\u{2DE8}',
    '\u{2DE9}',
    '\u{2DEA}',
    '\u{2DEB}',
    '\u{2DEC}',
    '\u{2DED}',
    '\u{2DEE}',
    '\u{2DEF}',
    '\u{2DF0}',
    '\u{2DF1}',
    '\u{2DF2}',
    '\u{2DF3}',
    '\u{2DF4}',
    '\u{2DF5}',
    '\u{2DF6}',
    '\u{2DF7}',
    '\u{2DF8}',
    '\u{2DF9}',
    '\u{2DFA}',
    '\u{2DFB}',
    '\u{2DFC}',
    '\u{2DFD}',
    '\u{2DFE}',
    '\u{2DFF}',
    '\u{A66F}',
    '\u{A67C}',
    '\u{A67D}',
    '\u{A6F0}',
    '\u{A6F1}',
    '\u{A8E0}',
    '\u{A8E1}',
    '\u{A8E2}',
    '\u{A8E3}',
    '\u{A8E4}',
    '\u{A8E5}',
    '\u{A8E6}',
    '\u{A8E7}',
    '\u{A8E8}',
    '\u{A8E9}',
    '\u{A8EA}',
    '\u{A8EB}',
    '\u{A8EC}',
    '\u{A8ED}',
    '\u{A8EE}',
    '\u{A8EF}',
    '\u{A8F0}',
    '\u{A8F1}',
    '\u{AAB0}',
    '\u{AAB2}',
    '\u{AAB3}',
    '\u{AAB7}',
    '\u{AAB8}',
    '\u{AABE}',
    '\u{AABF}',
    '\u{AAC1}',
    '\u{FE20}',
    '\u{FE21}',
    '\u{FE22}',
    '\u{FE23}',
    '\u{FE24}',
    '\u{FE25}',
    '\u{FE26}',
    '\u{10A0F}',
    '\u{10A38}',
    '\u{1D185}',
    '\u{1D186}',
    '\u{1D187}',
    '\u{1D188}',
    '\u{1D189}',
    '\u{1D1AA}',
    '\u{1D1AB}',
    '\u{1D1AC}',
    '\u{1D1AD}',
    '\u{1D242}',
    '\u{1D243}',
    '\u{1D244}',
];

/// Largest box side in cells.
pub const MAX_CELLS: u16 = DIACRITICS.len() as u16;

/// Largest image ID spndl uses: 24 bits, so no third diacritic is needed.
pub const MAX_ID: u32 = 0x00FF_FFFF;

/// The cell symbol for (row, col): placeholder + row diacritic + column
/// diacritic. Both must be below [`MAX_CELLS`].
pub fn placeholder_symbol(row: u16, col: u16) -> String {
    let mut s = String::with_capacity(12);
    s.push(PLACEHOLDER);
    s.push(DIACRITICS[row as usize]);
    s.push(DIACRITICS[col as usize]);
    s
}

/// The foreground colour that names image `id` (24-bit, big-endian RGB).
pub fn id_color(id: u32) -> Color {
    Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

/// Fill `area` with the placeholder cells of image `id`, row r / column c
/// of the area addressing row r / column c of the virtual placement.
pub fn draw_placeholder(buf: &mut Buffer, area: Rect, id: u32) {
    let area = area.intersection(buf.area);
    let fg = id_color(id);
    for row in 0..area.height.min(MAX_CELLS) {
        for col in 0..area.width.min(MAX_CELLS) {
            buf[(area.x + col, area.y + row)]
                .set_symbol(&placeholder_symbol(row, col))
                .set_fg(fg);
        }
    }
}

// ---------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------

/// What the terminal can do, as far as spndl can tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Detection {
    /// The terminal speaks the kitty graphics protocol.
    pub graphics: bool,
    /// The terminal is on the allow-list of Unicode placeholder support
    /// (kitty, Ghostty); this cannot be queried on its own.
    pub placeholders: bool,
    /// Running under tmux, which drops graphics without passthrough.
    pub tmux: bool,
}

impl Detection {
    /// Whether `cover_renderer = "auto"` should pick kitty.
    pub fn auto_kitty(&self) -> bool {
        self.graphics && self.placeholders && !self.tmux
    }
}

/// How long [`detect`] waits for the terminal's answer.
pub const DETECT_TIMEOUT: Duration = Duration::from_millis(200);

/// Image ID used by the detection query (never uploaded for real).
const QUERY_ID: u32 = 31;

/// Detection from environment variables only. `get` looks a variable up
/// (`std::env::var(..).ok()` in the app, a map in tests).
pub fn detect_env(get: &dyn Fn(&str) -> Option<String>) -> Detection {
    let set = |k: &str| get(k).is_some_and(|v| !v.is_empty());
    let term = get("TERM").unwrap_or_default();
    let term_program = get("TERM_PROGRAM").unwrap_or_default();
    let allow = matches!(term.as_str(), "xterm-kitty" | "xterm-ghostty")
        || set("KITTY_WINDOW_ID")
        || term_program.eq_ignore_ascii_case("ghostty");
    Detection {
        graphics: allow,
        placeholders: allow,
        tmux: set("TMUX"),
    }
}

/// The detection query: a 1×1 RGB test picture with `a=q` (the terminal
/// answers `OK` or an error without storing it), followed by primary device
/// attributes (`CSI c`), which every terminal answers. When the DA1 answer
/// arrives first, the terminal does not speak the protocol.
pub fn query_command() -> Vec<u8> {
    format!("\x1b_Gi={QUERY_ID},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c").into_bytes()
}

/// What the bytes read so far say about the query.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct QueryReply {
    /// The graphics query was answered with `OK`.
    pub graphics_ok: bool,
    /// The DA1 answer (`ESC [ ? ... c`) arrived, so nothing more will come.
    pub done: bool,
}

/// Parse the terminal's answer to [`query_command`].
pub fn parse_reply(bytes: &[u8]) -> QueryReply {
    let ok_marker = format!("\x1b_Gi={QUERY_ID};OK");
    let graphics_ok = find(bytes, ok_marker.as_bytes()).is_some();
    let mut done = false;
    let mut i = 0;
    while let Some(off) = find(&bytes[i..], b"\x1b[?") {
        let start = i + off + 3;
        let tail = &bytes[start..];
        let end = tail
            .iter()
            .position(|&b| !(b.is_ascii_digit() || b == b';'));
        if let Some(e) = end {
            if tail[e] == b'c' {
                done = true;
                break;
            }
        }
        i = start;
    }
    QueryReply { graphics_ok, done }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Whether [`detect`] should send [`query_command`] at all. Only an
/// allow-listed terminal (kitty, Ghostty) outside tmux can end up with
/// `auto_kitty()`, and those answer promptly; any other terminal is left
/// alone, so a slow answer arriving after [`DETECT_TIMEOUT`] can never reach
/// crossterm's reader as stray key presses.
pub fn should_query(env: &Detection) -> bool {
    env.placeholders && !env.tmux
}

/// Full detection: the environment first, then (only when
/// [`should_query`] allows it and stdin/stdout are terminals) the
/// [`query_command`] round trip, read raw from stdin with `poll` and at most
/// [`DETECT_TIMEOUT`] in total. The answer can only veto kitty: a terminal
/// that claims to be kitty or Ghostty but answers DA1 without `OK` does not
/// get kitty graphics.
///
/// Call it after `ratatui::init()` (raw mode, so the answer is not echoed
/// and arrives unbuffered) and before the event loop starts, or crossterm's
/// reader would see the answer as key presses.
pub fn detect() -> Detection {
    let env = detect_env(&|k| std::env::var(k).ok());
    if !should_query(&env) {
        return env;
    }
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return env;
    }
    match query_terminal(DETECT_TIMEOUT) {
        // The terminal answered DA1: its graphics answer is the truth.
        Some(reply) if reply.done => Detection {
            graphics: reply.graphics_ok,
            ..env
        },
        // Silence or a partial answer: trust the environment.
        Some(reply) => Detection {
            graphics: env.graphics || reply.graphics_ok,
            ..env
        },
        None => env,
    }
}

/// Write the query and collect the answer until DA1 arrives or the
/// deadline passes. `None` if the query could not be written.
fn query_terminal(timeout: Duration) -> Option<QueryReply> {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use std::os::fd::AsFd;

    {
        let mut out = std::io::stdout().lock();
        out.write_all(&query_command()).ok()?;
        out.flush().ok()?;
    }
    let stdin = std::io::stdin();
    let fd = stdin.as_fd();
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(128);
    let mut chunk = [0u8; 256];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let ms = u16::try_from(left.as_millis().max(1)).unwrap_or(u16::MAX);
        let mut fds = [PollFd::new(fd, PollFlags::POLLIN)];
        match poll(&mut fds, PollTimeout::from(ms)) {
            Ok(0) => break,
            Ok(_) => {}
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => break,
        }
        let ready = fds[0]
            .revents()
            .is_some_and(|r| r.contains(PollFlags::POLLIN));
        if !ready {
            break;
        }
        use std::os::fd::AsRawFd;
        match nix::unistd::read(fd.as_raw_fd(), &mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => break,
        }
        if parse_reply(&buf).done {
            break;
        }
    }
    Some(parse_reply(&buf))
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

/// Largest base64 payload of one escape sequence (a multiple of 4).
pub const CHUNK: usize = 4096;

/// Delay before re-uploading after the box size changed.
pub const RESIZE_DEBOUNCE: Duration = Duration::from_millis(150);

/// Encode `img` as PNG (`f=100`).
pub fn encode_png(img: &RgbImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    // Writing into memory only fails on an impossible image (zero size).
    if img.write_to(&mut out, image::ImageFormat::Png).is_err() {
        return Vec::new();
    }
    out.into_inner()
}

/// The centre square of `img`, the part every renderer shows.
pub fn square_crop(img: &RgbImage) -> RgbImage {
    let (w, h) = img.dimensions();
    let s = w.min(h);
    image::imageops::crop_imm(img, (w - s) / 2, (h - s) / 2, s, s).to_image()
}

/// The escape sequences that upload `png` as image `id` with a virtual
/// placement of `cols` × `rows` cells. Each element is one complete
/// sequence; base64 payloads are at most [`CHUNK`] bytes.
pub fn upload_chunks(png: &[u8], id: u32, cols: u16, rows: u16) -> Vec<Vec<u8>> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let bytes = b64.as_bytes();
    let parts: Vec<&[u8]> = if bytes.is_empty() {
        vec![&[][..]]
    } else {
        bytes.chunks(CHUNK).collect()
    };
    let n = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let m = u8::from(i + 1 < n);
            let keys = if i == 0 {
                format!("a=T,U=1,f=100,q=2,i={id},c={cols},r={rows},m={m}")
            } else {
                format!("m={m},q=2")
            };
            let mut seq = Vec::with_capacity(part.len() + keys.len() + 8);
            seq.extend_from_slice(b"\x1b_G");
            seq.extend_from_slice(keys.as_bytes());
            seq.push(b';');
            seq.extend_from_slice(part);
            seq.extend_from_slice(b"\x1b\\");
            seq
        })
        .collect()
}

/// Delete image `id` and free its data.
pub fn delete_command(id: u32) -> Vec<u8> {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\").into_bytes()
}

// ---------------------------------------------------------------------------
// Live image registry (for the panic hook)
// ---------------------------------------------------------------------------

static LIVE: Mutex<Vec<u32>> = Mutex::new(Vec::new());

fn registry() -> std::sync::MutexGuard<'static, Vec<u32>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn register(id: u32) {
    let mut live = registry();
    if !live.contains(&id) {
        live.push(id);
    }
}

pub(crate) fn unregister(id: u32) {
    registry().retain(|&x| x != id);
}

/// Delete every image this process uploaded and still holds, writing
/// straight to stdout. For the panic hook; never blocks on the registry.
pub fn emergency_cleanup() {
    let ids: Vec<u32> = match LIVE.try_lock() {
        Ok(mut g) => std::mem::take(&mut *g),
        Err(std::sync::TryLockError::Poisoned(e)) => std::mem::take(&mut *e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if ids.is_empty() {
        return;
    }
    let mut out = std::io::stdout().lock();
    for id in ids {
        let _ = out.write_all(&delete_command(id));
    }
    let _ = out.flush();
}

// ---------------------------------------------------------------------------
// Upload state
// ---------------------------------------------------------------------------

/// An upload that is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Live {
    picture: u64,
    cols: u16,
    rows: u16,
    id: u32,
}

/// The upload the app asked for.
#[derive(Clone, Debug)]
struct Want {
    picture: Picture,
    cols: u16,
    rows: u16,
    since: Instant,
}

/// Uploads, re-uploads on resize and deletes kitty images. Holds at most one
/// live image; drawing uses [`Kitty::ready_id`] and [`draw_placeholder`].
pub struct Kitty {
    want: Option<Want>,
    live: Option<Live>,
    /// IDs to delete at the next [`Kitty::write_pending`].
    stale: Vec<u32>,
    /// PNG of the last encoded picture, reused when only the size changes.
    png: Option<(u64, Vec<u8>)>,
    base: u32,
    counter: u32,
}

impl Default for Kitty {
    fn default() -> Self {
        Self::new()
    }
}

impl Kitty {
    pub fn new() -> Self {
        Self::with_base(std::process::id())
    }

    /// IDs start from a value derived from `seed` (the pid), so two spndl
    /// instances in one terminal are unlikely to clash.
    fn with_base(seed: u32) -> Self {
        let base = seed.wrapping_mul(2_654_435_761) & MAX_ID;
        Kitty {
            want: None,
            live: None,
            stale: Vec::new(),
            png: None,
            base,
            counter: 0,
        }
    }

    fn next_id(&mut self) -> u32 {
        loop {
            let id = self.base.wrapping_add(self.counter) & MAX_ID;
            self.counter = self.counter.wrapping_add(1);
            if id != 0 && self.live.is_none_or(|l| l.id != id) && !self.stale.contains(&id) {
                return id;
            }
        }
    }

    /// Ask for `picture` shown in a box of `cols` × `rows` cells. The upload
    /// happens in [`Kitty::write_pending`]: at once for a new picture, and
    /// [`RESIZE_DEBOUNCE`] after the last size change for the same picture.
    pub fn want(&mut self, picture: &Picture, cols: u16, rows: u16, now: Instant) {
        let (cols, rows) = clamp(cols, rows);
        if cols == 0 || rows == 0 {
            return;
        }
        if let Some(w) = &self.want {
            if w.picture.id == picture.id && w.cols == cols && w.rows == rows {
                return;
            }
        }
        if self
            .live
            .is_some_and(|l| l.picture == picture.id && l.cols == cols && l.rows == rows)
        {
            self.want = None;
            return;
        }
        self.want = Some(Want {
            picture: picture.clone(),
            cols,
            rows,
            since: now,
        });
    }

    /// The image ID to draw for `picture_id` in a `cols` × `rows` box, if an
    /// upload of exactly that size is done.
    pub fn ready_id(&self, picture_id: u64, cols: u16, rows: u16) -> Option<u32> {
        let (cols, rows) = clamp(cols, rows);
        self.live
            .filter(|l| l.picture == picture_id && l.cols == cols && l.rows == rows)
            .map(|l| l.id)
    }

    /// Whether [`Kitty::write_pending`] has something to do at `now`.
    pub fn has_pending(&self, now: Instant) -> bool {
        !self.stale.is_empty() || self.due(now)
    }

    fn due(&self, now: Instant) -> bool {
        let Some(w) = &self.want else { return false };
        let same_picture = self.live.is_some_and(|l| l.picture == w.picture.id);
        !same_picture || now.saturating_duration_since(w.since) >= RESIZE_DEBOUNCE
    }

    /// Write due uploads and deletes to `out`. Call it only between two
    /// `terminal.draw()` calls.
    pub fn write_pending(&mut self, out: &mut impl Write, now: Instant) -> std::io::Result<()> {
        if self.due(now) {
            if let Some(w) = self.want.take() {
                let png = match &self.png {
                    Some((pid, png)) if *pid == w.picture.id => png.clone(),
                    _ => {
                        let png = encode_png(&square_crop(&w.picture.image));
                        self.png = Some((w.picture.id, png.clone()));
                        png
                    }
                };
                if let Some(old) = self.live.take() {
                    self.stale.push(old.id);
                }
                if !png.is_empty() {
                    let id = self.next_id();
                    register(id);
                    self.live = Some(Live {
                        picture: w.picture.id,
                        cols: w.cols,
                        rows: w.rows,
                        id,
                    });
                    for seq in upload_chunks(&png, id, w.cols, w.rows) {
                        out.write_all(&seq)?;
                    }
                }
            }
        }
        while let Some(id) = self.stale.pop() {
            unregister(id);
            out.write_all(&delete_command(id))?;
        }
        out.flush()
    }

    /// Delete every image of this renderer and forget any pending upload
    /// (cover change, disc removal, renderer change, exit).
    pub fn clear(&mut self, out: &mut impl Write) -> std::io::Result<()> {
        self.want = None;
        if let Some(l) = self.live.take() {
            self.stale.push(l.id);
        }
        while let Some(id) = self.stale.pop() {
            unregister(id);
            out.write_all(&delete_command(id))?;
        }
        out.flush()
    }
}

fn clamp(cols: u16, rows: u16) -> (u16, u16) {
    (cols.min(MAX_CELLS), rows.min(MAX_CELLS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diacritics_table_starts_as_in_the_spec() {
        assert_eq!(&DIACRITICS[..3], &['\u{0305}', '\u{030D}', '\u{030E}']);
        assert_eq!(DIACRITICS[296], '\u{1D244}');
    }

    /// C1: the three-codepoint symbol survives a ratatui cell and is one
    /// cell wide, so the per-cell method works.
    #[test]
    fn placeholder_survives_a_ratatui_cell_and_is_one_wide() {
        let sym = placeholder_symbol(2, 5);
        assert_eq!(sym.chars().count(), 3);

        let area = Rect::new(0, 0, 4, 2);
        let mut buf = Buffer::empty(area);
        draw_placeholder(&mut buf, area, 0x12_3456);
        assert_eq!(buf[(1, 1)].symbol(), placeholder_symbol(1, 1));
        assert_eq!(buf[(1, 1)].fg, Color::Rgb(0x12, 0x34, 0x56));

        // The diff against an empty screen must emit every cell: a symbol
        // counted wider than one would make ratatui skip its neighbour.
        let prev = Buffer::empty(area);
        let diff = prev.diff(&buf);
        assert_eq!(diff.len(), 8);
        for (x, y, cell) in diff {
            assert_eq!(cell.symbol(), placeholder_symbol(y, x));
        }

        // Writing through the string API keeps it as one grapheme in one cell.
        let mut buf2 = Buffer::empty(area);
        buf2.set_string(
            0,
            0,
            placeholder_symbol(0, 0) + &placeholder_symbol(0, 1),
            ratatui::style::Style::new(),
        );
        assert_eq!(buf2[(0, 0)].symbol(), placeholder_symbol(0, 0));
        assert_eq!(buf2[(1, 0)].symbol(), placeholder_symbol(0, 1));
    }

    #[test]
    fn id_maps_to_rgb() {
        assert_eq!(id_color(0xAB_CDEF), Color::Rgb(0xAB, 0xCD, 0xEF));
    }
    #[test]
    fn placeholder_cell_for_row_and_column() {
        assert_eq!(placeholder_symbol(0, 0), "\u{10EEEE}\u{0305}\u{0305}");
        assert_eq!(placeholder_symbol(1, 2), "\u{10EEEE}\u{030D}\u{030E}");
        assert_eq!(placeholder_symbol(296, 3), "\u{10EEEE}\u{1D244}\u{0310}");

        // An offset area: cell (x, y) gets row y - area.y, column x - area.x.
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 6));
        let area = Rect::new(3, 2, 4, 3);
        draw_placeholder(&mut buf, area, 7);
        assert_eq!(buf[(5, 4)].symbol(), placeholder_symbol(2, 2));
        assert_eq!(buf[(3, 2)].symbol(), placeholder_symbol(0, 0));
        assert_eq!(buf[(3, 2)].fg, Color::Rgb(0, 0, 7));
        assert_eq!(buf[(2, 2)].symbol(), " ");
        assert_eq!(buf[(7, 2)].symbol(), " ");
    }

    #[test]
    fn id_colour_round_trips_every_byte() {
        for id in [1u32, 0xFF, 0x100, 0x01_0000, MAX_ID] {
            let Color::Rgb(r, g, b) = id_color(id) else {
                panic!("not rgb")
            };
            assert_eq!(
                (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
                id
            );
        }
    }

    fn parse_seq(seq: &[u8]) -> (String, Vec<u8>) {
        assert!(seq.starts_with(b"\x1b_G"), "prefix");
        assert!(seq.ends_with(b"\x1b\\"), "suffix");
        let body = &seq[3..seq.len() - 2];
        let semi = body.iter().position(|&b| b == b';').expect("semicolon");
        (
            String::from_utf8(body[..semi].to_vec()).unwrap(),
            body[semi + 1..].to_vec(),
        )
    }

    #[test]
    fn chunking_limits_and_m_flags() {
        // 10_000 bytes -> 13_336 base64 bytes -> 4 chunks.
        let png: Vec<u8> = (0..10_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let seqs = upload_chunks(&png, 0x12_3456, 40, 20);
        assert_eq!(seqs.len(), 4);
        let mut payload = Vec::new();
        for (i, seq) in seqs.iter().enumerate() {
            let (keys, data) = parse_seq(seq);
            assert!(data.len() <= CHUNK);
            let last = i + 1 == seqs.len();
            if !last {
                assert_eq!(data.len() % 4, 0);
            }
            let m = if last { "m=0" } else { "m=1" };
            if i == 0 {
                assert_eq!(
                    keys,
                    format!("a=T,U=1,f=100,q=2,i={},c=40,r=20,{m}", 0x12_3456)
                );
            } else {
                assert_eq!(keys, format!("{m},q=2"));
            }
            payload.extend_from_slice(&data);
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&payload)
            .unwrap();
        assert_eq!(decoded, png);
    }

    #[test]
    fn small_upload_is_one_chunk_with_m0() {
        let seqs = upload_chunks(&[1, 2, 3], 5, 3, 2);
        assert_eq!(seqs.len(), 1);
        let (keys, data) = parse_seq(&seqs[0]);
        assert_eq!(keys, "a=T,U=1,f=100,q=2,i=5,c=3,r=2,m=0");
        assert_eq!(data, b"AQID");

        // Exactly one full chunk: 3072 bytes -> 4096 base64 bytes.
        let seqs = upload_chunks(&[0u8; 3072], 5, 3, 2);
        assert_eq!(seqs.len(), 1);
        assert_eq!(parse_seq(&seqs[0]).1.len(), CHUNK);
    }

    #[test]
    fn delete_frees_the_data() {
        assert_eq!(delete_command(42), b"\x1b_Ga=d,d=I,i=42,q=2\x1b\\");
    }

    #[test]
    fn png_encoding_and_square_crop() {
        let img = RgbImage::from_fn(6, 4, |x, _| image::Rgb([x as u8 * 40, 0, 0]));
        let sq = square_crop(&img);
        assert_eq!(sq.dimensions(), (4, 4));
        assert_eq!(sq.get_pixel(0, 0), img.get_pixel(1, 0));
        let png = encode_png(&sq);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let back = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(back, sq);
    }

    fn env(pairs: &[(&str, &str)]) -> Detection {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        detect_env(&|k| map.get(k).cloned())
    }

    #[test]
    fn env_detection_allow_list_and_tmux() {
        assert!(env(&[("TERM", "xterm-kitty")]).auto_kitty());
        assert!(env(&[("TERM", "xterm-ghostty")]).auto_kitty());
        assert!(env(&[("TERM", "xterm-256color"), ("KITTY_WINDOW_ID", "3")]).auto_kitty());
        assert!(env(&[("TERM", "xterm-256color"), ("TERM_PROGRAM", "ghostty")]).auto_kitty());
        let wez = env(&[("TERM", "xterm-256color"), ("TERM_PROGRAM", "WezTerm")]);
        assert_eq!(wez, Detection::default());
        assert!(!wez.auto_kitty());
        let tmux = env(&[
            ("TERM", "tmux-256color"),
            ("TMUX", "/tmp/tmux-1000/default,1,0"),
            ("KITTY_WINDOW_ID", "1"),
        ]);
        assert!(tmux.tmux && tmux.placeholders);
        assert!(!tmux.auto_kitty());
        assert!(!env(&[("TERM", "xterm-kitty"), ("KITTY_WINDOW_ID", "")]).tmux);
    }

    #[test]
    fn only_allow_listed_terminals_outside_tmux_are_queried() {
        assert!(should_query(&env(&[("TERM", "xterm-kitty")])));
        assert!(should_query(&env(&[("TERM_PROGRAM", "ghostty")])));
        assert!(!should_query(&env(&[("TERM", "xterm-256color")])));
        assert!(!should_query(&env(&[("TERM", "foot")])));
        assert!(!should_query(&env(&[
            ("TERM", "tmux-256color"),
            ("TMUX", "/tmp/tmux-1000/default,1,0"),
            ("KITTY_WINDOW_ID", "1"),
        ])));
    }

    #[test]
    fn query_reply_parsing() {
        assert_eq!(parse_reply(b""), QueryReply::default());
        let ok = parse_reply(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c");
        assert_eq!(
            ok,
            QueryReply {
                graphics_ok: true,
                done: true
            }
        );
        let no = parse_reply(b"\x1b[?1;2c");
        assert_eq!(
            no,
            QueryReply {
                graphics_ok: false,
                done: true
            }
        );
        let err = parse_reply(b"\x1b_Gi=31;ENOTSUPPORTED:x\x1b\\\x1b[?6");
        assert_eq!(
            err,
            QueryReply {
                graphics_ok: false,
                done: false
            }
        );
        assert!(query_command().starts_with(b"\x1b_Gi=31,"));
        assert!(query_command().ends_with(b"\x1b[c"));
    }

    fn picture(seed: u8) -> Picture {
        Picture::new(RgbImage::from_pixel(8, 6, image::Rgb([seed, 1, 2])), None)
    }

    fn uploads(bytes: &[u8]) -> Vec<String> {
        let s = String::from_utf8_lossy(bytes);
        s.split("\x1b_G")
            .filter(|p| p.starts_with("a=T"))
            .map(|p| p.split(';').next().unwrap().to_string())
            .collect()
    }

    #[test]
    fn upload_then_ready_then_resize_debounced() {
        let mut k = Kitty::with_base(1234);
        let pic = picture(9);
        let t0 = Instant::now();
        assert_eq!(k.ready_id(pic.id, 10, 5), None);

        k.want(&pic, 10, 5, t0);
        assert!(k.has_pending(t0));
        let mut out = Vec::new();
        k.write_pending(&mut out, t0).unwrap();
        let cmds = uploads(&out);
        assert_eq!(cmds.len(), 1);
        let id = k.ready_id(pic.id, 10, 5).expect("ready");
        assert!((1..=MAX_ID).contains(&id));
        assert_eq!(cmds[0], format!("a=T,U=1,f=100,q=2,i={id},c=10,r=5,m=0"));
        assert!(registry().contains(&id));

        // Same request again: nothing to do.
        k.want(&pic, 10, 5, t0);
        assert!(!k.has_pending(t0));

        // Resize: waits 150 ms after the last change.
        let t1 = t0 + Duration::from_millis(10);
        k.want(&pic, 12, 6, t1);
        let mut out = Vec::new();
        k.write_pending(&mut out, t1 + Duration::from_millis(100))
            .unwrap();
        assert!(out.is_empty());
        let t2 = t1 + Duration::from_millis(100);
        k.want(&pic, 14, 7, t2);
        k.write_pending(&mut out, t2 + Duration::from_millis(149))
            .unwrap();
        assert!(out.is_empty());
        assert_eq!(k.ready_id(pic.id, 14, 7), None);
        k.write_pending(&mut out, t2 + RESIZE_DEBOUNCE).unwrap();
        let new_id = k.ready_id(pic.id, 14, 7).expect("re-uploaded");
        assert_ne!(new_id, id);
        assert_eq!(k.ready_id(pic.id, 10, 5), None);
        let s = String::from_utf8_lossy(&out).into_owned();
        assert!(s.contains("c=14,r=7"));
        assert!(s.contains(&String::from_utf8(delete_command(id)).unwrap()));
        assert!(!registry().contains(&id));

        // Clear deletes the live image.
        let mut out = Vec::new();
        k.clear(&mut out).unwrap();
        assert_eq!(out, delete_command(new_id));
        assert_eq!(k.ready_id(pic.id, 14, 7), None);
        assert!(!registry().contains(&new_id));
    }

    #[test]
    fn new_picture_uploads_at_once_and_replaces_the_old() {
        let mut k = Kitty::with_base(99);
        let (a, b) = (picture(1), picture(2));
        let t0 = Instant::now();
        let mut out = Vec::new();
        k.want(&a, 8, 4, t0);
        k.write_pending(&mut out, t0).unwrap();
        let id_a = k.ready_id(a.id, 8, 4).unwrap();

        out.clear();
        k.want(&b, 8, 4, t0);
        k.write_pending(&mut out, t0).unwrap();
        let id_b = k.ready_id(b.id, 8, 4).expect("immediate");
        assert_ne!(id_a, id_b);
        assert_eq!(k.ready_id(a.id, 8, 4), None);
        assert_eq!(uploads(&out).len(), 1);
        assert!(out.ends_with(&delete_command(id_a)));
        k.clear(&mut Vec::new()).unwrap();
    }

    #[test]
    fn sizes_are_clamped_and_zero_is_ignored() {
        let mut k = Kitty::with_base(7);
        let pic = picture(3);
        let t0 = Instant::now();
        k.want(&pic, 0, 5, t0);
        assert!(!k.has_pending(t0));
        k.want(&pic, 1000, 400, t0);
        let mut out = Vec::new();
        k.write_pending(&mut out, t0).unwrap();
        assert!(k.ready_id(pic.id, 1000, 400).is_some());
        assert!(k.ready_id(pic.id, MAX_CELLS, MAX_CELLS).is_some());
        k.clear(&mut Vec::new()).unwrap();
    }

    #[test]
    fn ids_stay_in_range_and_skip_zero() {
        let mut k = Kitty::with_base(0);
        k.base = MAX_ID;
        let a = k.next_id();
        let b = k.next_id();
        assert_eq!(a, MAX_ID);
        assert_eq!(b, 1);
    }
}
