//! The keyboard. The app has it while the window says that its pane is focused. Each key comes as
//! a whole, pressed and released, as a terminal does not say how long it is held. A user who sees
//! no app can still end it with `Ctrl+c`.
use super::{
    keymap::{self, Keymap},
    Contents, Display, Visibility,
};
use crate::input::Modifiers;
use smithay::{
    backend::input::KeyState,
    input::keyboard::{FilterResult, KeyboardHandle, ModifiersState},
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, SERIAL_COUNTER},
    wayland::compositor::with_states,
};
use std::time::Duration;
use yinz_key_codec::keys::{BareKey, KeyModifier, KeyWithModifier};

/// How long a key waits for the window to say that the pane is focused. The session sends a key
/// to a pane as soon as it has the focus, and the window hears of that with its next frame.
pub(super) const SOON: Duration = Duration::from_secs(2);

pub(super) struct Keyboard {
    handle: KeyboardHandle<Display>,
    keymap: Keymap,
    /// Where the keyboard is once the app has been sent everything.
    focus: Option<WlSurface>,
    /// The user was in the app's pane when this was last looked at.
    user_is_here: bool,
    /// Keys that came before the app could have them, by their numbers.
    early: Vec<(u64, KeyWithModifier)>,
    /// How many early keys there were.
    count: u64,
}

impl Keyboard {
    pub(super) fn new(handle: KeyboardHandle<Display>, keymap: Keymap) -> Self {
        Self {
            handle,
            keymap,
            focus: None,
            user_is_here: false,
            early: Vec::new(),
            count: 0,
        }
    }
}

/// Whether this key ends a program that leaves its terminal as it is: `Ctrl+c` or `Ctrl+\`.
fn ends_programs(key: &KeyWithModifier) -> bool {
    matches!(key.bare_key, BareKey::Char('c' | '\\'))
        && key.key_modifiers.iter().eq([&KeyModifier::Ctrl])
}

impl Display {
    /// The user typed this key for the app. If the app has no window yet, the key waits for that.
    pub(super) fn type_key(&mut self, key: KeyWithModifier) {
        if ends_programs(&key) && self.shows_text() {
            self.close();
            return;
        }
        if self.keyboard.focus.is_some() {
            self.delivery.push_key(key);
            self.deliver();
            return;
        }
        self.keyboard.count += 1;
        self.keyboard.early.push((self.keyboard.count, key));
        if !self.user_is_here() {
            self.drop_early_keys_later();
        }
    }

    /// Drop the keys that wait now, unless the user is in the pane by then. Later, they would not
    /// expect them any more.
    fn drop_early_keys_later(&mut self) {
        let last = self.keyboard.count;
        let late = move |_, _: &mut (), display: &mut Self| {
            if !display.user_is_here() {
                let early = &mut display.keyboard.early;
                let dropped = early.extract_if(.., |(number, _)| *number <= last);
                let ends = dropped.filter(|(_, key)| ends_programs(key)).count() > 0;
                // A window that only hides the pane now can have shown the app when the key came.
                if ends && display.windows.is_empty() {
                    display.close();
                }
            }
            TimeoutAction::Drop
        };
        if let Err(error) = self.timers.insert_source(Timer::from_duration(SOON), late) {
            log::warn!("could not wait for the focus of a pane: {error}");
            self.keyboard.early.clear();
        }
    }

    /// How many keys the app has not been sent.
    pub(crate) fn waiting_keys(&self) -> usize {
        self.keyboard.early.len() + self.delivery.keys()
    }

    /// Whether the user types in the app's pane, as the window that shows it says.
    fn user_is_here(&self) -> bool {
        self.pane == Visibility::Shown && self.view.focused
    }

    /// Give the keyboard to the app's window if the user is there, and take it away otherwise.
    /// What the user did before still goes where it was meant to go.
    pub(super) fn follow_focus(&mut self) {
        let here = self.user_is_here();
        let left = std::mem::replace(&mut self.keyboard.user_is_here, here) && !here;
        if left && !self.keyboard.early.is_empty() {
            self.drop_early_keys_later();
        }
        let surface = self.window.as_ref().map(|window| window.wl_surface());
        let drawn = |surface: &&WlSurface| {
            surface.alive() && with_states(surface, |states| Contents::get(states).is_some())
        };
        let focus = surface.filter(|_| here).filter(drawn);
        if self.keyboard.focus.as_ref() == focus {
            return;
        }
        self.keyboard.focus = focus.cloned();
        self.delivery.push_focus(self.keyboard.focus.clone());
        if self.keyboard.focus.is_some() {
            for (_, key) in std::mem::take(&mut self.keyboard.early) {
                self.delivery.push_key(key);
            }
        }
        self.deliver();
    }

    pub(super) fn focus(&mut self, surface: Option<WlSurface>) {
        let keyboard = self.keyboard.handle.clone();
        // It can be gone by now, and an event cannot name it then.
        let surface = surface.filter(IsAlive::alive);
        // The app hears what it can paste right before it gets the keyboard.
        self.focus_clipboard(surface.as_ref());
        keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
    }

    /// Type a key. The app is not told of any modifier as a key, as `Alt` alone would open a menu.
    /// The press and the release go together, so that the app does not repeat the key by itself.
    pub(super) fn press_key(&mut self, key: &KeyWithModifier) {
        let Some(symbol) = keymap::symbol(key.bare_key) else {
            return;
        };
        let keyboard = self.keyboard.handle.clone();
        let (stroke, added) = self.keyboard.keymap.find(symbol);
        if let Some(keymap) = added
            && let Err(error) = keyboard.set_keymap_from_string(self, keymap)
        {
            log::warn!("could not give {} another keymap: {error}", self.app.name());
            self.keyboard.keymap.forget(symbol);
            return;
        }
        let held = |modifier| key.key_modifiers.contains(&modifier);
        let modifiers = Modifiers {
            shift: stroke.shift || held(KeyModifier::Shift),
            ctrl: held(KeyModifier::Ctrl),
            alt: held(KeyModifier::Alt),
            logo: held(KeyModifier::Super),
        };
        self.tell_modifiers(modifiers, stroke.level3);
        for state in [KeyState::Pressed, KeyState::Released] {
            let (serial, time) = (SERIAL_COUNTER.next_serial(), self.now());
            keyboard.input::<(), _>(self, stroke.key, state, serial, time, |_, _, _| {
                FilterResult::Forward
            });
        }
        self.tell_modifiers(self.pointer.modifiers, false);
    }

    /// Tell the app which modifiers are held. It also gets them without the keyboard, as Wayland
    /// allows for the window below the pointer.
    pub(super) fn tell_modifiers(&self, modifiers: Modifiers, level3: bool) {
        let Some(client) = self.client() else {
            return;
        };
        let keyboard = &self.keyboard.handle;
        keyboard.set_modifier_state(ModifiersState {
            shift: modifiers.shift,
            ctrl: modifiers.ctrl,
            alt: modifiers.alt,
            logo: modifiers.logo,
            iso_level3_shift: level3,
            ..ModifiersState::default()
        });
        let held = keyboard.modifier_state().serialized;
        let serial = SERIAL_COUNTER.next_serial();
        for keyboard in keyboard.client_keyboards(&client) {
            keyboard.modifiers(
                serial.into(),
                held.depressed,
                held.latched,
                held.locked,
                held.layout_effective,
            );
        }
    }
}
