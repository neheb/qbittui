//! Background thread that owns the HTTP client so the UI never blocks on the network.

use crate::api::{
    CategoryInfo, Client, LoginRejected, NewTorrent, Prefs, Torrent, TorrentFile, Transfer,
};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

#[cfg_attr(test, derive(Debug, PartialEq))]
pub enum Cmd {
    Refresh,
    /// Re-read preferences (default save path may have changed).
    Prefs,
    Pause(Vec<String>),
    Resume(Vec<String>),
    Delete(Vec<String>, bool),
    Recheck(Vec<String>),
    Reannounce(Vec<String>),
    Add(NewTorrent),
    /// Hashes, category (empty = none), and whether it must be created first.
    SetCategory(Vec<String>, String, bool),
    /// Hashes, tag, and whether to add (true) or remove it.
    Tag(Vec<String>, String, bool),
    /// Also poll this torrent's file list on every refresh (None stops).
    Files(Option<String>),
    /// Torrent hash, file indices, and priority (0 = don't download).
    FilePrio(String, Vec<usize>, i64),
    /// Open the first of these local paths that exists.
    Open(Vec<PathBuf>),
}

impl Cmd {
    /// Whether this changes something, so the user must hear if it didn't happen.
    fn is_action(&self) -> bool {
        !matches!(
            self,
            Cmd::Refresh | Cmd::Prefs | Cmd::Files(_) | Cmd::Open(_)
        )
    }
}

#[cfg_attr(test, derive(Debug))]
pub enum Msg {
    /// Torrents, transfer stats, categories, tag names.
    Data(Vec<Torrent>, Transfer, Vec<CategoryInfo>, Vec<String>),
    Prefs(Prefs),
    /// Torrent hash and its files.
    Files(String, Vec<TorrentFile>),
    Info(String),
    /// Something the user asked for failed; says nothing about the connection.
    Failed(String),
    /// The server can't be used: unreachable, or it refused the login.
    Error(String),
}

pub fn run(mut client: Client, interval: Duration, rx: Receiver<Cmd>, tx: Sender<Msg>) {
    let mut logged_in = false;
    // The server refused our login. Only an explicit refresh tries again; see `LoginRejected`.
    let mut rejected = false;
    let mut files_hash: Option<String> = None;
    loop {
        let cmd = match rx.recv_timeout(interval) {
            Ok(cmd) => Some(cmd),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };

        // On its own thread: a stale network mount or the opener itself can block for long.
        if let Some(Cmd::Open(paths)) = cmd {
            let tx = tx.clone();
            std::thread::spawn(move || {
                if let Err(e) = crate::open::open_first(&paths) {
                    let _ = tx.send(Msg::Failed(format!("{e:#}")));
                }
            });
            continue;
        }

        // Remembered even while logged out, so the list loads once we're back.
        if let Some(Cmd::Files(h)) = &cmd {
            files_hash = h.clone();
        }

        if !logged_in {
            let action = cmd.as_ref().is_some_and(Cmd::is_action);
            if rejected && !matches!(cmd, Some(Cmd::Refresh)) {
                if action {
                    let _ = tx.send(Msg::Failed("Not done: not logged in".into()));
                }
                continue;
            }
            match client.login() {
                Ok(()) => {
                    logged_in = true;
                    rejected = false;
                    if let Ok(p) = client.preferences() {
                        let _ = tx.send(Msg::Prefs(p));
                    }
                }
                Err(e) => {
                    rejected = is_rejection(&e);
                    // Not kept for later: by then the user may not want it any more.
                    if action {
                        let _ = tx.send(Msg::Failed(format!("Not done: {e:#}")));
                    }
                    let _ = tx.send(Msg::Error(connection_error(&e)));
                    continue;
                }
            }
        }

        if let Some(cmd) = cmd {
            let result = match cmd {
                Cmd::Refresh | Cmd::Files(_) | Cmd::Open(_) => Ok(None),
                Cmd::Prefs => client.preferences().map(|p| {
                    let _ = tx.send(Msg::Prefs(p));
                    None
                }),
                Cmd::Pause(h) => client.pause(&h).map(|_| Some(format!("Paused {}", n(&h)))),
                Cmd::Resume(h) => client
                    .resume(&h)
                    .map(|_| Some(format!("Resumed {}", n(&h)))),
                Cmd::Delete(h, files) => client.delete(&h, files).map(|_| {
                    let what = if files { " (with data)" } else { "" };
                    Some(format!("Deleted {}{what}", n(&h)))
                }),
                Cmd::Recheck(h) => client
                    .recheck(&h)
                    .map(|_| Some(format!("Rechecking {}", n(&h)))),
                Cmd::Reannounce(h) => client
                    .reannounce(&h)
                    .map(|_| Some(format!("Reannounced {}", n(&h)))),
                Cmd::SetCategory(h, cat, create) => (|| {
                    if create {
                        client.create_category(&cat)?;
                    }
                    client.set_category(&h, &cat)?;
                    Ok(Some(if cat.is_empty() {
                        format!("Removed category from {}", n(&h))
                    } else {
                        format!("Moved {} to {cat}", n(&h))
                    }))
                })(),
                Cmd::Tag(h, tag, true) => client
                    .add_tag(&h, &tag)
                    .map(|_| Some(format!("Tagged {} with {tag}", n(&h)))),
                Cmd::Tag(h, tag, false) => client
                    .remove_tag(&h, &tag)
                    .map(|_| Some(format!("Removed tag {tag} from {}", n(&h)))),
                Cmd::FilePrio(h, ids, prio) => client.file_prio(&h, &ids, prio).map(|_| None),
                Cmd::Add(t) => client.add(&t).map(|_| Some("Torrent added".to_string())),
            };
            match result {
                Ok(Some(info)) => {
                    let _ = tx.send(Msg::Info(info));
                }
                Ok(None) => {}
                // Whether the connection is at fault shows in the refresh below.
                Err(e) => {
                    let _ = tx.send(Msg::Failed(format!("{e:#}")));
                    if is_rejection(&e) {
                        (logged_in, rejected) = (false, true);
                        let _ = tx.send(Msg::Error(connection_error(&e)));
                        continue;
                    }
                }
            }
        }

        let mut fetch = || -> anyhow::Result<_> {
            Ok((
                client.torrents()?,
                client.transfer()?,
                client.categories()?,
                client.tags()?,
            ))
        };
        let (torrents, transfer, categories, tags) = match fetch() {
            Ok(data) => data,
            Err(e) => {
                if is_rejection(&e) {
                    (logged_in, rejected) = (false, true);
                }
                let _ = tx.send(Msg::Error(connection_error(&e)));
                continue;
            }
        };
        // A torrent that is gone has no files to ask for; the UI closes its file list.
        let files_of = files_hash
            .clone()
            .filter(|h| torrents.iter().any(|t| &t.hash == h));
        if tx
            .send(Msg::Data(torrents, transfer, categories, tags))
            .is_err()
        {
            return;
        }
        if let Some(h) = files_of {
            let msg = match client.files(&h) {
                Ok(files) => Msg::Files(h, files),
                Err(e) if is_rejection(&e) => {
                    (logged_in, rejected) = (false, true);
                    Msg::Error(connection_error(&e))
                }
                Err(e) => Msg::Failed(format!("Can't list files: {e:#}")),
            };
            let _ = tx.send(msg);
        }
    }
}

fn is_rejection(e: &anyhow::Error) -> bool {
    e.is::<LoginRejected>()
}

fn connection_error(e: &anyhow::Error) -> String {
    let hint = if is_rejection(e) {
        " (r: try again)"
    } else {
        ""
    };
    format!("{e:#}{hint}")
}

fn n(hashes: &[String]) -> String {
    match hashes.len() {
        1 => "1 torrent".into(),
        k => format!("{k} torrents"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Tls;
    use crate::testutil::{Seen, serve};
    use std::assert_matches;
    use std::sync::mpsc::channel;

    /// A worker talking to `base`, refreshing on its own every `interval` ms.
    fn start(base: &str, interval: u64) -> (Sender<Cmd>, Receiver<Msg>) {
        let _ = crate::tls::crypto_provider().install_default();
        let client = Client::new(base, "admin", "pw", &Tls::default()).unwrap();
        let (cmd_tx, cmd_rx) = channel();
        let (msg_tx, msg_rx) = channel();
        std::thread::spawn(move || run(client, Duration::from_millis(interval), cmd_rx, msg_tx));
        (cmd_tx, msg_rx)
    }

    const NEVER: u64 = 3_600_000;

    /// A working WebUI with torrent "a", except where `special` answers.
    fn webui(
        special: impl Fn(&str) -> Option<(u16, &'static str)> + Send + 'static,
    ) -> (String, Receiver<Seen>) {
        serve(None, move |_, path| {
            special(path).unwrap_or(match path {
                "/api/v2/auth/login" => (200, "Ok."),
                "/api/v2/app/webapiVersion" => (200, "2.11.4"),
                "/api/v2/torrents/info" => (200, r#"[{"hash":"a"}]"#),
                "/api/v2/torrents/tags" => (200, "[]"),
                _ => (200, "{}"),
            })
        })
    }

    fn next(rx: &Receiver<Msg>) -> Msg {
        rx.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    fn count(rx: &Receiver<Seen>, path: &str) -> usize {
        rx.try_iter().filter(|(_, p, _)| p.contains(path)).count()
    }

    #[test]
    fn a_rejected_login_is_only_retried_on_request() {
        let (base, seen) = serve(None, |_, _| (200, "Fails."));
        let (tx, rx) = start(&base, 5);
        tx.send(Cmd::Refresh).unwrap();
        assert_matches!(next(&rx), Msg::Error(e) if e.contains("bad username or password"));
        std::thread::sleep(Duration::from_millis(200));
        tx.send(Cmd::Pause(vec!["a".into()])).unwrap();
        assert_matches!(next(&rx), Msg::Failed(e) if e.starts_with("Not done"));
        assert_eq!(count(&seen, "auth/login"), 1);
        tx.send(Cmd::Refresh).unwrap();
        assert_matches!(next(&rx), Msg::Error(_));
        assert_eq!(count(&seen, "auth/login"), 1);
    }

    #[test]
    fn a_login_rejected_mid_session_stops_too() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let expired = std::sync::Arc::new(AtomicBool::new(false));
        let flag = expired.clone();
        let (base, seen) = webui(move |_| flag.load(Ordering::Relaxed).then_some((403, "banned")));
        let (tx, rx) = start(&base, 5);
        tx.send(Cmd::Refresh).unwrap();
        while !matches!(next(&rx), Msg::Data(..)) {}
        assert_eq!(count(&seen, "auth/login"), 1);
        expired.store(true, Ordering::Relaxed);
        while !matches!(next(&rx), Msg::Error(_)) {}
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(count(&seen, "auth/login"), 1);
    }

    #[test]
    fn an_unreachable_server_is_retried_and_lost_actions_are_reported() {
        let base = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let (tx, rx) = start(&base, 5);
        tx.send(Cmd::Pause(vec!["a".into()])).unwrap();
        while !matches!(next(&rx), Msg::Failed(e) if e.starts_with("Not done: cannot reach")) {}
        assert_matches!(next(&rx), Msg::Error(_));
        assert_matches!(next(&rx), Msg::Error(_));
    }

    #[test]
    fn a_failed_action_is_not_a_connection_error() {
        let (base, _seen) = webui(|p| p.ends_with("setCategory").then_some((409, "No such")));
        let (tx, rx) = start(&base, NEVER);
        tx.send(Cmd::SetCategory(vec!["a".into()], "x".into(), false))
            .unwrap();
        assert_matches!(next(&rx), Msg::Prefs(_));
        assert_matches!(next(&rx), Msg::Failed(e) if e == "HTTP 409 Conflict: No such");
        assert_matches!(next(&rx), Msg::Data(..));
    }

    #[test]
    fn file_list_errors_are_not_connection_errors() {
        let (base, seen) = webui(|p| p.contains("torrents/files").then_some((500, "")));
        let (tx, rx) = start(&base, NEVER);
        tx.send(Cmd::Files(Some("a".into()))).unwrap();
        assert_matches!(next(&rx), Msg::Prefs(_));
        assert_matches!(next(&rx), Msg::Data(..));
        assert_matches!(next(&rx), Msg::Failed(e) if e.starts_with("Can't list files"));
        assert_eq!(count(&seen, "torrents/files"), 1);

        // Not even asked for once the torrent is gone.
        tx.send(Cmd::Files(Some("gone".into()))).unwrap();
        assert_matches!(next(&rx), Msg::Data(..));
        tx.send(Cmd::Refresh).unwrap();
        assert_matches!(next(&rx), Msg::Data(..));
        assert_eq!(count(&seen, "torrents/files"), 0);
    }

    #[test]
    fn torrent_counts() {
        assert_eq!(super::n(&["a".into()]), "1 torrent");
        assert_eq!(super::n(&["a".into(), "b".into()]), "2 torrents");
    }
}
