mod app;
mod cache;
mod cd;
mod config;
mod cover;
mod demo;
mod lyrics;
mod meta;
mod mpris;
mod net;
mod player;
mod resume;
mod rip;
mod theme;
mod ui;

use anyhow::Result;

const HELP: &str = "\
spndl — a flashy CD player (and disc ripper) for the terminal

USAGE:
    spndl [OPTIONS]

OPTIONS:
    --demo             play a built-in demo disc (no drive or disc needed)
    --disc-id ID       with --demo: use the track lengths and metadata of a real
                       MusicBrainz disc ID (needs network; the sound stays synthetic)
    -d, --device PATH  CD device (default: /dev/sr0, or `device` in config)
    -h, --help         show this help
    -V, --version      show version

Press ? inside the app for the full key list.
Config: ~/.config/spndl/config.toml   Themes: ~/.config/spndl/themes/*.toml
";

fn main() -> Result<()> {
    let mut demo = false;
    let mut device: Option<String> = None;
    let mut disc_id: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--demo" => demo = true,
            "--disc-id" => {
                disc_id = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("{a} needs a MusicBrainz disc ID"))?,
                )
            }
            "-d" | "--device" => {
                device = Some(
                    args.next()
                        .ok_or_else(|| anyhow::anyhow!("{a} needs a path argument"))?,
                )
            }
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("spndl {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other => {
                eprintln!("spndl: unknown argument `{other}` (try --help)");
                std::process::exit(2);
            }
        }
    }

    // --disc-id: build the demo disc from a real MusicBrainz disc ID. Done before
    // the terminal is taken over so a failure prints a plain error.
    if let Some(id) = &disc_id {
        if !demo {
            eprintln!("spndl: --disc-id only works together with --demo (try --help)");
            std::process::exit(2);
        }
        eprintln!("spndl: fetching disc {id} from MusicBrainz…");
        demo::set_real_disc(demo::fetch_real_disc(id)?);
    }

    // Create a commented default config on first run, then read it. A failure
    // here is shown in the status line and never stops the player.
    let config_path = config::Config::path();
    let mut startup_note = None;
    if let Some(p) = &config_path {
        if let Err(e) = config::Config::ensure_file(p) {
            eprintln!("spndl: could not create {}: {e:#}", p.display());
            startup_note = Some(format!("⚠ config not created: {e:#}"));
        }
    }
    let cfg = config::Config::load();
    // -d is a one-off choice: it is passed on separately and never saved.
    let device = device.unwrap_or_else(|| cfg.device.clone());

    let terminal = ratatui::init();
    // Kitty images outlive the process unless deleted: the panic hook does it
    // before ratatui's own hook restores the terminal.
    let restore_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        ui::kitty::emergency_cleanup();
        restore_hook(info);
    }));
    // Raw mode is on and the event loop has not started, so the terminal's
    // answer to the kitty query cannot reach crossterm's reader.
    let detection = ui::kitty::detect();
    let result = app::App::new(cfg, device, demo, config_path)
        .with_status(startup_note)
        .with_kitty(detection)
        .run(terminal);
    ratatui::restore();
    result
}
