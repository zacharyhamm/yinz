use crate::{os_input_output::AsyncReader, screen::ScreenInstruction, thread_bus::ThreadSenders};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::watch;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::logging::debug_to_file;
use yinz_types::diagnostics::{ContextType, ErrorContext};
use yinz_types::internal_ids::TerminalId;

/// The most output that one message to the screen carries. All panes share the screen's queue,
/// which is bounded by the number of messages, so what a flooding pane may put in each of them
/// decides how long the echo of the other panes waits.
const MAX_READ: usize = 16 * 1024;

pub(crate) struct TerminalBytes {
    terminal_id: TerminalId,
    senders: ThreadSenders,
    async_reader: Box<dyn AsyncReader>,
    debug: bool,
    activity_flag: Arc<AtomicBool>,
    pause: watch::Receiver<bool>,
    paused: watch::Sender<bool>,
    pause_safe: Option<watch::Receiver<bool>>,
    control: ReaderControl,
}

/// Pausing is cooperative: the acknowledgement follows the last completed
/// screen send. Aborting a task cannot provide that guarantee because its
/// `spawn_blocking` send may still be running after the task is gone.
#[derive(Clone)]
pub(crate) struct ReaderControl {
    pause: watch::Sender<bool>,
    paused: watch::Receiver<bool>,
}

impl ReaderControl {
    pub(crate) fn pause(&self) -> bool {
        self.pause.send_replace(true)
    }

    pub(crate) fn resume(&self) {
        self.pause.send_replace(false);
    }

    pub(crate) async fn wait_until_paused(&mut self) -> Result<()> {
        loop {
            if *self.paused.borrow_and_update() {
                return Ok(());
            }
            // A completed reader has already sent its final output too.
            if self.paused.changed().await.is_err() {
                return Ok(());
            }
        }
    }
}

impl TerminalBytes {
    pub fn new(
        terminal_id: TerminalId,
        async_reader: Box<dyn AsyncReader>,
        senders: ThreadSenders,
        debug: bool,
        activity_flag: Arc<AtomicBool>,
    ) -> Self {
        let (pause_tx, pause) = watch::channel(false);
        let (paused, paused_rx) = watch::channel(false);
        let pause_safe = async_reader.migration_pause_safety();
        TerminalBytes {
            terminal_id,
            senders,
            debug,
            async_reader,
            activity_flag,
            pause,
            paused,
            pause_safe,
            control: ReaderControl {
                pause: pause_tx,
                paused: paused_rx,
            },
        }
    }
    pub(crate) fn control(&self) -> ReaderControl {
        self.control.clone()
    }
    pub async fn listen(&mut self) -> Result<()> {
        let err_context = || "failed to listen for bytes from PTY".to_string();

        // Not the current context: tasks share their worker's, which holds the call of every reader
        // started there before and would have no room left for the screen's own.
        let mut err_ctx = ErrorContext::new();
        yinz_runtime::errors::add_call(&mut err_ctx, ContextType::AsyncTask);
        let mut buf = [0u8; MAX_READ];
        loop {
            while *self.pause.borrow_and_update() {
                self.paused.send_replace(true);
                if self.pause.changed().await.is_err() {
                    return Ok(());
                }
            }
            let was_paused = *self.paused.borrow();
            if was_paused {
                self.paused.send_replace(false);
            }
            let read = tokio::select! {
                biased;
                requested = wait_for_safe_pause(&mut self.pause, &mut self.pause_safe) => {
                    if !requested { return Ok(()); }
                    continue;
                }
                read = self.async_reader.read(&mut buf) => read,
            };
            match read {
                Ok(0) => break, // EOF
                Err(err) => {
                    log::error!("{}", err);
                    break;
                },
                Ok(n_bytes) => {
                    self.activity_flag.store(true, Ordering::Relaxed);
                    let bytes = &buf[..n_bytes];
                    if self.debug
                        && let Ok(context) = self.senders.context()
                    {
                        let _ = debug_to_file(
                            context.paths.log_dir(),
                            bytes,
                            self.terminal_id.get() as i32,
                        );
                    }
                    self.senders
                        .send_to_screen_async(ScreenInstruction::PtyBytes(
                            self.terminal_id,
                            bytes.to_vec(),
                        ))
                        .await
                        .with_context(err_context)?;
                    // Neither a send that finds room nor a read of a flooding pane suspends. The
                    // render timer and the other readers share this runtime's few workers.
                    tokio::task::yield_now().await;
                },
            }
        }
        // Once `Shutdown::begin` has run, `SenderWithContext::send` reports a send to the exited
        // screen as success, so session teardown lands here as `Ok`. An error means the screen
        // went away some other way: worth a log line, but not the session.
        self.senders
            .send_to_screen_async(ScreenInstruction::Render)
            .await
            .with_context(|| {
                format!(
                    "failed to request a render after terminal {} closed",
                    self.terminal_id
                )
            })
            .non_fatal();

        Ok(())
    }
}

/// Poll this alongside `read`, rather than testing safety in a select guard:
/// a read can enter an unsafe transition after the guard was evaluated.
async fn wait_for_safe_pause(
    pause: &mut watch::Receiver<bool>,
    safe: &mut Option<watch::Receiver<bool>>,
) -> bool {
    loop {
        if !*pause.borrow_and_update() {
            if pause.changed().await.is_err() {
                return false;
            }
            continue;
        }
        let Some(safe) = safe.as_mut() else {
            return true;
        };
        if *safe.borrow_and_update() {
            return true;
        }
        tokio::select! {
            changed = pause.changed() => if changed.is_err() { return false; },
            changed = safe.changed() => if changed.is_err() { return false; },
        }
    }
}

#[cfg(test)]
#[path = "unit/terminal_bytes_tests.rs"]
mod tests;
