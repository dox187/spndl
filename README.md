# spndl

A flashy, full-featured audio-CD player — and disc ripper — for the terminal.
Rust + ratatui.

![spndl demo: visualizers, themes, synced lyrics, the album cover and the spinning cover disc while playing, then ripping a game disc (with the ASCII platformer) and a DVD movie](assets/demo.gif)

spndl reads audio straight off the disc (the kernel's raw CD-DA reads, the
way a hardware player or fooyin does) and plays the PCM stream itself through
PipeWire/ALSA (via cpal) — no external player process.
Owning the stream is what makes pause, seeking, software volume and the
sample-fed visualizers possible.

## Install & run

```sh
git clone https://github.com/ghostfrogcherry/spndl
cargo install --path spndl        # puts `spndl` in ~/.cargo/bin
```

```
spndl            # play CDs from /dev/sr0 (or `device` in config)
spndl --demo     # no drive? full app with a built-in synthesized demo disc
spndl --demo --disc-id <MusicBrainz disc ID>   # demo disc shaped like a real CD
spndl -d /dev/sr1
```

`--disc-id` (only together with `--demo`) is a developer aid for trying the
network path without a disc: spndl asks MusicBrainz for that disc ID once at
start, builds the demo disc's track lengths from the `offsets`/`sectors` of the
answer, and shows the real album, artist and track titles (through the normal
metadata cache in `~/.cache/spndl/`). The sound is still the synthesizer. It
needs the network; a failed TOC fetch prints an error and exits, while a failed
metadata lookup falls back to "Track N" titles. Disc IDs can be found on any
MusicBrainz release page under "Disc IDs".

With no disc loaded it sits on a themed "insert an audio CD" screen and
auto-detects the disc within a second of the tray closing. For real discs
you need read access to the drive (usually the
`optical` group — `sudo usermod -aG optical $USER`, then re-login). Press
`?` inside the app for all the keys.

## Features

- **Transport**: play/pause, stop, next/prev, seek ±5 s / ±30 s, direct track
  jump (type the number, press enter), shuffle, repeat off/track/disc,
  volume 0–100 %.
- **Visualizers** (cycle with `v`): spectrum analyzer with peak-hold, compact
  stereo VU meters, oscilloscope, an ASCII Discman with a spinning CD, the
  **cover disc** (the album cover cut into a CD, with a centre hole, a hub
  ring and a highlight that stays put, spinning in its half of the lower-left
  pane), and
  **off**. See "Layout" and "Cover disc visualizer" below.
- **Themes** (cycle with `t`): Hi-Fi Phosphor, Amber CRT, Vaporwave, Nord,
  Dracula — plus your own (see below).
- **Metadata**: MusicBrainz lookup by disc ID (computed from the TOC per the
  MusicBrainz spec), gnudb/CDDB fallback, cached as JSON in `~/.cache/spndl/`
  so each disc is fetched once. The album line shows the lookup state
  ("looking up…", "retrying in N s…", "not found, m to retry"); network errors
  are retried after 3 s, 10 s, 30 s, then every 60 s while the disc stays in,
  and `m` looks the disc up again by hand, skipping the cache. Unknown discs
  show "Audio CD" / "Track N". The UI never blocks on the network.
- **Lyrics** (`l`): time-synced lyrics from [LRCLIB](https://lrclib.net),
  first under the track list, then over the whole right column, scrolling
  with the song; plain lyrics scroll by hand. Off by default. See "Lyrics"
  below.
- **Cover**: the album cover in the lower-left pane, from the Cover Art
  Archive (or your own picture), drawn with kitty graphics where the terminal
  supports them and with quarter-block, half-block (`▀`, two true-colour
  pixels per cell), braille or ASCII cells elsewhere (`auto` picks half
  blocks there, also under tmux); also the `mpris:artUrl` for desktop
  widgets. `c` steps it static picture → spinning disc → off, `C` (shift+c) switches
  renderer.
- Auto-detects disc insertion/removal and tray state (polled ~1 s); `e`
  ejects / closes the tray.
- **MPRIS**: media keys, `playerctl`, desktop widgets and anything else on
  the D-Bus session bus can control spndl (disable with `mpris = false`).
- **Resume**: position is remembered per disc; re-insert one and press `u`
  to pick up where you stopped.
- **Ripping** (`R`): spndl recognizes what's in the drive and offers the
  right formats, with a live progress panel (speed / ETA / gradient gauge):
  - *Audio CD* → tagged FLAC tracks (`cdparanoia` → `flac`), named from the
    metadata lookup.
  - *Game / software CD*, incl. mixed-mode PS1-era discs → raw **BIN+CUE**
    via `cdrdao` (the format emulators want), or a plain **ISO**.
  - *DVD-ROM* (PS2-era games, data DVDs) → **ISO** via `ddrescue` (falls
    back to `dd`; ddrescue survives scratched discs and leaves a rescue map).
  - *DVD-Video movies* → decrypted **VIDEO_TS** mirror via `dvdbackup` +
    libdvdcss (plays anywhere, HandBrake-ready), or a raw ISO (CSS stays,
    but mpv/VLC play those fine with libdvdcss installed).

  While a game disc rips, a tiny self-playing ASCII platformer runs above
  the progress bar — procedurally generated terrain, coins, crates, water
  gaps, all in the theme's gradient.

  Only `dd` is assumed; anything missing is shown greyed-out with the exact
  package to install. Rips land in `~/Discs` (`rip_dir` in config). Insert a
  data disc and spndl shows its label/size straight off the ISO 9660 header
  with a "press R to rip" screen. Blu-ray (AACS) and heavily
  copy-protected PC CDs are out of scope.

## Keys

| Key | Action | Key | Action |
|-----|--------|-----|--------|
| `space` | play / pause | `s` | shuffle on/off |
| `enter` | play selected track | `r` | repeat off/track/disc |
| `x` | stop | `t` | next theme |
| `n` / `p` | next / previous track | `v` | next visualizer: spectrum / vu / scope / discman / cover disc / off |
| `↑` / `↓` (or `k` / `j`) | select track, or scroll the focused lyrics | `e` | eject / close tray |
| `←` / `→` | seek ±5 s | `1`–`99` `⏎` | jump to track |
| `<` / `>` (or shift+←/→) | seek ±30 s | `?` | help overlay |
| `+` / `-` (or `=` / `_`) | volume | `q` | quit |
| `u` | resume saved position | `R` | rip disc (audio / game / movie) |
| `c` | cover: static / spin / off | `C` | next cover / cover disc renderer (kitty / quarterblock / halfblock / braille / ascii) |
| `m` | look metadata up again | `D` | demo: cycle disc type |
| `l` | lyrics: off / split (under the tracks) / full | `[` / `]` | lyrics earlier / later by 0.25 s |
| `Tab` | focus tracks ⇄ lyrics (both shown) | `PgUp` / `PgDn` | page the focused pane |
| `Home` / `End` | top / bottom of the focused pane | | |

`↑` `↓` `PgUp` `PgDn` `Home` `End` act on the focused pane (its border is in
the accent colour); with full-height lyrics they scroll the lyrics. `enter`
plays only while the track list has the focus.

## Requirements

- Linux, PipeWire (or plain ALSA) for output.
- `cdparanoia` on `$PATH` for FLAC rips and for verified playback
  (`paranoia = "overlap"`/`"full"`); plain playback needs nothing extra.
- Read access to the drive (`/dev/sr0`), usually the `optical` group.
- For ripping, whichever tools you want: `flac` (audio), `ddrescue` (better
  ISOs), `cdrdao` (BIN/CUE), `dvdbackup` + `libdvdcss` (movies). On Arch:
  `sudo pacman -S flac ddrescue cdrdao dvdbackup libdvdcss`.

## Build

```
cargo build --release     # binary at target/release/spndl
cargo test                # TOC math, MusicBrainz disc-ID spec vector, etc.
```

## Config

`~/.config/spndl/config.toml` (`$XDG_CONFIG_HOME/spndl/config.toml`). spndl
creates it at first start with every key at its default and a comment per
key, and never replaces an existing file. From then on it follows the
interface: theme (`t`), volume (`+` / `-`, also via MPRIS), visualizer (`v`),
shuffle (`s`), repeat (`r`), lyrics (`l`), cover (`c`) and cover_renderer (`C`)
are written back once a second when they change, and on quit. Only the
changed keys are touched; your comments, key order and any keys spndl does not
know are kept (a comment spndl itself generated in an older version is
refreshed when it writes that key, one you wrote is left alone), and the file
is read again before each write, so edits made
while spndl runs survive. A file that does not parse is
never overwritten; the status line says so instead. `-d` on the command line is
a one-off and is never saved. Every field is optional:

```toml
device = "/dev/sr0"
theme = "hifi"          # loose match: "amber", "vaporwave", "nord", ...
volume = 80             # 0-100
visualizer = "spectrum" # v: spectrum | vu | scope | discman | coverdisc | off
mpris = true            # serve org.mpris.MediaPlayer2.spndl on the session bus
rip_dir = "~/Discs"     # where rips land
paranoia = "off"        # playback read checking: off | overlap | full
shuffle = false         # s
repeat = "off"          # r: off | track | disc
lyrics = "off"          # l: off | split | full; lookups only while shown
cover = "static"        # c: static | spin | off; off also means nothing is downloaded
cover_renderer = "auto" # C: auto | kitty | quarterblock | halfblock | braille | ascii
lyrics_offset_ms = 0    # global lyrics sync offset; positive = lyrics earlier
```

Older files with `lyrics = true` / `false` and `cover = true` / `false`
still load: `lyrics = true` means `"full"`, `cover = true` means `"static"`,
and `false` means `"off"` for both. spndl writes the string form back the
next time you change the setting. An unknown value falls back to the default
(`"off"` for lyrics, `"static"` for the cover; `visualizer` also accepts
`"none"` for `"off"`).

`lyrics_offset_ms` is set by hand only and never written back; the per-track
offset you set with `[` / `]` lives in the lyrics cache.

`paranoia` only affects playback; rips always use full paranoia. With
`"off"` spndl reads the drive itself, a third of a second at a time, like a
hardware player, fooyin, mpv or VLC. The other modes go through cdparanoia,
which verifies what it reads but only writes in ~16 s bursts (it buffers
~2.7 MB internally), so the drive goes quiet for seconds at a time and
track starts and seeks take several seconds.

## Layout

The left column holds the now-playing box and, below it, the lower-left pane;
the right column holds the track list and the lyrics.

- **Cover and VU:** stacked. The cover is the largest square that fits the
  pane width and the pane height minus the VU strip, centred; the compact VU
  strip (L, R and the dB scale on adjacent rows) sits directly under it and
  uses the full pane width. If the cover is width-limited, the stack is
  centred vertically.
- **Cover and any other visualizer** (spectrum, scope, discman, cover disc):
  the visualizer always gets at least half of the pane. Side by side, the
  cover column is at most half the width; stacked, the cover band is at most
  half the height; the cover is the largest square in its column or band.
  The orientation with the bigger cover wins (side by side on a tie). In a
  tiny pane where the visualizer would get under 20 columns or 6 rows either
  way, only the cover is shown.
- **Only the cover** (`v` off): the cover takes the whole pane, as a centred
  square. **Only the visualizer** (`c` off): the visualizer takes the pane.
- **Neither:** the lyrics move to the lower-left pane if they are on (the
  right column then shows the full track list), otherwise the pane is empty.
- `c` (cover) and `v` (visualizer) are independent. The one link: in spin
  mode (`c` → spin) the cover box shows the album cover spinning as a CD, so
  `v` skips the Discman and cover disc visualizers, and if one of them was
  showing when `c` switched to spin, the visualizer moves on to the next
  allowed one.

## Lyrics

`l` steps the lyrics of the playing track: **split** shows them under the
track list (the list keeps the rows its tracks need; split is skipped when
fewer than 7 rows would be left for the lyrics), **full** gives them the whole
right column, and the next press turns them **off**. While the track list and
the lyrics are both shown, `Tab` switches the focus between them. When the
lyrics sit in the lower-left pane (cover and visualizer both off), `l` simply
toggles them on and off. `lyrics = "split"` or `"full"` in the config starts
with them shown. Lyrics come from
[LRCLIB](https://lrclib.net), a free community database, looked up by artist,
title, album and length once the disc's metadata is known, and cached under
`~/.cache/spndl/lyrics/`. Lookups happen only while the pane is shown.

- **Synced** lyrics (LRC timestamps) are centred on the current line and
  scroll smoothly with the song. If they feel early or late, `[` / `]` shift
  them by 0.25 s; the offset is saved for that track.
- **Plain** lyrics have no timing: they stay put and scroll by hand with
  `↑` / `↓`, `PgUp` / `PgDn`, `Home` / `End`.
- Instrumental tracks, tracks LRCLIB does not know, discs without metadata and
  network errors each get a short note instead. A "not found" answer is
  remembered for 7 days.

The plain demo disc generates its own lyrics and makes no request; with
`--disc-id` lyrics are looked up for real.

## Network services

spndl has no account, no API key and sends nothing personal. Every request
carries the User-Agent `spndl/<version> (<repository URL>)`. It talks to:

| Service | What for | When | Switch off |
|---------|----------|------|------------|
| `musicbrainz.org` | disc lookup by the disc ID derived from the TOC; release search for a cover | whenever a real disc is read | no switch |
| `gnudb.gnudb.org` (plain http) | CDDB fallback by CDDB disc ID | when MusicBrainz has no match | no switch |
| `lrclib.net` | lyrics: artist, title, album, length | only while the lyrics are shown | `lyrics = "off"` |
| `coverartarchive.org` | the cover picture | while the cover is on (`cover = "static"` or `"spin"`) | `cover = "off"` |

`lyrics = "off"` (the default) stops all LRCLIB requests; `cover = "off"`
stops Cover Art Archive requests and the cover-related MusicBrainz search.
The disc metadata lookups (MusicBrainz, gnudb) have no switch: they are how
spndl learns what is in the drive, and they happen whenever a disc is read.
Results are cached under `~/.cache/spndl/` (metadata, `lyrics/`, `covers/`),
so a disc is fetched once. To use your own cover, put a picture at
`~/.cache/spndl/covers/<disc_id>.jpg` (or `.png`); a local file always wins
over a download. The plain demo disc (`--demo`) makes no network requests.
`--demo --disc-id` treats the disc as real: it fetches the TOC and metadata
(MusicBrainz, possibly gnudb), and lyrics and cover are looked up as for a real
disc, subject to `lyrics` / `cover`.

## Cover disc visualizer

The coverdisc entry of the `v` cycle (`visualizer = "coverdisc"`, just before
`off`) shows the album cover as a spinning CD: the cover's centre square, cut
to a circle with a centre hole in a real CD's proportion and a plain hub ring
around it. `c` and `v` are independent: with a static cover the cover box and the
cover disc are both shown, laid out like the cover and any other visualizer
(see "Layout"). The one link: with the cover in spin mode (`c`) the cover
box itself spins and this visualizer is skipped. It turns half a revolution
per second while the track plays, eases to a stop on pause or stop, and eases
back up when playback resumes.
Without a cover picture (none found, still loading, or `c` turned the cover
off) the
drawn Discman-style disc spins in its place.

`C` (shift+c) switches the renderer for the cover and the cover disc alike, in the
order kitty → quarterblock → halfblock → braille → ascii. The quarter-block
renderer picks, for every cell, the Block Elements glyph that fits the
picture best: the full block, the four halves, the ten quadrant patterns or
one of the eighth blocks (`▁▂▃▅▆▇`, `▏▎▍▋▊▉`, `▔`, `▕`), with the
foreground and background set to the mean colours of the two parts (the
least-squares choice, luma-weighted). The shades `░▒▓` are not used: in
24-bit colour a uniform mix is just another solid colour. It needs a font
and terminal that draw quadrants and eighths cleanly, so `auto` never picks
it; choose it with `C` or `cover_renderer = "quarterblock"`. Sextants and
octants (Symbols for Legacy Computing) could give finer detail later.
Quarter block, half block, braille and ASCII render each 3° step once and
reuse it. In kitty mode up to 60
pre-rotated frames are uploaded lazily, the first time each angle is needed,
and switching frames sends no picture data; until a frame is ready the
half-block disc stands in (and the half-block cover until the still upload is
there). Over SSH (`SSH_CONNECTION` set) only 30 frames are used. If
frame switching flickers in your terminal, `SPNDL_KITTY_SPIN=0` (or `off`,
`false`, `no`) makes the kitty disc stand still on one frame; quarter block, half
block, braille and ASCII keep spinning.

## User themes

Drop TOML files in `~/.config/spndl/themes/` (see `examples/solar.toml`):

```toml
name = "Solar"
bg = "#001b26"          # required
fg = "#93a1a1"          # required
accent = "#b58900"      # required
dim = "#586e75"         # optional (derived from bg/fg if omitted)
border = "#268bd2"      # optional (defaults to accent)
gradient = ["#002b36", "#268bd2", "#2aa198", "#b58900"]  # optional
```

`bg`/`fg`/`accent` are required; the rest are derived if omitted. The gradient
colors the visualizers low→high. Invalid files are skipped silently.

## Gapless playback

When tracks play in order (shuffle off, repeat not set to one track), spndl
reads the disc as one continuous stream from the selected track to the last
audio track that follows it without a break (a data track or the CD-Extra
session gap ends the stream), so live albums and mixes play without a pause
between tracks. The track number and time switch exactly when the next
track's first sample reaches the audio device. Turning shuffle or repeat-one
on drops the already-buffered next track; the current track plays to its end.

### Debug switch: PCM dump

Set `SPNDL_PCM_DUMP=<path>` to write every sample the audio callback takes
from the buffer to `<path>`, as raw signed 16-bit little-endian interleaved
stereo. Samples are written before the volume is applied, and silence the
player inserts is left out. The total underrun count (frames of silence
emitted while playing because the buffer ran dry) goes to `<path>.underrun`.
The file is written by a background thread, not by the audio callback.

To check gapless playback on a real disc: set the volume to 100 %, make sure
the output runs at 44.1 kHz (otherwise the dump holds resampled audio), play
the disc in order from track 1 to the end, then compare the dump with one
continuous read of the same sectors, e.g.

```sh
SPNDL_PCM_DUMP=/tmp/play.raw spndl
cdparanoia -Z -r 1- /tmp/disc.raw      # or any raw CD-DA read of the range
cmp /tmp/play.raw /tmp/disc.raw && cat /tmp/play.raw.underrun   # expect 0
```

## Status / testing notes

Developed and verified end-to-end in `--demo` mode (playback through
PipeWire, all keys, visualizers, themes, empty states; audio rips produce
real tagged FLACs through the actual encoder pipeline, data-disc rips are
simulated). The hardware paths — real TOC reads and disc-type detection via
the CDROM ioctls, raw audio reads, the external ripper tools,
eject/close — follow the documented kernel/tool interfaces but have **not
yet been smoke-tested against a physical drive**; if anything misbehaves
when a drive is attached, that's the first place to look.
