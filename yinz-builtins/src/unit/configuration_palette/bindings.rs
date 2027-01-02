//! The pages for key bindings.

use super::super::{
    actions::{bare, ActionFields, CHOOSE},
    text::{ACTIONS, MODES, RETIRED},
};
use super::*;
use yinz_plugin_sdk::palette::Values;

fn action(name: &str, arguments: Vec<Value>) -> Node {
    node(name, arguments, vec![])
}

fn bound(chord: &str, actions: Vec<Node>) -> Node {
    node("bind", vec![json!(chord)], actions)
}

fn modes(modes: Vec<(&str, Vec<Node>)>) -> ConfigurationSnapshot {
    let modes = modes.into_iter();
    let modes = modes.map(|(name, bindings)| section(name, bindings));
    let mut state = refreshed(section("keybinds", modes.collect()));
    let names = ACTIONS.iter().map(|action| leaf(action.name));
    state.actions = names.collect();
    state
}

fn normal(bindings: Vec<Node>) -> ConfigurationSnapshot {
    modes(vec![("normal", bindings)])
}

/// Open the form of a new binding.
fn adding(state: ConfigurationSnapshot, mode: &str, action: &str) -> Editor {
    let mut editor = Editor::open(state, "keybinds");
    editor.choose_all(&[mode, "add", &format!("action:{action}")]);
    editor
}

/// Open the form of a key.
fn editing(state: ConfigurationSnapshot, mode: &str, chord: &str) -> Editor {
    let mut editor = Editor::open(state, "keybinds");
    editor.choose_all(&[mode, &format!("bind:[{}]", json!(chord))]);
    editor
}

fn path(mode: &str, chord: &str) -> Vec<String> {
    let chord = format!("bind:[{}]", json!(chord));
    ["keybinds", mode, &chord].map(str::to_owned).into()
}

#[test]
fn every_mode_has_a_row_and_its_keys_one_each() {
    let state = modes(vec![
        ("normal", vec![binding(&["Ctrl q", "Alt q"], &["Quit"])]),
        ("pane", vec![binding(&["n"], &["NewPane", "SwitchToMode"])]),
    ]);
    let mut editor = Editor::open(state, "keybinds");
    let table = editor.table();
    assert_eq!(table.len(), MODES.len());
    assert_eq!(
        table[0],
        [
            "Normal",
            "The usual mode. All other keys go to the program.",
            "2"
        ]
    );
    assert_eq!(table[1][2], "0");
    // A search finds keys and actions too.
    assert_eq!(editor.search("alt q"), ["normal:bind:[\"Alt q\"]"]);
    assert_eq!(editor.table(), [["Normal: Alt q", "Quit", ""]]);
    editor.choose("normal:bind:[\"Alt q\"]");
    assert_eq!(editor.title(), "Key bindings / Normal / Alt q");
    editor.back(&editor.below[2].view.clone());
    editor.search("");
    editor.choose("normal");
    assert_eq!(editor.title(), "Key bindings / Normal");
    assert_eq!(editor.look()[0], "add");
    let help = "Leave the session, and end it if you are the last one in it.";
    assert_eq!(
        editor.table(),
        [["Ctrl q", "Quit", help], ["Alt q", "Quit", help]]
    );
}

#[test]
fn a_new_binding_takes_an_action_and_a_key() {
    let state = normal(vec![binding(&["Ctrl p"], &["ToggleCommandPalette"])]);
    let mut editor = Editor::open(state, "keybinds");
    editor.choose("normal");
    let list = editor.view.clone();
    editor.choose("add");
    assert_eq!(editor.title(), "Key bindings / Normal / choose an action");
    for name in RETIRED.iter().chain(&["OverrideLayout", "RunMacro"]) {
        assert!(!editor.offers(&format!("action:{name}")), "{name}");
    }
    // Other programs call this a split.
    assert_eq!(editor.search("split"), ["action:NewPane"]);
    editor.search("move focus");
    editor.choose("action:MoveFocus");
    assert_eq!(editor.title(), "Key bindings / Normal / Move focus");
    assert_eq!(editor.description(), "Focus the next pane in a direction.");
    assert_eq!(editor.field("key")["options"]["kind"], "key");
    assert_eq!(editor.field("key")["initialValue"], "");
    assert_eq!(editor.field("mode")["initialValue"], "Normal");
    assert_eq!(
        editor.field("value:0")["options"],
        json!([CHOOSE, "Left", "Right", "Up", "Down"])
    );
    let typed = |key: &str, side: &str| json!({"key": key, "mode": "Normal", "value:0": side});
    for (key, side, message) in [
        ("", "Left", "Key is required. Press F2, then the key."),
        ("Ctrl", "Left", "Key: \"Ctrl\" is not a key"),
        ("hello", "Left", "Key: \"hello\" is not a key"),
        ("Alt x", CHOOSE, "Direction is required"),
    ] {
        let error = editor.try_submit(typed(key, side)).unwrap_err();
        assert!(error.starts_with(message), "{error}");
    }
    editor.submit(typed("alt x", "Left"));
    assert_eq!(
        editor.notice(),
        "Alt x in Normal mode: Move focus: left (this session)"
    );
    // The list of keys shows the new one.
    assert_eq!(editor.view, list);
    assert_eq!(editor.table()[1][..2], ["Alt x", "Move focus: left"]);
    let edit = editor.written();
    assert_eq!(edit.destination, Destination::Session);
    assert_eq!(edit.patches.len(), 1);
    assert_eq!(edit.patches[0].path, path("normal", "Alt x"));
    let expected = bound("Alt x", vec![action("MoveFocus", vec![json!("left")])]);
    assert_eq!(edit.patches[0].node, Some(expected));

    // The other button also changes the file.
    let mut editor = adding(normal(vec![]), "normal", "Quit");
    editor.write(PERMANENT, json!({"key": "Ctrl y", "mode": "Normal"}));
    assert_eq!(editor.notice(), "Ctrl y in Normal mode: Quit (saved)");
    let expected = section(
        "keybinds",
        vec![section("normal", vec![binding(&["Ctrl y"], &["Quit"])])],
    );
    assert_eq!(editor.state.saved, std::slice::from_ref(&expected));
    assert_eq!(editor.state.clients["1"], [expected]);
}

#[test]
fn a_taken_key_names_its_action_and_moves_alone() {
    let state = normal(vec![binding(&["Ctrl a", "Ctrl b"], &["Copy"])]);
    let mut editor = adding(state.clone(), "normal", "Quit");
    let form = editor.view.clone();
    editor.submit(json!({"key": "Ctrl b", "mode": "Normal"}));
    assert_eq!(
        editor.question(),
        "Ctrl b already runs Copy in Normal mode. Replace it?"
    );
    editor.back(&form);
    assert!(editor.writes.is_empty());
    editor.submit(json!({"key": "Ctrl b", "mode": "Normal"}));
    editor.approve();
    editor.written();
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [
            binding(&["Ctrl a"], &["Copy"]),
            binding(&["Ctrl b"], &["Quit"])
        ]
    );
    // The same action on the same key is no change.
    let mut editor = adding(state, "normal", "Copy");
    editor.submit(json!({"key": "Ctrl b", "mode": "Normal"}));
    editor.unchanged();
}

#[test]
fn a_binding_goes_to_every_mode_but_locked() {
    let state = modes(vec![
        ("normal", vec![binding(&["Alt x"], &["Copy"])]),
        ("locked", vec![binding(&["Alt x"], &["Detach"])]),
        ("pane", vec![]),
    ]);
    let mut editor = adding(state.clone(), "normal", "Quit");
    editor.submit(json!({"key": "Alt x", "mode": "Every mode except Locked"}));
    assert_eq!(
        editor.question(),
        "Alt x already does something in 1 mode. Replace it there?"
    );
    assert_eq!(editor.description(), "Normal: Copy");
    editor.approve();
    assert_eq!(
        editor.notice(),
        "Alt x in every mode except Locked: Quit (this session)"
    );
    assert_eq!(editor.writes.len(), 1);
    let modes = &editor.state.clients["1"][0].children;
    assert_eq!(modes.len(), MODES.len());
    for mode in modes {
        let expected = if mode.name == "locked" {
            "Detach"
        } else {
            "Quit"
        };
        assert_eq!(
            mode.children,
            [binding(&["Alt x"], &[expected])],
            "{}",
            mode.name
        );
    }
}

#[test]
fn a_key_changes_its_keys_action_and_mode() {
    let focus = |side: &str| vec![action("MoveFocus", vec![json!(side)])];
    let state = modes(vec![
        (
            "normal",
            vec![
                bound("Alt x", focus("left")),
                binding(&["Alt y"], &["Copy"]),
            ],
        ),
        ("pane", vec![]),
    ]);
    let mut editor = editing(state.clone(), "normal", "Alt x");
    assert_eq!(editor.title(), "Key bindings / Normal / Alt x");
    assert_eq!(
        editor.description(),
        "Move focus: Focus the next pane in a direction."
    );
    assert_eq!(editor.field("key")["initialValue"], "Alt x");
    assert_eq!(editor.field("value:0")["initialValue"], "Left");
    editor.submit(json!({"key": "alt x", "mode": "Normal", "value:0": "Left"}));
    editor.unchanged();
    editor.choose("bind:[\"Alt x\"]");
    editor.submit(json!({"key": "Alt z", "mode": "Normal", "value:0": "Up"}));
    editor.written();
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [binding(&["Alt y"], &["Copy"]), bound("Alt z", focus("up"))]
    );

    let mut editor = editing(state.clone(), "normal", "Alt x");
    editor.submit(json!({"key": "Alt x", "mode": "Pane", "value:0": "Left"}));
    editor.written();
    let modes = &editor.state.clients["1"][0].children;
    assert_eq!(modes[0].children, [binding(&["Alt y"], &["Copy"])]);
    assert_eq!(modes[1].children, [bound("Alt x", focus("left"))]);

    // What the user typed stays while they choose another action.
    let mut editor = editing(state, "normal", "Alt x");
    editor.act(
        "action",
        json!({"key": "Alt w", "mode": "Pane", "value:0": "Up", "then": "Go to Normal mode"}),
    );
    editor.choose("action:Resize");
    assert_eq!(editor.title(), "Key bindings / Normal / Alt x");
    assert_eq!(editor.field("key")["initialValue"], "Alt w");
    assert_eq!(editor.field("mode")["initialValue"], "Pane");
    assert_eq!(editor.field("value:0")["initialValue"], CHOOSE);
    assert_eq!(editor.field("then")["initialValue"], "Go to Normal mode");
    editor.submit(json!({
        "key": "Alt w",
        "mode": "Pane",
        "value:0": "Larger to the left",
        "then": "Go to Normal mode",
    }));
    editor.written();
    let expected = vec![
        action("Resize", vec![json!("Increase left")]),
        action("SwitchToMode", vec![json!("normal")]),
    ];
    let modes = &editor.state.clients["1"][0].children;
    assert_eq!(modes[1].children, [bound("Alt w", expected)]);
}

/// No form can write the name and values of a macro, but one that is there stays.
#[test]
fn the_key_of_a_macro_keeps_it_when_the_key_changes() {
    let mut run = action("RunMacro", vec![json!("Review")]);
    run.properties.insert("branch".into(), json!("main"));
    let state = normal(vec![bound("Alt r", vec![run.clone()])]);
    let mut editor = editing(state, "normal", "Alt r");
    let shown = "Run macro: Run a macro of your configuration by its name.";
    assert!(editor.description().starts_with(shown));
    editor.submit(json!({"key": "Alt z", "mode": "Normal"}));
    editor.written();
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [bound("Alt z", vec![run])]
    );
}

#[test]
fn a_new_key_ends_like_the_others_of_its_mode() {
    let leaves = |chord: &str, name: &str| {
        let switch = action("SwitchToMode", vec![json!("Normal")]);
        bound(chord, vec![leaf(name), switch])
    };
    let state = modes(vec![
        ("normal", vec![binding(&["Alt a"], &["Copy"])]),
        (
            "pane",
            vec![
                leaves("a", "Copy"),
                leaves("b", "Quit"),
                binding(&["c"], &["Detach"]),
            ],
        ),
    ]);
    let mut editor = adding(state.clone(), "pane", "CloseFocus");
    assert_eq!(editor.field("then")["initialValue"], "Go to Normal mode");
    editor.submit(json!({"key": "x", "mode": "Pane", "then": "Go to Normal mode"}));
    let node = editor.written().patches[0].node.clone().unwrap();
    let switch = action("SwitchToMode", vec![json!("normal")]);
    assert_eq!(node.children, [leaf("CloseFocus"), switch]);
    let editor = adding(state.clone(), "normal", "CloseFocus");
    assert_eq!(editor.field("then")["initialValue"], "Stay in this mode");
    // A key for a switch has no other end.
    let editor = adding(state.clone(), "pane", "SwitchToMode");
    assert_eq!(editor.view["fields"].as_array().unwrap().len(), 3);

    let mut editor = editing(state, "pane", "a");
    assert_eq!(editor.field("then")["initialValue"], "Go to Normal mode");
    editor.submit(json!({"key": "a", "mode": "Pane", "then": "Go to Normal mode"}));
    editor.unchanged();
    editor.choose("bind:[\"a\"]");
    editor.submit(json!({"key": "a", "mode": "Pane", "then": "Stay in this mode"}));
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node, binding(&["a"], &["Copy"]));
}

#[test]
fn a_binding_is_removed_without_its_other_keys() {
    let state = normal(vec![
        binding(&["Ctrl a", "Ctrl b"], &["Copy"]),
        binding(&["Ctrl p"], &["ToggleCommandPalette"]),
    ]);
    let mut editor = editing(state, "normal", "Ctrl b");
    editor.choose("remove");
    assert_eq!(
        editor.title(),
        "Remove the binding of Ctrl b in Normal mode?"
    );
    assert_eq!(editor.description(), "Now: Copy");
    editor.apply(SESSION);
    assert_eq!(
        editor.notice(),
        "Ctrl b in Normal mode: no action (this session)"
    );
    editor.written();
    assert_eq!(
        editor.state.clients["1"][0].children[0].children,
        [
            binding(&["Ctrl a"], &["Copy"]),
            binding(&["Ctrl p"], &["ToggleCommandPalette"]),
        ]
    );
}

#[test]
fn several_actions_are_listed_and_edited_in_the_advanced_editor() {
    let state = normal(vec![binding(&["Alt x"], &["Copy", "Quit", "Detach"])]);
    let mut editor = editing(state, "normal", "Alt x");
    assert_eq!(
        editor.description(),
        "The key runs these actions in order:\n1. Copy\n2. Quit\n3. Detach"
    );
    // The key can move with all of them.
    editor.submit(json!({"key": "Alt y", "mode": "Normal"}));
    editor.written();
    editor.writes.clear();
    editor.choose("bind:[\"Alt y\"]");
    editor.choose("advanced");
    assert_eq!(editor.title(), "Key bindings / advanced / Normal / Alt y");
    assert_eq!(editor.entries(), ["Copy", "Quit", "Detach"]);
    editor.choose_all(&["entry:1", "remove"]);
    editor.approve();
    editor.choose("review");
    editor.apply(SESSION);
    // The list of keys is on screen again.
    assert_eq!(editor.title(), "Key bindings / Normal");
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node, binding(&["Alt y"], &["Copy", "Detach"]));

    // A value without a field has the same way out.
    let mut run = action("Run", vec![json!("htop"), json!("-d"), json!("5")]);
    run.children = vec![
        action("floating", vec![json!(true)]),
        action("width", vec![json!("50%")]),
    ];
    let mut editor = editing(
        normal(vec![bound("Alt x", vec![run.clone()])]),
        "normal",
        "Alt x",
    );
    assert!(editor
        .description()
        .ends_with("The advanced editor has its other values: Width."));
    assert!(editor.offers("advanced"));
    assert_eq!(editor.field("value:1")["initialValue"], "-d\n5");
    assert_eq!(editor.field("value:2")["initialValue"], "Floating");
    editor.submit(json!({
        "key": "Alt x", "mode": "Normal", "value:0": "htop", "value:1": "-d\n5",
        "value:2": "In place of this pane", "value:3": "", "value:4": "Disabled",
    }));
    let node = editor.written().patches[0].node.clone().unwrap();
    run.children[0].name = "in_place".into();
    assert_eq!(node.children, [run]);
}

#[test]
fn a_change_that_leaves_no_way_to_the_palette_asks_first() {
    let palette = || binding(&["Ctrl p"], &["ToggleCommandPalette"]);
    let question = "No key in Normal mode will open the command palette. Continue?";
    let mut editor = editing(normal(vec![palette()]), "normal", "Ctrl p");
    editor.choose("remove");
    editor.apply(SESSION);
    assert_eq!(editor.question(), question);
    assert!(editor.writes.is_empty());
    editor.approve();
    editor.written();
    // Now that no key does, there is nothing to lose.
    let mut editor = adding(editor.state, "normal", "Quit");
    editor.submit(json!({"key": "Ctrl q", "mode": "Normal"}));
    editor.returned();

    // Another key takes over.
    let two = normal(vec![
        palette(),
        binding(&["Alt p"], &["ToggleCommandPalette"]),
    ]);
    let mut editor = editing(two, "normal", "Ctrl p");
    editor.choose("remove");
    editor.apply(SESSION);
    editor.written();

    // A key can also lose the action to another one.
    let mut editor = adding(normal(vec![palette()]), "normal", "Quit");
    editor.submit(json!({"key": "Ctrl p", "mode": "Normal"}));
    editor.approve();
    assert_eq!(editor.question(), question);

    // Another key in the same edit keeps it.
    let mut editor = editing(normal(vec![palette()]), "normal", "Ctrl p");
    editor.submit(json!({"key": "Ctrl o", "mode": "Normal"}));
    editor.written();
}

#[test]
fn a_page_says_what_is_saved_and_takes_changes_back() {
    let keys = |name: &str| keymap(vec![binding(&["Alt x"], &[name])]);
    let mut state = layers(keys("Quit"), keys("Quit"), keys("Copy"));
    let changed = &path("normal", "Alt x");
    let changed: Vec<_> = changed.iter().map(String::as_str).collect();
    state.overrides = vec![set(&changed, Some(binding(&["Alt x"], &["Quit"])))];
    let mut editor = editing(state.clone(), "normal", "Alt x");
    assert!(editor.description().ends_with("\nSaved: Copy"));
    assert!(editor.offers("undo") && !editor.offers("forget"));
    // Saving the session's own value replaces the value that the page names.
    editor.write(
        PERMANENT,
        json!({"key": "Alt x", "mode": "Normal", "then": "Stay in this mode"}),
    );
    editor.written();
    assert_eq!(editor.state.saved, [keys("Quit")]);

    let mut editor = editing(state, "normal", "Alt x");
    editor.act("undo", json!({}));
    assert_eq!(editor.notice(), "Normal / Alt x (session change undone)");
    let edit = editor.written();
    assert_eq!(edit.reset, [path("normal", "Alt x")]);
    assert_eq!(edit.destination, Destination::Session);

    let mut state = snapshot(keys("Quit"));
    state.managed = vec![path("normal", "Alt x")];
    let mut editor = editing(state, "normal", "Alt x");
    assert!(!editor.offers("undo"));
    editor.act("forget", json!({}));
    assert_eq!(editor.notice(), "Normal / Alt x (saved change forgotten)");
    assert_eq!(editor.written().destination, Destination::Permanent);
}

#[test]
fn a_key_that_changed_meanwhile_is_asked_about() {
    let keys = |name: &str| refreshed(keymap(vec![binding(&["Alt x"], &[name])]));
    let mut state = keys("Quit");
    state.actions = vec![leaf("Detach")];
    let mut editor = editing(state, "normal", "Alt x");
    editor.act("action", json!({"key": "Alt x", "mode": "Normal"}));
    editor.choose("action:Detach");
    editor.state = keys("Copy");
    editor.state.revision = "newer".into();
    editor.submit(json!({"key": "Alt x", "mode": "Normal"}));
    assert_eq!(
        editor.question(),
        "Someone else changed these values. Replace them with yours?"
    );
    assert_eq!(
        editor.description(),
        "Normal / Alt x, client 1: Copy (yours: Detach)\nNormal / Alt x, client 2: Copy"
    );
    editor.approve();
    assert_eq!(editor.state.clients, keys("Detach").clients);
}

/// What the fields hold when they open.
fn initial(fields: &ActionFields) -> Values {
    let fields = fields.fields(&Values::new()).unwrap();
    let fields = fields.iter().map(|field| {
        field.validate().unwrap();
        let field = json!(field);
        let initial = field["initialValue"].as_str().unwrap_or_default();
        (field["id"].as_str().unwrap().to_owned(), initial.to_owned())
    });
    fields.collect()
}

#[test]
fn every_action_has_fields_that_start_empty() {
    let state = normal(vec![]);
    for named in &ACTIONS {
        let new = bare(named.name);
        let fields = ActionFields::new(&new, &state, vec!["strider".into()]);
        let values = initial(&fields);
        for value in values.values() {
            let empty = [
                "",
                CHOOSE,
                "Every plugin",
                "Disabled",
                "Enabled",
                "In the layout",
            ];
            assert!(
                empty.contains(&value.as_str())
                    || ["Next pane", "Where there is most room"].contains(&value.as_str()),
                "{}: {value}",
                named.name
            );
        }
        // An action with a required value is not complete yet. Any other one is.
        match fields.read(&values) {
            Ok(read) => assert_eq!(read, new, "{}", named.name),
            Err(error) => assert!(
                error.to_string().contains("required") || error.to_string().contains("Choose"),
                "{}: {error}",
                named.name
            ),
        }
    }
}

#[test]
fn action_fields_read_back_what_they_show() {
    let state = normal(vec![]);
    let text = |values: &[&str]| values.iter().map(|value| json!(value)).collect();
    let with = |name: &str, arguments: Vec<Value>, children: &[(&str, Value)]| {
        let children = children.iter();
        let children = children.map(|(name, value)| action(name, vec![value.clone()]));
        node(name, arguments, children.collect())
    };
    let mut switch = leaf("SwitchSession");
    switch.properties = [("name", "work"), ("cwd", "/src"), ("layout", "dev")]
        .map(|(name, value)| (name.to_owned(), json!(value)))
        .into();
    for action in [
        with("MovePane", vec![], &[]),
        with("MovePane", text(&["Down"]), &[]),
        with("Resize", text(&["increase Left"]), &[]),
        with("SwitchToMode", text(&["RenameTab"]), &[]),
        with("GoToTab", vec![json!(3)], &[]),
        with("Write", vec![json!(27), json!(91)], &[]),
        with("WriteChars", text(&["two\nlines "]), &[]),
        with("RenameTabGroup", vec![json!(0), json!("ops")], &[]),
        with("SearchToggleOption", text(&["wrap"]), &[]),
        with(
            "Run",
            text(&["ls", "-l", "a b"]),
            &[("close_on_exit", json!(true)), ("x", json!("1"))],
        ),
        with(
            "Run",
            text(&["ls"]),
            &[("close_on_exit", json!(false)), ("floating", json!(false))],
        ),
        with(
            "NewTab",
            vec![],
            &[
                ("name", json!("logs")),
                ("should_change_focus_to_new_tab", json!(false)),
            ],
        ),
        with(
            "LaunchOrFocusPlugin",
            text(&["strider"]),
            &[("floating", json!(true))],
        ),
        with(
            "LaunchOrFocusPlugin",
            text(&["strider"]),
            &[("floating", json!(true)), ("overlay", json!(true))],
        ),
        // The fields cannot show these arguments, so they must not drop them either.
        with("Run", text(&["sh", "-c", "", "a"]), &[]),
        with("Run", text(&["sh", "-c", "a\nb\n"]), &[]),
        with(
            "Run",
            text(&["ls"]),
            &[("start_suspended", json!(true)), ("name", json!("files"))],
        ),
        with("LaunchPlugin", text(&["file:///x/plugin.kdl"]), &[]),
        with(
            "MessagePlugin",
            vec![],
            &[("name", json!("go")), ("payload", json!("now"))],
        ),
        with("EditScrollback", vec![], &[("ansi", json!(true))]),
        with("FutureAction", vec![json!("a"), json!(true), json!(7)], &[]),
        switch,
    ] {
        let fields = ActionFields::new(&action, &state, vec!["strider".into()]);
        let read = fields.read(&initial(&fields)).unwrap();
        assert_eq!(read, action);
    }
    // A value of the wrong kind says what the field takes.
    for (name, typed, message) in [
        (
            "GoToTab",
            "first",
            r#"Tab number: "first" is not a whole number"#,
        ),
        ("GoToTab", "0", "Tab number: 0 is too small"),
        (
            "Write",
            "27 300",
            r#"Bytes: "300" is not a number from 0 to 255"#,
        ),
        ("Run", " ", "Program is required"),
    ] {
        let fields = ActionFields::new(&bare(name), &state, vec![]);
        let mut values = initial(&fields);
        values.insert("value:0".into(), typed.into());
        assert_eq!(fields.read(&values).unwrap_err().to_string(), message);
    }
}

#[test]
fn a_key_keeps_the_arguments_that_its_form_cannot_show() {
    for arguments in [&["sh", "-c", "", "a"][..], &["sh", "-c", "a\nb"]] {
        let run = action("Run", arguments.iter().map(|text| json!(text)).collect());
        let state = normal(vec![bound("Alt x", vec![run.clone()])]);
        let mut editor = editing(state, "normal", "Alt x");
        let labels = editor.view["fields"].as_array().unwrap().iter();
        assert!(labels
            .map(|field| &field["label"])
            .all(|label| label != "Arguments"));
        assert!(editor
            .description()
            .ends_with("The advanced editor has its other values: Arguments."));
        assert!(editor.offers("advanced"));
        let typed = json!({"key": "Alt x", "mode": "Normal", "value:4": "files"});
        editor.submit(typed);
        let changed = editor.written().patches[0].node.clone().unwrap();
        assert_eq!(changed.children[0].arguments, run.arguments);
        assert_eq!(
            changed.children[0].children,
            [action("name", vec![json!("files")])]
        );
    }
}

#[test]
fn large_actions_lead_to_the_advanced_editor() {
    let state = || normal(vec![binding(&["Alt x"], &["Copy"])]);
    let later = "After you apply this, the advanced editor has more options.";
    let mut editor = adding(state(), "normal", "Run");
    assert!(editor.description().ends_with(later));
    assert!(!editor.offers("advanced"));
    editor.submit(json!({
        "key": "Alt y", "mode": "Normal", "value:0": "htop", "value:1": "",
        "value:2": "Floating", "value:3": "", "value:4": "Disabled", "value:5": "top",
        "value:6": "Enabled",
    }));
    let mut run = action("Run", vec![json!("htop")]);
    run.children = [
        ("floating", json!(true)),
        ("name", json!("top")),
        ("start_suspended", json!(true)),
    ]
    .map(|(name, value)| action(name, vec![value]))
    .into();
    assert_eq!(
        editor.written().patches[0].node,
        Some(bound("Alt y", vec![run]))
    );
    editor.choose("bind:[\"Alt y\"]");
    assert!(!editor.description().contains(later) && editor.offers("advanced"));
    editor.choose("advanced");
    assert_eq!(editor.title(), "Key bindings / advanced / Normal / Alt y");

    // An action whose fields hold everything needs no other editor.
    assert!(!adding(state(), "normal", "Quit")
        .description()
        .contains(later));
    assert!(!editing(state(), "normal", "Alt x").offers("advanced"));
}

#[test]
fn an_overlay_goes_to_another_place_as_a_whole() {
    let place = |name: &str| action(name, vec![json!(true)]);
    for places in [
        &["floating", "overlay"][..],
        &["modal"],
        &["overlay", "modal"],
    ] {
        let mut open = action("LaunchOrFocusPlugin", vec![json!("strider")]);
        open.children = places.iter().map(|name| place(name)).collect();
        let mut state = normal(vec![bound("Alt x", vec![open.clone()])]);
        let plugins = section("plugins", vec![location("strider", "yinz:strider")]);
        state.saved.push(plugins.clone());
        state.clients.get_mut("1").unwrap().push(plugins);
        let mut editor = editing(state, "normal", "Alt x");
        assert_eq!(editor.field("value:1")["initialValue"], "Over the tab");
        let typed = |place: &str| json!({"key": "Alt x", "mode": "Normal", "value:0": "strider", "value:1": place, "value:2": "Disabled"});
        editor.submit(typed("Over the tab"));
        editor.unchanged();
        editor.choose("bind:[\"Alt x\"]");
        editor.submit(typed("Floating"));
        open.children = vec![place("floating")];
        let written = editor.written().patches[0].node.clone();
        assert_eq!(written, Some(bound("Alt x", vec![open])));
    }
}

/// The user's own file has `Alt f` in two modes, and a third one uses it for something else.
fn shared_key() -> Editor {
    let floats = |switches: bool| {
        let switch = action("SwitchToMode", vec![json!("normal")]);
        let mut actions = vec![leaf("ToggleFloatingPanes")];
        actions.extend(switches.then_some(switch));
        bound("Alt f", actions)
    };
    let state = modes(vec![
        ("normal", vec![floats(false), binding(&["a"], &["Copy"])]),
        ("locked", vec![floats(false)]),
        ("pane", vec![floats(true)]),
        ("tab", vec![binding(&["Alt f"], &["Quit"])]),
    ]);
    let mut editor = Editor::open(state, "keybinds");
    editor.file = editor.state.saved.clone();
    editor
}

fn keys_of(editor: &Editor, mode: &str) -> Vec<String> {
    find_in(&editor.state.clients["1"], mode)
}

fn find_in(nodes: &[Node], mode: &str) -> Vec<String> {
    let mut modes = nodes[0].children.iter();
    let mode = modes.find(|node| node.name == mode).unwrap();
    let keys = mode.children.iter();
    keys.map(|key| key.arguments[0].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_new_key_for_every_mode_takes_over_where_the_old_one_did_the_same() {
    let mut editor = shared_key();
    editor.choose_all(&["normal", "bind:[\"Alt f\"]"]);
    let mode = "Every mode except Locked";
    editor.submit(json!({"key": "F2", "mode": mode, "then": "Stay in this mode"}));
    editor.written();
    assert_eq!(keys_of(&editor, "normal"), ["a", "F2"]);
    assert_eq!(keys_of(&editor, "locked"), ["Alt f"]);
    assert_eq!(keys_of(&editor, "pane"), ["F2"]);
    // It still quits there.
    assert_eq!(keys_of(&editor, "tab"), ["Alt f", "F2"]);

    // Each mode takes the change back with its own old key.
    editor.writes.clear();
    editor.choose("bind:[\"F2\"]");
    editor.act("undo", json!({}));
    assert_eq!(
        editor.notice(),
        "Normal / F2 (session change undone). Alt f restored."
    );
    let expected = [path("normal", "Alt f"), path("normal", "F2")];
    assert_eq!(editor.written().reset, expected);
    assert_eq!(keys_of(&editor, "normal"), ["a", "Alt f"]);
    assert_eq!(keys_of(&editor, "pane"), ["F2"]);
}

/// Without this, both keys would run the action in the next session.
#[test]
fn saving_a_key_that_took_over_in_the_session_removes_the_old_one() {
    let mode = "Every mode except Locked";
    let f2 = |mode: &str| json!({"key": "F2", "mode": mode, "then": "Stay in this mode"});
    let saved = |editor: &Editor, mode: &str| {
        let mut modes = editor.state.saved[0].children.iter();
        let mode = modes.find(|node| node.name == mode).unwrap();
        let keys = mode.children.iter().map(|key| key.arguments[0].clone());
        keys.collect::<Vec<_>>()
    };
    let start = |first: &str| {
        let mut editor = shared_key();
        editor.choose_all(&["normal", "bind:[\"Alt f\"]"]);
        editor.submit(f2(first));
        editor.writes.clear();
        editor.choose("bind:[\"F2\"]");
        editor
    };
    // As it is, or with another change on top, also to the key itself.
    for (key, then, expected) in [
        ("F2", "Stay in this mode", ["a", "F2"]),
        ("F2", "Return to Normal mode", ["a", "F2"]),
        ("F3", "Stay in this mode", ["a", "F3"]),
    ] {
        let mut editor = start("Normal");
        editor.write(
            PERMANENT,
            json!({"key": key, "mode": "Normal", "then": then}),
        );
        assert_eq!(
            editor.notice(),
            format!("{key} in Normal mode: Toggle floating panes (saved). Alt f removed.")
        );
        editor.written();
        assert_eq!(saved(&editor, "normal"), expected);
        assert_eq!(keys_of(&editor, "normal"), expected);
        assert!(editor.state.overrides.is_empty());
        // Other modes keep it.
        assert_eq!(saved(&editor, "pane"), ["Alt f"]);
        // The old key can come back, with nothing left of the new one.
        editor.file = shared_key().state.saved;
        editor.choose(&format!("bind:[\"{key}\"]"));
        editor.act("forget", json!({}));
        assert!(!saved(&editor, "normal").contains(&json!(key)));
    }

    let mut editor = start(mode);
    editor.write(PERMANENT, f2(mode));
    editor.written();
    assert_eq!(
        editor.notice(),
        "F2 in every mode except Locked: Toggle floating panes (saved). Alt f removed."
    );
    for (mode, keys) in [
        ("normal", &["a", "F2"][..]),
        ("pane", &["F2"]),
        ("tab", &["Alt f", "F2"]),
    ] {
        assert_eq!(saved(&editor, mode), keys, "{mode}");
        assert_eq!(keys_of(&editor, mode), keys, "{mode}");
    }

    // The old key again is no key to remove.
    let mut editor = start("Normal");
    editor.write(
        PERMANENT,
        json!({"key": "Alt f", "mode": "Normal", "then": "Stay in this mode"}),
    );
    assert_eq!(
        editor.notice(),
        "Alt f in Normal mode: Toggle floating panes (saved)"
    );
    assert_eq!(saved(&editor, "normal"), ["Alt f", "a"]);
    assert_eq!(keys_of(&editor, "normal"), ["a", "Alt f"]);

    // A key that was removed on its own stays saved.
    let mut editor = shared_key();
    editor.choose_all(&["normal", "bind:[\"Alt f\"]", "remove"]);
    editor.apply(SESSION);
    editor.writes.clear();
    editor.choose("bind:[\"a\"]");
    editor.write(
        PERMANENT,
        json!({"key": "b", "mode": "Normal", "then": "Stay in this mode"}),
    );
    editor.written();
    assert_eq!(editor.notice(), "b in Normal mode: Copy (saved)");
    assert_eq!(saved(&editor, "normal"), ["Alt f", "b"]);
}

#[test]
fn a_removed_key_stays_on_the_page_of_its_mode() {
    let mut editor = shared_key();
    editor.choose_all(&["normal", "bind:[\"Alt f\"]", "remove"]);
    editor.apply(PERMANENT);
    let gone = "removed:normal:bind:[\"Alt f\"]";
    assert_eq!(editor.look(), ["add", "bind:[\"a\"]", gone]);
    assert_eq!(editor.table()[1], ["Alt f", "Removed", ""]);
    editor.esc();
    // The list of the modes finds it too.
    assert!(!editor.offers(gone));
    editor.search("removed alt f");
    assert_eq!(editor.table(), [["Normal: Alt f", "Removed", ""]]);
    editor.choose(gone);
    assert_eq!(editor.title(), "Key bindings / Normal / Alt f");
    assert_eq!(
        editor.description(),
        "A saved change removed it.\nWas: Toggle floating panes"
    );
    editor.writes.clear();
    editor.submit(json!({}));
    assert_eq!(editor.notice(), "Normal / Alt f restored (saved)");
    assert_eq!(editor.written().reset, [path("normal", "Alt f")]);
    assert!(editor.state.managed.is_empty());
    assert_eq!(keys_of(&editor, "normal"), ["a", "Alt f"]);
}

/// A key that was used only in between does not hide where the last one came from.
#[test]
fn the_first_key_comes_back_after_several_changes() {
    let mut editor = shared_key();
    editor.choose("normal");
    for (old, new) in [("Alt f", "F2"), ("F2", "F3")] {
        editor.choose(&format!("bind:[\"{old}\"]"));
        let typed = json!({"key": new, "mode": "Normal", "then": "Stay in this mode"});
        editor.write(PERMANENT, typed);
    }
    editor.choose("bind:[\"F3\"]");
    editor.act("forget", json!({}));
    assert_eq!(
        editor.notice(),
        "Normal / F3 (saved change forgotten). Alt f restored."
    );
    assert_eq!(keys_of(&editor, "normal"), ["a", "Alt f"]);
}

/// Many keys share an explanation, so the palette shows it below the table and not in each row.
#[test]
fn only_an_explanation_can_leave_a_table() {
    let mut editor = shared_key();
    editor.choose("normal");
    let columns = editor.view["columns"].as_array().unwrap().clone();
    let explains: Vec<_> = columns
        .iter()
        .map(|column| column["explains"] == true)
        .collect();
    assert_eq!(explains, [false, false, true]);
    let [key, action] = [0, 1].map(|index| columns[index]["width"].as_u64().unwrap());
    assert!(key + action > 90);
    // A value never does.
    let state = snapshot(section("env", vec![leaf("A")]));
    let editor = Editor::open(state, "env");
    let columns = editor.view["columns"].as_array().unwrap().iter();
    assert!(columns
        .map(|column| &column["explains"])
        .all(Value::is_null));
}

/// A key that goes to another mode leaves its old mode in the same way as an old key.
#[test]
fn a_key_that_moved_to_another_mode_leaves_or_returns_as_a_whole() {
    let locked = json!({"key": "Alt f", "mode": "Locked"});
    let start = |destination: &str| {
        let state = modes(vec![
            (
                "normal",
                vec![binding(&["Alt f"], &["ToggleFloatingPanes"])],
            ),
            ("locked", vec![binding(&["a"], &["Copy"])]),
        ]);
        let mut editor = Editor::open(state, "keybinds");
        editor.file = editor.state.saved.clone();
        editor.choose_all(&["normal", "bind:[\"Alt f\"]"]);
        editor.write(destination, locked.clone());
        assert_eq!(keys_of(&editor, "normal"), [""; 0]);
        assert_eq!(keys_of(&editor, "locked"), ["a", "Alt f"]);
        editor.writes.clear();
        let mut editor = Editor {
            file: editor.file.clone(),
            ..Editor::open(editor.state, "keybinds")
        };
        editor.choose_all(&["locked", "bind:[\"Alt f\"]"]);
        editor
    };
    for (destination, button, place) in [
        (SESSION, "undo", "session change undone"),
        (PERMANENT, "forget", "saved change forgotten"),
    ] {
        let mut editor = start(destination);
        editor.act(button, json!({}));
        assert_eq!(
            editor.notice(),
            format!("Locked / Alt f ({place}). Normal / Alt f restored.")
        );
        editor.written();
        assert_eq!(keys_of(&editor, "normal"), ["Alt f"]);
        assert_eq!(keys_of(&editor, "locked"), ["a"]);
    }

    let mut editor = start(SESSION);
    editor.write(PERMANENT, locked.clone());
    assert_eq!(
        editor.notice(),
        "Alt f in Locked mode: Toggle floating panes (saved). Normal / Alt f removed."
    );
    editor.written();
    assert_eq!(keys_of(&editor, "normal"), [""; 0]);
    assert_eq!(find_in(&editor.state.saved, "normal"), [""; 0]);
    assert_eq!(find_in(&editor.state.saved, "locked"), ["a", "Alt f"]);
}
