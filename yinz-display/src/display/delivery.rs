//! What the app is sent, in the order in which the user did it.
use super::{Connection, Display};
use crate::{
    input::{Input, Queue},
    wire,
};
use smithay::reexports::{
    calloop::{generic::Generic, Interest, Mode, PostAction},
    wayland_server::{protocol::wl_surface::WlSurface, Client, Resource},
};
use std::collections::VecDeque;
use yinz_key_codec::keys::KeyWithModifier;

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
}

enum Next {
    Pointer(Input),
    Focus(Option<WlSurface>),
    Key(KeyWithModifier),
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
        // Each descriptor can be watched only once, and the display watches the other one.
        let watched = stream.try_clone().and_then(|stream| {
            let source = Generic::new(stream, Interest::WRITE, Mode::Level);
            self.timers
                .insert_source(source, |_, _, display| {
                    display.delivery.waits = false;
                    display.deliver();
                    Ok(PostAction::Remove)
                })
                .map_err(|error| std::io::Error::other(error.error))
        });
        match watched {
            Ok(_) => self.delivery.waits = true,
            // The next input tries again.
            Err(error) => log::warn!("could not wait for {}: {error}", self.app.name()),
        }
        false
    }
}
