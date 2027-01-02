//! Which key of the app's keymap types what. A symbol that no key has gets one.
use anyhow::{ensure, Context};
use smithay::input::keyboard::{xkb, Keycode, Keysym};
use std::{collections::HashMap, fmt::Write, ops::RangeInclusive};
use yinz_key_codec::keys::BareKey;

/// The keys that get the symbols which the keymap lacks: F13 to F24. Every toolkit knows these
/// keys, and some ignore others that no real keyboard has. What the keymap has on them counts as
/// missing.
const SPARE_KEYS: RangeInclusive<u32> = 191..=202;

/// How to type a symbol: a key, and what has to be held for it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Stroke {
    pub(super) key: Keycode,
    pub(super) shift: bool,
    /// The key that is `AltGr` on many keyboards.
    pub(super) level3: bool,
}

pub(super) struct Keymap {
    strokes: HashMap<Keysym, Stroke>,
    /// The keymap as text, up to where more keys can be added, and from there on.
    text: (String, String),
    /// The names of the spare keys that the keymap has.
    spare: Vec<(Keycode, String)>,
    /// The symbols that were added, each with its place in `spare`. The one used last is at the
    /// end.
    added: Vec<(Keysym, usize)>,
}

impl Keymap {
    /// The keymap that Smithay loads for the default configuration.
    pub(super) fn load() -> anyhow::Result<Self> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
        let keymap = xkb::Keymap::new_from_names(&context, "", "", "", "", None, flags)
            .context("find the keys of the keymap")?;
        Self::new(&keymap)
    }

    fn new(keymap: &xkb::Keymap) -> anyhow::Result<Self> {
        let mut text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        // The lines of a section are indented, and its end is not.
        let end = text.find("\nxkb_symbols").and_then(|symbols| {
            let end = text[symbols..].find("\n};")?;
            Some(symbols + end + 1)
        });
        let rest = text.split_off(end.context("find the symbols of the keymap")?);
        let spare: Vec<_> = SPARE_KEYS
            .map(Keycode::new)
            .filter_map(|key| Some((key, keymap.key_get_name(key)?.to_owned())))
            .collect();
        ensure!(!spare.is_empty(), "the keymap has no spare keys");
        Ok(Self {
            strokes: strokes(keymap),
            text: (text, rest),
            spare,
            added: Vec::new(),
        })
    }

    /// How to type a symbol. If a key had to get it first, this also returns the keymap that the
    /// app needs for that. The key may lose another symbol, the one that was not used for longest.
    pub(super) fn find(&mut self, symbol: Keysym) -> (Stroke, Option<String>) {
        if let Some(stroke) = self.strokes.get(&symbol) {
            return (*stroke, None);
        }
        let known = self.added.iter().position(|(added, _)| *added == symbol);
        let place = match known {
            Some(at) => self.added.remove(at).1,
            None if self.added.len() < self.spare.len() => self.added.len(),
            None => self.added.remove(0).1,
        };
        self.added.push((symbol, place));
        let stroke = Stroke {
            key: self.spare[place].0,
            shift: false,
            level3: false,
        };
        (stroke, known.is_none().then(|| self.extended()))
    }

    /// No key has this symbol after all.
    pub(super) fn forget(&mut self, symbol: Keysym) {
        // Every place up to the number of symbols has to stay in use.
        for (added, _) in &mut self.added {
            if *added == symbol {
                *added = Keysym::NoSymbol;
            }
        }
    }

    fn extended(&self) -> String {
        let (start, end) = &self.text;
        let mut text = start.clone();
        for (symbol, place) in &self.added {
            let (key, symbol) = (&self.spare[*place].1, xkb::keysym_get_name(*symbol));
            // Writing to a string cannot fail.
            let _ = writeln!(text, "\treplace key <{key}> {{ [ {symbol} ] }};");
        }
        text + end
    }
}

/// How to type each symbol of a keymap's first layout. The first key that has it is the one on
/// the main part of a keyboard.
fn strokes(keymap: &xkb::Keymap) -> HashMap<Keysym, Stroke> {
    let mut state = xkb::State::new(keymap);
    let mask = |name: &str| match keymap.mod_get_index(name) {
        xkb::MOD_INVALID => 0,
        index => 1 << index,
    };
    let (shift_mask, level3_mask) = (
        mask(xkb::MOD_NAME_SHIFT),
        mask(xkb::MOD_NAME_ISO_LEVEL3_SHIFT),
    );
    let mut strokes = HashMap::new();
    for key in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
        if SPARE_KEYS.contains(&key) {
            continue;
        }
        let key = Keycode::new(key);
        for (shift, level3) in [(false, false), (true, false), (false, true), (true, true)] {
            let held = if shift { shift_mask } else { 0 } | if level3 { level3_mask } else { 0 };
            state.update_mask(held, 0, 0, 0, 0, 0);
            let stroke = Stroke { key, shift, level3 };
            strokes.entry(state.key_get_one_sym(key)).or_insert(stroke);
        }
    }
    strokes
}

/// What a key types. None for a key that changes what others do: an app must never see one.
pub(super) fn symbol(key: BareKey) -> Option<Keysym> {
    Some(match key {
        BareKey::Char(character) if character.is_control() => return None,
        BareKey::Char(character) => match xkb::utf32_to_keysym(character.into()) {
            Keysym::NoSymbol => return None,
            symbol => symbol,
        },
        BareKey::F(number @ 1..=35) => Keysym::new(Keysym::F1.raw() + u32::from(number) - 1),
        BareKey::F(_) | BareKey::CapsLock | BareKey::ScrollLock | BareKey::NumLock => return None,
        BareKey::Enter => Keysym::Return,
        BareKey::Tab => Keysym::Tab,
        BareKey::Backspace => Keysym::BackSpace,
        BareKey::Esc => Keysym::Escape,
        BareKey::Delete => Keysym::Delete,
        BareKey::Insert => Keysym::Insert,
        BareKey::Home => Keysym::Home,
        BareKey::End => Keysym::End,
        BareKey::PageUp => Keysym::Page_Up,
        BareKey::PageDown => Keysym::Page_Down,
        BareKey::Left => Keysym::Left,
        BareKey::Right => Keysym::Right,
        BareKey::Up => Keysym::Up,
        BareKey::Down => Keysym::Down,
        BareKey::PrintScreen => Keysym::Print,
        BareKey::Pause => Keysym::Pause,
        BareKey::Menu => Keysym::Menu,
    })
}

#[cfg(test)]
#[path = "../unit/keymap.rs"]
mod tests;
