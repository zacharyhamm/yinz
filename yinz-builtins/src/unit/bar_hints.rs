use super::*;
use yinz_plugin_sdk::types::input::layout::PluginAlias;

fn mode(mode: InputMode, bindings: Vec<Binding>) -> ModeInfo {
    ModeInfo {
        mode,
        keybinds: vec![(mode, bindings)],
        ..Default::default()
    }
}

fn binding(key: &str, actions: Vec<Action>) -> Binding {
    (key.parse().unwrap(), actions)
}

fn keys<'a>(hints: &'a [Hint], label: &str) -> &'a [KeyWithModifier] {
    &hints.iter().find(|hint| hint.0 == label).unwrap().2
}

fn launch(cwd: &str) -> Action {
    Action::LaunchOrFocusPlugin {
        plugin: RunPluginOrAlias::Alias(PluginAlias {
            name: "configuration".into(),
            initial_cwd: Some(cwd.into()),
            ..Default::default()
        }),
        should_float: false,
        move_to_focused_tab: false,
        should_open_in_place: false,
        close_replaced_pane: false,
        skip_cache: false,
        tab_id: None,
    }
}

#[test]
fn configure_deduplicates_serialized_launch_and_nested_write_keys() {
    for (cwd, wrapped, expected) in [
        ("/second", false, "c"),
        ("/first", false, "Ctrl b"),
        ("/first", true, "Ctrl b"),
    ] {
        let write = |key: &str| {
            let action = Action::Write {
                key_with_modifier: Some(key.parse().unwrap()),
                bytes: vec![65],
                is_kitty_keyboard_protocol: false,
            };
            if wrapped {
                Action::SkipConfirm {
                    action: Box::new(action),
                }
            } else {
                action
            }
        };
        let mi = mode(
            InputMode::Session,
            vec![
                binding("c", vec![write("Shift a"), launch(cwd)]),
                binding("Ctrl b", vec![write("A"), launch("/first")]),
            ],
        );
        assert_eq!(
            keys(&hints_for_mode(&mi, true), "Configure"),
            &[expected.parse().unwrap()]
        );
    }
}

#[cfg(unix)]
#[test]
fn unserializable_actions_still_supply_eligible_keys() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let Action::LaunchOrFocusPlugin { mut plugin, .. } = launch("/first") else {
        unreachable!()
    };
    let RunPluginOrAlias::Alias(alias) = &mut plugin else {
        unreachable!()
    };
    alias.initial_cwd = Some(OsString::from_vec(vec![255]).into());
    let mut action = launch("/first");
    if let Action::LaunchOrFocusPlugin {
        plugin: location, ..
    } = &mut action
    {
        *location = plugin;
    }
    let mi = mode(
        InputMode::Session,
        vec![
            binding("Ctrl b", vec![action.clone()]),
            binding("c", vec![action]),
        ],
    );
    assert_eq!(
        keys(&hints_for_mode(&mi, true), "Configure"),
        &["c".parse().unwrap()]
    );
}

#[test]
fn scrolling_hints_keep_line_page_and_half_page_keys_in_the_same_direction_order() {
    use Action::*;
    for input in [InputMode::Scroll, InputMode::Search] {
        let mi = mode(
            input,
            vec![
                binding("a", vec![ScrollUp]),
                binding("b", vec![PageScrollUp]),
                binding("c", vec![HalfPageScrollUp]),
                binding("d", vec![HalfPageScrollDown]),
                binding("e", vec![PageScrollDown]),
                binding("f", vec![ScrollDown]),
            ],
        );
        let hints = hints_for_mode(&mi, true);
        let shortcuts = |label| {
            keys(&hints, label)
                .iter()
                .map(|key| key.bare_key)
                .collect::<Vec<_>>()
        };
        let ordered = ['f', 'a', 'e', 'b', 'd', 'c'].map(BareKey::Char);
        if input == InputMode::Scroll {
            assert_eq!(shortcuts("Scroll"), ordered);
        } else {
            assert_eq!(shortcuts("Scroll"), ordered[..2]);
            assert_eq!(shortcuts("Scroll page"), ordered[2..4]);
            assert_eq!(shortcuts("Scroll half page"), ordered[4..]);
        }
    }
}

#[test]
fn rename_modes_show_distinct_keys_for_selecting_a_pane_and_finishing() {
    for input_mode in [InputMode::RenamePane, InputMode::RenameTab] {
        let mut mi = mode(
            input_mode,
            vec![
                binding("Enter", vec![switch_mode(InputMode::Normal)]),
                binding(
                    "Alt h",
                    vec![Action::MoveFocus {
                        direction: Direction::Left,
                    }],
                ),
            ],
        );
        mi.base_mode = Some(InputMode::Normal);
        let hints = hints_for_mode(&mi, true);
        assert_eq!(keys(&hints, "When done"), &["Enter".parse().unwrap()]);
        assert_eq!(keys(&hints, "Select pane"), &["Alt h".parse().unwrap()]);
    }
}

#[test]
fn action_lookup_distinguishes_first_exact_and_membership() {
    use Action::*;
    let mut mi = mode(
        InputMode::Session,
        vec![
            binding("z", vec![switch_mode(InputMode::Locked)]),
            binding("a", vec![switch_mode(InputMode::Locked)]),
            binding(
                "x",
                vec![ToggleCommandPalette, switch_mode(InputMode::Locked)],
            ),
            binding(
                "p",
                vec![switch_mode(InputMode::Locked), ToggleCommandPalette],
            ),
            binding("d", vec![Detach, NoOp]),
            binding("n", vec![NoOp, launch("/first")]),
        ],
    );
    mi.base_mode = Some(InputMode::Locked);
    let hints = hints_for_mode(&mi, true);
    assert_eq!(keys(&hints, "Select pane"), &["z".parse().unwrap()]);
    assert_eq!(keys(&hints, "Command palette"), &["p".parse().unwrap()]);
    assert!(keys(&hints, "Detach").is_empty());
    assert_eq!(keys(&hints, "Configure"), &["n".parse().unwrap()]);
    mi.keybinds[0]
        .1
        .push(binding("Enter", vec![switch_mode(InputMode::Locked)]));
    assert_eq!(
        keys(&hints_for_mode(&mi, true), "Select pane"),
        &["Enter".parse().unwrap()]
    );

    let mi = mode(
        InputMode::Select,
        vec![
            binding("Ctrl b", vec![Copy, NoOp]),
            binding("c", vec![Copy, NoOp]),
            binding("a", vec![NoOp, Copy]),
        ],
    );
    assert_eq!(
        keys(&hints_for_mode(&mi, true), "Copy and exit"),
        &["c".parse().unwrap()]
    );
    let mi = mode(InputMode::Agent, vec![binding("a", vec![NoOp, OpenAgents])]);
    assert_eq!(
        keys(&hints_for_mode(&mi, true), "Agents"),
        &["a".parse().unwrap()]
    );
    let mi = mode(
        InputMode::Session,
        vec![binding("s", vec![NoOp, OpenSessions])],
    );
    assert_eq!(
        keys(&hints_for_mode(&mi, true), "Switch session"),
        &["s".parse().unwrap()]
    );
}

#[test]
fn switch_session_is_named_only_when_bound() {
    use Action::*;
    let render = |_, label: &str, _: &[KeyWithModifier]| (format!("[{label}]"), label.len() + 2);
    let detach = binding("d", vec![Detach]);
    let palette = binding(
        "p",
        vec![switch_mode(InputMode::Normal), ToggleCommandPalette],
    );
    let sessions = binding("s", vec![switch_mode(InputMode::Normal), OpenSessions]);
    let unbound = mode(InputMode::Session, vec![detach.clone(), palette.clone()]);
    assert_eq!(
        render_hints(&unbound, 80, true, render).0,
        "[Detach][Command palette]"
    );
    let bound = mode(InputMode::Session, vec![detach, palette, sessions]);
    assert_eq!(
        render_hints(&bound, 80, true, render).0,
        "[Detach][Command palette][Switch session]"
    );
}

#[test]
fn pane_hints_show_independent_right_and_down_split_bindings() {
    let split = |direction| vec![new_pane(Some(direction)), switch_mode(InputMode::Normal)];
    let mi = mode(
        InputMode::Pane,
        vec![
            binding("x", split(Direction::Right)),
            binding("y", split(Direction::Down)),
        ],
    );
    let hints = hints_for_mode(&mi, true);
    assert_eq!(keys(&hints, "Split Right"), &["x".parse().unwrap()]);
    assert_eq!(keys(&hints, "Split Down"), &["y".parse().unwrap()]);
}

#[test]
fn tab_group_settings_filter_entire_bindings_and_preserve_arrow_preference() {
    use Action::*;
    let mut mi = mode(
        InputMode::Tab,
        vec![
            binding("Left", vec![GoToPreviousTab, NewTabGroup]),
            binding("h", vec![GoToPreviousTab]),
            binding("Right", vec![GoToNextTab]),
            binding("g", vec![NewTabGroup]),
            binding("p", vec![GoToPreviousTabGroup]),
            binding("m", vec![MovePaneToNextTabGroup]),
            binding("b", vec![BreakPane, switch_mode(InputMode::Normal)]),
            binding("[", vec![BreakPaneLeft, switch_mode(InputMode::Normal)]),
            binding("]", vec![BreakPaneRight, switch_mode(InputMode::Normal)]),
            binding(
                "1",
                vec![
                    CloseTab,
                    GoToTabInGroup {
                        index: yinz_plugin_sdk::types::internal_ids::TabNumber::new(1),
                    },
                ],
            ),
        ],
    );
    let enabled = hints_for_mode(&mi, true);
    assert_eq!(
        keys(&enabled, "Break pane to new tab"),
        &["b".parse().unwrap()]
    );
    assert_eq!(
        keys(&enabled, "Break pane left/right"),
        &["[".parse().unwrap(), "]".parse().unwrap()]
    );
    assert_eq!(
        keys(&enabled, "Change focus"),
        &["Left".parse().unwrap(), "Right".parse().unwrap()]
    );
    let no_navigation = hints_for_mode(&mi, false);
    assert!(keys(&no_navigation, "Switch group").is_empty());
    assert_eq!(keys(&no_navigation, "New group"), &["g".parse().unwrap()]);
    assert_eq!(
        keys(&no_navigation, "Move pane to group"),
        &["m".parse().unwrap()]
    );
    mi.tab_groups = Some(false);
    let disabled = hints_for_mode(&mi, true);
    assert_eq!(
        keys(&disabled, "Change focus"),
        &["h".parse().unwrap(), "Right".parse().unwrap()]
    );
    assert_eq!(keys(&disabled, "Close"), &["1".parse().unwrap()]);
    for label in ["New group", "Switch group", "Move pane to group"] {
        assert!(keys(&disabled, label).is_empty());
    }
}

#[test]
fn fit_uses_renderer_measurements_and_whole_fragments() {
    let mi = mode(
        InputMode::Move,
        vec![
            binding(
                "h",
                vec![Action::MovePane {
                    direction: Some(Direction::Left),
                }],
            ),
            binding("Enter", vec![switch_mode(InputMode::Normal)]),
        ],
    );
    let render = |first, label: &str, _: &[KeyWithModifier]| {
        let prefix = if first { "[" } else { "/" };
        (format!("{prefix}{label}"), label.len() + 2)
    };
    for (width, expected, len) in [
        (28, "[Switch Location/When done", 28),
        (27, "[Move/Back", 12),
        (12, "[Move/Back", 12),
        (11, "[Move ... ", 11),
        (10, " ... ", 5),
        (5, " ... ", 5),
        (4, "", 0),
        (0, "", 0),
    ] {
        assert_eq!(
            render_hints(&mi, width, false, render),
            (expected.into(), len)
        );
    }
    let mut missing = mi;
    missing.keybinds[0].1.remove(0);
    assert_eq!(
        render_hints(&missing, 12, false, render),
        ("[When done".into(), 11)
    );
    for mode in [InputMode::Normal, InputMode::Locked, InputMode::Prompt] {
        missing.mode = mode;
        assert!(hints_for_mode(&missing, true).is_empty());
    }
}
