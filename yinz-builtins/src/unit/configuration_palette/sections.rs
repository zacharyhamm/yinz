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
