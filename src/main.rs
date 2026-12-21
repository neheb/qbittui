mod api;
mod app;
mod config;
mod input;
mod login;
mod open;
#[cfg(test)]
mod testutil;
mod tls;
mod ui;
mod worker;

use anyhow::{Result, bail};
use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    KeyEventKind,
};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

/// A terminal UI for qBittorrent's WebUI.
///
/// Settings come from flags, then environment variables, then the config file
/// (~/.config/qbittui/config.toml, or %APPDATA%\qbittui\config.toml on Windows), then
/// built-in defaults.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// WebUI address [default: http://localhost:8080]
    #[arg(short, long, env = "QBT_URL")]
    url: Option<String>,
    /// WebUI username [default: admin, or asked for along with the password]
    #[arg(short = 'U', long, env = "QBT_USERNAME")]
    username: Option<String>,
    /// WebUI password [default: asked for if the server needs one]
    #[arg(short = 'P', long, env = "QBT_PASSWORD", hide_env_values = true)]
    password: Option<String>,
    /// Refresh interval in seconds [default: 2]
    #[arg(short, long)]
    interval: Option<f64>,
    /// Directory the add dialog starts in when picking a .torrent file [default: ~/Downloads/]
    #[arg(short, long, env = "QBT_TORRENT_DIR")]
    torrent_dir: Option<String>,
    /// Disable mouse support (keeps the terminal's own text selection)
    #[arg(long)]
    no_mouse: bool,
    /// Trust this PEM certificate, e.g. qBittorrent's self-signed WebUI certificate
    #[arg(long, env = "QBT_CA_CERT")]
    ca_cert: Option<String>,
    /// Don't verify the HTTPS certificate at all (exposes the password to interception)
    #[arg(long)]
    insecure: bool,
    /// Config file path
    #[arg(short, long, env = "QBITTUI_CONFIG")]
    config: Option<PathBuf>,
}

/// At least a quarter second and at most a day; TOML also allows `inf` and `nan`.
fn refresh_interval(secs: f64) -> Duration {
    Duration::try_from_secs_f64(secs.clamp(0.25, 86_400.0)).unwrap_or(Duration::from_secs(2))
}

/// Handle every message waiting from the worker. Without the worker nothing works any more, so
/// its death (a panic, whose message is already on the terminal) is an error.
fn receive(rx: &mpsc::Receiver<worker::Msg>, app: &mut app::App) -> Result<()> {
    loop {
        match rx.try_recv() {
            Ok(msg) => app.handle_msg(msg),
            Err(mpsc::TryRecvError::Empty) => return Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => bail!("the background worker has stopped"),
        }
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    // reqwest is built without a bundled crypto provider, so install ours.
    let _ = tls::crypto_provider().install_default();
    let cfg = match (&args.config, config::default_path()) {
        (Some(path), _) => config::load(path, true)?,
        (None, Some(path)) => config::load(&path, false)?,
        (None, None) => config::Config::default(),
    };

    let url = args
        .url
        .or(cfg.url)
        .unwrap_or_else(|| "http://localhost:8080".into());
    let username = args.username.or(cfg.username);
    let password = match (args.password.or(cfg.password), cfg.password_command) {
        (Some(p), _) => Some(p),
        (None, Some(cmd)) => Some(config::run_password_command(&cmd)?),
        (None, None) => None,
    };
    let interval = args.interval.or(cfg.interval).unwrap_or(2.0);
    let torrent_dir = args
        .torrent_dir
        .or(cfg.torrent_dir)
        .unwrap_or_else(|| "~/Downloads/".into());
    let mouse = !args.no_mouse && cfg.mouse.unwrap_or(true);

    let tls = api::Tls {
        ca_cert: args
            .ca_cert
            .or(cfg.ca_cert)
            .map(|p| PathBuf::from(app::expand_tilde(&p))),
        insecure: args.insecure || cfg.insecure.unwrap_or(false),
    };
    let client = login::connect(&url, username, password, &tls)?;
    let interval = refresh_interval(interval);

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (msg_tx, msg_rx) = mpsc::channel();
    std::thread::spawn(move || worker::run(client, interval, cmd_rx, msg_tx));
    cmd_tx.send(worker::Cmd::Refresh)?;

    let mut app = app::App::new(
        api::without_credentials(&url),
        torrent_dir,
        cfg.path_map,
        cmd_tx,
    );
    let mut terminal = ratatui::init();
    // Optional extras: older Windows consoles reject them, which shouldn't stop the UI.
    let _ = crossterm::execute!(std::io::stdout(), EnableBracketedPaste);
    if mouse {
        let _ = crossterm::execute!(std::io::stdout(), EnableMouseCapture);
    }
    let result = (|| -> Result<()> {
        while !app.quit {
            receive(&msg_rx, &mut app)?;
            terminal.draw(|f| ui::draw(f, &mut app))?;
            for ev in input::read(Duration::from_millis(100))? {
                match ev {
                    Event::Key(key) if key.kind == KeyEventKind::Press => app.handle_key(key),
                    Event::Mouse(ev) => app.handle_mouse(ev),
                    Event::Paste(text) => app.handle_paste(&text),
                    _ => {}
                }
            }
        }
        Ok(())
    })();
    if mouse {
        let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    }
    let _ = crossterm::execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_interval_is_usable() {
        let secs = |s| refresh_interval(s).as_secs_f64();
        assert_eq!(secs(5.0), 5.0);
        assert_eq!(secs(-1.0), 0.25);
        assert_eq!(secs(f64::INFINITY), 86_400.0);
        assert_eq!(secs(f64::NAN), 2.0);
    }

    #[test]
    fn a_dead_worker_is_an_error() {
        let (mut app, _cmds) = app::tests::sample();
        let (tx, rx) = mpsc::channel();
        tx.send(worker::Msg::Info("last words".into())).unwrap();
        receive(&rx, &mut app).unwrap();
        assert!(app.status.is_some());
        drop(tx);
        assert!(receive(&rx, &mut app).is_err());
    }
}
