//! The pages for environment variables, hooks, background plugins, overlay tabs, text sizes and
//! plugin runners, and what the pages of all sections share.

use super::*;

/// A section next to a plugin list, the same in every layer.
fn with(name: &str, entries: Vec<Node>) -> ConfigurationSnapshot {
    let plugins = section(
        "plugins",
        vec![
            location("files", "yinz:strider"),
            location("mine", "file:///opt/mine/plugin.kdl"),
        ],
    );
    let nodes = vec![plugins, section(name, entries)];
    let mut state = refreshed(nodes[1].clone());
    state.sections = vec!["plugins".into(), name.into()];
    state.saved = nodes.clone();
    for client in state.clients.values_mut() {
        *client = nodes.clone();
    }
    state
}

/// What the page lists.
fn entries(editor: &Editor) -> &[Node] {
    let saved = ["env", "plugin_runners"];
    let name = editor.state.sections[1].as_str();
    let mut nodes = match name {
        name if saved.contains(&name) => editor.state.saved.iter(),
        _ => editor.state.clients["1"].iter(),
    };
    let section = nodes.find(|node| node.name == name);
    section.map_or(&[], |section| &section.children)
}

fn variable(name: &str, value: &str) -> Node {
    node(name, vec![json!(value)], vec![])
}

#[test]
fn variables_are_added_changed_and_removed() {
    let state = with("env", vec![variable("EDITOR", "vim")]);
    let mut editor = Editor::open(state, "env");
    let list = editor.view.clone();
    editor.choose("add");
    assert_eq!(editor.title(), "Environment variables / add variable");
    for (values, message) in [
        (json!({"name": "", "value": "1"}), "Name is required"),
        (
            json!({"name": "A=B", "value": "1"}),
            "Name cannot have an = sign",
        ),
        (
            json!({"name": "A B", "value": "1"}),
            "Name cannot have spaces or line breaks",
        ),
        (
            json!({"name": "A\0", "value": "1"}),
            "Name cannot have control characters",
        ),
        (
            json!({"name": "A", "value": "1\0"}),
            "Value cannot have a null character",
        ),
    ] {
        assert_eq!(editor.try_submit(values).unwrap_err(), message);
    }
    // A running session does not take new variables.
    assert_eq!(editor.view["submitLabel"], PERMANENT);
    editor.submit(json!({"name": "PAGER", "value": "less -R\n"}));
    assert_eq!(editor.notice(), "PAGER (saved)");
    assert_eq!(editor.view, list);
    assert_eq!(
        entries(&editor),
        [variable("EDITOR", "vim"), variable("PAGER", "less -R\n")]
    );
    // The page and the search show it, although this session does not have it.
    assert_eq!(editor.table()[1], ["PAGER", "less -R "]);
    assert_eq!(editor.state.clients["1"][1].children.len(), 1);
    let found = Editor::find(editor.state.clone(), "pager", "env:1:PAGER");
    assert_eq!(found.title(), "Environment variables / PAGER");

    editor.writes.clear();
    editor.choose("variable:EDITOR");
    assert_eq!(editor.title(), "Environment variables / EDITOR");
    assert_eq!(editor.field("value")["initialValue"], "vim");
    editor.submit(json!({"name": "EDITOR", "value": "hx"}));
    assert_eq!(editor.notice(), "EDITOR (saved)");
    assert_eq!(
        editor.state.saved[1].children,
        [variable("EDITOR", "hx"), variable("PAGER", "less -R\n")]
    );

    // Another name takes the place of the old one, and of its new one.
    editor.writes.clear();
    editor.choose("variable:EDITOR");
    editor.submit(json!({"name": "PAGER", "value": "hx"}));
    assert_eq!(
        editor.question(),
        "PAGER is already in the list. Replace it?"
    );
    editor.approve();
    assert_eq!(entries(&editor), [variable("PAGER", "hx")]);

    editor.writes.clear();
    editor.choose_all(&["variable:PAGER", "remove"]);
    assert_eq!(editor.title(), "Remove PAGER?");
    editor.apply(PERMANENT);
    assert_eq!(editor.notice(), "PAGER removed (saved)");
    editor.written();
    assert!(entries(&editor).is_empty());
    assert_eq!(editor.view, list);
}

#[test]
fn lists_and_messages_do_not_show_secret_values() {
    let secrets = vec![variable("API_TOKEN", "hunter2"), variable("LANG", "C")];
    let mut editor = Editor::open(with("env", secrets), "env");
    assert_eq!(editor.table(), [["API_TOKEN", "(hidden)"], ["LANG", "C"]]);
    assert!(!json!(editor.found).to_string().contains("hunter2"));
    editor.choose_all(&["variable:API_TOKEN", "remove"]);
    assert!(!editor.view.to_string().contains("hunter2"));
    editor.esc();
    // The form is the place to see and change it.
    assert_eq!(editor.field("value")["initialValue"], "hunter2");
    editor.submit(json!({"name": "API_TOKEN", "value": "hunter3"}));
    assert!(!editor.reply.to_string().contains("hunter"));

    let secrets = vec![variable("API_TOKEN", "hunter2")];
    let mut editor = Editor::advanced(with("env", secrets), "env");
    assert!(!json!(editor.table()).to_string().contains("hunter2"));
    editor.choose_all(&["entry:0", "remove"]);
    assert!(!editor.view.to_string().contains("hunter2"));
    editor.approve();
    editor.choose("review");
    assert!(!editor.view.to_string().contains("hunter2"));
}

#[test]
fn every_event_has_a_row_and_takes_a_plugin() {
    let state = with("hooks", vec![variable("agent_waiting", "files")]);
    let mut editor = Editor::open(state, "hooks");
    let table = editor.table();
    assert_eq!(table.len(), super::super::text::HOOKS.len());
    assert_eq!(table[0][..2], ["Agent exited", "None"]);
    assert_eq!(table[2][..2], ["Agent waiting", "files"]);
    editor.choose("agent_exit");
    assert_eq!(editor.title(), "Hooks / Agent exited");
    assert_eq!(editor.field("plugin")["initialValue"], "None");
    // Each option says what it runs.
    assert_eq!(
        editor.field("plugin")["options"],
        json!([
            "None",
            "files (yinz:strider)",
            "mine (/opt/mine/plugin.kdl)"
        ])
    );
    editor.submit(json!({"plugin": "None"}));
    editor.unchanged();
    editor.choose("agent_exit");
    editor.submit(json!({"plugin": "mine (/opt/mine/plugin.kdl)"}));
    assert_eq!(
        editor.notice(),
        "Agent exited: mine (/opt/mine/plugin.kdl) (this session)"
    );
    assert_eq!(
        editor.written().patches,
        [set(
            &["hooks", "agent_exit"],
            Some(variable("agent_exit", "mine"))
        )]
    );

    // None turns the hook off. Without its line the host would use its own default.
    editor.writes.clear();
    editor.choose("agent_waiting");
    assert!(!editor.offers("remove"));
    editor.write(PERMANENT, json!({"plugin": "None"}));
    assert_eq!(editor.notice(), "Agent waiting: None (saved)");
    let off = [set(
        &["hooks", "agent_waiting"],
        Some(variable("agent_waiting", "")),
    )];
    assert_eq!(editor.written().patches, off);
    assert_eq!(editor.table()[2][1], "None");
}

/// The configuration that Yinz comes with gives its hooks locations, not names.
#[test]
fn a_hook_with_a_location_shows_the_name_of_its_plugin() {
    let hook = variable("agent_waiting", "yinz:strider");
    let mut editor = Editor::open(with("hooks", vec![hook.clone()]), "hooks");
    assert_eq!(editor.table()[2][1], "strider");
    editor.choose("agent_waiting");
    let named = [
        "None",
        "files (yinz:strider)",
        "mine (/opt/mine/plugin.kdl)",
    ];
    assert_eq!(editor.field("plugin")["options"], json!(named));
    assert_eq!(editor.field("plugin")["initialValue"], named[1]);
    editor.submit(json!({"plugin": named[1]}));
    editor.unchanged();
    editor.choose("agent_waiting");
    editor.submit(json!({"plugin": named[2]}));
    editor.written();
    assert_eq!(entries(&editor), [variable("agent_waiting", "mine")]);

    // The name stands for more than the location.
    let mut state = with("hooks", vec![hook]);
    for nodes in state.clients.values_mut() {
        let plugins = nodes.iter_mut().find(|node| node.name == "plugins");
        plugins.unwrap().children[0].children = vec![variable("sound", "on")];
    }
    let mut editor = Editor::open(state, "hooks");
    editor.choose("agent_waiting");
    assert_eq!(
        editor.field("plugin")["options"],
        json!(["None", "yinz:strider", named[1], named[2]])
    );
    assert_eq!(editor.field("plugin")["initialValue"], "yinz:strider");
}

/// It has already run when these pages can open, so this session cannot use a change.
#[test]
fn the_session_start_hook_is_only_saved() {
    let line = "Applies when the next session starts.";
    let mut editor = Editor::open(with("hooks", vec![]), "hooks");
    editor.choose("session_start");
    assert_eq!(editor.view["submitLabel"], PERMANENT);
    assert!(editor.description().ends_with(line), "{}", editor.view);
    editor.act("file", json!({"plugin": "None"}));
    editor.submit(json!({"file": "/opt/plugin.kdl"}));
    assert_eq!(
        editor.description(),
        format!("Yinz will run this plugin: /opt/plugin.kdl\n{line}")
    );
    assert_eq!(editor.view["submitLabel"], PERMANENT);
    assert_eq!(editor.view["actions"], json!([]));
    editor.apply(PERMANENT);
    assert_eq!(editor.written().destination, Destination::Permanent);

    let mut editor = Editor::open(with("hooks", vec![]), "hooks");
    editor.choose("agent_exit");
    assert_eq!(editor.view["submitLabel"], SESSION);
    assert!(!editor.description().contains(line));
}

#[test]
fn a_page_says_when_its_section_counts() {
    let mut state = with("env", vec![variable("EDITOR", "vim")]);
    state.section_timing = BTreeMap::from([("env".into(), "On next session start".into())]);
    let line = "Applies when the next session starts.";
    let mut editor = Editor::open(state, "env");
    let list = editor.view.clone();
    for path in [
        &["add"][..],
        &["variable:EDITOR"],
        &["variable:EDITOR", "remove"],
    ] {
        editor.choose_all(path);
        let description = editor.description();
        assert_eq!(
            description.matches(line).count(),
            1,
            "{path:?} {description}"
        );
        editor.back(&list);
    }
    editor.choose_all(&["advanced", "entry:0", "remove"]);
    editor.approve();
    editor.choose("review");
    assert!(editor.description().ends_with(line), "{}", editor.view);
}

#[test]
fn common_names_of_secrets_hide_their_value() {
    for (name, hidden) in [
        ("DB_PASS", true),
        ("GITHUB_PAT", true),
        ("MYSQL_PWD", true),
        ("OPENAI_API_KEY", true),
        ("db-password", true),
        ("PATH", false),
        ("PWD", false),
        ("OLDPWD", false),
        ("BYPASS_CACHE", false),
        ("KEYBOARD", false),
        ("SSH_AUTH_SOCK", false),
    ] {
        let mut editor = Editor::open(with("env", vec![variable(name, "it")]), "env");
        let shown = if hidden { "(hidden)" } else { "it" };
        assert_eq!(editor.table()[0][1], shown, "{name}");
    }
}

/// The palette cuts a longer row on a terminal with 80 columns.
#[test]
fn rows_with_a_command_fit_a_small_terminal() {
    let mut long = vec![];
    for section in &super::super::text::SECTIONS {
        let mut state = with("other", vec![]);
        let nodes = |saved: &str| vec![section_with(section.name, saved)];
        state.sections = vec![section.name.into()];
        state.saved = nodes("saved");
        for client in state.clients.values_mut() {
            *client = nodes("session");
        }
        state.managed = vec![vec![section.name.into()]];
        state.overrides = vec![set(&[section.name, "a"], Some(leaf("a")))];
        let mut editor = Editor::open(state, section.name);
        editor.look();
        let mut rows = editor.found.clone();
        if editor.offers("advanced") {
            editor.choose("advanced");
            editor.look();
            rows.extend(editor.found.clone());
        }
        assert!(!rows.is_empty(), "{}", section.name);
        for row in rows.iter().filter(|row| !row["cells"].is_array()) {
            let [label, help] = ["label", "description"].map(|part| row[part].as_str().unwrap());
            let row = format!("{label} — {help}").replace('\\', "");
            if row.chars().count() > 76 {
                long.push(format!("{}: {row}", section.name));
            }
        }
    }
    assert_eq!(long, [""; 0]);
}

fn section_with(name: &str, value: &str) -> Node {
    section(name, vec![variable("a", value)])
}

#[test]
fn a_hook_shows_the_plugin_file_that_it_will_run() {
    let mut hook = variable("agent_waiting", "files");
    hook.children = vec![variable("sound", "on")];
    let mut editor = Editor::open(with("hooks", vec![hook]), "hooks");
    editor.choose("agent_waiting");
    editor.act("file", json!({"plugin": "files (yinz:strider)"}));
    assert_eq!(editor.title(), "Hooks / Agent waiting / plugin file");
    let error = editor.try_submit(json!({"file": ""})).unwrap_err();
    assert_eq!(error, "Plugin file is required");
    editor.submit(json!({"file": "/opt/a b/plugin.kdl"}));
    assert_eq!(
        editor.description(),
        "Yinz will run this plugin: /opt/a b/plugin.kdl"
    );
    assert!(editor.writes.is_empty());
    editor.apply(SESSION);
    assert_eq!(
        editor.question(),
        "This also drops the options of the old plugin. Continue?"
    );
    assert_eq!(editor.description(), "sound");
    editor.approve();
    editor.written();
    assert_eq!(
        entries(&editor),
        [variable("agent_waiting", "file:///opt/a%20b/plugin.kdl")]
    );
}

#[test]
fn saving_a_hook_keeps_the_options_that_only_the_session_has() {
    let hook = |options: &[&str]| Node {
        children: options.iter().map(|name| variable(name, "on")).collect(),
        ..variable("agent_waiting", "files")
    };
    let plugin = "files (yinz:strider)";
    // The saved hook has another plugin, the same one with other options, or is not there.
    for saved in [
        vec![variable("agent_waiting", "mine")],
        vec![hook(&["old"])],
        vec![],
    ] {
        let mut state = with("hooks", vec![hook(&["color", "sound"])]);
        state.saved.last_mut().unwrap().children = saved;
        let mut editor = Editor::open(state, "hooks");
        editor.choose("agent_waiting");
        editor.write(PERMANENT, json!({"plugin": plugin}));
        if editor.view["confirmation"] == true {
            editor.approve();
        }
        editor.written();
        let written = &editor.state.saved.last().unwrap().children;
        assert_eq!(*written, [hook(&["color", "sound"])]);
        assert_eq!(entries(&editor), [hook(&["color", "sound"])]);
    }
}

#[test]
fn background_plugins_come_from_the_plugin_list_or_a_file() {
    let state = with("load_plugins", vec![leaf("yinz:link")]);
    let mut editor = Editor::open(state, "load_plugins");
    assert_eq!(
        editor.table(),
        [[
            "link",
            "yinz:link",
            "Highlights file paths in panes and opens the ones you click."
        ]]
    );
    editor.choose("add");
    assert_eq!(editor.title(), "Background plugins / choose a plugin");
    // Built-in plugins need no place in the plugin list. This one runs already.
    let found = editor.look();
    assert_eq!(found[..3], ["file", "plugin:files", "plugin:mine"]);
    assert!(editor.offers("plugin:yinz:web") && !editor.offers("plugin:yinz:link"));
    // The plugin list has this one as `files`, and the last one is only for tests.
    assert!(!editor.offers("plugin:yinz:strider") && !editor.offers("plugin:yinz:shared-test"));
    editor.choose("plugin:mine");
    assert_eq!(editor.title(), "Background plugins / add / mine");
    assert_eq!(editor.description(), "Location: /opt/mine/plugin.kdl");
    editor.submit(json!({"folder": "/src", "options": "speed 2"}));
    assert_eq!(
        editor.notice(),
        "mine runs in the background (this session)"
    );
    editor.written();
    let mine = Node {
        children: vec![variable("cwd", "/src"), variable("speed", "2")],
        ..leaf("mine")
    };
    assert_eq!(entries(&editor), [leaf("yinz:link"), mine]);

    editor.writes.clear();
    editor.choose_all(&["add", "file"]);
    editor.submit(json!({"file": "/x/plugin.kdl"}));
    editor.write(PERMANENT, json!({"folder": "", "options": ""}));
    editor.written();
    assert_eq!(
        editor.state.saved[1].children,
        [leaf("yinz:link"), leaf("file:///x/plugin.kdl")]
    );
}

fn link(options: &[(&str, &str)]) -> Node {
    let options = options.iter().map(|(name, value)| variable(name, value));
    node("yinz:link", vec![], options.collect())
}

/// The first cell of each row.
fn names(editor: &mut Editor) -> Vec<String> {
    let rows = editor.table().into_iter();
    rows.map(|cells| cells[0].replace('\\', "")).collect()
}

/// The saved entries of the section.
fn saved(editor: &Editor) -> &[Node] {
    &editor.state.saved[1].children
}

#[test]
fn background_plugin_ordinals_cannot_hide_a_numeric_alias() {
    let foo = |value| section("foo", vec![variable("example", value)]);
    let mut state = with("load_plugins", vec![leaf("2:foo"), foo("x"), foo("y")]);
    for layer in state.clients.values_mut().chain([&mut state.saved]) {
        layer[0].children.extend([
            location("foo", "yinz:link"),
            location("2:foo", "yinz:status-bar"),
        ]);
    }
    let mut editor = Editor::open(state, "load_plugins");
    let initial = editor.view["actions"].as_array().unwrap().clone();
    for (id, name, options) in [
        ("plugin:1:2:foo", "2:foo", ""),
        ("plugin:foo", "foo", "example x"),
        ("plugin:2:foo", "foo", "example y"),
    ] {
        assert!(initial.iter().any(|row| row["id"] == id));
        assert!(editor.search("foo").iter().any(|found| found == id));
        editor.choose(id);
        assert_eq!(editor.title(), format!("Background plugins / {name}"));
        assert_eq!(editor.field("options")["initialValue"], options);
        editor.esc();
    }
}

#[test]
fn background_entries_for_one_plugin_have_rows_of_their_own() {
    let long = "x".repeat(200);
    let state = with(
        "load_plugins",
        vec![
            link(&[]),
            leaf("mine"),
            link(&[("cwd", "/src"), ("example", "x")]),
            link(&[("token", "one")]),
            link(&[("token", "two")]),
            link(&[("example", &long)]),
        ],
    );
    let mut editor = Editor::open(state.clone(), "load_plugins");
    let rows = editor.look();
    let rows: Vec<_> = rows.iter().filter(|id| id.starts_with("plugin:")).collect();
    assert_eq!(
        rows,
        [
            "plugin:yinz:link",
            "plugin:mine",
            "plugin:2:yinz:link",
            "plugin:3:yinz:link",
            "plugin:4:yinz:link",
            "plugin:5:yinz:link",
        ]
    );
    let shown = names(&mut editor);
    // Secrets stay hidden, so only the place tells those two apart.
    assert_eq!(
        shown[..5],
        [
            "link (no options)",
            "mine",
            "link (Folder /src; example x)",
            "link (token (hidden), 3 of 5)",
            "link (token (hidden), 4 of 5)",
        ]
    );
    assert!(shown[5].starts_with("link (example xxx") && shown[5].len() < 120);

    // The search on the first page tells them apart too.
    let mut editor = Editor::start(state);
    editor.search("background plugin link");
    let found: Vec<_> = editor
        .table()
        .into_iter()
        .filter(|cells| cells[0].ends_with(": yinz:link"))
        .map(|cells| cells[1].replace('\\', ""))
        .collect();
    assert_eq!(found.len(), 5, "{found:?}");
    let distinct: std::collections::BTreeSet<_> = found.iter().collect();
    assert_eq!(distinct.len(), 5, "{found:?}");
}

#[test]
fn a_page_changes_the_background_entry_that_it_shows() {
    let first = link(&[("example", "x")]);
    let second = link(&[("example", "y")]);
    let state = || with("load_plugins", vec![first.clone(), second.clone()]);
    let changed = link(&[("example", "z")]);
    let values = json!({"folder": "", "options": "example z"});
    for (row, expected) in [
        ("plugin:yinz:link", [&changed, &second]),
        ("plugin:2:yinz:link", [&first, &changed]),
    ] {
        for destination in [SESSION, PERMANENT] {
            let mut editor = Editor::open(state(), "load_plugins");
            editor.choose(row);
            editor.write(destination, values.clone());
            editor.written();
            assert_eq!(entries(&editor).iter().collect::<Vec<_>>(), expected);
            if destination == PERMANENT {
                assert_eq!(saved(&editor).iter().collect::<Vec<_>>(), expected);
            }
        }
    }
    // The same from a search result.
    let mut editor = Editor::find(
        state(),
        "background plugin link",
        "load_plugins:1:yinz:link",
    );
    assert_eq!(editor.field("options")["initialValue"], "example y");
    editor.submit(values);
    editor.written();
    assert_eq!(entries(&editor), [first.clone(), changed]);

    for destination in [SESSION, PERMANENT] {
        let mut editor = Editor::open(state(), "load_plugins");
        editor.choose_all(&["plugin:2:yinz:link", "remove"]);
        editor.apply(destination);
        editor.written();
        assert_eq!(entries(&editor), std::slice::from_ref(&first));
    }

    // An unchanged page of the second one writes nothing.
    let mut editor = Editor::open(state(), "load_plugins");
    editor.choose("plugin:2:yinz:link");
    editor.write(PERMANENT, json!({"folder": "", "options": "example y"}));
    editor.unchanged();
}

/// The entries of a list can change while it is on screen.
#[test]
fn a_row_never_opens_another_background_entry_for_the_same_plugin() {
    let [x, y, z] = ["x", "y", "z"].map(|value| link(&[("example", value)]));
    let mut editor = Editor::open(
        with("load_plugins", vec![x.clone(), y.clone()]),
        "load_plugins",
    );
    editor.look();
    let row = editor.handle("plugin:2:yinz:link");
    editor.state = with("load_plugins", vec![y.clone(), z.clone()]);
    editor.state.revision.push('+');
    editor.execute(&row, None).unwrap();
    assert_eq!(editor.field("options")["initialValue"], "example y");

    let mut editor = Editor::open(with("load_plugins", vec![x.clone(), y]), "load_plugins");
    editor.look();
    let row = editor.handle("plugin:2:yinz:link");
    editor.state = with("load_plugins", vec![x.clone()]);
    editor.state.revision.push('+');
    let error = editor.execute(&row, None).unwrap_err();
    assert_eq!(error, "The entry is no longer there");

    // The only entry of a plugin is still the one that the row is for.
    let mut editor = Editor::open(with("load_plugins", vec![x]), "load_plugins");
    editor.look();
    let row = editor.handle("plugin:yinz:link");
    editor.state = with("load_plugins", vec![z]);
    editor.state.revision.push('+');
    editor.execute(&row, None).unwrap();
    assert_eq!(editor.field("options")["initialValue"], "example z");
}

/// Save what only the session changed.
#[test]
fn saving_one_of_several_background_entries_keeps_the_others() {
    let [x, y, z] = ["x", "y", "z"].map(|value| link(&[("example", value)]));
    let state = |session: &[&Node], file: &[&Node]| {
        let list = |nodes: &[&Node]| nodes.iter().map(|node| (*node).clone()).collect();
        let mut state = with("load_plugins", list(session));
        state.saved[1].children = list(file);
        state
    };
    let only = "Only this session has it. It is not saved.";
    let save = |state: ConfigurationSnapshot, row: &str, options: &str| {
        let mut editor = Editor::open(state, "load_plugins");
        editor.choose(row);
        let description = editor.description();
        let saved = description.lines().last().unwrap_or_default().to_owned();
        editor.write(PERMANENT, json!({"folder": "", "options": options}));
        (editor, saved)
    };
    // One entry changed in the session, so it takes the place of the saved one after a question.
    let mut editor = background(&[&x, &y]);
    editor.choose("plugin:2:yinz:link");
    editor.write(SESSION, json!({"folder": "", "options": "example z"}));
    editor.writes.clear();
    editor.choose("plugin:2:yinz:link");
    assert!(editor.description().ends_with("\nSaved: { example y }"));
    editor.write(PERMANENT, json!({"folder": "", "options": "example z"}));
    assert_eq!(
        editor.question(),
        "link is saved with other options. Replace them?"
    );
    assert_eq!(editor.description(), "Saved: example y");
    assert!(editor.writes.is_empty());
    editor.approve();
    editor.written();
    assert_eq!(saved(&editor), [x.clone(), z.clone()]);

    // Or one was removed and another one added, so the saved one stays.
    let (mut editor, line) = save(
        state(&[&x, &z], &[&x, &y]),
        "plugin:2:yinz:link",
        "example z",
    );
    assert_eq!(line, only);
    // The session gets the saved list, so this asks too.
    assert_eq!(
        editor.question(),
        "This change also replaces these values. Continue?"
    );
    // It names the one that comes back.
    let line = "{ example x }; { example z } \
                (after applying: { example x }; { example y }; { example z })";
    assert_eq!(editor.description(), for_both("yinz:link", line));
    assert!(editor.writes.is_empty());
    editor.approve();
    editor.written();
    assert_eq!(saved(&editor), [x.clone(), y.clone(), z.clone()]);
    assert_eq!(entries(&editor), saved(&editor));

    // The session has one more, and which entry it came from is not known.
    let (editor, line) = save(state(&[&x, &z], &[&x]), "plugin:2:yinz:link", "example z");
    assert_eq!(line, only);
    editor.written();
    assert_eq!(saved(&editor), [x.clone(), z.clone()]);

    // This one is saved, and only the other is not.
    let (editor, line) = save(state(&[&x, &z], &[&x, &y]), "plugin:yinz:link", "example x");
    assert!(line != only && !line.starts_with("Saved"), "{line}");
    editor.unchanged();
    assert_eq!(saved(&editor), [x, y]);
}

/// A list of background plugins that the user's own file has, open on its page.
fn background(file: &[&Node]) -> Editor {
    let file: Vec<_> = file.iter().map(|node| (*node).clone()).collect();
    let mut editor = Editor::open(with("load_plugins", file.clone()), "load_plugins");
    editor.file = vec![section("load_plugins", file)];
    editor
}

/// Choose this row, then this button, and answer its question.
fn remove_row(editor: &mut Editor, row: &str, button: &str) {
    editor.choose_all(&[row, "remove"]);
    editor.apply(button);
    editor.writes.clear();
}

/// Such an entry has no path of its own, so edits of it write the whole section.
#[test]
fn one_of_several_background_entries_is_removed_and_restored() {
    let [x, y] = ["x", "y"].map(|value| link(&[("example", value)]));
    for (button, place, gone) in [
        (
            SESSION,
            "this session",
            "This session removed it. It is still saved.",
        ),
        (PERMANENT, "saved", "A saved change removed it."),
    ] {
        let mut editor = background(&[&x, &y]);
        remove_row(&mut editor, "plugin:2:yinz:link", button);
        assert_eq!(removed(&mut editor), ["link (example y)"]);
        assert_eq!(editor.search("removed"), ["removed:yinz:link"]);
        editor.search("");
        editor.choose("removed:yinz:link");
        assert_eq!(editor.title(), "Background plugins / link (example y)");
        assert_eq!(
            editor.description(),
            format!("{gone}\nWas: {{ example y }}")
        );
        assert_eq!(editor.view["submitLabel"], "Restore");
        editor.submit(json!({}));
        assert_eq!(
            editor.notice(),
            format!("link (example y) restored ({place})")
        );
        // Nothing else was changed, so no record stays.
        assert_eq!(editor.written().reset, [["load_plugins"]]);
        assert!(editor.written().patches.is_empty());
        assert!(editor.state.overrides.is_empty() && editor.state.managed.is_empty());
        assert_eq!(entries(&editor), [x.clone(), y.clone()]);
        assert_eq!(saved(&editor), [x.clone(), y.clone()]);
        assert_eq!(removed(&mut editor), [""; 0]);

        // The search of the first page finds it too.
        let mut editor = background(&[&x, &y]);
        remove_row(&mut editor, "plugin:2:yinz:link", button);
        let mut home = Editor::start_with_file(editor.state.clone(), editor.file.clone());
        home.search("removed");
        assert_eq!(home.table().len(), 1);
        assert!(home.table()[0][0].ends_with("link (example y)"));
        let id = home.ids().remove(0);
        home.choose(&id);
        home.submit(json!({}));
        assert_eq!(entries(&home), [x.clone(), y.clone()]);
    }
}

/// The host refuses every preview while the file of a background plugin is missing. The file is
/// not part of the revision.
#[test]
fn a_refused_look_at_removed_entries_is_tried_again() {
    let [x, y] = ["x", "y"].map(|value| link(&[("example", value)]));
    let mut editor = background(&[&x, &y]);
    remove_row(&mut editor, "plugin:2:yinz:link", PERMANENT);
    let mut home = Editor::start_with_file(editor.state.clone(), editor.file.clone());
    home.state.revision.push('+');
    home.refusals = ["Failed to resolve plugin".into()].into();
    home.search("");
    assert!(home.refusals.is_empty());
    assert_eq!(home.search("removed"), [""; 0]);
    assert_eq!(home.search("removed").len(), 1);
}

/// Two removed entries for one plugin have a row each, and one comes back without the other.
#[test]
fn removed_background_entries_for_one_plugin_have_their_own_rows() {
    let [x, y, z] = ["x", "y", "z"].map(|value| link(&[("example", value)]));
    for button in [SESSION, PERMANENT] {
        let mut editor = background(&[&x, &y, &z]);
        for _ in 0..2 {
            remove_row(&mut editor, "plugin:2:yinz:link", button);
        }
        assert_eq!(entries(&editor), std::slice::from_ref(&x));
        assert_eq!(
            removed(&mut editor),
            ["link (example y)", "link (example z)"]
        );
        assert_eq!(
            editor.search("removed"),
            ["removed:yinz:link", "removed:2:yinz:link"]
        );
        editor.search("");
        editor.choose("removed:2:yinz:link");
        editor.submit(json!({}));
        assert!(editor.notice().starts_with("link (example z) restored"));
        editor.written();
        assert_eq!(entries(&editor), [x.clone(), z.clone()]);
        assert_eq!(removed(&mut editor), ["link (example y)"]);
        let mut home = Editor::start_with_file(editor.state.clone(), editor.file.clone());
        home.search("removed");
        assert_eq!(home.table().len(), 1);
    }
}

/// The edit of one entry must not hide what happened to the others before.
#[test]
fn an_edit_of_a_repeated_background_entry_keeps_the_removed_rows_of_others() {
    let [x, y] = ["x", "y"].map(|value| link(&[("example", value)]));
    let store = leaf("yinz:project-store");
    for button in [SESSION, PERMANENT] {
        let mut editor = background(&[&x, &y, &store]);
        remove_row(&mut editor, "plugin:yinz:project-store", button);
        assert_eq!(removed(&mut editor).len(), 1);
        editor.choose("plugin:2:yinz:link");
        editor.write(button, json!({"folder": "", "options": "example z"}));
        editor.writes.clear();
        let rows = removed(&mut editor);
        assert_eq!(rows.len(), 1, "{rows:?}");
        editor.choose("removed:yinz:project-store");
        editor.submit(json!({}));
        editor.written();
        assert!(entries(&editor).contains(&store));
        // The other change stays.
        assert!(entries(&editor).contains(&link(&[("example", "z")])));
        assert_eq!(removed(&mut editor), [""; 0]);
    }
}

#[test]
fn a_change_to_one_of_several_background_entries_is_taken_back() {
    let [x, y, z] = ["x", "y", "z"].map(|value| link(&[("example", value)]));
    for (button, id, message) in [
        (SESSION, "undo", "yinz:link (session change undone)"),
        (PERMANENT, "forget", "yinz:link (saved change forgotten)"),
    ] {
        let mut editor = background(&[&x, &y]);
        editor.choose("plugin:2:yinz:link");
        assert!(!editor.offers(id));
        editor.write(button, json!({"folder": "", "options": "example z"}));
        editor.writes.clear();
        // A change is not a removal.
        assert_eq!(removed(&mut editor), [""; 0]);
        editor.choose("plugin:yinz:link");
        assert!(!editor.offers("undo") && !editor.offers("forget"));
        editor.esc();
        editor.choose("plugin:2:yinz:link");
        let line = if button == SESSION {
            "\nSaved: { example y }"
        } else {
            ""
        };
        assert!(editor.description().ends_with(line));
        let other = if id == "undo" { "forget" } else { "undo" };
        assert!(!editor.offers(other));
        editor.act(id, json!({}));
        assert_eq!(editor.notice(), message);
        assert_eq!(editor.written().reset, [["load_plugins"]]);
        assert_eq!(entries(&editor), [x.clone(), y.clone()]);
        assert_eq!(saved(&editor), [x.clone(), y.clone()]);

        // With another change in the list only this one goes.
        let mut editor = background(&[&x, &y, &leaf("mine")]);
        remove_row(&mut editor, "plugin:mine", button);
        editor.choose("plugin:2:yinz:link");
        editor.write(button, json!({"folder": "", "options": "example z"}));
        editor.writes.clear();
        editor.choose("plugin:2:yinz:link");
        editor.act(id, json!({}));
        assert_eq!(editor.notice(), message);
        editor.written();
        assert_eq!(entries(&editor), [x.clone(), y.clone()]);
        assert_eq!(removed(&mut editor), ["mine"]);
    }
    // Two changes: each goes back to its own entry.
    let w = link(&[("example", "w")]);
    let changed = || {
        let mut editor = background(&[&x, &y]);
        for (row, options) in [
            ("plugin:yinz:link", "example w"),
            ("plugin:2:yinz:link", "example z"),
        ] {
            editor.choose(row);
            editor.write(SESSION, json!({"folder": "", "options": options}));
            editor.writes.clear();
        }
        assert_eq!(entries(&editor), [w.clone(), z.clone()]);
        editor
    };
    let mut editor = changed();
    assert_eq!(removed(&mut editor), [""; 0]);
    editor.choose("plugin:2:yinz:link");
    assert!(editor.description().ends_with("\nSaved: { example y }"));
    editor.act("undo", json!({}));
    assert_eq!(editor.notice(), "yinz:link (session change undone)");
    editor.writes.clear();
    assert_eq!(entries(&editor), [w.clone(), y.clone()]);

    // Pages that did not make the changes cannot tell which entry was which.
    let mut editor = reloaded(&changed());
    assert_eq!(
        removed(&mut editor),
        ["link (example x)", "link (example y)"]
    );
    editor.choose("plugin:2:yinz:link");
    editor.act("undo", json!({}));
    assert_eq!(
        editor.notice(),
        "yinz:link (session change undone). Still removed: link (example x), link (example y)."
    );
    editor.writes.clear();
    assert_eq!(entries(&editor), std::slice::from_ref(&w));
    for left in [&["link (example y)"][..], &[]] {
        editor.choose("removed:yinz:link");
        editor.submit(json!({}));
        editor.writes.clear();
        assert_eq!(removed(&mut editor), left);
    }
    editor.choose("plugin:yinz:link");
    editor.act("undo", json!({}));
    assert_eq!(sorted(entries(&editor)), [x, y]);
    assert!(editor.state.overrides.is_empty());
}

/// The same configuration in a palette that has not seen how it came about.
fn reloaded(editor: &Editor) -> Editor {
    let mut fresh = Editor::open(editor.state.clone(), "load_plugins");
    fresh.file.clone_from(&editor.file);
    fresh
}

fn sorted(nodes: &[Node]) -> Vec<Node> {
    let mut nodes = nodes.to_vec();
    nodes.sort_by_key(|node| json!(node).to_string());
    nodes
}

const FILE: &str = "file:///x/plugin.kdl";
const FIRST: &str = "plugin:file:///x/plugin.kdl";
const SECOND: &str = "plugin:2:file:///x/plugin.kdl";
const GONE: &str = "removed:file:///x/plugin.kdl";

/// Entries for the plugin in [`FILE`]. Such a plugin can be added again from the page.
fn speeds<const COUNT: usize>(speeds: [&str; COUNT]) -> [Node; COUNT] {
    speeds.map(|speed| node(FILE, vec![], vec![variable("speed", speed)]))
}

fn add_speed(editor: &mut Editor, options: &str, button: &str) {
    editor.choose_all(&["add", "file"]);
    editor.submit(json!({"file": "/x/plugin.kdl"}));
    editor.write(button, json!({"folder": "", "options": options}));
    editor.writes.clear();
}

/// A removed entry and an added one look like one changed entry in the configuration. This takes
/// many pages, so it is split to run in parallel.
mod an_added_background_entry_does_not_take_the_place_of_a_removed_one {
    use super::*;

    #[test]
    fn in_the_session() {
        check(SESSION, false);
    }

    #[test]
    fn in_the_saved_configuration() {
        check(PERMANENT, false);
    }

    #[test]
    fn in_the_session_after_a_reload() {
        check(SESSION, true);
    }

    #[test]
    fn in_the_saved_configuration_after_a_reload() {
        check(PERMANENT, true);
    }

    /// Change a list with these entries. The first one goes, and one with speed 3 comes.
    fn made(file: &[&Node], add_first: bool, button: &str, reload: bool) -> Editor {
        let mut editor = background(file);
        if add_first {
            add_speed(&mut editor, "speed 3", button);
        }
        remove_row(&mut editor, FIRST, button);
        if !add_first {
            add_speed(&mut editor, "speed 3", button);
        }
        match reload {
            true => reloaded(&editor),
            false => editor,
        }
    }

    fn check(button: &str, reload: bool) {
        let [x, y, z] = speeds(["1", "2", "3"]);
        let (id, message) = match button {
            SESSION => ("undo", "session change undone"),
            _ => ("forget", "saved change forgotten"),
        };
        for (file, add_first) in [
            (&[&x, &y][..], false),
            (&[&x, &y], true),
            // The file and the result have the plugin only once.
            (&[&x], true),
        ] {
            let rest = &file[1..];
            let mut editor = made(file, add_first, button, reload);
            assert_eq!(removed(&mut editor), ["x (speed 1)"]);
            assert_eq!(editor.search("removed"), [GONE]);
            editor.search("");
            editor.choose(if rest.is_empty() { FIRST } else { SECOND });
            let only = "\nOnly this session has it. It is not saved.";
            assert_eq!(editor.description().ends_with(only), button == SESSION);
            assert!(!editor.description().contains("Saved:"));

            // Taking back the new entry leaves the other one to be restored.
            editor.act(id, json!({}));
            let still = format!("{FILE} ({message}). Still removed: x (speed 1).");
            assert_eq!(editor.notice(), still);
            editor.writes.clear();
            assert!(entries(&editor).iter().eq(rest.iter().copied()));
            assert_eq!(removed(&mut editor).len(), 1);
            editor.choose(GONE);
            editor.submit(json!({}));
            assert_eq!(sorted(entries(&editor)), sorted(&editor.file[0].children));
            assert!(editor.state.overrides.is_empty() && editor.state.managed.is_empty());

            // Or the removed one comes back beside it.
            let mut editor = made(file, add_first, button, reload);
            editor.choose(GONE);
            editor.submit(json!({}));
            editor.writes.clear();
            let all = file.iter().copied().chain([&z]);
            assert_eq!(sorted(entries(&editor)), all.cloned().collect::<Vec<_>>());
            assert_eq!(removed(&mut editor), [""; 0]);
        }
    }
}

/// The page of a changed entry still knows what it was after others were added or changed.
#[test]
fn a_changed_background_entry_goes_back_beside_an_added_one() {
    let [w, x, y, z] = speeds(["0", "1", "2", "3"]);
    for (button, id, message) in [
        (
            SESSION,
            "undo",
            "file:///x/plugin.kdl (session change undone)",
        ),
        (
            PERMANENT,
            "forget",
            "file:///x/plugin.kdl (saved change forgotten)",
        ),
    ] {
        let made = || {
            let mut editor = background(&[&x]);
            // The last change counts from the entry in the file, not from the one in between.
            for options in ["speed 0", "speed 2"] {
                editor.choose(FIRST);
                editor.write(button, json!({"folder": "", "options": options}));
                editor.writes.clear();
            }
            add_speed(&mut editor, "speed 3", button);
            assert_eq!(entries(&editor), [y.clone(), z.clone()]);
            editor
        };
        let mut editor = made();
        assert_eq!(removed(&mut editor), [""; 0]);
        editor.choose(FIRST);
        editor.act(id, json!({}));
        assert_eq!(editor.notice(), message);
        editor.writes.clear();
        assert_eq!(entries(&editor), [x.clone(), z.clone()]);
        assert_eq!(removed(&mut editor), [""; 0]);

        // Without that knowledge, every entry that the message names can be restored.
        let mut editor = reloaded(&made());
        assert_eq!(removed(&mut editor), ["x (speed 1)"]);
        editor.choose(SECOND);
        editor.act(id, json!({}));
        let still = format!("{message}. Still removed: x (speed 1).");
        assert_eq!(editor.notice(), still);
        editor.writes.clear();
        assert_eq!(entries(&editor), std::slice::from_ref(&y));
        assert_eq!(removed(&mut editor).len(), 1);

        // An entry that was removed and is then added again is a new one.
        let mut editor = background(&[&x, &w]);
        editor.choose(FIRST);
        editor.write(button, json!({"folder": "", "options": "speed 3"}));
        editor.writes.clear();
        remove_row(&mut editor, FIRST, button);
        add_speed(&mut editor, "speed 3", button);
        assert_eq!(removed(&mut editor), ["x (speed 1)"]);
    }
}

/// A question has a line for each client.
fn for_both(name: &str, line: &str) -> String {
    ["1", "2"]
        .map(|client| format!("{name}, client {client}: {line}"))
        .join("\n")
}

/// Give the entry of this row other options.
fn change_speed(editor: &mut Editor, row: &str, options: &str, button: &str) {
    editor.choose(row);
    editor.write(button, json!({"folder": "", "options": options}));
    while editor.view["confirmation"] == true {
        editor.approve();
    }
    editor.writes.clear();
}

/// Take back what one kind of edit did to the entry of this row. Returns the message.
fn take_back(editor: &mut Editor, row: &str, id: &str) -> String {
    editor.choose(row);
    editor.act(id, json!({}));
    while editor.view["confirmation"] == true {
        editor.approve();
    }
    editor.writes.clear();
    editor.notice()
}

const UNDONE: &str = "file:///x/plugin.kdl (session change undone)";
const FORGOTTEN: &str = "file:///x/plugin.kdl (saved change forgotten)";

/// The session and the saved configuration each know what their own entry was.
#[test]
fn a_saved_background_entry_that_gets_its_old_options_back_in_the_session_stays_the_same_entry() {
    let [x, y, z] = speeds(["1", "2", "3"]);
    let made = || {
        let mut editor = background(&[&x, &y]);
        change_speed(&mut editor, FIRST, "speed 3", PERMANENT);
        change_speed(&mut editor, FIRST, "speed 1", SESSION);
        assert_eq!(entries(&editor), [x.clone(), y.clone()]);
        assert_eq!(saved(&editor), [z.clone(), y.clone()]);
        assert_eq!(removed(&mut editor), [""; 0]);
        editor
    };
    let mut editor = made();
    editor.choose(FIRST);
    assert!(editor.description().ends_with("\nSaved: { speed 3 }"));
    editor.esc();
    assert_eq!(take_back(&mut editor, FIRST, "undo"), UNDONE);
    assert_eq!(entries(&editor), [z.clone(), y.clone()]);
    assert!(editor.state.overrides.is_empty());
    // The saved change is still known, too.
    assert_eq!(removed(&mut editor), [""; 0]);
    assert_eq!(take_back(&mut editor, FIRST, "forget"), FORGOTTEN);
    assert_eq!(saved(&editor), [x.clone(), y.clone()]);
    assert!(editor.state.managed.is_empty());

    // The saved change can also go first.
    let mut editor = made();
    assert_eq!(take_back(&mut editor, FIRST, "forget"), FORGOTTEN);
    assert_eq!(saved(&editor), [x.clone(), y.clone()]);
    assert_eq!(entries(&editor), [x.clone(), y.clone()]);

    // A save puts it in the place of the saved one, and not beside it.
    let mut editor = made();
    editor.choose(FIRST);
    editor.write(PERMANENT, json!({"folder": "", "options": "speed 1"}));
    assert_eq!(
        editor.question(),
        "x is saved with other options. Replace them?"
    );
    assert_eq!(editor.description(), "Saved: speed 3");
    editor.approve();
    editor.written();
    assert_eq!(saved(&editor), [x.clone(), y.clone()]);
    assert_eq!(entries(&editor), [x, y]);
    assert_eq!(removed(&mut editor), [""; 0]);
}

#[test]
fn a_saved_background_entry_goes_back_beside_a_session_entry_with_its_old_options() {
    let [x, y, z] = speeds(["1", "2", "3"]);
    let mut editor = background(&[&x, &y]);
    change_speed(&mut editor, FIRST, "speed 3", PERMANENT);
    add_speed(&mut editor, "speed 1", SESSION);
    assert_eq!(entries(&editor), [z.clone(), y.clone(), x.clone()]);
    assert_eq!(removed(&mut editor), [""; 0]);
    editor.choose("plugin:3:file:///x/plugin.kdl");
    let only = "\nOnly this session has it. It is not saved.";
    assert!(editor.description().ends_with(only));
    editor.esc();
    assert_eq!(take_back(&mut editor, FIRST, "forget"), FORGOTTEN);
    assert_eq!(saved(&editor), [x.clone(), y.clone()]);
    assert_eq!(sorted(entries(&editor)), [x.clone(), y.clone()]);
    assert_eq!(removed(&mut editor), [""; 0]);

    // One with the old options in the same list is the entry of the file.
    let mut editor = background(&[&x, &y]);
    change_speed(&mut editor, FIRST, "speed 3", PERMANENT);
    add_speed(&mut editor, "speed 1", PERMANENT);
    assert_eq!(take_back(&mut editor, FIRST, "forget"), FORGOTTEN);
    assert_eq!(sorted(saved(&editor)), [x, y]);
}

/// Another entry can get the options that the first one had before.
#[test]
fn a_background_entry_that_takes_over_earlier_options_leaves_no_entry_unknown() {
    let [x, y, z] = speeds(["1", "2", "3"]);
    for (button, id, message) in [(SESSION, "undo", UNDONE), (PERMANENT, "forget", FORGOTTEN)] {
        let mut editor = background(&[&x, &y]);
        change_speed(&mut editor, FIRST, "speed 3", button);
        change_speed(&mut editor, SECOND, "speed 1", button);
        assert_eq!(entries(&editor), [z.clone(), x.clone()]);
        assert_eq!(removed(&mut editor), [""; 0]);
        // Only one entry differs from the list below.
        editor.choose(SECOND);
        assert!(!editor.offers("undo") && !editor.offers("forget"));
        editor.esc();
        assert_eq!(take_back(&mut editor, FIRST, id), message);
        assert_eq!(sorted(entries(&editor)), [x.clone(), y.clone()]);
        assert_eq!(sorted(saved(&editor)), [x.clone(), y.clone()]);
        assert!(editor.state.overrides.is_empty() && editor.state.managed.is_empty());
    }
}

/// A save of the whole section, or of another entry, takes in what the session changed before.
#[test]
fn a_background_entry_goes_back_after_its_session_change_was_saved() {
    let [w, x, y, z] = speeds(["0", "1", "2", "3"]);
    for whole in [true, false] {
        let mut editor = background(&[&x, &y]);
        change_speed(&mut editor, FIRST, "speed 3", SESSION);
        let expected = if whole {
            editor.choose("keep");
            editor.apply(PERMANENT);
            editor.approve();
            editor.writes.clear();
            [z.clone(), y.clone()]
        } else {
            change_speed(&mut editor, SECOND, "speed 0", PERMANENT);
            [z.clone(), w.clone()]
        };
        assert_eq!(saved(&editor), expected);
        assert_eq!(removed(&mut editor), [""; 0]);
        assert_eq!(take_back(&mut editor, FIRST, "forget"), FORGOTTEN);
        assert_eq!(saved(&editor), [x.clone(), expected[1].clone()]);
    }
}

/// The session gets the saved list, so a save can bring back what the session removed.
#[test]
fn a_save_names_the_background_entries_that_come_back_in_the_session() {
    let question = "This change also replaces these values. Continue?";
    let [x, y] = speeds(["1", "2"]);
    let mut editor = background(&[&x, &y]);
    remove_row(&mut editor, FIRST, SESSION);
    add_speed(&mut editor, "speed 3", SESSION);
    editor.choose(SECOND);
    editor.write(PERMANENT, json!({"folder": "", "options": "speed 3"}));
    assert_eq!(editor.question(), question);
    let line = "{ speed 2 }; { speed 3 } (after applying: { speed 1 }; { speed 2 }; { speed 3 })";
    assert_eq!(editor.description(), for_both(FILE, line));
    assert!(editor.writes.is_empty());
    editor.approve();
    editor.written();
    assert_eq!(saved(&editor).len(), 3);
    assert_eq!(entries(&editor), saved(&editor));

    // The same for another plugin.
    let mut editor = background(&[&x, &y, &leaf("mine")]);
    remove_row(&mut editor, "plugin:mine", SESSION);
    add_speed(&mut editor, "speed 3", SESSION);
    editor.choose("plugin:3:file:///x/plugin.kdl");
    editor.write(PERMANENT, json!({"folder": "", "options": "speed 3"}));
    assert_eq!(editor.question(), question);
    let line = "not set (after applying: present)";
    assert_eq!(editor.description(), for_both("mine", line));

    // Pages that have not seen the change cannot tell which saved entry it was.
    let mut editor = background(&[&x, &y]);
    change_speed(&mut editor, SECOND, "speed 5", SESSION);
    let mut editor = reloaded(&editor);
    editor.choose(SECOND);
    editor.write(PERMANENT, json!({"folder": "", "options": "speed 5"}));
    assert_eq!(editor.question(), question);
    let line = "{ speed 1 }; { speed 5 } (after applying: { speed 1 }; { speed 2 }; { speed 5 })";
    assert_eq!(editor.description(), for_both(FILE, line));
}

/// The line about what someone else did meanwhile already says what comes instead.
#[test]
fn a_question_about_a_newer_background_entry_names_it_once() {
    let [x] = speeds(["1"]);
    let mut editor = background(&[&x, &leaf("mine")]);
    editor.choose(FIRST);
    editor.state.clients = with("load_plugins", vec![leaf("mine")]).clients;
    editor.state.overrides = vec![set(&["load_plugins", FILE], None)];
    editor.state.revision = "newer".into();
    editor.write(SESSION, json!({"folder": "", "options": "speed 3"}));
    assert_eq!(
        editor.question(),
        "Someone else changed these values. Replace them with yours?"
    );
    let own = "client 1: not set (yours: { speed 3 })";
    let other = "client 2: not set (after applying: { speed 3 })";
    assert_eq!(
        editor.description(),
        format!("{FILE}, {own}\n{FILE}, {other}")
    );
}

/// The host stores the options of an entry in an order of its own.
#[test]
fn a_changed_background_entry_goes_back_if_the_host_spells_it_differently() {
    let [x, y] = ["x", "y"].map(|value| link(&[("depth", "1"), ("example", value)]));
    let mut editor = background(&[&x, &y]);
    editor.respell = |section| {
        for entry in &mut section.children {
            entry.children.sort_by(|a, b| a.name.cmp(&b.name));
        }
    };
    editor.choose("plugin:2:yinz:link");
    editor.write(
        SESSION,
        json!({"folder": "", "options": "example z\ndepth 1"}),
    );
    editor.writes.clear();
    let z = link(&[("depth", "1"), ("example", "z")]);
    assert_eq!(entries(&editor), [x.clone(), z]);
    assert_eq!(removed(&mut editor), [""; 0]);
    editor.choose("plugin:2:yinz:link");
    editor.act("undo", json!({}));
    assert_eq!(editor.notice(), "yinz:link (session change undone)");
    assert_eq!(entries(&editor), [x, y]);
}

/// The advanced editor holds the changes until its review, and each entry stays itself there.
#[test]
fn a_background_entry_goes_back_after_the_advanced_editor_changed_it() {
    let [x, y] = ["x", "y"].map(|value| {
        let both = node("example", vec![json!(value), json!("more")], vec![]);
        node("yinz:link", vec![], vec![both])
    });
    let mut editor = background(&[&x, &y]);
    editor.choose_all(&["plugin:2:yinz:link", "advanced", "entry:0", "edit"]);
    let mut values = serde_json::Map::new();
    for field in editor.view["fields"].as_array().unwrap() {
        let value = match field["initialValue"].as_str() {
            Some("y") => "z",
            value => value.unwrap_or_default(),
        };
        values.insert(field["id"].as_str().unwrap().into(), json!(value));
    }
    editor.submit(Value::Object(values));
    while editor.title() != "Background plugins" {
        editor.esc();
    }
    editor.choose("review");
    editor.apply(SESSION);
    editor.writes.clear();
    assert_eq!(removed(&mut editor), [""; 0]);
    editor.choose("plugin:2:yinz:link");
    assert!(editor.description().contains("\nSaved: "));
    editor.act("undo", json!({}));
    assert_eq!(entries(&editor), [x, y]);
}

#[test]
fn a_plugin_that_runs_already_is_added_beside_its_other_entries() {
    let file = "file:///x/plugin.kdl";
    let with_options = |options: Vec<Node>| node(file, vec![], options);
    let state = || with("load_plugins", vec![leaf(file)]);
    let add = |state, options: &str, destination| {
        let mut editor = Editor::open(state, "load_plugins");
        editor.choose_all(&["add", "file"]);
        editor.submit(json!({"file": "/x/plugin.kdl"}));
        let line = "It is in the list already. This adds it again with other options.";
        assert!(editor.description().ends_with(line));
        editor.write(destination, json!({"folder": "", "options": options}));
        editor
    };
    let added = with_options(vec![variable("speed", "2")]);
    for destination in [SESSION, PERMANENT] {
        let editor = add(state(), "speed 2", destination);
        editor.written();
        assert_eq!(entries(&editor), [leaf(file), added.clone()]);
        if destination == PERMANENT {
            assert_eq!(saved(&editor), [leaf(file), added.clone()]);
        }
        // The same entry again changes nothing.
        add(state(), "", destination).unchanged();
    }
}

#[test]
fn the_advanced_editor_opens_the_background_entry_of_the_page() {
    let complex = |value: &str| {
        let both = node("example", vec![json!(value), json!("more")], vec![]);
        node("yinz:link", vec![], vec![both])
    };
    let state = with("load_plugins", vec![complex("x"), complex("y")]);
    for (row, value) in [("plugin:yinz:link", "x"), ("plugin:2:yinz:link", "y")] {
        let mut editor = Editor::open(state.clone(), "load_plugins");
        editor.choose_all(&[row, "advanced"]);
        editor.look();
        let shown = json!(editor.found).to_string() + &editor.view.to_string();
        let other = if value == "x" { "y" } else { "x" };
        assert!(shown.contains(&format!("{value} more")), "{shown}");
        assert!(!shown.contains(&format!("{other} more")), "{shown}");
    }
}

#[test]
fn a_built_in_background_plugin_comes_back_after_its_removal() {
    let state = with("load_plugins", vec![leaf("yinz:link")]);
    let mut editor = Editor::open(state, "load_plugins");
    editor.choose_all(&["plugin:yinz:link", "remove"]);
    editor.apply(SESSION);
    assert_eq!(entries(&editor), [""; 0].map(leaf));
    editor.writes.clear();
    editor.choose_all(&["add", "plugin:yinz:link"]);
    editor.submit(json!({"folder": "", "options": ""}));
    editor.written();
    assert_eq!(entries(&editor), [leaf("yinz:link")]);

    // A change says what it did, and not again that the plugin runs.
    for (values, text) in [
        (
            json!({"folder": "/src", "options": ""}),
            "link: folder changed",
        ),
        (
            json!({"folder": "/src", "options": "x 1"}),
            "link: options changed",
        ),
        (
            json!({"folder": "", "options": ""}),
            "link: folder and options changed",
        ),
    ] {
        editor.choose("plugin:yinz:link");
        editor.submit(values);
        assert_eq!(editor.notice(), format!("{text} (this session)"));
    }
}

#[test]
fn overlay_tabs_have_a_name_and_a_place() {
    let tab = |name: &str, label: &str| Node {
        properties: BTreeMap::from([("label".into(), json!(label))]),
        ..leaf(name)
    };
    let tabs = vec![tab("yinz:link", "Links"), tab("yinz:web", "Web")];
    let mut editor = Editor::open(with("overlay_tab_plugins", tabs), "overlay_tab_plugins");
    assert_eq!(editor.table()[0][..2], ["Links", "link"]);
    editor.choose_all(&["add", "plugin:files"]);
    assert_eq!(editor.field("label")["initialValue"], "");
    let error = editor.try_submit(json!({"label": " ", "place": "First"}));
    assert_eq!(error.unwrap_err(), "Tab name is required");
    editor.submit(json!({"label": "Files", "place": "2. After Links"}));
    assert_eq!(editor.notice(), "Overlay tab Files (this session)");
    let expected = [
        tab("yinz:link", "Links"),
        tab("files", "Files"),
        tab("yinz:web", "Web"),
    ];
    assert_eq!(entries(&editor), expected);

    editor.writes.clear();
    editor.choose("plugin:yinz:web");
    assert_eq!(editor.field("place")["initialValue"], "3. After Files");
    editor.submit(json!({"label": "Phone", "place": "First"}));
    editor.written();
    assert_eq!(entries(&editor)[0], tab("yinz:web", "Phone"));
    assert_eq!(entries(&editor).len(), 3);

    editor.writes.clear();
    editor.choose_all(&["plugin:files", "remove"]);
    editor.apply(SESSION);
    editor.written();
    assert_eq!(
        entries(&editor),
        [tab("yinz:web", "Phone"), tab("yinz:link", "Links")]
    );
}

#[test]
fn plugin_picker_prefers_an_alias_named_like_a_builtin() {
    let mut state = with("plugin_text_sizes", vec![]);
    let name = "yinz:multiple-select";
    for layer in state.clients.values_mut().chain([&mut state.saved]) {
        layer[0].children.push(location(name, "yinz:status-bar"));
    }
    let mut editor = Editor::open(state, "plugin_text_sizes");
    editor.choose("add");
    let initial = editor.view["actions"].as_array().unwrap();
    assert!(initial.iter().any(|row| row["id"] == "file"));
    let id = format!("plugin:{name}");
    let rows: Vec<_> = initial.iter().filter(|row| row["id"] == id).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["cells"][1], "yinz:status-bar");
    editor.choose(&id);
    assert!(editor.description().contains("A bar with one row"));
    editor.submit(json!({"size": "80% (compact)"}));
    assert_eq!(entries(&editor), [variable(name, "compact")]);
}

#[test]
fn text_sizes_offer_what_the_host_takes() {
    let state = with(
        "plugin_text_sizes",
        vec![variable("yinz:link", "80%"), variable("yinz:web", "87%")],
    );
    let mut editor = Editor::open(state, "plugin_text_sizes");
    assert_eq!(editor.table()[0][..2], ["link", "80% (compact)"]);
    assert_eq!(editor.table()[1][..2], ["web", "87%"]);
    editor.choose_all(&["add", "plugin:files"]);
    let options = editor.field("size")["options"].as_array().unwrap().clone();
    assert_eq!(options.len(), 13);
    assert_eq!(
        [&options[0], &options[3], &options[6]],
        ["50%", "80% (compact)", "110%"]
    );
    assert_eq!(editor.field("size")["initialValue"], "100% (normal)");
    editor.submit(json!({"size": "80% (compact)"}));
    assert_eq!(editor.notice(), "files: 80% (compact) (this session)");
    assert_eq!(entries(&editor)[2], variable("files", "compact"));

    editor.writes.clear();
    editor.choose("plugin:yinz:link");
    // The file says 80% where a new entry would say compact. That is no change.
    editor.submit(json!({"size": "80% (compact)"}));
    editor.unchanged();
    editor.choose("plugin:yinz:link");
    editor.submit(json!({"size": "125%"}));
    editor.written();
    assert_eq!(entries(&editor)[0], variable("yinz:link", "125%"));
}

#[test]
fn a_runner_shows_its_command_before_it_is_kept() {
    let mut python = variable("python", "python3");
    python.arguments.push(json!("-u"));
    let mut editor = Editor::open(
        with("plugin_runners", vec![python.clone()]),
        "plugin_runners",
    );
    assert_eq!(editor.table(), [["python", "python3 -u"]]);
    editor.choose("add");
    let typed = |name: &str, program: &str, arguments: &str, environment: &str| {
        json!({
            "name": name, "program": program, "arguments": arguments, "environment": environment,
        })
    };
    for (values, message) in [
        (typed("", "node", "", ""), "Name is required"),
        (
            typed("exec", "node", "", ""),
            "Name cannot be exec. Choose another one.",
        ),
        (typed("node", "", "", ""), "Program is required"),
        (
            typed("node", "..", "", ""),
            "Program: \"..\" is not a program",
        ),
        (
            typed("node", "node", "", "DEBUG"),
            "Environment: \"DEBUG\" has no = sign",
        ),
        (
            typed("node", "node", "", "=1"),
            "Environment: \"=1\" has no name",
        ),
        (
            typed("node", "node", "", "A B=1"),
            "Environment: the name \"A B\" cannot have spaces or line breaks",
        ),
        (
            typed("node", "node", "", "A=1\nA=2"),
            "Environment: A is there twice",
        ),
    ] {
        assert_eq!(editor.try_submit(values).unwrap_err(), message);
    }
    let form = editor.view.clone();
    let values = typed("node", "/usr/bin/node", "--title\nmy plugin", "API_KEY=x=y");
    editor.submit(values.clone());
    assert_eq!(
        editor.question(),
        "Yinz will run this program for plugins. Save it?"
    );
    assert_eq!(
        editor.description(),
        "Command: /usr/bin/node --title \"my plugin\""
    );
    assert!(editor.writes.is_empty());
    editor.back(&form);
    editor.submit(values);
    editor.approve();
    editor.written();
    let mut expected = variable("node", "/usr/bin/node");
    expected
        .arguments
        .extend([json!("--title"), json!("my plugin")]);
    expected.children = vec![section("env", vec![variable("API_KEY", "x=y")])];
    assert_eq!(entries(&editor), [python, expected]);

    // The same command needs no question. A list never shows the environment.
    editor.writes.clear();
    assert!(!json!(editor.table()).to_string().contains("x=y"));
    editor.choose("runner:node");
    assert_eq!(editor.field("environment")["initialValue"], "API_KEY=x=y");
    assert_eq!(
        editor.field("arguments")["initialValue"],
        "--title\nmy plugin"
    );
    editor.submit(typed(
        "js",
        "/usr/bin/node",
        "--title\nmy plugin",
        "API_KEY=x=y",
    ));
    editor.written();
    assert_eq!(entries(&editor)[1].name, "js");

    editor.writes.clear();
    editor.choose("runner:js");
    editor.submit(typed("python", "/usr/bin/node", "", ""));
    assert_eq!(
        editor.description(),
        "Command: /usr/bin/node\nThis replaces python: python3 -u"
    );
}

#[test]
fn a_change_that_another_client_made_meanwhile_is_not_lost() {
    let state = || with("env", vec![variable("A", "1"), variable("B", "1")]);
    // A change next to it stays without a question.
    let mut editor = Editor::open(state(), "env");
    editor.choose("variable:A");
    editor.state = with("env", vec![variable("A", "1"), variable("B", "theirs")]);
    editor.state.revision = "newer".into();
    editor.submit(json!({"name": "A", "value": "mine"}));
    editor.written();
    assert_eq!(
        entries(&editor),
        [variable("A", "mine"), variable("B", "theirs")]
    );
    // The same value asks, and Esc keeps theirs.
    let mut editor = Editor::open(state(), "env");
    editor.choose("variable:A");
    editor.state = with("env", vec![variable("A", "theirs"), variable("B", "1")]);
    editor.state.revision = "newer".into();
    editor.submit(json!({"name": "A", "value": "mine"}));
    assert_eq!(
        editor.question(),
        "Someone else changed these values. Replace them with yours?"
    );
    assert_eq!(
        editor.description(),
        "A, saved configuration: theirs (yours: mine)"
    );
    editor.esc();
    assert!(editor.writes.is_empty());
    assert_eq!(entries(&editor)[0], variable("A", "theirs"));
}

#[test]
fn session_changes_of_a_section_are_kept_or_taken_back() {
    let sizes = |a: &str| {
        let sizes = vec![variable("yinz:link", a), variable("yinz:web", "50%")];
        section("plugin_text_sizes", sizes)
    };
    let link = &["plugin_text_sizes", "yinz:link"];
    let mut state = layers(sizes("60%"), sizes("60%"), sizes("70%"));
    state.overrides = vec![set(link, Some(variable("yinz:link", "60%")))];
    let mut editor = Editor::open(state.clone(), "plugin_text_sizes");
    let ids = editor.look();
    assert_eq!(
        ids,
        [
            "add",
            "plugin:yinz:link",
            "plugin:yinz:web",
            "advanced",
            "keep",
            "undo-all"
        ]
    );
    editor.choose("keep");
    assert_eq!(editor.title(), "Plugin text sizes / save session changes");
    assert_eq!(editor.description(), "~ yinz:link: 70% → 60%");
    editor.apply(PERMANENT);
    assert_eq!(editor.notice(), "Plugin text sizes (saved)");
    editor.written();
    assert_eq!(editor.state.saved, [sizes("60%")]);
    assert!(!editor.offers("keep"));
    assert!(editor.offers("forget-all"));

    let mut editor = Editor::open(state.clone(), "plugin_text_sizes");
    editor.choose("undo-all");
    assert_eq!(
        editor.question(),
        "Undo session changes to Plugin text sizes?"
    );
    assert_eq!(editor.description(), "yinz:link: 60% → 70%");
    editor.approve();
    assert_eq!(
        editor.notice(),
        "Plugin text sizes (session changes undone)"
    );
    assert_eq!(editor.written().reset, [["plugin_text_sizes"]]);

    // One entry has its own button.
    let mut editor = Editor::open(state, "plugin_text_sizes");
    editor.choose("plugin:yinz:web");
    assert!(!editor.offers("undo"));
    editor.esc();
    editor.choose("plugin:yinz:link");
    assert!(editor.description().ends_with("\nSaved: 70%"));
    editor.act("undo", json!({}));
    assert_eq!(editor.notice(), "yinz:link (session change undone)");
    assert_eq!(editor.written().reset, [link]);
}

/// A row for each entry that is gone, after the others.
fn removed(editor: &mut Editor) -> Vec<String> {
    let rows = editor.table().into_iter();
    let rows = rows.skip_while(|cells| cells[1] != "Removed");
    rows.map(|cells| {
        assert_eq!(cells[1], "Removed");
        cells[0].clone()
    })
    .collect()
}

#[test]
fn the_first_variable_leaves_nothing_behind_once_it_is_forgotten() {
    let mut editor = Editor::open(with("env", vec![]), "env");
    editor.choose("add");
    editor.submit(json!({"name": "FOO", "value": "1"}));
    // The user's own file still decides every other variable.
    assert_eq!(
        editor.written().patches,
        [set(&["env", "FOO"], Some(variable("FOO", "1")))]
    );
    editor.writes.clear();
    editor.choose("variable:FOO");
    editor.act("forget", json!({}));
    assert_eq!(editor.notice(), "FOO (saved change forgotten)");
    assert_eq!(editor.written().reset, [["env", "FOO"]]);
    assert!(editor.state.managed.is_empty());
    assert!(entries(&editor).is_empty());
    assert!(!editor.offers("forget-all"));
}

/// An older Yinz wrote the whole section with its first entry.
#[test]
fn a_section_that_was_saved_whole_is_forgotten_with_its_only_entry() {
    let mut state = with("env", vec![variable("FOO", "1")]);
    state.managed = vec![vec!["env".into()]];
    let mut editor = Editor::open(state.clone(), "env");
    editor.choose("variable:FOO");
    editor.act("forget", json!({}));
    assert_eq!(editor.written().reset, [["env"]]);
    assert!(editor.state.managed.is_empty());

    // The others would be forgotten too.
    state.saved[1].children.push(variable("BAR", "2"));
    let mut editor = Editor::open(state, "env");
    editor.choose("variable:FOO");
    editor.act("forget", json!({}));
    assert_eq!(editor.written().reset, [["env", "FOO"]]);
}

#[test]
fn a_removed_variable_stays_in_the_list_until_it_is_restored() {
    let file = vec![variable("PAGER", "less"), variable("API_KEY", "abc")];
    let mut editor = Editor::open(with("env", file.clone()), "env");
    editor.file = vec![section("env", file.clone())];
    for name in ["PAGER", "API_KEY"] {
        editor.choose(&format!("variable:{name}"));
        editor.act("remove", json!({}));
        editor.submit(json!({}));
        assert_eq!(editor.notice(), format!("{name} removed (saved)"));
    }
    assert_eq!(removed(&mut editor), ["PAGER", "API_KEY"]);
    assert_eq!(
        editor.search("removed"),
        ["removed:PAGER", "removed:API_KEY"]
    );
    editor.search("");
    editor.choose("removed:API_KEY");
    let gone = "A saved change removed it.";
    assert_eq!(editor.title(), "Environment variables / API_KEY");
    assert_eq!(editor.description(), format!("{gone}\nWas: (hidden)"));
    editor.esc();
    editor.choose("removed:PAGER");
    assert_eq!(editor.description(), format!("{gone}\nWas: less"));
    assert_eq!(editor.view["submitLabel"], "Restore");
    editor.writes.clear();
    editor.submit(json!({}));
    assert_eq!(editor.notice(), "PAGER restored (saved)");
    let edit = editor.written();
    assert_eq!(edit.reset, [["env", "PAGER"]]);
    assert!(edit.patches.is_empty());
    assert_eq!(entries(&editor), [variable("PAGER", "less")]);
    assert_eq!(removed(&mut editor), ["API_KEY"]);

    // Nothing can bring back what the user's own file has lost too.
    editor.file.clear();
    editor.found.clear();
    assert_eq!(removed(&mut editor), [""; 0]);
}

/// Many variables have the same value, so a value does not tell which variable this was.
#[test]
fn taking_back_a_new_variable_brings_back_no_other_one() {
    let file = vec![variable("FOO", "1")];
    let mut editor = Editor::open(with("env", file.clone()), "env");
    editor.file = vec![section("env", file)];
    editor.choose("variable:FOO");
    editor.act("remove", json!({}));
    editor.submit(json!({}));
    editor.choose("add");
    editor.submit(json!({"name": "VERBOSE", "value": "1"}));
    editor.writes.clear();
    editor.choose("variable:VERBOSE");
    editor.act("forget", json!({}));
    assert_eq!(
        editor.notice(),
        "VERBOSE (saved change forgotten). Still removed: FOO."
    );
    assert_eq!(editor.written().reset, [["env", "VERBOSE"]]);
    assert!(entries(&editor).is_empty());
    assert_eq!(removed(&mut editor), ["FOO"]);
}

/// The location says which plugin it was, and the command which runner.
#[test]
fn taking_back_a_new_name_brings_the_old_one_back() {
    let rename = |location: &str| {
        let plugins = with("env", vec![]).saved[0].clone();
        let mut editor = Editor::open(with("env", vec![]), "plugins");
        editor.file = vec![plugins];
        editor.choose_all(&["plugin:mine", "remove"]);
        editor.apply(PERMANENT);
        editor.choose("plugin:files");
        editor.write(
            PERMANENT,
            json!({"name": "new", "location": location, "folder": "", "options": ""}),
        );
        editor.writes.clear();
        editor.choose("plugin:new");
        editor.act("forget", json!({}));
        editor
    };
    let mut editor = rename("yinz:strider");
    assert_eq!(
        editor.notice(),
        "new (saved change forgotten). files restored."
    );
    let expected = [["plugins", "files"], ["plugins", "new"]];
    let mut reset = editor.written().reset.clone();
    reset.sort();
    assert_eq!(reset, expected);
    assert_eq!(removed(&mut editor), ["mine"]);

    // Nothing says for certain that this was the same plugin.
    let mut editor = rename("yinz:web");
    assert_eq!(
        editor.notice(),
        "new (saved change forgotten). Still removed: mine, files."
    );
    assert_eq!(editor.written().reset, [["plugins", "new"]]);
    assert_eq!(removed(&mut editor), ["mine", "files"]);
}

#[test]
fn an_entry_that_only_the_session_removed_is_restored_for_the_session() {
    let sizes = vec![variable("files", "60%"), variable("yinz:web", "50%")];
    let mut editor = Editor::open(
        with("plugin_text_sizes", sizes.clone()),
        "plugin_text_sizes",
    );
    for name in ["files", "yinz:web"] {
        editor.choose(&format!("plugin:{name}"));
        editor.act("remove", json!({}));
        editor.submit(json!({}));
    }
    // Saving what the session has also saves that nothing is left.
    let mut saving = Editor::open(editor.state.clone(), "plugin_text_sizes");
    saving.choose("keep");
    assert_eq!(saving.description(), "- files: 60%\n- yinz:web: 50%");
    saving.apply(PERMANENT);
    assert_eq!(saving.notice(), "Plugin text sizes (saved)");
    let edit = saving.written();
    assert_eq!(edit.patches.len(), 2);
    assert!(edit.patches.iter().all(|patch| patch.node.is_none()));

    assert_eq!(removed(&mut editor), ["files", "web"]);
    editor.choose("removed:yinz:web");
    assert_eq!(
        editor.description(),
        "This session removed it. It is still saved.\nWas: 50%"
    );
    editor.writes.clear();
    editor.submit(json!({}));
    assert_eq!(editor.notice(), "web restored (this session)");
    let edit = editor.written();
    assert_eq!(edit.destination, Destination::Session);
    assert_eq!(edit.reset, [["plugin_text_sizes", "yinz:web"]]);
    assert_eq!(entries(&editor), [sizes[1].clone()]);
}

#[test]
fn a_removed_hook_says_so_in_its_own_row() {
    let hook = node("agent_waiting", vec![json!("files")], vec![]);
    let mut state = with("hooks", vec![]);
    state.saved[1].children = vec![hook.clone()];
    state.overrides = vec![set(&["hooks", "agent_waiting"], None)];
    let mut editor = Editor::open(state, "hooks");
    let rows = editor.table();
    assert_eq!(rows.len(), super::super::text::HOOKS.len());
    let rows: Vec<_> = rows.iter().filter(|row| row[1] == "Removed").collect();
    assert_eq!(rows.len(), 1);
    editor.choose("agent_waiting");
    editor.act("restore", json!({}));
    assert!(editor.notice().ends_with(" restored (this session)"));
    assert_eq!(entries(&editor), [hook]);
}

/// The question says what goes, and not only which section.
#[test]
fn the_question_before_a_reset_lists_the_changes() {
    let tab = |name: &str| node(name, vec![], vec![]);
    let mut state = with("overlay_tab_plugins", vec![tab("files"), tab("mine")]);
    state.saved[1].children.pop();
    let whole = state.clients["1"][1].clone();
    state.overrides = vec![set(&["overlay_tab_plugins"], Some(whole))];
    state.managed = vec![vec!["overlay_tab_plugins".into()]];
    let mut editor = Editor::open(state, "overlay_tab_plugins");
    editor.file = vec![section("overlay_tab_plugins", vec![tab("files")])];
    editor.choose("undo-all");
    assert_eq!(editor.description(), "Deletes: mine");
    editor.esc();
    editor.choose("forget-all");
    // The session loses its own entry too.
    assert_eq!(editor.description(), "Deletes: mine");
    editor.esc();
    editor.state.overrides.clear();
    let saved = editor.state.saved.clone();
    editor.state.clients.insert("1".into(), saved);
    editor.state.revision.push('+');
    editor.choose("forget-all");
    assert_eq!(editor.description(), "This changes no values.");
    editor.esc();
    editor.file = vec![section("overlay_tab_plugins", vec![tab("mine")])];
    editor.choose("forget-all");
    assert_eq!(editor.description(), "Deletes: files\nBrings back: mine");
}

/// The host drops the changes of the session together with the saved ones.
#[test]
fn the_question_before_saved_changes_go_names_the_changes_of_the_session_too() {
    let sizes = |sizes: &[(&str, &str)]| {
        let sizes = sizes.iter().map(|(name, size)| variable(name, size));
        section("plugin_text_sizes", sizes.collect())
    };
    let live = sizes(&[("saved", "60%"), ("both", "80%"), ("mine", "50%")]);
    let mut state = layers(
        live.clone(),
        live,
        sizes(&[("saved", "60%"), ("both", "70%")]),
    );
    let path = |name: &str| vec!["plugin_text_sizes".to_owned(), name.to_owned()];
    state.managed = vec![path("saved"), path("both")];
    state.overrides = vec![
        set(
            &["plugin_text_sizes", "both"],
            Some(variable("both", "80%")),
        ),
        set(
            &["plugin_text_sizes", "mine"],
            Some(variable("mine", "50%")),
        ),
    ];
    let mut editor = Editor::open(state, "plugin_text_sizes");
    editor.file = vec![sizes(&[("both", "90%")])];
    editor.choose("forget-all");
    assert_eq!(
        editor.description(),
        "Deletes: saved, mine\nboth: 70% → 90%\nThis session: both: 80% → 90%"
    );
    editor.approve();
    editor.written();
    let left = [sizes(&[("both", "90%")])];
    assert_eq!(editor.state.saved, left);
    assert_eq!(editor.state.clients["1"], left);
}

/// The forms have words of their own for some values.
#[test]
fn the_question_before_a_reset_shows_values_as_the_forms_do() {
    let split = |side: &str| {
        let mut split = leaf("NewPane");
        split.arguments = vec![json!(side)];
        section("Split right", vec![split])
    };
    let copy = section("Copy", vec![leaf("Copy")]);
    let menu = |items: Vec<Node>| section("context_menu", items);
    let now = menu(vec![split("down")]);
    let mut state = layers(now.clone(), now, menu(vec![copy.clone(), split("right")]));
    state.overrides = vec![
        set(&["context_menu", "Copy"], None),
        set(&["context_menu", "Split right"], Some(split("down"))),
    ];
    let mut editor = Editor::open(state, "context_menu");
    editor.choose("undo-all");
    assert_eq!(
        editor.description(),
        "Brings back: Copy\nSplit right / New pane: below → right"
    );
}

#[test]
fn a_save_says_which_entry_another_file_still_decides() {
    let mut state = with("env", vec![variable("A", "file"), variable("B", "b")]);
    let timing = yinz_plugin_sdk::types::configuration::timing::NEXT_SESSION;
    state.section_timing.insert("env".into(), timing.into());
    let mut editor = Editor::open(state, "env");
    editor.later = vec![set(&["env", "A"], Some(variable("A", "file")))];
    editor.choose("variable:A");
    editor.submit(json!({"name": "A", "value": "mine"}));
    assert_eq!(
        editor.notice(),
        "A (saved). Another configuration file still decides A. Applies when the next session starts."
    );
    editor.choose("variable:B");
    editor.submit(json!({"name": "B", "value": "mine"}));
    assert_eq!(
        editor.notice(),
        "B (saved). Applies when the next session starts."
    );
}

#[test]
fn a_question_mentions_the_order_only_where_it_means_something() {
    let shown = |name: &str| {
        let entries = vec![variable("a", "1"), variable("b", "2")];
        let path = [name.to_owned()];
        super::super::format::describe_values(&[section(name, entries)], &path, true)
    };
    assert_eq!(shown("overlay_tab_plugins"), "in the order a, b");
    assert_eq!(shown("env"), "a, b");
}

#[test]
fn save_section_rechecks_the_changes_before_showing_the_summary() {
    let sizes = |value| section("plugin_text_sizes", vec![variable("yinz:link", value)]);
    let state = layers(sizes("60%"), sizes("60%"), sizes("70%"));
    let mut editor = Editor::open(state, "plugin_text_sizes");
    let keep = editor.handle("keep");
    editor.state.clients.insert("1".into(), vec![sizes("80%")]);
    editor.state.revision.push('+');
    editor.execute(&keep, None).unwrap();
    assert_eq!(editor.description(), "~ yinz:link: 70% → 80%");
    editor.apply(PERMANENT);
    assert_eq!(
        editor.question(),
        "This change also replaces these values. Continue?"
    );
    assert!(editor.description().contains("client 2: 60%"));
    editor.approve();
    assert_eq!(editor.state.saved, [sizes("80%")]);
}

#[test]
fn variables_with_the_same_clipped_id_open_distinct_forms() {
    let names = ["X", "Y"].map(|suffix| format!("{}{suffix}", "A".repeat(171)));
    let variables = names.iter().map(|name| variable(name, name)).collect();
    let mut editor = Editor::open(with("env", variables), "env");
    let actions = editor.view["actions"].as_array().unwrap().clone();
    for name in names {
        let id = format!("variable:{name}");
        let row = actions.iter().find(|row| row["id"] == id).unwrap();
        editor.execute(&row["handle"], None).unwrap();
        assert_eq!(editor.field("name")["initialValue"], name);
        editor.esc();
        assert_eq!(editor.search(&name), [id]);
    }
}

#[test]
fn large_variable_tables_leave_room_for_commands_and_narrowing() {
    let name = |i| format!("V{i:02}{}", "𐐀".repeat(177));
    let value = "𐐀".repeat(180);
    let entries = (0..96).map(|i| variable(&name(i), &value)).collect();
    let mut editor = Editor::open(with("env", entries), "env");
    let initial = editor.view["actions"].as_array().unwrap();
    for id in ["add", "advanced", "status:more"] {
        assert!(initial.iter().any(|row| row["id"] == id));
    }
    let target = format!("variable:{}", name(95));
    assert!(initial.iter().all(|row| row["id"] != target));
    assert!(editor.search("V").contains(&"status:more".to_owned()));
    assert_eq!(editor.search("V95"), [target.as_str()]);
    editor.choose(&target);
    assert_eq!(editor.field("name")["initialValue"], name(95));
}

/// Distinct names can all have the same normalized spelling. Exercise both
/// entry points with the last name in file order, including beyond the row cap.
#[test]
fn tied_variable_names_open_from_the_list_and_home_search() {
    for (count, suffix) in [
        (80, "x".repeat(3193)),
        (96, "𐐀".repeat(330)),
        (128, "z".repeat(800)),
    ] {
        let mut names: Vec<_> = (0..count)
            .map(|n| {
                let mut name: String = (0..7)
                    .map(|bit| if n & (1 << bit) == 0 { 'A' } else { 'a' })
                    .collect();
                name.push_str(&suffix);
                name
            })
            .collect();
        names.sort();
        let target = names.last().unwrap();
        let entries = names.iter().map(|name| variable(name, "1")).collect();
        let mut editor = Editor::open(with("env", entries), "env");
        let initial = editor.view["actions"].as_array().unwrap();
        let ids: Vec<_> = initial
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .filter(|id| !matches!(id.as_str(), "add" | "advanced" | "status:more"))
            .collect();
        if count < RESULTS {
            assert_eq!(ids.len(), count);
            assert!(ids.iter().all(|id| id.len() < 100));
        } else {
            assert!(initial.iter().any(|row| row["id"] == "status:more"));
        }
        let found = editor.search(target);
        if count < RESULTS {
            assert_eq!(found.first(), ids.last());
        } else {
            assert!(!ids.contains(&found[0]));
        }
        editor.choose(&found[0]);
        assert_eq!(editor.field("name")["initialValue"], *target);
        editor.esc();
        editor.esc();
        let home = editor.search(target);
        assert!(home[0].len() < 100);
        assert_eq!(editor.search(target), home);
        editor.choose(&home[0]);
        assert_eq!(editor.field("name")["initialValue"], *target);
    }
}
