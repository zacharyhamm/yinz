//! What a session has typed and the pane's terminal has not taken yet.
//!
//! A terminal holds a few kilobytes for a program that does not read, and a write to a full one
//! waits. The thread that reads the session's frames must not do that: a close, a signal, a resize
//! or the end of the connection would wait behind the input. So it only queues here, and a thread
//! of its own writes.

use std::collections::VecDeque;
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use yinz_runtime::errors::prelude::*;

use super::broker::{send, Wire};
use super::protocol::{BrokerToServerMsg, INPUT_WINDOW};
use super::session::PaneSession;

/// The most that is held for a server that does not keep to [`INPUT_WINDOW`]. Beyond it the broker
/// stops reading the connection until the pane has taken some, because such a server cannot be told
/// that input was dropped, and a paste with a hole in it is worse than a late one.
pub(super) const UNWINDOWED_CAPACITY: usize = 1024 * 1024;

/// How much a report of written input may wait for more to be written.
const REPORT_EVERY: usize = 64 * 1024;

/// How long a full terminal may still take input from a session that lets the pane go.
pub(super) const FAREWELL: Duration = Duration::from_millis(200);

const RETRY_INTERVAL: Duration = Duration::from_millis(1);
const HUNG_UP_INTERVAL: Duration = Duration::from_millis(50);

/// The input of one connection to a pane, and the thread that writes it. Dropping it discards what
/// is left at once.
pub(super) struct InputWriter {
    queue: Arc<InputQueue>,
    /// Set for a server that keeps to [`INPUT_WINDOW`], which is told how much was written.
    report_to: Option<Wire>,
    /// Wakes the thread while it waits for the terminal. It never carries a byte: closing it is
    /// the signal.
    stop: Option<UnixStream>,
    thread: Option<JoinHandle<()>>,
    session: Arc<PaneSession>,
    generation: u64,
}

#[derive(Default)]
struct InputQueue {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    chunks: VecDeque<Vec<u8>>,
    /// How much of the first chunk is written.
    offset: usize,
    queued: usize,
    /// Until when the terminal may still take input, once the connection is done with the pane.
    stopping: Option<Instant>,
    /// The terminal has failed. Whatever comes is dropped.
    broken: bool,
}

impl InputQueue {
    fn lock(&self) -> MutexGuard<'_, State> {
        // Every change is complete before the lock is released, so a panic elsewhere cannot spoil it.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Whether the connection still speaks for the pane.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Queued {
    Yes,
    /// Another connection has the pane now.
    Superseded,
}

impl InputWriter {
    /// Only a server that said it is `windowed` is told how much was written.
    pub(super) fn start(
        session: &Arc<PaneSession>,
        generation: u64,
        wire: &Wire,
        windowed: bool,
    ) -> Result<Self> {
        session
            .make_master_nonblocking()
            .context("failed to prepare a remote pane's terminal for input")?;
        let (stop, stopped) =
            UnixStream::pair().context("failed to create a remote pane's input stop signal")?;
        let queue = Arc::new(InputQueue::default());
        let report_to = windowed.then(|| wire.clone());
        let writer = Writer {
            queue: queue.clone(),
            session: session.clone(),
            generation,
            stopped,
            report_to: report_to.clone(),
            unreported: 0,
        };
        let thread = std::thread::Builder::new()
            .name("remote-pane-input".to_owned())
            .spawn(move || writer.run())
            .context("failed to start a remote pane's input thread")?;
        Ok(Self {
            queue,
            report_to,
            stop: Some(stop),
            thread: Some(thread),
            session: session.clone(),
            generation,
        })
    }

    /// Queue input behind what is there. Waits only for a server without a window.
    pub(super) fn push(&self, mut bytes: Vec<u8>) -> Result<Queued> {
        let mut state = self.queue.lock();
        if self.report_to.is_some() && state.queued + bytes.len() > INPUT_WINDOW && !state.broken {
            return Err(anyhow!(
                "a server sent {} bytes of input beyond its window",
                state.queued + bytes.len() - INPUT_WINDOW
            ));
        }
        while !bytes.is_empty() {
            if state.broken {
                log::warn!(
                    "dropped {} bytes of input to remote pane {}, whose terminal has failed",
                    bytes.len(),
                    self.session.token
                );
                drop(state);
                self.report_dropped(bytes.len());
                return Ok(Queued::Yes);
            }
            let room = UNWINDOWED_CAPACITY.saturating_sub(state.queued);
            if room == 0 {
                // Looked at again now and then, because nothing else says that a reconnect has
                // replaced this connection.
                state = self
                    .queue
                    .changed
                    .wait_timeout(state, Duration::from_millis(100))
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0;
                if self.session.is_superseded(self.generation) {
                    return Ok(Queued::Superseded);
                }
                continue;
            }
            let rest = bytes.split_off(room.min(bytes.len()));
            state.queued += bytes.len();
            state.chunks.push_back(std::mem::replace(&mut bytes, rest));
            self.queue.changed.notify_all();
        }
        Ok(Queued::Yes)
    }

    /// Keep the window of a server open although its input goes nowhere.
    fn report_dropped(&self, bytes: usize) {
        if let Some(wire) = &self.report_to {
            let bytes = bytes as u64;
            let _ = send(wire, &BrokerToServerMsg::InputWritten { bytes });
        }
    }

    /// Stop writing, and return once nothing more can reach the pane. Input that the terminal does
    /// not take within `grace` is discarded, and counted in the log.
    pub(super) fn stop(mut self, grace: Duration) {
        self.finish(grace);
    }

    fn finish(&mut self, grace: Duration) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        self.queue.lock().stopping = Some(Instant::now() + grace);
        self.queue.changed.notify_all();
        self.stop = None;
        if thread.join().is_err() {
            log::error!(
                "the input thread of remote pane {} died",
                self.session.token
            );
        }
        let discarded = self.queue.lock().queued;
        if discarded > 0 {
            log::warn!(
                "discarded {discarded} bytes of input that remote pane {} had not read when its \
                 session let it go",
                self.session.token
            );
        }
    }

    #[cfg(test)]
    pub(super) fn queued(&self) -> usize {
        self.queue.lock().queued
    }
}

impl Drop for InputWriter {
    fn drop(&mut self) {
        self.finish(Duration::ZERO);
    }
}

struct Writer {
    queue: Arc<InputQueue>,
    session: Arc<PaneSession>,
    generation: u64,
    stopped: UnixStream,
    report_to: Option<Wire>,
    unreported: usize,
}

enum Written {
    Bytes(usize),
    /// The terminal has no room.
    Full,
    /// The pane belongs to another connection.
    Superseded,
}

impl Writer {
    fn run(mut self) {
        loop {
            let mut state = self.queue.lock();
            while state.chunks.is_empty() && state.stopping.is_none() {
                state = self
                    .queue
                    .changed
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            // Taken out while it is written, so that the lock is not held meanwhile. `queued` still
            // counts it.
            let Some(chunk) = state.chunks.pop_front() else {
                break;
            };
            let offset = state.offset;
            drop(state);

            let written = self.write(&chunk[offset..]);
            let mut state = self.queue.lock();
            let mut taken = 0;
            match written {
                Ok(Written::Bytes(bytes)) => taken = bytes,
                Ok(Written::Full) => {},
                Ok(Written::Superseded) => {
                    state.chunks.push_front(chunk);
                    break;
                },
                Err(error) => {
                    let dropped = std::mem::take(&mut state.queued);
                    state.chunks.clear();
                    state.offset = 0;
                    state.broken = true;
                    self.queue.changed.notify_all();
                    drop(state);
                    log::warn!(
                        "dropped {dropped} bytes of input to remote pane {}: {error}",
                        self.session.token
                    );
                    self.report(dropped, true);
                    return;
                },
            }
            state.queued -= taken;
            state.offset = offset + taken;
            if state.offset == chunk.len() {
                state.offset = 0;
            } else {
                state.chunks.push_front(chunk);
            }
            let idle = state.chunks.is_empty();
            let stopping = state.stopping;
            drop(state);
            self.queue.changed.notify_all();
            self.report(taken, idle);
            if taken == 0 && !self.wait_for_room(stopping) {
                break;
            }
        }
        self.report(0, true);
    }

    /// Write what the terminal takes right now, unless the pane has gone to another connection.
    fn write(&self, bytes: &[u8]) -> std::io::Result<Written> {
        // Held across the check and the write, and by whoever gives the pane to the next
        // connection, so that nothing from here can follow its first input.
        let _input = self.session.lock_input();
        if self.session.is_superseded(self.generation) {
            return Ok(Written::Superseded);
        }
        let mut master = super::broker::borrow_fd(self.session.master_fd());
        loop {
            return match master.write(bytes) {
                Ok(0) => Ok(Written::Full),
                Ok(written) => Ok(Written::Bytes(written)),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(Written::Full),
                Err(error) => Err(error),
            };
        }
    }

    /// Wait until the terminal may have room. False if that no longer matters.
    fn wait_for_room(&self, stopping: Option<Instant>) -> bool {
        // SAFETY: `self.session` keeps the master open.
        let master = unsafe { BorrowedFd::borrow_raw(self.session.master_fd()) };
        let mut ready = vec![PollFd::new(master, PollFlags::POLLOUT)];
        let timeout = match stopping {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                PollTimeout::try_from(left).unwrap_or(PollTimeout::MAX)
            },
            None => {
                ready.push(PollFd::new(self.stopped.as_fd(), PollFlags::POLLIN));
                PollTimeout::NONE
            },
        };
        match poll(&mut ready, timeout) {
            Ok(_) | Err(Errno::EINTR) => {},
            Err(error) => {
                log::warn!("failed to wait for a remote pane's terminal: {error}");
                std::thread::sleep(RETRY_INTERVAL);
            },
        }
        let says = |index: usize, wanted: PollFlags| {
            ready
                .get(index)
                .and_then(PollFd::revents)
                .is_some_and(|events| events.intersects(wanted))
        };
        // A terminal that nobody has open says so without end, and one that has just refused a
        // write can say at once that it is ready. Asking without a pause would keep a core busy.
        if !says(1, PollFlags::all()) {
            std::thread::sleep(if says(0, PollFlags::POLLHUP | PollFlags::POLLERR) {
                HUNG_UP_INTERVAL
            } else {
                RETRY_INTERVAL
            });
        }
        true
    }

    fn report(&mut self, bytes: usize, now: bool) {
        self.unreported += bytes;
        let Some(wire) = &self.report_to else {
            return;
        };
        if self.unreported == 0 || (!now && self.unreported < REPORT_EVERY) {
            return;
        }
        let bytes = std::mem::take(&mut self.unreported) as u64;
        // A wire that fails is closed, which the control pump notices.
        if let Err(error) = send(wire, &BrokerToServerMsg::InputWritten { bytes }) {
            log::debug!("could not report written input: {error:#}");
        }
    }
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_input_tests.rs"]
mod pty_host_remote_input_tests;
