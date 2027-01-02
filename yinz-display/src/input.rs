//! What the pointer does over an app, and the cursor that the app wants for it.
use crate::{
    wire::{Request, View},
    Picture,
};
use smithay::input::pointer::CursorIcon;
use std::collections::{BTreeSet, VecDeque};
use yinz_key_codec::keys::{BareKey, KeyModifier};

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

impl From<&BTreeSet<KeyModifier>> for Modifiers {
    fn from(held: &BTreeSet<KeyModifier>) -> Self {
        let held = |modifier| held.contains(&modifier);
        Self {
            shift: held(KeyModifier::Shift),
            ctrl: held(KeyModifier::Ctrl),
            alt: held(KeyModifier::Alt),
            logo: held(KeyModifier::Super),
        }
    }
}

impl From<Modifiers> for BTreeSet<KeyModifier> {
    fn from(held: Modifiers) -> Self {
        [
            (held.shift, KeyModifier::Shift),
            (held.ctrl, KeyModifier::Ctrl),
            (held.alt, KeyModifier::Alt),
            (held.logo, KeyModifier::Super),
        ]
        .into_iter()
        .filter_map(|(held, modifier)| held.then_some(modifier))
        .collect()
    }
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
}

/// What an app has not been sent, in the order in which the user did it.
#[derive(Default)]
pub(crate) struct Unsent {
    steps: VecDeque<Step>,
    /// How many of the steps are keys. No key is ever forgotten.
    keys: usize,
}

enum Step {
    Pointer(Queue),
    Key(BareKey, Modifiers),
    /// What the app hears of its pane between two keys.
    View(Option<View>),
    Take,
}

impl Unsent {
    pub(crate) fn push_input(&mut self, input: Input) {
        if let Some(Step::Pointer(queue)) = self.steps.back_mut() {
            queue.push(input);
        } else {
            let mut queue = Queue::default();
            queue.push(input);
            self.steps.push_back(Step::Pointer(queue));
        }
    }

    /// The user typed this key for the app, whose pane was last said to be `shown`. An app takes
    /// keys only while its pane has the focus. The window can have lost it while the key waited.
    pub(crate) fn push_key(&mut self, key: BareKey, modifiers: Modifiers, shown: Option<View>) {
        let away = shown.filter(|view| !view.focused);
        if let Some(view) = away {
            self.push_view(Some(View {
                focused: true,
                ..view
            }));
        }
        self.keys += 1;
        self.steps.push_back(Step::Key(key, modifiers));
        if away.is_some() {
            self.push_view(away);
        }
    }

    /// The pane has changed, or is hidden.
    pub(crate) fn push_view(&mut self, view: Option<View>) {
        if let Some(Step::View(last)) = self.steps.back_mut() {
            *last = view;
        } else {
            self.steps.push_back(Step::View(view));
        }
    }

    pub(crate) fn push_take(&mut self) {
        self.steps.push_back(Step::Take);
    }

    pub(crate) fn has_keys(&self) -> bool {
        self.keys > 0
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub(crate) fn pop(&mut self) -> Option<Request> {
        let step = self.steps.pop_front()?;
        Some(match step {
            Step::Pointer(mut queue) => {
                let input = queue.pop()?;
                if !queue.is_empty() {
                    self.steps.push_front(Step::Pointer(queue));
                }
                Request::Input(input)
            },
            Step::Key(key, modifiers) => {
                self.keys -= 1;
                Request::Key(key, modifiers)
            },
            Step::View(view) => view.map_or(Request::Hide, Request::Show),
            Step::Take => Request::Take,
        })
    }
}

#[cfg(test)]
#[path = "unit/input.rs"]
mod tests;
