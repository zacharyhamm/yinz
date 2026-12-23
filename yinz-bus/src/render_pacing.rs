//! When the screen thread's next render pass may run.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

/// The gap between passes while output keeps coming, and the longest a request waits.
pub const REPAINT_DELAY: Duration = Duration::from_millis(10);

/// How long requests must pause before an idle screen renders what followed typed input. A
/// program usually redraws in several writes, so a frame is not composed while they are still
/// arriving.
///
/// Other output waits [`REPAINT_DELAY`]. A command that clears the screen and prints a few
/// milliseconds later, or a program that redraws after a resize, would otherwise show the
/// unfinished frame until the next pass.
pub const REPAINT_QUIET_PERIOD: Duration = Duration::from_millis(1);

/// How long after typed input a request can still be for its echo.
pub const ECHO_WINDOW: Duration = Duration::from_millis(100);

/// Shared by the screen thread, which runs the passes, and the background jobs that time them.
#[derive(Debug, Default)]
pub struct RenderPacing {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    pending: Option<Request>,
    pass: Pass,
    /// Typed input that no request has followed yet.
    typed: Option<Instant>,
}

/// Requests that one pass will answer.
#[derive(Debug, Clone, Copy)]
struct Request {
    first: Instant,
    last: Instant,
    follows_typing: bool,
}

#[derive(Debug, Default, Clone, Copy)]
enum Pass {
    #[default]
    NoneYet,
    InFlight,
    Finished(Instant),
}

/// What the task timing a pending request does next.
#[derive(Debug, PartialEq, Eq)]
pub enum RenderTurn {
    Wait(Instant),
    /// The request is taken: send its pass.
    Send,
}

impl State {
    fn deadline(&self, request: Request) -> Instant {
        let latest = request.first + REPAINT_DELAY;
        if !request.follows_typing {
            return latest;
        }
        let quiet = request.last + REPAINT_QUIET_PERIOD;
        match self.pass {
            Pass::NoneYet => quiet.min(latest),
            Pass::InFlight => latest,
            // Counted from the end of the pass: a slow one must not take the time in which
            // the screen thread reads more output.
            Pass::Finished(finished) => quiet.max(finished + REPAINT_DELAY).min(latest),
        }
    }
}

impl RenderPacing {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A client typed or pasted something. The first request after it gets a prompt pass, and
    /// only that one: what a typed command goes on to print is ordinary output.
    pub fn input_typed(&self, now: Instant) {
        self.state().typed = Some(now);
    }

    /// Records a request. Returns whether it is the first since the last pass was sent, and so
    /// needs a task to time it with [`Self::turn`].
    pub fn request(&self, now: Instant) -> bool {
        let mut state = self.state();
        if let Some(request) = &mut state.pending {
            request.last = now;
            return false;
        }
        let follows_typing = state
            .typed
            .take()
            .is_some_and(|typed| now.saturating_duration_since(typed) <= ECHO_WINDOW);
        state.pending = Some(Request {
            first: now,
            last: now,
            follows_typing,
        });
        true
    }

    /// Whether the pending request's pass is due. Ask again after waiting: later requests and
    /// the end of a pass move the time, though never past [`REPAINT_DELAY`] after the first
    /// request.
    pub fn turn(&self, now: Instant) -> RenderTurn {
        let mut state = self.state();
        if let Some(request) = state.pending {
            let deadline = state.deadline(request);
            if now < deadline {
                return RenderTurn::Wait(deadline);
            }
        }
        state.pending = None;
        state.pass = Pass::InFlight;
        RenderTurn::Send
    }

    /// The screen thread is done with a pass, whether or not it drew anything.
    pub fn pass_finished(&self, now: Instant) {
        self.state().pass = Pass::Finished(now);
    }
}

#[cfg(test)]
#[path = "unit/render_pacing_tests.rs"]
mod render_pacing_tests;
