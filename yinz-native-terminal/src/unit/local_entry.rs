use crate::Host;
use anyhow::{Context, Result};
use std::{cell::Cell, sync::mpsc};

// Observe the host at the graphical event-loop boundary without opening a desktop.
thread_local! {
    pub(crate) static OBSERVER: Cell<Option<mpsc::Sender<Host>>> = const { Cell::new(None) };
}

pub(crate) fn capture_host(open: impl FnOnce() -> Result<()>) -> Result<Host> {
    let (tx, rx) = mpsc::channel();
    OBSERVER.set(Some(tx));
    let result = open();
    OBSERVER.take();
    result?;
    rx.try_recv().context("expected graphical window startup")
}

#[cfg(feature = "attachment-test-support")]
pub fn exercise_cli_window_entry(open: impl FnOnce() -> Result<()>) -> Result<()> {
    anyhow::ensure!(
        matches!(capture_host(open)?, Host::YinzCli),
        "CLI must enable local update participation"
    );
    Ok(())
}
