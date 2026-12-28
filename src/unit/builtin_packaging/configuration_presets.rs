use std::collections::BTreeSet;
use yinz_builtins::{
    configuration::Configuration,
    configuration_ownership::{generated_slots, Excluded, Exclusion, PendingPreset, Record},
    configuration_presets::{generate, Preset},
    configuration_rebind::{
        BindingConflict, BindingEdits, Conflict, FamilyOwnership, Intent, ManagedKey,
        ManagedOwnership, ModifierField, Modifiers, RebindDraft, RebindPlan, WriteTarget,
        SUGGESTED_UNLOCK_KEYS,
    },
};
use yinz_config::config::Config;
use yinz_plugin_sdk::{
    testing::{parent, Harness},
    Actor, Event, PluginCommand, TypedReply,
};
use yinz_types::{
    data::{
        BareKey, InputMode, InputMode::*, KeyModifier, KeyWithModifier, ModeInfo,
        PluginCapabilities, RebindOutcome,
    },
    geometry::{Direction, Resize},
    input::{actions::Action, keybinds::Keybinds},
};
use KeyModifier::{Alt, Ctrl, Super};

#[test]
fn preset_goldens_match() {
    use Preset::{Default, UnlockFirst};

    for (preset, primary, secondary, expected) in [
        (
            Default,
            "Ctrl",
            "Alt",
            include_str!("fixtures/keybind-presets/default-ctrl-alt.kdl"),
        ),
        (
            Default,
            "",
            "Alt",
            include_str!("fixtures/keybind-presets/default-no-primary.kdl"),
        ),
        (
            Default,
            "Ctrl",
            "",
            include_str!("fixtures/keybind-presets/default-no-secondary.kdl"),
        ),
        (
            Default,
            "",
            "",
            include_str!("fixtures/keybind-presets/default-no-modifiers.kdl"),
        ),
        (
            Default,
            "Ctrl",
            "Ctrl",
            include_str!("fixtures/keybind-presets/default-ctrl-ctrl.kdl"),
        ),
        (
            Default,
            "Ctrl",
            "Shift",
            include_str!("fixtures/keybind-presets/default-ctrl-shift.kdl"),
        ),
        (
            UnlockFirst,
            "Ctrl",
            "Alt",
            include_str!("fixtures/keybind-presets/unlock-first-ctrl-alt.kdl"),
        ),
        (
            UnlockFirst,
            "",
            "",
            include_str!("fixtures/keybind-presets/unlock-first-no-modifiers.kdl"),
        ),
        (
            UnlockFirst,
            "Ctrl",
            "Alt Shift",
            include_str!("fixtures/keybind-presets/unlock-first-ctrl-alt-shift.kdl"),
        ),
    ] {
        let case = format!("{preset:?} ({primary:?}, {secondary:?})");
        for _ in 0..2 {
            assert_eq!(
                generate(preset, &named(primary), &named(secondary)),
                expected,
                "{case}"
            );
        }
    }
}

fn named(modifiers: &str) -> Modifiers {
    modifiers
        .split_whitespace()
        .map(|key| key.parse().unwrap())
        .collect()
}

fn preset(locked: bool) -> Preset {
    if locked {
        Preset::UnlockFirst
    } else {
        Preset::Default
    }
}

#[test]
fn every_preset_parses_with_palette_agent_selection_and_notifications() {
    for (primary, secondary, locked) in [
        ("Ctrl", "Alt", false),
        ("Ctrl", "Alt", true),
        ("Alt", "Ctrl", true),
        ("", "Alt", false),
        ("Ctrl", "", false),
        ("", "", false),
        ("Ctrl", "Ctrl", false),
        ("Ctrl Shift", "Alt Super", false),
        ("Ctrl", "Alt Shift", false),
    ] {
        let source = generate(preset(locked), &named(primary), &named(secondary));
        for plugin in ["session-manager", "layout-manager", "plugin-manager"] {
            assert!(!source.contains(plugin));
        }
        let config = Config::from_kdl(&source, None).unwrap();
        let saved = Config::from_kdl(&config.to_string(false).unwrap(), None).unwrap();
        let key = |s: &str| -> KeyWithModifier { s.parse().unwrap() };
        let return_key = key(&format!("{secondary} u"));
        for config in [&config, &saved] {
            if locked {
                assert_eq!(config.options.default_mode, Some(InputMode::Locked));
                for mode in [InputMode::Normal, InputMode::Pane, InputMode::Scroll] {
                    assert_eq!(
                        config.keybinds.0[&mode][&key("Esc")],
                        vec![switch(InputMode::Locked)]
                    );
                }
                for (letter, arrow, direction) in [
                    ("h", "Left", Direction::Left),
                    ("l", "Right", Direction::Right),
                ] {
                    for chord in [letter, arrow] {
                        assert_eq!(
                            config.keybinds.0[&InputMode::Scroll][&key(&format!("Alt {chord}"))],
                            vec![
                                Action::MoveFocusOrTab { direction },
                                switch(InputMode::Locked)
                            ]
                        );
                    }
                }
                assert_eq!(
                    config.keybinds.0[&InputMode::Notifications][&key("Esc")],
                    vec![Action::SwitchToMode {
                        input_mode: InputMode::Locked
                    }]
                );
                assert_eq!(
                    config.keybinds.0[&InputMode::Locked][&key(&format!("{primary} g"))],
                    vec![Action::SwitchToMode {
                        input_mode: InputMode::Normal
                    }]
                );
                assert!(config
                    .keybinds
                    .get_actions_for_key_in_mode(&InputMode::Locked, &return_key)
                    .is_none());
                assert_eq!(
                    config.keybinds.0[&InputMode::Normal][&return_key],
                    vec![Action::ReturnFromNotification]
                );
            }
            let return_to_base = Action::SwitchToMode {
                input_mode: if locked {
                    InputMode::Locked
                } else {
                    InputMode::Normal
                },
            };
            for (binding, action) in [
                ("]", Action::FocusHostSession),
                ("[", Action::FocusGuestSession),
                ("f", Action::ToggleHostFullscreen),
            ] {
                assert_eq!(
                    config.keybinds.0[&InputMode::Session][&key(binding)],
                    vec![action, return_to_base.clone()],
                    "session binding {binding}, locked={locked}"
                );
            }
            for binding in ["w", "p", "l"] {
                assert_eq!(
                    config.keybinds.0[&InputMode::Session][&key(binding)],
                    vec![return_to_base.clone(), Action::ToggleCommandPalette],
                    "primary={primary:?}, secondary={secondary:?}, locked={locked}"
                );
            }
            for (binding, action) in [
                ("{", Action::MovePaneToPreviousTabGroup),
                ("}", Action::MovePaneToNextTabGroup),
            ] {
                assert_eq!(
                    config.keybinds.0[&InputMode::Tab][&key(binding)],
                    vec![
                        action,
                        Action::SwitchToMode {
                            input_mode: InputMode::Normal
                        }
                    ]
                );
            }
            for mode in config.keybinds.0.keys().copied() {
                let actions = config
                    .keybinds
                    .get_actions_for_key_in_mode(&mode, &key(&format!("{secondary} a")));
                if secondary.is_empty() || matches!(mode, InputMode::Locked | InputMode::Select) {
                    assert!(
                        !actions.is_some_and(
                            |actions| actions.contains(&Action::ActivateLastNotification)
                        )
                    );
                } else {
                    assert_eq!(
                        actions,
                        Some(&vec![Action::ActivateLastNotification]),
                        "{mode:?}"
                    );
                }
                let return_actions = config
                    .keybinds
                    .get_actions_for_key_in_mode(&mode, &return_key);
                if secondary.is_empty()
                    || matches!(
                        mode,
                        InputMode::Locked | InputMode::Select | InputMode::Notifications
                    )
                {
                    assert!(
                        config.keybinds.0[&mode]
                            .values()
                            .all(|actions| !actions.contains(&Action::ReturnFromNotification)),
                        "{mode:?}"
                    );
                } else if matches!(mode, InputMode::RenameTab | InputMode::RenamePane) {
                    assert_eq!(return_actions, Some(&vec![Action::NoOp]), "{mode:?}");
                } else {
                    assert_eq!(
                        return_actions,
                        Some(&vec![Action::ReturnFromNotification]),
                        "{mode:?}"
                    );
                }
            }
            assert_eq!(
                config.keybinds.0[&InputMode::Tab][&key("g")][0],
                Action::NewTabGroup
            );
            assert!(matches!(
                config.keybinds.0[&InputMode::Tab][&key("1")][0],
                Action::GoToTabInGroup { .. }
            ));
            assert_eq!(
                config.keybinds.0[&InputMode::Session][&key("n")],
                vec![Action::SwitchToMode {
                    input_mode: InputMode::Notifications
                }]
            );
            assert_eq!(
                config.keybinds.0[&InputMode::Notifications][&key("Enter")],
                vec![Action::ActivateNotification]
            );
            assert!(config.keybinds.0[&InputMode::Agent].contains_key(&key("n")));
            assert_eq!(
                config.keybinds.0[&InputMode::Agent][&key("a")],
                vec![
                    Action::SwitchToMode {
                        input_mode: config.options.default_mode.unwrap_or_default()
                    },
                    Action::OpenAgents
                ]
            );
            assert!(config.keybinds.0[&InputMode::Select].contains_key(&key("Enter")));
        }
    }
}

#[test]
fn group_shortcuts_follow_secondary_navigation_and_round_trip() {
    for (primary, secondary) in [
        ("Ctrl", "Alt"),
        ("", "Alt"),
        ("Ctrl", "Ctrl"),
        ("Ctrl Shift", "Alt Super"),
        ("Ctrl", "Alt Shift"),
        ("Ctrl", "Shift"),
        ("", "Alt Shift"),
        ("Alt Shift", "Alt Shift"),
        ("Ctrl", ""),
        ("", ""),
    ] {
        for locked in [false, true] {
            let source = generate(preset(locked), &named(primary), &named(secondary));
            let config = Config::from_kdl(&source, None).unwrap();
            let saved = Config::from_kdl(&config.to_string(false).unwrap(), None).unwrap();
            for config in [&config, &saved] {
                for (letter, direction, action) in [
                    ("h", Direction::Left, Action::GoToPreviousTabGroup),
                    ("l", Direction::Right, Action::GoToNextTabGroup),
                ] {
                    let shortcut: KeyWithModifier =
                        format!("{secondary} Shift {letter}").parse().unwrap();
                    for (mode, bindings) in &config.keybinds.0 {
                        let navigation_available = if locked {
                            matches!(mode, InputMode::Normal | InputMode::Locked)
                        } else {
                            !matches!(mode, InputMode::Locked | InputMode::Select)
                        };
                        let available = if secondary.is_empty() {
                            *mode == InputMode::Tab
                        } else {
                            navigation_available
                                && !secondary.split_whitespace().any(|m| m == "Shift")
                        };
                        if !secondary.is_empty() && navigation_available {
                            let navigation: KeyWithModifier =
                                format!("{secondary} {letter}").parse().unwrap();
                            let expected = if secondary == "Shift" && *mode == InputMode::Resize {
                                Action::Resize {
                                    resize: Resize::Decrease,
                                    direction: Some(direction),
                                }
                            } else {
                                Action::MoveFocusOrTab { direction }
                            };
                            assert_eq!(
                                bindings.get(&navigation).and_then(|actions| actions.first()),
                                Some(&expected),
                                "primary={primary:?}, secondary={secondary:?}, locked={locked}, mode={mode:?}",
                            );
                        }
                        let group_bindings: Vec<_> = bindings
                            .iter()
                            .filter(|(_, actions)| actions.contains(&action))
                            .collect();
                        let expected = vec![action.clone()];
                        assert_eq!(
                            group_bindings,
                            if available { vec![(&shortcut, &expected)] } else { vec![] },
                            "primary={primary:?}, secondary={secondary:?}, locked={locked}, mode={mode:?}",
                        );
                    }
                    if !secondary.is_empty() && secondary != "Shift" {
                        let old: KeyWithModifier = letter.to_uppercase().parse().unwrap();
                        assert!(!config.keybinds.0[&InputMode::Tab].contains_key(&old));
                    }
                }
            }
        }
    }
}

/// Through the pane itself. Its other tests cannot parse a generated preset.
#[test]
fn secondary_modifier_changes_move_notification_shortcut_and_preserve_exclusions() {
    for locked in [false, true] {
        for secondary in [&[Super][..], &[KeyModifier::Shift, Super][..], &[][..]] {
            let case = format!("secondary={secondary:?}, locked={locked}");
            let source = generate(preset(locked), &modifiers(&[Ctrl]), &modifiers(&[Alt]));
            let config = Config::from_kdl(&source, None).unwrap();
            let base = if locked { Locked } else { Normal };
            let info = mode_info(&config, base, Some(true));

            let mut draft = RebindDraft::default();
            draft.refresh(&info, None);
            draft.recognize(&[]);
            draft.toggle_modifier(ModifierField::Secondary, Alt);
            for modifier in secondary {
                draft.toggle_modifier(ModifierField::Secondary, *modifier);
            }

            let mut pane = Harness::start(Configuration::default(), parent()).unwrap();
            let actor = Actor {
                id: 1,
                generation: None,
            };
            let unit = |pane: &mut Harness<Configuration>, command| {
                pane.expect(command, TypedReply::Unit(())).unwrap();
            };
            use yinz_types::data::EventType;
            unit(
                &mut pane,
                PluginCommand::Subscribe(
                    [
                        EventType::Key,
                        EventType::FailedToWriteConfigToDisk,
                        EventType::ModeUpdate,
                    ]
                    .into(),
                ),
            );
            let ids = serde_json::json!({
                "plugin_id": 1, "yinz_pid": 5, "initial_cwd": "/work",
                "client_id": 1, "hostname": "test", "host_id": "",
            });
            pane.expect_raw(serde_json::json!("GetPluginIds"), Ok(ids));
            unit(
                &mut pane,
                PluginCommand::RenamePluginPane(
                    yinz_types::internal_ids::PluginId::new(parent().plugin.id),
                    "Configuration".into(),
                ),
            );
            pane.load(actor.clone(), Default::default(), false).unwrap();
            pane.update(actor.clone(), Event::ModeUpdate(info)).unwrap();
            let press = |pane: &mut Harness<Configuration>, keys: &[&str]| {
                for chord in keys {
                    let event = Event::Key(key(chord));
                    pane.update(actor.clone(), event).unwrap();
                }
            };
            press(&mut pane, &["Down", "Right", "Down", "SPACE"]); // Remove Alt.
            if !secondary.is_empty() {
                press(&mut pane, &["Down", "SPACE"]); // Add Super.
                if secondary.contains(&KeyModifier::Shift) {
                    press(&mut pane, &["Down", "SPACE"]);
                }
            }
            let plan = draft.plan_live();
            if locked && secondary.is_empty() {
                // Without a modifier, "o" would run two actions in Normal mode.
                assert!(
                    matches!(
                        &plan,
                        Err(Conflict::Binding { mode: Normal, key: bound, reason: BindingConflict::Occupied { .. } })
                            if *bound == key("o")
                    ),
                    "{case}: {plan:?}"
                );
                press(&mut pane, &["Enter"]);
                pane.verify().unwrap();
                continue;
            }
            let edits = plan.unwrap().edits;
            pane.expect(
                PluginCommand::RebindKeysGuarded {
                    keys_to_rebind: edits.keys_to_rebind.clone(),
                    keys_to_unbind: edits.keys_to_unbind.clone(),
                    write_config_to_disk: false,
                    expected: Box::new(draft.expected().unwrap()),
                },
                TypedReply::Rebind(RebindOutcome::Applied),
            )
            .unwrap();
            press(&mut pane, &["Enter"]);
            pane.verify().unwrap();

            let notifications: Vec<_> = edits
                .keys_to_rebind
                .iter()
                .filter(|(_, _, actions)| *actions == [Action::ActivateLastNotification])
                .map(|(mode, key, _)| (*mode, key.clone()))
                .collect();
            assert_eq!(
                notifications.len(),
                if secondary.is_empty() { 0 } else { 15 },
                "{case}"
            );
            let mut moved = key("a");
            moved.key_modifiers = modifiers(secondary);
            for mode in config.keybinds.0.keys() {
                let excluded = matches!(mode, Locked | Select);
                assert_eq!(
                    edits.keys_to_unbind.contains(&(*mode, key("Alt a"))),
                    !excluded,
                    "mode={mode:?}, {case}"
                );
                assert_eq!(
                    notifications.contains(&(*mode, moved.clone())),
                    !excluded && !secondary.is_empty(),
                    "mode={mode:?}, {case}"
                );
            }
        }
    }
}

fn preset_matrix(mut check: impl FnMut(Preset, &str, &str, String)) {
    let modifiers = [
        (KeyModifier::Ctrl, "Ctrl"),
        (KeyModifier::Alt, "Alt"),
        (KeyModifier::Shift, "Shift"),
        (KeyModifier::Super, "Super"),
    ];
    let sets: Vec<_> = (0..1 << modifiers.len())
        .map(|mask| {
            let (keys, names): (BTreeSet<_>, Vec<_>) = modifiers
                .into_iter()
                .enumerate()
                .filter_map(|(index, pair)| (mask & (1 << index) != 0).then_some(pair))
                .unzip();
            (keys, names.join(" "))
        })
        .collect();

    for preset in [Preset::Default, Preset::UnlockFirst] {
        for (primary, primary_name) in &sets {
            for (secondary, secondary_name) in &sets {
                check(
                    preset,
                    primary_name,
                    secondary_name,
                    generate(preset, primary, secondary),
                );
            }
        }
    }
}

#[test]
fn preset_matrix_round_trips_effective_bindings() {
    let sentinel = KeyWithModifier::new(BareKey::F(12));
    let base = Config::from_kdl(
        "mouse_mode false\nkeybinds { normal { bind \"F12\" { Quit; }; }; }",
        None,
    )
    .unwrap();
    assert!(base.keybinds.0[&InputMode::Normal].contains_key(&sentinel));

    preset_matrix(|preset, primary, secondary, source| {
        let case = format!("{preset:?} ({primary:?}, {secondary:?})");
        let expected_mode = match preset {
            Preset::Default => InputMode::Normal,
            Preset::UnlockFirst => InputMode::Locked,
        };
        let config = Config::from_kdl(&source, Some(base.clone()))
            .unwrap_or_else(|error| panic!("{case} parse: {error}"));
        assert_eq!(config.options.default_mode, Some(expected_mode), "{case}");
        assert_eq!(config.options.mouse_mode, Some(false), "{case}");
        assert!(
            config
                .keybinds
                .0
                .values()
                .all(|bindings| !bindings.contains_key(&sentinel)),
            "{case} kept the inherited F12 binding"
        );
        let saved = config
            .to_string(false)
            .unwrap_or_else(|error| panic!("{case} serialize: {error}"));
        let restored = Config::from_kdl(&saved, Some(Config::default()))
            .unwrap_or_else(|error| panic!("{case} reparse: {error}"));
        assert_eq!(
            restored.options.default_mode,
            Some(expected_mode),
            "{case} after reparse"
        );

        // Use the key map's equality rather than the spelling of serialized keys.
        for (mode, bindings) in &config.keybinds.0 {
            for (key, actions) in bindings {
                let actual = restored
                    .keybinds
                    .0
                    .get(mode)
                    .and_then(|bindings| bindings.get(key))
                    .unwrap_or_else(|| panic!("{case} lost {mode:?} {key}"));
                let expected = serde_json::to_value(actions).unwrap();
                let actual = serde_json::to_value(actual).unwrap();
                let expected = expected.as_array().unwrap();
                let actual = actual.as_array().unwrap();
                assert_eq!(
                    expected.len(),
                    actual.len(),
                    "{case} {mode:?} {key} action count"
                );
                for (index, (expected, actual)) in expected.iter().zip(actual).enumerate() {
                    assert_eq!(expected, actual, "{case} {mode:?} {key} action {index}");
                }
            }
        }
        for (mode, bindings) in &restored.keybinds.0 {
            for key in bindings.keys() {
                assert!(
                    config
                        .keybinds
                        .0
                        .get(mode)
                        .is_some_and(|bindings| bindings.contains_key(key)),
                    "{case} gained {mode:?} {key}"
                );
            }
        }
    });
}

const MODES: [InputMode; 17] = [
    Normal,
    Locked,
    Resize,
    Pane,
    Tab,
    Scroll,
    EnterSearch,
    Search,
    RenameTab,
    RenamePane,
    Session,
    Move,
    Prompt,
    Tmux,
    Agent,
    Select,
    Notifications,
];

const NEW_PANE: Action = Action::NewPane {
    direction: None,
    pane_name: None,
    start_suppressed: false,
};

fn key(text: &str) -> KeyWithModifier {
    text.parse().unwrap()
}

fn switch(input_mode: InputMode) -> Action {
    Action::SwitchToMode { input_mode }
}

fn parsed_preset(preset: Preset, secondary: &[KeyModifier]) -> Config {
    let source = generate(preset, &[Ctrl].into(), &secondary.iter().copied().collect());
    Config::from_kdl(&source, None).unwrap()
}

fn refresh(draft: &mut RebindDraft, config: &Config, mode: InputMode) {
    refresh_with(draft, config, mode, None);
}

fn refresh_with(
    draft: &mut RebindDraft,
    config: &Config,
    mode: InputMode,
    ownership: Option<ManagedOwnership>,
) {
    draft.refresh(&mode_info(config, mode, Some(true)), ownership);
}

fn mode_info(config: &Config, mode: InputMode, kitty_keyboard: Option<bool>) -> ModeInfo {
    ModeInfo {
        mode,
        base_mode: config.options.default_mode,
        session_name: Some("work".into()),
        keybinds: config.keybinds.to_keybinds_vec(),
        capabilities: PluginCapabilities {
            kitty_keyboard,
            ..Default::default()
        },
        ..ModeInfo::default()
    }
}

fn open_preset(
    draft: &mut RebindDraft,
    config: &Config,
    preset: Preset,
    secondary: &[KeyModifier],
) {
    let base = config.options.default_mode.unwrap_or(Normal);
    refresh_with(
        draft,
        config,
        base,
        Some(ManagedOwnership::from_preset(
            preset,
            &[Ctrl].into(),
            &secondary.iter().copied().collect(),
        )),
    );
}

fn plan(draft: &RebindDraft, keys: &Keybinds) -> Result<RebindPlan, Conflict> {
    draft.plan(|mode, key| {
        WriteTarget::Unlayered(
            keys.get_actions_for_key_in_mode(&mode, key)
                .map(Vec::as_slice),
        )
    })
}

fn edits(draft: &RebindDraft, keys: &Keybinds) -> Result<BindingEdits, Conflict> {
    plan(draft, keys).map(|plan| plan.edits)
}

fn replay(draft: &mut RebindDraft, config: &mut Config) -> ManagedOwnership {
    let plan = plan(draft, &config.keybinds).unwrap();
    for (mode, key) in plan.edits.keys_to_unbind {
        config.keybinds.get_input_mode_mut(&mode).remove(&key);
    }
    for (mode, key, actions) in plan.edits.keys_to_rebind {
        config
            .keybinds
            .get_input_mode_mut(&mode)
            .insert(key, actions);
    }
    let base = config.options.default_mode.unwrap_or(Normal);
    let ownership = plan.ownership.unwrap();
    refresh_with(draft, config, base, Some(ownership.clone()));
    ownership
}

fn assert_binding(keys: &Keybinds, mode: InputMode, chord: &str, expected: Option<Action>) {
    assert_eq!(
        keys.get_actions_for_key_in_mode(&mode, &key(chord))
            .map(Vec::as_slice),
        expected.as_ref().map(std::slice::from_ref),
        "{mode:?} {chord}"
    );
}

fn assert_conflict(
    result: Result<BindingEdits, Conflict>,
    mode: InputMode,
    chord: &str,
    reason: BindingConflict,
) {
    assert_eq!(
        result,
        Err(Conflict::Binding {
            mode,
            key: key(chord),
            reason
        })
    );
}

#[test]
fn preset_rebind_clear_default_primary_checks_the_final_locked_routes() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    refresh(&mut draft, &config, Locked);
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    assert_conflict(
        edits(&draft, &config.keybinds),
        Locked,
        "Ctrl g",
        BindingConflict::LastLockedExit,
    );

    config.keybinds.get_input_mode_mut(&Normal).insert(
        key("F12"),
        vec![switch(Locked), Action::ToggleCommandPalette, switch(Normal)],
    );
    refresh(&mut draft, &config, Normal);
    assert_conflict(
        edits(&draft, &config.keybinds),
        Locked,
        "Ctrl g",
        BindingConflict::LastLockedExit,
    );

    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("F12"), vec![switch(Locked)]);
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("F11"), vec![switch(Normal), switch(Locked)]);
    refresh(&mut draft, &config, Normal);
    assert_conflict(
        edits(&draft, &config.keybinds),
        Locked,
        "Ctrl g",
        BindingConflict::LastLockedExit,
    );
    assert!(draft.is_dirty());

    for actions in [
        vec![Action::Detach, switch(Normal)],
        vec![switch(Normal), Action::Detach],
        vec![
            Action::SkipConfirm {
                action: Box::new(Action::Quit),
            },
            switch(Normal),
        ],
        vec![Action::ToggleCommandPalette, switch(Normal)],
        vec![Action::OpenAgents, switch(Normal)],
        vec![switch(Normal), Action::ToggleCommandPalette, switch(Locked)],
    ] {
        let mut with_unusable_exit = config.clone();
        with_unusable_exit
            .keybinds
            .get_input_mode_mut(&Locked)
            .insert(key("F11"), actions);
        refresh(&mut draft, &with_unusable_exit, Normal);
        assert_conflict(
            edits(&draft, &with_unusable_exit.keybinds),
            Locked,
            "Ctrl g",
            BindingConflict::LastLockedExit,
        );
        assert!(draft.is_dirty());
    }

    for trailing_switch in [None, Some(switch(Normal))] {
        let mut palette_after_exit = config.clone();
        let mut actions = vec![switch(Normal), Action::ToggleCommandPalette];
        actions.extend(trailing_switch);
        palette_after_exit
            .keybinds
            .get_input_mode_mut(&Locked)
            .insert(key("F11"), actions);
        refresh(&mut draft, &palette_after_exit, Normal);
        assert!(edits(&draft, &palette_after_exit.keybinds).is_ok());
    }

    let mut with_exit = config.clone();
    let actions = vec![
        Action::SwitchSession {
            name: "review-session".into(),
            tab_position: None,
            pane_id: None,
            layout: None,
            cwd: None,
        },
        switch(Locked),
        switch(Normal),
    ];
    with_exit
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("F11"), actions.clone());
    let mut info = mode_info(&with_exit, Normal, Some(true));
    for session_name in [None, Some("another-session".into())] {
        info.session_name = session_name;
        draft.refresh(&info, None);
        assert_conflict(
            edits(&draft, &with_exit.keybinds),
            Locked,
            "Ctrl g",
            BindingConflict::LastLockedExit,
        );
        assert!(draft.is_dirty());
    }

    info.session_name = Some("review-session".into());
    draft.refresh(&info, None);
    replay(&mut draft, &mut with_exit);
    assert_binding(&with_exit.keybinds, Normal, "F12", Some(switch(Locked)));
    assert_eq!(with_exit.keybinds.0[&Locked][&key("F11")], actions);
    assert_binding(&with_exit.keybinds, Locked, "Ctrl g", None);

    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .remove(&key("F12"));
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .remove(&key("F11"));
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Super F12"), vec![switch(Normal)]);
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    replay(&mut draft, &mut config);
    for mode in MODES {
        for chord in [
            "Ctrl g", "Ctrl q", "Ctrl p", "Ctrl t", "Ctrl n", "Ctrl h", "Ctrl s", "Ctrl o",
            "Ctrl e",
        ] {
            assert_binding(&config.keybinds, mode, chord, None);
        }
    }
    assert_binding(&config.keybinds, Normal, "Ctrl b", Some(switch(Tmux)));
    assert_binding(&config.keybinds, Normal, "Alt n", Some(NEW_PANE));
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());
    assert_eq!(draft.primary(), None);
    replay(&mut draft, &mut config);
    assert_binding(&config.keybinds, Locked, "Super F12", Some(switch(Normal)));
}

#[test]
fn preset_rebind_primary_rejects_an_identical_destination() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Super p"), vec![switch(Pane)]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    draft.toggle_modifier(ModifierField::Primary, Super);
    assert_conflict(
        edits(&draft, &config.keybinds),
        Normal,
        "Super p",
        BindingConflict::AlreadyBound,
    );
    assert!(draft.is_dirty());

    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .remove(&key("Ctrl p"));
    refresh(&mut draft, &config, Normal);
    let ownership = replay(&mut draft, &mut config);
    let mut draft = RebindDraft::default();
    refresh_with(&mut draft, &config, Normal, Some(ownership));
    assert!(!draft.is_dirty());
    draft.toggle_modifier(ModifierField::Primary, KeyModifier::Shift);
    replay(&mut draft, &mut config);
    assert_binding(&config.keybinds, Normal, "Super p", Some(switch(Pane)));
    assert_binding(&config.keybinds, Normal, "Super Shift p", None);
    assert_binding(&config.keybinds, Tab, "Super Shift p", Some(switch(Pane)));
}

#[test]
fn preset_rebind_move_default_primary_preserves_select_and_scroll_shape() {
    for (secondary, select_included) in [(&[Alt][..], false), (&[][..], true)] {
        let mut config = parsed_preset(Preset::Default, secondary);
        let mut draft = RebindDraft::default();
        open_preset(&mut draft, &config, Preset::Default, secondary);
        // Enabling secondary must not erase the previous no-secondary Select shape.
        if select_included {
            draft.toggle_modifier(ModifierField::Secondary, Alt);
            replay(&mut draft, &mut config);
            refresh(&mut draft, &config, Normal);
            assert!(!draft.is_dirty());
        }
        draft.toggle_modifier(ModifierField::Primary, Ctrl);
        draft.toggle_modifier(ModifierField::Primary, Super);
        replay(&mut draft, &mut config);
        for mode in MODES {
            assert_binding(&config.keybinds, mode, "Ctrl s", None);
            assert_binding(
                &config.keybinds,
                mode,
                "Super s",
                match mode {
                    Locked => None,
                    Search | Scroll => Some(switch(Normal)),
                    _ => Some(switch(Scroll)),
                },
            );
            assert_binding(&config.keybinds, mode, "Ctrl g", None);
            assert_binding(&config.keybinds, mode, "Ctrl q", None);
            let lock = match mode {
                Locked => Some(switch(Normal)),
                Select if !select_included => None,
                _ => Some(switch(Locked)),
            };
            assert_binding(&config.keybinds, mode, "Super g", lock);
            assert_binding(
                &config.keybinds,
                mode,
                "Super q",
                (mode != Locked && (mode != Select || select_included)).then_some(Action::Quit),
            );
        }
        assert_binding(&config.keybinds, Normal, "Ctrl b", Some(switch(Tmux)));
    }
}

#[test]
fn preset_rebind_equal_leaders_keep_their_shape_after_refresh() {
    for sparse in [false, true] {
        let mut config = parsed_preset(Preset::Default, &[Ctrl]);
        let mut draft = RebindDraft::default();
        open_preset(&mut draft, &config, Preset::Default, &[Ctrl]);
        draft.toggle_modifier(ModifierField::Secondary, Ctrl);
        draft.toggle_modifier(ModifierField::Secondary, Super);
        replay(&mut draft, &mut config);
        refresh(&mut draft, &config, Normal);
        assert_eq!(draft.secondary(), Some(&[Super].into()));
        assert!(!draft.is_dirty());
        if sparse {
            for mode in MODES.into_iter().filter(|mode| *mode != Resize) {
                config
                    .keybinds
                    .get_input_mode_mut(&mode)
                    .remove(&key("Ctrl r"));
            }
            config
                .keybinds
                .get_input_mode_mut(&Normal)
                .insert(key("Ctrl n"), vec![switch(Resize)]);
            refresh(&mut draft, &config, Normal);
        }
        draft.toggle_modifier(ModifierField::Primary, Ctrl);
        draft.toggle_modifier(ModifierField::Primary, Alt);
        replay(&mut draft, &mut config);
        if sparse {
            assert_binding(&config.keybinds, Normal, "Ctrl n", Some(switch(Resize)));
        }
        for mode in MODES {
            for chord in ["Ctrl r", "Ctrl m", "Ctrl o", "Alt n", "Alt h"] {
                assert_binding(&config.keybinds, mode, chord, None);
            }
            for (chord, target) in [("Alt r", Resize), ("Alt m", Move), ("Alt o", Session)] {
                let expected = match mode {
                    Locked => None,
                    Tab if target == Session => None,
                    mode if sparse && target == Resize && mode != Resize => None,
                    mode if mode == target => Some(switch(Normal)),
                    _ => Some(switch(target)),
                };
                assert_binding(&config.keybinds, mode, chord, expected);
            }
        }
    }
}

#[test]
fn preset_rebind_default_primary_respects_selected_exit() {
    let source = generate(Preset::Default, &[Super].into(), &[Alt].into());
    let mut config = Config::from_kdl(&source, None).unwrap();
    let mut draft = RebindDraft::default();
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Ctrl g"), vec![switch(Normal)]);
    refresh_with(
        &mut draft,
        &config,
        Normal,
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &[Super].into(),
            &[Alt].into(),
        )),
    );
    assert_eq!(draft.primary(), Some(&[Super].into()));
    draft.toggle_modifier(ModifierField::Primary, KeyModifier::Shift);
    replay(&mut draft, &mut config);
    assert_binding(&config.keybinds, Locked, "Ctrl g", Some(switch(Normal)));
    for (mode, target) in [(Normal, Locked), (Locked, Normal)] {
        assert_binding(&config.keybinds, mode, "Super g", None);
        assert_binding(
            &config.keybinds,
            mode,
            "Super Shift g",
            Some(switch(target)),
        );
    }

    let mut config = Config::from_kdl(&source, None).unwrap();
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Super g"), vec![switch(Normal), Action::NoOp]);
    let mut draft = RebindDraft::default();
    refresh_with(
        &mut draft,
        &config,
        Normal,
        Some(ManagedOwnership::from_preset(
            Preset::Default,
            &[Super].into(),
            &[Alt].into(),
        )),
    );
    assert_eq!(draft.primary(), Some(&[Super].into()));
    draft.toggle_modifier(ModifierField::Primary, Super);
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    assert!(matches!(
        edits(&draft, &config.keybinds),
        Err(Conflict::Binding {
            reason: BindingConflict::MissingPrimaryAnchor,
            ..
        })
    ));
    assert!(draft.is_dirty());
    assert_binding(&config.keybinds, Normal, "Super q", Some(Action::Quit));
    assert_binding(&config.keybinds, Normal, "Ctrl q", None);
}

#[test]
fn preset_rebind_primary_clear_keeps_the_selected_lock_key() {
    let source =
        generate(Preset::Default, &[Ctrl].into(), &[Alt].into()).replace("\"Ctrl g\"", "\"F10\"");
    let mut config = Config::from_kdl(&source, None).unwrap();
    let mut ownership =
        ManagedOwnership::from_preset(Preset::Default, &[Ctrl].into(), &[Alt].into());
    let FamilyOwnership::Selected { leader, .. } = &mut ownership.primary else {
        panic!("expected selected primary");
    };
    *leader = Some(key("F10"));
    ownership.secondary = FamilyOwnership::Unknown;
    let mut draft = RebindDraft::default();
    refresh_with(&mut draft, &config, Normal, Some(ownership));

    draft.toggle_modifier(ModifierField::Primary, Super);
    let pending_primary = edits(&draft, &config.keybinds).unwrap();
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    assert_eq!(draft.key(key("Enter")), Some(Intent::Apply));
    assert_eq!(edits(&draft, &config.keybinds), Ok(pending_primary));
    replay(&mut draft, &mut config);
    for (mode, target) in [(Normal, Locked), (Locked, Normal)] {
        assert_binding(&config.keybinds, mode, "F10", None);
        assert_binding(&config.keybinds, mode, "Super F10", Some(switch(target)));
    }
    assert_binding(&config.keybinds, Normal, "Alt n", Some(NEW_PANE));

    draft.toggle_modifier(ModifierField::Primary, Super);
    let ownership = replay(&mut draft, &mut config);
    for mode in MODES {
        assert_binding(&config.keybinds, mode, "Super F10", None);
        assert_binding(&config.keybinds, mode, "F10", None);
    }
    assert!(matches!(
        ownership.primary,
        FamilyOwnership::Inactive { .. }
    ));
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("F10"), vec![switch(Normal)]);

    let mut reopened = RebindDraft::default();
    refresh_with(&mut reopened, &config, Normal, Some(ownership));
    for mut draft in [draft, reopened] {
        let mut config = config.clone();
        refresh(&mut draft, &config, Normal);
        assert!(!draft.is_dirty());
        draft.toggle_modifier(ModifierField::Primary, Super);
        replay(&mut draft, &mut config);
        assert!(!draft.is_dirty());
        assert_binding(&config.keybinds, Normal, "Super F10", Some(switch(Locked)));
        assert_binding(&config.keybinds, Locked, "Super F10", Some(switch(Normal)));
        assert_binding(&config.keybinds, Locked, "F10", Some(switch(Normal)));
        assert_binding(&config.keybinds, Select, "Super F10", None);
        assert_binding(&config.keybinds, Locked, "Super g", None);
    }
}

#[test]
fn preset_rebind_default_primary_moves_the_exit_when_all_entries_were_excluded() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    for mode in MODES.into_iter().filter(|mode| *mode != Locked) {
        config
            .keybinds
            .get_input_mode_mut(&mode)
            .remove(&key("Ctrl g"));
    }
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Alt g"), vec![switch(Normal)]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    assert_eq!(draft.primary(), Some(&[Ctrl].into()));
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    draft.toggle_modifier(ModifierField::Primary, Super);
    replay(&mut draft, &mut config);
    for mode in MODES {
        assert_binding(&config.keybinds, mode, "Ctrl g", None);
        assert_binding(
            &config.keybinds,
            mode,
            "Super g",
            (mode == Locked).then(|| switch(Normal)),
        );
    }
    assert_binding(&config.keybinds, Locked, "Alt g", Some(switch(Normal)));
    assert_binding(&config.keybinds, Normal, "Ctrl p", None);
    assert_binding(&config.keybinds, Normal, "Super p", Some(switch(Pane)));
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());
}

#[test]
fn preset_rebind_ordinary_primary_keeps_independent_resize_and_move_aliases() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    for (alias, target) in [("Ctrl r", Resize), ("Ctrl m", Move)] {
        config
            .keybinds
            .get_input_mode_mut(&Normal)
            .insert(key(alias), vec![switch(target)]);
    }
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Primary, Ctrl);
    draft.toggle_modifier(ModifierField::Primary, Super);
    replay(&mut draft, &mut config);
    for (ordinary, alternate, mode) in [("n", "r", Resize), ("h", "m", Move)] {
        assert_binding(
            &config.keybinds,
            Normal,
            &format!("Ctrl {alternate}"),
            Some(switch(mode)),
        );
        assert_binding(
            &config.keybinds,
            Normal,
            &format!("Super {alternate}"),
            None,
        );
        for (source, target) in [(Normal, mode), (mode, Normal)] {
            assert_binding(&config.keybinds, source, &format!("Ctrl {ordinary}"), None);
            assert_binding(
                &config.keybinds,
                source,
                &format!("Super {ordinary}"),
                Some(switch(target)),
            );
        }
    }
}

#[test]
fn preset_rebind_choose_complete_toggle_and_preserve_independent_exits() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    for bindings in config.keybinds.0.values_mut() {
        bindings.remove(&key("Enter"));
    }
    let normal = config.keybinds.get_input_mode_mut(&Normal);
    normal.insert(key("Enter"), vec![switch(Locked)]);
    normal.insert(key("Alt Esc"), vec![switch(Locked)]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::UnlockFirst, &[Alt]);
    draft.begin_capture();
    assert_eq!(draft.key(key("Enter")), Some(Intent::ReservedExit));
    assert_eq!(edits(&draft, &config.keybinds), Ok(BindingEdits::default()));
    assert_eq!(draft.key(key("Alt Esc")), Some(Intent::Captured));
    assert_conflict(
        edits(&draft, &config.keybinds),
        Normal,
        "Alt Esc",
        BindingConflict::ProtectedExit,
    );

    draft.begin_capture();
    assert_eq!(draft.key(key("Alt F10")), Some(Intent::Captured));
    replay(&mut draft, &mut config);
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Ctrl g"), vec![switch(Normal)]);
    let mut previous = "Alt F10";
    for next in ["Super Enter", "Super F12"] {
        refresh(&mut draft, &config, Locked);
        assert!(!draft.is_dirty());
        assert_eq!(draft.unlock(), Some(&key(previous)));
        draft.begin_capture();
        assert_eq!(draft.key(key(next)), Some(Intent::Captured));
        replay(&mut draft, &mut config);

        for mode in MODES {
            assert_binding(&config.keybinds, mode, previous, None);
            assert_binding(
                &config.keybinds,
                mode,
                next,
                match mode {
                    RenameTab | RenamePane => None,
                    Locked => Some(switch(Normal)),
                    _ => Some(switch(Locked)),
                },
            );
        }
        assert_binding(&config.keybinds, Locked, "Ctrl g", Some(switch(Normal)));
        assert_binding(&config.keybinds, Normal, "Ctrl q", Some(Action::Quit));
        assert_binding(&config.keybinds, Normal, "Alt Esc", Some(switch(Locked)));
        assert_binding(&config.keybinds, Normal, "Enter", Some(switch(Locked)));
        assert_binding(&config.keybinds, Normal, "Esc", Some(switch(Locked)));
        previous = next;
    }
}

#[test]
fn preset_rebind_ordinary_toggle_conflicts_and_modified_capture_recovery() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("F12"), vec![switch(Locked)]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::UnlockFirst, &[Alt]);
    draft.begin_capture();
    assert_eq!(draft.key(key("F12")), Some(Intent::Captured));
    assert_conflict(
        edits(&draft, &config.keybinds),
        Normal,
        "F12",
        BindingConflict::AlreadyBound,
    );
    assert!(draft.is_dirty());

    config
        .keybinds
        .get_input_mode_mut(&Pane)
        .remove(&key("Ctrl g"));
    refresh(&mut draft, &config, Locked);
    draft.begin_capture();
    assert_eq!(draft.key(key("Super Enter")), Some(Intent::Captured));
    assert_conflict(
        edits(&draft, &config.keybinds),
        Pane,
        "Ctrl g",
        BindingConflict::ModifiedExitNeedsCompleteToggle,
    );
    assert!(draft.is_dirty());
    config
        .keybinds
        .get_input_mode_mut(&Pane)
        .insert(key("F11"), vec![switch(Locked)]);
    refresh(&mut draft, &config, Locked);
    for chord in ["F11", "Super F12"] {
        draft.begin_capture();
        assert_eq!(draft.key(key(chord)), Some(Intent::Captured));
        let ownership = replay(&mut draft, &mut config);
        draft = RebindDraft::default();
        refresh_with(&mut draft, &config, Locked, Some(ownership));
        assert_binding(&config.keybinds, Normal, "F12", Some(switch(Locked)));
        assert_binding(&config.keybinds, Pane, "F11", Some(switch(Locked)));
        assert_binding(&config.keybinds, Pane, "Super F12", None);
        assert_binding(&config.keybinds, Normal, chord, Some(switch(Locked)));
        assert_binding(&config.keybinds, Locked, chord, Some(switch(Normal)));
        refresh(&mut draft, &config, Locked);
        assert!(!draft.is_dirty());
    }
}

#[test]
fn preset_rebind_retains_selected_toggle_beside_an_independent_locked_exit() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::UnlockFirst, &[Alt]);
    draft.begin_capture();
    assert_eq!(draft.key(key("Alt F10")), Some(Intent::Captured));
    replay(&mut draft, &mut config);
    refresh(&mut draft, &config, Locked);
    assert!(!draft.is_dirty());

    config
        .keybinds
        .get_input_mode_mut(&Pane)
        .remove(&key("Alt F10"));
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Ctrl g"), vec![switch(Normal)]);
    refresh(&mut draft, &config, Locked);
    assert_eq!(draft.unlock(), Some(&key("Alt F10")));
    draft.begin_capture();
    assert_eq!(draft.key(key("F11")), Some(Intent::Captured));
    replay(&mut draft, &mut config);
    assert_binding(&config.keybinds, Locked, "Ctrl g", Some(switch(Normal)));
    for mode in MODES {
        assert_binding(&config.keybinds, mode, "Alt F10", None);
        assert_binding(
            &config.keybinds,
            mode,
            "F11",
            match mode {
                Pane | RenamePane | RenameTab => None,
                Locked => Some(switch(Normal)),
                _ => Some(switch(Locked)),
            },
        );
    }
    refresh(&mut draft, &config, Locked);
    assert!(!draft.is_dirty());
}

#[test]
fn preset_rebind_same_base_refresh_keeps_sparse_lock_ownership() {
    for (preset, base) in [(Preset::Default, Normal), (Preset::UnlockFirst, Locked)] {
        let mut config = parsed_preset(preset, &[Alt]);
        let mut draft = RebindDraft::default();
        open_preset(&mut draft, &config, preset, &[Alt]);

        for (mode, bindings) in &mut config.keybinds.0 {
            bindings.retain(|chord, _| {
                chord.key_modifiers != [Ctrl].into()
                    || (*mode == Locked && *chord == key("Ctrl g"))
                    || (base == Normal && *mode == Normal && *chord == key("Ctrl p"))
            });
        }
        refresh(&mut draft, &config, base);
        let (chord, count) = if base == Locked {
            assert_eq!(draft.unlock(), Some(&key("Ctrl g")));
            draft.begin_capture();
            assert_eq!(draft.key(key("F11")), Some(Intent::Captured));
            ("F11", 1)
        } else {
            assert_eq!(draft.primary(), Some(&[Ctrl].into()));
            draft.toggle_modifier(ModifierField::Primary, Ctrl);
            draft.toggle_modifier(ModifierField::Primary, Super);
            ("Super g", 2)
        };
        let delta = edits(&draft, &config.keybinds).unwrap();
        assert_eq!(delta.keys_to_unbind.len(), count);
        assert_eq!(delta.keys_to_rebind.len(), count);
        replay(&mut draft, &mut config);
        assert!(!draft.is_dirty());
        assert_binding(&config.keybinds, Locked, "Ctrl g", None);
        assert_binding(&config.keybinds, Locked, chord, Some(switch(Normal)));
        assert_binding(&config.keybinds, Normal, chord, None);
        if base == Normal {
            assert_binding(&config.keybinds, Normal, "Super p", Some(switch(Pane)));
        }
    }
}

#[test]
fn preset_rebind_missing_unlock_exit_blocks_a_parallel_toggle() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("Ctrl g"), vec![switch(Normal), Action::NoOp]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::UnlockFirst, &[Alt]);
    let ownership = plan(&draft, &config.keybinds).unwrap().ownership;
    let mut draft = RebindDraft::default();
    refresh_with(&mut draft, &config, Locked, ownership);
    refresh(&mut draft, &config, Locked);
    assert_eq!(draft.unlock(), Some(&key("Ctrl g")));
    draft.begin_capture();
    assert_eq!(draft.key(key("F11")), Some(Intent::Captured));
    assert_conflict(
        edits(&draft, &config.keybinds),
        Locked,
        "Ctrl g",
        BindingConflict::MissingToggleAnchor,
    );
    assert!(draft.is_dirty());
}

#[test]
fn preset_rebind_installs_an_absent_unlock_toggle_with_select_cancel_intact() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    for bindings in config.keybinds.0.values_mut() {
        bindings.remove(&key("Ctrl g"));
    }
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .insert(key("F10"), vec![switch(Normal)]);
    let mut draft = RebindDraft::default();
    let mut ownership =
        ManagedOwnership::from_preset(Preset::UnlockFirst, &[Ctrl].into(), &[Alt].into());
    ownership.primary = FamilyOwnership::Absent;
    refresh_with(&mut draft, &config, Locked, Some(ownership));
    assert_eq!(draft.unlock(), None);
    draft.begin_capture();
    assert_eq!(draft.key(key("F11")), Some(Intent::Captured));
    assert!(edits(&draft, &config.keybinds)
        .unwrap()
        .keys_to_unbind
        .is_empty());
    replay(&mut draft, &mut config);
    for mode in MODES {
        let expected = match mode {
            RenamePane | RenameTab => None,
            Locked => Some(switch(Normal)),
            _ => Some(switch(Locked)),
        };
        assert_binding(&config.keybinds, mode, "F11", expected);
    }
    assert_binding(&config.keybinds, Select, "Ctrl c", Some(switch(Locked)));
    assert_binding(&config.keybinds, Locked, "F10", Some(switch(Normal)));
    refresh(&mut draft, &config, Locked);
    assert!(!draft.is_dirty());
}

#[test]
fn preset_rebind_repeats_a_limited_lock_entry_activation() {
    for (preset, base, first, second) in [
        (Preset::Default, Normal, "Alt g", "Super g"),
        (Preset::UnlockFirst, Locked, "F11", "F12"),
    ] {
        let mut config = parsed_preset(preset, &[Alt]);
        for bindings in config.keybinds.0.values_mut() {
            bindings.remove(&key("Ctrl g"));
        }
        config
            .keybinds
            .get_input_mode_mut(&Locked)
            .insert(key("F10"), vec![switch(Normal)]);
        let mut draft = RebindDraft::default();
        refresh_with(
            &mut draft,
            &config,
            base,
            Some(ManagedOwnership {
                base,
                primary: FamilyOwnership::Selected {
                    leader: None,
                    slots: [(Normal, ManagedKey::Leader)].into(),
                },
                secondary: FamilyOwnership::Unknown,
            }),
        );
        if base == Locked {
            draft.begin_capture();
            assert_eq!(draft.key(key(first)), Some(Intent::Captured));
        } else {
            draft.toggle_modifier(ModifierField::Primary, Alt);
        }
        let ownership = replay(&mut draft, &mut config);
        assert!(!draft.is_dirty());
        assert_binding(&config.keybinds, Normal, first, Some(switch(Locked)));

        let mut reopened = RebindDraft::default();
        refresh_with(&mut reopened, &config, base, Some(ownership));
        refresh(&mut reopened, &config, base);
        if base == Locked {
            reopened.begin_capture();
            assert_eq!(reopened.key(key(second)), Some(Intent::Captured));
        } else {
            reopened.toggle_modifier(ModifierField::Primary, Alt);
            reopened.toggle_modifier(ModifierField::Primary, Super);
        }
        replay(&mut reopened, &mut config);
        assert!(!reopened.is_dirty());
        for mode in MODES {
            assert_binding(&config.keybinds, mode, first, None);
            assert_binding(
                &config.keybinds,
                mode,
                second,
                (mode == Normal).then(|| switch(Locked)),
            );
        }
        assert_binding(&config.keybinds, Locked, "F10", Some(switch(Normal)));
    }
}

fn assert_secondary(keys: &Keybinds, preset: Preset, former: &str, current: Option<&str>) {
    for mode in MODES {
        let ordinary = match preset {
            Preset::Default => !matches!(mode, Locked | Select),
            Preset::UnlockFirst => matches!(mode, Normal | Locked),
        };
        let activate = !matches!(mode, Locked | Select);
        let return_action = match mode {
            Locked | Select | Notifications => None,
            RenameTab | RenamePane => Some(Action::NoOp),
            _ => Some(Action::ReturnFromNotification),
        };
        for (letter, action) in [
            ('n', ordinary.then_some(NEW_PANE)),
            ('f', ordinary.then_some(Action::ToggleFloatingPanes)),
            ('a', activate.then_some(Action::ActivateLastNotification)),
            ('u', return_action),
        ] {
            assert_binding(keys, mode, &format!("{former} {letter}"), None);
            if let Some(current) = current {
                assert_binding(keys, mode, &format!("{current} {letter}"), action);
            }
        }
    }
}

#[test]
fn preset_rebind_moves_and_clears_secondary_shortcuts_and_notification_guards() {
    for (preset, base) in [(Preset::Default, Normal), (Preset::UnlockFirst, Locked)] {
        let mut config = parsed_preset(preset, &[Alt]);
        let mut draft = RebindDraft::default();
        open_preset(&mut draft, &config, preset, &[Alt]);
        draft.toggle_modifier(ModifierField::Secondary, Alt);
        draft.toggle_modifier(ModifierField::Secondary, Super);
        replay(&mut draft, &mut config);
        assert_secondary(&config.keybinds, preset, "Alt", Some("Super"));
        assert_binding(&config.keybinds, Locked, "Ctrl g", Some(switch(Normal)));
        refresh(&mut draft, &config, base);
        draft.toggle_modifier(ModifierField::Secondary, Super);
        if preset == Preset::UnlockFirst {
            assert!(
                matches!(edits(&draft, &config.keybinds), Err(Conflict::Binding {
                mode: Normal,
                key: chord,
                reason: BindingConflict::Occupied { existing, .. },
            }) if chord == key("o") && existing == vec![switch(Session)])
            );
            assert!(draft.is_dirty());
            config
                .keybinds
                .get_input_mode_mut(&Normal)
                .remove(&key("o"));
            refresh(&mut draft, &config, base);
        }
        replay(&mut draft, &mut config);
        assert_secondary(&config.keybinds, preset, "Super", None);
        for mode in [Normal, Locked] {
            let bare = preset == Preset::UnlockFirst;
            assert_binding(&config.keybinds, mode, "n", bare.then_some(NEW_PANE));
            assert_binding(
                &config.keybinds,
                mode,
                "f",
                bare.then_some(Action::ToggleFloatingPanes),
            );
            assert_binding(&config.keybinds, mode, "a", None);
            assert_binding(&config.keybinds, mode, "u", None);
        }
        refresh(&mut draft, &config, base);
        assert!(!draft.is_dirty());
    }
}

/// The pan keys are bare, as is every letter of a family whose modifier is cleared.
#[test]
fn preset_rebind_secondary_changes_leave_the_pan_keys_alone() {
    let pan = [
        (
            ",",
            Action::PanPane {
                direction: Direction::Left,
            },
        ),
        (
            ".",
            Action::PanPane {
                direction: Direction::Right,
            },
        ),
        (
            ";",
            Action::PanPane {
                direction: Direction::Up,
            },
        ),
        (
            "'",
            Action::PanPane {
                direction: Direction::Down,
            },
        ),
        ("v", Action::FollowPaneCursor),
    ];
    let secondaries = [
        None,
        Some(Ctrl),
        Some(Alt),
        Some(KeyModifier::Shift),
        Some(Super),
    ];
    let mut applied = 0;
    for from in secondaries {
        for to in secondaries.into_iter().filter(|to| *to != from) {
            let mut config = parsed_preset(Preset::Default, from.as_slice());
            let mut draft = RebindDraft::default();
            open_preset(&mut draft, &config, Preset::Default, from.as_slice());
            for modifier in from.into_iter().chain(to) {
                draft.toggle_modifier(ModifierField::Secondary, modifier);
            }
            match plan(&draft, &config.keybinds) {
                Ok(_) => {
                    replay(&mut draft, &mut config);
                    applied += 1;
                },
                Err(conflict) => {
                    let conflict = format!("{conflict:?}");
                    assert!(
                        !conflict.contains("PanPane") && !conflict.contains("FollowPaneCursor"),
                        "{from:?} to {to:?}: {conflict}"
                    );
                },
            }
            for mode in [InputMode::Scroll, InputMode::Search] {
                for (chord, action) in &pan {
                    assert_binding(&config.keybinds, mode, chord, Some(action.clone()));
                }
            }
        }
    }
    // The rest move onto the primary's Ctrl keys or the Shift keys of Resize.
    assert_eq!(applied, 12);
}

#[test]
fn preset_rebind_restores_notification_only_secondary_after_clear() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    for mode in [Normal, Locked] {
        config.keybinds.get_input_mode_mut(&mode).retain(|key, _| {
            !key.key_modifiers.contains(&Alt) || matches!(key.bare_key, BareKey::Char('a' | 'u'))
        });
    }
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::UnlockFirst, &[Alt]);
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    let ownership = replay(&mut draft, &mut config);
    for mode in MODES {
        for chord in ["Alt a", "Alt u"] {
            assert_binding(&config.keybinds, mode, chord, None);
        }
    }
    assert_binding(&config.keybinds, Normal, "a", None);
    for mode in [Normal, RenameTab, RenamePane] {
        assert_binding(&config.keybinds, mode, "u", None);
    }

    let mut reopened = RebindDraft::default();
    refresh_with(&mut reopened, &config, Locked, Some(ownership));
    for mut draft in [draft, reopened] {
        let mut config = config.clone();
        refresh(&mut draft, &config, Locked);
        assert!(!draft.is_dirty());
        draft.toggle_modifier(ModifierField::Secondary, Super);
        replay(&mut draft, &mut config);
        assert!(!draft.is_dirty());
        assert_binding(
            &config.keybinds,
            Normal,
            "Super a",
            Some(Action::ActivateLastNotification),
        );
        assert_binding(
            &config.keybinds,
            Normal,
            "Super u",
            Some(Action::ReturnFromNotification),
        );
        for mode in [RenameTab, RenamePane] {
            assert_binding(&config.keybinds, mode, "Super u", Some(Action::NoOp));
        }
        for mode in [Normal, Locked] {
            for chord in ["Super n", "Super f"] {
                assert_binding(&config.keybinds, mode, chord, None);
            }
        }
    }
}

#[test]
fn preset_rebind_missing_base_anchor_requires_ownership_to_move_secondary() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .remove(&key("Alt n"));
    let mut draft = RebindDraft::default();
    refresh(&mut draft, &config, Normal);
    assert_eq!(draft.secondary(), None);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_eq!(
        edits(&draft, &config.keybinds),
        Err(Conflict::OwnershipRequired(ModifierField::Secondary)),
    );
    assert!(draft.is_dirty());
    let surviving = [
        (Normal, "a", Action::ActivateLastNotification),
        (Normal, "u", Action::ReturnFromNotification),
        (RenamePane, "u", Action::NoOp),
        (Pane, "n", NEW_PANE),
    ];
    for (mode, bare, action) in &surviving {
        assert_binding(
            &config.keybinds,
            *mode,
            &format!("Alt {bare}"),
            Some(action.clone()),
        );
    }

    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    assert_eq!(draft.secondary(), Some(&[Super].into()));
    replay(&mut draft, &mut config);
    assert!(!draft.is_dirty());
    assert_binding(&config.keybinds, Normal, "Super n", None);
    for (mode, bare, action) in surviving {
        assert_binding(&config.keybinds, mode, &format!("Alt {bare}"), None);
        assert_binding(
            &config.keybinds,
            mode,
            &format!("Super {bare}"),
            Some(action),
        );
    }
}

#[test]
fn preset_rebind_global_unbinds_block_moving_a_partial_secondary_family() {
    let source = generate(Preset::Default, &[Ctrl].into(), &[Alt].into());
    let source = source.replace(
        "keybinds clear-defaults=true {",
        "keybinds clear-defaults=true {\n    unbind \"Alt n\" \"Alt u\"",
    );
    let config = Config::from_kdl(&source, None).unwrap();
    assert_binding(&config.keybinds, Normal, "Alt n", None);
    assert_binding(&config.keybinds, RenamePane, "Alt u", None);
    assert_binding(
        &config.keybinds,
        Normal,
        "Alt a",
        Some(Action::ActivateLastNotification),
    );
    assert_binding(
        &config.keybinds,
        Normal,
        "Alt f",
        Some(Action::ToggleFloatingPanes),
    );
    let mut draft = RebindDraft::default();
    refresh(&mut draft, &config, Normal);
    assert_eq!(draft.secondary(), None);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_eq!(
        edits(&draft, &config.keybinds),
        Err(Conflict::OwnershipRequired(ModifierField::Secondary)),
    );
    assert!(draft.is_dirty());
}

#[test]
fn preset_rebind_unknown_ownership_with_only_rename_guards_requires_selection() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    for mode in MODES {
        config
            .keybinds
            .get_input_mode_mut(&mode)
            .retain(|chord, _| {
                !chord.key_modifiers.contains(&Alt)
                    || (matches!(mode, RenamePane | RenameTab) && *chord == key("Alt u"))
            });
    }
    let mut draft = RebindDraft::default();
    refresh(&mut draft, &config, Normal);
    assert_eq!(draft.secondary(), None);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_eq!(
        edits(&draft, &config.keybinds),
        Err(Conflict::OwnershipRequired(ModifierField::Secondary)),
    );
    assert!(draft.is_dirty());
}

#[test]
fn preset_rebind_enables_absent_secondary_with_independent_rename_noops() {
    for alias in ["Alt u", "Shift u"] {
        let mut config = parsed_preset(Preset::Default, &[]);
        config
            .keybinds
            .get_input_mode_mut(&RenamePane)
            .insert(key(alias), vec![Action::NoOp]);
        config
            .keybinds
            .get_input_mode_mut(&RenameTab)
            .insert(key(alias), vec![Action::NoOp]);
        let mut draft = RebindDraft::default();
        open_preset(&mut draft, &config, Preset::Default, &[]);
        assert_eq!(draft.secondary(), None);
        draft.toggle_modifier(ModifierField::Secondary, Super);
        assert!(edits(&draft, &config.keybinds)
            .unwrap()
            .keys_to_unbind
            .is_empty());
        replay(&mut draft, &mut config);
        assert_secondary(
            &config.keybinds,
            Preset::Default,
            "Super Shift",
            Some("Super"),
        );
        assert_binding(&config.keybinds, RenamePane, alias, Some(Action::NoOp));
        assert_binding(&config.keybinds, RenameTab, alias, Some(Action::NoOp));
        refresh(&mut draft, &config, Normal);
        assert!(!draft.is_dirty());
    }
}

#[test]
fn preset_rebind_refresh_accepts_explicit_replacement_ownership() {
    for (staged, retain_alias) in [(false, true), (true, true), (true, false)] {
        let mut draft = RebindDraft::default();
        open_preset(
            &mut draft,
            &parsed_preset(Preset::Default, &[Alt]),
            Preset::Default,
            &[Alt],
        );
        if staged {
            draft.toggle_modifier(ModifierField::Secondary, Alt);
        }

        let mut config = parsed_preset(Preset::Default, &[Super]);
        if retain_alias {
            config
                .keybinds
                .get_input_mode_mut(&Normal)
                .insert(key("Alt f"), vec![Action::ToggleFloatingPanes]);
        } else {
            refresh(&mut draft, &config, Normal);
            draft.toggle_modifier(ModifierField::Secondary, Ctrl);
            draft.toggle_modifier(ModifierField::Secondary, Ctrl);
            assert!(draft.is_dirty());
            assert_eq!(draft.secondary(), Some(&BTreeSet::new()));
            assert_eq!(
                edits(&draft, &config.keybinds),
                Err(Conflict::OwnershipRequired(ModifierField::Secondary)),
            );
            assert_binding(
                &config.keybinds,
                Normal,
                "Super a",
                Some(Action::ActivateLastNotification),
            );
        }
        open_preset(&mut draft, &config, Preset::Default, &[Super]);
        assert_eq!(draft.is_dirty(), staged);
        if !staged {
            assert_eq!(draft.secondary(), Some(&[Super].into()));
            draft.toggle_modifier(ModifierField::Secondary, Super);
        }
        replay(&mut draft, &mut config);
        assert_binding(
            &config.keybinds,
            Normal,
            "Alt f",
            retain_alias.then_some(Action::ToggleFloatingPanes),
        );
        assert_secondary(&config.keybinds, Preset::Default, "Super", None);
        refresh(&mut draft, &config, Normal);
        assert!(!draft.is_dirty());
    }
}

#[test]
fn preset_rebind_moves_a_known_secondary_reduced_to_one_binding() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    let mut draft = RebindDraft::default();
    for (mode, bindings) in &mut config.keybinds.0 {
        bindings.retain(|chord, _| {
            !chord.key_modifiers.contains(&Alt) || (*mode == Normal && *chord == key("Alt n"))
        });
    }
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Super f"), vec![Action::ToggleFloatingPanes]);
    refresh(&mut draft, &config, Normal);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_eq!(
        edits(&draft, &config.keybinds),
        Err(Conflict::OwnershipRequired(ModifierField::Secondary)),
    );
    let ownership = ManagedOwnership {
        base: Normal,
        primary: FamilyOwnership::Unknown,
        secondary: FamilyOwnership::Selected {
            leader: Some(key("Alt n")),
            slots: [(Normal, ManagedKey::Leader)].into(),
        },
    };
    draft.reset();
    refresh_with(&mut draft, &config, Normal, Some(ownership));
    assert_eq!(draft.secondary(), Some(&[Alt].into()));
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_eq!(
        edits(&draft, &config.keybinds),
        Ok(BindingEdits {
            keys_to_unbind: vec![(Normal, key("Alt n"))],
            keys_to_rebind: vec![(Normal, key("Super n"), vec![NEW_PANE])],
        })
    );
    replay(&mut draft, &mut config);
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());
    draft.toggle_modifier(ModifierField::Secondary, KeyModifier::Shift);
    replay(&mut draft, &mut config);
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());
    assert_binding(&config.keybinds, Normal, "Alt n", None);
    assert_binding(&config.keybinds, Normal, "Super n", None);
    assert_binding(&config.keybinds, Normal, "Super Shift n", Some(NEW_PANE));
    assert_binding(&config.keybinds, Normal, "Super Shift a", None);
    assert_binding(
        &config.keybinds,
        Normal,
        "Super f",
        Some(Action::ToggleFloatingPanes),
    );
    assert_binding(&config.keybinds, Pane, "Super Shift n", None);
}

#[test]
fn preset_rebind_secondary_modifier_moves_keep_the_selected_new_pane_key() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    let normal = config.keybinds.get_input_mode_mut(&Normal);
    normal.remove(&key("Alt n"));
    normal.insert(key("Alt F10"), vec![NEW_PANE]);
    normal.insert(key("Super n"), vec![NEW_PANE]);
    let mut draft = RebindDraft::default();
    refresh_with(
        &mut draft,
        &config,
        Normal,
        Some(ManagedOwnership {
            base: Normal,
            primary: FamilyOwnership::Unknown,
            secondary: FamilyOwnership::Selected {
                leader: Some(key("Alt F10")),
                slots: [
                    (Normal, ManagedKey::Leader),
                    (Normal, ManagedKey::Shortcut(BareKey::Char('f'))),
                ]
                .into(),
            },
        }),
    );

    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    replay(&mut draft, &mut config);
    assert!(!draft.is_dirty());
    assert_binding(&config.keybinds, Normal, "Alt F10", None);
    assert_binding(&config.keybinds, Normal, "Alt f", None);
    assert_binding(&config.keybinds, Normal, "Super F10", Some(NEW_PANE));
    assert_binding(
        &config.keybinds,
        Normal,
        "Super f",
        Some(Action::ToggleFloatingPanes),
    );

    draft.toggle_modifier(ModifierField::Secondary, Super);
    let ownership = replay(&mut draft, &mut config);
    assert_binding(&config.keybinds, Normal, "Super F10", None);
    assert_binding(&config.keybinds, Normal, "Super f", None);
    assert_binding(&config.keybinds, Normal, "F10", None);

    let mut reopened = RebindDraft::default();
    refresh_with(&mut reopened, &config, Normal, Some(ownership));
    for mut draft in [draft, reopened] {
        let mut config = config.clone();
        refresh(&mut draft, &config, Normal);
        assert!(!draft.is_dirty());
        draft.toggle_modifier(ModifierField::Secondary, Super);
        draft.toggle_modifier(ModifierField::Secondary, KeyModifier::Shift);
        replay(&mut draft, &mut config);
        assert!(!draft.is_dirty());
        assert_binding(&config.keybinds, Normal, "Super n", Some(NEW_PANE));
        assert_binding(&config.keybinds, Normal, "Super Shift F10", Some(NEW_PANE));
        assert_binding(&config.keybinds, Normal, "Super Shift n", None);
        assert_binding(
            &config.keybinds,
            Normal,
            "Super Shift f",
            Some(Action::ToggleFloatingPanes),
        );
        assert_binding(&config.keybinds, Pane, "Alt n", Some(NEW_PANE));
        assert_binding(&config.keybinds, Pane, "Super Shift n", None);
    }
}

#[test]
fn preset_rebind_moves_custom_new_pane_in_both_unlock_first_modes() {
    for normal_slot in [ManagedKey::Leader, ManagedKey::Shortcut(BareKey::F(10))] {
        let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
        let slots = [(Locked, ManagedKey::Leader), (Normal, normal_slot)].into();
        for mode in [Locked, Normal] {
            let bindings = config.keybinds.get_input_mode_mut(&mode);
            bindings.remove(&key("Alt n"));
            bindings.insert(key("Alt F10"), vec![NEW_PANE]);
        }
        config
            .keybinds
            .get_input_mode_mut(&Normal)
            .insert(key("Super F10"), vec![Action::NoOp]);
        let mut draft = RebindDraft::default();
        refresh_with(
            &mut draft,
            &config,
            Locked,
            Some(ManagedOwnership {
                base: Locked,
                primary: FamilyOwnership::Unknown,
                secondary: FamilyOwnership::Selected {
                    leader: Some(key("Alt F10")),
                    slots,
                },
            }),
        );
        draft.toggle_modifier(ModifierField::Secondary, Alt);
        draft.toggle_modifier(ModifierField::Secondary, Super);
        assert_conflict(
            edits(&draft, &config.keybinds),
            Normal,
            "Super F10",
            BindingConflict::Occupied {
                existing: vec![Action::NoOp],
                proposed: NEW_PANE,
            },
        );
        assert!(draft.is_dirty());

        config
            .keybinds
            .get_input_mode_mut(&Normal)
            .remove(&key("Super F10"));
        refresh(&mut draft, &config, Locked);
        let ownership = replay(&mut draft, &mut config);
        assert_eq!(
            ownership.secondary,
            FamilyOwnership::Selected {
                leader: Some(key("Super F10")),
                slots: [(Locked, ManagedKey::Leader), (Normal, normal_slot)].into(),
            },
        );
        assert!(!draft.is_dirty());
        for mode in [Locked, Normal] {
            assert_binding(&config.keybinds, mode, "Alt F10", None);
            assert_binding(&config.keybinds, mode, "Super F10", Some(NEW_PANE));
        }

        draft.toggle_modifier(ModifierField::Secondary, KeyModifier::Shift);
        replay(&mut draft, &mut config);
        assert!(!draft.is_dirty());
        for mode in [Locked, Normal] {
            assert_binding(&config.keybinds, mode, "Super F10", None);
            assert_binding(&config.keybinds, mode, "Super Shift F10", Some(NEW_PANE));
            assert_binding(
                &config.keybinds,
                mode,
                "Alt f",
                Some(Action::ToggleFloatingPanes),
            );
        }
    }
}

#[test]
fn preset_rebind_rejects_custom_new_pane_outside_unlock_first_modes() {
    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    for mode in [Locked, Pane] {
        config
            .keybinds
            .get_input_mode_mut(&mode)
            .insert(key("Alt F10"), vec![NEW_PANE]);
    }
    let ownership = ManagedOwnership {
        base: Locked,
        primary: FamilyOwnership::Unknown,
        secondary: FamilyOwnership::Selected {
            leader: Some(key("Alt F10")),
            slots: [(Locked, ManagedKey::Leader), (Pane, ManagedKey::Leader)].into(),
        },
    };
    let mut draft = RebindDraft::default();
    refresh_with(&mut draft, &config, Locked, Some(ownership.clone()));
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_conflict(
        edits(&draft, &config.keybinds),
        Pane,
        "Alt F10",
        BindingConflict::UnsupportedNewPaneMode,
    );
    assert!(draft.is_dirty());
    draft.reset();
    assert_eq!(
        plan(&draft, &config.keybinds).unwrap().ownership,
        Some(ownership)
    );
}

#[test]
fn preset_rebind_secondary_clear_finishes_with_corroborated_independent_aliases() {
    for (mode, chord, action) in [
        (Normal, "Super f", Action::ToggleFloatingPanes),
        (Pane, "Super n", NEW_PANE),
    ] {
        let mut config = parsed_preset(Preset::Default, &[Alt]);
        config
            .keybinds
            .get_input_mode_mut(&Normal)
            .insert(key("Super n"), vec![NEW_PANE]);
        config
            .keybinds
            .get_input_mode_mut(&mode)
            .insert(key(chord), vec![action.clone()]);
        let mut draft = RebindDraft::default();
        open_preset(&mut draft, &config, Preset::Default, &[Alt]);
        draft.toggle_modifier(ModifierField::Secondary, Alt);
        let ownership = replay(&mut draft, &mut config);
        for _ in 0..2 {
            refresh(&mut draft, &config, Normal);
            assert!(!draft.is_dirty());
            assert_eq!(draft.secondary(), None);
            assert_eq!(edits(&draft, &config.keybinds), Ok(BindingEdits::default()));
        }
        draft = RebindDraft::default();
        refresh_with(&mut draft, &config, Normal, Some(ownership));
        assert_eq!(draft.secondary(), None);
        assert_eq!(edits(&draft, &config.keybinds), Ok(BindingEdits::default()));
        draft.toggle_modifier(ModifierField::Secondary, Super);
        draft.toggle_modifier(ModifierField::Secondary, KeyModifier::Shift);
        replay(&mut draft, &mut config);
        refresh(&mut draft, &config, Normal);
        assert!(!draft.is_dirty());
        assert_binding(&config.keybinds, Normal, "Super n", Some(NEW_PANE));
        assert_binding(&config.keybinds, mode, chord, Some(action));
        assert_binding(&config.keybinds, Normal, "Super Shift n", Some(NEW_PANE));
    }
}

#[test]
fn preset_rebind_secondary_clear_leaves_independent_new_pane_and_finishes() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Super n"), vec![NEW_PANE]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    refresh(&mut draft, &config, Normal);
    assert!(draft.is_dirty());
    let mut without_anchor = config.clone();
    without_anchor
        .keybinds
        .get_input_mode_mut(&Normal)
        .remove(&key("Alt n"));
    refresh(&mut draft, &without_anchor, Normal);
    assert!(draft.is_dirty());
    assert!(edits(&draft, &without_anchor.keybinds)
        .unwrap()
        .keys_to_unbind
        .contains(&(Normal, key("Alt a"))));
    // The old chord reappeared after its ownership was lost.
    refresh(&mut draft, &config, Normal);
    let ownership = replay(&mut draft, &mut config);
    for _ in 0..2 {
        refresh(&mut draft, &config, Normal);
        assert!(!draft.is_dirty());
        assert_eq!(draft.secondary(), None);
        assert_eq!(edits(&draft, &config.keybinds), Ok(BindingEdits::default()));
    }
    assert_binding(&config.keybinds, Normal, "Alt n", Some(NEW_PANE));
    assert_binding(&config.keybinds, Pane, "Alt n", None);
    assert_binding(&config.keybinds, Normal, "Alt a", None);
    assert_binding(&config.keybinds, Normal, "Super n", Some(NEW_PANE));

    let mut reopened = RebindDraft::default();
    refresh_with(&mut reopened, &config, Normal, Some(ownership));
    assert_eq!(reopened.secondary(), None);
    assert_eq!(
        edits(&reopened, &config.keybinds),
        Ok(BindingEdits::default())
    );
    reopened.toggle_modifier(ModifierField::Secondary, Super);
    reopened.toggle_modifier(ModifierField::Secondary, KeyModifier::Shift);
    replay(&mut reopened, &mut config);
    assert_binding(&config.keybinds, Normal, "Super n", Some(NEW_PANE));
    assert_binding(&config.keybinds, Normal, "Alt n", Some(NEW_PANE));
    assert_binding(&config.keybinds, Normal, "Super Shift n", None);
    assert_binding(&config.keybinds, Pane, "Super Shift n", Some(NEW_PANE));
}

#[test]
fn preset_rebind_reopens_the_moved_secondary_with_a_new_pane_alias() {
    use KeyModifier::Shift;

    let mut config = parsed_preset(Preset::Default, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Shift n"), vec![NEW_PANE]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    let ownership = replay(&mut draft, &mut config);
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());
    assert_eq!(edits(&draft, &config.keybinds), Ok(BindingEdits::default()));

    let mut reopened = RebindDraft::default();
    refresh_with(&mut reopened, &config, Normal, Some(ownership));
    assert_eq!(reopened.secondary(), Some(&[Super].into()));
    reopened.toggle_modifier(ModifierField::Secondary, Shift);
    replay(&mut reopened, &mut config);
    assert_secondary(
        &config.keybinds,
        Preset::Default,
        "Super",
        Some("Super Shift"),
    );
    assert_binding(&config.keybinds, Normal, "Shift n", Some(NEW_PANE));
}

#[test]
fn preset_rebind_repeated_secondary_move_preserves_an_excluded_slot() {
    let mut config = parsed_preset(Preset::Default, &[Alt]);
    let normal = config.keybinds.get_input_mode_mut(&Normal);
    normal.remove(&key("Alt f"));
    normal.insert(key("Super f"), vec![Action::ToggleFloatingPanes]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    let ownership = replay(&mut draft, &mut config);
    let mut draft = RebindDraft::default();
    refresh_with(&mut draft, &config, Normal, Some(ownership));
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());

    draft.toggle_modifier(ModifierField::Secondary, KeyModifier::Shift);
    replay(&mut draft, &mut config);
    assert_binding(
        &config.keybinds,
        Normal,
        "Super f",
        Some(Action::ToggleFloatingPanes),
    );
    assert_binding(&config.keybinds, Normal, "Super Shift f", None);
    assert_binding(
        &config.keybinds,
        Pane,
        "Super Shift f",
        Some(Action::ToggleFloatingPanes),
    );
}

#[test]
fn preset_rebind_repeated_secondary_move_rejects_an_identical_destination() {
    use KeyModifier::Shift;

    let mut config = parsed_preset(Preset::Default, &[Alt]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Super f"), vec![Action::ToggleFloatingPanes]);
    let mut draft = RebindDraft::default();
    open_preset(&mut draft, &config, Preset::Default, &[Alt]);
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    assert_conflict(
        edits(&draft, &config.keybinds),
        Normal,
        "Super f",
        BindingConflict::AlreadyBound,
    );
    assert!(draft.is_dirty());
    draft.toggle_modifier(ModifierField::Secondary, Shift);
    let ownership = replay(&mut draft, &mut config);
    refresh(&mut draft, &config, Normal);
    assert!(!draft.is_dirty());
    let mut draft = RebindDraft::default();
    refresh_with(&mut draft, &config, Normal, Some(ownership));
    draft.toggle_modifier(ModifierField::Secondary, Alt);
    replay(&mut draft, &mut config);
    assert_binding(&config.keybinds, Normal, "Alt f", None);
    assert_binding(
        &config.keybinds,
        Normal,
        "Super f",
        Some(Action::ToggleFloatingPanes),
    );
    for mode in [Normal, Pane] {
        assert_binding(&config.keybinds, mode, "Super Shift f", None);
        assert_binding(
            &config.keybinds,
            mode,
            "Alt Super Shift f",
            Some(Action::ToggleFloatingPanes),
        );
    }
    assert_binding(&config.keybinds, Normal, "Super n", None);
    assert_binding(
        &config.keybinds,
        Normal,
        "Alt Super Shift n",
        Some(NEW_PANE),
    );
}

/// A leader family, with leaders whose generated shortcuts do not meet.
#[derive(Clone, Copy, Debug)]
struct Leaders {
    preset: Preset,
    field: ModifierField,
}

const LEADERS: [Leaders; 4] = [
    Leaders {
        preset: Preset::Default,
        field: ModifierField::Primary,
    },
    Leaders {
        preset: Preset::UnlockFirst,
        field: ModifierField::Primary,
    },
    Leaders {
        preset: Preset::Default,
        field: ModifierField::Secondary,
    },
    Leaders {
        preset: Preset::UnlockFirst,
        field: ModifierField::Secondary,
    },
];

fn modifiers(keys: &[KeyModifier]) -> Modifiers {
    keys.iter().copied().collect()
}

impl Leaders {
    fn start(self) -> Modifiers {
        match self.field {
            ModifierField::Primary => modifiers(&[Ctrl]),
            ModifierField::Secondary => modifiers(&[Alt]),
        }
    }

    fn clearable(self) -> bool {
        self.preset == Preset::Default
    }

    fn config(self, leader: &Modifiers) -> Config {
        let (primary, secondary) = match self.field {
            ModifierField::Primary => (leader.clone(), modifiers(&[Alt])),
            ModifierField::Secondary => (modifiers(&[Ctrl, KeyModifier::Shift]), leader.clone()),
        };
        Config::from_kdl(&generate(self.preset, &primary, &secondary), None).unwrap()
    }

    fn key(self, leader: &Modifiers) -> KeyWithModifier {
        let bare = match self.field {
            ModifierField::Primary => 'g',
            ModifierField::Secondary => 'n',
        };
        KeyWithModifier::new_with_modifiers(BareKey::Char(bare), leader.clone())
    }

    /// Add another leader's own shortcuts to a keymap.
    fn add(self, config: &mut Config, leader: &Modifiers) {
        let toggle = self.preset == Preset::UnlockFirst && self.field == ModifierField::Primary;
        for (mode, bindings) in self.config(leader).keybinds.0 {
            for (key, actions) in bindings {
                if key.key_modifiers == *leader && (!toggle || key == self.key(leader)) {
                    config
                        .keybinds
                        .get_input_mode_mut(&mode)
                        .insert(key, actions);
                }
            }
        }
    }

    fn choose(self, draft: &mut RebindDraft, leader: &Modifiers) {
        if draft.unlock_first() && self.field == ModifierField::Primary {
            draft.begin_capture();
            assert_eq!(draft.key(self.key(leader)), Some(Intent::Captured));
            return;
        }
        let current = match self.field {
            ModifierField::Primary => draft.primary(),
            ModifierField::Secondary => draft.secondary(),
        };
        let current = current.cloned().unwrap_or_default();
        for modifier in current.symmetric_difference(leader) {
            draft.toggle_modifier(self.field, *modifier);
        }
    }

    fn leader(self, record: &Record) -> Option<KeyWithModifier> {
        match record.ownership.family(self.field) {
            FamilyOwnership::Selected { leader, .. } => leader.clone(),
            _ => None,
        }
    }
}

fn base(config: &Config) -> InputMode {
    config.options.default_mode.unwrap_or(Normal)
}

fn update(draft: &mut RebindDraft, config: &Config) {
    draft.refresh(&mode_info(config, base(config), Some(true)), None);
}

fn reopen(config: &Config, records: &[&Record]) -> RebindDraft {
    let mut draft = RebindDraft::default();
    update(&mut draft, config);
    assert!(draft.needs_recognition());
    draft.recognize(records);
    assert!(!draft.needs_recognition());
    draft
}

/// Apply a draft the way the editor does, and give back what it remembers.
fn apply(draft: &mut RebindDraft, config: &mut Config) -> Record {
    let plan = draft
        .plan_live()
        .unwrap_or_else(|conflict| panic!("{conflict:?}"));
    for (mode, key) in &plan.edits.keys_to_unbind {
        config.keybinds.get_input_mode_mut(mode).remove(key);
    }
    for (mode, key, actions) in &plan.edits.keys_to_rebind {
        config
            .keybinds
            .get_input_mode_mut(mode)
            .insert(key.clone(), actions.clone());
    }
    draft.adopt(&plan);
    assert!(!draft.is_dirty());
    draft.record().unwrap()
}

fn remove(config: &mut Config, chord: &str) {
    for bindings in config.keybinds.0.values_mut() {
        bindings.remove(&key(chord));
    }
}

fn uses_modifiers(config: &Config, leader: &Modifiers, action: &Action) -> bool {
    config.keybinds.0.values().any(|bindings| {
        bindings.iter().any(|(key, actions)| {
            key.key_modifiers == *leader && actions.as_slice() == std::slice::from_ref(action)
        })
    })
}

#[test]
fn rebind_ownership_generated_slots_match_the_parser_and_are_recognized() {
    preset_matrix(|preset, primary, secondary, source| {
        let case = format!("{preset:?} ({primary:?}, {secondary:?})");
        let parse = |text: &str| -> Modifiers {
            text.split_whitespace()
                .map(|key| key.parse().unwrap())
                .collect()
        };
        let (primary, secondary) = (parse(primary), parse(secondary));
        let config = Config::from_kdl(&source, None).unwrap();
        let info = mode_info(&config, base(&config), None);
        let mut draft = RebindDraft::default();
        draft.refresh(
            &info,
            Some(ManagedOwnership::from_preset(preset, &primary, &secondary)),
        );
        let owned = draft.record().unwrap();
        assert_eq!(
            generated_slots(preset, &primary, &secondary),
            owned.ownership,
            "{case} generated slots"
        );
        let recognized = reopen(&config, &[]).record().unwrap();
        assert_eq!(recognized, owned, "{case} without a record");
        assert_eq!(
            reopen(&config, &[&owned]).record().unwrap(),
            owned,
            "{case}"
        );
        let preset = PendingPreset {
            preset,
            primary,
            secondary,
        };
        assert_eq!(preset.confirm(&info), Some(owned), "{case} preset");
    });
}

#[test]
fn rebind_ownership_goldens_move_and_clear_after_reopening() {
    use KeyModifier::Shift;

    let target = modifiers(&[Alt, Super]);
    for (preset, primary, secondary) in [
        (Preset::Default, &[Ctrl][..], &[Alt][..]),
        (Preset::Default, &[], &[Alt]),
        (Preset::Default, &[Ctrl], &[]),
        (Preset::Default, &[], &[]),
        (Preset::Default, &[Ctrl], &[Ctrl]),
        (Preset::Default, &[Ctrl], &[Shift]),
        (Preset::UnlockFirst, &[Ctrl], &[Alt]),
        (Preset::UnlockFirst, &[], &[]),
        (Preset::UnlockFirst, &[Ctrl], &[Alt, Shift]),
    ] {
        let source = generate(preset, &modifiers(primary), &modifiers(secondary));
        let original = Config::from_kdl(&source, None).unwrap();
        let stored = reopen(&original, &[]).record().unwrap();
        for records in [vec![], vec![&stored]] {
            for field in [ModifierField::Primary, ModifierField::Secondary] {
                let case = format!("{preset:?} {primary:?} {secondary:?} {field:?}");
                let leaders = Leaders { preset, field };
                let mut config = original.clone();
                let mut draft = reopen(&config, &records);
                leaders.choose(&mut draft, &target);
                let moved = apply(&mut draft, &mut config);
                assert_eq!(leaders.leader(&moved), Some(leaders.key(&target)), "{case}");
                update(&mut draft, &config);
                assert_eq!(draft.record(), Some(moved.clone()), "{case}");

                let mut draft = reopen(&config, &[&moved]);
                assert_eq!(draft.record(), Some(moved), "{case}");
                if preset == Preset::UnlockFirst {
                    // Without a secondary leader, o in Normal was never one of its shortcuts.
                    if field == ModifierField::Secondary && !secondary.is_empty() {
                        leaders.choose(&mut draft, &Modifiers::new());
                        assert!(matches!(
                            draft.plan_live(),
                            Err(Conflict::Binding {
                                mode: Normal,
                                key: chord,
                                reason: BindingConflict::Occupied { .. },
                            }) if chord == key("o")
                        ));
                    }
                    continue;
                }
                leaders.choose(&mut draft, &Modifiers::new());
                let cleared = apply(&mut draft, &mut config);
                assert!(
                    matches!(
                        cleared.ownership.family(field),
                        FamilyOwnership::Inactive { .. }
                    ),
                    "{case}"
                );
                assert_eq!(
                    reopen(&config, &[&cleared]).record(),
                    Some(cleared),
                    "{case}"
                );
                // A lost record leaves a keymap without this leader, which can be added again.
                let mut draft = reopen(&config, &[]);
                leaders.choose(&mut draft, &target);
                apply(&mut draft, &mut config);
            }
        }
    }
}

#[test]
fn rebind_ownership_two_live_leaders_need_the_user() {
    for leaders in LEADERS {
        // Another client saved a move of its own, or the managed file restored the old leader.
        for other in [modifiers(&[Ctrl, Alt]), leaders.start()] {
            let case = format!("{leaders:?} {other:?}");
            let moved = modifiers(&[Super]);
            let mut config = leaders.config(&leaders.start());
            let mut open = reopen(&config, &[]);
            leaders.choose(&mut open, &moved);
            let row = apply(&mut open, &mut config);
            leaders.add(&mut config, &other);

            update(&mut open, &config);
            open.recognize(&[&row]);
            for mut draft in [open, reopen(&config, &[&row]), reopen(&config, &[])] {
                assert!(draft.unconfirmed(leaders.field), "{case}");
                leaders.choose(&mut draft, &modifiers(&[KeyModifier::Shift, Super]));
                assert_eq!(
                    draft.plan_live(),
                    Err(Conflict::OwnershipRequired(leaders.field)),
                    "{case}"
                );
                draft.reset();

                let choices = draft.choices(leaders.field);
                let found: BTreeSet<_> =
                    choices.iter().map(|choice| choice.leader.clone()).collect();
                assert_eq!(
                    found,
                    [&moved, &other]
                        .map(|leader| Some(leaders.key(leader)))
                        .into(),
                    "{case}"
                );
                for (kept, choice) in [(&other, &moved), (&moved, &other)] {
                    let answer = choices
                        .iter()
                        .find(|found| found.leader == Some(leaders.key(choice)))
                        .unwrap();
                    assert_eq!(answer.other_leaders, [leaders.key(kept)], "{case}");
                    assert!(answer.excluded.is_empty(), "{case} {:?}", answer.excluded);

                    let mut config = config.clone();
                    let mut draft = reopen(&config, &[&row]);
                    draft.confirm(leaders.field, answer);
                    assert!(!draft.unconfirmed(leaders.field), "{case}");
                    // The other leader was acknowledged in this editor only.
                    update(&mut draft, &config);
                    assert!(!draft.unconfirmed(leaders.field), "{case}");
                    let confirmed = draft.record().unwrap();
                    assert!(
                        reopen(&config, &[&confirmed]).unconfirmed(leaders.field),
                        "{case}"
                    );
                    if !leaders.clearable() {
                        continue;
                    }
                    leaders.choose(&mut draft, &Modifiers::new());
                    let cleared = apply(&mut draft, &mut config);
                    update(&mut draft, &config);
                    assert_eq!(draft.record().as_ref(), Some(&cleared), "{case}");
                    let reopened = reopen(&config, &[&cleared]).record().unwrap();
                    assert_eq!(leaders.leader(&reopened), Some(leaders.key(kept)), "{case}");
                }
            }
        }
    }
}

#[test]
fn rebind_ownership_follows_a_leader_that_was_replaced_or_restored() {
    let (start, moved) = (modifiers(&[Ctrl]), modifiers(&[Super]));
    for leaders in LEADERS {
        let original = leaders.config(&start);
        let mut config = original.clone();
        let mut draft = reopen(&config, &[]);
        leaders.choose(&mut draft, &moved);
        let row = apply(&mut draft, &mut config);
        // The old leader is back in place of the new one.
        update(&mut draft, &original);
        // That update is equal to one queued before the apply, so it changes nothing yet.
        assert_eq!(draft.record().as_ref(), Some(&row), "{leaders:?}");
        update(&mut draft, &config);
        update(&mut draft, &original);
        assert!(draft.needs_recognition(), "{leaders:?}");
        draft.recognize(&[&row]);
        for draft in [draft, reopen(&original, &[&row])] {
            assert_eq!(
                leaders.leader(&draft.record().unwrap()),
                Some(leaders.key(&start)),
                "{leaders:?}"
            );
        }
        if !leaders.clearable() {
            continue;
        }

        let mut config = original.clone();
        let mut open = reopen(&config, &[]);
        leaders.choose(&mut open, &Modifiers::new());
        let cleared = apply(&mut open, &mut config);
        update(&mut open, &config);
        for returned in [&start, &modifiers(&[Ctrl, Alt])] {
            let mut config = config.clone();
            leaders.add(&mut config, returned);
            let witness = serde_json::to_string(&cleared.witness).unwrap();
            assert!(!witness.contains("Ctrl\",\"Alt"), "{witness}");
            let mut open = reopen(&config, &[&cleared]);
            assert_eq!(
                leaders.leader(&open.record().unwrap()),
                Some(leaders.key(returned)),
                "{leaders:?}"
            );
            let new_leader = modifiers(&[KeyModifier::Shift, Super]);
            leaders.choose(&mut open, &new_leader);
            apply(&mut open, &mut config);
            let action = match leaders.field {
                ModifierField::Primary => Action::Quit,
                ModifierField::Secondary => NEW_PANE,
            };
            assert!(!uses_modifiers(&config, returned, &action), "{leaders:?}");
            assert!(uses_modifiers(&config, &new_leader, &action), "{leaders:?}");
        }
        // The same, seen by the editor that cleared it.
        update(&mut open, &original);
        assert!(open.needs_recognition(), "{leaders:?}");
        open.recognize(&[&cleared]);
        assert_eq!(
            leaders.leader(&open.record().unwrap()),
            Some(leaders.key(&start)),
            "{leaders:?}"
        );
    }
}

#[test]
fn rebind_ownership_detects_a_second_toggle_when_only_the_action_changes() {
    let mut config = LEADERS[0].config(&modifiers(&[Ctrl]));
    for (mode, action) in [(Locked, switch(Normal)), (Normal, Action::Quit)] {
        config
            .keybinds
            .get_input_mode_mut(&mode)
            .insert(key("Super g"), vec![action]);
    }
    let mut draft = reopen(&config, &[]);
    let row = apply(&mut draft, &mut config);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Super g"), vec![switch(Locked)]);

    update(&mut draft, &config);
    assert!(draft.needs_recognition());
    draft.recognize(&[&row]);
    let field = ModifierField::Primary;
    for mut editor in [draft, reopen(&config, &[&row])] {
        assert!(editor.unconfirmed(field));
        let choices = editor.choices(field);
        let ctrl = choices
            .iter()
            .find(|choice| choice.leader == Some(key("Ctrl g")))
            .unwrap();
        assert_eq!(ctrl.other_leaders, [key("Super g")]);
        editor.confirm(field, ctrl);
        update(&mut editor, &config);
        assert!(!editor.unconfirmed(field));
    }
}

#[test]
fn rebind_ownership_partial_second_toggle_is_not_inferred_away() {
    for leaders in &LEADERS[..2] {
        let mut config = leaders.config(&modifiers(&[Super]));
        for (mode, target) in [(Locked, Normal), (Normal, Locked)] {
            config
                .keybinds
                .get_input_mode_mut(&mode)
                .insert(key("Ctrl Alt g"), vec![switch(target)]);
        }
        let draft = reopen(&config, &[]);
        assert!(draft.unconfirmed(leaders.field), "{leaders:?}");
        assert!(draft
            .choices(leaders.field)
            .iter()
            .all(|choice| choice.leader.is_some()));
    }
}

#[test]
fn rebind_ownership_unrelated_bindings_only_matter_when_new() {
    for leaders in LEADERS {
        let unrelated = match leaders.field {
            ModifierField::Primary => (Locked, key("Super F9"), vec![switch(Normal)]),
            ModifierField::Secondary => (Normal, key("Super F9"), vec![NEW_PANE]),
        };
        let bind = |config: &mut Config| {
            let (mode, key, actions) = unrelated.clone();
            config
                .keybinds
                .get_input_mode_mut(&mode)
                .insert(key, actions);
        };
        for known in [true, false] {
            let mut config = leaders.config(&modifiers(&[Ctrl]));
            if known {
                bind(&mut config);
            }
            // Leave one shortcut out, so that only a record can describe the keymap.
            let excluded = match leaders.field {
                ModifierField::Primary => "Ctrl g",
                ModifierField::Secondary => "Ctrl f",
            };
            config
                .keybinds
                .get_input_mode_mut(&Normal)
                .remove(&key(excluded));
            let mut draft = reopen(&config, &[]);
            assert!(draft.unconfirmed(leaders.field), "{leaders:?}");
            let choice = draft.choices(leaders.field).remove(0);
            draft.confirm(leaders.field, &choice);
            let selected = draft.record().unwrap();
            let mut records = vec![(config.clone(), selected)];
            if leaders.clearable() {
                leaders.choose(&mut draft, &Modifiers::new());
                let inactive = apply(&mut draft, &mut config);
                records.push((config, inactive));
            }
            for (mut config, record) in records {
                if !known {
                    bind(&mut config);
                }
                let reopened = reopen(&config, &[&record]);
                assert_eq!(
                    reopened.unconfirmed(leaders.field),
                    !known,
                    "{leaders:?} {record:?}"
                );
                if known {
                    assert_eq!(reopened.record(), Some(record));
                }
            }
        }
    }
}

fn excluded(chord: &str, modes: &[InputMode], reason: Exclusion) -> Vec<Excluded> {
    modes
        .iter()
        .map(|mode| Excluded {
            mode: *mode,
            key: key(chord),
            reason,
        })
        .collect()
}

#[test]
fn rebind_ownership_customized_keymaps_offer_one_leader_with_its_exclusions() {
    let primary_modes: Vec<_> = MODES
        .into_iter()
        .filter(|mode| !matches!(mode, Locked | Select))
        .collect();
    let stock = Config::from_default_assets().unwrap();
    let recognized = reopen(&stock, &[]);
    assert_eq!(recognized.primary(), Some(&modifiers(&[Ctrl])));
    assert_eq!(recognized.secondary(), Some(&modifiers(&[Alt])));

    type Edit = Option<Vec<Action>>;
    let cases: [(Config, ModifierField, &str, &[InputMode], Edit); 6] = [
        (
            stock.clone(),
            ModifierField::Primary,
            "Ctrl q",
            &primary_modes,
            None,
        ),
        (
            stock.clone(),
            ModifierField::Primary,
            "Ctrl q",
            &[Normal],
            Some(vec![Action::NoOp]),
        ),
        (
            stock.clone(),
            ModifierField::Primary,
            "Ctrl p",
            &[Normal, Tab],
            Some(vec![Action::NoOp]),
        ),
        (
            stock.clone(),
            ModifierField::Secondary,
            "Alt f",
            &primary_modes,
            None,
        ),
        (
            stock,
            ModifierField::Secondary,
            "Alt n",
            &primary_modes,
            None,
        ),
        (
            parsed_preset(Preset::UnlockFirst, &[Alt]),
            ModifierField::Primary,
            "Ctrl g",
            &[Pane],
            None,
        ),
    ];
    for (mut config, field, chord, modes, edit) in cases {
        let case = format!("{chord} {modes:?} {edit:?}");
        let preset = match base(&config) {
            Locked => Preset::UnlockFirst,
            _ => Preset::Default,
        };
        let leaders = Leaders { preset, field };
        for mode in modes {
            let bindings = config.keybinds.get_input_mode_mut(mode);
            match &edit {
                Some(actions) => bindings.insert(key(chord), actions.clone()),
                None => bindings.remove(&key(chord)),
            };
        }
        let reason = match edit {
            Some(_) => Exclusion::OtherAction,
            None => Exclusion::NotBound,
        };
        let mut draft = reopen(&config, &[]);
        assert!(draft.unconfirmed(field), "{case}");
        let choices = draft.choices(field);
        assert_eq!(choices.len(), 1, "{case}: {choices:?}");
        let mut expected = excluded(chord, modes, reason);
        expected.sort_by_key(|excluded| excluded.mode);
        assert_eq!(choices[0].excluded, expected, "{case}");
        assert!(choices[0].other_leaders.is_empty(), "{case}");

        draft.confirm(field, &choices[0]);
        let target = modifiers(&[KeyModifier::Shift, Super]);
        leaders.choose(&mut draft, &target);
        let moved = apply(&mut draft, &mut config);
        let mut replacement = key(chord);
        replacement.key_modifiers = target;
        let check = |config: &Config| {
            for mode in modes {
                let bindings = &config.keybinds.0[mode];
                assert_eq!(bindings.get(&key(chord)), edit.as_ref(), "{case} {mode:?}");
                assert_eq!(bindings.get(&replacement), None, "{case} {mode:?}");
            }
        };
        check(&config);
        let mut draft = reopen(&config, &[&moved]);
        assert_eq!(draft.record(), Some(moved), "{case}");
        if leaders.clearable() {
            leaders.choose(&mut draft, &Modifiers::new());
            let cleared = apply(&mut draft, &mut config);
            check(&config);
            assert_eq!(
                reopen(&config, &[&cleared]).record(),
                Some(cleared),
                "{case}"
            );
        }
    }
}

#[test]
fn rebind_ownership_aliases_without_a_leader_offer_no_leader() {
    let mut config = parsed_preset(Preset::Default, &[]);
    config
        .keybinds
        .get_input_mode_mut(&Normal)
        .insert(key("Super f"), vec![Action::ToggleFloatingPanes]);
    let mut draft = reopen(&config, &[]);
    assert!(draft.unconfirmed(ModifierField::Secondary));
    assert!(!draft.unconfirmed(ModifierField::Primary));
    draft.toggle_modifier(ModifierField::Primary, Alt);
    let choices = draft.choices(ModifierField::Secondary);
    let offered: Vec<_> = choices.iter().map(|choice| choice.leader.clone()).collect();
    assert_eq!(offered, [Some(key("Super n")), None]);
    assert_eq!(choices[0].manages, [(Normal, key("Super f"))].into());
    assert_eq!(choices[1].stays, [(Normal, key("Super f"))].into());

    // Answering for one leader keeps the pending edit of the other.
    draft.confirm(ModifierField::Secondary, &choices[1]);
    assert_eq!(draft.primary(), Some(&modifiers(&[Ctrl, Alt])));
    draft.toggle_modifier(ModifierField::Secondary, Ctrl);
    draft.toggle_modifier(ModifierField::Secondary, Super);
    let record = apply(&mut draft, &mut config);
    assert_binding(
        &config.keybinds,
        Normal,
        "Super f",
        Some(Action::ToggleFloatingPanes),
    );
    assert_binding(&config.keybinds, Normal, "Ctrl Super n", Some(NEW_PANE));
    assert_binding(&config.keybinds, Normal, "Ctrl Alt p", Some(switch(Pane)));
    assert_eq!(reopen(&config, &[&record]).record(), Some(record));

    let mut config = parsed_preset(Preset::UnlockFirst, &[Alt]);
    remove(&mut config, "Ctrl g");
    let draft = reopen(&config, &[]);
    let choices = draft.choices(ModifierField::Primary);
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].leader, None);
    assert!(choices[0].stays.is_empty(), "{:?}", choices[0].stays);
}

#[test]
fn rebind_ownership_lost_locked_exit_can_be_cleared_but_not_moved() {
    let leaders = LEADERS[0];
    let mut config = leaders.config(&modifiers(&[Ctrl]));
    let mut draft = reopen(&config, &[]);
    config
        .keybinds
        .get_input_mode_mut(&Locked)
        .remove(&key("Ctrl g"));
    update(&mut draft, &config);
    draft.recognize(&[]);
    for mut draft in [draft, reopen(&config, &[])] {
        assert!(draft.unconfirmed(ModifierField::Primary));
        let choices = draft.choices(ModifierField::Primary);
        assert_eq!(choices.len(), 1);
        assert_eq!(
            choices[0].excluded,
            excluded("Ctrl g", &[Locked], Exclusion::NotBound)
        );
        draft.confirm(ModifierField::Primary, &choices[0]);
        leaders.choose(&mut draft, &modifiers(&[Super]));
        assert!(matches!(
            draft.plan_live(),
            Err(Conflict::Binding {
                reason: BindingConflict::LastLockedExit,
                ..
            })
        ));
        leaders.choose(&mut draft, &Modifiers::new());
        let mut config = config.clone();
        apply(&mut draft, &mut config);
        assert_binding(&config.keybinds, Normal, "Ctrl g", None);
    }
}

#[test]
fn rebind_ownership_legacy_keyboards_keep_a_locked_exit_they_can_send() {
    use KeyModifier::Shift;

    let open = |config: &Config, kitty| {
        let mut draft = RebindDraft::default();
        draft.refresh(&mode_info(config, base(config), kitty), None);
        draft.recognize(&[]);
        draft
    };
    let refused = |draft: &RebindDraft| {
        assert!(matches!(
            draft.plan_live(),
            Err(Conflict::Binding {
                reason: BindingConflict::LastLockedExit,
                ..
            })
        ));
    };
    for secondary in [&[Alt][..], &[], &[Alt, Shift]] {
        for chord in SUGGESTED_UNLOCK_KEYS.into_iter().chain(["Ctrl j"]) {
            // Capturing the current toggle is no change.
            let start = if key(chord) == key("Ctrl g") {
                Alt
            } else {
                Ctrl
            };
            let source = generate(Preset::UnlockFirst, &[start].into(), &modifiers(secondary));
            for kitty in [None, Some(false)] {
                let mut config = Config::from_kdl(&source, None).unwrap();
                let mut draft = open(&config, kitty);
                draft.begin_capture();
                assert_eq!(draft.key(key(chord)), Some(Intent::Captured));
                apply(&mut draft, &mut config);
                assert_binding(&config.keybinds, Locked, chord, Some(switch(Normal)));
                assert_eq!(draft.unlock(), Some(&key(chord)));
            }
        }
        let config = parsed_preset(Preset::UnlockFirst, secondary);
        for chord in ["Ctrl m", "Ctrl i", "Ctrl [", "Super g", "Ctrl Shift g"] {
            for kitty in [None, Some(true)] {
                let mut draft = open(&config, kitty);
                draft.begin_capture();
                assert_eq!(draft.key(key(chord)), Some(Intent::Captured));
                if kitty.is_none() {
                    refused(&draft);
                } else {
                    apply(&mut draft, &mut config.clone());
                }
            }
        }
    }
    for secondary in [&[Alt][..], &[]] {
        let mut config = parsed_preset(Preset::Default, secondary);
        let mut draft = open(&config, None);
        draft.toggle_modifier(ModifierField::Primary, Alt);
        apply(&mut draft, &mut config);
        assert_binding(&config.keybinds, Locked, "Ctrl Alt g", Some(switch(Normal)));
    }

    // Locked can still be entered, so the last exit has to be one this client can send.
    for (exit, allowed) in [("Ctrl m", false), ("Ctrl j", true)] {
        let mut config = parsed_preset(Preset::Default, &[Alt]);
        for (mode, chord, target) in [(Locked, exit, Normal), (Normal, "F12", Locked)] {
            config
                .keybinds
                .get_input_mode_mut(&mode)
                .insert(key(chord), vec![switch(target)]);
        }
        let mut draft = open(&config, None);
        draft.toggle_modifier(ModifierField::Primary, Ctrl);
        if allowed {
            apply(&mut draft, &mut config);
        } else {
            refused(&draft);
        }
    }
}

#[test]
fn rebind_ownership_waits_for_the_preset_that_was_sent() {
    let old = parsed_preset(Preset::Default, &[Alt]);
    for (preset, primary, secondary) in [
        (Preset::Default, &[Ctrl][..], &[][..]),
        (Preset::Default, &[Super], &[Alt]),
        (Preset::Default, &[], &[]),
        (Preset::Default, &[], &[Alt]),
        (Preset::UnlockFirst, &[Ctrl], &[Alt]),
    ] {
        let pending = PendingPreset {
            preset,
            primary: modifiers(primary),
            secondary: modifiers(secondary),
        };
        let info = |config: &Config| mode_info(config, Normal, None);
        assert_eq!(pending.confirm(&info(&old)), None, "{pending:?}");
        let source = generate(preset, &pending.primary, &pending.secondary);
        let live = Config::from_kdl(&source, None).unwrap();
        // The base mode can arrive after the bindings.
        let mut halfway = info(&live);
        halfway.base_mode = Some(match preset {
            Preset::Default => Locked,
            Preset::UnlockFirst => Normal,
        });
        assert_eq!(pending.confirm(&halfway), None, "{pending:?}");
        let record = pending.confirm(&info(&live)).unwrap();
        let mut draft = RebindDraft::default();
        draft.restore(&info(&live), record.clone());
        assert_eq!(draft.record(), Some(record));
    }
}
