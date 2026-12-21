//! Minimal client for the qBittorrent WebUI API (v2).

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::blocking::{Client as Http, RequestBuilder, Response, multipart};
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Torrent {
    pub hash: String,
    pub name: String,
    pub size: i64,
    pub progress: f64,
    pub dlspeed: i64,
    pub upspeed: i64,
    pub num_seeds: i64,
    pub num_complete: i64,
    pub num_leechs: i64,
    pub num_incomplete: i64,
    pub ratio: f64,
    pub eta: i64,
    pub state: String,
    pub category: String,
    pub tags: String,
    pub added_on: i64,
    pub save_path: String,
    /// Where incomplete files are kept, if that's a separate directory (qBittorrent >= 4.4).
    pub download_path: String,
    pub tracker: String,
    pub downloaded: i64,
    pub uploaded: i64,
    pub amount_left: i64,
}

impl Torrent {
    pub fn is_paused(&self) -> bool {
        self.state.starts_with("paused") || self.state.starts_with("stopped")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Transfer {
    pub dl_info_speed: i64,
    pub up_info_speed: i64,
    pub dl_info_data: i64,
    pub up_info_data: i64,
    pub dht_nodes: i64,
    pub connection_status: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct CategoryInfo {
    pub name: String,
    /// Empty, relative (to the default save path) or absolute.
    #[serde(rename = "savePath")]
    pub save_path: String,
}

/// The few qBittorrent preferences the add dialog needs.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub save_path: String,
    /// New torrents use Automatic Torrent Management, which saves into the category's path.
    pub auto_tmm_enabled: bool,
}

/// One file inside a torrent, from `torrents/files`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TorrentFile {
    pub name: String,
    pub size: i64,
    pub progress: f64,
    /// 0 = do not download, 1 = normal, 6 = high, 7 = maximal.
    pub priority: i64,
}

/// A torrent to add: magnet link, URL or local .torrent file, plus where it goes.
#[cfg_attr(test, derive(Debug, PartialEq))]
pub struct NewTorrent {
    pub source: String,
    pub category: Option<String>,
    pub save_path: String,
}

/// How to verify the server's HTTPS certificate.
#[derive(Default)]
pub struct Tls {
    /// Extra PEM certificate(s) to trust, e.g. qBittorrent's self-signed WebUI certificate.
    pub ca_cert: Option<std::path::PathBuf>,
    /// Skip certificate verification entirely.
    pub insecure: bool,
}

/// The server refused the login. Trying again with the same credentials can't help, and gets
/// this machine's address banned (after 5 attempts by default).
#[derive(Debug)]
pub struct LoginRejected(String);

impl std::fmt::Display for LoginRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "login failed: {}", self.0)
    }
}

impl std::error::Error for LoginRejected {}

pub struct Client {
    http: Http,
    base: String,
    username: String,
    password: String,
    /// WebUI API >= 2.11 (qBittorrent 5) renamed pause/resume to stop/start.
    stop_start: bool,
}

impl Client {
    pub fn new(base: &str, username: &str, password: &str, tls: &Tls) -> Result<Self> {
        let mut builder = Http::builder()
            .cookie_store(true)
            // A redirect could carry the password to another host, or from HTTPS to HTTP.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10));
        if tls.insecure {
            builder = builder.danger_accept_invalid_certs(true);
        } else if let Some(path) = &tls.ca_cert {
            builder = builder.tls_backend_preconfigured(crate::tls::config_trusting(path)?);
        }
        let http = builder.build().context("setting up the HTTP client")?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            username: username.to_string(),
            password: password.to_string(),
            stop_start: false,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v2/{}", self.base, path)
    }

    /// Whether the server wants a login at all; it can be told not to for local clients. Unlike
    /// a failed login, asking doesn't count towards a ban.
    pub fn login_needed(&self) -> Result<bool> {
        let resp = self.http.get(self.url("app/webapiVersion")).send()?;
        Ok(!resp.status().is_success())
    }

    pub fn login(&mut self) -> Result<()> {
        let resp = self
            .http
            .post(self.url("auth/login"))
            .header("Referer", without_credentials(&self.base))
            .form(&[("username", &self.username), ("password", &self.password)])
            .send()
            .with_context(|| format!("cannot reach {}", without_credentials(&self.base)))?;
        if let Some(to) = redirect_target(&resp) {
            bail!("the server redirects to {to}; use that as the URL");
        }
        let status = resp.status();
        let body = resp.text().unwrap_or_default();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(LoginRejected(http_error(status, &body)).into());
        }
        if !status.is_success() {
            bail!("login failed: {}", http_error(status, &body));
        }
        if body.trim() == "Fails." {
            return Err(LoginRejected("bad username or password".into()).into());
        }

        // Not through `request`, which would log in again, endlessly if the session never sticks.
        let version = checked(self.http.get(self.url("app/webapiVersion")).send()?)?.text()?;
        self.stop_start = version_at_least(version.trim(), (2, 11));
        Ok(())
    }

    /// Send a request, logging in again once if the session has expired.
    fn request(&mut self, build: impl Fn(&Self) -> RequestBuilder) -> Result<Response> {
        let mut resp = build(self).send()?;
        if resp.status() == StatusCode::FORBIDDEN {
            self.login()?;
            resp = build(self).send()?;
        }
        checked(resp)
    }

    fn post_hashes(&mut self, path: &str, hashes: &[String], extra: &[(&str, &str)]) -> Result<()> {
        let joined = hashes.join("|");
        self.request(|c| {
            let mut form = vec![("hashes", joined.as_str())];
            form.extend_from_slice(extra);
            c.http.post(c.url(path)).form(&form)
        })?;
        Ok(())
    }

    pub fn torrents(&mut self) -> Result<Vec<Torrent>> {
        Ok(self
            .request(|c| c.http.get(c.url("torrents/info")))?
            .json()?)
    }

    /// Categories sorted by name. The API returns an object keyed by name.
    pub fn categories(&mut self) -> Result<Vec<CategoryInfo>> {
        let map: std::collections::BTreeMap<String, CategoryInfo> = self
            .request(|c| c.http.get(c.url("torrents/categories")))?
            .json()?;
        Ok(map.into_values().collect())
    }

    pub fn files(&mut self, hash: &str) -> Result<Vec<TorrentFile>> {
        Ok(self
            .request(|c| c.http.get(c.url("torrents/files")).query(&[("hash", hash)]))?
            .json()?)
    }

    /// `ids` are file indices as listed by `files`; priority 0 skips the files.
    pub fn file_prio(&mut self, hash: &str, ids: &[usize], priority: i64) -> Result<()> {
        let ids = ids
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("|");
        let priority = priority.to_string();
        self.request(|c| {
            c.http.post(c.url("torrents/filePrio")).form(&[
                ("hash", hash),
                ("id", &ids),
                ("priority", &priority),
            ])
        })?;
        Ok(())
    }

    pub fn preferences(&mut self) -> Result<Prefs> {
        Ok(self
            .request(|c| c.http.get(c.url("app/preferences")))?
            .json()?)
    }

    pub fn transfer(&mut self) -> Result<Transfer> {
        Ok(self
            .request(|c| c.http.get(c.url("transfer/info")))?
            .json()?)
    }

    pub fn pause(&mut self, hashes: &[String]) -> Result<()> {
        let path = if self.stop_start {
            "torrents/stop"
        } else {
            "torrents/pause"
        };
        self.post_hashes(path, hashes, &[])
    }

    pub fn resume(&mut self, hashes: &[String]) -> Result<()> {
        let path = if self.stop_start {
            "torrents/start"
        } else {
            "torrents/resume"
        };
        self.post_hashes(path, hashes, &[])
    }

    pub fn delete(&mut self, hashes: &[String], delete_files: bool) -> Result<()> {
        let flag = if delete_files { "true" } else { "false" };
        self.post_hashes("torrents/delete", hashes, &[("deleteFiles", flag)])
    }

    /// An empty `category` removes the torrents from their category.
    pub fn set_category(&mut self, hashes: &[String], category: &str) -> Result<()> {
        self.post_hashes("torrents/setCategory", hashes, &[("category", category)])
    }

    pub fn create_category(&mut self, name: &str) -> Result<()> {
        self.request(|c| {
            c.http
                .post(c.url("torrents/createCategory"))
                .form(&[("category", name), ("savePath", "")])
        })?;
        Ok(())
    }

    pub fn tags(&mut self) -> Result<Vec<String>> {
        let mut tags: Vec<String> = self
            .request(|c| c.http.get(c.url("torrents/tags")))?
            .json()?;
        tags.sort_by_key(|t| t.to_lowercase());
        Ok(tags)
    }

    /// qBittorrent creates the tag if it doesn't exist yet.
    pub fn add_tag(&mut self, hashes: &[String], tag: &str) -> Result<()> {
        self.post_hashes("torrents/addTags", hashes, &[("tags", tag)])
    }

    pub fn remove_tag(&mut self, hashes: &[String], tag: &str) -> Result<()> {
        self.post_hashes("torrents/removeTags", hashes, &[("tags", tag)])
    }

    pub fn recheck(&mut self, hashes: &[String]) -> Result<()> {
        self.post_hashes("torrents/recheck", hashes, &[])
    }

    pub fn reannounce(&mut self, hashes: &[String]) -> Result<()> {
        self.post_hashes("torrents/reannounce", hashes, &[])
    }

    pub fn add(&mut self, t: &NewTorrent) -> Result<()> {
        let path = std::path::Path::new(&t.source);
        let file = if path.is_file() {
            let bytes = std::fs::read(path).with_context(|| format!("reading {}", t.source))?;
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            Some((bytes, name))
        } else {
            None
        };
        let resp = self.request(|c| {
            let mut form = match &file {
                Some((bytes, name)) => {
                    #[expect(clippy::expect_used, reason = "constant MIME type always parses")]
                    let part = multipart::Part::bytes(bytes.clone())
                        .file_name(name.clone())
                        .mime_str("application/x-bittorrent")
                        .expect("valid mime");
                    multipart::Form::new().part("torrents", part)
                }
                None => multipart::Form::new().text("urls", t.source.clone()),
            };
            if let Some(cat) = &t.category {
                form = form.text("category", cat.clone());
            }
            if !t.save_path.is_empty() {
                form = form.text("savepath", t.save_path.clone());
            }
            c.http.post(c.url("torrents/add")).multipart(form)
        })?;
        // Reported with status 200.
        if resp.text()?.trim() == "Fails." {
            bail!("Not added: the torrent is invalid or already there");
        }
        Ok(())
    }
}

fn version_at_least(version: &str, (major, minor): (u32, u32)) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let v = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    v >= (major, minor)
}

/// `url` without the `user:password@` it may contain, for display.
pub fn without_credentials(url: &str) -> String {
    let start = url.find("://").map_or(0, |i| i + 3);
    let end = url[start..].find('/').map_or(url.len(), |i| start + i);
    match url[start..end].rfind('@') {
        Some(at) => format!("{}{}", &url[..start], &url[start + at + 1..]),
        None => url.to_string(),
    }
}

/// Where a redirect response points, cut down to the WebUI's address.
fn redirect_target(resp: &Response) -> Option<String> {
    if !resp.status().is_redirection() {
        return None;
    }
    let location = resp.headers().get("Location")?.to_str().ok()?;
    // It may be relative to the address we asked for.
    let full = resp.url().join(location).ok()?;
    let base = full.as_str().split("/api/v2/").next()?;
    Some(without_credentials(base))
}

fn checked(resp: Response) -> Result<Response> {
    let status = resp.status();
    if !status.is_success() {
        bail!(http_error(status, &resp.text().unwrap_or_default()));
    }
    Ok(resp)
}

/// The status and the first line of qBittorrent's explanation, if any. HTML error pages, which
/// come from proxies, are left out.
fn http_error(status: StatusCode, body: &str) -> String {
    let line = body.trim().lines().next().unwrap_or_default();
    if line.is_empty() || line.starts_with('<') {
        return format!("HTTP {status}");
    }
    let line: String = line.chars().take(200).collect();
    format!("HTTP {status}: {line}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Seen, serve};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::Receiver;

    pub(crate) fn client(base: &str, tls: &Tls) -> Client {
        let _ = crate::tls::crypto_provider().install_default();
        // A trailing slash on the URL must not double up in request paths.
        Client::new(&format!("{base}/"), "admin", "s3cret&x", tls).unwrap()
    }

    /// A WebUI that accepts any login and reports `version` as its API version.
    fn webui(version: &'static str) -> (String, Receiver<Seen>) {
        serve(None, move |_, path| match path {
            "/api/v2/auth/login" => (200, "Ok."),
            "/api/v2/app/webapiVersion" => (200, version),
            _ => (200, ""),
        })
    }

    fn requests(rx: &Receiver<Seen>) -> Vec<String> {
        rx.try_iter()
            .map(|(method, path, body)| format!("{method} {path} {body}").trim_end().to_string())
            .collect()
    }

    #[test]
    fn qbittorrent_5_uses_stop_and_start() {
        let (base, rx) = webui("2.11.4");
        let mut c = client(&base, &Tls::default());
        c.login().unwrap();
        c.pause(&["a".into(), "b".into()]).unwrap();
        c.resume(&["a".into()]).unwrap();
        assert_eq!(
            requests(&rx),
            [
                "POST /api/v2/auth/login username=admin&password=s3cret%26x",
                "GET /api/v2/app/webapiVersion",
                "POST /api/v2/torrents/stop hashes=a%7Cb",
                "POST /api/v2/torrents/start hashes=a",
            ]
        );
    }

    #[test]
    fn qbittorrent_4_uses_pause_and_resume() {
        let (base, rx) = webui("2.8.19");
        let mut c = client(&base, &Tls::default());
        c.login().unwrap();
        c.pause(&["a".into()]).unwrap();
        c.resume(&["a".into()]).unwrap();
        let reqs = requests(&rx);
        assert_eq!(
            reqs[2..],
            [
                "POST /api/v2/torrents/pause hashes=a",
                "POST /api/v2/torrents/resume hashes=a"
            ]
        );
    }

    #[test]
    fn torrent_actions_send_their_parameters() {
        let (base, rx) = webui("2.11.4");
        let mut c = client(&base, &Tls::default());
        let h = ["a".to_string()];
        c.delete(&h, true).unwrap();
        c.set_category(&h, "TV").unwrap();
        c.create_category("New Cat").unwrap();
        c.add_tag(&h, "hd").unwrap();
        c.remove_tag(&h, "hd").unwrap();
        c.file_prio("a", &[0, 2], 6).unwrap();
        c.recheck(&h).unwrap();
        c.reannounce(&h).unwrap();
        assert_eq!(
            requests(&rx),
            [
                "POST /api/v2/torrents/delete hashes=a&deleteFiles=true",
                "POST /api/v2/torrents/setCategory hashes=a&category=TV",
                "POST /api/v2/torrents/createCategory category=New+Cat&savePath=",
                "POST /api/v2/torrents/addTags hashes=a&tags=hd",
                "POST /api/v2/torrents/removeTags hashes=a&tags=hd",
                "POST /api/v2/torrents/filePrio hash=a&id=0%7C2&priority=6",
                "POST /api/v2/torrents/recheck hashes=a",
                "POST /api/v2/torrents/reannounce hashes=a",
            ]
        );
    }

    #[test]
    fn adding_a_magnet_sends_urls_and_options() {
        let (base, rx) = webui("2.11.4");
        let mut c = client(&base, &Tls::default());
        c.add(&NewTorrent {
            source: "magnet:?xt=urn:btih:abc".into(),
            category: Some("TV".into()),
            save_path: "/srv/tv".into(),
        })
        .unwrap();
        let (method, path, body) = rx.try_recv().unwrap();
        assert_eq!(
            (method.as_str(), path.as_str()),
            ("POST", "/api/v2/torrents/add")
        );
        for part in [
            "name=\"urls\"\r\n\r\nmagnet:?xt=urn:btih:abc\r\n",
            "name=\"category\"\r\n\r\nTV\r\n",
            "name=\"savepath\"\r\n\r\n/srv/tv\r\n",
        ] {
            assert!(body.contains(part), "{part:?} missing from {body}");
        }
    }

    #[test]
    fn adding_a_file_uploads_it() {
        let dir = crate::testutil::TempDir::new("upload");
        let path = dir.path().join("x.torrent");
        std::fs::write(&path, "d8:announce0:e").unwrap();
        let (base, rx) = webui("2.11.4");
        let mut c = client(&base, &Tls::default());
        c.add(&NewTorrent {
            source: path.display().to_string(),
            category: None,
            save_path: String::new(),
        })
        .unwrap();
        let (_, _, body) = rx.try_recv().unwrap();
        assert!(body.contains("name=\"torrents\"; filename=\"x.torrent\""));
        assert!(body.contains("Content-Type: application/x-bittorrent\r\n\r\nd8:announce0:e"));
        assert!(!body.contains("category") && !body.contains("savepath"));
    }

    #[test]
    fn a_torrent_that_was_not_added_is_an_error() {
        let (base, _rx) = serve(None, |_, _| (200, "Fails."));
        let err = client(&base, &Tls::default())
            .add(&NewTorrent {
                source: "magnet:?xt=urn:btih:abc".into(),
                category: None,
                save_path: String::new(),
            })
            .unwrap_err();
        assert!(err.to_string().starts_with("Not added"), "{err}");
    }

    #[test]
    fn redirects_are_not_followed() {
        let (base, rx) = serve(None, |_, _| (307, "https://u:p@nas/qbt/api/v2/auth/login"));
        let err = client(&base, &Tls::default()).login().unwrap_err();
        assert_eq!(
            err.to_string(),
            "the server redirects to https://nas/qbt; use that as the URL"
        );
        assert_eq!(rx.try_iter().count(), 1);

        let (base, _rx) = serve(None, |_, _| (302, "/qbt/api/v2/auth/login"));
        let err = client(&base, &Tls::default()).login().unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("the server redirects to {base}/qbt; use that as the URL")
        );
    }

    #[test]
    fn credentials_in_urls_are_hidden() {
        for (url, shown) in [
            ("http://nas:8080", "http://nas:8080"),
            ("https://me:p@ss@nas/x@y", "https://nas/x@y"),
            ("me:pw@nas", "nas"),
        ] {
            assert_eq!(without_credentials(url), shown);
        }
    }

    #[test]
    fn bad_credentials_are_reported() {
        let (base, _rx) = serve(None, |_, _| (200, "Fails."));
        let err = client(&base, &Tls::default()).login().unwrap_err();
        assert_eq!(err.to_string(), "login failed: bad username or password");

        let (base, _rx) = serve(None, |_, _| (403, "banned"));
        let err = client(&base, &Tls::default()).login().unwrap_err();
        assert_eq!(err.to_string(), "login failed: HTTP 403 Forbidden: banned");
        assert!(err.is::<LoginRejected>());

        let (base, _rx) = serve(None, |_, _| (502, "<html>"));
        let err = client(&base, &Tls::default()).login().unwrap_err();
        assert_eq!(err.to_string(), "login failed: HTTP 502 Bad Gateway");
        assert!(!err.is::<LoginRejected>(), "worth retrying");
    }

    #[test]
    fn an_expired_session_logs_in_again() {
        let calls = AtomicUsize::new(0);
        let (base, rx) = serve(None, move |_, path| match path {
            "/api/v2/torrents/info" if calls.fetch_add(1, Ordering::Relaxed) == 0 => (403, ""),
            "/api/v2/torrents/info" => (
                200,
                r#"[{"hash":"h1","name":"One","state":"stoppedDL","size":5,"future_field":[1]}]"#,
            ),
            "/api/v2/auth/login" => (200, "Ok."),
            "/api/v2/app/webapiVersion" => (200, "2.11.4"),
            _ => (404, ""),
        });
        let mut c = client(&base, &Tls::default());
        let torrents = c.torrents().unwrap();
        assert_eq!(torrents.len(), 1);
        assert_eq!((torrents[0].name.as_str(), torrents[0].size), ("One", 5));
        assert!(torrents[0].is_paused());
        assert_eq!(torrents[0].ratio, 0.0, "missing fields default");
        let paths: Vec<String> = rx.try_iter().map(|(_, path, _)| path).collect();
        assert_eq!(
            paths,
            [
                "/api/v2/torrents/info",
                "/api/v2/auth/login",
                "/api/v2/app/webapiVersion",
                "/api/v2/torrents/info"
            ]
        );
    }

    #[test]
    fn a_session_that_never_sticks_is_an_error() {
        let (base, _rx) = serve(None, |_, path| match path {
            "/api/v2/auth/login" => (200, "Ok."),
            _ => (403, "Forbidden"),
        });
        let err = client(&base, &Tls::default()).torrents().unwrap_err();
        assert_eq!(err.to_string(), "HTTP 403 Forbidden: Forbidden");
    }

    #[test]
    fn other_http_errors_are_reported() {
        let (base, _rx) = serve(None, |_, _| (500, ""));
        let err = client(&base, &Tls::default()).transfer().unwrap_err();
        assert_eq!(err.to_string(), "HTTP 500 Internal Server Error");

        let (base, _rx) = serve(None, |_, _| (409, "Incorrect category name\nmore"));
        let err = client(&base, &Tls::default()).transfer().unwrap_err();
        assert_eq!(
            err.to_string(),
            "HTTP 409 Conflict: Incorrect category name"
        );
    }

    #[test]
    fn categories_and_tags_come_back_sorted() {
        let (base, _rx) = serve(None, |_, path| match path {
            "/api/v2/torrents/categories" => (
                200,
                r#"{"tv":{"name":"tv","savePath":"/tv"},"Movies":{"name":"Movies","savePath":""}}"#,
            ),
            "/api/v2/torrents/tags" => (200, r#"["b","A","c"]"#),
            _ => (404, ""),
        });
        let mut c = client(&base, &Tls::default());
        let cats = c.categories().unwrap();
        let cats: Vec<_> = cats
            .iter()
            .map(|c| (c.name.as_str(), c.save_path.as_str()))
            .collect();
        assert_eq!(cats, [("Movies", ""), ("tv", "/tv")]);
        assert_eq!(c.tags().unwrap(), ["A", "b", "c"]);
    }

    #[test]
    fn version_comparison() {
        assert!(version_at_least("2.11.4", (2, 11)));
        assert!(version_at_least("3.0", (2, 11)));
        assert!(!version_at_least("2.10.9", (2, 11)));
        assert!(!version_at_least("2", (2, 11)));
        assert!(!version_at_least("", (2, 11)));
    }
}
