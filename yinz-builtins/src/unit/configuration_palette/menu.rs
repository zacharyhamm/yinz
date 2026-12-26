//! The pages for the right-click menu.

use super::super::text;
use super::*;

fn item(label: &str, action: &str) -> Node {
    node(label, vec![], vec![leaf(action)])
}

fn menu(items: Vec<Node>) -> ConfigurationSnapshot {
    let mut state = refreshed(section("context_menu", items));
    state.actions = ["Copy", "Quit", "MoveFocus"].map(leaf).into();
    state
}

/// The session's items as `label: actions`.
fn items(editor: &Editor) -> Vec<String> {
    let items = editor.state.clients["1"][0].children.iter();
    let items = items.map(|item| match &item.children[..] {
        [] => item.name.clone(),
        actions => {
            let actions: Vec<_> = actions.iter().map(|action| action.name.as_str()).collect();
            format!("{}: {}", item.name, actions.join("+"))
        },
    });
    items.collect()
}

#[test]
fn the_page_says_when_the_menu_is_not_the_users_own_yet() {
    let shipped = shipped();
    let mut editor = Editor::open(menu(shipped.clone()), "context_menu");
    assert_eq!(
        editor.label("status:shipped"),
        "This is the menu that comes with Yinz. You have not changed it yet."
    );
    let table = editor.table();
    assert_eq!(table[0], ["Copy", "Copy"]);
    assert_eq!(table[1], ["────────────", ""]);
    editor.choose_all(&["item:2", "remove"]);
    assert_eq!(editor.title(), "Remove Split right?");
    editor.apply(SESSION);
    editor.written();
    assert_eq!(items(&editor).len(), 7);
    assert!(!editor.offers("status:shipped"));

    // An item with the same label can still be the user's own.
    let mut changed = [shipped.clone(), shipped.clone(), shipped];
    changed[0][0].children = vec![leaf("Quit")];
    let shortcut = ("shortcut".to_owned(), json!("Alt c"));
    changed[1][0].properties.extend([shortcut]);
    changed[2][2].children[0].arguments = vec![json!("left")];
    for items in changed {
        let mut editor = Editor::open(menu(items), "context_menu");
        assert!(!editor.offers("status:shipped"));
    }
}

/// The menu that comes with Yinz, as the host reports it.
fn shipped() -> Vec<Node> {
    let split = |label: &str, side: &str| {
        let pane = node("NewPane", vec![json!(side)], vec![]);
        node(label, vec![], vec![pane])
    };
    vec![
        item("Copy", "Copy"),
        leaf("separator"),
        split("Split right", "right"),
        split("Split down", "down"),
        item("Fullscreen", "ToggleFocusFullscreen"),
        leaf("separator"),
        item("Move to new tab", "BreakPane"),
        item("Close pane", "CloseFocus"),
    ]
}

#[test]
fn a_new_item_takes_an_action_and_a_label() {
    let mut editor = Editor::open(
        menu(vec![item("Copy", "Copy"), leaf("separator")]),
        "context_menu",
    );
    editor.choose("add");
    assert_eq!(editor.title(), "Context menu / choose an action");
    editor.choose("action:MoveFocus");
    assert_eq!(editor.title(), "Context menu / add menu item");
    assert_eq!(
        editor.description(),
        "Move focus: Focus the next pane in a direction."
    );
    assert_eq!(editor.field("label")["initialValue"], "");
    assert_eq!(
        editor.field("place")["options"],
        json!(["First", "2. After Copy", "3. After the line"])
    );
    // A new item goes last until the user says otherwise.
    assert_eq!(editor.field("place")["initialValue"], "3. After the line");
    let typed = |label: &str, side: &str, place: &str| json!({"label": label, "shortcut": "Alt left", "value:0": side, "place": place});
    for (label, side, message) in [
        (" ", "Left", "Label is required"),
        (
            "separator",
            "Left",
            "Label cannot be separator. Yinz draws a line for that one.",
        ),
        ("Go left", "Choose…", "Direction is required"),
    ] {
        let error = editor.try_submit(typed(label, side, "First")).unwrap_err();
        assert_eq!(error, message);
    }
    editor.submit(typed("Go left", "Left", "2. After Copy"));
    assert_eq!(editor.notice(), "Go left: Move focus: left (this session)");
    editor.written();
    assert_eq!(
        items(&editor),
        ["Copy: Copy", "Go left: MoveFocus", "separator"]
    );
    let added = &editor.state.clients["1"][0].children[1];
    assert_eq!(added.properties["shortcut"], "Alt left");
    assert_eq!(added.children[0].arguments, [json!("left")]);
    // The page shows the new item.
    assert_eq!(editor.table()[1], ["Go left", "Move focus: left"]);

    editor.writes.clear();
    editor.choose("add-line");
    editor.write(PERMANENT, json!({"place": "First"}));
    // The file gets the whole menu, so also the item that only the session has.
    assert_eq!(
        editor.description(),
        "Go left, saved configuration: not set"
    );
    editor.approve();
    assert_eq!(editor.notice(), "Separator (saved)");
    assert_eq!(items(&editor)[0], "separator");
    assert_eq!(editor.state.saved, editor.state.clients["1"]);
}

#[test]
fn an_item_changes_its_label_action_and_place() {
    let state = || {
        menu(vec![
            item("One", "Copy"),
            item("Two", "Quit"),
            item("Three", "Copy"),
        ])
    };
    let mut editor = Editor::open(state(), "context_menu");
    editor.choose("item:1");
    assert_eq!(editor.title(), "Context menu / Two");
    assert_eq!(editor.field("label")["initialValue"], "Two");
    assert_eq!(editor.field("place")["initialValue"], "2. After One");
    let now = json!({"label": "Two", "shortcut": "", "place": "2. After One"});
    editor.submit(now.clone());
    editor.unchanged();
    editor.choose("item:1");
    editor.submit(json!({"label": "Two", "shortcut": "", "place": "3. After Three"}));
    assert_eq!(items(&editor), ["One: Copy", "Three: Copy", "Two: Quit"]);

    // The action changes on its own page, and what the user typed stays.
    let mut editor = Editor::open(state(), "context_menu");
    editor.choose("item:1");
    editor.act(
        "action",
        json!({"label": "Left", "shortcut": "x", "place": "First"}),
    );
    editor.choose("action:MoveFocus");
    assert_eq!(editor.field("label")["initialValue"], "Left");
    assert_eq!(editor.field("shortcut")["initialValue"], "x");
    let values = json!({"label": "Left", "shortcut": "x", "value:0": "Left", "place": "First"});
    editor.submit(values);
    editor.written();
    assert_eq!(
        items(&editor),
        ["Left: MoveFocus", "One: Copy", "Three: Copy"]
    );
}

#[test]
fn a_new_action_keeps_the_place_and_the_page_repeats_no_name() {
    let state = menu(vec![
        item("Copy", "Copy"),
        item("Leave", "Quit"),
        item("Three", "Copy"),
    ]);
    let mut editor = Editor::open(state, "context_menu");
    editor.choose("item:0");
    // The title and the label field have the name already.
    let copy = text::action("Copy").unwrap();
    assert_eq!(editor.description(), copy.help);
    assert!(!editor.offers("advanced"));
    editor.act(
        "action",
        json!({"label": "Copy", "shortcut": "", "place": "3. After Three"}),
    );
    editor.choose("action:Quit");
    assert_eq!(editor.field("place")["initialValue"], "3. After Three");
    let quit = text::action("Quit").unwrap();
    assert_eq!(editor.description(), format!("Quit: {}", quit.help));
    editor.submit(json!({"label": "Copy", "shortcut": "", "place": "3. After Three"}));
    editor.written();
    assert_eq!(items(&editor), ["Leave: Quit", "Three: Copy", "Copy: Quit"]);
}

#[test]
fn an_item_with_several_actions_leads_to_the_advanced_editor() {
    let both = node("Both", vec![], vec![leaf("Copy"), leaf("Quit")]);
    let mut editor = Editor::open(menu(vec![both]), "context_menu");
    editor.choose("item:0");
    assert_eq!(
        editor.description(),
        "The item runs these actions in order:\n1. Copy\n2. Quit"
    );
    editor.choose("advanced");
    assert_eq!(editor.title(), "Context menu / advanced / Both");
    editor.choose_all(&["entry:0", "down"]);
    editor.choose("review");
    assert_eq!(editor.description(), "~ Both, new order: Quit, Copy");
    editor.apply(SESSION);
    editor.written();
    assert_eq!(items(&editor), ["Both: Quit+Copy"]);
}

#[test]
fn repeated_items_change_one_at_a_time() {
    let state = menu(vec![
        leaf("separator"),
        item("Copy", "Copy"),
        leaf("separator"),
    ]);
    let mut editor = Editor::open(state, "context_menu");
    editor.choose("item:2");
    assert_eq!(editor.title(), "Context menu / separator");
    editor.submit(json!({"place": "2. After the line"}));
    editor.written();
    assert_eq!(items(&editor), ["separator", "separator", "Copy: Copy"]);
}

#[test]
fn a_menu_that_changed_meanwhile_keeps_the_new_items_or_asks() {
    let state = || menu(vec![item("One", "Copy"), item("Two", "Quit")]);
    let mut editor = Editor::open(state(), "context_menu");
    editor.choose("item:0");
    editor.state = menu(vec![
        item("One", "Copy"),
        item("Two", "Quit"),
        item("Three", "Copy"),
    ]);
    editor.state.revision = "newer".into();
    editor.submit(json!({"label": "One", "shortcut": "x", "place": "First"}));
    editor.written();
    assert_eq!(items(&editor), ["One: Copy", "Two: Quit", "Three: Copy"]);
    let changed = &editor.state.clients["2"][0].children[0];
    assert_eq!(changed.properties["shortcut"], "x");

    let mut editor = Editor::open(state(), "context_menu");
    editor.choose("item:0");
    editor.state = menu(vec![item("One", "MoveFocus"), item("Two", "Quit")]);
    editor.state.revision = "newer".into();
    editor.submit(json!({"label": "Uno", "shortcut": "", "place": "First"}));
    assert_eq!(
        editor.question(),
        "Someone else changed these values. Replace them with yours?"
    );
    assert!(editor.writes.is_empty());
    editor.approve();
    editor.written();
    assert_eq!(items(&editor), ["Uno: Copy", "Two: Quit"]);
}
