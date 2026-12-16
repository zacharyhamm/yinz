use crate::tests::plugin_with_replies;
use serde_json::json;
use std::collections::BTreeSet;
use yinz_builtins::{
    configuration_presets::{generate, Preset},
    configuration_rebind::{
        BindingConflict, BindingEdits, Conflict, FamilyOwnership, Intent, ManagedKey,
        ManagedOwnership, ModifierField, RebindDraft, RebindPlan, WriteTarget,
    },
};
use yinz_config::config::Config;
use yinz_steel::Runtime;
use yinz_types::{
    data::{BareKey, InputMode, InputMode::*, KeyModifier, KeyWithModifier, ModeInfo},
    input::{actions::Action, keybinds::Keybinds},
};
use KeyModifier::{Alt, Ctrl, Super};

fn configuration() -> Runtime {
    plugin_with_replies(
        "configuration",
        json!({"is_setup_wizard": "false"}),
        Default::default(),
    )
    .0
}

fn steel_preset(runtime: &mut Runtime, preset: Preset, primary: &str, secondary: &str) -> String {
    let function = match preset {
        Preset::Default => "configuration-default-keybinds",
        Preset::UnlockFirst => "configuration-unlock-first-keybinds",
    };
    runtime
        .invoke(function, vec![json!(primary), json!(secondary)])
        .unwrap_or_else(|error| panic!("{function} ({primary:?}, {secondary:?}): {error}"))
        .as_str()
        .expect("preset KDL string")
        .to_owned()
}

#[test]
fn preset_goldens_match_steel_and_rust() {
    use Preset::{Default, UnlockFirst};

    let mut runtime = configuration();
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
        assert_eq!(
            steel_preset(&mut runtime, preset, primary, secondary),
            expected,
            "Steel {case}"
        );
        let modifiers = |text: &str| -> BTreeSet<KeyModifier> {
            text.split_whitespace()
                .map(|key| key.parse().unwrap())
                .collect()
        };
        let primary = modifiers(primary);
        let secondary = modifiers(secondary);
        for _ in 0..2 {
            assert_eq!(
                generate(preset, &primary, &secondary),
                expected,
                "Rust {case}"
            );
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
fn preset_matrix_matches_steel() {
    let mut runtime = configuration();
    preset_matrix(|preset, primary, secondary, source| {
        assert_eq!(
            source,
            steel_preset(&mut runtime, preset, primary, secondary),
            "{preset:?} ({primary:?}, {secondary:?})"
        );
    });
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
    draft.refresh(
        &ModeInfo {
            mode,
            base_mode: config.options.default_mode,
            keybinds: config.keybinds.to_keybinds_vec(),
            ..ModeInfo::default()
        },
        ownership,
    );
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
    let mut info = ModeInfo {
        mode: Normal,
        base_mode: with_exit.options.default_mode,
        keybinds: with_exit.keybinds.to_keybinds_vec(),
        ..ModeInfo::default()
    };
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
