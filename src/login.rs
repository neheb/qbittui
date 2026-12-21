//! Asking for the username and password on the terminal when they aren't configured.

use crate::api::{Client, LoginRejected, Tls};
use anyhow::{Result, bail};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::io::{IsTerminal, Write};

/// Below the 5 failures after which qBittorrent bans the address by default.
const ATTEMPTS: usize = 3;

/// Set up the client, asking for what's missing if there is someone to ask.
pub fn connect(
    url: &str,
    username: Option<String>,
    password: Option<String>,
    tls: &Tls,
) -> Result<Client> {
    let user = username.as_deref().unwrap_or("admin");
    if password.is_some() || !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Client::new(url, user, &password.unwrap_or_default(), tls);
    }
    let shown = crate::api::without_credentials(url);
    connect_asking(url, user, tls, || {
        let user = match &username {
            Some(name) => name.clone(),
            None => ask_username(&shown)?,
        };
        let password = ask_password(&format!("Password for {user} at {shown}: "))?;
        Ok((user, password))
    })
}

/// `ask` for the username and password, unless the server lets us in without, and again if they
/// are wrong. Other problems are left for the UI, which shows them and keeps trying.
fn connect_asking(
    url: &str,
    default_user: &str,
    tls: &Tls,
    mut ask: impl FnMut() -> Result<(String, String)>,
) -> Result<Client> {
    let client = Client::new(url, default_user, "", tls)?;
    let login_needed = client.login_needed();
    if let Ok(false) = login_needed {
        return Ok(client);
    }
    for _ in 0..ATTEMPTS {
        let (user, password) = ask()?;
        let mut client = Client::new(url, &user, &password, tls)?;
        if login_needed.is_err() {
            return Ok(client);
        }
        match client.login() {
            Err(e) if e.is::<LoginRejected>() => eprintln!("{e:#}"),
            _ => return Ok(client),
        }
    }
    bail!("giving up after {ATTEMPTS} failed logins")
}

fn ask_username(url: &str) -> Result<String> {
    eprint!("Username for {url} [admin]: ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        bail!("cancelled");
    }
    let name = line.trim();
    Ok(if name.is_empty() { "admin" } else { name }.to_string())
}

/// Turns raw mode off again however the prompt ends.
struct RawMode;

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        eprintln!();
    }
}

fn ask_password(prompt: &str) -> Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let _raw = RawMode;
    crossterm::terminal::enable_raw_mode()?;
    let mut text = String::new();
    loop {
        if let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            match edit(&mut text, key) {
                Step::More => {}
                Step::Done => return Ok(text),
                Step::Cancel => bail!("cancelled"),
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    More,
    Done,
    Cancel,
}

fn edit(text: &mut String, key: KeyEvent) -> Step {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Enter => return Step::Done,
        KeyCode::Esc => return Step::Cancel,
        KeyCode::Char('c' | 'd') if ctrl && !alt => return Step::Cancel,
        KeyCode::Char('u') if ctrl && !alt => text.clear(),
        KeyCode::Backspace => {
            text.pop();
        }
        // Both together are AltGr on Windows, which types characters such as @.
        KeyCode::Char(c) if ctrl == alt => text.push(c),
        _ => {}
    }
    Step::More
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::serve;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Connect to a WebUI that refuses the first `refusals` logins. Returns the result and how
    /// often it asked.
    fn connect_to(refusals: usize, bypass: bool) -> (Result<Client>, usize) {
        let _ = crate::tls::crypto_provider().install_default();
        let logins = AtomicUsize::new(0);
        let (base, _rx) = serve(None, move |_, path| match path {
            "/api/v2/auth/login" if logins.fetch_add(1, Ordering::Relaxed) < refusals => {
                (200, "Fails.")
            }
            "/api/v2/auth/login" => (200, "Ok."),
            _ if bypass || logins.load(Ordering::Relaxed) > refusals => (200, "2.11.4"),
            _ => (403, "Forbidden"),
        });
        asking(&base)
    }

    fn asking(base: &str) -> (Result<Client>, usize) {
        let mut asked = 0;
        let result = connect_asking(base, "admin", &Tls::default(), || {
            asked += 1;
            Ok(("me".into(), "pw".into()))
        });
        (result, asked)
    }

    #[test]
    fn asks_until_the_login_works() {
        let (result, asked) = connect_to(0, false);
        assert!(result.is_ok() && asked == 1);
        let (result, asked) = connect_to(2, false);
        assert!(result.is_ok() && asked == 3);
        let (result, asked) = connect_to(9, false);
        assert!(result.is_err() && asked == ATTEMPTS);
    }

    #[test]
    fn does_not_ask_when_no_login_is_needed() {
        let (result, asked) = connect_to(9, true);
        assert!(result.is_ok() && asked == 0);
    }

    #[test]
    fn an_unreachable_server_is_left_to_the_ui() {
        let _ = crate::tls::crypto_provider().install_default();
        let base = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let (result, asked) = asking(&base);
        assert!(result.is_ok() && asked == 1);
    }

    #[test]
    fn password_editing() {
        let mut text = String::new();
        let mut press = |c, m| (edit(&mut text, KeyEvent::new(c, m)), text.clone());
        let (none, ctrl) = (KeyModifiers::NONE, KeyModifiers::CONTROL);
        press(KeyCode::Char('x'), none);
        assert_eq!(press(KeyCode::Char('u'), ctrl), (Step::More, "".into()));
        press(KeyCode::Char('a'), none);
        press(KeyCode::Char('B'), KeyModifiers::SHIFT);
        press(KeyCode::Char('@'), ctrl | KeyModifiers::ALT);
        press(KeyCode::Char('z'), none);
        press(KeyCode::Char('w'), ctrl);
        press(KeyCode::Backspace, none);
        assert_eq!(press(KeyCode::Enter, none), (Step::Done, "aB@".into()));
        assert_eq!(press(KeyCode::Char('c'), ctrl).0, Step::Cancel);
    }
}
