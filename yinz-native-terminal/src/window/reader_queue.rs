use super::ReaderResult;
use std::collections::VecDeque;
use std::sync::mpsc::{SendError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

pub(super) const READER_QUEUE_CAPACITY: usize = 2;

struct State {
    // Taking the queue closes admission and hands the receiver its final batch atomically.
    messages: Option<VecDeque<ReaderResult>>,
    sender_open: bool,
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
            sender_open: true,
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
        message: ReaderResult,
        waiting_for_space: impl FnOnce(),
    ) -> Result<(), SendError<ReaderResult>> {
        let mut state = self.0.lock();
        let full = |state: &mut State| {
            state
                .messages
                .as_ref()
                .is_some_and(|messages| messages.len() == READER_QUEUE_CAPACITY)
        };
        if full(&mut state) {
            // The receiver needs this mutex to cancel or free a slot. Once the observer
            // signals, either action must wait for the producer to enter the condvar wait.
            waiting_for_space();
            state = self
                .0
                .space
                .wait_while(state, full)
                .unwrap_or_else(|error| error.into_inner());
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
