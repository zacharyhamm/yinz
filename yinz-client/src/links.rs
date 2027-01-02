//! Opens URLs on the machine this client runs on, which need not be the session's host.

use yinz_types::links::is_openable;

mod launch;
#[cfg(not(test))]
pub use launch::launch;
#[cfg(test)]
use tests::launch;

pub fn opener() -> Option<&'static str> {
    if cfg!(target_os = "linux") {
        Some("xdg-open")
    } else if cfg!(target_os = "macos") {
        Some("open")
    } else {
        None
    }
}

/// Open a URL in the default application of this machine.
pub fn open(uri: &str) -> Result<(), String> {
    open_with(uri, launch)
}

/// Hand a URL that may be opened to `launch`, with the name of this platform's opener.
pub fn open_with(
    uri: &str,
    launch: impl FnOnce(&str, &str) -> Result<(), String>,
) -> Result<(), String> {
    if !is_openable(uri) {
        return Err(format!("refusing to open {:?}", uri));
    }
    let Some(opener) = opener() else {
        return Err("this platform has no known way to open a link".to_owned());
    };
    launch(opener, uri)
}

#[cfg(test)]
#[path = "unit/links.rs"]
pub(crate) mod tests;
