//! Bounds how long a quit signal waits for the server.
//!
//! A quit signal only asks the server to end the attachment. A hung server or a dead link never
//! answers, and without a limit the client could then only be killed with SIGKILL, which leaves
//! the terminal raw.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use yinz_runtime::errors::prelude::*;

/// How long the client waits for an orderly exit after the first quit signal. Long enough for a
/// busy server or a slow link to answer.
const QUIT_LIMIT: Duration = Duration::from_secs(5);

/// Quit signals this soon after the first belong to it. The kernel and the shell often both send
/// SIGHUP when a terminal window closes, and leaving at once would cut the orderly exit short.
const REPEAT_GRACE: Duration = Duration::from_secs(1);

/// Ends the process when a quit signal does not end the client in time.
pub(crate) struct QuitDeadline {
    signals: mpsc::Sender<()>,
    asked: AtomicBool,
    /// Set once by whichever comes first, the end of the client or of the wait.
    settled: Arc<AtomicBool>,
}

impl QuitDeadline {
    /// Start waiting for quit signals. `leave` must end the process without help from any other
    /// thread, all of which can be blocked. Dropping the deadline ends the wait.
    pub fn spawn(leave: impl FnOnce() + Send + 'static) -> Result<Self> {
        let (signals, received) = mpsc::channel();
        let settled = Arc::new(AtomicBool::new(false));
        thread::Builder::new()
            .name("quit_deadline".to_string())
            .spawn({
                let settled = settled.clone();
                move || {
                    if expires(&received, QUIT_LIMIT, REPEAT_GRACE)
                        && !settled.swap(true, Ordering::AcqRel)
                    {
                        leave();
                    }
                }
            })
            .context("failed to spawn the quit deadline thread")?;
        Ok(Self {
            signals,
            asked: AtomicBool::new(false),
            settled,
        })
    }

    /// Note a quit signal. Returns whether it is the first, which the server has to hear about.
    pub fn signal(&self) -> bool {
        // Fails only once the wait is over, when the process is ending.
        let _ = self.signals.send(());
        !self.asked.swap(true, Ordering::AcqRel)
    }

    /// The client has ended by itself and hands the terminal back. If the wait ended first, the
    /// process is already exiting and this does not return.
    pub fn finish(&self) {
        if self.settled.swap(true, Ordering::AcqRel) {
            loop {
                thread::park();
            }
        }
    }
}

/// Wait for a quit signal to go unanswered for `limit`, or to be repeated after `grace`. Returns
/// false when the client ends first.
fn expires(signals: &mpsc::Receiver<()>, limit: Duration, grace: Duration) -> bool {
    if signals.recv().is_err() {
        return false;
    }
    let first = Instant::now();
    loop {
        match signals.recv_timeout(limit.saturating_sub(first.elapsed())) {
            Ok(()) if first.elapsed() < grace => {},
            Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => return true,
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
        }
    }
}

#[cfg(test)]
#[path = "unit/quit_deadline.rs"]
mod tests;
