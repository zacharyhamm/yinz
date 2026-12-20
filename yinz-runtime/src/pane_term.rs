//! The `TERM` for panes of a session whose creating client is not itself a terminal.
//!
//! Panes inherit the server's environment. A server started by the native window or by an SSH
//! command without a pty has no `TERM` worth inheriting, so one is chosen here.
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use yinz_types::envs::EnvironmentVariables;

/// Entries that describe Yinz's features (truecolor, styled underlines, the kitty keyboard
/// protocol), best first. Neither is installed everywhere.
const PREFERRED: [&str; 2] = ["xterm-kitty", "xterm-ghostty"];
const FALLBACK: &str = "xterm-256color";

const SYSTEM_TERMINFO_DIRS: [&str; 4] = [
    "/etc/terminfo",
    "/lib/terminfo",
    "/usr/lib/terminfo",
    "/usr/share/terminfo",
];

/// The best terminal description installed on this machine. `lookup` reads the environment the
/// panes will have.
pub fn pane_term(lookup: impl Fn(&str) -> Option<OsString>) -> &'static str {
    pane_term_in(lookup, &SYSTEM_TERMINFO_DIRS.map(Path::new))
}

fn pane_term_in(lookup: impl Fn(&str) -> Option<OsString>, system: &[&Path]) -> &'static str {
    let dirs = terminfo_dirs(lookup, system);
    PREFERRED
        .into_iter()
        .find(|term| installed(&dirs, term))
        .unwrap_or(FALLBACK)
}

/// The replacement for a `TERM` chosen on another machine, when it is one that [`pane_term`]
/// prefers and this machine lacks its entry. Any other value is the user's own and is kept.
pub fn replacement_for_missing_entry(
    term: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Option<&'static str> {
    replacement_for_missing_entry_in(term, lookup, &SYSTEM_TERMINFO_DIRS.map(Path::new))
}

/// [`replacement_for_missing_entry`] where only `system` of the system directories are visible.
pub fn replacement_for_missing_entry_in(
    term: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
    system: &[&Path],
) -> Option<&'static str> {
    (PREFERRED.contains(&term) && !installed(&terminfo_dirs(lookup, system), term))
        .then_some(FALLBACK)
}

fn terminfo_dirs(lookup: impl Fn(&str) -> Option<OsString>, system: &[&Path]) -> Vec<PathBuf> {
    let set = |name: &str| lookup(name).filter(|value| !value.is_empty());
    let mut dirs: Vec<PathBuf> = set("TERMINFO").map(PathBuf::from).into_iter().collect();
    dirs.extend(set("HOME").map(|home| PathBuf::from(home).join(".terminfo")));
    if let Some(listed) = set("TERMINFO_DIRS") {
        // An empty element stands for the system directories, which are always searched.
        dirs.extend(std::env::split_paths(&listed).filter(|dir| !dir.as_os_str().is_empty()));
    }
    dirs.extend(system.iter().map(PathBuf::from));
    dirs
}

fn installed(dirs: &[PathBuf], term: &str) -> bool {
    dirs.iter().any(|dir| has_entry(dir, term))
}

/// Entries are filed under their first letter, or its hex code on case-insensitive filesystems.
fn has_entry(dir: &Path, term: &str) -> bool {
    term.chars().next().is_some_and(|first| {
        [first.to_string(), format!("{:x}", u32::from(first))]
            .iter()
            .any(|letter| dir.join(letter).join(term).is_file())
    })
}

/// `configured` with the pane's terminal described. A configured `TERM` (unless empty) and
/// `COLORTERM` are kept; the process environment's are overridden.
pub fn with_pane_term(configured: &EnvironmentVariables) -> EnvironmentVariables {
    with_pane_term_from(configured, |lookup| pane_term(lookup))
}

fn with_pane_term_from(
    configured: &EnvironmentVariables,
    choose: impl FnOnce(&dyn Fn(&str) -> Option<OsString>) -> &'static str,
) -> EnvironmentVariables {
    let mut env: HashMap<String, String> = configured.inner().clone();
    if env.get("TERM").is_none_or(String::is_empty) {
        let term = choose(&|name| {
            configured
                .inner()
                .get(name)
                .map(OsString::from)
                .or_else(|| std::env::var_os(name))
        });
        env.insert("TERM".to_owned(), term.to_owned());
    }
    env.entry("COLORTERM".to_owned())
        .or_insert_with(|| "truecolor".to_owned());
    EnvironmentVariables::from_data(env)
}

#[cfg(test)]
#[path = "unit/pane_term.rs"]
mod tests;
