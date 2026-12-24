//! Whether an X11 window is fullscreen.
//!
//! winit only remembers what the window itself asked for. The window manager can enter and leave
//! fullscreen on its own, and says so in the window's `_NET_WM_STATE`.
//!
//! winit wakes the event loop when a property changes, but does not say so. The state is therefore
//! read soon after every turn of the loop, at most once per [`SETTLE`].
//!
//! Window managers change the state and the size in either order. The window waits a moment after
//! either, so that it is laid out, and its panes resized, once for both.

use std::time::{Duration, Instant};
use x11rb::{
    protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, Window},
    rust_connection::RustConnection,
};
use yinz_runtime::errors::prelude::*;

/// How long a change of the state may wait for the new size that usually comes with it.
const SETTLE: Duration = Duration::from_millis(50);

/// How long a new size waits for the state. xfwm4 sets it less than a millisecond later.
const RESIZE_SETTLE: Duration = Duration::from_millis(10);

/// More states than a window has, in units of four bytes.
const MOST_STATES: u32 = 1024;

#[derive(Default)]
pub(crate) struct X11Fullscreen {
    server: Server,
    shown: bool,
    /// Whether the window manager had its say. Until then the window's own request counts, so that
    /// one that opens in fullscreen is not laid out for another state first.
    settled: bool,
    due: Option<Instant>,
    /// Whether the window has a size that it was not laid out for yet.
    resized: bool,
}

#[derive(Default)]
enum Server {
    #[default]
    Unused,
    Live(Live),
    /// The X server could not be asked. This does not change while the window is open.
    Unavailable,
}

struct Live {
    connection: RustConnection,
    state: Atom,
    fullscreen: Atom,
}

impl X11Fullscreen {
    /// Whether the window is fullscreen as of the last [`Self::refresh`]. `requested` is what the
    /// window itself last asked for.
    pub(crate) fn is_on(&self, requested: bool) -> bool {
        match self.server {
            Server::Live(_) => self.shown || (requested && !self.settled),
            Server::Unused | Server::Unavailable => requested,
        }
    }

    /// Read the state from the X server. `opened` ends the time in which the window's own request
    /// counts.
    pub(crate) fn refresh(&mut self, window: Window, opened: bool) {
        if !self.resized {
            self.due = None;
        }
        if matches!(self.server, Server::Unused) {
            self.server = match Live::connect() {
                Ok(live) => Server::Live(live),
                Err(error) => unavailable(&error),
            };
        }
        let Server::Live(live) = &self.server else {
            return;
        };
        match live.shows_fullscreen(window) {
            Ok(shown) => {
                self.shown = shown;
                self.settled |= shown || opened;
            },
            Err(error) => self.server = unavailable(&error),
        }
    }

    /// Whether to read the state now, at the end of a turn of the event loop. If not, the loop has
    /// to turn again at [`Self::due`].
    pub(crate) fn is_due(&mut self, now: Instant) -> bool {
        now >= *self.due.get_or_insert(now + SETTLE)
    }

    /// The window has another size. It is to be laid out for it when that [is due](Self::is_due).
    pub(crate) fn resized(&mut self, now: Instant) {
        let settled = now + RESIZE_SETTLE;
        self.due = Some(self.due.map_or(settled, |due| due.min(settled)));
        self.resized = true;
    }

    pub(crate) fn is_resized(&self) -> bool {
        self.resized
    }

    /// Whether to lay the window out for another size, which is then done.
    pub(crate) fn take_resized(&mut self) -> bool {
        std::mem::take(&mut self.resized)
    }

    pub(crate) fn due(&self) -> Option<Instant> {
        self.due
    }

    /// Nothing depends on the state for now. The settings that end this lay the window out.
    pub(crate) fn pause(&mut self) {
        self.due = None;
        self.resized = false;
    }
}

fn unavailable(error: &anyhow::Error) -> Server {
    log::warn!("cannot follow the window manager's fullscreen state: {error:#}");
    Server::Unavailable
}

impl Live {
    /// Connect to the display winit uses (`DISPLAY`).
    fn connect() -> Result<Self> {
        let (connection, _) = RustConnection::connect(None).context("connect to the X server")?;
        Self::open(connection)
    }

    fn open(connection: RustConnection) -> Result<Self> {
        let atom = |name: &str| -> Result<Atom> {
            let reply = connection
                .intern_atom(false, name.as_bytes())
                .context("send InternAtom")?
                .reply()
                .with_context(|| format!("look up {name}"))?;
            Ok(reply.atom)
        };
        let state = atom("_NET_WM_STATE")?;
        let fullscreen = atom("_NET_WM_STATE_FULLSCREEN")?;
        Ok(Self {
            connection,
            state,
            fullscreen,
        })
    }

    fn shows_fullscreen(&self, window: Window) -> Result<bool> {
        let reply = self
            .connection
            .get_property(false, window, self.state, AtomEnum::ATOM, 0, MOST_STATES)
            .context("send GetProperty")?
            .reply()
            .context("read _NET_WM_STATE")?;
        Ok(reply
            .value32()
            .is_some_and(|mut states| states.any(|state| state == self.fullscreen)))
    }
}

#[cfg(test)]
#[path = "../unit/x11_fullscreen_tests.rs"]
mod tests;
