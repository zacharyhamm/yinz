use std::collections::BTreeMap;

use serde_json::{json, Value};
use yinz_config::{config::Config, editor};
use yinz_types::configuration::{ConfigurationSnapshot, Destination, Patch};

use crate::palette_tests::Palette;

fn node(name: &str, arguments: Value, children: Vec<Value>) -> Value {
    json!({"name": name, "arguments": arguments, "properties": {}, "children": children})
}

fn empty(name: &str) -> Value {
    node(name, json!([]), vec![])
}

fn snapshot() -> Value {
    let setting = node("mouse_mode", json!([true]), vec![]);
    json!({
        "action_properties": {}, "action_children": {}, "section_timing": {}, "sections": [], "templates": {},
        "revision": "revision-one", "notice": "Applied to this session", "overrides": [], "actions": [],
        "catalog": [{"name": "mouse_mode", "label": "mouse mode", "kind": "boolean", "choices": ["Enabled", "Disabled"],
            "minimum": null, "maximum": null, "help": "Mouse", "timing": "Applies to this session"}],
        "saved": [setting], "clients": {"1": [setting]},
    })
}

fn with_section(name: &str, root: Value) -> Value {
    let mut state = snapshot();
    state["sections"] = json!([name]);
    state["saved"] = json!([root]);
    state["clients"] = json!({"1": [root]});
    state
}

struct Editor {
    palette: Palette,
    view: Value,
}

impl Editor {
    fn new(state: Value, root: &str) -> Self {
        let palette = Palette::for_plugin(
            "configuration-palette",
            BTreeMap::from([
                ("InspectConfiguration".into(), state),
                ("EditConfiguration".into(), snapshot()),
            ]),
        );
        let mut result = Self {
            palette,
            view: Value::Null,
        };
        result
            .execute(result.palette.root("configuration"), Value::Null)
            .unwrap();
        result.palette.roots = result.view["actions"].as_array().unwrap().clone();
        result.choose(root);
        result
    }

    fn execute(&mut self, handle: Value, values: Value) -> Result<(), String> {
        let result = self.palette.execute(handle, values)?;
        self.view = if result["type"] == "view" {
            result["view"].clone()
        } else {
            result
        };
        if self.view["type"] == "actions" && !self.view["source"].is_null() {
            self.view["actions"] = json!(self.palette.discover(self.view["source"].clone(), ""));
        }
        Ok(())
    }

    fn choose(&mut self, id: &str) {
        self.choose_with_values(id, json!({}));
    }

    fn choose_with_values(&mut self, id: &str, values: Value) {
        let handle = self.view["actions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("missing action {id} in {}", self.view))["handle"]
            .clone();
        self.execute(handle, values).unwrap();
    }

    fn submit(&mut self, values: Value) {
        self.execute(self.view["handle"].clone(), values).unwrap();
    }

    fn writes(&self) -> Vec<Value> {
        self.palette
            .host
            .lock()
            .unwrap()
            .commands
            .iter()
            .filter_map(|command| command.get("EditConfiguration").cloned())
            .collect()
    }
}

#[test]
fn configuration_scalar_drafts_submit_value_and_destination_together() {
    let mut editor = Editor::new(snapshot(), "mouse_mode");
    assert_eq!(editor.view["title"], "mouse mode");
    assert_eq!(editor.view["description"], "Mouse");
    assert!(editor.writes().is_empty());
    assert_eq!(editor.view["fields"][0]["initialValue"], "Enabled");
    assert_eq!(editor.view["fields"][1]["initialValue"], "Apply to session");
    assert_eq!(editor.view["submitLabel"], "Apply change");
    editor.submit(json!({"value": "Disabled", "destination": "Apply to session"}));
    assert_eq!(editor.view["type"], "complete");
    assert_eq!(
        editor.writes(),
        [
            json!({"revision": "revision-one", "destination": "session", "reset": [],
        "patches": [{"path": ["mouse_mode"], "node": node("mouse_mode", json!([false]), vec![])}]})
        ]
    );
}

#[test]
fn configuration_ordered_binding_actions_keep_the_selected_order_in_the_draft() {
    let binding = node(
        "bind",
        json!(["Ctrl x"]),
        vec![empty("Copy"), empty("Quit")],
    );
    let root = node(
        "keybinds",
        json!([]),
        vec![node("normal", json!([]), vec![binding])],
    );
    let mut editor = Editor::new(with_section("keybinds", root), "keybinds");
    for choice in [
        "entry:0", "children", "entry:0", "children", "entry:0", "down",
    ] {
        editor.choose(choice);
    }
    assert!(editor.writes().is_empty());
    editor.choose("save");
    editor.submit(json!({"destination": "Apply to session"}));
    let writes = editor.writes();
    let children = &writes[0]["patches"][0]["node"]["children"];
    assert_eq!(children[0]["name"], "Quit");
    assert_eq!(children[1]["name"], "Copy");
}

#[test]
fn configuration_discovery_selects_repeated_groups_by_position() {
    let groups = ["normal", "locked"].map(|mode| {
        node(
            "shared_among",
            json!([mode]),
            vec![node(
                "bind",
                json!(["Ctrl a"]),
                vec![empty(if mode == "normal" { "Quit" } else { "Copy" })],
            )],
        )
    });
    let state = with_section("keybinds", node("keybinds", json!([]), groups.to_vec()));
    for id in [
        "keybinds:1:shared_among",
        "keybinds:1:shared_among:0:bind:[\"Ctrl a\"]",
    ] {
        let mut editor = Editor::new(state.clone(), id);
        if id.contains("bind:") {
            editor.choose("children");
            assert!(editor.view["actions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["label"].as_str().unwrap().contains("Copy")));
        } else {
            editor.choose("edit");
            assert!(editor.view["fields"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field["initialValue"] == "locked"));
        }
    }
}

#[test]
fn configuration_discovery_selects_second_separator_and_rejects_changed_revision() {
    let root = node(
        "context_menu",
        json!([]),
        vec![empty("separator"), empty("item"), empty("separator")],
    );
    let mut state = with_section("context_menu", root);
    let mut editor = Editor::new(state.clone(), "context_menu:2:separator");
    let original = editor.palette.root("context_menu:2:separator");
    editor.choose("remove");
    editor.submit(json!({}));
    editor.choose("save");
    editor.submit(json!({"destination": "Apply to session"}));
    assert_eq!(
        editor.writes()[0],
        json!({"revision": "revision-one", "destination": "session", "reset": [],
        "patches": [{"path": ["context_menu"], "node": node("context_menu", json!([]), vec![empty("separator"), empty("item")])}]})
    );
    state["revision"] = json!("revision-two");
    editor.palette.stub("InspectConfiguration", state);
    assert!(editor
        .execute(original, Value::Null)
        .unwrap_err()
        .contains("Configuration changed"));
}

#[test]
fn configuration_reload_retains_patches_and_permanent_scalar_reconciles_saved_and_effective() {
    for permanent in [false, true] {
        let effective = node("mouse_mode", json!([false]), vec![]);
        let unrelated = node("pane_frames", json!([false]), vec![]);
        let mut state = snapshot();
        state["clients"] = json!({"1": [effective, unrelated]});
        state["saved"]
            .as_array_mut()
            .unwrap()
            .push(node("pane_frames", json!([true]), vec![]));
        let mut editor = Editor::new(state, "mouse_mode");
        let mut fresh = snapshot();
        fresh["revision"] = json!("revision-two");
        editor.palette.stub("InspectConfiguration", fresh);
        editor.choose_with_values("reload", json!({"value": "Disabled"}));
        editor.submit(json!({}));
        editor.submit(
            json!({"destination": if permanent {"Save permanently"} else {"Apply to session"}}),
        );
        assert_eq!(
            editor.writes()[0],
            json!({"revision": "revision-two", "destination": if permanent {"permanent"} else {"session"}, "reset": [],
            "patches": if permanent {json!([{"path": ["mouse_mode"], "node": effective}])} else {json!([])}})
        );
    }
    for (saved, effective) in [(true, false), (false, true)] {
        let mut state = snapshot();
        state["saved"][0]["arguments"] = json!([saved]);
        state["clients"]["1"][0]["arguments"] = json!([effective]);
        let mut editor = Editor::new(state, "mouse_mode");
        editor.submit(json!({"value": "Enabled", "destination": "Save permanently"}));
        assert_eq!(
            editor.writes()[0]["patches"],
            json!([{"path": ["mouse_mode"], "node": node("mouse_mode", json!([true]), vec![])}])
        );
    }
}

fn binding(chords: &[&str], action: &str) -> Value {
    node("bind", json!(chords), vec![empty(action)])
}

#[test]
fn configuration_binding_replacement_and_edit_preserve_unrelated_session_overrides() {
    for add in [false, true] {
        let occupied = binding(
            if add {
                &["Ctrl b", "Ctrl c"]
            } else {
                &["Ctrl b"]
            },
            "Quit",
        );
        let root = |first| {
            node(
                "keybinds",
                json!([]),
                vec![node("normal", json!([]), vec![first, occupied.clone()])],
            )
        };
        let mut state = with_section("keybinds", root(binding(&["Ctrl a"], "Quit")));
        state["clients"] = json!({"1": [root(binding(&["Ctrl a"], "Copy"))]});
        state["templates"] = json!({"keybinds/*": [binding(&["Ctrl b"], "Copy")]});
        let mut editor = Editor::new(state, "keybinds");
        for choice in ["entry:0", "children"] {
            editor.choose(choice);
        }
        if add {
            for choice in ["add", "template:0"] {
                editor.choose(choice);
            }
            editor.submit(json!({"name": "bind", "arg:0": "Ctrl b"}));
            assert_eq!(editor.view["confirmation"], true);
            editor.submit(json!({}));
        } else {
            for choice in ["entry:1", "children", "entry:0", "edit"] {
                editor.choose(choice);
            }
            editor.submit(json!({"name": "Copy"}));
        }
        editor.choose("save");
        editor.submit(json!({"destination": "Save permanently"}));
        let patches = if add {
            json!([
                {"path": ["keybinds", "normal", "bind:[\"Ctrl b\",\"Ctrl c\"]"], "node": null},
                {"path": ["keybinds", "normal", "bind:[\"Ctrl c\"]"], "node": binding(&["Ctrl c"], "Quit")},
                {"path": ["keybinds", "normal", "bind:[\"Ctrl b\"]"], "node": binding(&["Ctrl b"], "Copy")},
            ])
        } else {
            json!([{ "path": ["keybinds", "normal", "bind:[\"Ctrl b\"]"], "node": binding(&["Ctrl b"], "Copy") }])
        };
        assert_eq!(
            editor.writes()[0],
            json!({"revision": "revision-one", "destination": "permanent", "reset": [], "patches": patches})
        );
    }
}

#[test]
fn configuration_scalar_reset_unset_and_startup_destination_preserve_host_timing() {
    let mut state = snapshot();
    state["catalog"][0]["timing"] = json!("On next session start");
    let mut editor = Editor::new(state.clone(), "mouse_mode");
    editor.choose("reset");
    assert_eq!(
        editor.view["fields"][0]["options"],
        json!(["Save permanently"])
    );
    editor.submit(json!({"destination": "Save permanently"}));
    assert_eq!(editor.writes()[0]["reset"], json!([["mouse_mode"]]));
    let mut editor = Editor::new(state, "mouse_mode");
    editor.choose("unset");
    assert_eq!(editor.view["confirmation"], true);
    editor.submit(json!({}));
    editor.submit(json!({"destination": "Save permanently"}));
    assert_eq!(
        editor.writes()[0]["patches"],
        json!([{"path": ["mouse_mode"], "node": null}])
    );
}

#[test]
fn configuration_number_fields_validate_integer_syntax_and_safe_range() {
    let mut state = snapshot();
    state["catalog"][0]["kind"] = json!("number");
    state["catalog"][0]["choices"] = json!([]);
    state["catalog"][0]["minimum"] = json!(0);
    state["catalog"][0]["maximum"] = json!(100);
    state["saved"][0]["arguments"] = json!([5]);
    state["clients"]["1"][0]["arguments"] = json!([5]);
    let mut editor = Editor::new(state, "mouse_mode");
    assert_eq!(editor.view["fields"][0]["type"], "input");
    assert_eq!(editor.view["fields"][0]["options"]["maximum"], 100);
    let handle = editor.view["handle"].clone();
    for invalid in ["", "1.5", " 3 ", "+3", "9007199254740992", "雪"] {
        assert!(
            editor
                .execute(handle.clone(), json!({"value": invalid}))
                .is_err(),
            "{invalid}"
        );
    }
    editor
        .execute(
            handle,
            json!({"value": "12", "destination": "Apply to session"}),
        )
        .unwrap();
    assert_eq!(
        editor.writes()[0]["patches"][0]["node"]["arguments"],
        json!([12])
    );
}

#[test]
fn configuration_submenu_excludes_theme_settings_and_sections() {
    let mut state = with_section("themes", node("themes", json!([]), vec![empty("custom")]));
    for name in [
        "theme",
        "theme_dark",
        "theme_light",
        "theme_dir",
        "explicit_theme_hue",
        "agent_theme_mapping",
    ] {
        let mut setting = state["catalog"][0].clone();
        setting["name"] = json!(name);
        state["catalog"].as_array_mut().unwrap().push(setting);
    }
    let editor = Editor::new(state, "mouse_mode");
    assert_eq!(
        editor
            .palette
            .roots
            .iter()
            .map(|action| action["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["mouse_mode"]
    );
    assert!(editor.writes().is_empty());
}

#[test]
fn configuration_explanations_cover_scalar_fields_and_keep_timing_in_details() {
    for (kind, value, choices) in [
        ("boolean", json!(true), json!([])),
        ("choice", json!("normal"), json!(["normal", "locked"])),
        ("number", json!(5), json!([])),
        ("file", json!("/bin/sh"), json!([])),
        ("directory", json!("/tmp"), json!([])),
    ] {
        let mut state = snapshot();
        state["catalog"][0]["kind"] = json!(kind);
        state["catalog"][0]["choices"] = choices;
        state["saved"][0]["arguments"] = json!([value]);
        state["clients"]["1"][0]["arguments"] = json!([value]);
        let mut editor = Editor::new(state, "mouse_mode");
        assert_eq!(editor.palette.roots[0]["label"], "mouse mode…");
        assert_eq!(editor.palette.roots[0]["description"], "");
        assert_eq!(editor.view["description"], "Mouse", "{kind}");
        editor.choose("state");
        let details = editor.view["text"].as_str().unwrap();
        assert!(details.contains("Applies to this session"));
        assert!(details.contains("Client 1"));
        assert!(editor.writes().is_empty());
    }
}

#[test]
fn configuration_sections_explain_themselves_in_nested_lists_and_forms() {
    for section in [
        "keybinds",
        "env",
        "plugins",
        "load_plugins",
        "hooks",
        "context_menu",
        "ui",
    ] {
        let root = node(section, json!([]), vec![empty("example")]);
        let mut editor = Editor::new(with_section(section, root), section);
        let description = editor.view["description"].clone();
        assert!(!description.as_str().unwrap().is_empty(), "{section}");
        editor.choose("entry:0");
        assert_eq!(editor.view["description"], description);
        editor.choose("edit");
        assert_eq!(editor.view["description"], description);
        assert!(editor.writes().is_empty());
    }
}

fn draft_snapshot(
    saved: &Config,
    effective: &Config,
    overrides: Vec<Patch>,
) -> ConfigurationSnapshot {
    let mut snapshot: ConfigurationSnapshot = serde_json::from_value(snapshot()).unwrap();
    snapshot.saved = editor::inspection_document(saved, None, false).unwrap();
    snapshot.clients = BTreeMap::from([(
        "1".into(),
        editor::inspection_document(effective, None, true).unwrap(),
    )]);
    snapshot.overrides = overrides;
    snapshot.sections = editor::SECTIONS
        .iter()
        .map(|&section| section.into())
        .collect();
    snapshot
}

#[test]
fn configuration_draft_reorder_round_trips_through_host_editor() {
    use yinz_builtins::configuration_drafts::{Draft, Scalar};

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.kdl");
    std::fs::write(
        &config_path,
        r#"
pane_frames true
overlay_tab_plugins {
    "yinz:configuration" label="Settings"
    "yinz:strider" label="Files"
}
"#,
    )
    .unwrap();
    let search = yinz_runtime::ConfigSearch::empty();
    let disk = editor::Disk::read(Some(&config_path), Some(dir.path()), &search).unwrap();
    let (_, saved, _) = disk.preview(&[], &[]).unwrap();
    let frames = Patch {
        path: vec!["pane_frames".into()],
        node: Some(serde_json::from_value(node("pane_frames", json!([false]), vec![])).unwrap()),
        reset: false,
    };
    let effective = editor::apply(&saved, std::slice::from_ref(&frames)).unwrap();
    let state = draft_snapshot(&saved, &effective, vec![frames.clone()]);
    let mut draft = Draft::open(&state, "1", "overlay_tab_plugins").unwrap();
    let root = draft.root().unwrap();
    draft
        .move_child(root.id(), root.children()[1].id(), 0)
        .unwrap();
    let expect_order = |config: &Config| {
        assert_eq!(
            config
                .overlay_tab_plugin_declarations()
                .into_iter()
                .map(|tab| (tab.location, tab.label))
                .collect::<Vec<_>>(),
            [
                ("yinz:strider".into(), "Files".into()),
                ("yinz:configuration".into(), "Settings".into())
            ]
        );
    };
    for destination in [Destination::Session, Destination::Permanent] {
        let edit = draft.edit(destination.clone()).unwrap().unwrap();
        assert_eq!(edit.revision, state.revision);
        assert_eq!(edit.patches.len(), 1);
        assert_eq!(edit.patches[0].path, ["overlay_tab_plugins"]);
        assert!(edit.patches[0].node.is_some());
        assert!(edit.reset.is_empty());
        if destination == Destination::Session {
            let mut overrides = vec![frames.clone()];
            overrides.extend(edit.patches);
            let effective = editor::apply(&saved, &overrides).unwrap();
            expect_order(&effective);
            assert_eq!(effective.options.pane_frames, Some(false));
        } else {
            let (_, preview, _) = disk.preview(&edit.patches, &edit.reset).unwrap();
            expect_order(&preview);
            assert_eq!(preview.options.pane_frames, Some(true));
            let effective = editor::apply(&preview, std::slice::from_ref(&frames)).unwrap();
            expect_order(&effective);
            assert_eq!(effective.options.pane_frames, Some(false));
        }
    }

    // The same effective order can come from queued session or managed edits.
    std::fs::write(
        &config_path,
        r#"
overlay_tab_plugins {
    "yinz:configuration" label="Settings"
}
"#,
    )
    .unwrap();
    let disk = editor::Disk::read(Some(&config_path), Some(dir.path()), &search).unwrap();
    let (_, base, _) = disk.preview(&[], &[]).unwrap();
    let entry = |location: &str, label: &str| Patch {
        path: vec!["overlay_tab_plugins".into(), location.into()],
        node: Some(
            serde_json::from_value(json!({"name": location, "properties": {"label": label}}))
                .unwrap(),
        ),
        reset: false,
    };
    let older = entry("yinz:strider", "Files");
    let later = entry("yinz:file-finder", "Find Files");
    let records = [older.clone(), later.clone()];
    let applied = editor::apply(&base, &records).unwrap();
    let (fragment, saved, underlay) = disk.preview(&records, &[]).unwrap();
    Config::try_write_editor_fragment(&disk.overlay, &fragment, underlay, || Ok(())).unwrap();
    let disk = editor::Disk::read(Some(&config_path), Some(dir.path()), &search).unwrap();
    let order = |config: &Config| {
        config
            .overlay_tab_plugin_declarations()
            .into_iter()
            .map(|tab| tab.location)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        order(&applied),
        ["yinz:configuration", "yinz:strider", "yinz:file-finder"]
    );
    assert_eq!(order(&saved), order(&applied));
    let replacement = entry("yinz:strider", "Browse");
    let (_, replayed, _) = disk
        .preview(std::slice::from_ref(&replacement), &[])
        .unwrap();
    assert_eq!(
        order(&replayed),
        ["yinz:configuration", "yinz:file-finder", "yinz:strider"]
    );
    assert_eq!(
        order(&editor::apply(&base, &[later, replacement]).unwrap()),
        order(&replayed)
    );
    for (destination, state) in [
        (
            Destination::Session,
            draft_snapshot(&base, &applied, records.to_vec()),
        ),
        (
            Destination::Permanent,
            draft_snapshot(&saved, &saved, vec![]),
        ),
    ] {
        let mut draft = Draft::open(&state, "1", "overlay_tab_plugins").unwrap();
        let id = draft.root().unwrap().children()[1].id();
        draft
            .set_property(id, "label", Scalar::Text, "Browse")
            .unwrap();
        let error = draft.edit(destination.clone()).unwrap_err().to_string();
        let expected = match destination {
            Destination::Session => "Missing configuration entry",
            Destination::Permanent => "Cannot preserve order",
        };
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn configuration_draft_repairs_check_nested_and_append_order_during_replay() {
    use yinz_builtins::configuration_drafts::{Draft, Scalar};

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.kdl");
    std::fs::write(
        &config_path,
        r#"
context_menu { A { WriteChars "a"; }; }
overlay_tab_plugins { "yinz:configuration" label="Settings"; }
"#,
    )
    .unwrap();
    let search = yinz_runtime::ConfigSearch::empty();
    let disk = editor::Disk::read(Some(&config_path), Some(dir.path()), &search).unwrap();
    let (_, base, _) = disk.preview(&[], &[]).unwrap();
    let action = |item, text| Patch {
        path: ["context_menu", item, "WriteChars"]
            .map(str::to_owned)
            .to_vec(),
        node: Some(serde_json::from_value(node("WriteChars", json!([text]), vec![])).unwrap()),
        reset: false,
    };
    let records = [
        action("B", "b"),
        action("C", "c"),
        Patch {
            path: ["context_menu", "B", "NoOp"].map(str::to_owned).to_vec(),
            node: Some(serde_json::from_value(node("NoOp", json!([]), vec![])).unwrap()),
            reset: false,
        },
    ];
    let (fragment, saved, underlay) = disk.preview(&records, &[]).unwrap();
    Config::try_write_editor_fragment(&disk.overlay, &fragment, underlay, || Ok(())).unwrap();
    let disk = editor::Disk::read(Some(&config_path), Some(dir.path()), &search).unwrap();
    let labels = |config: &Config| {
        let nodes = editor::inspection_document(config, None, false).unwrap();
        editor::find_node(&nodes, &["context_menu".into()])
            .unwrap()
            .children
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>()
    };
    let (_, replayed, _) = disk.preview(&[action("B", "updated")], &[]).unwrap();
    assert_eq!(labels(&saved), ["A", "B", "C"]);
    assert_eq!(labels(&replayed), ["A", "C", "B"]);
    let session_replay = editor::apply(
        &base,
        &[
            records[1].clone(),
            records[2].clone(),
            action("B", "updated"),
        ],
    )
    .unwrap();
    assert_eq!(labels(&session_replay), labels(&replayed));
    let (_, reset_replay, _) = disk.preview(&[], &[records[0].path.clone()]).unwrap();
    assert_eq!(labels(&reset_replay), ["A", "C", "B"]);
    assert_eq!(
        labels(&editor::apply(&base, &records[1..]).unwrap()),
        labels(&reset_replay)
    );
    for (destination, overrides) in [
        (Destination::Permanent, vec![]),
        (Destination::Session, records.to_vec()),
    ] {
        let state = draft_snapshot(&saved, &saved, overrides);
        let mut draft = Draft::open(&state, "1", "context_menu").unwrap();
        let write = draft.root().unwrap().children()[1].children()[0].id();
        draft.reset(write, true).unwrap();
        let error = draft.edit(destination.clone()).unwrap_err().to_string();
        assert!(error.contains("Cannot preserve order"), "{error}");
        draft.reset(write, false).unwrap();
        let last_write = draft.root().unwrap().children()[2].children()[0].id();
        draft.reset(last_write, true).unwrap();
        let edit = draft.edit(destination.clone()).unwrap().unwrap();
        assert_eq!(edit.reset, [records[1].path.clone()]);
        assert!(edit.patches.is_empty());
        draft.reset(last_write, false).unwrap();
        draft
            .set_argument(write, 0, Scalar::Text, "updated")
            .unwrap();
        let error = draft.edit(destination).unwrap_err().to_string();
        assert!(error.contains("Cannot preserve order"), "{error}");
    }

    let removal = Patch {
        node: None,
        ..records[0].clone()
    };
    let (_, replayed, _) = disk.preview(&[removal], &[]).unwrap();
    assert_eq!(labels(&replayed), ["A", "C", "B"]);
    let state = draft_snapshot(&saved, &saved, vec![]);
    let mut draft = Draft::open(&state, "1", "context_menu").unwrap();
    let item = &draft.root().unwrap().children()[1];
    let item_id = item.id();
    let write = item.children()[0].id();
    draft.remove(write).unwrap();
    let error = draft.edit(Destination::Permanent).unwrap_err().to_string();
    assert!(error.contains("Cannot preserve order"), "{error}");
    draft.remove(item_id).unwrap();
    let edit = draft.edit(Destination::Permanent).unwrap().unwrap();
    assert_eq!(edit.patches[0].path, ["context_menu", "B"]);
    let (_, replayed, _) = disk.preview(&edit.patches, &edit.reset).unwrap();
    assert_eq!(labels(&replayed), ["A", "C"]);

    let tab = |location, label| -> yinz_types::configuration::Node {
        serde_json::from_value(json!({"name": location, "properties": {"label": label}})).unwrap()
    };
    let files = Patch {
        path: vec!["overlay_tab_plugins".into(), "yinz:strider".into()],
        node: Some(tab("yinz:strider", "Files")),
        reset: false,
    };
    let effective = editor::apply(&base, std::slice::from_ref(&files)).unwrap();
    let state = draft_snapshot(&base, &effective, vec![files.clone()]);
    let mut draft = Draft::open(&state, "1", "overlay_tab_plugins").unwrap();
    let append = draft
        .stage_insert(
            draft.root().unwrap().id(),
            2,
            tab("yinz:file-finder", "Find Files"),
        )
        .unwrap();
    draft.apply(append, false).unwrap();
    let error = draft.edit(Destination::Permanent).unwrap_err().to_string();
    assert!(error.contains("Cannot preserve order"), "{error}");
    let edit = draft.edit(Destination::Session).unwrap().unwrap();
    assert_eq!(
        edit.patches[0].path,
        ["overlay_tab_plugins", "yinz:file-finder"]
    );
    let order = |config: &Config| {
        config
            .overlay_tab_plugin_declarations()
            .into_iter()
            .map(|tab| tab.location)
            .collect::<Vec<_>>()
    };
    let reconciled = editor::apply(&base, &edit.patches).unwrap();
    assert_eq!(
        order(&editor::apply(&reconciled, std::slice::from_ref(&files)).unwrap()),
        ["yinz:configuration", "yinz:file-finder", "yinz:strider"]
    );
    let staged = [vec![files], edit.patches].concat();
    assert_eq!(
        order(&editor::apply(&base, &staged).unwrap()),
        ["yinz:configuration", "yinz:strider", "yinz:file-finder"]
    );
}

#[test]
fn configuration_draft_repairs_reset_existing_session_menu_action() {
    use yinz_builtins::configuration_drafts::Draft;

    let base = Config::from_kdl(
        r#"
context_menu {
    A { NoOp; }
    B { WriteChars "saved"; NoOp; }
    C { WriteChars "c"; }
}
"#,
        None,
    )
    .unwrap();
    let action = |item, text| Patch {
        path: ["context_menu", item, "WriteChars"]
            .map(str::to_owned)
            .to_vec(),
        node: Some(serde_json::from_value(node("WriteChars", json!([text]), vec![])).unwrap()),
        reset: false,
    };
    let target = action("B", "temporary");
    let unrelated = action("C", "keep this override");
    let mut overrides = vec![target.clone(), unrelated.clone()];
    let effective = editor::apply(&base, &overrides).unwrap();
    let state = draft_snapshot(&base, &effective, overrides.clone());
    let mut draft = Draft::open(&state, "1", "context_menu").unwrap();
    let write = draft.root().unwrap().children()[1].children()[0].id();
    draft.reset(write, true).unwrap();
    let edit = draft.edit(Destination::Session).unwrap().unwrap();
    assert_eq!(edit.reset, [target.path]);
    assert!(edit.patches.is_empty());

    // Session staging drops the exact record and leaves no covering override to reset.
    overrides.retain(|record| !record.path.starts_with(&edit.reset[0]));
    assert_eq!(overrides, [unrelated]);
    let replayed = editor::apply(&base, &overrides).unwrap();
    let expected = Config::from_kdl(
        r#"
context_menu {
    A { NoOp; }
    B { WriteChars "saved"; NoOp; }
    C { WriteChars "keep this override"; }
}
"#,
        None,
    )
    .unwrap();
    assert_eq!(
        editor::inspection_document(&replayed, None, true).unwrap(),
        editor::inspection_document(&expected, None, true).unwrap()
    );
}

#[test]
fn configuration_draft_repairs_round_trip_repeated_menu_actions() {
    use yinz_builtins::configuration_drafts::Draft;

    let base = Config::from_kdl(r#"context_menu { A { WriteChars "first"; }; }"#, None).unwrap();
    let state = draft_snapshot(&base, &base, vec![]);
    let mut draft = Draft::open(&state, "1", "context_menu").unwrap();
    let item = &draft.root().unwrap().children()[0];
    let first = item.children()[0].id();
    let write = |text| serde_json::from_value(node("WriteChars", json!([text]), vec![])).unwrap();
    let append = draft.stage_insert(item.id(), 1, write("second")).unwrap();
    assert!(append.collisions().is_empty());
    let second = draft.apply(append, false).unwrap();
    assert_ne!(first, second);
    let replace = draft.stage_replace(first, write("updated")).unwrap();
    assert_eq!(draft.apply(replace, false).unwrap(), first);
    let actions = draft.root().unwrap().children()[0].children();
    assert_eq!([actions[0].id(), actions[1].id()], [first, second]);
    let edit = draft.edit(Destination::Session).unwrap().unwrap();
    assert_eq!(edit.patches.len(), 1);
    assert_eq!(edit.patches[0].path, ["context_menu", "A"]);
    let config = editor::apply(&base, &edit.patches).unwrap();
    let inspected = editor::inspection_document(&config, None, true).unwrap();
    let menu_item = editor::find_node(&inspected, &["context_menu".into(), "A".into()]).unwrap();
    assert_eq!(menu_item.children, [write("updated"), write("second")]);
}

#[test]
fn configuration_draft_repairs_round_trip_repeated_menu_labels() {
    use yinz_builtins::configuration_drafts::Draft;

    let base = Config::from_kdl(r#"context_menu { Open { WriteChars "first"; }; }"#, None).unwrap();
    let state = draft_snapshot(&base, &base, vec![]);
    let mut draft = Draft::open(&state, "1", "context_menu").unwrap();
    let root = draft.root().unwrap();
    let first = root.children()[0].id();
    let entry = |text| {
        serde_json::from_value(node(
            "Open",
            json!([]),
            vec![node("WriteChars", json!([text]), vec![])],
        ))
        .unwrap()
    };
    let append = draft.stage_insert(root.id(), 1, entry("second")).unwrap();
    assert!(append.collisions().is_empty());
    let second = draft.apply(append, false).unwrap();
    assert_ne!(first, second);
    let replace = draft.stage_replace(second, entry("updated")).unwrap();
    assert_eq!(draft.apply(replace, false).unwrap(), second);
    assert_eq!(draft.root().unwrap().children()[0].id(), first);
    let edit = draft.edit(Destination::Session).unwrap().unwrap();
    assert_eq!(edit.patches.len(), 1);
    assert_eq!(edit.patches[0].path, ["context_menu"]);
    let config = editor::apply(&base, &edit.patches).unwrap();
    let inspected = editor::inspection_document(&config, None, true).unwrap();
    let menu = editor::find_node(&inspected, &["context_menu".into()]).unwrap();
    assert_eq!(menu.children, [entry("first"), entry("updated")]);
}

#[test]
fn configuration_draft_repairs_replace_session_only_chords() {
    use yinz_builtins::configuration_drafts::{Draft, Scalar};

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.kdl");
    std::fs::write(
        &config_path,
        r#"keybinds clear-defaults=true { normal { bind "Ctrl c" { NoOp; }; }; }"#,
    )
    .unwrap();
    let search = yinz_runtime::ConfigSearch::empty();
    let disk = editor::Disk::read(Some(&config_path), Some(dir.path()), &search).unwrap();
    let (_, base, _) = disk.preview(&[], &[]).unwrap();
    let base_nodes = editor::inspection_document(&base, None, false).unwrap();
    let binding = |key, text| {
        let action = node("WriteChars", json!([text]), vec![]);
        serde_json::from_value(node("bind", json!([key]), vec![action])).unwrap()
    };
    let [neighbor, temporary] =
        [("Ctrl c", "neighbor"), ("Ctrl x", "temporary")].map(|(key, text)| Patch {
            path: vec![
                "keybinds".into(),
                "normal".into(),
                format!("bind:{}", json!([key])),
            ],
            node: Some(binding(key, text)),
            reset: false,
        });
    let overrides = vec![neighbor.clone(), temporary.clone()];
    let effective = editor::apply(&base, &overrides).unwrap();
    let state = draft_snapshot(&base, &effective, overrides);
    let mut draft = Draft::open(&state, "1", "keybinds").unwrap();
    let mode = &draft.root().unwrap().children()[0];
    let chord = mode
        .children()
        .iter()
        .find(|entry| Some(entry.node()) == temporary.node)
        .unwrap();
    let id = chord.id();
    let action = chord.children()[0].id();
    draft
        .set_argument(action, 0, Scalar::Text, "edited")
        .unwrap();
    for destination in [Destination::Session, Destination::Permanent] {
        assert!(draft
            .edit(destination)
            .unwrap_err()
            .to_string()
            .contains("Missing configuration entry"));
    }
    let updated = binding("Ctrl x", "edited");
    let replace = draft.stage_replace(id, updated.clone()).unwrap();
    assert_eq!(draft.apply(replace, false).unwrap(), id);
    for destination in [Destination::Session, Destination::Permanent] {
        let edit = draft.edit(destination.clone()).unwrap().unwrap();
        assert_eq!(
            edit.patches,
            [Patch {
                node: Some(updated.clone()),
                ..temporary.clone()
            }]
        );
        assert!(edit.reset.is_empty());
        let config = if destination == Destination::Permanent {
            let (_, saved, _) = disk.preview(&edit.patches, &edit.reset).unwrap();
            let saved_nodes = editor::inspection_document(&saved, None, false).unwrap();
            assert_eq!(
                editor::find_node(&saved_nodes, &temporary.path),
                Some(&updated)
            );
            assert_eq!(
                editor::find_node(&saved_nodes, &neighbor.path),
                editor::find_node(&base_nodes, &neighbor.path)
            );
            editor::apply(&saved, std::slice::from_ref(&neighbor)).unwrap()
        } else {
            editor::apply(&base, &[vec![neighbor.clone()], edit.patches].concat()).unwrap()
        };
        let inspected = editor::inspection_document(&config, None, true).unwrap();
        assert_eq!(
            editor::find_node(&inspected, &temporary.path),
            Some(&updated)
        );
        assert_eq!(
            editor::find_node(&inspected, &neighbor.path),
            neighbor.node.as_ref()
        );
    }
}
