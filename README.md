# spndl

spndl is an audio-CD player and ripper for the Linux terminal. Put a CD in
the drive and it plays it directly, shows the album, artist and track titles,
draws a visualizer, and can show the album cover and synced lyrics next to
the track list. One key rips the disc to tagged FLAC files.

![spndl demo: the album cover in half-block and quarter-block, the spinning cover, the visualizers, synced lyrics and theme changes](assets/demo.gif)

## Install & run

```sh
git clone https://github.com/dox187/spndl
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

The visualizers are a spectrum analyzer, stereo VU meters, an oscilloscope
and a Discman with a spinning CD (skipped while the cover spins).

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
| `v` | visualizer: spectrum / VU / scope / Discman / off | `t` | next theme |
| `c` | cover: static / spinning CD / off | `C` | next cover renderer |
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

The cover comes from the Cover Art Archive, or from iTunes when the archive
has none and artist, album and track count match. To use your own picture,
save it as `~/.cache/spndl/covers/<disc_id>.jpg` (or `.png`); a local file
always wins. `c` shows it still, cut into a CD that spins while the music plays,
or not at all; with the cover off nothing is downloaded. `C` switches how
the picture is drawn: kitty graphics, quarter blocks, half blocks, braille
or ASCII. The default, `auto`, uses kitty graphics where the terminal
supports them and half blocks elsewhere.

## Ripping audio CDs

Press `R` with an audio CD in the drive, choose **FLAC tracks** and press
`enter`.

- **Format:** one lossless FLAC file per track (needs `cdparanoia` and
  `flac`), tagged with title, artist, album, album artist, track number and
  year from the disc's metadata.
- **Where:** `rip_dir` in the config (default `~/Discs`), one folder per album:
  `Artist - Album/01 - Title.flac`. A disc without metadata goes to
  `Unknown Artist - Audio CD <id>/01 - Track 01.flac`.
- **Cancel:** press `esc` twice while it runs.

It can also copy game and video discs, but that is not its main purpose.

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
| `visualizer` | `"spectrum"` | `spectrum`, `vu`, `scope`, `discman` or `off` |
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
  titles, with the **CUETools database** (CTDB, which includes freedb and
  Discogs data) as a fallback. This happens whenever a disc is read; only the
  disc's track positions are sent.
- **LRCLIB** for lyrics, only while lyrics are shown. `lyrics = "off"` stops it.
- **Cover Art Archive** for the cover, then Apple's **iTunes search**, which is
  sent the artist and album name. `cover = "off"` stops both.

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
