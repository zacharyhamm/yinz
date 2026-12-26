//! The plugin list and the pages that choose a plugin from it.

use super::super::plugins::{location_text, read_location};
use super::*;

fn alias(name: &str, location: &str, options: Vec<Node>) -> Node {
    Node {
        children: options,
        ..self::location(name, location)
    }
}

fn option(name: &str, value: Value) -> Node {
    node(name, vec![value], vec![])
}

/// The plugin list, one other section, and the same for every layer.
fn with(plugins: Vec<Node>, other: Option<Node>) -> ConfigurationSnapshot {
    let list = section("plugins", plugins);
    let mut state = refreshed(list.clone());
    let nodes: Vec<_> = [Some(list), other].into_iter().flatten().collect();
    state.sections = nodes.iter().map(|node| node.name.clone()).collect();
    state.saved = nodes.clone();
    for client in state.clients.values_mut() {
        *client = nodes.clone();
    }
    state
}

fn entries(editor: &Editor, section: &str) -> Vec<Node> {
    let nodes = editor.state.clients["1"].iter();
    let mut nodes = nodes.filter(|node| node.name == section);
    nodes.next().unwrap().children.clone()
}

#[test]
fn the_list_shows_locations_as_paths_and_what_built_in_plugins_do() {
    let mut git = leaf("from-git");
    git.properties = [
        ("repo", "https://example.com/a/tool.git"),
        ("entrypoint", "plugin.kdl"),
    ]
    .map(|(name, value)| (name.to_owned(), json!(value)))
    .into();
    let state = with(
        vec![
            location("files", "yinz:strider"),
            location("mine", "file:///opt/my%20plugin/plugin.kdl"),
            git,
        ],
        None,
    );
    let mut editor = Editor::open(state, "plugins");
    assert_eq!(
        editor.table(),
        [
            [
                "files",
                "yinz:strider",
                "Browses files and folders, and opens them."
            ],
            ["mine", "/opt/my plugin/plugin.kdl", ""],
            ["from-git", "https://example.com/a/tool.git", ""],
        ]
    );
    assert_eq!(editor.search("browse"), ["plugin:files"]);
}

#[test]
fn a_new_plugin_needs_a_name_and_a_location() {
    let mut editor = Editor::open(with(vec![location("a", "yinz:link")], None), "plugins");
    editor.choose("add");
    assert_eq!(editor.title(), "Plugin list / add plugin");
    for id in ["name", "location", "folder", "options"] {
        assert_eq!(editor.field(id)["initialValue"], "", "{id}");
    }
    let typed = |name: &str, location: &str, options: &str| json!({"name": name, "location": location, "folder": "/src", "options": options});
    for (name, location, options, message) in [
        ("", "/x/plugin.kdl", "", "Name is required"),
        ("b", "", "", "Location is required"),
        (
            "b",
            "x/plugin.kdl",
            "",
            "Location: \"x/plugin.kdl\" is not a full path",
        ),
        (
            "b",
            "yinz:nothing",
            "",
            "Location: Yinz has no built-in plugin nothing",
        ),
        (
            "b",
            "/x/",
            "",
            "Location is a folder. Choose the plugin.kdl file in it.",
        ),
        ("b", "yinz:link", "color", "Options: color has no value"),
        ("b", "yinz:link", "a 1\na 2", "Options: a is there twice"),
        (
            "b",
            "yinz:link",
            "cwd /x",
            "Options cannot have cwd. Use the field Folder.",
        ),
    ] {
        let error = editor.try_submit(typed(name, location, options));
        assert_eq!(error.unwrap_err(), message);
    }
    editor.submit(typed(
        "b",
        "~/my plugins/plugin.kdl",
        "color dark blue\nfast true",
    ));
    assert_eq!(editor.notice(), "b: ~/my plugins/plugin.kdl (this session)");
    editor.written();
    let options = vec![
        option("cwd", json!("/src")),
        option("color", json!("dark blue")),
        option("fast", json!(true)),
    ];
    let expected = alias("b", "file:~/my%20plugins/plugin.kdl", options);
    assert_eq!(entries(&editor, "plugins")[1], expected);

    // A name that is taken asks first.
    editor.writes.clear();
    editor.choose("add");
    editor.submit(json!({"name": "a", "location": "yinz:web", "folder": "", "options": ""}));
    assert_eq!(editor.question(), "a is already in the list. Replace it?");
    assert_eq!(editor.description(), "Now: location=yinz:link");
    editor.approve();
    editor.written();
    let found = entries(&editor, "plugins");
    let found: Vec<_> = found.iter().map(|alias| &alias.name).collect();
    assert_eq!(found, ["a", "b"]);
}

#[test]
fn an_unchanged_form_keeps_how_the_file_spells_things() {
    let options = vec![option("size", json!("true")), option("cwd", json!("/x"))];
    let state = with(vec![alias("a", "file:/x/./plugin.kdl", options)], None);
    let mut editor = Editor::open(state, "plugins");
    editor.choose("plugin:a");
    assert_eq!(editor.title(), "Plugin list / a");
    assert_eq!(editor.field("location")["initialValue"], "/x/./plugin.kdl");
    assert_eq!(editor.field("options")["initialValue"], "size true");
    editor.submit(json!({
        "name": "a", "location": "/x/./plugin.kdl", "folder": "/x", "options": "size true\nnew 1",
    }));
    let node = editor.written().patches[0].node.clone().unwrap();
    assert_eq!(node.properties["location"], "file:/x/./plugin.kdl");
    assert_eq!(node.children[1], option("size", json!("true")));
    assert_eq!(node.children[2], option("new", json!("1")));
}

#[test]
fn a_git_plugin_checks_its_repository_file_and_version() {
    let mut editor = Editor::open(with(vec![], None), "plugins");
    editor.choose("add-git");
    assert_eq!(
        editor.field("follow")["options"],
        json!(["Default branch", "Branch", "Tag", "Commit"])
    );
    let typed = |repo: &str, entry: &str, follow: &str, revision: &str| {
        json!({
            "name": "tool", "repo": repo, "entry": entry, "follow": follow, "revision": revision,
            "folder": "", "options": "",
        })
    };
    let (repo, file) = ("https://example.com/tool.git", "ui/plugin.kdl");
    let version = "Version name needs Branch, Tag or Commit as the version. Or leave it empty.";
    for (values, message) in [
        (
            typed("", file, "Default branch", ""),
            "Repository is required",
        ),
        (
            typed("-x", file, "Default branch", ""),
            "Repository: \"-x\" is not an address or a folder",
        ),
        (
            typed(repo, "", "Default branch", ""),
            "Plugin file is required",
        ),
        (
            typed(repo, "/plugin.kdl", "Default branch", ""),
            "Plugin file: \"/plugin.kdl\" is not a path inside the repository",
        ),
        (
            typed(repo, "../plugin.kdl", "Default branch", ""),
            "Plugin file: \"../plugin.kdl\" is not a path inside the repository",
        ),
        (
            typed(repo, "main.rs", "Default branch", ""),
            "Plugin file: \"main.rs\" does not end in plugin.kdl",
        ),
        (typed(repo, file, "Default branch", "main"), version),
        (
            typed(repo, file, "Tag", ""),
            "Version name is required for tag",
        ),
        (
            typed(repo, file, "Commit", "main"),
            "Version name: \"main\" is not the ID of a commit,",
        ),
    ] {
        let error = editor.try_submit(values).unwrap_err();
        assert!(error.starts_with(message), "{error}");
    }
    editor.submit(typed(repo, file, "Tag", "v2"));
    let node = editor.written().patches[0].node.clone().unwrap();
    let expected = [("repo", repo), ("entrypoint", file), ("tag", "v2")];
    let expected = expected.map(|(name, value)| (name.to_owned(), json!(value)));
    assert_eq!(node.properties, expected.into());
    // The version changes without leaving the old one behind.
    editor.writes.clear();
    editor.choose("plugin:tool");
    assert_eq!(editor.field("follow")["initialValue"], "Tag");
    assert_eq!(editor.field("revision")["initialValue"], "v2");
    editor.submit(typed(repo, file, "Branch", "main"));
    let node = editor.written().patches[0].node.clone().unwrap();
    assert!(!node.properties.contains_key("tag"));
    assert_eq!(node.properties["branch"], "main");
}

#[test]
fn a_changed_plugin_says_what_changed() {
    let state = with(vec![location("a", "yinz:link")], None);
    let form = |name: &str, location: &str, folder: &str, options: &str| json!({"name": name, "location": location, "folder": folder, "options": options});
    for (values, text) in [
        (form("a", "yinz:link", "", "x 1"), "a: options changed"),
        (form("a", "yinz:link", "/src", ""), "a: folder changed"),
        (
            form("a", "yinz:link", "/src", "x 1"),
            "a: folder and options changed",
        ),
        (form("b", "yinz:link", "", ""), "a renamed to b"),
        (form("a", "yinz:web", "", "x 1"), "a: yinz:web"),
    ] {
        let mut editor = Editor::open(state.clone(), "plugins");
        editor.choose("plugin:a");
        editor.submit(values);
        assert_eq!(editor.notice(), format!("{text} (this session)"));
    }
}

#[test]
fn a_plugin_file_that_is_not_there_yet_is_mentioned() {
    let sentence = yinz_plugin_sdk::types::configuration::MISSING_PLUGIN;
    let mut editor = Editor::open(with(vec![], None), "plugins");
    editor.notice = format!("Applied to this session; {sentence}");
    editor.choose("add");
    editor.submit(json!({
        "name": "a", "location": "/x/plugin.kdl", "folder": "", "options": "",
    }));
    let notice = format!("a: /x/plugin.kdl (this session). {sentence}.");
    assert!(editor.notice().starts_with(&notice), "{}", editor.notice());
}

#[test]
fn a_plugin_in_use_says_where_before_it_goes() {
    let mut launch = leaf("LaunchOrFocusPlugin");
    launch.arguments = vec![json!("files")];
    let key = node("bind", vec![json!("Alt f")], vec![launch]);
    let keys = section("keybinds", vec![section("normal", vec![key])]);
    let state = with(vec![location("files", "yinz:strider")], Some(keys));
    let mut editor = Editor::open(state.clone(), "plugins");
    editor.choose_all(&["plugin:files", "remove"]);
    assert_eq!(editor.title(), "Remove files?");
    assert_eq!(
        editor.description(),
        "Now: location=yinz:strider\nThese still use it: Alt f in Normal mode."
    );
    editor.apply(SESSION);
    assert_eq!(editor.notice(), "files removed (this session)");
    editor.written();

    let mut editor = Editor::open(state, "plugins");
    editor.choose("plugin:files");
    let renamed =
        json!({"name": "browser", "location": "yinz:strider", "folder": "", "options": ""});
    editor.submit(renamed);
    assert_eq!(
        editor.question(),
        "These still use the name files. Rename it anyway?"
    );
    assert_eq!(editor.description(), "Alt f in Normal mode");
    editor.approve();
    editor.written();
    assert_eq!(
        entries(&editor, "plugins"),
        [location("browser", "yinz:strider")]
    );
}

/// A hook names the plugin that the reset deletes.
#[test]
fn a_reset_that_deletes_a_plugin_in_use_asks_first() {
    let hooks = section(
        "hooks",
        vec![node("agent_exit", vec![json!("foo")], vec![])],
    );
    let uses = "Hooks: Agent exited";
    for (id, question, all) in [
        (
            "forget",
            "Forget saved change to foo?",
            "Forget saved changes to Plugin list?",
        ),
        (
            "undo",
            "Undo session change to foo?",
            "Undo session changes to Plugin list?",
        ),
    ] {
        let mut state = with(vec![location("foo", "yinz:link")], Some(hooks.clone()));
        let path = ["plugins", "foo"];
        if id == "undo" {
            state.saved[0].children.clear();
            state.overrides = vec![set(&path, Some(location("foo", "yinz:link")))];
        } else {
            state.managed = vec![path.map(str::to_owned).into()];
        }
        let mut editor = Editor::open(state.clone(), "plugins");
        editor.choose("plugin:foo");
        editor.act(id, json!({}));
        assert_eq!(editor.question(), question);
        let lines = format!("Deletes: foo\nThese still use foo: {uses}");
        assert_eq!(editor.description(), lines);
        assert!(editor.writes.is_empty());
        editor.approve();
        assert_eq!(editor.written().reset, [path]);

        let mut editor = Editor::open(state.clone(), "plugins");
        editor.choose(&format!("{id}-all"));
        assert_eq!(editor.question(), all);
        assert_eq!(editor.description(), lines);

        // Nothing uses it, or it only goes back to an earlier location.
        let mut free = state.clone();
        for nodes in free.clients.values_mut().chain([&mut free.saved]) {
            nodes[1].children.clear();
        }
        let mut editor = Editor::open(free, "plugins");
        editor.choose("plugin:foo");
        editor.act(id, json!({}));
        editor.written();
        let below = vec![location("foo", "yinz:web")];
        state.saved[0].children = match id {
            "undo" => below.clone(),
            _ => state.saved[0].children.clone(),
        };
        let mut editor = Editor::open(state, "plugins");
        editor.file = vec![section("plugins", below)];
        editor.choose("plugin:foo");
        editor.act(id, json!({}));
        editor.written();
    }
}

#[test]
fn saving_a_plugin_that_was_renamed_in_the_session_removes_the_old_name() {
    let hook = |plugin: &str| node("agent_exit", vec![json!(plugin)], vec![]);
    let hooks = section("hooks", vec![hook("foo")]);
    let values = |name: &str, options: &str| json!({"name": name, "location": "yinz:link", "folder": "", "options": options});
    let state = with(vec![location("foo", "yinz:link")], Some(hooks));
    let mut editor = Editor::open(state, "plugins");
    editor.choose("plugin:foo");
    editor.submit(values("bar", ""));
    editor.approve();
    // The session's hook has the new name, and the saved one does not.
    for nodes in editor.state.clients.values_mut() {
        let hooks = nodes.iter_mut().find(|node| node.name == "hooks");
        hooks.unwrap().children = vec![hook("bar")];
    }
    editor.writes.clear();
    let renamed = editor.state;
    for (options, message) in [("", "bar: yinz:link"), ("x 1", "bar: options changed")] {
        let mut editor = Editor::open(renamed.clone(), "plugins");
        editor.choose("plugin:bar");
        editor.write(PERMANENT, values("bar", options));
        assert_eq!(
            editor.question(),
            "The saved configuration still uses the name foo. Remove it?"
        );
        assert_eq!(editor.description(), "Hooks: Agent exited");
        assert!(editor.writes.is_empty());
        editor.approve();
        assert!(
            editor.notice().ends_with(" (saved). foo removed."),
            "{message}: {}",
            editor.notice()
        );
        editor.written();
        let names = |nodes: &[Node]| {
            let list = nodes.iter().find(|node| node.name == "plugins");
            let names = list.unwrap().children.iter();
            names.map(|plugin| plugin.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(&editor.state.saved), ["bar"]);
        assert_eq!(names(&editor.state.clients["1"]), ["bar"]);
        assert!(editor.state.overrides.is_empty());
    }
}

#[test]
fn removing_the_plugin_behind_these_pages_asks_first() {
    let question = "These configuration pages stop working without this plugin. Continue?";
    let pages = "configuration-palette";
    let background = section("load_plugins", vec![leaf(pages), leaf("yinz:web")]);
    let state = with(
        vec![location(pages, "yinz:configuration-palette")],
        Some(background),
    );
    for (name, destination) in [("load_plugins", SESSION), ("plugins", PERMANENT)] {
        let mut editor = Editor::open(state.clone(), name);
        editor.choose_all(&["plugin:configuration-palette", "remove"]);
        editor.apply(destination);
        assert_eq!(editor.question(), question);
        assert!(editor.writes.is_empty());
        editor.approve();
        editor.written();
    }
    // Another plugin behind the name breaks the pages too.
    let mut editor = Editor::open(state.clone(), "plugins");
    editor.choose("plugin:configuration-palette");
    editor.submit(json!({"name": pages, "location": "yinz:web", "folder": "", "options": ""}));
    assert_eq!(editor.question(), question);
    // The rest of the list does not matter to them.
    let mut editor = Editor::open(state, "load_plugins");
    editor.choose_all(&["plugin:yinz:web", "remove"]);
    editor.apply(SESSION);
    editor.written();
}

#[test]
fn locations_read_back_as_they_are_shown() {
    for (typed, stored) in [
        ("yinz:strider", "yinz:strider"),
        ("/a/plugin.kdl", "file:///a/plugin.kdl"),
        ("~/a b/plugin.kdl", "file:~/a%20b/plugin.kdl"),
        ("/50%/#1?/plugin.kdl", "file:///50%25/%231%3F/plugin.kdl"),
        ("/ä/plugin.kdl", "file:///%C3%A4/plugin.kdl"),
    ] {
        let location = read_location(typed, "Location").unwrap();
        assert_eq!(location, stored);
        assert_eq!(location_text(&location), typed);
    }
    assert_eq!(
        read_location(" file:///a%20b/plugin.kdl ", "Location").unwrap(),
        "file:///a%20b/plugin.kdl"
    );
    // A stray percent sign is a part of the path.
    assert_eq!(location_text("file:/a%zz"), "/a%zz");
}

/// With other values it can be another plugin, so the message only says what is still there.
#[test]
fn saving_a_plugin_that_was_renamed_and_changed_names_the_old_one() {
    let values = |folder: &str| json!({"name": "bar", "location": "yinz:link", "folder": folder, "options": ""});
    let state = with(vec![location("foo", "yinz:link")], None);
    let mut editor = Editor::open(state, "plugins");
    editor.choose("plugin:foo");
    editor.submit(values("/tmp"));
    editor.writes.clear();
    editor.choose("plugin:bar");
    editor.write(PERMANENT, values("/tmp"));
    assert!(
        editor.notice().ends_with(" (saved). foo is still saved."),
        "{}",
        editor.notice()
    );
    editor.written();
    let plugins = &editor.state.saved[0].children;
    let names: Vec<_> = plugins.iter().map(|plugin| plugin.name.as_str()).collect();
    assert_eq!(names, ["foo", "bar"]);
}
