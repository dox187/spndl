# spndl roadmap

Rough plan for where spndl goes next. Tiers are ordered by how much value
they add per unit of effort; within a tier, items are independent.

## Now (next up)

- **Hardware validation** — smoke-test the real-drive paths (TOC read,
  disc-type detection, cdparanoia streaming, the rip tools, eject/close,
  disc-change detection) once a drive is attached; fix whatever falls out.
  Everything below assumes this baseline.
  *(Waiting on the target machine's disc drive.)*
- ~~**Disc ripping**~~ — done: `R` opens a rip panel that matches the disc —
  audio → tagged FLAC, game/data CD → BIN/CUE or ISO, DVD → ISO, DVD-Video →
  decrypted VIDEO_TS (dvdbackup) or ISO — with progress/speed/ETA, esc-esc
  cancel, and install hints for missing tools. Game rips play a procedural
  ASCII platformer in the panel while they run.
- **CD-Text** — many discs carry artist/title data on the disc itself
  (READ TOC/PMA/ATIP with format 0101b via SG_IO). Gives instant, offline
  metadata before any network lookup; MusicBrainz then only fills gaps.
- ~~**MPRIS (D-Bus)**~~ — done: `org.mpris.MediaPlayer2.spndl`, full Player
  interface (transport, seek, SetPosition, volume, shuffle/loop, metadata,
  PropertiesChanged). `mpris = false` in config to disable.
- ~~**Resume per disc**~~ — done: saved to `~/.cache/spndl/resume.json`,
  offered with `c` on re-insert, cleared when a disc plays through.
- ~~**CI**~~ — done: GitHub Actions (fmt, clippy -D warnings, tests,
  release build).

## Next (bigger features)

- **Gapless playback** — prefetch the next track's first sectors into a
  second ring while the current one drains; crossfade as an option. Matters
  for live albums and DJ-mix discs.
- **Rip-through-listen** — optionally keep what cdparanoia already streamed
  while *playing*: encode to FLAC/Opus on the fly so listening to a disc once
  leaves a tagged rip for free (the `R` panel already covers deliberate rips).
- **Album art in the terminal** — fetch from the Cover Art Archive by
  MusicBrainz release, render via kitty/sixel graphics where supported,
  half-block cells elsewhere; new pane or replaces the visualizer.
- **Program mode + A-B repeat** — classic CD-player track programming
  (`P` to queue an order) and A-B loop within a track.
- **Scrobbling** — ListenBrainz first (open API), Last.fm second.
- **More visualizers** — waterfall spectrogram, phase scope (Lissajous),
  cassette-deck animation as a sibling to the Discman.
- **Keybinding config** — `[keys]` section in config.toml.

## Later / ideas

- **Drive niceties** — `CDROM_SELECT_SPEED` to quiet the drive down to 2-4x
  while listening; multi-drive selection UI when several `/dev/sr*` exist.
- **Paranoia telemetry** — surface cdparanoia's error-correction activity
  (the classic `:-)` indicators) so scratched discs show what's happening.
- **Loudness** — ReplayGain-style per-disc normalization; a proper LUFS
  meter as a visualizer.
- **Theme hot-reload** — watch `~/.config/spndl/themes/` and re-apply on
  save while the app runs.
- **Mouse support** — click to select/play, click the progress bar to seek,
  wheel for volume.
- **Disc submission** — when a disc is unknown, open the pre-filled
  MusicBrainz disc-ID submission URL in the browser.
- **Packaging** — AUR PKGBUILD, `cargo install spndl` (crates.io), maybe a
  static musl build.

## Non-goals (for now)

- General media-file playback — spndl is a CD player; files have plenty of
  players already.
- Non-Linux platforms — the CD layer is Linux ioctls by design; portability
  would mean a whole second backend, not a tweak.
- Streaming-service anything.
