use super::*;

#[test]
fn keys_yinz_has_no_name_for_are_dropped_not_read_as_escape() {
    let event = |key| KeyEvent {
        key,
        modifiers: Modifiers::empty(),
    };
    // A numpad digit is the digit; it used to come out as Esc and cancel the mode.
    assert_eq!(
        cast_termwiz_key(event(KeyCode::Numpad5), b"", |_| false),
        Some(KeyWithModifier::new(BareKey::Char('5')))
    );
    assert_eq!(
        cast_termwiz_key(event(KeyCode::KeyPadPageUp), b"", |_| false),
        Some(KeyWithModifier::new(BareKey::PageUp))
    );
    assert_eq!(
        cast_termwiz_key(event(KeyCode::Menu), b"", |_| false),
        Some(KeyWithModifier::new(BareKey::Menu))
    );
    for unnamed in [
        KeyCode::VolumeUp,
        KeyCode::MediaPlayPause,
        KeyCode::BrowserBack,
        KeyCode::LeftShift,
        KeyCode::Select,
    ] {
        assert_eq!(cast_termwiz_key(event(unnamed), b"", |_| false), None);
    }
    assert!(parse_keys(b"").is_empty());
}

#[test]
fn escape_is_disambiguated_only_in_kitty_mode() {
    let escape = KeyWithModifier::new(BareKey::Esc);
    assert_eq!(serialize_kitty(&escape).as_deref(), Some("\x1b[27;1u"));
    assert_eq!(serialize_non_kitty(&escape).as_deref(), Some("\x1b"));
    assert_eq!(
        serialize_kitty(&KeyWithModifier::new(BareKey::Down)).as_deref(),
        Some("\x1b[B")
    );
    assert_eq!(
        serialize_kitty(&KeyWithModifier::new(BareKey::Enter)).as_deref(),
        Some("\r")
    );
}

#[test]
fn terminal_keys_preserve_bytes_and_binding_precedence() {
    let enter = KeyEvent {
        key: KeyCode::Enter,
        modifiers: Modifiers::empty(),
    };
    let ctrl_j = KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier();
    assert_eq!(
        cast_termwiz_key(enter.clone(), b"\n", |key| key == &ctrl_j),
        Some(ctrl_j.clone())
    );
    assert_eq!(
        cast_termwiz_key(enter, b"\n", |_| false),
        Some(KeyWithModifier::new(BareKey::Enter))
    );
    assert_eq!(
        cast_termwiz_key(
            KeyEvent {
                key: KeyCode::Char('h'),
                modifiers: Modifiers::CTRL,
            },
            b"\x08",
            |_| panic!("only line feed consults bindings"),
        ),
        Some(KeyWithModifier::new(BareKey::Char('h')).with_ctrl_modifier())
    );
    // The existing encoder keeps Ctrl-J as line feed, including in Kitty mode.
    assert_eq!(serialize_kitty(&ctrl_j).as_deref(), Some("\n"));
    assert_eq!(serialize_non_kitty(&ctrl_j).as_deref(), Some("\n"));
    assert_eq!(
        bare_key_from_bytes_with_u(b"1114111"),
        Some(BareKey::Char('\u{10ffff}'))
    );
    for invalid in [b"1114112".as_slice(), b"55296", b"-1", b"4294967296"] {
        assert_eq!(bare_key_from_bytes_with_u(invalid), None);
    }
    assert_eq!(
        parse_keys(b"a"),
        vec![KeyWithModifier::new(BareKey::Char('a'))]
    );
}

#[test]
fn native_character_encoding_preserves_resolved_text_and_binding_modifiers() {
    for character in ['a', 'A', 'é', 'É', 'ß'] {
        let key = KeyWithModifier::new(BareKey::Char(character)).with_shift_modifier();
        assert_eq!(serialize_native_key(&key), Some(character.to_string()));
        assert!(key.key_modifiers.contains(&KeyModifier::Shift));
    }
}

/// The chord a legacy terminal's bytes for `key` are read as, with only `key` bound.
fn legacy_round_trip(parser: &mut InputParser, key: &KeyWithModifier) -> Option<KeyWithModifier> {
    let bytes = serialize_non_kitty(key)?;
    let mut events = Vec::new();
    parser.parse(bytes.as_bytes(), |event| events.push(event), false);
    match <[InputEvent; 1]>::try_from(events).ok()? {
        [InputEvent::Key(event)] => cast_termwiz_key(event, bytes.as_bytes(), |bound| bound == key),
        _ => None,
    }
}

fn legacy_delivery_mismatch(parser: &mut InputParser, key: &KeyWithModifier) -> Option<String> {
    let received = legacy_round_trip(parser, key);
    let has = |modifier| key.key_modifiers.contains(&modifier);
    let uppercase = matches!(key.bare_key, BareKey::Char(c) if c.is_ascii_uppercase());
    let ctrl_shift = has(KeyModifier::Ctrl) && (has(KeyModifier::Shift) || uppercase);
    let expected = received.as_ref() == Some(key) && !ctrl_shift;
    (key.legacy_terminal_can_send() != expected)
        .then(|| format!("{key:?}: expected {expected}, the bytes read as {received:?}"))
}

fn modifier_sets() -> impl Iterator<Item = BTreeSet<KeyModifier>> {
    const ALL: [KeyModifier; 4] = [
        KeyModifier::Ctrl,
        KeyModifier::Alt,
        KeyModifier::Shift,
        KeyModifier::Super,
    ];
    (0..16).map(|set| {
        ALL.into_iter()
            .enumerate()
            .filter_map(|(bit, modifier)| (set & (1 << bit) != 0).then_some(modifier))
            .collect()
    })
}

/// Every named key. The match makes a new variant fail to compile until it joins the list.
fn named_keys() -> Vec<BareKey> {
    let named = vec![
        BareKey::PageDown,
        BareKey::PageUp,
        BareKey::Left,
        BareKey::Down,
        BareKey::Up,
        BareKey::Right,
        BareKey::Home,
        BareKey::End,
        BareKey::Backspace,
        BareKey::Delete,
        BareKey::Insert,
        BareKey::Tab,
        BareKey::Esc,
        BareKey::Enter,
        BareKey::CapsLock,
        BareKey::ScrollLock,
        BareKey::NumLock,
        BareKey::PrintScreen,
        BareKey::Pause,
        BareKey::Menu,
    ];
    for key in &named {
        match key {
            BareKey::F(_) | BareKey::Char(_) => unreachable!("covered by range"),
            BareKey::PageDown
            | BareKey::PageUp
            | BareKey::Left
            | BareKey::Down
            | BareKey::Up
            | BareKey::Right
            | BareKey::Home
            | BareKey::End
            | BareKey::Backspace
            | BareKey::Delete
            | BareKey::Insert
            | BareKey::Tab
            | BareKey::Esc
            | BareKey::Enter
            | BareKey::CapsLock
            | BareKey::ScrollLock
            | BareKey::NumLock
            | BareKey::PrintScreen
            | BareKey::Pause
            | BareKey::Menu => {},
        }
    }
    named
}

#[test]
fn legacy_terminal_delivery_matches_the_codec() {
    let mut parser = InputParser::new();
    let keys: Vec<BareKey> = (0..128u8)
        .map(char::from)
        .chain([
            '\u{80}', '\u{9b}', 'é', 'É', 'ß', 'ж', '項', '←', '😀', '\u{e000}',
        ])
        .map(BareKey::Char)
        .chain((0..=255).map(BareKey::F))
        .chain(named_keys())
        .collect();
    let mismatches: Vec<_> = keys
        .into_iter()
        .flat_map(|key| {
            modifier_sets().map(move |set| KeyWithModifier::new_with_modifiers(key, set))
        })
        .filter_map(|key| legacy_delivery_mismatch(&mut parser, &key))
        .collect();
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));

    // Enter sends a carriage return, so binding Ctrl j does not take it over.
    let ctrl_j = KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier();
    let enter = KeyWithModifier::new(BareKey::Enter);
    let bytes = serialize_non_kitty(&enter).unwrap();
    let mut events = Vec::new();
    parser.parse(bytes.as_bytes(), |event| events.push(event), false);
    let [InputEvent::Key(event)] = events.as_slice() else {
        panic!("{events:?}");
    };
    let received = cast_termwiz_key(event.clone(), bytes.as_bytes(), |key| *key == ctrl_j);
    assert_eq!(received, Some(enter));
}

#[hegel::test]
fn legacy_terminal_delivery_matches_the_codec_for_any_character(tc: hegel::TestCase) {
    thread_local! {
        // Building the parser's key map is slow.
        static PARSER: std::cell::RefCell<InputParser> = std::cell::RefCell::new(InputParser::new());
    }
    let character = tc.draw(hegel::generators::characters());
    let mismatches: Vec<_> = PARSER.with_borrow_mut(|parser| {
        modifier_sets()
            .map(|set| KeyWithModifier::new_with_modifiers(BareKey::Char(character), set))
            .filter_map(|key| legacy_delivery_mismatch(parser, &key))
            .collect()
    });
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn mixed_input_accounts_for_every_raw_byte_once_at_every_read_boundary() {
    let mouse = b"\x1b[<0;42;7M";
    let paste = b"\x1b[200~a\xff\r\n\x1b[201~";
    let parts: [&[u8]; 6] = ["中".as_bytes(), mouse, b"\x1b[I", paste, b"\x1b[O", b"z"];
    let input = parts.concat();
    let key = |c| {
        Some(InputEvent::Key(KeyEvent {
            key: KeyCode::Char(c),
            modifiers: Modifiers::empty(),
        }))
    };
    for split in 0..=input.len() {
        let mut parser = InputParser::new();
        let mut events = Vec::new();
        let mut on_event = |event, n| events.push((event, n));
        parser.parse_with_consumed(&input[..split], &mut on_event, true);
        parser.parse_with_consumed(&input[split..], &mut on_event, true);
        parser.parse_with_consumed(&[], on_event, false);
        let counts: Vec<_> = events.iter().map(|(_, n)| *n).collect();
        assert_eq!(counts, parts.map(<[u8]>::len), "split {split}");
        assert_eq!(events[0].0, key('中'));
        assert!(matches!(events[1].0, Some(InputEvent::Mouse(_))));
        assert_eq!(events[2].0, Some(InputEvent::FocusGained));
        // U+FFFD occupies three bytes, but only one byte was consumed on input.
        assert_eq!(events[3].0, Some(InputEvent::Paste("a\u{fffd}\r\n".into())));
        assert_eq!(events[4].0, Some(InputEvent::FocusLost));
        assert_eq!(events[5].0, key('z'));
    }
}

#[test]
fn ctrl_space_round_trips_natively_and_shares_a_legacy_byte_with_ctrl_at() {
    let key: KeyWithModifier = "Ctrl Space".parse().unwrap();
    assert_eq!(serialize_native_key(&key).as_deref(), Some("\x1b[32;5u"));
    assert_eq!(key_from_bytes_with_u(b"32", b"5"), Some(key.clone()));
    for chord in [key, "Ctrl @".parse().unwrap()] {
        assert_eq!(serialize_non_kitty(&chord).as_deref(), Some("\0"));
    }
}
