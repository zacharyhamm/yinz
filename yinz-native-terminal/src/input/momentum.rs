//! Scrolling that goes on after a trackpad flick, for the platforms that leave it to the window.
//! The caller passes the time in, and measures movement in lines. Up is positive.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use winit::event::TouchPhase;

use crate::window::ScrollTarget;

/// The speed of a swipe is its movement in this time before the fingers lift.
const HISTORY: Duration = Duration::from_millis(100);
/// The shortest time to measure a speed over. Events that waited for a busy window are handled
/// together, and the time between them says nothing about the fingers.
const MIN_SPAN: Duration = Duration::from_millis(10);
const START_LINES_PER_SECOND: f64 = 20.0;
const STOP_LINES_PER_SECOND: f64 = 5.0;
/// How long a glide goes on without a report that the scrollback moved. A session does not say
/// that it is at the end of the scrollback, so this has to be longer than a slow connection takes.
pub(crate) const ANSWER_LIMIT: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Speed {
    samples: VecDeque<(Instant, f64)>,
}

impl Speed {
    fn push(&mut self, at: Instant, lines: f64) {
        while let Some((first, _)) = self.samples.front()
            && at.saturating_duration_since(*first) > HISTORY
        {
            self.samples.pop_front();
        }
        self.samples.push_back((at, lines));
    }

    /// Lines per second. Fingers that rested before they lifted have none.
    fn at(&self, now: Instant) -> f64 {
        let (Some((first, _)), Some((last, _))) = (self.samples.front(), self.samples.back())
        else {
            return 0.0;
        };
        if now.saturating_duration_since(*last) > HISTORY {
            return 0.0;
        }
        let span = last.saturating_duration_since(*first).max(MIN_SPAN);
        // The first sample moved before the span began.
        let moved: f64 = self.samples.iter().skip(1).map(|(_, lines)| lines).sum();
        moved / span.as_secs_f64()
    }
}

/// An event of a swipe.
#[derive(Clone, Copy)]
pub(crate) struct Touch {
    pub phase: TouchPhase,
    pub lines: f64,
    pub at: Instant,
    pub target: Option<ScrollTarget>,
    pub friction: f64,
}

struct Swipe {
    target: Option<ScrollTarget>,
    /// The session reported that this swipe moved the pane's scrollback.
    moved: bool,
}

struct Glide {
    target: ScrollTarget,
    /// Lines per second at the start.
    speed: f64,
    friction: f64,
    since: Instant,
    /// The seconds that the steps so far cover.
    reached: f64,
    /// The seconds until the speed is too low.
    lasts: f64,
    next: Instant,
    /// The first scroll that was sent after the last reported movement.
    waiting: Option<Instant>,
}

impl Glide {
    /// The lines since the last step.
    fn step(&mut self, now: Instant) -> f64 {
        let elapsed = now
            .saturating_duration_since(self.since)
            .as_secs_f64()
            .min(self.lasts)
            .max(self.reached);
        let slowed = |seconds: f64| (-self.friction * seconds).exp();
        let lines = self.speed / self.friction * (slowed(self.reached) - slowed(elapsed));
        self.reached = elapsed;
        lines
    }
}

#[derive(Default)]
pub(crate) struct Momentum {
    speed: Speed,
    swipe: Option<Swipe>,
    glide: Option<Glide>,
}

impl Momentum {
    /// Whether frames can change anything here.
    pub(crate) fn is_active(&self) -> bool {
        self.swipe.is_some() || self.glide.is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_gliding(&self) -> bool {
        self.glide.is_some()
    }

    /// When the next step is due.
    pub(crate) fn wake(&self) -> Option<Instant> {
        self.glide.as_ref().map(|glide| glide.next)
    }

    pub(crate) fn stop(&mut self) {
        *self = Self::default();
    }

    /// The pointer is over this now. What was meant for something else ends.
    pub(crate) fn follow(&mut self, target: Option<ScrollTarget>) {
        let swiped = self.swipe.as_ref().is_some_and(|s| s.target != target);
        let glided = self
            .glide
            .as_ref()
            .is_some_and(|g| Some(g.target) != target);
        if swiped || glided {
            self.stop();
        }
    }

    /// Follow a swipe. A glide that it starts takes its first step after `interval`.
    pub(crate) fn touch(&mut self, touch: Touch, interval: Duration) {
        self.glide = None;
        self.follow(touch.target);
        match touch.phase {
            TouchPhase::Cancelled => return self.stop(),
            TouchPhase::Started => self.stop(),
            TouchPhase::Moved | TouchPhase::Ended => {},
        }
        if touch.phase != TouchPhase::Ended {
            self.speed.push(touch.at, touch.lines);
            self.swipe.get_or_insert(Swipe {
                target: touch.target,
                moved: false,
            });
            return;
        }
        // The end of a swipe usually carries no movement, and then it says nothing about the speed.
        if touch.lines != 0.0 {
            self.speed.push(touch.at, touch.lines);
        }
        let speed = self.speed.at(touch.at);
        let moved = self.swipe.as_ref().is_some_and(|swipe| swipe.moved);
        self.stop();
        if let Some(target) = touch.target
            && moved
            && speed.abs() > START_LINES_PER_SECOND
        {
            self.glide = Some(Glide {
                target,
                speed,
                friction: touch.friction,
                since: touch.at,
                reached: 0.0,
                lasts: (speed.abs() / STOP_LINES_PER_SECOND).ln() / touch.friction,
                next: touch.at + interval,
                waiting: None,
            });
        }
    }

    /// A frame came, and the session says in it whether the scrollback below the pointer moved.
    /// One that says nothing can be from another pane, before the answer to the last step.
    pub(crate) fn note_frame(&mut self, target: Option<ScrollTarget>, moved: bool) {
        self.follow(target);
        if !moved {
            return;
        }
        if let Some(swipe) = &mut self.swipe {
            swipe.moved = true;
        }
        if let Some(glide) = &mut self.glide {
            glide.waiting = None;
        }
    }

    /// The lines to scroll now, if a step is due.
    pub(crate) fn step(&mut self, now: Instant, interval: Duration) -> Option<f64> {
        let glide = self.glide.as_mut().filter(|glide| glide.next <= now)?;
        let unanswered = |since| now.saturating_duration_since(since) >= ANSWER_LIMIT;
        if glide.waiting.is_some_and(unanswered) {
            self.stop();
            return None;
        }
        let lines = glide.step(now);
        glide.next = now + interval;
        if glide.reached >= glide.lasts {
            self.stop();
        }
        Some(lines)
    }

    /// The last step sent a scroll to the session, which now has to report movement. A step of
    /// less than a line sends nothing.
    pub(crate) fn sent(&mut self, now: Instant) {
        if let Some(glide) = &mut self.glide {
            glide.waiting.get_or_insert(now);
        }
    }
}

#[cfg(test)]
#[path = "unit/momentum_tests.rs"]
mod tests;
