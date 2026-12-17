#!/usr/bin/env python3
"""Drive spndl --demo in tmux, capture ANSI frames, render a demo GIF.

Self-contained replacement for the asciinema/agg pipeline: parses the SGR
codes tmux hands back (truecolor + 256 + basic + bold) and rasterizes each
cell with Pillow using a Nerd Font.
"""
import glob
import os
import re
import shlex
import shutil
import subprocess
import sys
import time
import unicodedata

from PIL import Image, ImageDraw, ImageFont

SP = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(SP)  # repo (worktree) root: the parent of scripts/
APP = os.path.join(REPO, "target", "release", "spndl")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(REPO, "assets", "demo.gif")
COLS, ROWS = 100, 30
SES = "spndlgif"
# Own tmux server (never the user's): own socket, no user tmux.conf.
TMUX = ["tmux", "-L", "pol-gif", "-f", "/dev/null"]
SIZE = 15

# The app runs in an XDG sandbox under target/ (git-ignored), never against the
# real ~/.config, ~/.cache or ~/.local.
SMOKE = os.path.join(REPO, "target", "smoke", "gif")
XDG = {
    "XDG_CONFIG_HOME": os.path.join(SMOKE, "config"),
    "XDG_CACHE_HOME": os.path.join(SMOKE, "cache"),
    "XDG_STATE_HOME": os.path.join(SMOKE, "state"),
    "XDG_DATA_HOME": os.path.join(SMOKE, "data"),
    # HOME too: the default rip_dir "~/Discs" must not resolve to the real home
    # (the simulated rip creates directories there). The rip panel still shows "~/Discs".
    "HOME": os.path.join(SMOKE, "home"),
}
# Starts on the half-block cover renderer; the timeline cycles to quarter block.
SANDBOX_CONFIG = """\
volume = 0
mpris = false
theme = "nord"
visualizer = "spectrum"
lyrics = "off"
cover = "static"
cover_renderer = "halfblock"
"""


def find_font(names, patterns, label, required=True):
    """First existing file: a known path, a glob over the font dirs, or fc-match."""
    roots = ["/usr/share/fonts", "/usr/local/share/fonts",
             os.path.expanduser("~/.local/share/fonts"),
             os.path.expanduser("~/.fonts")]
    for name in names:
        if os.path.isfile(name):
            return name
        for root in roots:
            hits = sorted(glob.glob(os.path.join(root, "**", name), recursive=True))
            if hits:
                return hits[0]
    if shutil.which("fc-match"):
        for pat in patterns:
            r = subprocess.run(["fc-match", "-f", "%{file}", pat],
                               capture_output=True, text=True)
            path = r.stdout.strip()
            # fc-match always answers; accept it only if it is the font asked for.
            want = pat.split(":")[0].replace(" ", "").lower()
            if path and os.path.isfile(path) and want in os.path.basename(path).lower().replace("-", ""):
                return path
    if not required:
        return None
    sys.exit(f"mkgif.py: no {label} font found (tried {', '.join(names)}); "
             "install a Nerd Font mono (e.g. JetBrainsMono) or DejaVu Sans Mono")


FONT = find_font(
    ["JetBrainsMonoNerdFontMono-Regular.ttf",
     "FantasqueSansMNerdFontMono-Regular.ttf",
     "DejaVuSansMono.ttf"],
    ["JetBrainsMono Nerd Font Mono:style=Regular", "DejaVu Sans Mono"],
    "primary")
FONT_B = find_font(
    # Same family as FONT first; a name without "Regular" must not map to itself.
    ([os.path.basename(FONT).replace("Regular", "Bold")]
     if "Regular" in os.path.basename(FONT) else [])
    + ["DejaVuSansMono-Bold.ttf"],
    [], "bold")
CAP_DT = 0.13  # seconds between captures

# (time offset, tmux key) — None = just keep capturing. Several entries with
# nearly the same offset press keys back to back (frames are only captured
# between entries, so the steps in between are not seen).
# C cycles kitty -> quarterblock -> halfblock -> braille -> ascii -> kitty, so
# from halfblock it takes four presses to reach quarterblock.
TIMELINE = [
    (0.9, "Enter"),   # play track 1: spectrum, static cover in half block
    (6.0, "C"),       # braille ...
    (6.05, "C"),      # ... ascii ...
    (6.1, "C"),       # ... kitty (tmux has no graphics) ...
    (6.15, "C"),      # ... quarter block: clearly finer than half block
    (11.5, "C"),      # back to half block
    (15.0, "c"),      # cover spins (half block disc)
    (20.0, "v"),      # VU meters
    (22.5, "v"),      # oscilloscope
    (25.0, "c"),      # cover off ...
    (25.05, "c"),     # ... and static again
    (25.3, "C"),      # four presses to quarter block again; it stays
    (25.35, "C"),     # for the rest of the demo
    (25.4, "C"),
    (25.45, "C"),
    (27.5, "v"),      # discman
    (30.0, "v"),      # cover disc in quarter block ...
    (33.0, "v"),      # ... then off ...
    (33.05, "v"),     # ... and back to the spectrum
    (34.5, "l"),      # synced lyrics, split with the track list
    (38.5, "l"),      # full-width lyrics
    (42.0, "l"),      # lyrics off
    (42.8, "t"),      # next theme
    (45.0, "t"),      # next theme
    (47.5, None),     # hold, then end
]


def tmux(*args):
    subprocess.run([*TMUX, *args], check=False, stderr=subprocess.DEVNULL)


def prepare_sandbox():
    """Fresh XDG dirs and fake HOME plus a config with the volume muted."""
    if not os.path.isfile(APP):
        sys.exit(f"mkgif.py: {APP} not found; run `cargo build --release` first")
    shutil.rmtree(SMOKE, ignore_errors=True)
    for path in XDG.values():
        os.makedirs(path, exist_ok=True)
    cfg_dir = os.path.join(XDG["XDG_CONFIG_HOME"], "spndl")
    os.makedirs(cfg_dir, exist_ok=True)
    with open(os.path.join(cfg_dir, "config.toml"), "w") as f:
        f.write(SANDBOX_CONFIG)


def capture():
    r = subprocess.run(
        [*TMUX, "capture-pane", "-t", SES, "-ep"],
        capture_output=True, text=True,
    )
    return r.stdout


def record():
    prepare_sandbox()
    tmux("kill-server")
    env = " ".join(f"{k}={shlex.quote(v)}"
                   for k, v in {**XDG, "COLORTERM": "truecolor"}.items())
    tmux("new-session", "-d", "-s", SES, "-x", str(COLS), "-y", str(ROWS),
         f"env {env} {shlex.quote(APP)} --demo")
    time.sleep(1.6)  # boot + first poll
    frames = []
    try:
        t0 = time.monotonic()
        for at, key in TIMELINE:
            while time.monotonic() - t0 < at:
                frames.append((time.monotonic() - t0, capture()))
                time.sleep(CAP_DT)
            if key:
                tmux("send-keys", "-t", SES, key)
    finally:
        tmux("kill-server")
    return frames


# ---------------------------------------------------------------------------
# ANSI → cells
# ---------------------------------------------------------------------------

BASIC = [
    (0, 0, 0), (205, 49, 49), (13, 188, 121), (229, 229, 16),
    (36, 114, 200), (188, 63, 188), (17, 168, 205), (229, 229, 229),
    (102, 102, 102), (241, 76, 76), (35, 209, 139), (245, 245, 67),
    (59, 142, 234), (214, 112, 214), (41, 184, 219), (255, 255, 255),
]


def c256(n):
    if n < 16:
        return BASIC[n]
    if n < 232:
        n -= 16
        levels = [0, 95, 135, 175, 215, 255]
        return (levels[n // 36], levels[(n // 6) % 6], levels[n % 6])
    v = 8 + (n - 232) * 10
    return (v, v, v)


DEFAULT_FG = (200, 200, 200)
DEFAULT_BG = (10, 10, 10)
SGR = re.compile(r"\x1b\[([0-9;]*)m")


def parse_frame(text):
    """Return rows of (char, fg, bg, bold)."""
    rows = []
    fg, bg, bold = DEFAULT_FG, DEFAULT_BG, False
    for line in text.split("\n")[:ROWS]:
        cells = []
        i = 0
        while i < len(line) and len(cells) < COLS:
            m = SGR.match(line, i)
            if m:
                ps = [int(p) if p else 0 for p in m.group(1).split(";")] or [0]
                j = 0
                while j < len(ps):
                    p = ps[j]
                    if p == 0:
                        fg, bg, bold = DEFAULT_FG, DEFAULT_BG, False
                    elif p == 1:
                        bold = True
                    elif p in (21, 22):
                        bold = False
                    elif 30 <= p <= 37:
                        fg = BASIC[p - 30]
                    elif 90 <= p <= 97:
                        fg = BASIC[p - 90 + 8]
                    elif 40 <= p <= 47:
                        bg = BASIC[p - 40]
                    elif 100 <= p <= 107:
                        bg = BASIC[p - 100 + 8]
                    elif p == 39:
                        fg = DEFAULT_FG
                    elif p == 49:
                        bg = DEFAULT_BG
                    elif p in (38, 48) and j + 1 < len(ps):
                        target = "fg" if p == 38 else "bg"
                        if ps[j + 1] == 2 and j + 4 < len(ps):
                            col = tuple(ps[j + 2:j + 5])
                            j += 4
                        elif ps[j + 1] == 5 and j + 2 < len(ps):
                            col = c256(ps[j + 2])
                            j += 2
                        else:
                            col = None
                        if col:
                            if target == "fg":
                                fg = col
                            else:
                                bg = col
                    j += 1
                i = m.end()
                continue
            ch = line[i]
            if ch == "\x1b":  # non-SGR escape; skip it and the next char
                i += 2
                continue
            cells.append((ch, fg, bg, bold))
            if unicodedata.east_asian_width(ch) in ("W", "F"):
                # tmux sends a double-width character once; it covers two
                # cells, so the rest of the row keeps its column. The empty
                # placeholder keeps the bg and draws nothing.
                cells.append(("", fg, bg, bold))
            i += 1
        del cells[COLS:]
        while len(cells) < COLS:
            cells.append((" ", DEFAULT_FG, DEFAULT_BG, False))
        rows.append(cells)
    while len(rows) < ROWS:
        rows.append([(" ", DEFAULT_FG, DEFAULT_BG, False)] * COLS)
    return rows


# ---------------------------------------------------------------------------
# cells → image
# ---------------------------------------------------------------------------

fnt = ImageFont.truetype(FONT, SIZE)
fnt_b = ImageFont.truetype(FONT_B, SIZE)
CW = fnt.getlength("M")
ASC, DESC = fnt.getmetrics()
CH = ASC + DESC
W, H = round(COLS * CW), ROWS * CH

# Per-glyph fallback: anything the primary font lacks is drawn with a font that
# actually has it (cmap-checked), scaled to the same cell.
FALLBACKS = [p for p in (
    find_font(["DejaVuSansMono.ttf"], ["DejaVu Sans Mono"], "fallback", False),
    find_font(["DejaVuSans.ttf"], ["DejaVu Sans"], "fallback", False),
    find_font(["NotoSansMono-Regular.ttf"], ["Noto Sans Mono"], "fallback", False),
    find_font(["NotoSansSymbols2-Regular.ttf"], ["Noto Sans Symbols 2"], "fallback", False),
    # CJK (the discman header): double-width glyphs.
    find_font(["NotoSansMonoCJK-VF.ttc", "NotoSansCJK-Regular.ttc",
               "DroidSansFallbackFull.ttf"],
              ["Noto Sans Mono CJK JP", "Droid Sans Fallback"], "fallback", False),
) if p]
from fontTools.ttLib import TTFont  # noqa: E402

def _cmap(path):
    return TTFont(path, fontNumber=0).getBestCmap()

_primary_cmap = _cmap(FONT)
_fb = [(-_i, _cmap(p), ImageFont.truetype(p, SIZE)) for _i, p in enumerate(FALLBACKS)]

def font_for(ch, bold):
    cp = ord(ch)
    if cp in _primary_cmap:
        return fnt_b if bold else fnt
    for _, cm, f in _fb:
        if cp in cm:
            return f
    return fnt  # tofu, but nothing has it

# Shade blocks: the fg/bg mix covering the whole cell.
SHADES = {"░": 0.25, "▒": 0.5, "▓": 0.75}

# Quadrant bits: 1 = upper left, 2 = upper right, 4 = lower left, 8 = lower right.
QUADRANTS = {
    "▖": 4, "▗": 8, "▘": 1, "▙": 1 | 4 | 8, "▚": 1 | 8,
    "▛": 1 | 2 | 4, "▜": 1 | 2 | 8, "▝": 2, "▞": 2 | 4, "▟": 2 | 4 | 8,
}


def block_rects(ch):
    """Filled parts of a Block Elements glyph (U+2580-U+259F) as fractions of
    the cell, (x0, y0, x1, y1) each, or None for a non-block character. The
    shades are handled separately; U+2580-U+2590 and U+2594-U+2595 are halves,
    eighths and the full block, U+2596-U+259F quadrants."""
    cp = ord(ch)
    if cp == 0x2580:                      # upper half
        return [(0, 0, 1, 0.5)]
    if 0x2581 <= cp <= 0x2588:            # lower 1/8 .. full block
        return [(0, 1 - (cp - 0x2580) / 8, 1, 1)]
    if 0x2589 <= cp <= 0x258F:            # left 7/8 .. 1/8
        return [(0, 0, (0x2590 - cp) / 8, 1)]
    if cp == 0x2590:                      # right half
        return [(0.5, 0, 1, 1)]
    if cp == 0x2594:                      # upper 1/8
        return [(0, 0, 1, 1 / 8)]
    if cp == 0x2595:                      # right 1/8
        return [(7 / 8, 0, 1, 1)]
    if ch in QUADRANTS:
        bits = QUADRANTS[ch]
        return [(x * 0.5, y * 0.5, x * 0.5 + 0.5, y * 0.5 + 0.5)
                for x, y, bit in ((0, 0, 1), (1, 0, 2), (0, 1, 4), (1, 1, 8))
                if bits & bit]
    return None


def render(rows):
    img = Image.new("RGB", (W, H), DEFAULT_BG)
    d = ImageDraw.Draw(img)
    # The app leaves the bottom-right cell on the terminal's default bg; give it
    # its left neighbour's bg so it does not show as a black notch.
    last = rows[-1]
    if last[-1][0] == " " and last[-1][2] == DEFAULT_BG:
        last[-1] = (" ", last[-1][1], last[-2][2], False)
    # Backgrounds first, glyphs second: a double-width glyph reaches into the
    # next cell, whose bg must not paint over it.
    for r, row in enumerate(rows):
        y = r * CH
        for c, (_, _, bg, _) in enumerate(row):
            if bg != DEFAULT_BG:
                x0, x1 = round(c * CW), round((c + 1) * CW)
                d.rectangle([x0, y, x1 - 1, y + CH - 1], fill=bg)
    for r, row in enumerate(rows):
        y = r * CH
        for c, (ch, fg, bg, bold) in enumerate(row):
            x0, x1 = round(c * CW), round((c + 1) * CW)
            if ch in (" ", ""):
                continue
            if ch in SHADES:
                mix = SHADES[ch]
                col = tuple(round(f * mix + b * (1 - mix)) for f, b in zip(fg, bg))
                d.rectangle([x0, y, x1 - 1, y + CH - 1], fill=col)
                continue
            rects = block_rects(ch)
            if rects is not None:
                # Exact filled rectangles, snapped to the pixel grid so
                # neighbouring cells meet without seams or gaps.
                for fx0, fy0, fx1, fy1 in rects:
                    rx0 = x0 + round(fx0 * (x1 - x0))
                    rx1 = x0 + round(fx1 * (x1 - x0))
                    ry0 = y + round(fy0 * CH)
                    ry1 = y + round(fy1 * CH)
                    if rx1 > rx0 and ry1 > ry0:
                        d.rectangle([rx0, ry0, rx1 - 1, ry1 - 1], fill=fg)
                continue
            f = font_for(ch, bold)
            if unicodedata.east_asian_width(ch) in ("W", "F"):
                # Double width: centre the glyph across both cells.
                span = round((c + 2) * CW) - x0
                gx = x0 + max(0, (span - f.getlength(ch)) / 2)
                d.text((gx, y), ch, font=f, fill=fg)
                continue
            d.text((x0, y), ch, font=f, fill=fg)
    return img


def quantize_shared(rgb, colors=256, samples=40):
    """One palette for every frame, built from an even sample of them.

    Per-frame palettes make unchanged areas differ from frame to frame; with a
    shared palette they stay pixel-identical, so Pillow only stores the changed
    rectangle of each frame and the file stays small."""
    step = max(1, len(rgb) // samples)
    picked = rgb[::step]
    sheet = Image.new("RGB", (W, H * len(picked)))
    for i, im in enumerate(picked):
        sheet.paste(im, (0, i * H))
    pal = sheet.quantize(colors=colors, method=Image.Quantize.MEDIANCUT,
                         dither=Image.Dither.NONE)
    return [im.quantize(palette=pal, dither=Image.Dither.NONE) for im in rgb]


def main():
    frames = record()
    print(f"captured {len(frames)} frames")
    # Deduplicate consecutive identical frames, accumulating durations.
    out, durs = [], []
    last = None
    for t, text in frames:
        if text == last:
            durs[-1] += CAP_DT
            continue
        last = text
        out.append(text)
        durs.append(CAP_DT)
    print(f"{len(out)} unique frames")
    rgb = [render(parse_frame(t)) for t in out]
    imgs = quantize_shared(rgb)
    imgs[0].save(
        OUT, save_all=True, append_images=imgs[1:], loop=0,
        duration=[max(20, int(d * 1000)) for d in durs], optimize=True,
    )
    print(f"wrote {OUT} ({os.path.getsize(OUT) / 1e6:.2f} MB, {W}x{H})")


if __name__ == "__main__":
    main()
