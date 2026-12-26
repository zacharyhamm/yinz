//! The advanced editor: its tree of entries, its draft and its review page.

use super::*;
use crate::configuration_palette::advanced::FORM_FIELDS;

fn review(editor: &mut Editor) -> String {
    editor.choose("review");
    editor.description()
}

/// Edit the values of the entry on screen.
fn edit(editor: &mut Editor, values: Value) {
    editor.choose("edit");
    editor.submit(values);
}

fn many_fields() -> Node {
    let mut plugin = leaf("a");
    plugin.properties = (0..FORM_FIELDS)
        .map(|index| (format!("key{index:02}"), json!(index.to_string())))
        .collect();
    plugin
}

#[test]
fn a_draft_outlasts_its_pages_until_it_is_applied_or_discarded() {
    let state = snapshot(section("plugins", vec![location("a", "one")]));
    let mut editor = Editor::open(state, "plugins");
    let page = editor.view.clone();
    assert!(!editor.offers("review") && !editor.offers("discard"));
    editor.choose_all(&["advanced", "entry:0"]);
    assert_eq!(editor.title(), "Plugin list / advanced / a");
    edit(&mut editor, json!({"prop:location": "two"}));
    assert_eq!(editor.notice(), "Kept in the draft");
    assert_eq!(editor.title(), "Plugin list / advanced / a");
    // Esc to the section, to the home page, and even out of the palette.
    editor.back(&page);
    assert_eq!(editor.label("status:unsaved"), "Unsaved changes: 1");
    editor.esc();
    editor.search("plugin list");
    editor.choose("plugins");
    let page = editor.view.clone();
    editor.choose_all(&["advanced", "entry:0", "edit"]);
    assert_eq!(editor.field("prop:location")["initialValue"], "two");
    editor.back(&page);
    assert!(editor.writes.is_empty() && editor.previews.is_empty());

    editor.choose("review");
    assert_eq!(editor.title(), "Plugin list / review");
    assert_eq!(editor.description(), "~ a: location=one → location=two");
    editor.apply(SESSION);
    assert_eq!(editor.notice(), "Plugin list: 1 change (this session)");
    assert_eq!(
        editor.written().patches,
        [set(&["plugins", "a"], Some(location("a", "two")))]
    );
    // The review went back to the section, which has nothing left to review.
    assert_eq!(editor.view, page);
    assert!(!editor.offers("review"));

    editor.choose_all(&["advanced", "entry:0", "remove"]);
    editor.approve();
    assert_eq!(editor.title(), "Plugin list / advanced");
    editor.back(&page);
    editor.choose("discard");
    assert_eq!(editor.question(), "Discard 1 unsaved change?");
    editor.approve();
    assert_eq!(editor.notice(), "Changes discarded");
    assert!(!editor.offers("review"));
    assert_eq!(editor.writes.len(), 1);
}

/// Enter on the page of an entry edits it, also after the first change.
#[test]
fn the_rows_of_an_entry_come_before_the_review() {
    let plugins = ["a", "b"].map(|name| location(name, "one"));
    let state = snapshot(section("plugins", plugins.into()));
    let mut editor = Editor::open(state, "plugins");
    editor.choose_all(&["advanced", "entry:0"]);
    let before = editor.look();
    assert_eq!(before[0], "edit");
    edit(&mut editor, json!({"prop:location": "two"}));
    let review = ["status:unsaved", "review", "discard"];
    let position = |ids: &[String], id: &str| ids.iter().position(|other| other == id);
    for entry in ["entry:0", "entry:1"] {
        editor.esc();
        assert_eq!(editor.look()[..3], review);
        editor.choose(entry);
        let ids = editor.look();
        assert_eq!(ids[0], "edit");
        assert!(position(&ids, "add") < position(&ids, "review"), "{ids:?}");
    }
}

#[test]
fn a_review_lists_each_kind_of_change() {
    let plugins = ["a", "b"].map(|name| location(name, "one"));
    let mut editor = Editor::advanced(snapshot(section("plugins", plugins.into())), "plugins");
    let list = editor.view.clone();
    editor.choose_all(&["entry:0", "remove"]);
    assert_eq!(editor.question(), "Remove a from this draft?");
    assert_eq!(editor.description(), "Now: location=one");
    editor.approve();
    editor.choose("entry:0");
    edit(&mut editor, json!({"name": "c", "prop:location": "two"}));
    // The page of a renamed entry would keep the old name.
    assert_eq!(editor.view, list);
    editor.choose_all(&["add", "template:0"]);
    editor.submit(json!({"name": "d", "prop:location": "new"}));
    assert_eq!(editor.view, list);
    assert_eq!(
        review(&mut editor),
        "- a: location=one\n~ b → c: location=one → location=two\n+ d: location=new"
    );
    editor.apply(SESSION);
    let expected = vec![location("c", "two"), location("d", "new")];
    assert_eq!(editor.state.clients["1"], [section("plugins", expected)]);

    let menu = section("context_menu", vec![leaf("separator"), leaf("Copy")]);
    let mut editor = Editor::advanced(snapshot(menu), "context_menu");
    editor.choose_all(&["entry:1", "up"]);
    assert_eq!(editor.notice(), "Position 1 of 2");
    assert_eq!(review(&mut editor), "~ New order: Copy, Separator");

    // Many changes do not push the buttons off the form.
    let many = |value: &str| {
        let entries = (0..14).map(|index| location(&format!("p{index:02}"), value));
        section("load_plugins", entries.collect())
    };
    let mut editor = Editor::advanced(snapshot(many("1")), "load_plugins");
    for _ in 0..14 {
        editor.choose_all(&["entry:0", "remove"]);
        editor.approve();
    }
    let lines = review(&mut editor);
    assert_eq!(lines.lines().count(), 13);
    assert!(lines.ends_with("…and 2 more"), "{lines}");
}

#[test]
fn a_draft_follows_a_newer_configuration_and_asks_about_the_same_values() {
    let plugins = |a: &str, b: &str| section("plugins", vec![location("a", a), location("b", b)]);
    let mut editor = Editor::open(refreshed(plugins("one", "one")), "plugins");
    let page = editor.view.clone();
    editor.choose_all(&["advanced", "entry:0"]);
    edit(&mut editor, json!({"prop:location": "mine"}));
    editor.back(&page);
    editor.state = refreshed(plugins("one", "theirs"));
    editor.state.revision = "newer".into();
    editor.choose_all(&["advanced"]);
    assert_eq!(editor.table()[1], ["b", "location=theirs"]);
    editor.back(&page);
    editor.state = refreshed(plugins("theirs", "theirs"));
    editor.state.revision = "newest".into();
    editor.choose_all(&["advanced", "review"]);
    assert_eq!(editor.description(), "~ a: location=one → location=mine");
    editor.apply(SESSION);
    assert_eq!(
        editor.question(),
        "Someone else changed these values. Replace them with yours?"
    );
    assert!(editor.writes.is_empty());
    // The draft stays until the host has it.
    editor.back(&page);
    assert!(editor.offers("review"));
    editor.choose("review");
    editor.apply(SESSION);
    editor.approve();
    editor.written();
    assert!(!editor.offers("review"));
    let expected = refreshed(plugins("mine", "theirs"));
    assert_eq!(editor.state.clients, expected.clients);
}

/// The host has a fixed set of modes and hooks, and a key binding has no other name.
#[test]
fn fixed_entries_have_no_name_to_change_and_cannot_be_removed() {
    let keys = keymap(vec![binding(&["Ctrl a"], &["Copy"])]);
    let mut editor = Editor::advanced(snapshot(keys), "keybinds");
    assert_eq!(editor.title(), "Key bindings / advanced");
    assert!(!editor.offers("edit"));
    editor.choose("entry:0");
    assert_eq!(editor.title(), "Key bindings / advanced / Normal");
    let ids = editor.look();
    assert_eq!(ids, ["add", "entry:0"]);
    assert_eq!(editor.label("add"), "Add key binding…");
    editor.choose_all(&["entry:0", "edit"]);
    let fields = editor.view["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["label"], "Key");

    let hooks = section("hooks", vec![node("agent_idle", vec![json!("x")], vec![])]);
    let mut editor = Editor::advanced(snapshot(hooks), "hooks");
    // Only the hooks that are missing can be added.
    editor.choose("add");
    assert_eq!(editor.look().len(), 7);
    editor.esc();
    editor.choose("entry:0");
    assert_eq!(editor.look(), ["edit", "add"]);
    editor.choose("edit");
    let fields = editor.view["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["label"], "Plugin");
}

#[test]
fn a_binding_takes_several_actions_with_their_own_fields() {
    let mut state = snapshot(keymap(vec![binding(&["Ctrl a"], &["Copy"])]));
    state.actions = vec![
        leaf("Copy"),
        leaf("Quit"),
        leaf("MoveFocus"),
        leaf("Confirm"),
    ];
    let mut editor = Editor::advanced(state, "keybinds");
    editor.choose_all(&["entry:0", "add"]);
    let error = editor.try_submit(json!({"arg:0": "nothing"})).unwrap_err();
    assert!(error.contains("nothing"), "{error}");
    editor.submit(json!({"arg:0": "ctrl b"}));
    // The new binding is on screen, as it does nothing yet.
    assert_eq!(editor.title(), "Key bindings / advanced / Normal / Ctrl b");
    editor.choose("add");
    // An action that does nothing any more is not offered.
    let offered = editor.look();
    assert_eq!(offered, ["action:MoveFocus", "action:Copy", "action:Quit"]);
    editor.choose("action:MoveFocus");
    let error = editor
        .try_submit(json!({"value:0": "Choose…"}))
        .unwrap_err();
    assert_eq!(error, "Direction is required");
    editor.submit(json!({"value:0": "Left"}));
    editor.choose_all(&["add", "action:Quit"]);
    assert_eq!(editor.entries(), ["Move focus", "Quit"]);
    assert_eq!(
        review(&mut editor),
        "+ Normal / Ctrl b: Move focus: left, Quit"
    );
    editor.apply(SESSION);
    let mut added = binding(&["Ctrl b"], &["MoveFocus", "Quit"]);
    added.children[0].arguments = vec![json!("left")];
    assert_eq!(
        editor.written().patches,
        [set(
            &["keybinds", "normal", "bind:[\"Ctrl b\"]"],
            Some(added)
        )]
    );
}

/// After a conflict the whole section can replace values that the user saw but never edited.
#[test]
fn a_conflicting_section_asks_before_it_changes_saved_entries_that_were_not_edited() {
    let tabs = |entries: &[(&str, &str)]| {
        let entries = entries.iter().map(|(name, value)| location(name, value));
        section("overlay_tab_plugins", entries.collect())
    };
    let opened = tabs(&[("a", "1"), ("b", "1"), ("c", "1")]);
    for (session, line) in [
        (
            tabs(&[("a", "1"), ("b", "1")]),
            "c, saved configuration: location=1",
        ),
        (
            tabs(&[("a", "1"), ("b", "1"), ("c", "theirs")]),
            "c, saved configuration: location=1",
        ),
        (
            tabs(&[("a", "1"), ("b", "1"), ("c", "1"), ("d", "1")]),
            "d, saved configuration: not set",
        ),
    ] {
        let mut editor = Editor::advanced(refreshed(opened.clone()), "overlay_tab_plugins");
        editor.choose("entry:1");
        edit(&mut editor, json!({"prop:location": "mine"}));
        editor.choose("review");
        editor.state = layers(session.clone(), session, opened.clone());
        editor.state.revision = "newer".into();
        editor.apply(PERMANENT);
        assert_eq!(
            editor.question(),
            "This change also replaces these values. Continue?"
        );
        assert_eq!(editor.description(), line);
        assert!(editor.writes.is_empty());
        assert_eq!(editor.state.saved[0], opened);
        editor.approve();
        editor.written();
    }
}

#[test]
fn a_review_names_the_session_values_that_a_permanent_save_leaves_out() {
    let plugins = |a: &str, b: &str| section("plugins", vec![location("a", a), location("b", b)]);
    let state = || {
        layers(
            plugins("tried", "1"),
            plugins("tried", "1"),
            plugins("1", "1"),
        )
    };
    let mut editor = Editor::advanced(state(), "plugins");
    editor.choose("entry:1");
    edit(&mut editor, json!({"prop:location": "mine"}));
    assert_eq!(
        review(&mut editor),
        "~ b: location=1 → location=mine\n\nSave permanently leaves out these earlier session changes:\na: location=tried"
    );
    editor.apply(PERMANENT);
    assert_eq!(editor.written().patches.len(), 1);
    assert_eq!(editor.state.saved, [plugins("1", "mine")]);

    // Editing that entry saves it, so nothing is left out.
    let mut editor = Editor::advanced(state(), "plugins");
    editor.choose("entry:0");
    edit(&mut editor, json!({"prop:location": "mine"}));
    assert_eq!(review(&mut editor), "~ a: location=tried → location=mine");
}

#[test]
fn actions_keep_the_chosen_order() {
    let state = snapshot(keymap(vec![binding(
        &["Ctrl x"],
        &["Copy", "Quit", "Detach"],
    )]));
    let mut editor = Editor::advanced(state, "keybinds");
    editor.choose_all(&["entry:0", "entry:0"]);
    let actions = editor.view.clone();
    editor.choose_all(&["entry:0", "down", "down", "down"]);
    assert_eq!(editor.notice(), "Position 3 of 3");
    editor.back(&actions);
    assert_eq!(editor.entries(), ["Quit", "Detach", "Copy"]);
    assert!(editor.writes.is_empty() && editor.previews.is_empty());
    editor.choose("review");
    editor.apply(SESSION);
    assert_eq!(
        editor.written().patches,
        [set(
            &["keybinds", "normal", "bind:[\"Ctrl x\"]"],
            Some(binding(&["Ctrl x"], &["Quit", "Detach", "Copy"]))
        )]
    );
}

#[test]
fn an_oversized_replacement_leaves_the_draft_unchanged() {
    let mut occupied = binding(&["Ctrl b"], &["WriteChars", "Quit"]);
    occupied.children[0].arguments = vec![json!("x".repeat(DETAIL_CHARS))];
    let state = snapshot(keymap(vec![
        occupied.clone(),
        binding(&["Ctrl a"], &["Copy"]),
    ]));
    let mut editor = Editor::advanced(state, "keybinds");
    editor.choose_all(&["entry:0", "entry:1", "edit"]);
    let error = editor.try_submit(json!({"arg:0": "Ctrl b"})).unwrap_err();
    assert!(error.contains("Too many replacement details"), "{error}");
    editor.submit(json!({"arg:0": "Ctrl y"}));
    editor.choose("review");
    editor.apply(SESSION);
    assert_eq!(
        editor.state.clients["1"][0],
        keymap(vec![occupied, binding(&["Ctrl y"], &["Copy"])])
    );
}

#[test]
fn bindings_name_existing_actions_and_move_only_the_claimed_chords() {
    let state = snapshot(keymap(vec![
        binding(&["Ctrl a"], &["Copy"]),
        binding(&["Ctrl b", "Ctrl c"], &["Quit"]),
    ]));
    let mut editor = Editor::advanced(state.clone(), "keybinds");
    editor.choose_all(&["entry:0", "entry:0", "edit"]);
    assert_eq!(editor.view["submitLabel"], "Keep in draft");
    assert_eq!(editor.field("arg:0")["options"]["kind"], "key");
    editor.submit(json!({"arg:0": "Ctrl b"}));
    assert_eq!(
        editor.question(),
        "Ctrl b is already in the list. Replace it?"
    );
    assert_eq!(editor.description(), "Now: Quit");
    editor.approve();
    assert_eq!(editor.entries(), ["Ctrl b", "Ctrl c"]);
    editor.choose("review");
    editor.apply(PERMANENT);
    assert_eq!(
        editor.state.saved[0],
        keymap(vec![
            binding(&["Ctrl b"], &["Copy"]),
            binding(&["Ctrl c"], &["Quit"])
        ])
    );

    // A free key replaces nothing, so there is no question.
    let mut editor = Editor::advanced(state, "keybinds");
    editor.choose_all(&["entry:0", "add"]);
    editor.submit(json!({"arg:0": "Ctrl y"}));
    assert_eq!(editor.title(), "Key bindings / advanced / Normal / Ctrl y");
}

#[test]
fn confirmation_shows_the_action_that_overrides_a_new_chord() {
    let keep = binding(&["Ctrl a"], &["Copy"]);
    let mut state = snapshot(keymap(vec![keep.clone()]));
    let saved = keymap(vec![keep, binding(&["Alt q"], &["Quit"])]);
    state.saved = vec![saved.clone()];
    state.actions = vec![leaf("Copy")];
    let mut editor = Editor::advanced(state, "keybinds");
    editor.choose_all(&["entry:0", "add"]);
    editor.submit(json!({"arg:0": "Alt q"}));
    editor.choose_all(&["add", "action:Copy", "review"]);
    editor.preview = Some(snapshot(saved));
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert_eq!(
        editor.description(),
        "Normal / Alt q, client 1: not set (after applying: Quit)"
    );
}

#[test]
fn wider_plugin_save_corrects_the_session_exclusion_before_approval() {
    let mut state = snapshot(section(
        "load_plugins",
        vec![leaf("yinz:strider"), leaf("file:///b/plugin.kdl")],
    ));
    state.saved[0].children.pop();
    let mut editor = Editor::advanced(state, "load_plugins");
    editor.choose("add");
    editor.submit(json!({"name": "file:/a/plugin.kdl"}));
    let lines = review(&mut editor);
    assert!(lines.contains("file:///b/plugin.kdl"), "{lines}");
    editor.respell = |section| {
        for plugin in &mut section.children {
            if plugin.name == "file:/a/plugin.kdl" {
                plugin.name = "file:///a/plugin.kdl".into();
            }
        }
    };
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert_eq!(
        editor.description(),
        "file:///b/plugin.kdl, saved configuration: not set (after saving: present)"
    );
    editor.approve();
    assert_eq!(editor.written().patches[0].path, ["load_plugins"]);
}

#[test]
fn replaced_values_in_other_layers_need_approval() {
    let keys = |action: &str| {
        keymap(vec![
            binding(&["Ctrl a"], &["Copy"]),
            binding(&["Ctrl b"], &[action]),
        ])
    };
    let plugins =
        |value: &str| section("plugins", vec![location("a", "same"), location("b", value)]);
    let bindings = layers(keys("Quit"), keys("Detach"), keys("NoOp"));
    let aliases = layers(plugins("one"), plugins("two"), plugins("three"));
    type Step = fn(&mut Editor);
    let rebind: Step = |editor| {
        editor.choose_all(&["entry:0", "entry:0", "edit"]);
        editor.submit(json!({"arg:0": "Ctrl b"}));
        editor.approve();
    };
    let unbind: Step = |editor| {
        editor.choose_all(&["entry:0", "entry:1", "remove"]);
        editor.approve();
    };
    let rename: Step = |editor| {
        editor.choose_all(&["entry:0", "edit"]);
        editor.submit(json!({"name": "b"}));
        assert_eq!(editor.question(), "b is already in the list. Replace it?");
        assert_eq!(editor.description(), "Now: location=one");
        editor.approve();
    };
    let add: Step = |editor| {
        editor.choose_all(&["add", "template:0"]);
        editor.submit(json!({"name": "b", "prop:location": "new"}));
        editor.approve();
    };
    let remove: Step = |editor| {
        editor.choose_all(&["entry:1", "remove"]);
        editor.approve();
    };
    let keys = ("Normal / Ctrl b", "Detach", "Do nothing");
    let plugin = ("b", "location=two", "location=three");
    for (state, step, (entry, other, saved)) in [
        (&bindings, rebind, keys),
        (&bindings, unbind, keys),
        (&aliases, rename, plugin),
        (&aliases, add, plugin),
        (&aliases, remove, plugin),
    ] {
        for destination in [SESSION, PERMANENT] {
            let mut editor = Editor::advanced(state.clone(), &state.sections[0]);
            step(&mut editor);
            editor.choose("review");
            editor.apply(destination);
            assert!(editor.writes.is_empty(), "{}", editor.view);
            let mut expected = vec![format!("{entry}, client 2: {other}")];
            if destination == PERMANENT {
                expected.insert(0, format!("{entry}, saved configuration: {saved}"));
            }
            assert_eq!(editor.description(), expected.join("\n"));
            editor.approve();
            assert!(!editor.written().patches.is_empty());
        }
    }
}

#[test]
fn leaving_the_editor_writes_nothing() {
    let state = snapshot(section("plugins", vec![location("a", "one")]));
    let mut editor = Editor::advanced(state, "plugins");
    editor.choose("entry:0");
    let menu = editor.view.clone();
    // Back from the confirmation keeps the entry.
    editor.choose("remove");
    editor.back(&menu);
    editor.choose("edit");
    editor.esc();
    editor.choose("edit");
    assert_eq!(editor.field("prop:location")["initialValue"], "one");
    editor.back(&menu);
    editor.choose("remove");
    editor.approve();
    editor.choose("review");
    editor.steps.push(Message::Dismiss { opening: 1 });
    assert!(editor.writes.is_empty() && editor.previews.is_empty());
}

#[test]
fn entries_gain_and_lose_values_in_the_draft() {
    let mut pane = leaf("FutureAction");
    pane.arguments = vec![json!("left"), json!(3)];
    let mut bound = binding(&["Ctrl a"], &[]);
    bound.children = vec![pane.clone()];
    let mut editor = Editor::advanced(snapshot(keymap(vec![bound])), "keybinds");
    editor.choose_all(&["entry:0", "entry:0", "entry:0"]);
    let page = editor.view.clone();
    assert_eq!(
        editor.title(),
        "Key bindings / advanced / Normal / Ctrl a / Future action"
    );
    editor.choose("edit");
    assert_eq!(editor.field("arg:0")["label"], "1st value");
    assert_eq!(editor.field("arg:1")["options"]["kind"], "number");
    let error = editor.try_submit(json!({"arg:1": "x"})).unwrap_err();
    assert_eq!(error, "2nd value takes a whole number");
    editor.submit(json!({"arg:0": "right", "arg:1": "4"}));
    editor.choose("add-value");
    let error = editor
        .try_submit(json!({"name": "", "type": "Enabled or Disabled", "value": "maybe"}))
        .unwrap_err();
    assert_eq!(error, "Value takes Enabled or Disabled");
    editor.submit(json!({"name": "floating", "type": "Enabled or Disabled", "value": "Disabled"}));
    editor.choose("add-value");
    editor.submit(json!({"name": "", "type": "Text", "value": "extra"}));
    editor.choose("add-value");
    let taken = json!({"name": "floating", "type": "Text", "value": "x"});
    let error = editor.try_submit(taken).unwrap_err();
    assert_eq!(error, "Name: the entry already has a value called floating");
    editor.back(&page);
    editor.choose("remove-value");
    let options = &editor.field("slot")["options"];
    assert_eq!(
        *options,
        json!(["1st value", "2nd value", "3rd value", "Floating"])
    );
    editor.submit(json!({"slot": "1st value"}));
    editor.choose("add");
    editor.submit(json!({"name": "cwd", "arg:0": "/var"}));
    assert_eq!(editor.view, page);
    editor.choose("review");
    editor.apply(SESSION);
    let mut changed = pane;
    changed.arguments = vec![json!(4), json!("extra")];
    changed.properties.insert("floating".into(), json!(false));
    changed.children = vec![node("cwd", vec![json!("/var")], vec![])];
    let patches = &editor.written().patches;
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].node.as_ref().unwrap().children, [changed]);
}

#[test]
fn known_actions_offer_the_entries_that_they_take() {
    let mut run = leaf("Run");
    run.arguments = vec![json!("htop")];
    run.children = vec![node("cwd", vec![json!("/tmp")], vec![])];
    let mut bound = binding(&["Ctrl a"], &[]);
    bound.children = vec![run];
    let mut state = snapshot(keymap(vec![bound]));
    let children = [
        ("cwd", json!("")),
        ("start_suspended", json!(false)),
        ("width", json!("")),
    ];
    let children = children.map(|(name, value)| node(name, vec![value], vec![]));
    state.action_children.insert("Run".into(), children.into());
    let mut editor = Editor::advanced(state, "keybinds");
    editor.choose_all(&["entry:0", "entry:0", "entry:0"]);
    // Its own values have fields with names, so there is nothing else to add or remove.
    assert!(!editor.offers("add-value") && !editor.offers("remove-value"));
    assert_eq!(editor.entries(), ["Folder"]);
    editor.choose("add");
    assert_eq!(editor.table(), [["Start suspended"], ["Width"]]);
    editor.choose("template:0");
    assert_eq!(editor.view["fields"].as_array().unwrap().len(), 1);
    editor.submit(json!({"arg:0": "Enabled"}));
    assert_eq!(
        review(&mut editor),
        "~ Normal / Ctrl a: \"Ctrl a\" { Run htop { cwd /tmp } } → \"Ctrl a\" { Run htop { cwd /tmp; start_suspended true } }"
    );
}

#[test]
fn entries_take_named_values() {
    let state = snapshot(section("plugins", vec![location("a", "one")]));
    let mut editor = Editor::advanced(state, "plugins");
    editor.choose_all(&["entry:0", "add-value"]);
    editor.submit(json!({"name": "a\tb", "type": "Number", "value": "7"}));
    editor.choose("edit");
    let error = editor.try_submit(json!({"name": " "})).unwrap_err();
    assert_eq!(error, "Name is required");
    assert_eq!(editor.field("prop:a\\u0009b")["initialValue"], "7");
    editor.submit(json!({"prop:a\\u0009b": "8"}));
    editor.choose("review");
    editor.apply(SESSION);
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node.properties["a\tb"], json!(8));
}

/// The host takes a limited number of fields on one form.
#[test]
fn entries_with_many_fields_edit_one_at_a_time() {
    let state = snapshot(section("plugins", vec![many_fields()]));
    let mut editor = Editor::advanced(state, "plugins");
    editor.choose_all(&["entry:0", "edit"]);
    let fields = editor.view.clone();
    assert_eq!(editor.look().len(), FORM_FIELDS + 1);
    editor.choose("prop:key07");
    assert_eq!(editor.view["fields"].as_array().unwrap().len(), 1);
    editor.submit(json!({"prop:key07": "changed"}));
    // The list of fields is on screen again for the next one.
    assert_eq!(editor.view, fields);
    editor.choose("prop:key08");
    editor.submit(json!({"prop:key08": "second"}));
    editor.choose("prop:key07");
    assert_eq!(editor.field("prop:key07")["initialValue"], "changed");
    editor.esc();
    editor.choose("name");
    editor.submit(json!({"name": "b"}));
    editor.choose("review");
    editor.apply(SESSION);
    let mut expected = many_fields();
    expected.name = "b".into();
    expected.properties.insert("key07".into(), json!("changed"));
    expected.properties.insert("key08".into(), json!("second"));
    assert_eq!(
        editor.state.clients["1"],
        [section("plugins", vec![expected])]
    );
}

#[test]
fn bind_alias_shows_location_in_collision_and_layer_reviews() {
    let plugins = |url| section("plugins", vec![location("bind", url)]);
    let state = layers(
        plugins("yinz:strider"),
        plugins("yinz:strider"),
        plugins("yinz:about"),
    );
    let mut editor = Editor::advanced(state, "plugins");
    editor.choose_all(&["add", "template:0"]);
    editor.submit(json!({"name": "bind", "prop:location": "yinz:tab-bar"}));
    assert_eq!(
        editor.question(),
        "bind is already in the list. Replace it?"
    );
    assert_eq!(editor.description(), "Now: location=yinz:strider");
    editor.approve();
    editor.choose("review");
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert_eq!(
        editor.description(),
        "bind, saved configuration: location=yinz:about"
    );
    editor.approve();
    assert_eq!(editor.state.saved[0], plugins("yinz:tab-bar"));
}

#[test]
fn a_conflict_names_the_values_that_unedited_fields_replace() {
    let plugins = |cwd: &str| {
        let mut entry = location("a", "one");
        entry.properties.insert("cwd".into(), json!(cwd));
        section("plugins", vec![entry])
    };
    for destination in [SESSION, PERMANENT] {
        let state = layers(plugins("/session"), plugins("/saved"), plugins("/saved"));
        let mut editor = Editor::advanced(state, "plugins");
        editor.choose("entry:0");
        edit(&mut editor, json!({"prop:location": "mine"}));
        editor.choose("review");
        editor.state = layers(plugins("/saved"), plugins("/saved"), plugins("/saved"));
        editor.state.revision = "fresh".into();
        editor.apply(destination);
        let mut owners = vec!["client 1", "client 2"];
        if destination == PERMANENT {
            // The changed value comes first.
            owners.insert(1, "saved configuration");
        }
        let lines = owners.iter();
        let lines: Vec<_> = lines
            .map(|owner| {
                let mine = match *owner {
                    "client 1" => " (yours: cwd=/session location=mine)",
                    _ => "",
                };
                format!("a, {owner}: cwd=/saved location=one{mine}")
            })
            .collect();
        assert_eq!(editor.description(), lines.join("\n"));
        assert!(editor.writes.is_empty());
    }
}

#[test]
fn a_conflict_still_writes_edits_that_another_client_already_applied() {
    let plugins = |a: &str, b: &str| section("plugins", vec![location("a", a), location("b", b)]);
    // What the clients hold when the draft is submitted.
    let partly = [plugins("mine", "one"), plugins("mine", "one")];
    let own_client = [plugins("mine", "mine"), plugins("one", "one")];
    for (clients, destination) in [
        (&partly, SESSION),
        (&partly, PERMANENT),
        (&own_client, SESSION),
        (&own_client, PERMANENT),
    ] {
        let opened = plugins("one", "one");
        let mut editor = Editor::advanced(snapshot(opened.clone()), "plugins");
        for entry in ["entry:0", "entry:1"] {
            let list = editor.view.clone();
            editor.choose(entry);
            edit(&mut editor, json!({"prop:location": "mine"}));
            editor.back(&list);
        }
        editor.choose("review");
        let [first, second] = clients.clone();
        editor.state = layers(first, second, opened.clone());
        editor.state.revision = "fresh".into();
        editor.apply(destination);
        let edit = editor.written().clone();
        assert_eq!(edit.revision, "fresh");
        let drafted = [plugins("mine", "mine")];
        assert_eq!(editor.state.clients["1"], drafted);
        assert_eq!(editor.state.clients["2"], drafted);
        let saved = if destination == PERMANENT {
            drafted
        } else {
            [opened]
        };
        assert_eq!(editor.state.saved, saved);
    }
}

#[test]
fn a_conflict_names_the_entry_that_a_nested_removal_puts_back() {
    let entry = |nested: Vec<Node>| Node {
        children: nested,
        ..location("a", "one")
    };
    let cwd = || node("cwd", vec![json!("/one")], vec![]);
    let opened = section("plugins", vec![entry(vec![cwd()]), location("b", "one")]);
    for destination in [SESSION, PERMANENT] {
        let mut editor = Editor::advanced(refreshed(opened.clone()), "plugins");
        let list = editor.view.clone();
        editor.choose_all(&["entry:0", "entry:0", "remove"]);
        editor.approve();
        editor.back(&list);
        editor.choose("entry:1");
        edit(&mut editor, json!({"prop:location": "mine"}));
        editor.choose("review");
        // Another client removes the entry around the nested value from client 1.
        let shorter = section("plugins", vec![location("b", "one")]);
        editor.state = layers(shorter, opened.clone(), opened.clone());
        editor.state.revision = "newer".into();
        editor.apply(destination);
        assert_eq!(editor.description(), "a, client 1: not set");
        editor.approve();
        editor.written();
        let mut layers: Vec<_> = editor.state.clients.values().collect();
        if destination == PERMANENT {
            layers.push(&editor.state.saved);
        }
        for nodes in layers {
            let found = |name: &str| nodes[0].children.iter().find(|child| child.name == name);
            assert_eq!(found("a"), Some(&entry(vec![])));
            assert_eq!(found("b"), Some(&location("b", "mine")));
        }
    }
}

#[test]
fn reapplied_sections_keep_entries_that_another_client_added() {
    let tabs = |entries: &[(&str, &str)]| {
        let entries = entries.iter().map(|(name, value)| location(name, value));
        section("overlay_tab_plugins", entries.collect())
    };
    for (destination, newer) in [
        (SESSION, false),
        (SESSION, true),
        (PERMANENT, false),
        (PERMANENT, true),
    ] {
        let state = snapshot(tabs(&[("a", "1"), ("b", "1")]));
        let mut editor = Editor::advanced(state, "overlay_tab_plugins");
        editor.choose("entry:0");
        edit(&mut editor, json!({"prop:location": "mine"}));
        editor.choose("review");
        let theirs = if newer { "theirs" } else { "1" };
        let fresh = snapshot(tabs(&[("a", theirs), ("b", "1"), ("c", "1")]));
        editor.state = fresh;
        editor.state.revision = "fresh".into();
        editor.apply(destination);
        if newer {
            assert!(editor.writes.is_empty());
            let description = editor.description();
            assert!(description.contains("a, client 1"), "{description}");
            editor.approve();
        }
        assert_eq!(editor.written().revision, "fresh");
        let names = |nodes: &[Node]| {
            let children = nodes[0].children.iter();
            children
                .map(|node| (node.name.clone(), node.properties["location"].clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(&editor.state.clients["1"]),
            [("a", "mine"), ("b", "1"), ("c", "1")]
                .map(|(name, value)| (name.to_owned(), json!(value)))
        );
    }
}

/// A plugin alias with a nested working directory.
fn alias(location: &str, cwd: &str) -> Node {
    Node {
        children: vec![node("cwd", vec![json!(cwd)], vec![])],
        ..self::location("a", location)
    }
}

/// Change the working directory of the only alias to `/new` and open the review.
fn edit_alias(editor: &mut Editor) {
    editor.choose_all(&["entry:0", "entry:0"]);
    edit(editor, json!({"arg:0": "/new"}));
    editor.choose("review");
}

#[test]
fn a_value_that_the_host_respells_is_saved_without_a_question() {
    let plugins = |cwd: &str| section("plugins", vec![alias("x", cwd)]);
    let respell: fn(&mut Node) = |section| {
        let cwd = &mut section.children[0].children[0].arguments[0];
        if cwd == "/new" {
            *cwd = json!("/NEW");
        }
    };
    for (destination, theirs) in [(SESSION, "/old"), (PERMANENT, "/old"), (PERMANENT, "/else")] {
        let state = layers(plugins("/old"), plugins(theirs), plugins("/old"));
        let mut editor = Editor::advanced(state, "plugins");
        editor.respell = respell;
        edit_alias(&mut editor);
        editor.apply(destination);
        editor.returned();
        // The second request shows how the host stores the draft.
        assert_eq!(editor.previews.len(), 2);
        let form = &editor.previews[1];
        assert_eq!(form.destination, Destination::Session);
        assert_eq!(form.patches, [set(&["plugins"], Some(plugins("/new")))]);
        assert_eq!(
            editor.written().patches,
            [set(
                &["plugins", "a", "cwd"],
                Some(node("cwd", vec![json!("/new")], vec![]))
            )]
        );
        assert_eq!(editor.state.clients["2"], [plugins("/NEW")]);
    }
}

#[test]
fn an_edit_that_the_host_refuses_is_tried_as_a_whole_entry_and_section() {
    let plugins = |cwd: &str| section("plugins", vec![alias("x", cwd)]);
    let state = layers(plugins("/old"), plugins("/old"), plugins("/old"));
    let open = |refusals: &[&str]| {
        let mut editor = Editor::advanced(state.clone(), "plugins");
        edit_alias(&mut editor);
        editor.refusals = refusals.iter().map(|&text| text.to_owned()).collect();
        editor
    };
    for (refusals, path) in [
        (&["1"][..], &["plugins", "a"][..]),
        (&["1", "2"], &["plugins"]),
    ] {
        let mut editor = open(refusals);
        editor.apply(PERMANENT);
        editor.returned();
        assert_eq!(editor.written().patches[0].path, path);
        assert_eq!(editor.state.saved, [plugins("/new")]);
    }
    let mut editor = open(&["1", "2", "3"]);
    let form = editor.view.clone();
    let error = editor.try_write(PERMANENT, json!({}));
    assert_eq!(error.unwrap_err(), "3");
    assert_eq!(editor.view, form);
    assert!(editor.writes.is_empty());
}

#[test]
fn a_long_replacement_fits_without_clipping() {
    let long = "x".repeat(5_000);
    let entry = Replacement {
        layer: Layer::Saved,
        path: vec!["plugins".into(), "alias".into()],
        current: vec![location("alias", &long)],
        effective: None,
        section: false,
    };
    assert!(replaced_value(&entry).ends_with(&long));
}

#[test]
fn a_form_next_to_a_draft_leaves_the_draft_alone() {
    let plugins = |a: &str, b: &str| section("plugins", vec![location("a", a), location("b", b)]);
    let mut editor = Editor::open(snapshot(plugins("yinz:link", "yinz:link")), "plugins");
    let page = editor.view.clone();
    editor.choose_all(&["advanced", "entry:0"]);
    edit(&mut editor, json!({"prop:location": "yinz:web"}));
    editor.back(&page);
    editor.choose("plugin:b");
    editor.submit(json!({"name": "b", "location": "yinz:strider", "folder": "", "options": ""}));
    editor.written();
    assert_eq!(editor.label("status:unsaved"), "Unsaved changes: 1");
    editor.writes.clear();
    editor.choose_all(&["advanced", "review"]);
    assert!(editor
        .description()
        .starts_with("~ a: location=yinz:link → location=yinz:web\n\n"));
    editor.apply(SESSION);
    editor.written();
    assert_eq!(
        editor.state.clients["1"],
        [plugins("yinz:web", "yinz:strider")]
    );
}

#[test]
fn oversized_replacement_reviews_refuse_the_write() {
    let plugins = |value: &str| {
        let children = (0..30).map(|index| location(&format!("p{index:02}"), value));
        section("plugins", children.collect())
    };
    let long = "*".repeat(5_000);
    let mut state = layers(plugins("one"), plugins(&long), plugins("one"));
    state.overrides = vec![set(&["plugins", "p00"], Some(location("p00", "one")))];
    let mut editor = Editor::open(state, "plugins");
    editor.choose("undo-all");
    editor.preview = Some(layers(plugins("one"), plugins("one"), plugins("one")));
    let error = editor.try_submit(json!({})).unwrap_err();
    assert!(error.contains("Apply smaller changes"), "{error}");
    assert!(editor.writes.is_empty());
}
