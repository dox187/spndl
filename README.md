# spndl

spndl is an audio-CD player and ripper for the Linux terminal. Put a CD in
the drive and it plays it directly, shows the album, artist and track titles,
draws a visualizer, and can show the album cover and synced lyrics next to
the track list. One key rips the disc to tagged FLAC files.

![spndl demo: visualizers, themes, synced lyrics, the album cover and the spinning cover disc while playing, then ripping a game disc and a DVD movie](assets/demo.gif)

## Install & run

```sh
git clone https://github.com/ghostfrogcherry/spndl
cargo install --path spndl        # puts `spndl` in ~/.cargo/bin
```

```
spndl              # play the CD in /dev/sr0 (or the `device` from the config)
spndl -d /dev/sr1  # use another drive this time
spndl --demo       # no drive needed: the full app with a built-in demo disc
spndl --demo --disc-id <MusicBrainz disc ID>
```

`--demo --disc-id` shapes the demo disc like a real CD: the track lengths,
album, artist and titles come from MusicBrainz, while the sound is still the
synthesized demo. Disc IDs are listed on every MusicBrainz release page under
"Disc IDs".

To read real discs you need access to the drive, usually through the
`optical` group (`sudo usermod -aG optical $USER`, then log in again).
spndl notices when a disc goes in or comes out, so you can start it first
and insert the CD later. Press `?` in the app to see all keys.

## The screen

- **Now playing** (top left): album, artist, the track title, a progress bar
  with the time, and the volume, shuffle and repeat state.
- **Tracks and lyrics** (right): the track list with lengths. When lyrics are
  on they appear under the list or take over the whole column.
- **Cover and visualizer** (bottom left): the album cover and the visualizer
  share this pane. Turn either one off and the other gets the whole pane.
  With both off, the lyrics move here.

The visualizers are a spectrum analyzer, stereo VU meters, an oscilloscope,
a Discman with a spinning CD, and the cover disc (the album cover turning
like a CD).

## Keys

| Key | Action | Key | Action |
|-----|--------|-----|--------|
| `space` | play / pause | `x` | stop |
| `enter` | play the selected track | `n` / `p` | next / previous track |
| `↑` `↓` (`k` `j`) | move in the track list or scroll lyrics | `1`–`99` `enter` | jump to a track number |
| `PgUp` `PgDn` `Home` `End` | page / jump in the focused pane | `Tab` | switch focus between tracks and lyrics |
| `←` / `→` | seek 5 s | `<` / `>` (or shift + `←` `→`) | seek 30 s |
| `+` / `-` | volume | `s` | shuffle on / off |
| `r` | repeat: off / track / disc | `u` | resume where you stopped last time |
| `v` | visualizer: spectrum / VU / scope / Discman / cover disc / off | `t` | next theme |
| `c` | cover: static / spinning / off | `C` | next cover renderer |
| `l` | lyrics: off / under the tracks / full column | `[` / `]` | lyrics 0.25 s earlier / later |
| `m` | look the disc up online again | `R` | rip the disc |
| `e` | eject / close the tray | `?` | help |
| `esc` | clear a half-typed track number | `q` | quit |

In `--demo`, `D` switches the demo disc between an audio CD and the data disc
types, so you can try the rip panel.

spndl remembers the playback position for each disc. When you insert a disc
you listened to before, `u` continues from there.

## Lyrics and cover art

Lyrics come from [LRCLIB](https://lrclib.net), a free community database.
spndl looks them up once it knows the artist and titles, and only while the
lyrics are shown. Synced lyrics follow the song and keep the current line in
the middle; if they run early or late, `[` and `]` move them by 0.25 s, and
spndl remembers that offset for the track. Lyrics without timing stay still
and you scroll them yourself. Lyrics are off until you press `l`.

The cover comes from the Cover Art Archive. To use your own picture, save it
as `~/.cache/spndl/covers/<disc_id>.jpg` (or `.png`); a local file always
wins. `c` shows it still, as a spinning disc, or not at all; with the cover
off nothing is downloaded. `C` switches how the picture is drawn: kitty
graphics, quarter blocks, half blocks, braille or ASCII. The default, `auto`,
uses kitty graphics where the terminal supports them and half blocks
elsewhere.

## Ripping audio CDs

Press `R` with an audio CD in the drive. The rip panel shows the album and
the formats you can choose. Pick **FLAC tracks** with `↑` `↓` and press
`enter`. Playback stops, and the panel shows the current track, a progress
bar, the speed and the time left. Press `esc` twice to cancel. When the rip
is done, any key closes the panel and the status line tells you where the
files went.

What you get:

- One lossless FLAC file per audio track, read with `cdparanoia` (with full
  error checking, so scratched discs are read carefully) and encoded with
  `flac`.
- A folder per album in `rip_dir` (default `~/Discs`), named
  `Artist - Album`, with files named `01 - Title.flac`, `02 - Title.flac`
  and so on. Slashes in names become dashes.
- Tags from the disc's metadata: title, artist (per track on compilations),
  album, album artist, track number and year.
- Without metadata (an unknown disc, or no network) the folder is
  `Unknown Artist - Audio CD <first 8 characters of the disc ID>` and the
  files are `01 - Track 01.flac` and so on. If the metadata arrives while the
  panel is open and the rip has not started yet, the rip uses it.

Ripping the same disc again overwrites the files. The panel also offers a raw
BIN/CUE copy of the disc. If `cdparanoia` or `flac` is missing, the entry is
greyed out and names the package to install.

spndl can also rip game and video discs (ISO, BIN/CUE, or a decrypted
VIDEO_TS copy of a DVD movie): insert one and press `R`.

## Config

The config file is `~/.config/spndl/config.toml` (or
`$XDG_CONFIG_HOME/spndl/config.toml`). spndl creates it at first start with
every key at its default and a comment on each line. When you change a
setting in the app (theme, volume, visualizer, shuffle, repeat, lyrics,
cover, cover renderer), spndl saves it to the file. Your own comments and
edits are kept. `-d` on the command line is not saved.

| Key | Default | Meaning |
|-----|---------|---------|
| `device` | `"/dev/sr0"` | the CD drive |
| `theme` | `"hifi"` | theme name; a partial name such as `"amber"` or `"nord"` works |
| `volume` | `80` | 0–100 |
| `visualizer` | `"spectrum"` | `spectrum`, `vu`, `scope`, `discman`, `coverdisc` or `off` |
| `mpris` | `true` | let media keys, `playerctl` and desktop widgets control spndl |
| `rip_dir` | `"~/Discs"` | where rips are saved |
| `paranoia` | `"off"` | error checking while playing: `off`, `overlap` or `full`; the checked modes need `cdparanoia` and make track starts and seeks slower. Rips always use full checking. |
| `shuffle` | `false` | `true` or `false` |
| `repeat` | `"off"` | `off`, `track` or `disc` |
| `lyrics` | `"off"` | `off`, `split` (under the tracks) or `full` |
| `cover` | `"static"` | `static`, `spin` or `off` |
| `cover_renderer` | `"auto"` | `auto`, `kitty`, `quarterblock`, `halfblock`, `braille` or `ascii` |
| `lyrics_offset_ms` | `0` | shift all lyrics; positive shows them earlier. Set by hand only. |

## Themes

`t` cycles the built-in themes: Hi-Fi Phosphor, Amber CRT, Vaporwave, Nord
and Dracula. To add your own, put a TOML file in `~/.config/spndl/themes/`
(see `examples/solar.toml`):

```toml
name = "Solar"
bg = "#001b26"          # required
fg = "#93a1a1"          # required
accent = "#b58900"      # required
dim = "#586e75"         # optional
border = "#268bd2"      # optional
gradient = ["#002b36", "#268bd2", "#2aa198", "#b58900"]  # optional, low to high
```

## Online services

spndl needs no account and sends nothing personal. It uses:

- **MusicBrainz** to identify the disc and get the album, artist and track
  titles, with **gnudb** as a fallback. This happens whenever a disc is read.
- **LRCLIB** for lyrics, only while lyrics are shown. `lyrics = "off"` stops it.
- **Cover Art Archive** for the cover. `cover = "off"` stops it.

Everything is cached in `~/.cache/spndl/`, so each disc is looked up once.
If a lookup fails, spndl retries in the background; `m` retries at once.
Plain `--demo` makes no network requests.

## Requirements & build

- Linux with PipeWire or ALSA.
- Read access to the CD drive.
- For ripping audio CDs: `cdparanoia` and `flac` (on Arch:
  `sudo pacman -S cdparanoia flac`). Game and video discs use `ddrescue`,
  `cdrdao`, `dvdbackup` and `libdvdcss` when installed.

```
cargo build --release     # binary at target/release/spndl
cargo test
```
