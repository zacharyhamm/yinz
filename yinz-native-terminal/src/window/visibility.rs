//! Whether the window itself is hidden or minimized, so that the session stops counting the panes
//! in it as shown.
//!
//! The window counts as visible unless the platform says otherwise. macOS reports a window that is
//! covered or minimized. X11 reports only one that is fully covered: a minimized window sends no
//! event, so its state is read while the window does not have the focus. Wayland reports neither.

use super::*;

/// When to read the minimized state after the focus went. Window managers minimize the window and
/// move the focus in either order.
const FIRST_CHECK: Duration = Duration::from_millis(100);
/// How often to read it from then on. A window can be minimized and come back without the focus,
/// and nothing else tells.
const CHECK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct WindowVisibility {
    occluded: bool,
    minimized: bool,
    /// When to read the minimized state next. Only an unfocused window needs it.
    next_check: Option<Instant>,
}

impl WindowVisibility {
    pub(super) fn is_visible(&self) -> bool {
        !self.occluded && !self.minimized
    }

    pub(super) fn occluded(&mut self, occluded: bool) {
        self.occluded = occluded;
        // Only a window that is on screen can be unobscured.
        self.minimized &= occluded;
    }

    /// `checked` is whether this platform keeps quiet about a minimized window.
    pub(super) fn focused(&mut self, focused: bool, checked: bool, now: Instant) {
        if focused {
            *self = Self::default();
        } else if checked {
            self.next_check = Some(now + FIRST_CHECK);
        }
    }

    pub(super) fn due(&self) -> Option<Instant> {
        self.next_check
    }

    pub(super) fn check(&mut self, now: Instant, minimized: impl FnOnce() -> Option<bool>) {
        if self.next_check.is_none_or(|due| due > now) {
            return;
        }
        if let Some(minimized) = minimized() {
            self.minimized = minimized;
        }
        self.next_check = Some(now + CHECK_INTERVAL);
    }
}

impl App {
    /// Read a minimized state that the platform does not report, if it is time to.
    pub(super) fn check_minimized(&mut self, now: Instant) -> Result<()> {
        let surfaces = &self.surfaces;
        self.window_visibility.check(now, || {
            surfaces
                .as_ref()
                .and_then(|surfaces| surfaces.window.is_minimized())
        });
        self.sync_window_visibility()
    }

    /// Tells the session whether the window is on screen, once it has rendered and when the answer
    /// changes. A session takes a new window as visible. Servers that did not select
    /// `WINDOW_VISIBILITY` are never told.
    pub(super) fn sync_window_visibility(&mut self) -> Result<()> {
        let hidden = !self.window_visibility.is_visible();
        if self.connection_geometry.window_hidden == hidden
            || !self.connection_geometry.received_frame
            || self.opening_writes.pending()
            || !self
                .state
                .negotiated(yinz_types::render_negotiation::WINDOW_VISIBILITY)
        {
            return Ok(());
        }
        self.send(ClientToServerMsg::WindowVisibility { visible: !hidden })?;
        self.connection_geometry.window_hidden = hidden;
        Ok(())
    }
}
