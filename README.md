# spndl

A flashy, full-featured audio-CD player for the terminal. Rust + ratatui.

![spndl playing the demo disc: spectrum analyzer, visualizers, themes](assets/demo.gif)

spndl rips audio straight off the disc with `cdparanoia` and plays the PCM
stream itself through PipeWire/ALSA (via cpal) — no external player process.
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
spndl -d /dev/sr1
```

With no disc loaded it sits on a themed "insert an audio CD" screen and
auto-detects the disc within a second of the tray closing. For real discs
you need `cdparanoia` on `$PATH` and read access to the drive (usually the
`optical` group — `sudo usermod -aG optical $USER`, then re-login). Press
`?` inside the app for all the keys.

## Features

- **Transport**: play/pause, stop, next/prev, seek ±5 s / ±30 s, direct track
  jump (type the number, press enter), shuffle, repeat off/track/disc,
  volume 0–100 %.
- **Visualizers** (cycle with `v`): spectrum analyzer with peak-hold, stereo
  VU meters, oscilloscope, and an ASCII Discman with a spinning CD.
- **Themes** (cycle with `t`): Hi-Fi Phosphor, Amber CRT, Vaporwave, Nord,
  Dracula — plus your own (see below).
- **Metadata**: MusicBrainz lookup by disc ID (computed from the TOC per the
  MusicBrainz spec), gnudb/CDDB fallback, cached as JSON in `~/.cache/spndl/`
  so each disc is fetched once. Offline or unknown discs show "Audio CD" /
  "Track N". The UI never blocks on the network.
- Auto-detects disc insertion/removal and tray state (polled ~1 s); `e`
  ejects / closes the tray.
- **MPRIS**: media keys, `playerctl`, desktop widgets and anything else on
  the D-Bus session bus can control spndl (disable with `mpris = false`).
- **Resume**: position is remembered per disc; re-insert one and press `c`
  to pick up where you stopped.

## Keys

| Key | Action | Key | Action |
|-----|--------|-----|--------|
| `space` | play / pause | `s` | shuffle on/off |
| `enter` | play selected track | `r` | repeat off/track/disc |
| `x` | stop | `t` | next theme |
| `n` / `p` | next / previous track | `v` | next visualizer |
| `↑` / `↓` | select track | `e` | eject / close tray |
| `←` / `→` | seek ±5 s | `1`–`99` `⏎` | jump to track |
| `<` / `>` (or shift+←/→) | seek ±30 s | `?` | help overlay |
| `+` / `-` | volume | `q` | quit |
| `c` | resume saved position | | |

## Requirements

- Linux, PipeWire (or plain ALSA) for output.
- `cdparanoia` on `$PATH` for real discs (demo mode needs nothing).
- Read access to the drive (`/dev/sr0`), usually the `optical` group.

## Build

```
cargo build --release     # binary at target/release/spndl
cargo test                # TOC math, MusicBrainz disc-ID spec vector, etc.
```

## Config

`~/.config/spndl/config.toml` — every field optional:

```toml
device = "/dev/sr0"
theme = "hifi"          # loose match: "amber", "vaporwave", "nord", ...
volume = 80             # 0-100
visualizer = "spectrum" # spectrum | vu | scope | discman
mpris = true            # serve org.mpris.MediaPlayer2.spndl on the session bus
```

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

## Status / testing notes

Developed and verified end-to-end in `--demo` mode (playback through
PipeWire, all keys, visualizers, themes, empty states). The hardware paths —
real TOC reads via the CDROM ioctls, `cdparanoia` capture, eject/close —
follow the documented kernel interfaces but have **not yet been smoke-tested
against a physical drive**; if anything misbehaves when a drive is attached,
that's the first place to look.
