#!/usr/bin/env python3
"""Drive spndl --demo in tmux, capture ANSI frames, render a demo GIF.

Self-contained replacement for the asciinema/agg pipeline: parses the SGR
codes tmux hands back (truecolor + 256 + basic + bold) and rasterizes each
cell with Pillow using a Nerd Font.
"""
import os
import re
import subprocess
import sys
import time

from PIL import Image, ImageDraw, ImageFont

SP = os.path.dirname(os.path.abspath(__file__))
APP = os.path.expanduser("~/spndl/target/release/spndl")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(SP, "demo.gif")
COLS, ROWS = 100, 30
SES = "spndlgif"
FONT = "/usr/share/fonts/TTF/FantasqueSansMNerdFontMono-Regular.ttf"
FONT_B = "/usr/share/fonts/TTF/FantasqueSansMNerdFontMono-Bold.ttf"
SIZE = 15
CAP_DT = 0.13  # seconds between captures

# (time offset, tmux key) — None = just keep capturing.
TIMELINE = [
    (0.9, "Enter"),   # play track 1: spectrum
    (5.0, "v"),       # VU meters
    (7.3, "v"),       # oscilloscope
    (9.6, "v"),       # discman
    (13.0, "t"),      # amber crt
    (14.8, "t"),      # vaporwave
    (16.6, "v"),      # back to spectrum, vaporwave
    (19.0, "D"),      # swap in the demo game disc
    (21.2, "R"),      # rip panel
    (22.6, "Enter"),  # simulated rip: platformer time
    (32.8, "Escape"), # close the done panel
    (33.4, "D"),      # dvd movie disc
    (35.6, "R"),      # movie rip chooser
    (38.6, None),     # hold, then end
]


def tmux(*args):
    subprocess.run(["tmux", *args], check=False)


def capture():
    r = subprocess.run(
        ["tmux", "capture-pane", "-t", SES, "-ep"],
        capture_output=True, text=True,
    )
    return r.stdout


def record():
    tmux("kill-session", "-t", SES)
    env_home = os.path.join(SP, "fakehome")
    tmux("new-session", "-d", "-s", SES, "-x", str(COLS), "-y", str(ROWS),
         f"env HOME={env_home} {APP} --demo")
    time.sleep(1.6)  # boot + first poll
    frames = []
    t0 = time.monotonic()
    for at, key in TIMELINE:
        while time.monotonic() - t0 < at:
            frames.append((time.monotonic() - t0, capture()))
            time.sleep(CAP_DT)
        if key:
            tmux("send-keys", "-t", SES, key)
    tmux("kill-session", "-t", SES)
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
            i += 1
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

# Per-glyph fallback: anything Fantasque lacks is drawn with a font that
# actually has it (cmap-checked), scaled to the same cell.
FALLBACKS = [
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
]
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

# Full-block coverage: these should fill the whole cell, not leave seams.
FILLERS = {"█": 1.0, "▓": 0.75, "▒": 0.5, "░": 0.25}


def render(rows):
    img = Image.new("RGB", (W, H), DEFAULT_BG)
    d = ImageDraw.Draw(img)
    for r, row in enumerate(rows):
        y = r * CH
        for c, (ch, fg, bg, bold) in enumerate(row):
            x0, x1 = round(c * CW), round((c + 1) * CW)
            if bg != DEFAULT_BG:
                d.rectangle([x0, y, x1 - 1, y + CH - 1], fill=bg)
            if ch == " ":
                continue
            if ch in FILLERS:
                mix = FILLERS[ch]
                col = tuple(round(f * mix + b * (1 - mix)) for f, b in zip(fg, bg))
                d.rectangle([x0, y, x1 - 1, y + CH - 1], fill=col)
                continue
            d.text((x0, y), ch, font=font_for(ch, bold), fill=fg)
    return img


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
    imgs = [render(parse_frame(t)).quantize(colors=128, dither=Image.NONE)
            for t in out]
    imgs[0].save(
        OUT, save_all=True, append_images=imgs[1:], loop=0,
        duration=[max(20, int(d * 1000)) for d in durs], optimize=True,
    )
    print(f"wrote {OUT} ({os.path.getsize(OUT) / 1e6:.2f} MB, {W}x{H})")


if __name__ == "__main__":
    main()
