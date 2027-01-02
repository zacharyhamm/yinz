//! What the pointer does over an app, and the cursor that the app wants for it.
use crate::Picture;
use smithay::input::pointer::CursorIcon;
use std::collections::VecDeque;

/// How much input waits for an app that does not take it. Only clicks and a wheel that turns
/// while the pointer moves add up, so an app this far behind has been stuck for a while.
const LONGEST_QUEUE: usize = 1024;

/// The keys that are held while the pointer does something.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    /// The key with the Windows logo or similar.
    pub logo: bool,
}

/// How far a wheel turned, or fingers moved on a touchpad.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unit {
    /// Steps of a wheel.
    Lines,
    Pixels,
}

/// One thing that the pointer does. What a window sends to an app stays in this order.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Input {
    /// The pointer is here, in pixels from the top left corner of the app's picture. It can be
    /// outside the picture while a button is held.
    Motion {
        x: f64,
        y: f64,
        modifiers: Modifiers,
    },
    /// A button, as the Linux kernel numbers them.
    Button {
        button: u32,
        pressed: bool,
        modifiers: Modifiers,
    },
    /// Positive numbers go to the right and down.
    Wheel {
        x: f64,
        y: f64,
        unit: Unit,
        /// The fingers left the touchpad.
        ended: bool,
        modifiers: Modifiers,
    },
    /// The pointer is somewhere else. Buttons that are still held are no longer the app's.
    Leave,
}

/// What the pointer looks like over an app.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Cursor {
    Hidden,
    Named(CursorIcon),
    Drawn {
        picture: Picture,
        /// The pixel of the picture that is at the pointer's position.
        hotspot: (usize, usize),
    },
}

/// Input that an app has not been sent. Positions that it did not take in time are replaced, so
/// that it is not behind once it goes on.
#[derive(Default)]
pub(crate) struct Queue(VecDeque<Input>);

impl Queue {
    pub(crate) fn push(&mut self, input: Input) {
        if self.0.len() >= LONGEST_QUEUE {
            // The app then knows of no button that is held, and ignores a release.
            self.0.clear();
            self.0.push_back(Input::Leave);
        }
        match (self.0.back_mut(), input) {
            (Some(last @ Input::Motion { .. }), Input::Motion { .. }) => *last = input,
            (Some(Input::Leave), Input::Leave) => {},
            (
                Some(Input::Wheel {
                    x,
                    y,
                    unit,
                    ended: ended @ false,
                    modifiers,
                }),
                Input::Wheel {
                    x: more_x,
                    y: more_y,
                    unit: same_unit,
                    ended: now_ended,
                    modifiers: same_modifiers,
                },
            ) if (*unit, *modifiers) == (same_unit, same_modifiers) => {
                *x += more_x;
                *y += more_y;
                *ended = now_ended;
            },
            _ => self.0.push_back(input),
        }
    }

    pub(crate) fn pop(&mut self) -> Option<Input> {
        self.0.pop_front()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
#[path = "unit/input.rs"]
mod tests;
