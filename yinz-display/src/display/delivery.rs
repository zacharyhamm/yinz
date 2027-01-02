//! What the app is sent, in the order in which the user did it.
use super::{Connection, Display};
use crate::{
    data_control::{Offer, Reader},
    input::{Input, Queue},
    wire,
};
use smithay::reexports::{
    calloop::{generic::Generic, Interest, Mode, PostAction},
    wayland_server::{protocol::wl_surface::WlSurface, Client, Resource},
};
use std::{collections::VecDeque, os::unix::net::UnixStream};
use yinz_key_codec::keys::KeyWithModifier;

/// How many other programs can wait to read what the app copied. Each holds a descriptor.
const MOST_READERS: usize = 64;

/// What the app has not been sent, because it does not keep up.
#[derive(Default)]
pub(super) struct Delivery {
    steps: VecDeque<Step>,
    /// How many of the steps are keys.
    keys: usize,
    /// The app's socket is watched for space.
    waits: bool,
}

enum Step {
    /// What the pointer did between two other steps.
    Pointer(Queue),
    /// The keyboard goes to this surface, or to none.
    Focus(Option<WlSurface>),
    Key(KeyWithModifier),
    /// This is in the desktop's clipboard now.
    Clipboard(Option<Offer>),
    /// Another program reads what the app copied.
    Reader(Reader),
}

enum Next {
    Pointer(Input),
    Focus(Option<WlSurface>),
    Key(KeyWithModifier),
    Clipboard(Option<Offer>),
    Reader(Reader),
}

impl Delivery {
    pub(super) fn push_pointer(&mut self, input: Input) {
        if let Some(Step::Pointer(queue)) = self.steps.back_mut() {
            queue.push(input);
            return;
        }
        let mut queue = Queue::default();
        queue.push(input);
        self.steps.push_back(Step::Pointer(queue));
    }

    pub(super) fn push_focus(&mut self, surface: Option<WlSurface>) {
        // The last one decides if the user did nothing in between.
        self.steps
            .pop_back_if(|step| matches!(step, Step::Focus(_)));
        self.steps.push_back(Step::Focus(surface));
    }

    pub(super) fn push_key(&mut self, key: KeyWithModifier) {
        self.keys += 1;
        self.steps.push_back(Step::Key(key));
    }

    /// Drop what the pointer did. The keys stay.
    pub(super) fn forget_pointer(&mut self) {
        self.steps.retain(|step| !matches!(step, Step::Pointer(_)));
    }

    /// Only the newest one waits. It takes the place of the one before, as a key that pastes reads
    /// what is in the clipboard by then.
    pub(super) fn push_clipboard(&mut self, offer: Option<Offer>) {
        let waiting = self.steps.iter_mut().find_map(|step| match step {
            Step::Clipboard(waiting) => Some(waiting),
            _ => None,
        });
        match waiting {
            Some(waiting) => *waiting = offer,
            None => self.steps.push_back(Step::Clipboard(offer)),
        }
    }

    pub(super) fn has_clipboard(&self) -> bool {
        self.steps
            .iter()
            .any(|step| matches!(step, Step::Clipboard(_)))
    }

    /// Drop what the desktop copied before the app did.
    pub(super) fn forget_clipboard(&mut self) {
        self.steps
            .retain(|step| !matches!(step, Step::Clipboard(_)));
    }

    /// One reader too many gets nothing.
    pub(super) fn push_reader(&mut self, reader: Reader) {
        let reads = |step: &&Step| matches!(step, Step::Reader(_));
        if self.steps.iter().filter(reads).count() < MOST_READERS {
            self.steps.push_back(Step::Reader(reader));
        }
    }

    /// How many keys wait.
    pub(super) fn keys(&self) -> usize {
        self.keys
    }

    fn pop(&mut self) -> Option<Next> {
        loop {
            if let Some(Step::Pointer(queue)) = self.steps.front_mut()
                && let Some(input) = queue.pop()
            {
                return Some(Next::Pointer(input));
            }
            match self.steps.pop_front()? {
                Step::Pointer(_) => {},
                Step::Focus(surface) => return Some(Next::Focus(surface)),
                Step::Key(key) => {
                    self.keys -= 1;
                    return Some(Next::Key(key));
                },
                Step::Clipboard(offer) => return Some(Next::Clipboard(offer)),
                Step::Reader(reader) => return Some(Next::Reader(reader)),
            }
        }
    }
}

impl Display {
    /// Send the app what waits for it, as long as it keeps up. Wayland ends the connection of an
    /// app that does not read its events, and a fast mouse would take a busy app there in less
    /// than a second.
    pub(super) fn deliver(&mut self) {
        while !self.delivery.steps.is_empty() && self.app_keeps_up() {
            match self.delivery.pop() {
                Some(Next::Pointer(input)) => self.perform(input),
                Some(Next::Focus(surface)) => self.focus(surface),
                Some(Next::Key(key)) => self.press_key(&key),
                Some(Next::Clipboard(offer)) => self.offer_to_app(offer),
                Some(Next::Reader(reader)) => self.serve(reader),
                None => {},
            }
            // Only what has been sent counts for the next one.
            if let Err(error) = self.handle.flush_clients() {
                log::warn!("could not send input to {}: {error}", self.app.name());
            }
        }
    }

    pub(super) fn client(&self) -> Option<Client> {
        self.window.as_ref()?.wl_surface().client()
    }

    /// If not, the rest is delivered when it does.
    fn app_keeps_up(&mut self) -> bool {
        let Some(client) = self.client() else {
            return true;
        };
        let Some(Connection { stream, .. }) = client.get_data() else {
            return true;
        };
        if wire::keeps_up(stream) {
            return true;
        }
        if self.delivery.waits {
            return false;
        }
        let watched = self.when_read(stream, |display| {
            display.delivery.waits = false;
            display.deliver();
        });
        match watched {
            Ok(()) => self.delivery.waits = true,
            // The next input tries again.
            Err(error) => log::warn!("could not wait for {}: {error}", self.app.name()),
        }
        false
    }

    /// Go on once the other end of this connection has read enough, or is gone.
    pub(super) fn when_read(
        &self,
        stream: &UnixStream,
        go_on: impl Fn(&mut Self) + 'static,
    ) -> std::io::Result<()> {
        // Each descriptor can be watched only once, and the display watches the other one.
        let source = Generic::new(stream.try_clone()?, Interest::WRITE, Mode::Level);
        self.timers
            .insert_source(source, move |_, _, display| {
                go_on(display);
                Ok(PostAction::Remove)
            })
            .map_err(|error| std::io::Error::other(error.error))?;
        Ok(())
    }
}
