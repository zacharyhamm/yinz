use super::super::settings::tests::{catalog, parts, setting};
use super::super::tests::{binding, keymap, layers, leaf as bare, node, section, snapshot};
use super::*;
use serde_json::json;

fn value(name: &str, value: Value) -> Node {
    node(name, vec![value], vec![])
}

fn patch(path: &str, node: Option<Node>, reset: bool) -> Patch {
    Patch {
        path: parts(path),
        node,
        reset,
    }
}

/// Client 1 holds `client`, and the files `saved`.
fn state(saved: Vec<Node>, client: Vec<Node>) -> ConfigurationSnapshot {
    let mut state = snapshot(bare("unused"));
    state.catalog = catalog();
    state.saved = saved;
    state.clients.insert("1".into(), client);
    state
}

/// The origin and the text of one setting. The catalog must give the same state.
fn row(state: &ConfigurationSnapshot, name: &str) -> (Origin, String) {
    let inspection = Inspection::new(state, "1");
    let catalog = state.catalog.iter().zip(inspection.catalog());
    let (setting, found) = catalog
        .into_iter()
        .find(|(setting, _)| setting.name == name)
        .unwrap();
    assert_eq!(found, inspection.setting(setting));
    (found.origin, found.text(setting))
}

fn corners(on: bool) -> Node {
    let corners = value("rounded_corners", json!(on));
    section("ui", vec![section("pane_frames", vec![corners])])
}

const CORNERS: &str = "ui/pane_frames/rounded_corners";

#[test]
fn origins_follow_the_layers_and_the_session_changes() {
    let style = |text: &str| vec![value("pane_frame_style", json!(text))];
    let mut unset = state(vec![], style("full"));
    // The host filled in the default.
    let default = (Origin::Default, "full".to_owned());
    assert_eq!(row(&unset, "pane_frame_style"), default);
    let inspection = Inspection::new(&unset, "1");
    let found = inspection.setting(&unset.catalog[0]);
    assert_eq!((found.saved, found.configured), (None, None));
    assert_eq!(found.effective, found.client);
    assert!(!found.overridden && !found.managed);
    // The session holds the same value on purpose.
    unset.overrides = vec![patch(
        "pane_frame_style",
        Some(style("full").remove(0)),
        false,
    )];
    assert_eq!(row(&unset, "pane_frame_style").0, Origin::Session);

    let saved = state(style("titles"), style("titles"));
    let expected = (Origin::Saved, "titles".to_owned());
    assert_eq!(row(&saved, "pane_frame_style"), expected);
    // `action reconfigure` leaves no record.
    let differs = state(style("titles"), style("full"));
    let expected = (Origin::Session, "full".to_owned());
    assert_eq!(row(&differs, "pane_frame_style"), expected);
}

/// A state whose catalog has these settings with their defaults.
fn with_defaults(
    settings: &[(&str, &str, &str)],
    saved: Vec<Node>,
    client: Vec<Node>,
) -> ConfigurationSnapshot {
    let mut state = state(saved, client);
    let settings = settings
        .iter()
        .map(|(name, kind, default)| ConfigurationSetting {
            default: (*default).into(),
            ..setting(name, kind, "")
        });
    state.catalog = settings.collect();
    state
}

/// The host fills defaults in, but a start option or `action reconfigure` can set other values.
#[test]
fn a_value_without_a_record_is_a_default_only_if_it_is_the_default() {
    let settings = [
        ("theme", "theme", "Not set"),
        ("notification_timeout", "number", "5"),
        ("visual_bell", "boolean", "Enabled"),
    ];
    let client = |theme: Option<&str>, timeout: u64, bell: bool| {
        let theme = theme.map(|theme| value("theme", json!(theme)));
        let others = [
            value("notification_timeout", json!(timeout)),
            value("visual_bell", json!(bell)),
        ];
        theme.into_iter().chain(others).collect()
    };
    let rows = |client| {
        let state = with_defaults(&settings, vec![], client);
        settings.map(|(name, ..)| row(&state, name).0)
    };
    assert_eq!(rows(client(None, 5, true)), [Origin::Default; 3]);
    assert_eq!(
        rows(client(Some("dracula"), 33, false)),
        [Origin::Session; 3]
    );
    let state = with_defaults(&settings, vec![], client(None, 33, true));
    let inspection = Inspection::new(&state, "1");
    let found = inspection.setting(&state.catalog[1]);
    assert_eq!((found.configured, found.saved), (found.client, None));
    assert!(!found.overridden);
}

/// These four follow the setting for all hover effects, which the host fills in for them.
#[test]
fn a_hover_effect_that_follows_the_others_is_a_default() {
    let settings = [
        ("mouse_hover_effects", "boolean", "Enabled"),
        ("mouse_hover_tips", "boolean", "Follows hover effects"),
    ];
    let origins = |effects: bool, tips: bool| {
        let client = [("mouse_hover_effects", effects), ("mouse_hover_tips", tips)];
        let client = client.map(|(name, on)| value(name, json!(on))).into();
        let state = with_defaults(&settings, vec![], client);
        settings.map(|(name, ..)| row(&state, name).0)
    };
    assert_eq!(origins(true, true), [Origin::Default; 2]);
    assert_eq!(origins(false, false), [Origin::Session, Origin::Default]);
    assert_eq!(origins(true, false), [Origin::Default, Origin::Session]);
}

/// Each of the two settings can turn frames off, and the host then fills in the other one.
#[test]
fn a_frame_setting_follows_the_other_one_only_if_that_is_configured() {
    let settings = [
        (PANE_FRAMES, "boolean", "Enabled"),
        (FRAME_STYLE, "choice", "titles"),
    ];
    let frames = || value(PANE_FRAMES, json!(false));
    let style = || value(FRAME_STYLE, json!("none"));
    let origins = |saved: Vec<Node>, records: Vec<Patch>| {
        let mut state = with_defaults(&settings, saved, vec![frames(), style()]);
        state.overrides = records;
        settings.map(|(name, ..)| row(&state, name).0)
    };
    use Origin::{Default, Saved, Session};
    assert_eq!(origins(vec![frames()], vec![]), [Saved, Default]);
    assert_eq!(origins(vec![style()], vec![]), [Default, Saved]);
    let set = |node: fn() -> Node| patch(&node().name, Some(node()), false);
    assert_eq!(origins(vec![], vec![set(frames)]), [Session, Default]);
    assert_eq!(origins(vec![], vec![set(style)]), [Default, Session]);
    // `yinz options --pane-frames false`, or the same with the style.
    assert_eq!(origins(vec![], vec![]), [Session, Session]);
    let removed = |name: &str| patch(name, None, false);
    assert_eq!(
        origins(vec![], vec![removed(FRAME_STYLE)]),
        [Session, Session]
    );
}

#[test]
fn a_value_that_the_session_removed_is_not_configured() {
    let style = |text: &str| vec![value("pane_frame_style", json!(text))];
    let mut state = state(style("titles"), style("full"));
    state.overrides = vec![patch("pane_frame_style", None, false)];
    let inspection = Inspection::new(&state, "1");
    let found = inspection.setting(&state.catalog[0]);
    assert_eq!(found.origin, Origin::Session);
    // The host shows the default, which the session did not set.
    assert_eq!(found.configured, None);
    assert_eq!(found.effective, found.client);
    assert_eq!(found.text(&state.catalog[0]), "full");
    assert!(found.overridden);
}

#[test]
fn nested_settings_have_their_own_origin() {
    let mut state = state(vec![], vec![corners(true)]);
    // The host fills in no default below the top level, so this one is configured.
    assert_eq!(
        row(&state, "ui.rounded_corners"),
        (Origin::Session, "Enabled".into())
    );
    state.saved = vec![corners(true)];
    assert_eq!(row(&state, "ui.rounded_corners").0, Origin::Saved);
    let overridden = |state: &ConfigurationSnapshot| {
        let entry = Inspection::new(state, "1").entry(&parts(CORNERS));
        assert_eq!(entry.origin == Origin::Session, entry.overridden);
        entry.overridden
    };
    assert!(!overridden(&state));
    // Records at, around, below and beside the path, in their order.
    for (records, expected) in [
        (vec![patch(CORNERS, None, false)], true),
        (vec![patch("ui", Some(corners(true)), false)], true),
        (vec![patch("ui", None, true)], false),
        (
            vec![
                patch("ui", Some(corners(true)), false),
                patch(CORNERS, None, true),
            ],
            false,
        ),
        (
            vec![
                patch(CORNERS, None, true),
                patch("ui", Some(corners(true)), false),
            ],
            true,
        ),
        (
            vec![patch("ui/pane_frames/hide_session_name", None, false)],
            false,
        ),
        (vec![patch("plugins", None, false)], false),
    ] {
        state.overrides = records;
        assert_eq!(overridden(&state), expected, "{:?}", state.overrides);
    }
    // A section counts what lies below it.
    state.overrides = vec![patch(CORNERS, None, false)];
    let inspection = Inspection::new(&state, "1");
    assert!(inspection.entry(&parts("ui")).overridden);
    assert!(!inspection.entry(&parts("web")).overridden);
}

#[test]
fn saved_edits_of_the_palette_are_told_apart() {
    let mut state = state(vec![corners(true)], vec![corners(true)]);
    for (managed, expected) in [
        (vec![], false),
        (vec!["ui/pane_frames/hide_session_name"], false),
        (vec!["web/port", CORNERS], true),
        (vec!["ui"], true),
    ] {
        state.managed = managed.into_iter().map(parts).collect();
        let entry = Inspection::new(&state, "1").entry(&parts(CORNERS));
        assert_eq!(entry.managed, expected, "{:?}", state.managed);
        assert_eq!(entry.origin, Origin::Saved);
    }
    // A saved removal leaves the default and can still be forgotten.
    state.saved.clear();
    state.clients.insert("1".into(), vec![]);
    let entry = Inspection::new(&state, "1").entry(&parts(CORNERS));
    assert_eq!((entry.origin, entry.managed), (Origin::Default, true));
}

#[test]
fn settings_that_a_session_does_not_read_show_the_files() {
    let size = |size: Value| section("terminal", vec![value("font_size", size)]);
    let mut state = state(vec![size(json!(13.3))], vec![size(json!(12))]);
    let expected = (Origin::Saved, "13.3".to_owned());
    assert_eq!(row(&state, "terminal.font_size"), expected);
    state.saved.clear();
    let index = |state: &ConfigurationSnapshot| {
        let mut names = state.catalog.iter().map(|setting| &setting.name);
        names.position(|name| name == "terminal.font_size").unwrap()
    };
    let index = index(&state);
    let expected = (Origin::Default, "Not set".to_owned());
    assert_eq!(row(&state, "terminal.font_size"), expected);
    state.catalog[index].default = "12 points".into();
    let expected = (Origin::Default, "12 points".to_owned());
    assert_eq!(row(&state, "terminal.font_size"), expected);
}

#[test]
fn values_read_as_text_for_users() {
    let text = |kind: &str, arguments: Vec<Value>| value_text(kind, &node("a", arguments, vec![]));
    for (kind, value, expected) in [
        ("boolean", json!(true), "Enabled"),
        ("boolean", json!(false), "Disabled"),
        ("depth", json!(false), "Disabled"),
        ("depth", json!(-4), "-4"),
        ("decimal", json!(13.3), "13.3"),
        ("decimal", json!(14), "14"),
        ("number", json!("85%"), "85%"),
        ("choice", json!("full"), "full"),
        // A name is not a switch.
        ("text", json!(true), "true"),
        ("text", json!(""), "\"\""),
        ("text", json!(" ,|"), "\" ,|\""),
        ("text", json!("a\tb"), "\"a\\tb\""),
        ("directory", json!("/my files"), "/my files"),
    ] {
        assert_eq!(text(kind, vec![value.clone()]), expected, "{kind} {value}");
    }
    assert_eq!(text("list", vec![]), "None");
    assert_eq!(
        text("list", vec![json!("ss01"), json!("-calt")]),
        "ss01, -calt"
    );
}

#[test]
fn entries_are_found_by_chord_and_for_the_asking_client() {
    let keys = |action: &str| keymap(vec![binding(&["Ctrl Shift a"], &[action])]);
    let mut state = layers(keys("Quit"), keys("Copy"), keys("Quit"));
    let path = ["keybinds", "normal", "bind:[\"Ctrl A\"]"].map(str::to_owned);
    let origin = |state: &ConfigurationSnapshot, client: &str| {
        let entry = Inspection::new(state, client).entry(&path);
        (entry.origin, entry.client.unwrap().children[0].name.clone())
    };
    assert_eq!(origin(&state, "1"), (Origin::Saved, "Quit".into()));
    assert_eq!(origin(&state, "2"), (Origin::Session, "Copy".into()));
    // An unknown client sees the files.
    assert_eq!(origin(&state, "3"), (Origin::Saved, "Quit".into()));
    let spelled = ["keybinds", "normal", "bind:[\"Ctrl Shift a\"]"];
    state.overrides = vec![Patch {
        path: spelled.map(str::to_owned).to_vec(),
        node: Some(binding(&["Ctrl Shift a"], &["Quit"])),
        reset: false,
    }];
    assert_eq!(origin(&state, "1").0, Origin::Session);
}

#[test]
fn one_pass_over_a_large_catalog_agrees_with_single_lookups() {
    let names: Vec<_> = (0..400)
        .map(|index| format!("block{}.s{index}", index % 20))
        .collect();
    let mut state = state(vec![], vec![]);
    state.catalog = names
        .iter()
        .map(|name| setting(name, "number", timing::SESSION))
        .collect();
    for (index, name) in names.iter().enumerate() {
        let path = parts(&name.replace('.', "/"));
        let stored = value(&path[1], json!(index));
        for layer in [&mut state.saved, state.clients.get_mut("1").unwrap()] {
            match layer.iter_mut().find(|node| node.name == path[0]) {
                Some(block) => block.children.push(stored.clone()),
                None => layer.push(section(&path[0], vec![stored.clone()])),
            }
        }
        if index % 2 == 0 {
            state.overrides.push(Patch {
                path: path.clone(),
                node: Some(stored),
                reset: false,
            });
        }
        state.managed.push(path);
    }
    let inspection = Inspection::new(&state, "1");
    let found = inspection.catalog();
    assert_eq!(found.len(), names.len());
    for (index, (setting, found)) in state.catalog.iter().zip(found).enumerate() {
        assert_eq!(found, inspection.setting(setting));
        assert_eq!(found.text(setting), index.to_string());
        assert_eq!(found.overridden, index % 2 == 0);
        assert!(found.managed);
    }
}
