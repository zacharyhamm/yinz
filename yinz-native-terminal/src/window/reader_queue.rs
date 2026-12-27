use super::ReaderResult;
use std::collections::VecDeque;
use std::sync::mpsc::{SendError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use yinz_ipc::ipc::{ExitReason, ServerToClientMsg};

pub(super) const READER_QUEUE_CAPACITY: usize = 2;

struct State {
    // Taking the queue closes admission and hands the receiver its final batch atomically.
    messages: Option<VecDeque<ReaderResult>>,
    // The single reader may already have decoded a message when admission pauses.
    blocked: Option<ReaderResult>,
    sender_open: bool,
    /// A confirmation can briefly admit more messages or pause admission for promotion.
    capacity: usize,
}

struct Queue {
    state: Mutex<State>,
    space: Condvar,
    /// Signalled when a message arrives or the reader finishes.
    changed: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

pub(super) struct ReaderSender(Arc<Queue>);

pub(super) struct ReaderMessages(Arc<Queue>);

pub(super) fn reader_queue() -> (ReaderSender, ReaderMessages) {
    let queue = Arc::new(Queue {
        state: Mutex::new(State {
            messages: Some(VecDeque::with_capacity(READER_QUEUE_CAPACITY)),
            blocked: None,
            sender_open: true,
            capacity: READER_QUEUE_CAPACITY,
        }),
        space: Condvar::new(),
        changed: Condvar::new(),
    });
    (ReaderSender(queue.clone()), ReaderMessages(queue))
}

impl ReaderSender {
    #[cfg(test)]
    pub(super) fn send(&self, message: ReaderResult) -> Result<(), SendError<ReaderResult>> {
        self.send_observed(message, || panic!("test would block on the reader queue"))
    }

    pub(super) fn send_observed(
        &self,
        mut message: ReaderResult,
        waiting_for_space: impl FnOnce(),
    ) -> Result<(), SendError<ReaderResult>> {
        let mut state = self.0.lock();
        let full = |state: &mut State| {
            state
                .messages
                .as_ref()
                .is_some_and(|messages| messages.len() >= state.capacity)
        };
        if full(&mut state) {
            state.blocked = Some(message);
            // The receiver needs this mutex to cancel or free a slot. Once the observer
            // signals, either action must wait for the producer to enter the condvar wait.
            waiting_for_space();
            state = self
                .0
                .space
                .wait_while(state, full)
                .unwrap_or_else(|error| error.into_inner());
            let Some(blocked) = state.blocked.take() else {
                // The last background drain consumed it before promotion.
                return Ok(());
            };
            message = blocked;
        }
        let Some(messages) = &mut state.messages else {
            return Err(SendError(message));
        };
        messages.push_back(message);
        self.0.changed.notify_all();
        Ok(())
    }
}

impl Drop for ReaderSender {
    fn drop(&mut self) {
        self.0.lock().sender_open = false;
        self.0.changed.notify_all();
    }
}

impl ReaderMessages {
    pub(super) fn try_recv(&self) -> Result<ReaderResult, TryRecvError> {
        let mut state = self.0.lock();
        let Some(messages) = &mut state.messages else {
            return Err(TryRecvError::Disconnected);
        };
        if let Some(message) = messages.pop_front() {
            self.0.space.notify_one();
            Ok(message)
        } else if state.sender_open {
            Err(TryRecvError::Empty)
        } else {
            Err(TryRecvError::Disconnected)
        }
    }

    /// The next message, waiting for it until `deadline`. `None` once the reader finished and
    /// everything it read was taken, or at the deadline even while messages keep arriving.
    pub(super) fn recv_until(&self, deadline: std::time::Instant) -> Option<ReaderResult> {
        let mut state = self.0.lock();
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            if let Some(message) = state.messages.as_mut()?.pop_front() {
                self.0.space.notify_one();
                return Some(message);
            }
            if !state.sender_open {
                return None;
            }
            state = self
                .0
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }

    /// Discard what arrives until the reader finished, because its stream ended, or until
    /// `deadline`. True when the reader finished.
    pub(super) fn wait_closed(&self, deadline: std::time::Instant) -> bool {
        let mut state = self.0.lock();
        loop {
            if let Some(messages) = &mut state.messages
                && !messages.is_empty()
            {
                messages.clear();
                self.0.space.notify_one();
            }
            if !state.sender_open {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .0
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(|error| error.into_inner())
                .0;
        }
    }

    /// How many messages wait to be taken.
    pub(super) fn queued(&self) -> usize {
        self.0.lock().messages.as_ref().map_or(0, VecDeque::len)
    }

    /// Why the stream is over, if a queued message or the reader says so. Every message stays
    /// queued, in its order. A full queue can hold the reader back in front of the message that
    /// says it, so the reader may then queue what it has, for at most `wait`.
    pub(super) fn ended(&self, wait: Duration) -> Option<anyhow::Error> {
        self.check(wait, false, false, || Ok(())).err()
    }

    // Keep admission locked through the interrupt swap. Live readers must first drain all
    // messages admitted in the background. Fresh readers keep their buffered foreground frames.
    pub(super) fn check(
        &self,
        wait: Duration,
        live: bool,
        fallback: bool,
        promote: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        enum End {
            Exit(ExitReason),
            Failed(anyhow::Error),
            Closed,
        }
        let over = |state: &State| {
            let messages = state.messages.as_ref();
            let said = messages.into_iter().flatten().find_map(|message| {
                Some(match message {
                    Ok(ServerToClientMsg::Exit { exit_reason }) => End::Exit(exit_reason.clone()),
                    Ok(_) => return None,
                    Err(error) => End::Failed(anyhow::anyhow!("{error:#}")),
                })
            });
            said.or_else(|| (!state.sender_open || state.messages.is_none()).then_some(End::Closed))
        };
        let mut state = self.0.lock();
        let full = state
            .messages
            .as_ref()
            .is_some_and(|messages| messages.len() >= state.capacity);
        if full && !wait.is_zero() && over(&state).is_none() {
            // A fallback has no picker deadline. Admit the blocked message but keep work bounded.
            state.capacity = if fallback {
                READER_QUEUE_CAPACITY + 1
            } else {
                usize::MAX
            };
            self.0.space.notify_one();
            state = self
                .0
                .changed
                .wait_timeout_while(state, wait, |state| over(state).is_none())
                .unwrap_or_else(|error| error.into_inner())
                .0;
            state.capacity = READER_QUEUE_CAPACITY;
        }
        // Take the reader's in-flight message too. It cannot read another until promotion.
        let State {
            messages, blocked, ..
        } = &mut *state;
        if live
            && fallback
            && let Some(messages) = messages
            && let Some(message) = blocked.take()
        {
            messages.push_back(message);
        }
        if let Some(end) = over(&state) {
            drop(state);
            // Only here, because `over` can find the same exit more than once, and this logs it.
            return Err(match end {
                End::Exit(reason) => crate::session::switch_exit_error(reason),
                End::Failed(error) => error,
                End::Closed => anyhow::anyhow!("the session closed the connection"),
            });
        }
        if live
            && state
                .messages
                .as_ref()
                .is_some_and(|messages| !messages.is_empty())
        {
            // Freeze the last background batch. Promotion resumes the reader, failure drops it.
            if fallback {
                state.capacity = 0;
            }
            return Ok(false);
        }
        promote()?;
        if state.capacity == 0 {
            state.capacity = READER_QUEUE_CAPACITY;
            self.0.space.notify_one();
        }
        Ok(true)
    }

    pub(super) fn retire(&self) -> VecDeque<ReaderResult> {
        let messages = self.0.lock().messages.take();
        self.0.space.notify_one();
        messages.unwrap_or_default()
    }
}

impl Drop for ReaderMessages {
    fn drop(&mut self) {
        self.retire();
    }
}
