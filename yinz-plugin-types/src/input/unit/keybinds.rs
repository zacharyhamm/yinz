use super::*;

fn key(letter: char) -> KeyWithModifier {
    KeyWithModifier::new(BareKey::Char(letter))
}

fn switch(mode: InputMode) -> Action {
    Action::SwitchToMode { input_mode: mode }
}

fn quit_shortcut(keybinds: &KeybindsVec) -> Option<Vec<KeyWithModifier>> {
    shortcut_for_action(keybinds, InputMode::Normal, |action| {
        matches!(action, Action::Quit)
    })
}

#[test]
fn shortcut_prefers_a_direct_binding_and_sorts_keys() {
    let keybinds = vec![
        (
            InputMode::Normal,
            vec![
                (key('z'), vec![Action::Quit]),
                (key('a'), vec![switch(InputMode::Pane)]),
                (key('x'), vec![Action::NoOp, Action::Quit]),
            ],
        ),
        (InputMode::Pane, vec![(key('a'), vec![Action::Quit])]),
    ];
    assert_eq!(quit_shortcut(&keybinds), Some(vec![key('x')]));
    assert_eq!(
        shortcut_for_action(&keybinds, InputMode::Pane, |action| matches!(
            action,
            Action::Quit
        )),
        Some(vec![key('a')])
    );
}

#[test]
fn shortcut_orders_equal_length_routes_by_keys() {
    let keybinds = vec![
        (
            InputMode::Normal,
            vec![
                (key('b'), vec![switch(InputMode::Tab)]),
                (key('c'), vec![switch(InputMode::Pane)]),
                (key('a'), vec![switch(InputMode::Pane)]),
            ],
        ),
        (InputMode::Tab, vec![(key('a'), vec![Action::Quit])]),
        (
            InputMode::Pane,
            vec![
                (key('z'), vec![Action::Quit]),
                (key('y'), vec![Action::Quit]),
            ],
        ),
    ];
    assert_eq!(quit_shortcut(&keybinds), Some(vec![key('a'), key('y')]));
}

#[test]
fn shortcut_prefers_a_shorter_route_from_a_later_mode() {
    let keybinds = vec![
        (
            InputMode::Normal,
            vec![
                (key('a'), vec![switch(InputMode::Pane)]),
                (key('b'), vec![switch(InputMode::Tab)]),
            ],
        ),
        (
            InputMode::Pane,
            vec![(key('a'), vec![switch(InputMode::Resize)])],
        ),
        (InputMode::Resize, vec![(key('a'), vec![Action::Quit])]),
        (InputMode::Tab, vec![(key('z'), vec![Action::Quit])]),
    ];
    assert_eq!(quit_shortcut(&keybinds), Some(vec![key('b'), key('z')]));
}

#[test]
fn shortcut_handles_cycles_missing_modes_and_unbound_actions() {
    let mut keybinds = vec![
        (
            InputMode::Normal,
            vec![(
                key('a'),
                vec![switch(InputMode::Pane), switch(InputMode::Tab)],
            )],
        ),
        (
            InputMode::Pane,
            vec![(key('b'), vec![switch(InputMode::Normal)])],
        ),
    ];
    assert_eq!(quit_shortcut(&keybinds), None);
    keybinds[1].1.push((key('c'), vec![Action::Quit]));
    assert_eq!(quit_shortcut(&keybinds), Some(vec![key('a'), key('c')]));
    assert_eq!(quit_shortcut(&vec![]), None);
}

#[test]
fn shortcut_accepts_four_keys_but_not_five() {
    let mut keybinds = vec![
        (
            InputMode::Normal,
            vec![(key('a'), vec![switch(InputMode::Pane)])],
        ),
        (
            InputMode::Pane,
            vec![(key('b'), vec![switch(InputMode::Tab)])],
        ),
        (
            InputMode::Tab,
            vec![(key('c'), vec![switch(InputMode::Resize)])],
        ),
        (
            InputMode::Resize,
            vec![(key('d'), vec![switch(InputMode::Scroll)])],
        ),
        (InputMode::Scroll, vec![(key('e'), vec![Action::Quit])]),
    ];
    assert_eq!(quit_shortcut(&keybinds), None);
    keybinds[3].1[0].1.push(Action::Quit);
    assert_eq!(
        quit_shortcut(&keybinds),
        Some(vec![key('a'), key('b'), key('c'), key('d')])
    );
}

/// A palette holds Locked mode, so opening one is not a way out of it.
#[test]
fn opening_a_palette_does_not_leave_locked_mode() {
    use InputMode::{Locked, Normal};
    let escapes =
        |actions: &[Action]| can_leave_locked([(Locked, &key('a'), actions)], Locked, true, None);
    for open in [
        Action::ToggleCommandPalette,
        Action::OpenAgents,
        Action::OpenSessions,
    ] {
        assert!(!escapes(std::slice::from_ref(&open)), "{open:?}");
        assert!(!escapes(&[open.clone(), switch(Normal)]), "{open:?}");
        assert!(escapes(&[switch(Normal), open.clone()]), "{open:?}");
        assert!(
            !escapes(&[switch(Normal), open.clone(), switch(Locked)]),
            "{open:?}"
        );
    }
}

#[test]
fn unbound_keys_never_type_into_a_pane_while_choosing_a_command() {
    use strum::IntoEnumIterator;

    for mode in InputMode::iter() {
        let input = "文".as_bytes().to_vec();
        let expected = match mode {
            InputMode::Normal | InputMode::Locked => continue,
            InputMode::RenameTab => Action::TabNameInput {
                input: input.clone(),
            },
            InputMode::RenamePane => Action::PaneNameInput {
                input: input.clone(),
            },
            InputMode::EnterSearch => Action::SearchInput {
                input: input.clone(),
            },
            _ => Action::NoOp,
        };
        let mut bindings = Keybinds::default();
        for present in [false, true] {
            if present {
                bindings
                    .get_input_mode_mut(&mode)
                    .insert(key('a'), vec![Action::Quit]);
            }
            let actions = bindings.get_actions_for_key_in_mode_or_default_action(
                &mode,
                &key('文'),
                input.clone(),
                InputMode::Normal,
                false,
            );
            assert_eq!(
                actions.as_slice(),
                std::slice::from_ref(&expected),
                "{mode:?}, present={present}"
            );
        }
    }
}

#[test]
fn unbound_input_keeps_its_exact_bytes_in_the_default_and_locked_modes() {
    let unbound = Keybinds::default();
    for (mode, default) in [
        (InputMode::Normal, InputMode::Normal),
        (InputMode::Locked, InputMode::Normal),
        (InputMode::Pane, InputMode::Pane),
    ] {
        for (key, bytes, kitty) in [
            (KeyWithModifier::new(BareKey::Enter), vec![13], false),
            (key('z').with_ctrl_modifier(), vec![26], false),
            (key('中'), "中".as_bytes().to_vec(), false),
            (
                KeyWithModifier::new(BareKey::F(32)),
                b"\x1b[57395u".to_vec(),
                true,
            ),
        ] {
            let actions = unbound.get_actions_for_key_in_mode_or_default_action(
                &mode,
                &key,
                bytes.clone(),
                default,
                kitty,
            );
            assert_eq!(
                actions,
                [Action::Write {
                    key_with_modifier: Some(key),
                    bytes,
                    is_kitty_keyboard_protocol: kitty,
                }]
            );
        }
    }
}
