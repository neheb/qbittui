//! Opening downloaded files with the desktop's default application, translating the server's
//! paths to where the same files are mounted on this machine.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Server directory -> local directory.
pub type PathMap = BTreeMap<String, String>;

/// Where `file` (relative, `/`-separated) in the server's directory `dir` is on this machine.
/// The longest matching `map` entry wins; without one the server's path is used as it is.
/// None if that isn't an absolute path here.
pub fn local_path(map: &PathMap, dir: &str, file: &str) -> Option<PathBuf> {
    if dir.is_empty() {
        return None;
    }
    // A backslash separates only in Windows paths; elsewhere it's an ordinary character.
    let windows = !dir.starts_with('/');
    let is_sep = |c: char| c == '/' || (windows && c == '\\');
    let full = format!("{}/{file}", dir.trim_end_matches(is_sep));
    let mapped = map
        .iter()
        .filter_map(|(remote, local)| {
            let rest = full.strip_prefix(remote.trim_end_matches(is_sep))?;
            // Whole components only: /downloads must not match /downloads2.
            rest.starts_with(is_sep).then_some((rest, local))
        })
        .min_by_key(|(rest, _)| rest.len());
    let path: PathBuf = match mapped {
        Some((rest, local)) => {
            let mut path = PathBuf::from(crate::app::expand_tilde(local));
            path.extend(rest.split(is_sep).filter(|s| !s.is_empty()));
            path
        }
        None => PathBuf::from(full),
    };
    // Rebuilding from components gives Windows the backslashes Explorer insists on.
    path.is_absolute().then(|| path.components().collect())
}

/// Extensions of files that run something when opened, on Windows, macOS or Linux (Wine included).
const PROGRAMS: &[&str] = &[
    "app",
    "appimage",
    "application",
    "appref-ms",
    "appx",
    "bat",
    "chm",
    "cmd",
    "com",
    "command",
    "cpl",
    "desktop",
    "exe",
    "hta",
    "jar",
    "js",
    "jse",
    "lnk",
    "msc",
    "msi",
    "msix",
    "msp",
    "pif",
    "pkg",
    "ps1",
    "reg",
    "run",
    "scr",
    "sh",
    "url",
    "vbe",
    "vbs",
    "wsf",
    "wsh",
];

/// Whether opening `name` may run it, or something it points to, rather than show it.
pub fn is_program(name: &str) -> bool {
    // Windows ignores trailing dots and spaces.
    name.trim_end_matches(['.', ' '])
        .rsplit_once('.')
        .is_some_and(|(_, ext)| PROGRAMS.contains(&ext.to_ascii_lowercase().as_str()))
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
    fn programs_are_recognised() {
        for name in ["Show/setup.exe", "a.mkv.SCR", "x.exe. ", "run.sh"] {
            assert!(is_program(name), "{name}");
        }
        for name in ["Show.exe/a.mkv", "exe", "a.mkv", "a.exe.txt"] {
            assert!(!is_program(name), "{name}");
        }
    }

    #[test]
    fn a_missing_file_is_reported() {
        let dir = crate::testutil::TempDir::new("open-missing");
        let err = open_first(&[dir.path().join("gone")]).unwrap_err();
        assert!(err.to_string().starts_with("Not found: "), "{err}");
    }
}
