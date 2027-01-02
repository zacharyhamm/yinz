//! The app's side of a window: which pictures the window has, and what it waits for.
use crate::{
    input::Cursor,
    picture::Picture,
    wire::{self, Greeting, Outbox, Request, View},
};
use smithay::{
    reexports::{
        rustix::{
            io::Errno,
            net::{shutdown, Shutdown},
        },
        wayland_server::protocol::wl_callback::WlCallback,
    },
    utils::{Logical, Point, Rectangle},
};
use std::{
    os::fd::OwnedFd,
    rc::Rc,
    sync::{Arc, Weak},
};

/// What the app's window looks like, without the pixels.
#[derive(Default)]
pub(crate) struct Scene {
    /// From the lowest to the highest.
    pub(crate) layers: Vec<(Point<i32, Logical>, Arc<Picture>)>,
    /// The part that the app calls its window.
    pub(crate) geometry: Option<Rectangle<i32, Logical>>,
}

impl Scene {
    /// None if there is nothing to see.
    fn picture(&self) -> Option<Picture> {
        let layers: Vec<_> = self
            .layers
            .iter()
            .map(|(place, contents)| (*place, contents.as_ref()))
            .collect();
        Picture::window(&layers, self.geometry)
    }
}

/// A scene that the window has. It does not keep the pixels of the surfaces.
#[derive(Default)]
struct Sent {
    layers: Vec<(Point<i32, Logical>, Weak<Picture>)>,
    geometry: Option<Rectangle<i32, Logical>>,
}

impl Sent {
    fn is(&self, scene: &Scene) -> bool {
        self.geometry == scene.geometry
            && self.layers.len() == scene.layers.len()
            && self
                .layers
                .iter()
                .zip(&scene.layers)
                .all(|((place, sent), (now, contents))| {
                    // The weak reference keeps the address from being used again.
                    place == now && std::ptr::eq(sent.as_ptr(), Arc::as_ptr(contents))
                })
    }
}

/// A window that asked for the app. Only one of them has it.
pub(crate) struct Viewer {
    /// Which connection this is.
    pub(crate) number: u64,
    socket: Rc<OwnedFd>,
    /// The space of the app's pane in this window. None while the pane is hidden there.
    pub(crate) view: Option<View>,
    outbox: Outbox,
    sent: Sent,
    /// The size of the picture that the window has. None if it has nothing.
    pub(crate) picture: Option<(usize, usize)>,
    /// The window presented the last picture, so it can take another.
    pub(crate) ready: bool,
    /// Callbacks to answer when the window presents the last picture.
    pub(crate) frames: Vec<WlCallback>,
}

impl Viewer {
    pub(crate) fn new(number: u64, socket: Rc<OwnedFd>, view: View) -> Self {
        Self {
            number,
            socket,
            view: Some(view),
            outbox: Outbox::default(),
            sent: Sent::default(),
            picture: None,
            ready: true,
            frames: Vec::new(),
        }
    }

    /// Send the scene, unless the window has it. The callbacks wait for the window if it gets a
    /// picture. Returns whether it got one.
    pub(crate) fn send(
        &mut self,
        scene: &Scene,
        frames: &mut Vec<WlCallback>,
    ) -> anyhow::Result<bool> {
        if self.sent.is(scene) {
            return Ok(false);
        }
        let picture = scene.picture();
        if picture.is_some() || self.picture.is_some() {
            self.outbox.send(&self.socket, picture.as_ref())?;
        }
        self.sent = Sent {
            layers: scene
                .layers
                .iter()
                .map(|(place, contents)| (*place, Arc::downgrade(contents)))
                .collect(),
            geometry: scene.geometry,
        };
        self.picture = picture.map(|picture| (picture.width(), picture.height()));
        if self.picture.is_some() {
            self.ready = false;
            self.frames.append(frames);
        }
        Ok(self.picture.is_some())
    }

    /// Take the picture back, as another window gets the app. The window still answers a
    /// picture that it has not presented.
    pub(crate) fn withdraw(&mut self) -> anyhow::Result<()> {
        self.sent = Sent::default();
        if self.picture.take().is_some() {
            self.outbox.send(&self.socket, None)?;
        }
        Ok(())
    }

    /// Whether the window reads what it is sent.
    pub(crate) fn keeps_up(&self) -> bool {
        wire::keeps_up(&self.socket)
    }

    /// Only for a window that sends pointer input.
    pub(crate) fn send_cursor(&self, cursor: &Cursor) -> anyhow::Result<()> {
        wire::send_cursor(&self.socket, cursor)
    }

    /// End the connection.
    pub(crate) fn dismiss(&self) {
        end(&self.socket);
    }
}

/// End the connection to a window. Its source then hears that, and goes.
pub(crate) fn end(window: &OwnedFd) {
    // The window may have gone already.
    if let Err(error) = shutdown(window, Shutdown::Both) {
        log::debug!("could not end the connection to a window: {error}");
    }
}

/// A connection from a window, which may not have asked for the app yet.
pub(crate) struct Connection {
    pub(crate) number: u64,
    pub(crate) socket: Rc<OwnedFd>,
    /// The window has asked for the app.
    pub(crate) asked: bool,
}

/// What came over a connection.
pub(crate) enum Heard {
    Nothing,
    Request(Request),
    /// Something that this version cannot understand, or the connection is gone.
    End,
}

impl Connection {
    pub(crate) fn new(number: u64, socket: OwnedFd) -> Result<Self, Errno> {
        wire::greet(&socket, Greeting::OWN)?;
        Ok(Self {
            number,
            socket: Rc::new(socket),
            asked: false,
        })
    }

    pub(crate) fn hear(&self) -> Heard {
        let request = match wire::receive(&self.socket) {
            Ok(Some(packet)) => Request::read(&packet),
            Ok(None) => return Heard::End,
            Err(Errno::WOULDBLOCK | Errno::INTR) => return Heard::Nothing,
            Err(error) => Err(error.into()),
        };
        request.map_or_else(
            |error| {
                log::warn!("could not understand a window: {error:#}");
                Heard::End
            },
            Heard::Request,
        )
    }
}
