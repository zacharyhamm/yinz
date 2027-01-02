use super::super::{
    search::{Query, Searched},
    text,
};
use super::*;
use yinz_plugin_sdk::types::configuration::{
    AGENTS, APPEARANCE, CATEGORIES, CLIPBOARD, KEYBOARD, MOUSE, NOTIFICATIONS, OTHER, PANES,
    PLUGINS, SESSIONS, SHELL, WEB, WINDOW_BEHAVIOR, WINDOW_LOOK, WINDOW_TEXT,
};

/// Labels, values and the rest of each row on screen.
fn rows(editor: &Editor) -> Vec<Vec<&str>> {
    let cells = |row: &'_ Value| row["cells"].as_array().cloned().unwrap_or_default();
    assert!(editor
        .found
        .iter()
        .all(|row| cells(row).len() == 4 || row["status"] == true));
    let rows = editor
        .found
        .iter()
        .filter_map(|row| row["cells"].as_array());
    rows.map(|cells| cells.iter().map(|cell| cell.as_str().unwrap()).collect())
        .collect()
}

fn catalog(entries: &[(&str, &str, &str, &str)]) -> Vec<ConfigurationSetting> {
    let entries = entries.iter().map(|(name, label, category, help)| {
        let mut setting = setting(name);
        setting.label = (*label).into();
        setting.category = (*category).into();
        setting.help = (*help).into();
        setting.default = "Enabled".into();
        setting
    });
    entries.collect()
}

fn keys() -> Node {
    let mut focus = binding(&["Alt Left"], &["MoveFocus"]);
    focus.children[0].arguments = vec![json!("left")];
    section(
        "keybinds",
        vec![
            section(
                "normal",
                vec![
                    focus,
                    binding(&["Alt l"], &["NextSwapLayout"]),
                    binding(&["Alt f"], &["ToggleFloatingPanes"]),
                    binding(&["Ctrl a", "Ctrl b"], &["Quit", "Copy"]),
                ],
            ),
            section("locked", vec![binding(&["Alt f"], &["Copy"])]),
        ],
    )
}

/// A configuration with something in several categories.
fn full() -> ConfigurationSnapshot {
    let mut state = snapshot(keys());
    state.catalog = catalog(&[
        (
            "mouse_mode",
            "Mouse support",
            MOUSE,
            "Click to focus panes.",
        ),
        (
            "focus_follows_mouse",
            "Focus follows mouse",
            MOUSE,
            "Focus the pane below it.",
        ),
        (
            "copy_command",
            "Copy command",
            CLIPBOARD,
            "Program that gets copied text.",
        ),
        (
            "pane_frames",
            "Pane frames",
            PANES,
            "Borders and titles around panes.",
        ),
        ("odd_one", "Odd one", OTHER, "Rarely needed."),
        (
            "plugins.new-agent.name",
            "Agent name",
            PLUGINS,
            "Name of a new agent.",
        ),
        (
            "plugins.missing.name",
            "Missing name",
            PLUGINS,
            "Option of no plugin.",
        ),
        ("agent_theme", "Agent colors", AGENTS, "Colors of agents."),
    ]);
    for (index, alias) in [(5, "new-agent"), (6, "missing")] {
        state.catalog[index].path = ["plugins", alias, "name"].map(String::from).into();
    }
    let mut agent = location("new-agent", "yinz:new-agent");
    agent.children = vec![node("secret", vec![json!("hunter2")], vec![])];
    let more = [
        section("plugins", vec![agent]),
        section(
            "env",
            vec![node("MY_*PATH*", vec![json!("secret")], vec![])],
        ),
        section(
            "hooks",
            vec![node("agent_exit", vec![json!("exit")], vec![])],
        ),
        section("context_menu", vec![leaf("separator"), leaf("separator")]),
        section("themes", vec![leaf("custom")]),
    ];
    for node in more {
        state.sections.push(node.name.clone());
        state.saved.push(node.clone());
        state.clients.get_mut("1").unwrap().push(node);
    }
    state
}

#[test]
fn home_lists_the_categories_and_counts_their_changes() {
    let mut state = full();
    state
        .clients
        .get_mut("1")
        .unwrap()
        .push(mouse(json!(false)));
    state.overrides = vec![
        set(&["mouse_mode"], Some(mouse(json!(false)))),
        set(&["context_menu"], Some(leaf("context_menu"))),
    ];
    state.managed = vec![["hooks", "agent_exit"].map(String::from).into()];
    let mut editor = Editor::start(state);
    let headers = editor.view["columns"].as_array().unwrap().iter();
    let headers: Vec<_> = headers.map(|column| &column["header"]).collect();
    assert_eq!(headers, ["Name", "Value", "Set by", "What it does"]);
    let ids = editor.search("");
    // A category without anything to show has no row.
    let shown = [
        APPEARANCE, MOUSE, PANES, CLIPBOARD, SHELL, AGENTS, PLUGINS, KEYBOARD,
    ];
    let expected = CATEGORIES.iter().filter(|(name, _)| shown.contains(name));
    let ids_expected: Vec<_> = expected
        .clone()
        .map(|(name, _)| format!("category:{name}"))
        .collect();
    assert_eq!(ids, ids_expected);
    let expected: Vec<_> = expected
        .map(|(name, contains)| {
            let changed = match *name {
                MOUSE => "2 changed",
                PLUGINS => "1 changed",
                _ => "",
            };
            vec![*name, changed, "", *contains]
        })
        .collect();
    assert_eq!(rows(&editor), expected);
}

#[test]
fn the_name_of_a_category_finds_its_page_first() {
    let mut editor = Editor::start(full());
    let found = editor.search("Mou");
    assert_eq!(found[..2], ["category:Mouse", "mouse_mode"]);
    let cells = editor.table()[0].clone();
    assert_eq!(cells[0], MOUSE);
    assert_ne!(cells[3], "");
    editor.choose("category:Mouse");
    // The category is not a part of itself.
    assert_eq!(editor.search("Mou")[0], "mouse_mode");

    // A setting with exactly this name comes before it.
    let mut state = full();
    state.catalog[0].label = "Mouse".into();
    let mut editor = Editor::start(state);
    assert_eq!(
        editor.search("mouse")[..2],
        ["mouse_mode", "category:Mouse"]
    );
}

#[test]
fn a_category_lists_its_settings_and_sections_with_their_state() {
    let mut state = full();
    state
        .saved
        .push(node("focus_follows_mouse", vec![json!(true)], vec![]));
    let clients = state.clients.get_mut("1").unwrap();
    clients.push(node("focus_follows_mouse", vec![json!(true)], vec![]));
    clients.push(mouse(json!(false)));
    state.overrides = vec![set(&["mouse_mode"], Some(mouse(json!(false))))];
    let mut editor = Editor::start(state);
    editor.choose(&format!("category:{MOUSE}"));
    assert_eq!(editor.view["title"], "Configuration \\/ Mouse");
    assert_eq!(editor.description(), "");
    assert_eq!(editor.view["columns"][0]["header"], "Setting");
    let list = editor.view.clone();
    editor.search("");
    assert_eq!(
        rows(&editor),
        [
            [
                "Mouse support",
                "Disabled",
                "Session",
                "Click to focus panes."
            ],
            // A file repeats the default, as the shipped one does.
            [
                "Focus follows mouse",
                "Enabled",
                "Default",
                "Focus the pane below it."
            ],
            [
                "Context menu",
                "2 entries",
                "",
                "Items of the right-click menu in a pane, in order."
            ],
        ]
    );
    // Search stays in the category and finds what a section holds.
    assert_eq!(
        editor.search("separator"),
        ["context_menu:0:separator", "context_menu:1:separator"]
    );
    assert_eq!(editor.view, list);
    editor.search("");
    editor.choose("mouse_mode");
    assert_eq!(editor.view["title"], "Mouse support");

    let mut editor = Editor::start(full());
    editor.choose(&format!("category:{KEYBOARD}"));
    assert_eq!(editor.search(""), ["keybinds"]);
    assert_eq!(rows(&editor)[0][1], "5 bindings");
    editor.choose("keybinds");
    // A binding of two keys counts for each.
    let modes = editor.table();
    assert_eq!([&modes[0][0], &modes[0][2]], ["Normal", "5"]);
    assert_eq!([&modes[1][0], &modes[1][2]], ["Locked", "1"]);

    // An event without a plugin does not count.
    let hook = |name: &str, plugin: &str| node(name, vec![json!(plugin)], vec![]);
    for (plugin, shown) in [("exit", "1 event"), ("", "None")] {
        let hooks = vec![hook("agent_exit", plugin), hook("agent_start", "")];
        let mut editor = Editor::start(snapshot(section("hooks", hooks)));
        editor.choose(&format!("category:{PLUGINS}"));
        assert_eq!(editor.table()[0][1], shown);
    }
}

#[test]
fn a_category_without_a_match_shows_those_of_all_settings() {
    let mut editor = Editor::start(full());
    editor.choose(&format!("category:{MOUSE}"));
    let found = editor.search("copy command");
    assert_eq!(found, ["status:elsewhere", "copy_command"]);
    let status = &editor.found[0];
    assert_eq!(status["label"], "Nothing in Mouse. From all settings:");
    assert_eq!(status["status"], true);
    editor.choose("copy_command");
    assert_eq!(editor.title(), "Copy command");
    editor.esc();
    assert_eq!(editor.search("nothing like it"), [""; 0]);

    // The two lines around them count as rows too.
    let entries = (0..300).map(|index| location(&format!("p{index}"), "x"));
    let mut state = full();
    let plugins = section("plugins", entries.collect());
    *state.clients.get_mut("1").unwrap() = vec![plugins];
    let mut editor = Editor::start(state);
    editor.choose(&format!("category:{MOUSE}"));
    assert_eq!(editor.search("plugin").len(), RESULTS);
}

#[test]
fn settings_and_sections_come_before_entries_and_bindings() {
    let mut state = full();
    state.catalog.extend(catalog(&[
        ("theme", "Theme", APPEARANCE, "Colors of Yinz."),
        ("theme_dark", "Dark theme", APPEARANCE, "Used in dark mode."),
    ]));
    let theme = |name: &str| section(name, vec![leaf("base")]);
    let themes = section("themes", vec![theme("dark"), theme("theme one")]);
    for nodes in [&mut state.saved, state.clients.get_mut("1").unwrap()] {
        nodes.retain(|node| node.name != "themes");
        nodes.push(themes.clone());
        nodes.push(node("theme_dark", vec![json!("dark")], vec![]));
    }
    let mut editor = Editor::start(state);
    let (dark, one) = ("themes:0:dark", "themes:1:theme one");
    // `Theme: ` in front of a name is what it is, and not the start of its name.
    let settings = ["theme", "themes", "category:Appearance", "theme_dark"];
    let found = editor.search("theme");
    assert_eq!(found[..5], [&settings[..], &[one]].concat());
    assert_eq!(found.last().unwrap(), dark);
    assert_eq!(editor.search("dark")[..2], ["theme_dark", dark]);
    assert_eq!(editor.search("theme: dark")[0], dark);
    // A theme says where it is used, and not what themes are.
    let help = |editor: &mut Editor, name: &str| {
        let rows = editor.table();
        let row = rows.iter().find(|row| row[0] == name).unwrap();
        row[3].clone()
    };
    editor.search("theme");
    assert_eq!(help(&mut editor, "Theme: dark"), "In use as Dark theme.");
    assert_eq!(help(&mut editor, "Theme: theme one"), "");
}

#[test]
fn a_hook_has_the_same_value_as_on_its_page() {
    let hook = |name: &str, plugin: &str| node(name, vec![json!(plugin)], vec![]);
    let hooks = vec![hook("agent_exit", "yinz:link"), hook("agent_start", "")];
    let mut editor = Editor::start(snapshot(section("hooks", hooks)));
    editor.search("hook");
    let found = editor.table();
    let value = |id: &str| found.iter().find(|row| row[0] == id).unwrap()[1].clone();
    let shown = [value("Hook: Agent exited"), value("Hook: Agent started")];
    editor.choose("hooks");
    let page = editor.table();
    assert_eq!(shown, [page[0][1].clone(), page[1][1].clone()]);
    assert_eq!(shown[1], "None");
}

#[test]
fn plugin_options_need_their_plugin_and_other_settings_a_value() {
    let mut editor = Editor::start(full());
    editor.choose(&format!("category:{PLUGINS}"));
    assert_eq!(
        editor.search(""),
        ["plugins", "hooks", "plugins.new-agent.name"]
    );
    let mut editor = Editor::start(full());
    let home = editor.view.clone();
    assert_eq!(editor.search("missing name"), [""; 0]);
    assert_eq!(editor.search("odd one"), ["odd_one"]);
    assert!(!editor.search("").contains(&format!("category:{OTHER}")));
    let odd = node("odd_one", vec![json!(false)], vec![]);
    editor.state.saved.push(odd.clone());
    editor.state.clients.get_mut("1").unwrap().push(odd);
    editor.state.revision.push('+');
    editor.back(&home);
    editor.choose(&format!("category:{OTHER}"));
    assert_eq!(editor.search(""), ["odd_one"]);
}

#[test]
fn search_finds_settings_sections_entries_and_bindings() {
    let mut editor = Editor::start(full());
    let floating = "keybinds:0:normal:2:bind:[\"Alt f\"]";
    let several = "keybinds:0:normal:3:bind:[\"Ctrl b\"]";
    let locked = "keybinds:1:locked:0:bind:[\"Alt f\"]";
    for (query, ids) in [
        // The label, then its start, its words, and the explanation last.
        ("mouse support", &["mouse_mode"][..]),
        ("Mouse Support…", &["mouse_mode"]),
        ("copy_command", &["copy_command"]),
        ("borders", &["pane_frames"]),
        ("clipboard", &["copy_command", "category:Copy and links"]),
        ("my_*path*", &["env:0:MY_*PATH*"]),
        ("hotkeys", &["keybinds"]),
        ("agent exited", &["hooks:0:agent_exit"]),
        ("nothing like it", &[]),
        // The names and labels of actions.
        ("togglefloating", &[floating]),
        ("floating panes", &[floating]),
        // Keys match as keys.
        ("Alt f", &[floating, locked]),
        ("alt+f", &[floating, locked]),
        ("keybinding normal: Alt f", &[floating]),
        ("Normal: Alt f", &[floating]),
        ("Ctrl+B", &[several]),
        ("alt l", &["keybinds:0:normal:1:bind:[\"Alt l\"]"]),
        ("alt left", &["keybinds:0:normal:0:bind:[\"Alt Left\"]"]),
        ("ctrl x", &[]),
        ("custom", &["themes:0:custom", "themes"]),
    ] {
        assert_eq!(editor.search(query), ids, "{query}");
    }
    assert_eq!(editor.search("keybindings")[0], "keybinds");
    assert_eq!(
        editor.search("mouse")[..2],
        ["category:Mouse", "mouse_mode"]
    );
    editor.search("floating panes");
    assert_eq!(
        rows(&editor),
        [[
            "Normal: Alt f",
            "Toggle floating panes",
            "",
            "Show or hide the floating panes of the tab. Opens one if there is none."
        ]]
    );
    editor.search("ctrl b");
    assert_eq!(rows(&editor)[0][..2], ["Normal: Ctrl b", "Quit, Copy"]);
}

#[test]
fn lists_do_not_show_values_that_can_be_secret() {
    let mut editor = Editor::start(full());
    for query in ["my_*path*", "new-agent", "plugin list", "environment"] {
        assert!(!editor.search(query).is_empty());
        let found = json!(editor.found).to_string();
        assert!(
            !found.contains("hunter2") && !found.contains("secret"),
            "{found}"
        );
    }
    editor.search("new-agent");
    let rows = rows(&editor);
    let plugin = rows.iter().find(|row| row[0] == "Plugin: new-agent");
    assert_eq!(plugin.unwrap()[1], "yinz:new-agent");
}

#[test]
fn matches_rank_by_label_then_name_then_text() {
    let query = Query::new("pane tab");
    let ranked = |label: &str, names: &[&str], keywords: &[&str], help: &str| {
        query.rank(&Searched::new(label, names, keywords, help))
    };
    let ranks = [
        ranked("Pane tab", &[], &[], ""),
        ranked("Other", &["pane_tab"], &[], ""),
        ranked("Pane tab bar", &[], &[], ""),
        ranked("Tab in a pane", &[], &[], ""),
        ranked("Subpane table", &[], &[], ""),
        ranked("Other", &["x_tab"], &["Panes"], ""),
        ranked("Other", &[], &["Panes"], "The tab."),
    ];
    let ranks: Vec<_> = ranks.map(Option::unwrap).into();
    assert!(ranks.is_sorted_by(|a, b| a < b), "{ranks:?}");
    assert_eq!(ranked("Pane", &[], &[], ""), None);
    // A short word only starts one.
    let query = Query::new("ui");
    let ranked = |label| query.rank(&Searched::new(label, &[], &[], ""));
    assert_eq!(ranked("Quit"), None);
    assert!(ranked("Simple UI").is_some());
    // Words that every request can have do not matter, except in a name that has them.
    let rank =
        |query: &str, label: &str| Query::new(query).rank(&Searched::new(label, &[], &[], ""));
    assert_eq!(rank("how to change the font", "Font"), Some(1));
    assert_eq!(rank("turn off the mouse", "Mouse support"), Some(2));
    assert_eq!(rank("Use the mouse", "Use the mouse"), Some(0));
    assert_eq!(rank("on", "On force close"), Some(2));
    assert_eq!(rank("set", "Mouse"), None);
}

#[test]
fn a_long_result_says_how_many_it_leaves_out() {
    let mut children: Vec<_> = (0..300)
        .map(|index| location(&format!("plugin{index}"), "x"))
        .collect();
    children[0].name = "a\tb\u{1b}[31m*".into();
    children[1].name = "\u{7}".into();
    children[2].name = "long".repeat(1000);
    let mut editor = Editor::start(snapshot(section("plugins", children)));
    let ids = editor.search("plugin");
    assert_eq!(ids.len(), RESULTS);
    let last = editor.found.last().unwrap().clone();
    // The category, the section and its 300 entries, all of which name the section.
    assert_eq!(last["label"], "Showing 99 of 302. Type more to narrow.");
    assert_eq!(last["status"], true);
    assert!(last["cells"].is_null());
    let home = editor.view.clone();
    editor.execute(&last["handle"], None).unwrap();
    assert!(editor.writes.is_empty());
    editor.back(&home);
    for query in ["plugin", "31m", "long"] {
        editor.search(query);
        for entry in &editor.found {
            let label = entry["label"].as_str().unwrap();
            assert!(!label.trim().is_empty() && !label.contains(char::is_control));
            assert!(label.chars().count() < 1000);
        }
    }
    assert_eq!(editor.search("plugin299"), ["plugins:299:plugin299"]);
    // Exactly as many as fit need no notice.
    let children = (0..RESULTS - 2).map(|index| location(&format!("p{index}"), "x"));
    let mut editor = Editor::start(snapshot(section("plugins", children.collect())));
    assert_eq!(editor.search("plugin").len(), RESULTS);
    assert!(editor.found.iter().all(|entry| entry["status"] != true));
}

#[test]
fn typing_and_browsing_reuse_one_inspection_until_the_revision_changes() {
    let mut editor = Editor::start(full());
    let inspections = |editor: &Editor| {
        let commands = editor.script.iter();
        commands
            .filter(|(command, _)| command.get("InspectConfiguration").is_some())
            .count()
    };
    let initial = &editor.view["actions"];
    assert!(initial
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == "category:Mouse"));
    editor.search("");
    assert_eq!(inspections(&editor), 1);
    let before_typing = editor.script.len();
    for query in ["m", "mo", "mouse"] {
        editor.search(query);
    }
    assert_eq!(inspections(&editor), 1);
    assert!(!editor.script[before_typing..]
        .iter()
        .any(|(command, _)| command == "GetConfigurationRevision"));
    editor.search("mouse");
    editor.choose("category:Mouse");
    assert_eq!(editor.view["actions"][0]["id"], "mouse_mode");
    editor.choose("mouse_mode");
    editor.esc();
    editor.esc();
    assert_eq!(inspections(&editor), 1);
    editor.state.revision.push('+');
    let setting = &mut editor.state.catalog[0];
    setting.label = "Mouse input".into();
    editor.search("mouse");
    assert_eq!(inspections(&editor), 2);
    assert_eq!(rows(&editor)[1][0], "Mouse input");
}

#[test]
fn positions_select_repeated_entries_and_refuse_a_changed_revision() {
    let keys =
        |mode: &str, action: &str| section(mode, vec![binding(&["Ctrl a", "Ctrl b"], &[action])]);
    let modes = vec![keys("normal", "Quit"), keys("locked", "Copy")];
    let state = snapshot(section("keybinds", modes));
    let second = "keybinds:1:locked:0:bind:[\"Ctrl b\"]";
    let editor = Editor::find(state, "ctrl b", second);
    assert_eq!(editor.title(), "Key bindings / Locked / Ctrl b");
    assert_eq!(editor.field("key")["initialValue"], "Ctrl b");
    assert!(editor.description().starts_with("Copy: "));

    let state = snapshot(section(
        "context_menu",
        vec![leaf("separator"), leaf("item"), leaf("separator")],
    ));
    let mut editor = Editor::start(state);
    editor.search("menu item");
    let last = editor.handle("context_menu:2:separator");
    editor.state.revision = "changed".into();
    let error = editor.execute(&last, None).unwrap_err();
    assert_eq!(
        error,
        "Configuration changed. Search again before selecting an entry."
    );
    // The host refreshes with the same text.
    editor.search("menu item");
    editor.choose_all(&["context_menu:2:separator", "remove"]);
    editor.apply(SESSION);
    assert_eq!(
        editor.written().patches,
        [set(
            &["context_menu"],
            Some(section(
                "context_menu",
                vec![leaf("separator"), leaf("item")]
            ))
        )]
    );
    // The page went back to the search that it was opened from.
    assert_eq!(editor.title(), "Configuration");
    assert_eq!(editor.query, "menu item");
}

/// Every sentence that a page shows. An explanation that follows from the page is not one.
fn sentences(editor: &mut Editor) -> Vec<String> {
    let mut found: Vec<_> = editor.description().lines().map(str::to_owned).collect();
    if editor.view["type"] == "actions" {
        editor.look();
        for row in &editor.found {
            found.push(row["description"].as_str().unwrap_or_default().to_owned());
        }
    } else {
        for field in editor.view["fields"].as_array().unwrap() {
            let help = field["options"]["help"].as_str().unwrap_or_default();
            found.push(help.trim_start_matches("Required. ").to_owned());
        }
    }
    found.retain(|text| !text.is_empty() && text != "Required.");
    found
}

#[test]
fn every_section_is_in_its_category_and_explains_itself_once() {
    let mut state = full();
    for section in &text::SECTIONS {
        if !state.sections.iter().any(|name| name == section.name) {
            let node = super::section(section.name, vec![]);
            state.sections.push(node.name.clone());
            state.saved.push(node.clone());
            state.clients.get_mut("1").unwrap().push(node);
        }
    }
    for section in &text::SECTIONS {
        let mut editor = Editor::start(state.clone());
        editor.choose(&format!("category:{}", section.category));
        editor.choose(section.name);
        assert_eq!(editor.title(), section.label);
        assert_eq!(editor.description(), section.help);
        let mut found = editor.search(section.label);
        found.extend(editor.search(""));
        assert_eq!(
            Editor::open(state.clone(), section.name).title(),
            section.label
        );
        // Every run repeats the earlier steps, so each page gets an opening of its own.
        for id in found {
            let mut editor = Editor::open(state.clone(), section.name);
            if id.starts_with("status:") || !editor.offers(&id) {
                continue;
            }
            editor.choose(&id);
            let mut shown = sentences(&mut editor);
            shown.sort();
            let all = shown.len();
            shown.dedup();
            assert_eq!(shown.len(), all, "{} {id}: {shown:?}", section.name);
            assert!(
                !shown.contains(&section.help.to_owned()),
                "{} {id}",
                section.name
            );
            let labels = json!([editor.view["fields"], editor.view["title"]]).to_string();
            for placeholder in ["file:/", "NAME", "Value 1", "new-plugin", "example.com"] {
                assert!(!labels.contains(placeholder), "{labels}");
            }
        }
    }
}

/// The settings that the host offers, read from its table. This crate cannot link it.
fn shipped_catalog() -> Vec<ConfigurationSetting> {
    let source = include_str!("../../../../yinz-config/src/editor/catalog.rs");
    let (_, table) = source.split_once("const CATALOG: ").unwrap();
    let (table, _) = table.split_once("\n];").unwrap();
    let categories = [
        ("APPEARANCE", APPEARANCE),
        ("KEYBOARD", KEYBOARD),
        ("MOUSE", MOUSE),
        ("PANES", PANES),
        ("CLIPBOARD", CLIPBOARD),
        ("NOTIFICATIONS", NOTIFICATIONS),
        ("SHELL", SHELL),
        ("SESSIONS", SESSIONS),
        ("AGENTS", AGENTS),
        ("PLUGINS", PLUGINS),
        ("WINDOW_TEXT", WINDOW_TEXT),
        ("WINDOW_LOOK", WINDOW_LOOK),
        ("WINDOW_BEHAVIOR", WINDOW_BEHAVIOR),
        ("WEB", WEB),
        ("OTHER", OTHER),
    ];
    let mut settings = vec![];
    for block in table.split("\n    (\n").skip(1) {
        let (category, entries) = block.trim_start().split_once(',').unwrap();
        let category = categories.iter().find(|(name, _)| *name == category);
        // Each entry starts a line at this depth, and its other lines are deeper.
        let entries = entries.replace("\n                ", " ");
        for line in entries.lines().filter(|line| line.contains('"')) {
            // A raw text holds quotes of its own.
            let (line, raw) = match line.split_once("r#\"") {
                Some((before, raw)) => (before, raw.split_once("\"#").map(|(help, _)| help)),
                None => (line, None),
            };
            let texts: Vec<_> = line.split('"').skip(1).step_by(2).collect();
            let help = raw.unwrap_or(texts[texts.len() - 1]);
            settings.extend(catalog(&[(texts[0], texts[1], category.unwrap().1, help)]));
            let path = texts[0].splitn(3, '.').map(str::to_owned).collect();
            settings.last_mut().unwrap().path = path;
        }
    }
    settings
}

/// The configuration that Yinz comes with, as far as search looks at it.
fn shipped() -> ConfigurationSnapshot {
    let mut state = full();
    state.catalog = shipped_catalog();
    assert!(state.catalog.len() > 130, "{}", state.catalog.len());
    let plugins = &text::PLUGINS_BUILT_IN;
    let plugins = plugins.iter().filter(|plugin| plugin.name != "shared-test");
    let plugins = plugins.map(|plugin| location(plugin.name, &format!("yinz:{}", plugin.name)));
    let hooks = text::HOOKS.iter().map(|hook| leaf(hook.name));
    let themes =
        (0..150).map(|index| leaf(&format!("{} {index}", ["dark", "blue", "tokyo"][index % 3])));
    let more = [
        section(
            "plugins",
            plugins
                .chain([location("filepicker", "yinz:strider")])
                .collect(),
        ),
        section("load_plugins", vec![leaf("yinz:link")]),
        section("hooks", hooks.collect()),
        section("overlay_tab_plugins", vec![]),
        section("plugin_text_sizes", vec![]),
        section("plugin_runners", vec![]),
        section("themes", themes.collect()),
    ];
    for node in more {
        let nodes = [&mut state.saved]
            .into_iter()
            .chain(state.clients.values_mut());
        for nodes in nodes {
            nodes.retain(|old| old.name != node.name);
            nodes.push(node.clone());
        }
        state.sections.retain(|name| *name != node.name);
        state.sections.push(node.name);
    }
    state
}

#[test]
fn other_words_belong_to_something_that_exists() {
    let state = shipped();
    let settings = state.catalog.iter().map(|setting| setting.name.as_str());
    let sections = text::SECTIONS.iter().map(|section| section.name);
    let categories = CATEGORIES.iter().map(|(name, _)| *name);
    let known: Vec<_> = settings.chain(sections).chain(categories).collect();
    for (name, _) in text::SYNONYMS {
        assert!(known.contains(name), "{name}");
        let named = text::SYNONYMS.iter().filter(|(other, _)| other == name);
        assert_eq!(named.count(), 1, "{name}");
    }
}

/// What a user types, and a page that must be among the first four results.
#[rustfmt::skip]
const WORDS: [(&str, &str); 108] = [
    ("theme", "theme"), ("theme", "themes"), ("dark mode", "theme_dark"), ("light", "theme_light"),
    ("color scheme", "theme"), ("colour", "themes"), ("colors", "category:Appearance"),
    ("transparency", "terminal.opacity"), ("transparency", "background_opacity"),
    ("opacity", "terminal.opacity"), ("glass", "terminal.blur"), ("borders", "pane_frames"),
    ("wallpaper", "terminal.background_image"),
    ("remote wallpaper", "terminal.remote_background_images"),
    ("rounded", "ui.rounded_corners"), ("screen saver", "screensaver"),
    ("logo", "disable_splash_screen"), ("welcome", "disable_splash_screen"),
    ("turn off animations", "pane_animations"),
    ("images", "support_kitty_graphics_protocol"), ("nerd font", "simplified_ui"),
    ("icons", "simplified_ui"), ("contrast", "terminal.minimum_contrast"),

    ("how to change the font", "terminal.font"), ("fonts", "terminal.font"),
    ("text size", "terminal.font_size"), ("zoom", "terminal.font_size"),
    ("bold", "terminal.font_bold"), ("line spacing", "terminal.line_height"),
    ("letter spacing", "terminal.cell_width"), ("margin", "terminal.padding"),
    ("cursor", "terminal.cursor_style"), ("blink", "terminal.cursor_blink"),
    ("title", "terminal.title_font"), ("window size", "terminal.startup_mode"),
    ("fullscreen", "category:Window behavior"), ("startup", "default_layout"),
    ("option key", "terminal.macos_option_as_alt"), ("latency", "terminal.predictive_echo"),
    ("ssh", "terminal.remote_transport"), ("remote", "terminal.remote_transport"),

    ("keybindings", "keybinds"), ("shortcuts", "keybinds"), ("hotkey", "keybinds"),
    ("remap", "keybinds"), ("change key", "keybinds"), ("leader", "keybinds"),
    ("quit", "keybinds:0:normal:3:bind:[\"Ctrl a\"]"), ("locked mode", "keybinds:1:locked"),
    ("escape", "locked_escape_timeout_ms"), ("mode", "default_mode"),

    ("disable mouse", "mouse_mode"), ("click", "mouse_mode"), ("hover", "mouse_hover_effects"),
    ("right click", "context_menu"), ("menu", "context_menu"), ("tips", "mouse_hover_tips"),
    ("scroll", "category:Panes and tabs"), ("scroll speed", "terminal.scroll_animation_duration"),
    ("inertia", "terminal.scroll_momentum"), ("history", "scroll_buffer_size"), ("scrollback", "scroll_buffer_size"),
    ("vim", "scrollback_editor"), ("tabs", "category:Panes and tabs"), ("stack", "stacked_resize"),
    ("resize", "mouse_scroll_resize"), ("copy", "copy_on_select"), ("copy", "copy_command"),
    ("paste", "terminal.middle_click_paste"), ("clipboard", "copy_clipboard"),
    ("osc 52", "copy_clipboard"), ("url", "osc8_hyperlinks"), ("links", "osc8_hyperlinks"),
    ("double click", "word_separators"),

    ("notifications", "notification_position"), ("alerts", "notification_position"),
    ("sounds", "visual_bell"), ("beep", "visual_bell"), ("bell", "visual_bell"),
    ("zsh", "default_shell"), ("shell", "default_shell"), ("working directory", "default_cwd"),
    ("env", "env"), ("variables", "env"), ("layout", "auto_layout"), ("autosave", "session_serialization"),
    ("restore", "session_serialization"), ("detach", "category:Sessions"),
    ("share", "mirror_session"), ("exit", "on_force_close"), ("nested", "nested_session_handling"),

    ("agents", "category:Agents"), ("claude", "agent_theme_mapping"),
    ("ai", "plugins.agent-service.model"), ("api key", "plugins.agent-service.api_key_env"),
    ("summaries", "plugins.agent-service.summaries"), ("plugins", "plugins"), ("hooks", "hooks"),
    ("background plugins", "load_plugins"), ("autostart", "load_plugins"),
    ("file finder", "plugins:4:file-finder"), ("status bar", "plugins:1:status-bar"),
    ("tab bar", "plugins:0:tab-bar"), ("phone", "category:Web access"), ("web", "web.enabled"),
    ("port", "web.port"), ("password", "web.enabled"), ("tailscale", "web.tailscale_users"),
];

#[test]
fn words_that_users_type_find_the_obvious_page() {
    let state = shipped();
    // Each step repeats those before it, so a few openings share the words.
    for words in WORDS.chunks(8) {
        let mut editor = Editor::start(state.clone());
        for (words, page) in words {
            let found = editor.search(words);
            let first = &found[..found.len().min(4)];
            assert!(
                first.iter().any(|id| id == page),
                "{words}: {page} is not in {first:?}"
            );
        }
    }
}

#[test]
fn a_search_finds_entries_that_were_removed_and_restores_them() {
    let state = full();
    let gone = [
        &["env", "MY_*PATH*"][..],
        &["keybinds", "normal", "bind:[\"Alt f\"]"],
    ];
    let mut editor = Editor::start(state.clone());
    editor.file = state.saved;
    for path in gone {
        let edit = Edit {
            revision: editor.state.revision.clone(),
            destination: Destination::Permanent,
            patches: vec![set(path, None)],
            reset: vec![],
            preview: false,
        };
        editor
            .answer(&json!({ "EditConfiguration": edit }))
            .unwrap();
    }
    // Without a search they are not on the page.
    editor.search("");
    assert!(rows(&editor).iter().all(|row| row[1] != "Removed"));
    editor.search("removed");
    assert_eq!(
        rows(&editor),
        [
            [
                "Environment variable: MY_*PATH*",
                "Removed",
                "Saved",
                "Variables for Yinz and the programs it starts."
            ],
            [
                "Normal: Alt f",
                "Removed",
                "Saved",
                "Show or hide the floating panes of the tab. Opens one if there is none."
            ],
        ]
    );
    editor.search("normal: alt f");
    editor.choose("removed:keybinds:0:normal:0:bind:[\"Alt f\"]");
    assert_eq!(editor.title(), "Key bindings / Normal / Alt f");
    editor.writes.clear();
    editor.submit(json!({}));
    assert_eq!(editor.notice(), "Normal / Alt f restored (saved)");
    let edit = editor.written();
    assert_eq!(edit.reset, [gone[1]]);
    // The host asks for the same search again after a write.
    editor.look();
    editor.search("removed");
    assert_eq!(rows(&editor).len(), 1);
}

#[test]
fn category_activation_rechecks_the_first_answer_before_typing() {
    let mut editor = Editor::start(full());
    let category = editor.handle("category:Mouse");
    editor
        .state
        .clients
        .get_mut("1")
        .unwrap()
        .push(mouse(json!(false)));
    editor.state.overrides = vec![set(&["mouse_mode"], Some(mouse(json!(false))))];
    editor.state.revision.push('+');
    editor.execute(&category, None).unwrap();
    let cells = &editor.view["actions"][0]["cells"];
    assert_eq!(cells[1], "Disabled");
    assert_eq!(cells[2], "Session");
    editor.search("mo");
    assert_eq!(editor.table()[0][1], "Disabled");
}
