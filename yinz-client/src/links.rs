//! Opens URLs on the machine this client runs on, which need not be the session's host.

use yinz_types::links::is_openable;

#[cfg(not(test))]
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
    } else if cfg!(windows) {
        Some(SHELL_EXECUTE)
    } else {
        None
    }
}

const SHELL_EXECUTE: &str = "ShellExecuteW";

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

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub struct ShellExecuteArgs {
    pub verb: Vec<u16>,
    pub file: Vec<u16>,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn shell_execute_args(uri: &str) -> Result<ShellExecuteArgs, String> {
    if uri.contains('\0') {
        return Err(format!("refusing to open {:?}: it contains a NUL", uri));
    }
    let wide = |text: &str| text.encode_utf16().chain(std::iter::once(0)).collect();
    Ok(ShellExecuteArgs {
        verb: wide("open"),
        file: wide(uri),
    })
}

#[cfg(test)]
#[path = "unit/links.rs"]
pub(crate) mod tests;
