//! When the screen thread's next render pass may run.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

/// The gap between passes while output keeps coming, and the longest a request waits.
pub const REPAINT_DELAY: Duration = Duration::from_millis(10);

/// How long requests must pause before an idle screen renders what followed typed input. A
/// program usually redraws in several writes, so a frame is not composed while they are still
/// arriving.
///
/// A completed image also waits for this quiet period to group neighbouring updates.
/// Other output waits [`REPAINT_DELAY`]. A command that clears the screen and prints a few
/// milliseconds later, or a program that redraws after a resize, would otherwise show the
/// unfinished frame until the next pass. So does output that follows typed input but starts
/// by replacing the whole screen, see [`RenderPacing::redraw_started`].
pub const REPAINT_QUIET_PERIOD: Duration = Duration::from_millis(1);

/// How long after typed input a request can still be for its echo.
pub const ECHO_WINDOW: Duration = Duration::from_millis(100);

/// Shared by the screen thread, which runs the passes, and the background jobs that time them.
#[derive(Debug, Default)]
pub struct RenderPacing {
    state: Mutex<State>,
    /// Wakes the task that times the pending request after its deadline moved up.
    deadline_moved_up: Notify,
}

#[derive(Debug, Default)]
struct State {
    pending: Option<Request>,
    pass: Pass,
    /// Typed input that no request has followed yet.
    typed: Option<Instant>,
    /// A pane on screen started over since the last pass was sent.
    redraw_started: bool,
    /// The next pass can show a completed graphics command.
    image_updated: bool,
    last_sent: Option<Instant>,
    /// When the first request of a pass that was held back was made. The next request takes it.
    held_back: Option<Instant>,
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
    InFlight {
        first_request: Instant,
    },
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
        if self.redraw_started || (!request.follows_typing && !self.image_updated) {
            return latest;
        }
        let quiet = request.last + REPAINT_QUIET_PERIOD;
        if self.image_updated {
            // Count uploading the previous image towards the gap. Adding a
            // full gap after every upload costs frames even when the next
            // complete image is already available.
            let next = self.last_sent.map_or(quiet, |sent| sent + REPAINT_DELAY);
            return quiet.max(next).min(latest);
        }
        match self.pass {
            Pass::NoneYet => quiet.min(latest),
            Pass::InFlight { .. } => latest,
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

    /// A pane on screen was cleared or switched to its other screen. Its program is likely to
    /// draw the rest a few milliseconds later, so the next pass waits [`REPAINT_DELAY`] even
    /// after typed input: a prompt one would show the empty screen. Call this before the
    /// request for the same output.
    pub fn redraw_started(&self) {
        self.state().redraw_started = true;
    }

    /// A visible pane finished updating an image. If other output has already
    /// requested a pass, its timer may now be due earlier.
    pub fn image_updated(&self, now: Instant) {
        let mut state = self.state();
        let first_image = !state.image_updated;
        state.image_updated = true;
        if let Some(request) = &mut state.pending {
            // The timer can wake before the render job for this image arrives.
            request.last = request.last.max(now);
            if first_image {
                self.deadline_moved_up.notify_one();
            }
        }
    }

    /// Records a request. Returns whether it is the first since the last pass was sent, and so
    /// needs a task to time it with [`Self::turn`].
    pub fn request(&self, now: Instant) -> bool {
        let mut state = self.state();
        if let Some(request) = &mut state.pending {
            request.last = request.last.max(now);
            return false;
        }
        let follows_typing = state
            .typed
            .take()
            .is_some_and(|typed| now.saturating_duration_since(typed) <= ECHO_WINDOW);
        let first = state.held_back.take().unwrap_or(now);
        state.pending = Some(Request {
            first,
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
        state.pass = Pass::InFlight {
            first_request: state.pending.take().map_or(now, |request| request.first),
        };
        state.redraw_started = false;
        state.image_updated = false;
        state.last_sent = Some(now);
        RenderTurn::Send
    }

    /// Waits until `deadline`, or until a pass that was held back moves it up.
    pub async fn wait_until(&self, deadline: Instant) {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => {},
            () = self.deadline_moved_up.notified() => {},
        }
    }

    /// Whether the screen thread should ask for another pass instead of running the one it was
    /// just sent, because a redraw started in between. The requests that pass was for join the
    /// next one, which is due when the first of them has waited [`REPAINT_DELAY`]. Once they
    /// have waited that long, the pass runs.
    pub fn hold_pass_back(&self, now: Instant) -> bool {
        let mut state = self.state();
        let Pass::InFlight { first_request } = state.pass else {
            return false;
        };
        if !state.redraw_started || now >= first_request + REPAINT_DELAY {
            return false;
        }
        if let Some(request) = &mut state.pending {
            request.first = first_request;
            self.deadline_moved_up.notify_one();
        } else {
            state.held_back = Some(first_request);
        }
        true
    }

    /// The screen thread is done with a pass, whether or not it drew anything.
    pub fn pass_finished(&self, now: Instant) {
        self.state().pass = Pass::Finished(now);
    }
}

#[cfg(test)]
#[path = "unit/render_pacing_tests.rs"]
mod render_pacing_tests;
