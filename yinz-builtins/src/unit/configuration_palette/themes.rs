//! The pages for custom themes.

use super::*;

fn rgb(name: &str, color: [u8; 3]) -> Node {
    node(name, color.map(|channel| json!(channel)).into(), vec![])
}

fn style(name: &str, base: [u8; 3]) -> Node {
    let mut colors = vec![
        rgb("base", base),
        node("background", vec![json!(0)], vec![]),
    ];
    colors.extend((0..4).map(|index| rgb(&format!("emphasis_{index}"), [index, 0, 0])));
    section(name, colors)
}

fn theme(name: &str, base: [u8; 3]) -> Node {
    section(
        name,
        vec![
            style("text_unselected", base),
            style("frame_selected", base),
            section(
                "multiplayer_user_colors",
                (1..=10)
                    .map(|user| rgb(&format!("player_{user}"), [user, 0, 0]))
                    .collect(),
            ),
        ],
    )
}

fn themes(themes: Vec<Node>) -> ConfigurationSnapshot {
    let nodes = vec![
        node("theme", vec![json!("mine")], vec![]),
        section("themes", themes),
    ];
    let mut state = refreshed(nodes[1].clone());
    state.saved = nodes.clone();
    for client in state.clients.values_mut() {
        *client = nodes.clone();
    }
    state
}

fn two() -> ConfigurationSnapshot {
    themes(vec![theme("other", [1, 2, 3]), theme("mine", [255, 0, 16])])
}

/// The part of a theme in a layer.
fn part<'a>(nodes: &'a [Node], theme: &str, part: &str) -> Option<&'a Node> {
    let child = |node: &'a Node, name: &str| node.children.iter().find(|node| node.name == name);
    child(child(&nodes[1], theme)?, part)
}

/// What a form holds, for a submit that changes some of it.
fn values(editor: &Editor, changed: &[(&str, &str)]) -> Value {
    let fields = editor.view["fields"].as_array().unwrap().iter();
    let fields = fields.map(|field| {
        let id = field["id"].as_str().unwrap();
        let changed = changed.iter().find(|(name, _)| *name == id);
        let value = changed.map_or(field["initialValue"].as_str().unwrap(), |(_, value)| value);
        (id.to_owned(), json!(value))
    });
    Value::Object(fields.collect())
}

#[test]
fn a_theme_opens_with_its_colors() {
    let mut editor = Editor::open(two(), "themes");
    // The theme in use comes first.
    assert_eq!(editor.table(), [["mine", "Theme", ""], ["other", "", ""]]);
    editor.choose("theme:mine");
    assert_eq!(editor.title(), "Theme colors / mine");
    let table = editor.table();
    // The bright colors have a row once the theme has terminal colors.
    assert_eq!(table.len(), 17);
    assert_eq!(table[0][..2], ["Text", "#ff0010 0 #000000 +3"]);
    assert_eq!(table[1][..2], ["Selected text", "Not set"]);
    editor.search("");
    editor.choose("text_unselected");
    // One inspection for the names and one for the colors, even after a refresh and activation.
    let inspections = editor
        .script
        .iter()
        .filter(|(command, _)| command.get("InspectConfiguration").is_some());
    assert_eq!(inspections.count(), 2);
    assert_eq!(editor.title(), "Theme colors / mine / Text");
    assert_eq!(editor.field("base")["label"], "Main color");
    assert_eq!(editor.field("base")["initialValue"], "#ff0010");
    assert_eq!(editor.field("background")["initialValue"], "0");
    // A search opens the same page.
    let editor = Editor::find(two(), "other", "themes:0:other");
    assert_eq!(editor.title(), "Theme colors / other");
}

#[test]
fn opening_a_color_rechecks_the_theme_after_another_edit() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose("theme:mine");
    assert_eq!(editor.table()[0][1], "#ff0010 0 #000000 +3");
    editor.state = themes(vec![theme("mine", [1, 2, 3])]);
    editor.state.revision.push('+');
    editor.choose("text_unselected");
    assert_eq!(editor.field("base")["initialValue"], "#010203");
}

/// Without a chosen theme Yinz looks for one with this name.
#[test]
fn a_theme_called_default_is_in_use_when_none_is_chosen() {
    let mut state = themes(vec![
        theme("other", [1, 2, 3]),
        theme("default", [255, 0, 16]),
    ]);
    let table = |state: &ConfigurationSnapshot| Editor::open(state.clone(), "themes").table();
    assert_eq!(table(&state)[1], ["default", "", ""]);
    for client in state.clients.values_mut() {
        client.retain(|node| node.name != "theme");
    }
    assert_eq!(table(&state)[0], ["default", "Theme", ""]);
}

#[test]
fn colors_are_checked_and_written_part_by_part() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["theme:mine", "text_unselected"]);
    for (typed, message) in [
        ("blue", r#"Main color: "blue" is not a color"#),
        ("#12345", r##"Main color: "#12345" is not a color"##),
        ("256", r#"Main color: "256" is not a color"#),
        ("1 2", r#"Main color: "1 2" is not a color"#),
        ("", "Main color is required"),
    ] {
        let typed = values(&editor, &[("base", typed)]);
        assert_eq!(editor.try_submit(typed).unwrap_err(), message);
    }
    let same = values(&editor, &[]);
    editor.submit(same);
    editor.unchanged();
    editor.choose("text_unselected");
    let typed = [
        ("base", "#0f8"),
        ("background", "238"),
        ("emphasis_0", "1, 2, 3"),
        ("emphasis_1", "#ABCDEF"),
    ];
    let typed = values(&editor, &typed);
    editor.submit(typed);
    assert_eq!(editor.notice(), "Text of mine changed (this session)");
    let edit = editor.written().clone();
    assert_eq!(edit.destination, Destination::Session);
    assert_eq!(edit.patches[0].path, ["themes", "mine", "text_unselected"]);
    let mut expected = style("text_unselected", [0, 255, 136]);
    expected.children[1].arguments = vec![json!(238)];
    expected.children[2] = rgb("emphasis_0", [1, 2, 3]);
    expected.children[3] = rgb("emphasis_1", [171, 205, 239]);
    assert_eq!(edit.patches[0].node, Some(expected));
    // The list of parts is on screen again, with the new colors.
    assert_eq!(editor.title(), "Theme colors / mine");
    assert_eq!(editor.table()[0][1], "#00ff88 238 #010203 +3");

    editor.writes.clear();
    editor.choose("text_unselected");
    let typed = values(&editor, &[("base", "7")]);
    editor.write(PERMANENT, typed);
    assert_eq!(editor.notice(), "Text of mine changed (saved)");
    editor.written();
    let saved = part(&editor.state.saved, "mine", "text_unselected").unwrap();
    assert_eq!(saved.children[0].arguments, [json!(7)]);
}

#[test]
fn a_part_that_a_theme_can_leave_out_goes_as_a_whole() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["theme:mine", "pane_surround"]);
    assert!(editor
        .description()
        .ends_with("Leave the color empty if the theme should not set it."));
    editor.submit(json!({"color": "#102030"}));
    editor.written();
    let surround = part(&editor.state.clients["1"], "mine", "pane_surround");
    assert_eq!(surround, Some(&rgb("pane_surround", [16, 32, 48])));
    editor.writes.clear();
    editor.choose("pane_surround");
    editor.submit(json!({"color": ""}));
    assert_eq!(
        editor.written().patches,
        [set(&["themes", "mine", "pane_surround"], None)]
    );

    // The host takes all terminal colors or none, so the bright ones start as copies.
    editor.writes.clear();
    editor.choose("terminal");
    let typed = values(&editor, &[("foreground", "7")]);
    let error = editor.try_submit(typed).unwrap_err();
    assert_eq!(error, r#"Text: "7" is not a color"#);
    let typed = values(&editor, &[("foreground", "#fff")]);
    let error = editor.try_submit(typed).unwrap_err();
    assert_eq!(error, "Background is required");
    let ids: Vec<_> = editor.view["fields"].as_array().unwrap().clone();
    let all: Vec<_> = ids
        .iter()
        .map(|field| (field["id"].as_str().unwrap(), "#010101"))
        .collect();
    let typed = values(&editor, &all);
    editor.submit(typed);
    let terminal = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(terminal.children.len(), 18);
    editor.writes.clear();
    editor.choose("terminal_bright");
    assert_eq!(editor.field("bright_red")["label"], "Red");
    let typed = values(&editor, &[("bright_red", "#ff0000")]);
    editor.submit(typed);
    let edit = editor.written();
    assert_eq!(edit.patches[0].path, ["themes", "mine", "terminal"]);
    assert_eq!(edit.patches[0].node.as_ref().unwrap().children.len(), 18);
}

#[test]
fn a_new_theme_starts_as_a_copy() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose("add");
    assert_eq!(
        editor.title(),
        "Theme colors / choose a theme to start from"
    );
    editor.choose("theme:other");
    assert_eq!(editor.title(), "Theme colors / add a copy of other");
    let error = editor.try_submit(json!({"name": ""})).unwrap_err();
    assert_eq!(error, "Name is required");
    editor.submit(json!({"name": "mine"}));
    assert_eq!(
        editor.question(),
        "The theme mine exists. Replace its colors?"
    );
    editor.esc();
    assert!(editor.writes.is_empty());
    editor.write(PERMANENT, json!({"name": "new"}));
    assert_eq!(editor.notice(), "Theme new added (saved)");
    let edit = editor.writes[0].clone();
    assert_eq!(edit.destination, Destination::Permanent);
    assert_eq!(
        edit.patches,
        [set(&["themes", "new"], Some(theme("new", [1, 2, 3])))]
    );
    // Its page opens over the list of themes.
    assert_eq!(editor.title(), "Theme colors / new");
    editor.esc();
    assert_eq!(editor.title(), "Theme colors");
    assert_eq!(editor.table()[1], ["new", "", "Saved"]);
}

#[test]
fn a_theme_that_changed_meanwhile_is_asked_about() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["theme:mine", "text_unselected"]);
    // Another part does not matter.
    let mut fresh = two();
    for nodes in fresh.clients.values_mut().chain([&mut fresh.saved]) {
        nodes[1].children[1].children[1] = style("frame_selected", [9, 9, 9]);
    }
    fresh.revision = "newer".into();
    let typed = values(&editor, &[("base", "#000001")]);
    let form = editor.view.clone();
    editor.state = fresh.clone();
    editor.submit(typed.clone());
    assert_eq!(editor.written().revision, "newer");
    let kept = part(&editor.state.clients["1"], "mine", "frame_selected");
    assert_eq!(kept, Some(&style("frame_selected", [9, 9, 9])));

    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["theme:mine", "text_unselected"]);
    assert_eq!(editor.view["fields"], form["fields"]);
    for nodes in fresh.clients.values_mut().chain([&mut fresh.saved]) {
        nodes[1].children[1].children[0] = style("text_unselected", [8, 8, 8]);
    }
    editor.state = fresh;
    editor.submit(typed);
    assert_eq!(
        editor.question(),
        "Text of mine changed meanwhile. Replace the new colors?"
    );
    assert_eq!(
        editor.description(),
        "Now: #080808 0 #000000 +3\nYours: #000001 0 #000000 +3"
    );
    assert!(editor.writes.is_empty());
    editor.approve();
    editor.written();
}

#[test]
fn changes_to_a_theme_are_taken_back() {
    let mut state = two();
    let changed = style("text_unselected", [5, 5, 5]);
    state.overrides = vec![set(&["themes", "mine", "text_unselected"], Some(changed))];
    state.managed = vec![["themes", "other"].map(str::to_owned).into()];
    let mut editor = Editor::open(state.clone(), "themes");
    assert_eq!(
        editor.table(),
        [["mine", "Theme", "Session"], ["other", "", "Saved"]]
    );
    editor.choose_all(&["theme:mine", "frame_selected"]);
    assert!(!editor.offers("undo"));
    editor.esc();
    editor.choose("text_unselected");
    editor.act("undo", json!({}));
    assert_eq!(editor.notice(), "Text of mine (session change undone)");
    assert_eq!(
        editor.written().reset,
        [["themes", "mine", "text_unselected"]]
    );

    let mut editor = Editor::open(state, "themes");
    editor.file = vec![section("themes", vec![theme("other", [7, 7, 7])])];
    editor.choose("theme:other");
    // Only the whole theme can drop a change to the whole theme.
    editor.choose("text_unselected");
    assert!(!editor.offers("forget"));
    editor.esc();
    assert_eq!(editor.label("forget"), "Forget saved changes…");
    editor.choose("forget");
    assert_eq!(editor.question(), "Forget saved changes to other?");
    editor.approve();
    let edit = editor.written();
    assert_eq!(edit.reset, [["themes", "other"]]);
    assert_eq!(edit.destination, Destination::Permanent);
    assert_eq!(editor.title(), "Theme colors / other");
}

fn saved_theme(editor: &Editor, name: &str) -> Option<Node> {
    let mut nodes = editor.state.saved.iter();
    let themes = nodes.find(|node| node.name == "themes")?;
    themes
        .children
        .iter()
        .find(|node| node.name == name)
        .cloned()
}

/// Add a copy of `other` that only the session has. Its page is on screen.
fn session_theme(name: &str) -> Editor {
    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["add", "theme:other"]);
    editor.submit(json!({ "name": name }));
    assert_eq!(
        editor.notice(),
        format!("Theme {name} added (this session)")
    );
    editor.writes.clear();
    editor
}

#[test]
fn a_theme_that_these_pages_added_is_removed_and_not_reset() {
    let help = "Deletes this theme and all its colors.";
    for (saved, id, place) in [(false, "undo", "this session"), (true, "forget", "saved")] {
        let mut editor = session_theme("new");
        if saved {
            editor.choose("keep");
            editor.apply(PERMANENT);
            editor.writes.clear();
        }
        assert!(editor.offers(id));
        assert_eq!(editor.label(id), "Remove theme…");
        assert_eq!(editor.found.last().unwrap()["description"], help);
        editor.choose(id);
        assert_eq!(editor.question(), "Remove the theme new?");
        assert_eq!(editor.description(), help);
        assert_eq!(editor.view["submitLabel"], "Remove theme");
        editor.approve();
        assert_eq!(editor.notice(), format!("Theme new removed ({place})"));
        assert_eq!(editor.written().reset, [["themes", "new"]]);
        // Its page has nothing to show any more.
        assert_eq!(editor.title(), "Theme colors");
        assert!(!editor.offers("theme:new"));
        assert!(saved_theme(&editor, "new").is_none());
    }

    let mut editor = session_theme("new");
    let nodes = editor.state.clients.get_mut("1").unwrap();
    nodes[0].arguments = vec![json!("new")];
    editor.state.revision.push('+');
    editor.found.clear();
    editor.choose("undo");
    assert_eq!(
        editor.description(),
        format!("{help}\nIt is in use as Theme. Yinz then falls back to another theme.")
    );
}

#[test]
fn session_theme_reset_previews_the_live_base_and_retries_refusals() {
    let mut editor = session_theme("new");
    editor.session_base = Some(editor.state.saved.clone());
    let disk = theme("new", [7, 7, 7]);
    editor.state.saved[1].children.push(disk.clone());
    editor.state.revision.push('+');
    editor.refusals = ["Missing plugin".into(), "Missing plugin".into()].into();
    editor.search("");
    assert_eq!(
        editor.label("undo"),
        "Undo session changes · Retry theme preview…"
    );
    let undo = editor.handle("undo");
    assert!(editor.execute(&undo, None).is_err());
    assert!(editor.writes.is_empty());
    editor.search("");
    assert_eq!(editor.label("undo"), "Remove theme…");
    editor.choose("undo");
    assert_eq!(editor.question(), "Remove the theme new?");
    assert!(editor.description().contains("saved theme stays on disk"));
    editor.refusals.push_back("Missing plugin".into());
    assert!(editor.try_submit(json!({})).is_err());
    assert!(editor.writes.is_empty());
    editor.approve();
    assert_eq!(editor.written().destination, Destination::Session);
    assert_eq!(saved_theme(&editor, "new"), Some(disk));
    assert_eq!(editor.title(), "Theme colors");
    assert!(!editor.offers("theme:new"));
}

#[test]
fn session_theme_reset_renews_consent_when_only_one_client_loses_the_theme() {
    let mut editor = session_theme("new");
    let mut preview = editor.state.clone();
    preview.clients.get_mut("2").unwrap()[1]
        .children
        .retain(|node| node.name != "new");
    editor.look();
    editor.preview = Some(preview);
    editor.choose("undo");
    assert!(editor.description().contains("some clients"));
    editor.approve();
    assert!(editor.writes.is_empty());
    assert_eq!(editor.question(), "Remove the theme new?");
    assert_eq!(
        editor.description(),
        "Deletes this theme and all its colors."
    );
    editor.esc();
    assert_eq!(editor.title(), "Theme colors / new");
    assert!(editor.writes.is_empty());
}

#[test]
fn the_themes_of_the_session_are_saved_with_every_color() {
    // The inspection of the list has only the names of the themes.
    let mut editor = session_theme("new");
    editor.esc();
    editor.choose_all(&["theme:mine", "text_unselected"]);
    let typed = values(&editor, &[("base", "#010101")]);
    editor.submit(typed);
    editor.esc();
    editor.writes.clear();
    let session = editor.state.clients["1"][1].clone();
    editor.choose("keep");
    assert_eq!(editor.title(), "Theme colors / save session changes");
    assert_eq!(
        editor.description(),
        "~ mine / Text: #ff0010 0 #000000 +3 → #010101 0 #000000 +3\n+ new"
    );
    editor.apply(PERMANENT);
    assert_eq!(editor.notice(), "Theme colors (saved)");
    assert_eq!(editor.written().patches.len(), 2);
    assert_eq!(editor.state.saved[1], session);
    assert!(!editor.offers("keep"));

    // The page of one theme saves only that one.
    let mut editor = session_theme("new");
    editor.choose("keep");
    assert_eq!(editor.title(), "Theme colors / new / save session changes");
    editor.apply(PERMANENT);
    assert_eq!(editor.notice(), "new (saved)");
    assert_eq!(saved_theme(&editor, "new"), Some(theme("new", [1, 2, 3])));

    // What the session gets meanwhile has to be on the page first.
    let mut editor = session_theme("new");
    editor.choose("keep");
    let other = style("frame_selected", [3, 3, 3]);
    let nodes = editor.state.clients.get_mut("1").unwrap();
    nodes[1].children[2].children[1] = other;
    nodes[1].children.retain(|theme| theme.name != "new");
    let state = &mut editor.state;
    state
        .overrides
        .push(set(&["themes", "mine", "frame_selected"], None));
    state.revision.push('+');
    editor.apply(PERMANENT);
    assert!(editor.writes.is_empty());
    assert!(editor
        .description()
        .starts_with("The session changed meanwhile."));
}

/// A session can also have replaced a saved theme. The host ends that change only if the whole
/// theme is saved.
#[test]
fn a_theme_that_the_session_replaced_is_saved_as_a_whole() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["add", "theme:other"]);
    editor.submit(json!({"name": "mine"}));
    editor.approve();
    editor.writes.clear();
    editor.choose("keep");
    assert_eq!(
        editor.description(),
        "~ mine / Text: #ff0010 0 #000000 +3 → #010203 0 #000000 +3\n\
         ~ mine / Focused pane frame: #ff0010 → #010203"
    );
    editor.apply(PERMANENT);
    assert_eq!(editor.notice(), "mine (saved)");
    let copy = theme("mine", [1, 2, 3]);
    assert_eq!(
        editor.written().patches,
        [set(&["themes", "mine"], Some(copy.clone()))]
    );
    assert_eq!(saved_theme(&editor, "mine"), Some(copy));
    for id in ["keep", "undo"] {
        assert!(!editor.offers(id), "{id}");
    }
}

/// The colors of one theme take the host a while.
#[test]
fn a_save_looks_at_each_theme_once() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose("theme:mine");
    for part in ["text_unselected", "frame_selected"] {
        editor.choose(part);
        let typed = values(&editor, &[("base", "#010101")]);
        editor.submit(typed);
    }
    editor.choose("keep");
    editor.writes.clear();
    editor.apply(PERMANENT);
    assert_eq!(editor.written().patches.len(), 2);
    let commands = editor.script.iter().map(|(command, _)| command).rev();
    let after = commands.take_while(|command| command.get("EditConfiguration").is_none());
    let looks = after.filter(|command| command.get("InspectConfiguration").is_some());
    assert_eq!(looks.count(), 1);
}

#[test]
fn one_part_of_an_unsaved_theme_is_saved_with_the_others() {
    let mut editor = session_theme("new");
    editor.choose("frame_selected");
    let typed = values(&editor, &[("base", "#ff0000")]);
    editor.write(PERMANENT, typed);
    assert_eq!(editor.notice(), "Theme new saved");
    let mut expected = theme("new", [1, 2, 3]);
    expected.children[1].children[0] = rgb("base", [255, 0, 0]);
    assert_eq!(
        editor.written().patches,
        [set(&["themes", "new"], Some(expected.clone()))]
    );
    assert_eq!(saved_theme(&editor, "new"), Some(expected));
    assert_eq!(editor.title(), "Theme colors / new");
}

#[test]
fn a_part_that_the_session_left_out_is_saved_as_left_out() {
    let mut state = two();
    let surround = rgb("pane_surround", [16, 32, 48]);
    for nodes in state.clients.values_mut().chain([&mut state.saved]) {
        nodes[1].children[1].children.push(surround.clone());
    }
    let mut editor = Editor::open(state, "themes");
    editor.choose_all(&["theme:mine", "pane_surround"]);
    editor.submit(json!({"color": ""}));
    editor.writes.clear();
    editor.choose("pane_surround");
    assert_eq!(editor.field("color")["initialValue"], "");
    editor.write(PERMANENT, json!({"color": ""}));
    assert_eq!(
        editor.notice(),
        "Space around panes of mine changed (saved)"
    );
    let edit = editor.written();
    assert_eq!(
        edit.patches,
        [set(&["themes", "mine", "pane_surround"], None)]
    );
    assert!(edit.reset.is_empty());
    assert_eq!(part(&editor.state.saved, "mine", "pane_surround"), None);
    assert_eq!(
        part(&editor.state.clients["1"], "mine", "pane_surround"),
        None
    );
}

/// Yinz draws frames with these colors only. The host still wants the others.
#[test]
fn frames_have_only_the_colors_that_yinz_uses() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose_all(&["theme:mine", "frame_selected"]);
    assert_eq!(editor.view["fields"].as_array().unwrap().len(), 1);
    editor.submit(json!({"base": "#010203"}));
    let kept = style("frame_selected", [1, 2, 3]);
    assert_eq!(editor.written().patches[0].node, Some(kept));

    editor.writes.clear();
    editor.choose("frame_highlight");
    let fields = editor.view["fields"].as_array().unwrap().iter();
    let labels: Vec<_> = fields.map(|field| field["label"].clone()).collect();
    assert_eq!(labels, ["Main color", "1st accent", "2nd accent"]);
    editor.esc();
    editor.choose("frame_unselected");
    editor.write(PERMANENT, json!({"base": "#ff0000"}));
    assert_eq!(editor.notice(), "Pane frames of mine changed (saved)");
    let red = |name: &str| rgb(name, [255, 0, 0]);
    let names = [
        "base",
        "emphasis_0",
        "emphasis_1",
        "emphasis_2",
        "emphasis_3",
    ];
    let expected = section("frame_unselected", names.map(red).into());
    assert_eq!(editor.written().patches[0].node, Some(expected));
    editor.choose("frame_unselected");
    editor.submit(json!({"base": ""}));
    assert_eq!(
        part(&editor.state.clients["1"], "mine", "frame_unselected"),
        None
    );
}

#[test]
fn a_page_uses_its_theme() {
    let mut state = two();
    let names = ["mine", "other"].map(str::to_owned);
    state.catalog = vec![ConfigurationSetting {
        kind: "theme".into(),
        choices: names.into(),
        ..setting("theme")
    }];
    let mut editor = Editor::open(state.clone(), "themes");
    editor.choose("theme:mine");
    assert!(!editor.offers("use"));
    assert_eq!(editor.description(), "");
    editor.esc();
    editor.choose("theme:other");
    let page = editor.view.clone();
    assert_eq!(editor.look()[0], "use");
    assert_eq!(editor.label("use"), "Use this theme…");
    editor.choose("use");
    assert_eq!(editor.field("value")["initialValue"], "other");
    editor.submit(json!({"value": "other"}));
    assert_eq!(
        editor.written().patches,
        [set(
            &["theme"],
            Some(node("theme", vec![json!("other")], vec![]))
        )]
    );
    assert_eq!(editor.view, page);
    assert!(!editor.offers("use"));

    // A pair decides before it.
    for nodes in state.clients.values_mut() {
        nodes.extend(
            ["theme_dark", "theme_light"].map(|name| node(name, vec![json!("mine")], vec![])),
        );
    }
    let mut editor = Editor::open(state, "themes");
    editor.choose("theme:other");
    editor.look();
    let help = "Your dark and light themes take priority over it.";
    assert_eq!(editor.found[0]["description"], help);
}

/// The next session would not find a theme that was never saved.
#[test]
fn a_theme_of_the_session_is_saved_with_the_setting_that_names_it() {
    let catalog = |state: &mut ConfigurationSnapshot| {
        let settings = ["theme", "theme_dark", "theme_light"].map(|name| ConfigurationSetting {
            kind: "theme".into(),
            ..setting(name)
        });
        state.catalog = settings.into();
    };
    let new = theme("new", [1, 2, 3]);
    for name in ["theme", "theme_dark", "theme_light"] {
        let mut editor = session_theme("new");
        catalog(&mut editor.state);
        let mut editor = Editor::open(editor.state, name);
        // The session needs only the name.
        editor.submit(json!({"value": "new"}));
        assert_eq!(editor.written().patches.len(), 1);
        assert_eq!(saved_theme(&editor, "new"), None);

        for value in ["new", "other"] {
            let mut editor = Editor::open(editor.state.clone(), name);
            assert_eq!(editor.field("value")["initialValue"], "new");
            editor.write(PERMANENT, json!({"value": value}));
            let label = name.replace('_', " ");
            let node = Some(node(name, vec![json!(value)], vec![]));
            let mut expected = vec![set(&[name], node)];
            let mut notice = format!("{label}: {value} (saved)");
            if value == "new" {
                expected.push(set(&["themes", "new"], Some(new.clone())));
                notice.push_str(". The theme new is saved too.");
            }
            assert_eq!(editor.notice(), notice);
            assert_eq!(editor.written().patches, expected);
            let saved = saved_theme(&editor, "new");
            assert_eq!(saved, (value == "new").then(|| new.clone()));
            assert_eq!(
                saved_theme(&editor, "mine"),
                saved_theme(&session_theme("new"), "mine")
            );

            // Then there is nothing left to save.
            editor.writes.clear();
            let mut editor = Editor::open(editor.state, name);
            editor.write(PERMANENT, json!({"value": value}));
            editor.unchanged();
        }
    }

    // An older Yinz saved only the name.
    let mut editor = session_theme("new");
    catalog(&mut editor.state);
    let name = |nodes: &mut Vec<Node>| nodes[0].arguments = vec![json!("new")];
    let state = &mut editor.state;
    state
        .clients
        .values_mut()
        .chain([&mut state.saved])
        .for_each(name);
    let mut editor = Editor::open(editor.state, "theme");
    editor.write(PERMANENT, json!({"value": "new"}));
    assert_eq!(
        editor.written().patches,
        [set(&["themes", "new"], Some(new))]
    );
}

/// The row on the list deletes themes too, and one of them can be in use.
#[test]
fn the_question_before_a_reset_names_the_themes_that_it_deletes() {
    let mut state = two();
    for nodes in state.clients.values_mut().chain([&mut state.saved]) {
        nodes[1].children.push(theme("new", [1, 2, 3]));
    }
    state.managed = ["mine", "new"]
        .map(|name| vec!["themes".into(), name.into()])
        .into();
    let mut editor = Editor::open(state.clone(), "themes");
    editor.file = vec![section("themes", vec![theme("new", [7, 7, 7])])];
    editor.choose("forget-all");
    assert_eq!(editor.question(), "Forget saved changes to Theme colors?");
    assert_eq!(
        editor.description(),
        "Deletes these themes and all their colors: other, mine\n\
         mine is in use as Theme\n\
         Brings back the earlier colors of: new"
    );
    editor.approve();
    assert_eq!(editor.written().reset, [["themes"]]);

    let mut editor = Editor::open(state, "themes");
    editor.file = vec![section(
        "themes",
        vec![theme("new", [7, 7, 7]), theme("other", [1, 2, 3])],
    )];
    editor.choose("forget-all");
    let first = "Deletes the theme mine and all its colors\nmine is in use as Theme\n";
    assert!(editor.description().starts_with(first), "{}", editor.view);
}

#[test]
fn a_save_says_that_another_file_still_decides_a_part() {
    let mut editor = Editor::open(two(), "themes");
    let old = style("text_unselected", [255, 0, 16]);
    editor.later = vec![set(&["themes", "mine", "text_unselected"], Some(old))];
    editor.choose_all(&["theme:mine", "text_unselected"]);
    let typed = values(&editor, &[("base", "#000001")]);
    editor.write(PERMANENT, typed);
    assert_eq!(
        editor.notice(),
        "Text of mine changed (saved). Another configuration file still decides it."
    );
}

/// Yinz comes with hundreds of themes, which are not the user's.
#[test]
fn the_configuration_list_counts_only_changed_themes() {
    let value = |state: &ConfigurationSnapshot| {
        let mut editor = Editor::start(state.clone());
        editor.search("theme colors");
        let row = editor
            .found
            .iter()
            .find(|row| row["id"] == "themes")
            .unwrap();
        row["cells"][1].clone()
    };
    let mut state = two();
    assert_eq!(value(&state), "");
    let part = ["themes", "mine", "text_unselected"];
    state.managed = vec![part.map(str::to_owned).into()];
    state.overrides = vec![set(&["themes", "mine", "frame_selected"], None)];
    assert_eq!(value(&state), "1 changed");
    state
        .managed
        .push(["themes", "new"].map(str::to_owned).into());
    assert_eq!(value(&state), "2 changed");
}

#[test]
fn a_base_is_chosen_by_name_only() {
    let mut editor = Editor::open(two(), "themes");
    editor.choose("add");
    assert_eq!(editor.view["columns"].as_array().unwrap().len(), 1);
    assert_eq!(editor.table(), [["mine"], ["other"]]);
}

#[test]
fn a_vanished_copy_base_is_checked_before_naming_and_again_on_submit() {
    for before_selection in [true, false] {
        let mut editor = Editor::open(two(), "themes");
        editor.choose("add");
        let base = editor.handle("theme:other");
        if !before_selection {
            editor.execute(&base, None).unwrap();
        }
        editor.state.clients.get_mut("1").unwrap()[1]
            .children
            .remove(0);
        editor.state.revision.push('+');
        let error = if before_selection {
            let error = editor.execute(&base, None).unwrap_err();
            assert_eq!(
                editor.title(),
                "Theme colors / choose a theme to start from"
            );
            error
        } else {
            editor.try_submit(json!({"name": "copy"})).unwrap_err()
        };
        assert!(error.contains("other is gone"), "{error}");
        assert!(editor.writes.is_empty());
    }
}

#[test]
fn a_vanished_theme_cannot_open_a_setting_or_color_form() {
    let mut state = two();
    state.catalog = vec![ConfigurationSetting {
        kind: "theme".into(),
        ..setting("theme")
    }];
    let mut editor = Editor::open(state, "themes");
    editor.choose("theme:other");
    let actions = [editor.handle("use"), editor.handle("text_unselected")];
    editor.state.clients.get_mut("1").unwrap()[1]
        .children
        .remove(0);
    editor.state.revision.push('+');
    for action in actions {
        let error = editor.execute(&action, None).unwrap_err();
        assert!(
            error.contains("other is gone") && error.contains("theme list"),
            "{error}"
        );
    }
    assert!(editor.writes.is_empty());
}

#[test]
fn a_refused_theme_preview_never_promises_a_reset_or_allows_a_write() {
    let mut state = two();
    state.managed = vec![vec!["themes".into(), "other".into()]];
    let mut editor = Editor::open(state, "themes");
    let theme = editor.handle("theme:other");
    editor.refusals = ["Missing plugin".into(), "Missing plugin".into()].into();
    editor.execute(&theme, None).unwrap();
    let rows = editor.view["actions"].as_array().unwrap();
    let retry = rows
        .iter()
        .find(|row| row["id"] == "forget")
        .unwrap()
        .clone();
    assert_eq!(
        retry["label"],
        "Forget saved changes · Retry theme preview…"
    );
    assert!(editor.execute(&retry["handle"], None).is_err());
    assert!(editor.writes.is_empty());
    editor.execute(&retry["handle"], None).unwrap();
    assert_eq!(editor.question(), "Remove the theme other?");
    assert!(editor.description().contains("all its colors"));
    editor.refusals.push_back("Missing plugin".into());
    assert!(editor.try_submit(json!({})).is_err());
    assert!(editor.writes.is_empty());
    editor.approve();
    assert_eq!(editor.written().reset, [["themes", "other"]]);
}

#[test]
fn refused_theme_previews_keep_both_reset_destinations_searchable() {
    let mut state = two();
    state.managed = vec![vec!["themes".into(), "other".into()]];
    let changed = style("text_unselected", [5, 5, 5]);
    for layer in state.clients.values_mut() {
        layer[1].children[0].children[0] = changed.clone();
    }
    state.overrides = vec![set(&["themes", "other", "text_unselected"], Some(changed))];

    for (id, action, destination, question) in [
        (
            "undo",
            "Undo session changes",
            Destination::Session,
            "Undo session changes to other?",
        ),
        (
            "forget",
            "Forget saved changes",
            Destination::Permanent,
            "Remove the theme other?",
        ),
    ] {
        let mut editor = Editor::open(state.clone(), "themes");
        let theme = editor.handle("theme:other");
        editor.refusals = ["Missing plugin".into(), "Missing plugin".into()].into();
        editor.execute(&theme, None).unwrap();
        assert_eq!(editor.search("retry"), ["undo", "forget"]);
        assert_eq!(editor.label(id), format!("{action} · Retry theme preview…"));
        assert_eq!(editor.search(id), [id]);
        assert_eq!(editor.search(action), [id]);
        editor.choose(id);
        assert_eq!(editor.question(), question);
        assert!(editor.writes.is_empty());
        editor.approve();
        assert_eq!(editor.written().destination, destination);
        assert_eq!(editor.written().reset, [["themes", "other"]]);
    }
}

#[test]
fn changed_theme_removal_and_usage_require_new_confirmation() {
    let mut state = two();
    state.managed = vec![vec!["themes".into(), "other".into()]];
    let mut editor = Editor::open(state, "themes");
    editor.file = vec![section("themes", vec![theme("other", [7, 7, 7])])];
    editor.choose_all(&["theme:other", "forget"]);
    assert_eq!(editor.question(), "Forget saved changes to other?");
    editor.file.clear();
    editor.approve();
    assert!(editor.writes.is_empty());
    assert_eq!(editor.question(), "Remove the theme other?");
    assert!(editor.description().contains("all its colors"));
    editor.state.clients.get_mut("2").unwrap()[0].arguments = vec![json!("other")];
    editor.state.revision.push('+');
    editor.approve();
    assert!(editor.writes.is_empty());
    assert!(editor.description().contains("falls back"));
    editor.esc();
    assert_eq!(editor.title(), "Theme colors / other");
    assert!(editor.writes.is_empty());
    editor.choose("forget");
    assert!(editor.description().contains("falls back"));
    editor.approve();
    assert_eq!(editor.written().reset, [["themes", "other"]]);
}

#[test]
fn matching_saved_colors_clear_the_theme_save_offer_on_refresh() {
    let mut editor = session_theme("new");
    assert!(editor.offers("keep"));
    editor.state.saved[1].children.push(theme("new", [1, 2, 3]));
    editor.state.revision.push('+');
    editor.search("");
    assert!(!editor.offers("keep"));
}
