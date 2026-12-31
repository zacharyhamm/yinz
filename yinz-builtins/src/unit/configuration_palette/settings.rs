use super::*;
use std::collections::BTreeSet;
use yinz_plugin_sdk::types::configuration::timing;

const BUTTONS: [(&str, Destination); 2] = [
    (SESSION, Destination::Session),
    (PERMANENT, Destination::Permanent),
];

/// A setting of any kind that no file and no session configures.
fn unset(kind: &str, default: &str, choices: &[&str]) -> ConfigurationSnapshot {
    let mut state = valued(kind, json!(null), choices);
    state.saved.clear();
    state.clients.values_mut().for_each(Vec::clear);
    let setting = &mut state.catalog[0];
    setting.label = "Mouse support".into();
    setting.help = "Lets the mouse select panes.".into();
    setting.default = default.into();
    state
}

/// `state` with this node in the files and in every session.
fn configured(mut state: ConfigurationSnapshot, node: Node) -> ConfigurationSnapshot {
    let layers = state.clients.values_mut().chain([&mut state.saved]);
    layers.for_each(|nodes| *nodes = vec![node.clone()]);
    state
}

/// The buttons beside the first one. A path field brings its own to browse.
fn actions(editor: &Editor) -> Vec<&str> {
    let actions = editor.view["actions"].as_array().unwrap().iter();
    let actions = actions.map(|action| action["id"].as_str().unwrap());
    actions.filter(|id| *id != "browse:value").collect()
}

/// One kind of setting: how its field looks without a value, and what typed text writes.
struct Case {
    kind: &'static str,
    default: &'static str,
    choices: &'static [&'static str],
    range: Option<[f64; 2]>,
    /// The field's input kind, or its options.
    field: Value,
    help: &'static str,
    typed: &'static str,
    written: Value,
    message: &'static str,
}

fn cases() -> Vec<Case> {
    let case = |kind, default, field, help, typed, written, message| Case {
        kind,
        default,
        choices: &[],
        range: None,
        field,
        help,
        typed,
        written,
        message,
    };
    let empty = "Leave empty for the default.";
    vec![
        case(
            "boolean",
            "Enabled",
            json!(["Default (Enabled)", "Disabled", "Enabled"]),
            "",
            "Disabled",
            json!(false),
            "Disabled",
        ),
        Case {
            choices: &["full", "titles"],
            ..case(
                "choice",
                "full",
                json!(["Default (full)", "titles", "full"]),
                "",
                "titles",
                json!("titles"),
                "titles",
            )
        },
        case(
            "theme",
            "Not set",
            json!(["Not set", "dark", "light"]),
            "",
            "light",
            json!("light"),
            "light",
        ),
        case(
            "number",
            "10",
            json!("text"),
            "A whole number, from 1 to 100. Leave empty for the default.",
            " 12 ",
            json!(12),
            "12",
        ),
        Case {
            range: Some([-5.0, 5.0]),
            ..case(
                "integer",
                "0",
                json!("text"),
                "A whole number, from -5 to 5. Leave empty for the default.",
                "-3",
                json!(-3),
                "-3",
            )
        },
        Case {
            range: Some([0.5, 3.0]),
            ..case(
                "decimal",
                "1.2",
                json!("text"),
                "A number, from 0.5 to 3. Leave empty for the default.",
                "1.5",
                json!(1.5),
                "1.5",
            )
        },
        Case {
            range: Some([-16.0, 16.0]),
            ..case(
                "depth",
                "Enabled",
                json!("text"),
                "Enabled, Disabled or a whole number from -16 to 16. Leave empty for the default.",
                "4",
                json!(4),
                "4",
            )
        },
        case(
            "text",
            "Not set",
            json!("text"),
            empty,
            "words",
            json!("words"),
            "words",
        ),
        case(
            "multiline",
            "Not set",
            json!("multiline"),
            empty,
            "one\ntwo",
            json!("one\ntwo"),
            "\"one\\ntwo\"",
        ),
        case(
            "file",
            "Your shell",
            json!("file"),
            empty,
            "/bin/sh",
            json!("/bin/sh"),
            "/bin/sh",
        ),
        case(
            "directory",
            "Your home",
            json!("directory"),
            empty,
            "/tmp",
            json!("/tmp"),
            "/tmp",
        ),
        case(
            "list",
            "None",
            json!("multiline"),
            "One entry on each line. Leave empty for the default.",
            "a\n\nb",
            json!(["a", "b"]),
            "a, b",
        ),
        case(
            "mapping",
            "None",
            json!("multiline"),
            "One entry on each line. Leave empty for the default.",
            "zeus=\n\nmimir=~/a, b=1.jpg",
            json!({"mimir": "~/a, b=1.jpg", "zeus": ""}),
            r#"mimir="~/a, b=1.jpg", zeus="""#,
        ),
    ]
}

fn case_state(case: &Case) -> ConfigurationSnapshot {
    let mut state = unset(case.kind, case.default, case.choices);
    let setting = &mut state.catalog[0];
    setting.range = case.range;
    if case.kind == "number" {
        (setting.minimum, setting.maximum) = (Some(1), Some(100));
    }
    if case.kind == "theme" {
        let themes = section("themes", vec![leaf("dark"), leaf("light")]);
        let layers = state.clients.values_mut().chain([&mut state.saved]);
        layers.for_each(|nodes| nodes.push(themes.clone()));
    }
    state
}

fn case_node(case: &Case) -> Node {
    match &case.written {
        Value::Object(entries) => section(
            "mouse_mode",
            entries
                .iter()
                .map(|(key, value)| node(key, vec![value.clone()], vec![]))
                .collect(),
        ),
        Value::Array(entries) => node("mouse_mode", entries.clone(), vec![]),
        value => mouse(value.clone()),
    }
}

#[test]
fn every_kind_shows_its_default_and_writes_only_what_the_user_sets() {
    for case in cases() {
        let kind = case.kind;
        let state = case_state(&case);
        let mut editor = Editor::open(state.clone(), "mouse_mode");
        assert_eq!(editor.view["title"], "Mouse support", "{kind}");
        assert_eq!(editor.view["fields"].as_array().unwrap().len(), 1);
        let field = editor.field("value").clone();
        assert_eq!(field["label"], "Value");
        let initial = field["initialValue"].clone();
        if case.field.is_array() {
            assert_eq!(field["options"], case.field, "{kind}");
            assert_eq!(initial, case.field[0], "{kind}");
            // The field already names the default.
            assert_eq!(editor.description().matches("Default").count(), 0);
        } else {
            assert_eq!(initial, "", "{kind}");
            let input = &field["options"];
            let shown = input["kind"].as_str().unwrap_or("directory");
            assert_eq!(case.field, shown, "{kind}: {field}");
            assert_eq!(input["help"], case.help, "{kind}");
            let default = format!("Default: {}", case.default);
            assert!(editor.description().contains(&default), "{kind}");
        }
        assert_eq!(actions(&editor), ["save"], "{kind}");

        // Leaving the field alone writes nothing, wherever it goes.
        for (button, _) in BUTTONS {
            editor.write(button, json!({"value": initial}));
            editor.unchanged();
            assert!(editor.previews.is_empty());
            editor.choose("mouse_mode");
        }
        for (button, destination) in BUTTONS {
            let mut editor = Editor::open(state.clone(), "mouse_mode");
            editor.write(button, json!({"value": case.typed}));
            let place = if button == SESSION {
                "this session"
            } else {
                "saved"
            };
            assert_eq!(
                editor.returned(),
                format::notice(&format!("Mouse support: {} ({place})", case.message)),
                "{kind}"
            );
            let edit = editor.written().clone();
            assert_eq!(edit.destination, destination);
            assert_eq!(edit.revision, "opening-revision");
            assert!(edit.reset.is_empty() && !edit.preview);
            let expected = set(&["mouse_mode"], Some(case_node(&case)));
            assert_eq!(edit.patches, [expected], "{kind}");

            // The page now starts with the value. Choosing the default removes it.
            editor.writes.clear();
            editor.previews.clear();
            let mut editor = Editor::open(editor.state, "mouse_mode");
            let shown = editor.field("value")["initialValue"].clone();
            assert_ne!(shown, initial, "{kind}");
            if kind == "mapping" {
                assert_eq!(shown, "mimir=~/a, b=1.jpg\nzeus=");
            }
            assert!(editor.description().contains(if button == SESSION {
                "This session: "
            } else {
                "Saved: "
            }));
            editor.write(button, json!({"value": shown}));
            editor.unchanged();
            editor.choose("mouse_mode");
            editor.write(button, json!({"value": initial}));
            let default = match case.default {
                "Not set" => "Not set".into(),
                default => format!("{default}, the default"),
            };
            assert_eq!(
                editor.returned(),
                format::notice(&format!("Mouse support: {default} ({place})")),
            );
            assert_eq!(editor.written().patches, [set(&["mouse_mode"], None)]);
        }
    }
}

/// The host fills many defaults in for the clients. Those are no configured values.
#[test]
fn a_default_that_the_host_fills_in_is_not_a_configured_value() {
    let mut state = unset("boolean", "Enabled", &[]);
    for nodes in state.clients.values_mut() {
        nodes.push(mouse(json!(true)));
    }
    for (button, _) in BUTTONS {
        let mut editor = Editor::open(state.clone(), "mouse_mode");
        let field = editor.field("value");
        assert_eq!(field["initialValue"], "Default (Enabled)");
        editor.write(button, json!({"value": "Default (Enabled)"}));
        editor.unchanged();
    }
    // To set the same value is a choice of its own, which later defaults do not change.
    let mut editor = Editor::open(state, "mouse_mode");
    editor.write(PERMANENT, json!({"value": "Enabled"}));
    let expected = set(&["mouse_mode"], Some(mouse(json!(true))));
    assert_eq!(editor.written().patches, [expected]);
}

/// `yinz options --mouse-mode false` and `yinz action reconfigure` leave no record.
#[test]
fn a_value_that_only_the_session_has_is_not_the_default() {
    let mut state = unset("boolean", "Enabled", &[]);
    for nodes in state.clients.values_mut() {
        nodes.push(mouse(json!(false)));
    }
    let mut editor = Editor::start(state.clone());
    editor.search("mouse_mode");
    assert_eq!(editor.table()[0][1..3], ["Disabled", "Session"]);
    let open = || Editor::open(state.clone(), "mouse_mode");
    let editor = open();
    assert_eq!(
        editor.description(),
        "Lets the mouse select panes.\nDefault: Enabled · This session: Disabled"
    );
    assert_eq!(editor.field("value")["initialValue"], "Disabled");
    // There is no session change of these pages to undo.
    assert_eq!(actions(&editor), ["save"]);

    let mut editor = open();
    editor.write(SESSION, json!({"value": "Disabled"}));
    editor.unchanged();
    let mut editor = open();
    editor.write(PERMANENT, json!({"value": "Disabled"}));
    let expected = set(&["mouse_mode"], Some(mouse(json!(false))));
    assert_eq!(editor.written().patches, [expected]);
    let mut editor = open();
    editor.write(SESSION, json!({"value": "Default (Enabled)"}));
    assert_eq!(
        editor.notice(),
        "Mouse support: Enabled, the default (this session)"
    );
    assert_eq!(editor.written().patches, [set(&["mouse_mode"], None)]);
}

#[test]
fn only_a_permanent_write_asks_the_host_for_its_result_first() {
    for (button, _) in BUTTONS {
        let mut editor = Editor::open(settings(true, true, true), "mouse_mode");
        assert!(editor.writes.is_empty() && editor.previews.is_empty());
        editor.write(button, json!({"value": "Disabled"}));
        let patches = editor.written().patches.clone();
        assert_eq!(editor.previews.len(), usize::from(button == PERMANENT));
        for preview in &editor.previews {
            assert_eq!(preview.patches, patches);
        }
    }
}

#[test]
fn invalid_values_keep_the_form() {
    for case in cases() {
        let invalid: &[&str] = match case.kind {
            "number" => &["0", "101", "1.5", "+3", "9007199254740992", "雪"],
            "integer" => &["6", "1.5", "x"],
            "decimal" => &["0.4", "3.1", "x"],
            "depth" => &["17", "on"],
            "mapping" => &[
                "mimir",
                "=/a.png",
                "mimir=/a.png\n mimir =/b.png",
                "mimir=\"open",
            ],
            "boolean" | "choice" | "theme" => &["other"],
            _ => &[],
        };
        let mut editor = Editor::open(case_state(&case), "mouse_mode");
        let form = editor.view.clone();
        for text in invalid {
            for (button, _) in BUTTONS {
                let error = editor.try_write(button, json!({"value": text}));
                assert!(!error.unwrap_err().is_empty());
                assert_eq!(editor.view, form, "{text}");
            }
        }
        assert!(editor.writes.is_empty() && editor.previews.is_empty());
    }
}

#[test]
fn mapping_summaries_distinguish_a_path_from_two_hosts() {
    for (typed, summary) in [
        ("mimir=/a.png\nzeus=/b.jpg", "mimir=/a.png, zeus=/b.jpg"),
        (
            "mimir=/a.png, zeus=/b.jpg",
            r#"mimir="/a.png, zeus=/b.jpg""#,
        ),
    ] {
        let mut editor = Editor::open(unset("mapping", "None", &[]), "mouse_mode");
        editor.write(PERMANENT, json!({"value": typed}));
        assert_eq!(
            editor.returned(),
            format::notice(&format!("Mouse support: {summary} (saved)"))
        );
        let reopened = Editor::open(editor.state, "mouse_mode");
        assert!(reopened
            .description()
            .contains(&format!("Saved: {summary}")));
        assert_eq!(reopened.field("value")["initialValue"], typed);
    }
}

#[test]
fn editing_a_mapping_keeps_a_multiline_path_in_one_entry() {
    let state = unset("mapping", "None", &[]);
    let mimir = node("mimir", vec![json!("~/one\nzeus=two.png")], vec![]);
    let previous = section("mouse_mode", vec![mimir.clone()]);
    let mut editor = Editor::open(configured(state, previous), "mouse_mode");
    let shown = editor.field("value")["initialValue"].as_str().unwrap();
    assert_eq!(shown, r#"mimir="~/one\nzeus=two.png""#);
    let changed = format!("{shown}\nzeus = ~/a, b=1.jpg");
    editor.write(PERMANENT, json!({"value": changed}));
    let zeus = node("zeus", vec![json!("~/a, b=1.jpg")], vec![]);
    let updated = section("mouse_mode", vec![mimir, zeus]);
    assert_eq!(
        editor.written().patches,
        [set(&["mouse_mode"], Some(updated))]
    );
}

#[test]
fn startup_settings_can_only_be_saved() {
    for timing in [
        timing::NEXT_SESSION,
        timing::NEXT_CLIENT,
        timing::NEW_WINDOWS,
    ] {
        let mut state = settings(true, true, true);
        state.catalog[0].timing = timing.into();
        state.overrides = vec![set(&["mouse_mode"], Some(mouse(json!(true))))];
        let mut editor = Editor::open(state, "mouse_mode");
        assert_eq!(editor.view["submitLabel"], PERMANENT);
        assert_eq!(actions(&editor), [""; 0]);
        let applies = super::super::text::applies(timing).unwrap();
        assert!(editor.description().ends_with(&format!("\n{applies}.")));
        editor.submit(json!({"value": "Disabled"}));
        assert_eq!(editor.written().destination, Destination::Permanent);
        assert_eq!(
            editor.returned(),
            format!("mouse mode: Disabled (saved). {applies}.")
        );
    }
    let mut state = snapshot(section("env", vec![node("A", vec![json!("1")], vec![])]));
    state
        .section_timing
        .insert("env".into(), timing::NEXT_SESSION.into());
    let mut editor = Editor::open(state, "env");
    editor.choose("add");
    assert_eq!(editor.view["submitLabel"], PERMANENT);
    assert_eq!(actions(&editor), [""; 0]);
}

#[test]
fn a_session_value_can_be_saved_as_it_is() {
    let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
    assert_eq!(
        editor.description(),
        "Mouse\nSaved: Enabled · This session: Disabled"
    );
    editor.write(SESSION, json!({"value": "Disabled"}));
    editor.unchanged();
    let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
    editor.write(PERMANENT, json!({"value": "Disabled"}));
    let expected = set(&["mouse_mode"], Some(mouse(json!(false))));
    assert_eq!(editor.written().patches, [expected]);
    // The saved value stays, and the session gets it back.
    let mut editor = Editor::open(settings(false, false, true), "mouse_mode");
    editor.write(PERMANENT, json!({"value": "Enabled"}));
    let expected = set(&["mouse_mode"], Some(mouse(json!(true))));
    assert_eq!(editor.written().patches, [expected]);
}

#[test]
fn buttons_appear_only_when_they_do_something() {
    let plain = settings(true, true, true);
    let mut session = settings(false, false, true);
    session.overrides = vec![set(&["mouse_mode"], Some(mouse(json!(false))))];
    let mut managed = settings(true, true, true);
    managed.managed = vec![vec!["mouse_mode".into()]];
    let mut both = session.clone();
    both.managed = managed.managed.clone();
    for (state, expected) in [
        (plain, &["save"][..]),
        (session, &["save", "undo"]),
        (managed, &["save", "forget"]),
        (both, &["save", "undo", "forget"]),
    ] {
        let editor = Editor::open(state, "mouse_mode");
        assert_eq!(actions(&editor), expected);
    }
}

#[test]
fn undo_and_forget_reset_their_layer() {
    let mut state = settings(false, false, true);
    state.catalog[0].default = "Enabled".into();
    state.overrides = vec![set(&["mouse_mode"], Some(mouse(json!(false))))];
    state.managed = vec![vec!["mouse_mode".into()]];
    let mut forgotten = settings(false, false, true);
    forgotten.saved.clear();
    for (button, preview, destination, message) in [
        (
            "undo",
            settings(true, true, true),
            Destination::Session,
            "session change undone",
        ),
        (
            "forget",
            forgotten,
            Destination::Permanent,
            "saved change forgotten",
        ),
    ] {
        let mut editor = Editor::open(state.clone(), "mouse_mode");
        let form = editor.view.clone();
        editor.refusals = ["The disk is gone".into()].into();
        let handle = editor.handle(button);
        let error = editor.execute(&handle, Some(json!({}))).unwrap_err();
        assert_eq!(error, "The disk is gone");
        assert_eq!(editor.view, form);
        // The button says what goes, so there is no question.
        editor.preview = Some(preview);
        editor.act(button, json!({"value": "typed text does not matter"}));
        assert!(editor.returned().ends_with(&format!("({message})")));
        let edit = editor.written();
        assert_eq!(edit.reset, [["mouse_mode"]]);
        assert!(edit.patches.is_empty());
        assert_eq!(edit.destination, destination);
        assert_eq!(editor.previews.len(), 1);
        assert_eq!(editor.previews[0].reset, edit.reset);
    }
}

#[test]
fn nested_settings_write_at_their_path() {
    let path = ["terminal", "font", "size"];
    let block = |size: Option<i64>| {
        let size = size.map(|size| node("size", vec![json!(size)], vec![]));
        let other = node("bold", vec![json!("Mono")], vec![]);
        let children = size.into_iter().chain([other]).collect();
        section("terminal", vec![section("font", children)])
    };
    let mut state = configured(unset("number", "12", &[]), block(None));
    let setting = &mut state.catalog[0];
    setting.name = "terminal.font.size".into();
    setting.path = path.map(String::from).into();
    setting.timing = timing::OPEN_WINDOWS.into();
    let mut editor = Editor::open(state, "terminal.font.size");
    assert_eq!(editor.field("value")["initialValue"], "");
    editor.submit(json!({"value": "14"}));
    let expected = set(&path, Some(node("size", vec![json!(14)], vec![])));
    assert_eq!(editor.written().patches, [expected]);
    assert_eq!(editor.returned(), "Mouse support: 14 (saved)");
    editor.writes.clear();
    let mut editor = Editor::open(editor.state, "terminal.font.size");
    assert_eq!(editor.field("value")["initialValue"], "14");
    editor.submit(json!({"value": " "}));
    assert_eq!(editor.written().patches, [set(&path, None)]);
    assert_eq!(editor.state.saved, [block(None)]);
}

#[test]
fn a_text_setting_keeps_no_text_apart_from_its_default() {
    let mut state = unset("text", "[]{}<>()", &[]);
    state.catalog[0].name = "word_separators".into();
    let node = |text: &str| node("word_separators", vec![json!(text)], vec![]);
    let mut editor = Editor::open(state.clone(), "word_separators");
    let help = |editor: &Editor| editor.field("value")["options"]["help"].clone();
    assert_eq!(help(&editor), "Leave empty to keep the default.");
    assert_eq!(actions(&editor), ["save", "empty"]);
    editor.act("empty", json!({"value": ""}));
    editor.apply(SESSION);
    assert_eq!(
        editor.written().patches,
        [set(&["word_separators"], Some(node("")))]
    );

    let state = configured(state, node("-"));
    let mut editor = Editor::open(state.clone(), "word_separators");
    assert_eq!(actions(&editor), ["save", "default"]);
    assert_eq!(help(&editor), "Leave empty for no characters.");
    editor.submit(json!({"value": ""}));
    assert_eq!(
        editor.written().patches,
        [set(&["word_separators"], Some(node("")))]
    );
    // It has a name, as `""` would look like a mistake.
    assert_eq!(
        editor.notice(),
        "Mouse support: No characters (this session)"
    );
    editor.search("word_separators");
    assert_eq!(editor.table()[0][1], "No characters");
    let mut editor = Editor::open(state, "word_separators");
    editor.act("default", json!({"value": "-"}));
    assert_eq!(editor.view["fields"], json!([]));
    editor.apply(PERMANENT);
    assert_eq!(editor.written().patches, [set(&["word_separators"], None)]);

    // A title without a font of its own has that of the buttons, so the window's font needs this.
    let mut state = unset("text", "Follows the button font", &[]);
    state.catalog[0].name = "terminal.title_font".into();
    state.catalog[0].path = ["terminal", "title_font"].map(String::from).into();
    let terminal = section("terminal", vec![leaf("other")]);
    let clients = state.clients.values_mut();
    clients.for_each(|nodes| nodes.push(terminal.clone()));
    let mut editor = Editor::open(state, "terminal.title_font");
    editor.act("empty", json!({"value": ""}));
    assert!(editor.title().ends_with(": use the window's font"));
    editor.apply(SESSION);
    let font = super::node("title_font", vec![json!("")], vec![]);
    let path = ["terminal", "title_font"];
    assert_eq!(editor.written().patches, [set(&path, Some(font))]);
    assert!(editor.notice().contains(": The window's font ("));

    // Another text setting gets the button only while it holds no text.
    let state = configured(unset("text", "Not set", &[]), mouse(json!("")));
    let mut editor = Editor::open(state, "mouse_mode");
    assert_eq!(actions(&editor), ["save", "default"]);
    editor.submit(json!({"value": ""}));
    editor.unchanged();
    editor.choose("mouse_mode");
    editor.act("default", json!({}));
    editor.apply(SESSION);
    assert_eq!(editor.written().patches, [set(&["mouse_mode"], None)]);
}

#[test]
fn values_outside_the_catalog_stay_until_the_user_picks_another() {
    let mut editor = Editor::open(valued("choice", json!("old"), &["a", "b"]), "mouse_mode");
    let field = editor.field("value");
    assert_eq!(field["options"], json!(["Default", "old", "a", "b"]));
    assert_eq!(field["initialValue"], "old");
    editor.submit(json!({"value": "old"}));
    editor.unchanged();

    // A file can hold a percentage.
    let editor = Editor::open(valued("number", json!("85%"), &[]), "mouse_mode");
    assert_eq!(editor.field("value")["initialValue"], "85");

    let text = "  two\n\tlines ";
    let editor = Editor::open(valued("text", json!(text), &[]), "mouse_mode");
    let field = editor.field("value");
    assert_eq!(field["initialValue"], text);
    assert_eq!(field["options"]["kind"], "multiline");

    // No field can show an escape, so this neither shows a changed text nor writes one.
    let mut editor = Editor::open(valued("text", json!("a\u{1b}b"), &[]), "mouse_mode");
    assert_eq!(editor.field("value")["initialValue"], "");
    assert!(editor.description().contains("cannot show"));
    editor.submit(json!({"value": ""}));
    editor.unchanged();
}

#[test]
fn a_theme_can_be_typed_if_no_names_are_known() {
    let mut editor = Editor::open(unset("theme", "Not set", &[]), "mouse_mode");
    assert!(editor.description().contains("“Change theme…”"));
    assert_eq!(editor.field("value")["options"]["kind"], "text");
    editor.submit(json!({"value": "dark"}));
    let expected = set(&["mouse_mode"], Some(mouse(json!("dark"))));
    assert_eq!(editor.written().patches, [expected]);
}

#[test]
fn removing_a_value_asks_first_if_another_client_holds_another_one() {
    let mut editor = Editor::open(settings(true, false, true), "mouse_mode");
    let form = editor.view.clone();
    editor.submit(json!({"value": "Default"}));
    assert_eq!(
        editor.view["title"],
        escape_literal("This change also replaces these values. Continue?")
    );
    assert_eq!(editor.description(), "Client 2: Disabled");
    assert!(editor.writes.is_empty());
    // Going back to the form leaves no pending removal.
    editor.back(&form);
    editor.submit(json!({"value": "Disabled"}));
    assert_eq!(
        editor.written().patches,
        [set(&["mouse_mode"], Some(mouse(json!(false))))]
    );
    let mut editor = Editor::open(settings(true, false, true), "mouse_mode");
    editor.submit(json!({"value": "Default"}));
    editor.approve();
    assert_eq!(editor.written().patches, [set(&["mouse_mode"], None)]);
}

fn fresh(mut state: ConfigurationSnapshot, revision: &str) -> ConfigurationSnapshot {
    state.revision = revision.into();
    state
}

#[test]
fn a_change_elsewhere_does_not_interrupt_a_write() {
    for (button, _) in BUTTONS {
        let mut editor = Editor::open(settings(true, true, true), "mouse_mode");
        let mut state = fresh(settings(true, true, true), "fresh");
        state.saved.push(leaf("other"));
        editor.state = state;
        editor.write(button, json!({"value": "Disabled"}));
        assert_eq!(editor.written().revision, "fresh");
        assert!(editor.state.saved.contains(&leaf("other")));
    }
}

#[test]
fn a_newer_value_of_the_same_setting_is_named_once() {
    let style = |value: &str, saved: &str| {
        let mut state = valued("choice", json!(value), &["full", "titles", "none"]);
        state.saved = vec![mouse(json!(saved))];
        state
    };
    for (button, _) in BUTTONS {
        let mut editor = Editor::open(style("full", "full"), "mouse_mode");
        editor.state = fresh(style("titles", "titles"), "fresh");
        editor.write(button, json!({"value": "none"}));
        assert_eq!(
            editor.view["title"],
            escape_literal("mouse mode changed to titles meanwhile. Change it to none?")
        );
        assert_eq!(editor.description(), "Client 2: titles");
        assert!(editor.writes.is_empty());
        // Another writer comes in between, but not for this setting. Do not ask again.
        editor.state.revision = "newest".into();
        editor.approve();
        assert_eq!(editor.written().revision, "newest");
        for nodes in editor.state.clients.values() {
            assert_eq!(nodes[..], [mouse(json!("none"))]);
        }
        let saved = if button == PERMANENT {
            "none"
        } else {
            "titles"
        };
        assert_eq!(editor.state.saved, [mouse(json!(saved))]);
    }

    // The value changes once more while the question is open.
    let mut editor = Editor::open(style("full", "full"), "mouse_mode");
    editor.state = fresh(style("titles", "full"), "fresh");
    editor.submit(json!({"value": "none"}));
    editor.state = fresh(style("other", "full"), "newest");
    editor.approve();
    assert_eq!(
        editor.view["title"],
        escape_literal("mouse mode changed to other meanwhile. Change it to none?")
    );
    editor.approve();
    editor.written();

    // Someone else already set the same value.
    let mut editor = Editor::open(style("full", "full"), "mouse_mode");
    editor.state = fresh(style("none", "full"), "fresh");
    editor.submit(json!({"value": "none"}));
    editor.returned();
}

#[test]
fn a_page_that_is_out_of_date_does_not_say_that_nothing_changed() {
    let style = |value: &str| valued("choice", json!(value), &["full", "titles"]);
    for (button, _) in BUTTONS {
        let mut editor = Editor::open(style("full"), "mouse_mode");
        editor.state = fresh(style("titles"), "fresh");
        editor.write(button, json!({"value": "full"}));
        assert_eq!(
            editor.view["title"],
            escape_literal("mouse mode changed to titles meanwhile. Change it to full?")
        );
        editor.approve();
        editor.written();
        assert_eq!(editor.state.clients["1"], [mouse(json!("full"))]);

        // The page showed the default.
        let mut opened = style("full");
        opened.saved.clear();
        opened.clients.values_mut().for_each(Vec::clear);
        let mut editor = Editor::open(opened, "mouse_mode");
        editor.state = fresh(style("titles"), "fresh");
        editor.write(button, json!({"value": "Default"}));
        assert_eq!(
            editor.view["title"],
            escape_literal("mouse mode changed to titles meanwhile. Change it to Default?")
        );
        editor.approve();
        assert_eq!(editor.written().patches, [set(&["mouse_mode"], None)]);
    }
}

#[test]
fn long_values_in_a_question_have_their_own_lines() {
    let long = "x".repeat(300);
    let mut editor = Editor::open(valued("text", json!("old"), &[]), "mouse_mode");
    editor.state = fresh(valued("text", json!("new"), &[]), "fresh");
    editor.submit(json!({"value": long}));
    assert_eq!(
        editor.view["title"],
        escape_literal("mouse mode changed meanwhile. Replace the new value?")
    );
    let text = editor.description();
    assert!(
        text.starts_with(&format!("Now: new\nYours: {long}")),
        "{text}"
    );
}

#[test]
fn a_configuration_that_keeps_changing_gives_up() {
    let mut editor = Editor::open(settings(true, true, true), "mouse_mode");
    let form = editor.view.clone();
    editor.moving = true;
    let error = editor.try_submit(json!({"value": "Disabled"})).unwrap_err();
    assert!(error.contains("keeps changing"), "{error}");
    assert_eq!(editor.view, form);
    assert!(editor.writes.is_empty());
}

#[test]
fn another_file_that_decides_the_value_keeps_the_form() {
    let mut editor = Editor::open(settings(true, true, true), "mouse_mode");
    let form = editor.view.clone();
    editor.preview = Some(settings(true, true, true));
    let error = editor.try_write(PERMANENT, json!({"value": "Disabled"}));
    let error = error.unwrap_err();
    assert!(error.contains("Nothing was saved"), "{error}");
    assert_eq!(editor.view, form);
    assert!(editor.writes.is_empty());
}

#[test]
fn no_page_says_anything_twice() {
    let mut states: Vec<_> = cases().iter().map(case_state).collect();
    for case in cases() {
        states.push(configured(case_state(&case), case_node(&case)));
        let mut session = case_state(&case);
        for nodes in session.clients.values_mut() {
            nodes.push(case_node(&case));
        }
        session.overrides = vec![set(&["mouse_mode"], Some(case_node(&case)))];
        session.managed = vec![vec!["mouse_mode".into()]];
        session.catalog[0].timing = timing::NEW_PANES.into();
        states.push(session);
    }
    for state in states {
        let editor = Editor::open(state, "mouse_mode");
        let view = &editor.view;
        let mut texts = vec![
            view["title"].as_str().unwrap().to_owned(),
            view["submitLabel"].as_str().unwrap().into(),
            editor.description(),
        ];
        for action in view["actions"].as_array().unwrap() {
            texts.push(action["label"].as_str().unwrap().into());
            assert_eq!(action["description"], "");
        }
        let field = &editor.field("value");
        texts.push(field["label"].as_str().unwrap().into());
        texts.extend(field["options"]["help"].as_str().map(str::to_owned));
        let mut seen = BTreeSet::new();
        let parts = texts.iter().flat_map(|text| text.split(['.', '\n', '·']));
        for part in parts.map(str::trim).filter(|part| !part.is_empty()) {
            assert!(seen.insert(part), "{part:?} twice in {view}");
        }
    }
}

/// Only the host knows the value below a saved one, so it refuses the reset, in the words of a file.
#[test]
fn a_reset_that_opens_the_web_app_too_far_says_what_to_change_first() {
    let labelled = |name: &str, kind: &str, label: &str| ConfigurationSetting {
        label: label.into(),
        kind: kind.into(),
        timing: timing::NEXT_SESSION.into(),
        path: name.split('.').map(str::to_owned).collect(),
        ..setting(name)
    };
    let entries = vec![
        node("allow_non_loopback", vec![json!(true)], vec![]),
        node("address", vec![json!("192.168.1.5")], vec![]),
    ];
    let mut state = snapshot(node("web", vec![], entries));
    state.catalog = vec![
        labelled("web.address", "text", "Listen address"),
        labelled("web.allow_non_loopback", "boolean", "Network access"),
    ];
    state.managed = state.catalog.iter().map(|it| it.full_path()).collect();
    for (name, refusal, message) in [
        (
            "web.allow_non_loopback",
            "turn on network access (`allow_non_loopback true`) first",
            "Change Listen address first: other computers can reach 192.168.1.5",
        ),
        ("web.allow_non_loopback", "", ""),
        ("web.address", "The disk is gone", "The disk is gone"),
    ] {
        let mut editor = Editor::open(state.clone(), name);
        if refusal.is_empty() {
            // The user's own file can turn it on too.
            editor.act("forget", json!({}));
            editor.written();
            continue;
        }
        editor.refusals = [refusal.into()].into();
        let handle = editor.handle("forget");
        let error = editor.execute(&handle, Some(json!({}))).unwrap_err();
        assert_eq!(error, message);
    }
}
