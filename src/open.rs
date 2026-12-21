//! Opening downloaded files with the desktop's default application, translating the server's
//! paths to where the same files are mounted on this machine.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Command, Stdio};

/// Server directory -> local directory.
pub type PathMap = BTreeMap<String, String>;

/// Where `file` (relative, `/`-separated) in the server's directory `dir` is on this machine.
/// The longest matching `map` entry wins; without one the server's path is used as it is.
/// None if that isn't an absolute path here, or not one the server should get to choose.
pub fn local_path(map: &PathMap, dir: &str, file: &str) -> Option<PathBuf> {
    if dir.is_empty() {
        return None;
    }
    // Windows servers use either separator and ignore case. Elsewhere a backslash is an
    // ordinary character.
    let windows = !dir.starts_with('/');
    let normal = |s: &str| {
        if windows {
            s.replace('\\', "/")
        } else {
            s.to_string()
        }
    };
    let full = normal(&format!("{}/{file}", normal(dir).trim_end_matches('/')));
    if full.split('/').any(|part| part == "..") {
        return None;
    }
    let mapped = map
        .iter()
        .filter_map(|(remote, local)| {
            let remote = normal(remote);
            let (start, rest) = full.split_at_checked(remote.trim_end_matches('/').len())?;
            let same = if windows {
                remote.trim_end_matches('/').eq_ignore_ascii_case(start)
            } else {
                remote.trim_end_matches('/') == start
            };
            // Whole components only: /downloads must not match /downloads2.
            (same && rest.starts_with('/')).then_some((rest, local))
        })
        .min_by_key(|(rest, _)| rest.len());
    let path: PathBuf = match mapped {
        Some((rest, local)) => {
            // On Windows these would lead out of the directory, even to another host.
            if cfg!(windows) && rest.contains(['\\', ':']) {
                return None;
            }
            let mut path = PathBuf::from(crate::app::expand_tilde(local));
            path.extend(rest.split('/').filter(|s| !s.is_empty()));
            path
        }
        None => {
            let path = PathBuf::from(full);
            // Merely looking at \\host\share sends that host the user's password hash, so on
            // Windows only paths on a drive are used without being asked for in the map.
            if cfg!(windows) && !on_drive(&path) {
                return None;
            }
            path
        }
    };
    // Rebuilding from components gives Windows the backslashes Explorer insists on.
    path.is_absolute().then(|| path.components().collect())
}

/// Whether this is a plain Windows path like `C:\x`.
fn on_drive(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))
    )
}

/// Extensions of media, image, subtitle and plain text files.
#[rustfmt::skip]
const HARMLESS: &[&str] = &[
    // Video
    "3gp", "avi", "divx", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "mts", "ogm",
    "ogv", "ts", "vob", "webm", "wmv",
    // Audio
    "aac", "ac3", "aiff", "alac", "ape", "dts", "flac", "m4a", "m4b", "mka", "mp3", "oga", "ogg",
    "opus", "wav", "wma", "wv",
    // Images
    "avif", "bmp", "gif", "heic", "jpeg", "jpg", "jxl", "png", "tif", "tiff", "webp",
    // Subtitles
    "ass", "idx", "srt", "ssa", "sub", "sup", "vtt",
    // Text
    "log", "md", "txt",
];

/// Whether `name` can be opened without asking. Everything unknown can't: what a system runs
/// when opening it, or follows elsewhere, is too long a list to get right.
pub fn is_harmless(name: &str) -> bool {
    // Windows ignores trailing dots and spaces.
    name.trim_end_matches(['.', ' '])
        .rsplit_once('.')
        .is_some_and(|(_, ext)| {
            let ext = ext.to_ascii_lowercase();
            // Text too, but Windows loads it into its System Information tool.
            HARMLESS.contains(&ext.as_str()) || (ext == "nfo" && !cfg!(windows))
        })
}

/// Open the first of `candidates` that exists. Blocks for as long as the opener runs.
pub fn open_first(candidates: &[PathBuf]) -> Result<()> {
    let Some(path) = candidates.iter().find(|p| p.exists()) else {
        let path = candidates.first().context("no path to open")?;
        bail!("Not found: {}", path.display());
    };
    let mut cmd = opener(path);
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("running {}", cmd.get_program().display()))?;
    // Explorer exits with 1 even when it worked.
    if !cfg!(windows) && !status.success() {
        bail!("Can't open {} ({status})", path.display());
    }
    Ok(())
}

#[cfg(windows)]
fn opener(path: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut c = Command::new("explorer.exe");
    // Always quoted, since Explorer splits its arguments on commas. Paths can't contain quotes.
    c.raw_arg(format!("\"{}\"", path.display()));
    c
}

#[cfg(not(windows))]
fn opener(path: &Path) -> Command {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    // Its own process group, so signals meant for this terminal don't reach the application.
    c.arg(path).process_group(0);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: &[(&str, &str)]) -> PathMap {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// An absolute path on the platform running the tests.
    fn abs(path: &str) -> String {
        if cfg!(windows) {
            format!("C:{path}")
        } else {
            path.into()
        }
    }

    #[test]
    fn mapped_directories_are_replaced() {
        let nas = abs("/mnt/nas");
        let local =
            |remote: &str, dir: &str| local_path(&map(&[(remote, &nas)]), dir, "Show/a.mkv");
        let at = |p: &str| Some(PathBuf::from(format!("{nas}{p}/Show/a.mkv")));
        assert_eq!(local("/downloads", "/downloads"), at(""));
        assert_eq!(local("/downloads/", "/downloads"), at(""));
        assert_eq!(local("/downloads", "/downloads/tv/"), at("/tv"));
        assert_eq!(local("/", "/srv"), at("/srv"));
        assert_eq!(local(r"D:\dl", r"D:\dl\tv"), at("/tv"));
        assert_ne!(local("/downloads", "/downloads2"), at("2"));
        assert_eq!(local("/downloads", ""), None);
    }

    #[test]
    fn the_longest_mapping_wins() {
        let (a, b) = (abs("/a"), abs("/b"));
        let m = map(&[("/data", &a), ("/data/tv", &b)]);
        let local = |dir| local_path(&m, dir, "x");
        assert_eq!(local("/data/tv"), Some(PathBuf::from(format!("{b}/x"))));
        assert_eq!(
            local("/data/tv2"),
            Some(PathBuf::from(format!("{a}/tv2/x")))
        );
    }

    #[test]
    fn unmapped_paths_are_used_as_they_are() {
        let dir = abs("/srv");
        assert_eq!(
            local_path(&PathMap::new(), &dir, "x"),
            Some(PathBuf::from(format!("{dir}/x")))
        );
        let foreign = if cfg!(windows) { "/srv" } else { r"D:\dl" };
        assert_eq!(local_path(&PathMap::new(), foreign, "x"), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn backslashes_in_unix_names_are_kept() {
        assert_eq!(
            local_path(&map(&[("/d", "/mnt")]), "/d", r"a\b"),
            Some(PathBuf::from(r"/mnt/a\b"))
        );
    }

    #[test]
    fn windows_servers_ignore_case_and_separator() {
        let nas = abs("/nas");
        let at = Some(PathBuf::from(format!("{nas}/TV/x")));
        for remote in [r"D:\dl", "d:/DL/"] {
            for dir in [r"D:\DL\TV", "D:/dl/TV"] {
                assert_eq!(local_path(&map(&[(remote, &nas)]), dir, "x"), at);
            }
        }
        assert_ne!(
            local_path(&map(&[("/DL", &nas)]), "/dl/TV", "x"),
            at,
            "others don't"
        );
    }

    #[test]
    fn the_server_cannot_leave_the_mapped_directory() {
        let nas = abs("/nas");
        let m = map(&[("/dl", &nas), (r"D:\dl", &nas)]);
        assert_eq!(local_path(&m, "/dl", "../../etc/x"), None);
        assert_eq!(local_path(&m, "/dl/../etc", "x"), None);
        assert_eq!(local_path(&m, r"D:\dl", r"..\x"), None);
        assert_eq!(local_path(&PathMap::new(), &abs("/srv"), "../x"), None);
        assert!(
            local_path(&m, "/dl", "..x/a..b").is_some(),
            "just odd names"
        );
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_come_only_from_the_map() {
        let none = PathMap::new();
        for dir in [
            r"\\evil\share",
            "//evil/share",
            r"/\evil\share",
            r"\\?\UNC\evil\share",
            r"\\.\pipe",
        ] {
            assert_eq!(local_path(&none, dir, "x"), None, "{dir}");
        }
        assert!(local_path(&none, r"D:\dl", "x").is_some());

        let m = map(&[("/dl", r"\\nas\dl")]);
        assert_eq!(
            local_path(&m, "/dl", "a/x"),
            Some(PathBuf::from(r"\\nas\dl\a\x"))
        );
        for file in [r"\\evil\share\x", "C:/x", "a.txt:b.txt"] {
            assert_eq!(local_path(&m, "/dl", file), None, "{file}");
        }
    }

    #[test]
    fn only_known_file_types_are_harmless() {
        for name in ["Show/a.mkv", "Show.exe/A.MKV", "a.srt", "a.mkv. "] {
            assert!(is_harmless(name), "{name}");
        }
        for name in [
            "setup.exe",
            "a.mkv.SCR",
            "x.exe. ",
            "a.iso",
            "a.docm",
            "mkv",
            "a.mkv/run",
            "README",
        ] {
            assert!(!is_harmless(name), "{name}");
        }
        assert_eq!(is_harmless("a.nfo"), !cfg!(windows));
    }

    #[test]
    fn a_missing_file_is_reported() {
        let dir = crate::testutil::TempDir::new("open-missing");
        let err = open_first(&[dir.path().join("gone")]).unwrap_err();
        assert!(err.to_string().starts_with("Not found: "), "{err}");
    }
}
