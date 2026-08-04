mod app;
mod cd;
mod config;
mod demo;
mod meta;
mod mpris;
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
    -d, --device PATH  CD device (default: /dev/sr0, or `device` in config)
    -h, --help         show this help
    -V, --version      show version

Press ? inside the app for the full key list.
Config: ~/.config/spndl/config.toml   Themes: ~/.config/spndl/themes/*.toml
";

fn main() -> Result<()> {
    let mut demo = false;
    let mut device: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--demo" => demo = true,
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

    let cfg = config::Config::load();
    let device = device.unwrap_or_else(|| cfg.device.clone());

    let terminal = ratatui::init();
    let result = app::App::new(cfg, device, demo).run(terminal);
    ratatui::restore();
    result
}
