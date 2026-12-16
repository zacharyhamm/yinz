use crate::tests::plugin_with_replies;
use serde_json::json;
use std::collections::BTreeSet;
use yinz_builtins::configuration_presets::{generate, Preset};
use yinz_config::config::Config;
use yinz_steel::Runtime;
use yinz_types::data::{BareKey, InputMode, KeyModifier, KeyWithModifier};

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
