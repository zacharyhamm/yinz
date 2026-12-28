use std::process::{Command, Stdio};
use yinz_runtime::errors::prelude::{Context, FatalError};

#[cfg_attr(windows, path = "launch/windows.rs")]
#[cfg_attr(not(windows), path = "launch/other.rs")]
mod native;

/// Run `opener` on `uri` without waiting for it.
pub fn launch(opener: &str, uri: &str) -> Result<(), String> {
    if let Some(opened) = native::open(opener, uri) {
        return opened;
    }
    let mut command = Command::new(opener);
    command
        .arg(uri)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Start the waiter before the child. A thread creation failure then cannot
    // leave a process unreaped, and the caller still sees errors from exec.
    let (started, result) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("yinz-terminal-open".to_owned())
        .spawn(move || match command.spawn() {
            Ok(mut child) => {
                let _ = started.send(Ok(()));
                child.wait().context("wait for the link opener").non_fatal();
            },
            Err(error) => {
                let _ = started.send(Err(error));
            },
        })
        .map_err(|e| format!("could not start the link opener thread: {e}"))?;
    result
        .recv()
        .map_err(|e| format!("link opener thread stopped before startup: {e}"))?
        .map_err(|e| format!("could not run {opener}: {e}"))
}
