//! The `TERM` for panes of a session whose creating client is not itself a terminal.
//!
//! Panes inherit the server's environment. A server started by the native window or by an SSH
//! command without a pty has no `TERM` worth inheriting, so one is chosen here.
use crate::fs_beneath::{open_beneath, open_root};
use crate::RuntimePaths;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use yinz_types::envs::EnvironmentVariables;

/// Entries that describe Yinz's features (truecolor, styled underlines, the kitty keyboard
/// protocol), best first. Neither is installed everywhere.
const PREFERRED: [&str; 2] = ["xterm-kitty", "xterm-ghostty"];
const FALLBACK: &str = "xterm-256color";

const INFOCMP: &str = "/usr/bin/infocmp";

/// Asking ncurses for its search path avoids accepting a database only loadable with `-A`.
fn system_terminfo_dirs() -> Vec<PathBuf> {
    // Apple's older system ncurses lacks -D.
    if cfg!(target_os = "macos") {
        return vec![PathBuf::from("/usr/share/terminfo")];
    }
    let Some(output) = Command::new(INFOCMP)
        .env_clear()
        .env("HOME", "/dev/null")
        .arg("-D")
        .output()
        .ok()
        .filter(|output| output.status.success())
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .collect()
}

// Both preferred names begin with x. Apple's system ncurses uses its hex code.
const ENTRY_DIR: &str = if cfg!(target_os = "macos") { "78" } else { "x" };

fn pane_term_in(dirs: &[PathBuf]) -> &'static str {
    PREFERRED
        .into_iter()
        .find(|term| installed(dirs, term))
        .unwrap_or(FALLBACK)
}

/// The replacement for a `TERM` chosen on another machine, when it is one that Yinz
/// prefers and this machine lacks its entry. Any other value is the user's own and is kept.
pub fn replacement_for_missing_entry(
    term: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Option<&'static str> {
    (PREFERRED.contains(&term) && !installed(&terminfo_dirs(lookup, system_terminfo_dirs()), term))
        .then_some(FALLBACK)
}

/// Only the private home and databases beneath system bind mounts are visible to the pane.
pub fn replacement_for_missing_mounted_entry(
    term: &str,
    home: &Path,
    system_mounts: &[&str],
) -> Option<&'static str> {
    if !PREFERRED.contains(&term) || mounted_entry(home, Path::new(".terminfo"), term) {
        return None;
    }
    let visible = system_terminfo_dirs().iter().any(|dir| {
        system_mounts.iter().any(|root| {
            dir.strip_prefix(root)
                .is_ok_and(|relative| mounted_entry(Path::new(root), relative, term))
        })
    });
    (!visible).then_some(FALLBACK)
}

fn mounted_entry(root: &Path, dir: &Path, term: &str) -> bool {
    let entry = dir.join(ENTRY_DIR).join(term);
    let Ok(file) = open_root(root).and_then(|root| open_beneath(&root, &entry)) else {
        return false;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    // Give infocmp the pinned file so a link swap cannot redirect its second open.
    let Ok(db) = tempfile::tempdir() else {
        return false;
    };
    let subdir = db.path().join(ENTRY_DIR);
    std::fs::create_dir(&subdir)
        .and_then(|()| std::os::unix::fs::symlink("/dev/stdin", subdir.join(term)))
        .is_ok()
        && loadable(db.path(), term, file.into())
}

fn terminfo_dirs(lookup: impl Fn(&str) -> Option<OsString>, system: Vec<PathBuf>) -> Vec<PathBuf> {
    let set = |name: &str| lookup(name).filter(|value| !value.is_empty());
    let mut dirs: Vec<PathBuf> = set("TERMINFO").map(PathBuf::from).into_iter().collect();
    dirs.extend(set("HOME").map(|home| PathBuf::from(home).join(".terminfo")));
    if let Some(listed) = set("TERMINFO_DIRS") {
        // An empty element stands for the system directories, which are always searched.
        dirs.extend(std::env::split_paths(&listed).filter(|dir| !dir.as_os_str().is_empty()));
    }
    dirs.extend(system);
    dirs
}

fn installed(dirs: &[PathBuf], term: &str) -> bool {
    dirs.iter()
        .any(|dir| dir.join(ENTRY_DIR).join(term).is_file() && loadable(dir, term, Stdio::null()))
}

fn loadable(dir: &Path, term: &str, stdin: Stdio) -> bool {
    Command::new(INFOCMP)
        .env_clear()
        .arg("-A")
        .arg(dir)
        .arg(term)
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// `configured` with the pane's terminal described. A configured `TERM` (unless empty) and
/// `COLORTERM` are kept; the process environment's are overridden.
pub fn with_pane_term(
    paths: &RuntimePaths,
    configured: &EnvironmentVariables,
) -> EnvironmentVariables {
    with_pane_term_from(paths, configured, system_terminfo_dirs)
}

fn with_pane_term_from(
    paths: &RuntimePaths,
    configured: &EnvironmentVariables,
    system: impl FnOnce() -> Vec<PathBuf>,
) -> EnvironmentVariables {
    let mut env = configured.inner().clone();
    if env.get("TERM").is_none_or(String::is_empty) {
        let dirs = terminfo_dirs(
            |name| {
                configured
                    .inner()
                    .get(name)
                    .map(OsString::from)
                    .or_else(|| paths.terminfo_env(name))
            },
            system(),
        );
        let term = pane_term_in(&dirs);
        env.insert("TERM".to_owned(), term.to_owned());
    }
    env.entry("COLORTERM".to_owned())
        .or_insert_with(|| "truecolor".to_owned());
    EnvironmentVariables::from_data(env)
}

#[cfg(test)]
#[path = "unit/pane_term.rs"]
mod tests;
