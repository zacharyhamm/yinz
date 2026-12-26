//! The slide from one bookmarked session to another that stayed connected.
//!
//! The session that is left is drawn once more, into a texture, before the window adopts the
//! next. Until the slide ends, each draw puts the live frame of the new session beside it. Input
//! goes to the new session from the start.

use super::*;
use crate::render::scroll_animation::ease_out;

/// The side that the next session comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EnterFrom {
    Left,
    Right,
}

impl EnterFrom {
    /// Sessions lie side by side in the order of their numbers. One without a number is left of
    /// them all.
    pub(super) fn between(from: Option<u8>, to: u8) -> Self {
        if from.is_some_and(|from| from > to) {
            Self::Left
        } else {
            Self::Right
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Swipe {
    pub(super) entry: EnterFrom,
    pub(super) duration: Duration,
    /// When the slide began; unset until its first frame is ready, which can take a while
    /// because all of the new session's rows are built for it.
    started: Option<Instant>,
}

impl Swipe {
    pub(super) fn new(entry: EnterFrom, duration: Duration) -> Self {
        Self {
            entry,
            duration,
            started: None,
        }
    }

    pub(super) fn finished(&self, now: Instant) -> bool {
        self.started
            .is_some_and(|started| now.saturating_duration_since(started) >= self.duration)
    }

    /// The window columns where the old and the new session start in the frame shown at `now`.
    /// The first frame is one `interval` into the slide, so it already shows movement.
    pub(super) fn columns(&mut self, now: Instant, interval: Duration, width: u32) -> (i32, i32) {
        let started = *self
            .started
            .get_or_insert_with(|| now.checked_sub(interval).unwrap_or(now));
        let elapsed = now.saturating_duration_since(started).as_secs_f64();
        let progress = ease_out(elapsed / self.duration.as_secs_f64());
        let width = width as i32;
        let moved = (f64::from(width) * progress).round() as i32;
        match self.entry {
            EnterFrom::Right => (-moved, width - moved),
            EnterFrom::Left => (moved, moved - width),
        }
    }
}

impl App {
    /// Keep a picture of the session on screen for a slide to the next one. `None` if the slide is
    /// off or the picture cannot be made; the switch then happens at once.
    pub(super) fn picture_source(&mut self, entry: EnterFrom) -> Option<Swipe> {
        if !self.settings.bookmark_swipe_enabled() {
            return None;
        }
        if let Some(size) = self.surfaces.as_ref().map(Surfaces::size) {
            let size = drawable_size(Some(size))?;
            let pictured = self
                .surfaces
                .as_mut()?
                .renderer
                .begin_swipe(size)
                .and_then(|()| self.paint(Some(SwipeSide::Outgoing)));
            match pictured {
                Ok(Some(painted)) if painted.size == size => {},
                Ok(_) => {
                    self.end_swipe();
                    return None;
                },
                Err(error) => {
                    log::warn!("switching without a swipe: {error:#}");
                    self.end_swipe();
                    return None;
                },
            }
        }
        let duration = Duration::from_millis(self.settings.bookmark_swipe_duration_ms().into());
        Some(Swipe::new(entry, duration))
    }

    /// Stop the slide, so that the next draw shows the session in place.
    pub(super) fn end_swipe(&mut self) {
        if self.swipe.take().is_some() {
            self.pacer.schedule();
        }
        if let Some(surfaces) = &mut self.surfaces {
            surfaces.renderer.end_swipe();
        }
    }

    /// End a slide that is over, or whose pictures no longer fit the window. Also frees the
    /// pictures of one that another switch cut short.
    pub(super) fn retire_swipe(&mut self, now: Instant) {
        let running = self
            .swipe
            .as_ref()
            .is_some_and(|swipe| !swipe.finished(now))
            && self
                .surfaces
                .as_ref()
                .is_some_and(|surfaces| surfaces.renderer.swipe_fits(surfaces.size()));
        if !running {
            self.end_swipe();
        }
    }
}

#[cfg(test)]
#[path = "../unit/swipe_tests.rs"]
mod tests;
