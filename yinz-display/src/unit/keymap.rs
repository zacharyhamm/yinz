use super::*;

const US: (&str, &str) = ("us", "");

fn compile(text: &str) -> xkb::Keymap {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let (format, flags) = (xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS);
    xkb::Keymap::new_from_string(&context, text.to_owned(), format, flags).unwrap()
}

fn layout((layout, variant): (&str, &str)) -> Keymap {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
    let keymap = xkb::Keymap::new_from_names(&context, "", "", layout, variant, None, flags);
    Keymap::new(&keymap.unwrap()).unwrap()
}

/// What a stroke types for an app that has this keymap.
fn typed(keymap: &xkb::Keymap, stroke: Stroke) -> Keysym {
    let mut state = xkb::State::new(keymap);
    let mask = |held: bool, name: &str| u32::from(held) << keymap.mod_get_index(name);
    let held = mask(stroke.shift, xkb::MOD_NAME_SHIFT)
        | mask(stroke.level3, xkb::MOD_NAME_ISO_LEVEL3_SHIFT);
    state.update_mask(held, 0, 0, 0, 0, 0);
    state.key_get_one_sym(stroke.key)
}

fn character(character: char) -> Keysym {
    symbol(BareKey::Char(character)).unwrap()
}

#[test]
fn every_key_of_a_keyboard_types_its_symbol() {
    let mut keymap = layout(US);
    let app = compile(&keymap.extended());
    let mut keys: Vec<_> = (' '..='~').map(BareKey::Char).collect();
    keys.extend((1..=12).map(BareKey::F));
    keys.extend([
        BareKey::Enter,
        BareKey::Tab,
        BareKey::Backspace,
        BareKey::Esc,
        BareKey::Delete,
        BareKey::Insert,
        BareKey::Home,
        BareKey::End,
        BareKey::PageUp,
        BareKey::PageDown,
        BareKey::Left,
        BareKey::Right,
        BareKey::Up,
        BareKey::Down,
        BareKey::PrintScreen,
        BareKey::Pause,
        BareKey::Menu,
    ]);
    for key in keys {
        let symbol = symbol(key).unwrap();
        let (stroke, text) = keymap.find(symbol);
        assert_eq!(text, None, "{key:?} needs no other keymap");
        assert_eq!(typed(&app, stroke), symbol, "{key:?}");
    }
    let (a, upper) = (keymap.find(Keysym::a).0, keymap.find(Keysym::A).0);
    assert_eq!((a.shift, upper), (false, Stroke { shift: true, ..a }));
}

#[test]
fn a_symbol_on_the_third_level_needs_its_modifier() {
    let mut keymap = layout(("de", ""));
    let (stroke, text) = keymap.find(Keysym::at);
    assert_eq!((stroke.shift, stroke.level3, text), (false, true, None));
}

#[test]
fn a_missing_symbol_gets_a_key_and_keeps_it_while_it_is_used() {
    let mut keymap = layout(US);
    let missing: Vec<_> = "éÉжЖ漢😀\u{200d}".chars().map(character).collect();
    let mut app = None;
    for symbol in &missing {
        let (stroke, text) = keymap.find(*symbol);
        let keymap = compile(&text.expect("the app needs another keymap"));
        assert_eq!(typed(&keymap, stroke), *symbol);
        app = Some(keymap);
    }
    // The last keymap has all of them, and everything that was there before.
    let app = app.unwrap();
    for symbol in missing.iter().chain([&Keysym::a, &Keysym::Return]) {
        let (stroke, text) = keymap.find(*symbol);
        assert_eq!((typed(&app, stroke), text), (*symbol, None));
    }

    // No function key above F12 is in the keymap, and so many take every spare key.
    let kept = missing[0];
    for number in 13..=35 {
        let function = symbol(BareKey::F(number)).unwrap();
        for symbol in [function, kept] {
            let (stroke, text) = keymap.find(symbol);
            assert_eq!(text.is_some(), symbol == function, "{symbol:?}");
            if let Some(text) = text {
                let app = compile(&text);
                assert_eq!(typed(&app, stroke), symbol);
                assert_eq!(typed(&app, keymap.find(kept).0), kept);
            }
        }
    }
    // One that had to go comes back.
    let (stroke, text) = keymap.find(missing[1]);
    assert_eq!(typed(&compile(&text.unwrap()), stroke), missing[1]);
}

#[test]
fn keys_that_change_others_and_control_characters_type_nothing() {
    for key in [
        BareKey::CapsLock,
        BareKey::NumLock,
        BareKey::ScrollLock,
        BareKey::F(0),
        BareKey::F(36),
        BareKey::Char('\u{1}'),
        BareKey::Char('\u{9f}'),
    ] {
        assert_eq!(symbol(key), None, "{key:?}");
    }
}
