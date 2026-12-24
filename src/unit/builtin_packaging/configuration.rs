use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use serde_json::{json, Value};
use yinz_builtins::configuration_drafts::{Commit, Draft, Layer, NodeId, Pending, Scalar};
use yinz_config::{config::Config, editor};
use yinz_types::configuration::{ConfigurationSnapshot, Destination, Edit, Node, Patch};

fn node(name: &str, arguments: Value, children: Vec<Value>) -> Value {
    json!({"name": name, "arguments": arguments, "properties": {}, "children": children})
}

fn draft_snapshot(
    saved: &Config,
    effective: &Config,
    overrides: Vec<Patch>,
) -> ConfigurationSnapshot {
    ConfigurationSnapshot {
        revision: "revision-one".into(),
        saved: editor::inspection_document(saved, None, false).unwrap(),
        clients: BTreeMap::from([(
            "1".into(),
            editor::inspection_document(effective, None, true).unwrap(),
        )]),
        overrides,
        notice: String::new(),
        catalog: editor::catalog().into_iter().map(Into::into).collect(),
        actions: editor::action_templates(saved).unwrap(),
        action_properties: editor::snapshot_action_properties(),
        action_children: editor::action_children(),
        sections: editor::SECTIONS
            .iter()
            .map(|&section| section.into())
            .collect(),
        section_timing: BTreeMap::new(),
        templates: editor::templates(saved).unwrap(),
    }
}

#[test]
fn configuration_draft_reorder_round_trips_through_host_editor() {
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
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "overlay_tab_plugins").unwrap();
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
        let mut draft = Draft::open(Rc::new(state.clone()), "1", "overlay_tab_plugins").unwrap();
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
        let mut draft = Draft::open(Rc::new(state.clone()), "1", "context_menu").unwrap();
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
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "context_menu").unwrap();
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

    let tab = |location, label| -> Node {
        serde_json::from_value(json!({"name": location, "properties": {"label": label}})).unwrap()
    };
    let files = Patch {
        path: vec!["overlay_tab_plugins".into(), "yinz:strider".into()],
        node: Some(tab("yinz:strider", "Files")),
        reset: false,
    };
    let effective = editor::apply(&base, std::slice::from_ref(&files)).unwrap();
    let state = draft_snapshot(&base, &effective, vec![files.clone()]);
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "overlay_tab_plugins").unwrap();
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
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "context_menu").unwrap();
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
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "context_menu").unwrap();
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
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "context_menu").unwrap();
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
    let mut draft = Draft::open(Rc::new(state.clone()), "1", "keybinds").unwrap();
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

/// What the files hold, the configuration they give, and what the host offers to edit in it.
type Files = (editor::Disk, Config, ConfigurationSnapshot);

/// The host after an edit, what it shows then, and what it would write to the managed file.
type Staged = (Host, ConfigurationSnapshot, Option<(String, Config)>);

/// A session with real configuration files that applies edits in the order the server does.
struct Host {
    dir: tempfile::TempDir,
    clients: BTreeMap<String, Config>,
    overrides: Vec<Patch>,
    /// The files and what they say. Reading them takes most of the time.
    read: RefCell<Option<Rc<Files>>>,
}

impl Host {
    /// Client 2 starts with the settings of `second` on top of the files.
    fn new(config: &str, second: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.kdl"), config).unwrap();
        let mut host = Self {
            dir,
            clients: BTreeMap::new(),
            overrides: vec![],
            read: RefCell::default(),
        };
        let saved = host.saved();
        let other = Config::from_kdl(second, Some(saved.clone())).unwrap();
        host.clients = BTreeMap::from([("1".into(), saved), ("2".into(), other)]);
        host
    }

    fn file(&self, name: &str, text: &str) {
        let directory = self.dir.path().join("config.d");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(name), text).unwrap();
        self.read.take();
    }

    fn read(&self) -> Rc<Files> {
        let mut read = self.read.borrow_mut();
        let read = read.get_or_insert_with(|| {
            let disk = editor::Disk::read(
                Some(&self.dir.path().join("config.kdl")),
                Some(self.dir.path()),
                &yinz_runtime::ConfigSearch::empty(),
            )
            .unwrap();
            let (_, saved, _) = disk.preview(&[], &[]).unwrap();
            let shown = draft_snapshot(&saved, &saved, vec![]);
            Rc::new((disk, saved, shown))
        });
        read.clone()
    }

    fn saved(&self) -> Config {
        self.read().1.clone()
    }

    fn client(&self, id: &str) -> Config {
        editor::apply(&self.clients[id], &self.overrides).unwrap()
    }

    fn inspect(&self) -> ConfigurationSnapshot {
        self.inspect_with(&self.saved())
    }

    fn inspect_with(&self, saved: &Config) -> ConfigurationSnapshot {
        self.try_inspect_with(saved).unwrap()
    }

    fn try_inspect_with(&self, saved: &Config) -> Result<ConfigurationSnapshot, String> {
        let mut state = self.read().2.clone();
        state.overrides.clone_from(&self.overrides);
        state.saved = editor::inspection_document(saved, None, false)?;
        state.clients = self
            .clients
            .iter()
            .map(|(id, config)| {
                let config = editor::apply(config, &self.overrides)?;
                Ok((
                    id.clone(),
                    editor::inspection_document(&config, None, true)?,
                ))
            })
            .collect::<Result<_, String>>()?;
        Ok(state)
    }

    fn stage(&self, edit: &Edit) -> Staged {
        self.try_stage(edit).unwrap()
    }

    fn try_stage(&self, edit: &Edit) -> Result<Staged, String> {
        let patches = editor::normalize_patches(&edit.patches)?;
        let expanded = |path: &Vec<String>| editor::expand_binding_paths(path).unwrap();
        let reset: Vec<_> = edit.reset.iter().flat_map(expanded).collect();
        let patched = patches.iter().map(|patch| patch.path.clone());
        let touched: Vec<_> = patched.chain(reset.iter().cloned()).collect();
        let mut staged = Self {
            dir: tempfile::tempdir().unwrap(),
            clients: self.clients.clone(),
            overrides: self.overrides.clone(),
            read: RefCell::new(Some(self.read())),
        };
        staged
            .overrides
            .retain(|old| !touched.iter().any(|path| old.path.starts_with(path)));
        for path in &touched {
            let mut overrides = staged.overrides.iter();
            if overrides.any(|old| path.starts_with(&old.path)) {
                staged.overrides.push(Patch {
                    path: path.clone(),
                    node: None,
                    reset: true,
                });
            }
        }
        if edit.destination == Destination::Session {
            staged.overrides.extend(patches);
            let snapshot = staged.try_inspect_with(&self.saved())?;
            return Ok((staged, snapshot, None));
        }
        let (fragment, saved, underlay) = self.read().0.preview(&patches, &reset)?;
        // The server looks the paths up in the whole document. Writing out every bundled theme
        // takes nine tenths of an edit here, and no test edits one, so list them by name.
        let edits_theme = |path: &Vec<String>| path.first().is_some_and(|root| root == "themes");
        assert!(!touched.iter().any(edits_theme), "themes are not read here");
        let nodes = editor::inspection_document(&saved, None, false)?;
        let saved_patches: Vec<_> = touched
            .iter()
            .map(|path| Patch {
                path: path.clone(),
                node: editor::find_node(&nodes, path).cloned(),
                reset: false,
            })
            .collect();
        for config in staged.clients.values_mut() {
            *config = editor::apply(config, &saved_patches)?;
        }
        let snapshot = staged.try_inspect_with(&saved)?;
        Ok((staged, snapshot, Some((fragment, underlay))))
    }

    fn write(&mut self, edit: &Edit) {
        let (staged, _, write) = self.stage(edit);
        if let Some((fragment, underlay)) = write {
            let overlay = &self.read().0.overlay;
            Config::try_write_editor_fragment(overlay, &fragment, underlay, || Ok(())).unwrap();
            self.read.take();
        }
        self.clients = staged.clients;
        self.overrides = staged.overrides;
    }

    /// Answer the requests of a commit, as the palette does.
    fn commit(&self, draft: &Draft, destination: Destination) -> Commit {
        self.try_commit(draft, destination).unwrap()
    }

    fn try_commit(&self, draft: &Draft, destination: Destination) -> Result<Commit, String> {
        self.settle(
            draft
                .commit(destination)
                .map_err(|error| error.to_string())?,
        )
    }

    fn settle(&self, mut pending: Pending) -> Result<Commit, String> {
        let text = |error: &dyn std::fmt::Display| error.to_string();
        loop {
            let preview = match pending {
                Pending::Ready(commit) => return Ok(commit),
                Pending::Preview(preview) => preview,
            };
            pending = match self.try_stage(&preview.request()) {
                Ok((_, after, _)) => preview.finish(&after).map_err(|error| text(&error))?,
                Err(refusal) => {
                    let next = preview.refused().map_err(|error| text(&error))?;
                    next.ok_or(refusal)?
                },
            };
        }
    }

    fn draft(&self, name: &str) -> Draft {
        Draft::open(Rc::new(self.inspect()), "1", name).unwrap()
    }
}

/// The name and layer of every value that a commit replaces.
fn replaced(commit: &Commit) -> Vec<(String, Layer)> {
    let replaces = commit.replaces().iter();
    replaces
        .map(|value| (value.path.join("/"), value.layer.clone()))
        .collect()
}

fn child(draft: &Draft, name: &str) -> NodeId {
    let children = draft.root().unwrap().children();
    let found = children.iter().find(|child| child.node().name == name);
    found.unwrap_or_else(|| panic!("no {name}")).id()
}

fn set_property(draft: &mut Draft, name: &str, property: &str, value: &str) {
    let id = child(draft, name);
    draft
        .set_property(id, property, Scalar::Text, value)
        .unwrap();
}

fn tabs(config: &Config) -> Vec<(String, String)> {
    let tabs = config.overlay_tab_plugin_declarations().into_iter();
    tabs.map(|tab| (tab.location, tab.label)).collect()
}

const BOTH: [Destination; 2] = [Destination::Session, Destination::Permanent];

const TABS: &str = r#"
overlay_tab_plugins {
    "yinz:configuration" label="Settings"
}
"#;

fn tab(location: &str, label: &str) -> Node {
    serde_json::from_value(json!({"name": location, "properties": {"label": label}})).unwrap()
}

/// Append a tab through the host, as another client would.
fn append_tab(host: &mut Host, destination: Destination, location: &str, label: &str) {
    let mut draft = host.draft("overlay_tab_plugins");
    let root = draft.root().unwrap().id();
    let end = draft.root().unwrap().children().len();
    let change = draft.stage_insert(root, end, tab(location, label)).unwrap();
    draft.apply(change, false).unwrap();
    let commit = host.commit(&draft, destination);
    host.write(&commit.into_edit());
}

fn labels(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    let entries = entries.iter();
    entries
        .map(|(location, label)| ((*location).into(), (*label).into()))
        .collect()
}

#[test]
fn configuration_commits_widen_to_what_the_host_can_replay() {
    for destination in BOTH {
        let mut host = Host::new(TABS, "");
        append_tab(&mut host, destination.clone(), "yinz:strider", "Files");
        append_tab(&mut host, destination.clone(), "yinz:file-finder", "Find");
        let mut draft = host.draft("overlay_tab_plugins");
        set_property(&mut draft, "yinz:strider", "label", "Browse");
        assert!(draft.edit(destination.clone()).is_err());
        let commit = host.commit(&draft, destination.clone());
        assert_eq!(replaced(&commit), []);
        host.write(&commit.into_edit());
        let expected = labels(&[
            ("yinz:configuration", "Settings"),
            ("yinz:strider", "Browse"),
            ("yinz:file-finder", "Find"),
        ]);
        for client in ["1", "2"] {
            assert_eq!(tabs(&host.client(client)), expected, "{destination:?}");
        }
        if destination == Destination::Permanent {
            assert_eq!(tabs(&host.saved()), expected);
        }
    }

    // A plugin alias that so far exists only in the session.
    let alias = |location: &str| {
        serde_json::from_value::<Node>(
            json!({"name": "mine", "properties": {"location": location}}),
        )
        .unwrap()
    };
    for destination in BOTH {
        let mut host = Host::new("", "");
        let mut draft = host.draft("plugins");
        let root = draft.root().unwrap();
        let change = draft
            .stage_insert(root.id(), root.children().len(), alias("yinz:strider"))
            .unwrap();
        draft.apply(change, false).unwrap();
        let commit = host.commit(&draft, Destination::Session);
        host.write(&commit.into_edit());
        let mut draft = host.draft("plugins");
        set_property(&mut draft, "mine", "location", "yinz:tab-bar");
        let commit = host.commit(&draft, destination.clone());
        // The files do not have the alias that the editor shows.
        let expected = match destination {
            Destination::Session => vec![],
            Destination::Permanent => vec![("plugins/mine".to_owned(), Layer::Saved)],
        };
        assert_eq!(replaced(&commit), expected);
        host.write(&commit.into_edit());
        let state = host.inspect();
        let path = ["plugins", "mine"].map(str::to_owned);
        for nodes in state.clients.values() {
            let found = editor::find_node(nodes, &path).unwrap();
            assert_eq!(found.properties["location"], "yinz:tab-bar");
        }
        assert_eq!(
            editor::find_node(&state.saved, &path).is_some(),
            destination == Destination::Permanent
        );
    }
}

#[test]
fn configuration_reload_keeps_tabs_that_were_added_meanwhile() {
    for destination in BOTH {
        let mut host = Host::new(TABS, "");
        append_tab(&mut host, destination.clone(), "yinz:strider", "Files");
        let mut draft = host.draft("overlay_tab_plugins");
        set_property(&mut draft, "yinz:strider", "label", "Browse");
        append_tab(&mut host, destination.clone(), "yinz:file-finder", "Find");
        let draft = draft.rebase(Rc::new(host.inspect())).unwrap();
        let commit = host.commit(&draft, destination.clone());
        assert_eq!(replaced(&commit), []);
        host.write(&commit.into_edit());
        let expected = labels(&[
            ("yinz:configuration", "Settings"),
            ("yinz:strider", "Browse"),
            ("yinz:file-finder", "Find"),
        ]);
        assert_eq!(tabs(&host.client("1")), expected);
        assert_eq!(tabs(&host.client("2")), expected);
        if destination == Destination::Permanent {
            assert_eq!(tabs(&host.saved()), expected);
        }
    }
}

#[test]
fn configuration_reload_writes_edits_that_the_session_already_has() {
    let config = r#"
plugins {
    aaa location="yinz:strider" cwd="/one"
    bbb location="yinz:strider" cwd="/one"
}
"#;
    let cwd = |nodes: &[Node], name: &str| {
        let path = ["plugins", name, "cwd"].map(str::to_owned);
        editor::find_node(nodes, &path).unwrap().arguments[0].clone()
    };
    let set_cwd = |draft: &mut Draft, name: &str| {
        let alias = draft.entry(child(draft, name)).unwrap();
        let id = alias.children()[0].id();
        draft.set_argument(id, 0, Scalar::Text, "/new").unwrap();
    };
    for destination in BOTH {
        let mut host = Host::new(config, "");
        let mut draft = host.draft("plugins");
        set_cwd(&mut draft, "aaa");
        set_cwd(&mut draft, "bbb");
        // Another client applies one of the edits to the session first.
        let mut other = host.draft("plugins");
        set_cwd(&mut other, "aaa");
        let commit = host.commit(&other, Destination::Session);
        host.write(&commit.into_edit());
        let draft = draft.rebase(Rc::new(host.inspect())).unwrap();
        let commit = host.commit(&draft, destination.clone());
        assert_eq!(replaced(&commit), []);
        host.write(&commit.into_edit());
        let state = host.inspect();
        let saved = match destination {
            Destination::Session => "/one",
            Destination::Permanent => "/new",
        };
        for name in ["aaa", "bbb"] {
            for nodes in state.clients.values() {
                assert_eq!(cwd(nodes, name), "/new");
            }
            assert_eq!(cwd(&state.saved, name), saved);
        }
    }

    // Two tabs were edited, and the session already has the first edit.
    let mut host = Host::new(TABS, "");
    append_tab(&mut host, Destination::Permanent, "yinz:strider", "Files");
    let mut draft = host.draft("overlay_tab_plugins");
    set_property(&mut draft, "yinz:configuration", "label", "Setup");
    set_property(&mut draft, "yinz:strider", "label", "Browse");
    let mut other = host.draft("overlay_tab_plugins");
    set_property(&mut other, "yinz:configuration", "label", "Setup");
    let commit = host.commit(&other, Destination::Session);
    host.write(&commit.into_edit());
    let draft = draft.rebase(Rc::new(host.inspect())).unwrap();
    let commit = host.commit(&draft, Destination::Permanent);
    assert_eq!(replaced(&commit), []);
    host.write(&commit.into_edit());
    let expected = labels(&[("yinz:configuration", "Setup"), ("yinz:strider", "Browse")]);
    assert_eq!(tabs(&host.saved()), expected);
    assert_eq!(tabs(&host.client("1")), expected);
    assert_eq!(tabs(&host.client("2")), expected);
}

#[test]
fn configuration_reload_removes_nested_values_from_entries_that_the_session_lost() {
    let config = r#"
plugins {
    aaa location="yinz:strider" cwd="/one"
    bbb location="yinz:strider" cwd="/one"
}
"#;
    let path = |name: &str| ["plugins", name].map(str::to_owned);
    for destination in BOTH {
        let mut host = Host::new(config, "");
        let mut draft = host.draft("plugins");
        let nested =
            |draft: &Draft, name: &str| draft.entry(child(draft, name)).unwrap().children()[0].id();
        draft.remove(nested(&draft, "aaa")).unwrap();
        let id = nested(&draft, "bbb");
        draft.set_argument(id, 0, Scalar::Text, "/new").unwrap();
        let mut other = host.draft("plugins");
        other.remove(child(&other, "aaa")).unwrap();
        let commit = host.commit(&other, Destination::Session);
        host.write(&commit.into_edit());
        let draft = draft.rebase(Rc::new(host.inspect())).unwrap();
        let commit = host.commit(&draft, destination.clone());
        let permanent = destination == Destination::Permanent;
        // No client has the entry, so only the saved configuration needs the removal.
        let expected = ["1", "2"].map(|id| ("plugins/aaa".into(), Layer::Client(id.into())));
        let expected = if permanent { &expected[..] } else { &[] };
        assert_eq!(replaced(&commit), expected);
        host.write(&commit.into_edit());
        let state = host.inspect();
        let values = |nodes: &[Node], name: &str| {
            editor::find_node(nodes, &path(name)).map(|node| node.children.clone())
        };
        let cwd = |value: &str| {
            let node = json!([{"name": "cwd", "arguments": [value]}]);
            Some(serde_json::from_value::<Vec<Node>>(node).unwrap())
        };
        for nodes in state.clients.values() {
            assert_eq!(values(nodes, "aaa"), permanent.then(Vec::new));
            assert_eq!(values(nodes, "bbb"), cwd("/new"));
        }
        let (aaa, bbb) = match permanent {
            true => (Some(vec![]), "/new"),
            false => (cwd("/one"), "/one"),
        };
        assert_eq!(values(&state.saved, "aaa"), aaa);
        assert_eq!(values(&state.saved, "bbb"), cwd(bbb));
    }
}

#[test]
fn configuration_replacements_name_the_differing_layers_for_renames_and_additions() {
    let aliases = |value: &str| {
        format!("plugins {{\n first location=\"yinz:strider\"\n second location=\"{value}\"\n}}\n")
    };
    for destination in BOTH {
        for adding in [false, true] {
            let mut host = Host::new(&aliases("yinz:tab-bar"), &aliases("yinz:status-bar"));
            let mut draft = host.draft("plugins");
            let node = serde_json::from_value::<Node>(
                json!({"name": "second", "properties": {"location": "yinz:strider"}}),
            )
            .unwrap();
            let change = if adding {
                let root = draft.root().unwrap();
                draft.stage_insert(root.id(), root.children().len(), node)
            } else {
                draft.stage_replace(child(&draft, "first"), node)
            };
            draft.apply(change.unwrap(), true).unwrap();
            let commit = host.commit(&draft, destination.clone());
            // The file holds the value that the editor showed.
            assert_eq!(
                replaced(&commit),
                [("plugins/second".to_owned(), Layer::Client("2".into()))],
                "{destination:?} adding={adding}"
            );
            assert_eq!(
                commit.replaces()[0].current[0].properties["location"],
                "yinz:status-bar"
            );
            host.write(&commit.into_edit());
            let path = ["plugins", "second"].map(str::to_owned);
            for nodes in host.inspect().clients.values() {
                let found = editor::find_node(nodes, &path).unwrap();
                assert_eq!(found.properties["location"], "yinz:strider");
            }
        }
    }
}

#[test]
fn configuration_permanent_commits_list_only_layers_that_the_files_let_them_change() {
    let alias = |value: &str| format!("plugins {{ mine location=\"{value}\"; }}\n");
    // `yinz-managed.kdl` overrides the first file, and the second one overrides it.
    for (name, wins) in [("aa-local.kdl", true), ("zz-local.kdl", false)] {
        let mut host = Host::new("", "");
        host.file(name, &alias("yinz:tab-bar"));
        let saved = host.saved();
        let shown = Config::from_kdl(&alias("yinz:status-bar"), Some(saved.clone())).unwrap();
        host.clients = BTreeMap::from([("1".into(), shown), ("2".into(), saved)]);
        let mut draft = host.draft("plugins");
        let node = serde_json::from_value::<Node>(
            json!({"name": "mine", "properties": {"location": "yinz:strider"}}),
        )
        .unwrap();
        let root = draft.root().unwrap();
        let change = draft
            .stage_insert(root.id(), root.children().len(), node)
            .unwrap();
        draft.apply(change, true).unwrap();
        let commit = host.commit(&draft, Destination::Permanent);
        let mine = || "plugins/mine".to_owned();
        let client = |id: &str| Layer::Client(id.into());
        let expected = if wins {
            vec![(mine(), Layer::Saved), (mine(), client("2"))]
        } else {
            // Client 1 gets the value of the second file, not the drafted one.
            vec![(mine(), client("1"))]
        };
        assert_eq!(replaced(&commit), expected, "{name}");
        host.write(&commit.into_edit());
        let path = ["plugins", "mine"].map(str::to_owned);
        let saved = host.inspect().saved;
        let found = editor::find_node(&saved, &path).unwrap();
        let expected = if wins { "yinz:strider" } else { "yinz:tab-bar" };
        assert_eq!(found.properties["location"], expected, "{name}");
    }
}

/// What another client does to one entry between opening the draft and submitting it.
#[derive(Clone, Copy, Debug)]
enum Meanwhile {
    Remove,
    Change,
    Add,
}

/// An ordered section goes to every layer as a whole, so after a reload it can carry what
/// someone did only in the session into the saved configuration.
fn check_unedited_saved_entries(meanwhile: Meanwhile) {
    const MENU: &str = r#"
context_menu {
    First { WriteChars "1"; }
    Second { WriteChars "2"; }
    Third { WriteChars "3"; }
}
"#;
    const THREE_TABS: &str = r#"
overlay_tab_plugins {
    "yinz:configuration" label="Settings"
    "yinz:strider" label="Files"
    "yinz:file-finder" label="Find"
}
"#;
    let item = |name: &str, text: &str| -> Node {
        serde_json::from_value(node(
            name,
            json!([]),
            vec![node("WriteChars", json!([text]), vec![])],
        ))
        .unwrap()
    };
    type Entry<'a> = &'a dyn Fn(&str, &str) -> Node;
    let sections: [(&str, &str, [&str; 4], Entry<'_>); 2] = [
        (
            "overlay_tab_plugins",
            THREE_TABS,
            [
                "yinz:configuration",
                "yinz:strider",
                "yinz:file-finder",
                "yinz:tab-bar",
            ],
            &tab,
        ),
        (
            "context_menu",
            MENU,
            ["First", "Second", "Third", "Fourth"],
            &item,
        ),
    ];
    for (section, config, [_, edited, other, added], entry) in sections {
        for reloaded in [false, true] {
            let case = format!("{section} {meanwhile:?} reloaded={reloaded}");
            let mut host = Host::new(config, "");
            let change = |host: &mut Host| {
                let mut theirs = host.draft(section);
                let root = theirs.root().unwrap();
                let (root, end) = (root.id(), root.children().len());
                let staged = match meanwhile {
                    Meanwhile::Remove => {
                        theirs.remove(child(&theirs, other)).unwrap();
                        None
                    },
                    Meanwhile::Change => {
                        let node = entry(other, "Theirs");
                        Some(theirs.stage_replace(child(&theirs, other), node))
                    },
                    Meanwhile::Add => Some(theirs.stage_insert(root, end, entry(added, "Theirs"))),
                };
                if let Some(staged) = staged {
                    theirs.apply(staged.unwrap(), true).unwrap();
                }
                let commit = host.commit(&theirs, Destination::Session);
                host.write(&commit.into_edit());
            };
            if !reloaded {
                change(&mut host);
            }
            let mut draft = host.draft(section);
            let node = entry(edited, "Mine");
            let id = child(&draft, edited);
            if section == "context_menu" {
                let text = draft.entry(id).unwrap().children()[0].id();
                draft.set_argument(text, 0, Scalar::Text, "Mine").unwrap();
            } else {
                draft
                    .replace_fields(id, node.arguments.clone(), node.properties.clone())
                    .unwrap();
            }
            if reloaded {
                change(&mut host);
                draft = draft.rebase(Rc::new(host.inspect())).unwrap();
            }
            // The session already has their change, so only the saved value is at stake.
            let commit = host.commit(&draft, Destination::Session);
            assert_eq!(replaced(&commit), [], "{case}");
            let before = host.inspect();
            let commit = host.commit(&draft, Destination::Permanent);
            let name = match meanwhile {
                Meanwhile::Add => added,
                _ => other,
            };
            let mut path = vec![section.to_owned(), name.to_owned()];
            if section == "context_menu" && matches!(meanwhile, Meanwhile::Change) {
                path.push("WriteChars".into());
            }
            let old: Vec<_> = editor::find_node(&before.saved, &path)
                .cloned()
                .into_iter()
                .collect();
            assert_eq!(old.is_empty(), matches!(meanwhile, Meanwhile::Add));
            let [value] = commit.replaces() else {
                panic!("{case}: {commit:?}");
            };
            assert_eq!(value.layer, Layer::Saved, "{case}");
            assert_eq!(value.path, path, "{case}");
            assert_eq!(value.current, old, "{case}");
            host.write(&commit.into_edit());
            let state = host.inspect();
            let path = [section, edited].map(str::to_owned);
            for nodes in state.clients.values().chain([&state.saved]) {
                assert_eq!(editor::find_node(nodes, &path), Some(&node), "{case}");
            }
        }
    }
}

#[test]
fn configuration_reload_lists_saved_entries_that_the_session_removed() {
    check_unedited_saved_entries(Meanwhile::Remove);
}

#[test]
fn configuration_reload_lists_saved_entries_that_the_session_changed() {
    check_unedited_saved_entries(Meanwhile::Change);
}

#[test]
fn configuration_reload_lists_saved_entries_that_the_session_added() {
    check_unedited_saved_entries(Meanwhile::Add);
}

/// One nested value is drafted and the layers differ in the rest of the entry.
#[test]
fn configuration_nested_edits_leave_the_rest_of_a_differing_entry_alone() {
    let config = r#"
plugins {
    aaa location="yinz:strider" {
        cwd "/one"
        size "big"
    }
}
"#;
    let path = |name: &str| ["plugins", "aaa", name].map(str::to_owned);
    for destination in BOTH {
        let mut host = Host::new(config, "");
        let mut draft = host.draft("plugins");
        let nested = |draft: &Draft, name: &str| {
            let entry = draft.entry(child(draft, "aaa")).unwrap();
            let mut children = entry.children().iter();
            let found = children.find(|child| child.node().name == name);
            found.unwrap().id()
        };
        let id = nested(&draft, "cwd");
        draft.set_argument(id, 0, Scalar::Text, "/mine").unwrap();
        // The session loses one nested value and gets another value for the edited one.
        let mut theirs = host.draft("plugins");
        let id = nested(&theirs, "cwd");
        theirs.set_argument(id, 0, Scalar::Text, "/theirs").unwrap();
        theirs.remove(nested(&theirs, "size")).unwrap();
        let commit = host.commit(&theirs, Destination::Session);
        host.write(&commit.into_edit());
        let draft = draft.rebase(Rc::new(host.inspect())).unwrap();
        let commit = host.commit(&draft, destination.clone());
        let expected = ["1", "2"].map(|id| ("plugins/aaa/cwd".into(), Layer::Client(id.into())));
        assert_eq!(replaced(&commit), expected, "{destination:?}");
        host.write(&commit.into_edit());
        let state = host.inspect();
        for nodes in state.clients.values() {
            let cwd = editor::find_node(nodes, &path("cwd")).unwrap();
            assert_eq!(cwd.arguments, ["/mine"]);
            assert_eq!(editor::find_node(nodes, &path("size")), None);
        }
        // The saved entry keeps the value that only the session lost.
        let size = editor::find_node(&state.saved, &path("size")).unwrap();
        assert_eq!(size.arguments, ["big"]);
    }
}

/// The host stores each setting as the form sends it, so a commit can tell whether the saved
/// configuration took the value.
#[test]
fn configuration_settings_are_saved_as_submitted_or_refused() {
    let host = Host::new("", "");
    let overridden = Host::new("", "");
    overridden.file(
        "zz-local.kdl",
        "pane_frames true\npane_frame_style \"titles\"\n",
    );
    let state = Rc::new(host.inspect());
    let directory = host.dir.path().to_str().unwrap();
    // Enough rounds to try every choice, except for some of the many input modes.
    for choice in 0..5 {
        let round = choice % 3;
        let mut pending = vec![];
        // Themes have their own picker.
        let settings = state.catalog.iter();
        for setting in settings.filter(|setting| !setting.name.contains("theme")) {
            let input = match setting.kind.as_str() {
                "number" => ["42", "7", "1"][round].to_owned(),
                "boolean" | "choice" => setting.choices[choice % setting.choices.len()].clone(),
                // The host loads the layout.
                _ if setting.name == "default_layout" => {
                    ["compact", "default", "compact"][round].into()
                },
                // Names do not allow every character.
                _ if ["host_id", "session_name"].contains(&setting.name.as_str()) => {
                    ["first", "second-one", "third_one"][round].into()
                },
                "directory" | "file" => {
                    [format!("{directory}/"), "~".into(), String::new()][round].clone()
                },
                _ => ["text", "two  words ", ""][round].into(),
            };
            let mut draft = Draft::open(state.clone(), "1", &setting.name).unwrap();
            draft.set_scalar(&input).unwrap();
            let Pending::Preview(preview) = draft.commit(Destination::Permanent).unwrap() else {
                panic!("a permanent write needs a preview");
            };
            pending.push((&setting.name, preview));
        }
        // One preview stores every setting. Each commit then checks only its own.
        let requests = pending.iter().map(|(_, preview)| preview.request());
        let all = requests
            .reduce(|mut all, request| {
                all.patches.extend(request.patches);
                all
            })
            .unwrap();
        let (_, after, _) = host.stage(&all);
        for (name, preview) in pending {
            let commit = host.settle(preview.finish(&after).unwrap()).unwrap();
            assert_eq!(replaced(&commit), [], "{name}");
        }
    }
    for (name, input, refused) in [
        ("pane_frames", "Enabled", false),
        ("pane_frames", "Disabled", true),
        ("pane_frame_style", "titles", false),
        ("pane_frame_style", "full", true),
    ] {
        let mut draft = overridden.draft(name);
        draft.set_scalar(input).unwrap();
        let result = overridden.try_commit(&draft, Destination::Permanent);
        assert_eq!(result.is_err(), refused, "{name} {input}: {result:?}");
    }
}

#[test]
fn configuration_reloaded_settings_replace_a_newer_value_after_listing_it() {
    for destination in BOTH {
        let mut host = Host::new("pane_frame_style \"full\"\n", "");
        let mut draft = host.draft("pane_frame_style");
        draft.set_scalar("full").unwrap();
        let mut theirs = host.draft("pane_frame_style");
        theirs.set_scalar("titles").unwrap();
        let commit = host.commit(&theirs, Destination::Permanent);
        host.write(&commit.into_edit());
        let draft = draft.rebase(Rc::new(host.inspect())).unwrap();
        let commit = host.commit(&draft, destination.clone());
        let permanent = destination == Destination::Permanent;
        let clients = ["1", "2"].map(|id| Layer::Client(id.into()));
        let layers = permanent.then_some(Layer::Saved).into_iter().chain(clients);
        let expected: Vec<_> = layers
            .map(|layer| ("pane_frame_style".to_owned(), layer))
            .collect();
        assert_eq!(replaced(&commit), expected);
        host.write(&commit.into_edit());
        let state = host.inspect();
        let style = |nodes: &[Node]| {
            let found = editor::find_node(nodes, &["pane_frame_style".to_owned()]);
            found.unwrap().arguments.clone()
        };
        assert_eq!(style(&state.clients["1"]), ["full"]);
        assert_eq!(style(&state.clients["2"]), ["full"]);
        let saved = if permanent { "full" } else { "titles" };
        assert_eq!(style(&state.saved), [saved]);
    }
}

#[test]
fn configuration_default_edits_and_resets_list_nothing() {
    let host = Host::new("", "");
    let mut draft = host.draft("pane_frames");
    draft.set_scalar("Disabled").unwrap();
    for destination in BOTH {
        assert_eq!(replaced(&host.commit(&draft, destination)), []);
    }
    let mut draft = host.draft("keybinds");
    let mode = draft.root().unwrap().children()[0].children();
    let binding = mode.iter().find(|entry| entry.node().name == "bind");
    let id = binding.unwrap().id();
    draft.remove(id).unwrap();
    for destination in BOTH {
        assert_eq!(replaced(&host.commit(&draft, destination)), []);
    }

    // One preview resets every setting. Each commit then compares only its own.
    let state = Rc::new(host.inspect());
    for destination in BOTH {
        let all = Edit {
            revision: state.revision.clone(),
            destination: destination.clone(),
            patches: vec![],
            reset: state
                .catalog
                .iter()
                .map(|setting| vec![setting.name.clone()])
                .collect(),
            preview: true,
        };
        let (_, after, _) = host.stage(&all);
        for setting in &state.catalog {
            let draft = Draft::open(state.clone(), "1", &setting.name).unwrap();
            let draft = draft.reset_only(draft.root().unwrap().id()).unwrap();
            let pending = match draft.commit(destination.clone()) {
                Ok(Pending::Preview(preview)) => preview,
                Ok(Pending::Ready(commit)) => panic!("{commit:?} needs a preview"),
                Err(error) => {
                    assert!(setting.timing.starts_with("On next"), "{error}");
                    continue;
                },
            };
            assert_eq!(pending.request().reset, [[setting.name.clone()]]);
            let commit = host.settle(pending.finish(&after).unwrap()).unwrap();
            assert_eq!(replaced(&commit), [], "{}", setting.name);
        }
    }
}

#[test]
fn configuration_unchanged_sections_save_only_what_the_session_changed() {
    let mut host = Host::new(TABS, "");
    // A section that the session never changed has nothing to save.
    for section in editor::SECTIONS.iter().filter(|name| **name != "themes") {
        let commit = host.commit(&host.draft(section), Destination::Permanent);
        assert_eq!(replaced(&commit), [], "{section}");
        assert!(commit.into_edit().patches.is_empty(), "{section}");
    }
    append_tab(&mut host, Destination::Session, "yinz:strider", "Files");
    let mut draft = host.draft("plugins");
    let alias = draft.entry(child(&draft, "filepicker")).unwrap();
    let cwd = alias.children()[0].id();
    draft.set_argument(cwd, 0, Scalar::Text, "/tried").unwrap();
    let edit = host.commit(&draft, Destination::Session).into_edit();
    host.write(&edit);
    let cwd = |nodes: &[Node]| {
        let path = ["plugins", "filepicker", "cwd"].map(str::to_owned);
        editor::find_node(nodes, &path).unwrap().arguments.clone()
    };
    assert_ne!(cwd(&host.inspect().saved), ["/tried"]);
    for (section, entry) in [
        ("plugins", "plugins/filepicker/cwd"),
        ("overlay_tab_plugins", "overlay_tab_plugins/yinz:strider"),
    ] {
        let commit = host.commit(&host.draft(section), Destination::Permanent);
        let found = replaced(&commit);
        assert!(
            found.contains(&(entry.to_owned(), Layer::Saved)),
            "{found:?}"
        );
        assert!(found.iter().all(|(_, layer)| *layer == Layer::Saved));
        host.write(&commit.into_edit());
        let commit = host.commit(&host.draft(section), Destination::Permanent);
        assert!(commit.into_edit().patches.is_empty(), "{section}");
    }
    assert!(host.overrides.is_empty(), "{:?}", host.overrides);
    let state = host.inspect();
    assert_eq!(cwd(&state.saved), ["/tried"]);
    let expected = labels(&[
        ("yinz:configuration", "Settings"),
        ("yinz:strider", "Files"),
    ]);
    assert_eq!(tabs(&host.saved()), expected);
    assert_eq!(tabs(&host.client("2")), expected);
}

#[test]
fn configuration_resets_tell_managed_values_from_the_users_file() {
    let frames = |value| Edit {
        revision: String::new(),
        destination: Destination::Session,
        patches: vec![Patch {
            path: vec!["pane_frames".into()],
            node: Some(
                serde_json::from_value(node("pane_frames", json!([value]), vec![])).unwrap(),
            ),
            reset: false,
        }],
        reset: vec![],
        preview: false,
    };
    for managed in [false, true] {
        let mut host = Host::new(if managed { "" } else { "pane_frames true\n" }, "");
        if managed {
            host.write(&Edit {
                destination: Destination::Permanent,
                ..frames(true)
            });
        }
        host.write(&frames(false));
        let draft = host.draft("pane_frames");
        let draft = draft.reset_only(draft.root().unwrap().id()).unwrap();
        let saved = |commit: &Commit| {
            let mut found = replaced(commit);
            found.retain(|(_, layer)| *layer == Layer::Saved);
            found.len()
        };
        assert_eq!(saved(&host.commit(&draft, Destination::Session)), 0);
        let commit = host.commit(&draft, Destination::Permanent);
        assert_eq!(saved(&commit), usize::from(managed));
        host.write(&commit.into_edit());
        assert_eq!(host.saved().options.pane_frames, (!managed).then_some(true));
    }
}

#[test]
fn configuration_palette_lists_the_full_default_configuration() {
    use yinz_plugin_sdk::{
        palette::{Command, Context, Reply, Scope},
        testing::{parent, Harness},
        Actor, PluginCommand, TypedReply,
    };

    let host = Host::new("", "");
    let snapshot = host.inspect();
    let sections = snapshot.clients["1"].iter();
    let bindings: usize = sections
        .filter(|node| node.name == "keybinds")
        .flat_map(|node| &node.children)
        .map(|mode| mode.children.len())
        .sum();
    assert!(bindings > 100, "expected the full default keybinding tree");
    let actor = || Actor {
        id: 1,
        generation: None,
    };
    let context = || -> Context {
        serde_json::from_value(
            json!({"clientId": 1, "paneId": {"Terminal": 4}, "tabId": 7, "currentProject": null}),
        )
        .unwrap()
    };
    let scope = |revision| Scope {
        registration: "palette:1".into(),
        opening: 1,
        view: 1,
        revision,
    };
    // The strict harness ends the turn at the reply, which it still records and decodes.
    let query = |query: &str, snapshot: &ConfigurationSnapshot| {
        let mut harness = Harness::start(
            yinz_builtins::configuration_palette::ConfigurationPalette,
            parent(),
        )
        .unwrap();
        let subscribe = PluginCommand::Subscribe([yinz_types::data::EventType::BeforeClose].into());
        harness.expect(subscribe, TypedReply::Unit(())).unwrap();
        let unit =
            |command: Command| (PluginCommand::CommandPalette(command), TypedReply::Unit(()));
        let (register, done) = unit(Command::Register {
            id: "configuration".into(),
            title: "Configuration".into(),
            registration: "palette:1".into(),
            static_actions: true,
        });
        harness.expect(register, done).unwrap();
        harness.register_provider(actor(), "configuration").unwrap();
        let replies: [Reply; 2] = [
            serde_json::from_value(json!({"type": "actions", "actions": [{
                "id": "configuration", "label": "Configuration…", "aliases": ["settings"],
                "description": "", "handle": "palette:2"}]}))
            .unwrap(),
            serde_json::from_value(json!({"type": "view", "view": {
                "type": "actions", "title": "Configuration", "actions": [],
                "source": "palette:3"}}))
            .unwrap(),
        ];
        for (revision, reply) in (1..).zip(replies) {
            let (command, done) = unit(Command::Reply {
                scope: scope(revision),
                result: Ok(reply),
            });
            harness.expect(command, done).unwrap();
        }
        harness
            .discover(actor(), scope(1), context(), "", None)
            .unwrap();
        harness
            .execute(actor(), scope(2), context(), "palette:2".into(), None)
            .unwrap();
        harness.verify().unwrap();
        harness
            .expect(
                PluginCommand::InspectConfiguration(None),
                TypedReply::Configuration(snapshot.clone()),
            )
            .unwrap();
        harness
            .discover(
                actor(),
                scope(3),
                context(),
                query,
                Some("palette:3".into()),
            )
            .unwrap_err();
        let last = harness.commands().last().unwrap().decoded.clone();
        let Some(PluginCommand::CommandPalette(Command::Reply {
            result: Ok(Reply::Actions { actions }),
            ..
        })) = last
        else {
            panic!("{last:?}");
        };
        actions
    };
    let first = query("", &snapshot);
    assert_eq!(first.len(), 100);
    assert!(first.iter().any(|action| action.id == "simplified_ui"));
    let bindings = query("keybinding", &snapshot);
    assert_eq!(bindings.len(), 100);
    let quit = query("keybinding quit", &snapshot);
    assert!(!quit.is_empty() && quit.len() < 100);
    // The last configured entries can be found, although the list stops at 100.
    let modes = snapshot.clients["1"]
        .iter()
        .find(|node| node.name == "keybinds")
        .unwrap();
    let last = modes.children.last().unwrap();
    assert!(!query(&format!("keybinding {}", last.name), &snapshot).is_empty());
}

/// The host respells each of these values or leaves it out, because it is the default.
#[test]
fn configuration_lone_edits_in_another_spelling_ask_nothing() {
    let host = Host::new("ui { pane_frames { rounded_corners true; }; }\n", "");
    let asks_nothing = |draft: &Draft, case: &str| {
        for destination in BOTH {
            if destination == Destination::Session && draft.name() == "env" {
                continue;
            }
            let commit = host.commit(draft, destination.clone());
            assert_eq!(replaced(&commit), [], "{case} {destination:?}");
            let (_, after, _) = host.stage(&commit.into_edit());
            assert_ne!(after.clients, draft.snapshot().clients, "{case}");
        }
    };
    let state = host.inspect();
    let added = |section: &str, node: Node| {
        let mut draft = host.draft(section);
        let root = draft.root().unwrap();
        let change = draft.stage_insert(root.id(), root.children().len(), node);
        draft.apply(change.unwrap(), false).unwrap();
        draft
    };
    let parsed = |value: Value| serde_json::from_value::<Node>(value).unwrap();
    let alias = state.templates["plugins"][0].clone();
    assert_eq!(alias.properties["location"], "file:/path/to/plugin.kdl");
    asks_nothing(&added("plugins", alias), "alias");
    asks_nothing(
        &added(
            "overlay_tab_plugins",
            parsed(json!({"name": "yinz:strider"})),
        ),
        "tab",
    );
    asks_nothing(
        &added("env", parsed(json!({"name": "A", "arguments": [1]}))),
        "env",
    );
    for action in ["SwitchToMode", "Resize"] {
        let argument = if action == "Resize" {
            "increase left"
        } else {
            "Locked"
        };
        let action = node(action, json!([argument]), vec![]);
        let item = added(
            "context_menu",
            parsed(node("Mine", json!([]), vec![action])),
        );
        asks_nothing(&item, argument);
    }

    let mut draft = host.draft("ui");
    let frames = draft.root().unwrap().children()[0].clone();
    let corners = frames.children()[0].id();
    draft
        .set_argument(corners, 0, Scalar::Boolean, "Disabled")
        .unwrap();
    asks_nothing(&draft, "corners");

    let mut draft = host.draft("background_opacity");
    draft.set_scalar("42").unwrap();
    asks_nothing(&draft, "opacity");
}

#[test]
fn configuration_new_chord_reports_a_later_files_action() {
    let mut host = Host::new(
        r#"keybinds clear-defaults=true { normal { bind "Ctrl a" { Copy; }; }; }"#,
        "",
    );
    host.file(
        "zz-local.kdl",
        r#"keybinds { normal { bind "Alt q" { Quit; }; }; }"#,
    );
    let saved = host.saved();
    host.clients = BTreeMap::from([("1".into(), saved)]);
    let mut draft = host.draft("keybinds");
    let mode = draft.entry(child(&draft, "normal")).unwrap();
    let chord = mode
        .children()
        .iter()
        .find(|n| n.node().children[0].name == "Quit")
        .unwrap();
    draft.remove(chord.id()).unwrap();
    host.write(&host.commit(&draft, Destination::Session).into_edit());

    let mut draft = host.draft("keybinds");
    let binding = node("bind", json!(["Alt q"]), vec![json!({"name":"Copy"})]);
    let change = draft.stage_insert(
        child(&draft, "normal"),
        1,
        serde_json::from_value(binding).unwrap(),
    );
    draft.apply(change.unwrap(), false).unwrap();
    let commit = host.commit(&draft, Destination::Permanent);
    assert_eq!(
        commit.replaces()[0].effective.as_ref().unwrap()[0].children[0].name,
        "Quit"
    );
    assert_eq!(
        replaced(&commit),
        [(
            r#"keybinds/normal/bind:["Alt q"]"#.into(),
            Layer::Client("1".into())
        )]
    );
}

#[test]
fn configuration_file_plugin_reaches_running_clients() {
    let mut host = Host::new(r#"load_plugins { "yinz:strider"; }"#, "");
    let add = |host: &Host, name: &str| {
        let mut draft = host.draft("load_plugins");
        let root = draft.root().unwrap();
        let plugin = serde_json::from_value(json!({"name":name})).unwrap();
        let change = draft
            .stage_insert(root.id(), root.children().len(), plugin)
            .unwrap();
        draft.apply(change, false).unwrap();
        draft
    };
    let session = add(&host, "file:///b/plugin.kdl");
    host.write(&host.commit(&session, Destination::Session).into_edit());
    let draft = add(&host, "file:/a/plugin.kdl");
    let commit = host.commit(&draft, Destination::Permanent);
    let sibling = commit
        .replaces()
        .iter()
        .find(|r| r.layer == Layer::Saved && r.path == ["load_plugins", "file:///b/plugin.kdl"])
        .unwrap();
    assert!(sibling.current.is_empty());
    assert_eq!(
        sibling.effective.as_ref().unwrap()[0].name,
        "file:///b/plugin.kdl"
    );
    host.write(&commit.into_edit());
    let state = host.inspect();
    for nodes in state.clients.values().chain([&state.saved]) {
        assert!(editor::find_node(
            nodes,
            &["load_plugins".into(), "file:///a/plugin.kdl".into()]
        )
        .is_some());
    }
}

/// Each action that the palette offers for a binding, as it offers it.
#[test]
fn configuration_bindings_with_offered_actions_ask_nothing() {
    let host = Host::new(
        "keybinds clear-defaults=true { normal { bind \"Ctrl a\" { Copy; }; }; }",
        "",
    );
    let locked = node("SwitchToMode", json!(["Locked"]), vec![]);
    let left = node("Resize", json!(["increase left"]), vec![]);
    let typed = [locked, left].map(|action| serde_json::from_value(action).unwrap());
    let actions = host.inspect().actions;
    assert!(actions.len() > 100);
    let mut stored = 0;
    for action in actions.iter().chain(&typed) {
        let mut draft = host.draft("keybinds");
        let modes = draft.root().unwrap().children();
        let mode = modes
            .iter()
            .find(|mode| mode.node().name == "normal")
            .unwrap()
            .id();
        let binding = node("bind", json!(["Alt q"]), vec![json!(action)]);
        let change = draft.stage_insert(mode, 1, serde_json::from_value(binding).unwrap());
        draft.apply(change.unwrap(), false).unwrap();
        // The host cannot store every action as it is offered.
        if let Ok(commit) = host.try_commit(&draft, Destination::Permanent) {
            assert_eq!(replaced(&commit), [], "{action:?}");
            stored += 1;
        }
    }
    assert!(stored > 100, "{stored}");
}

const REPEATED: &str = "context_menu { First { WriteChars \"1\"; WriteChars \"2\"; }; }\n";

/// Give the only action of the only menu item this text.
fn set_text(draft: &mut Draft, text: &str) {
    let action = draft.root().unwrap().children()[0].children()[0].id();
    draft.set_argument(action, 0, Scalar::Text, text).unwrap();
}

#[test]
fn configuration_commits_write_around_an_action_that_the_files_repeat() {
    let texts = |nodes: &[Node]| -> Vec<_> {
        let path = ["context_menu", "First"].map(str::to_owned);
        let item = editor::find_node(nodes, &path).unwrap();
        item.children
            .iter()
            .map(|action| action.arguments[0].clone())
            .collect()
    };
    let mut host = Host::new(REPEATED, "");
    let mut draft = host.draft("context_menu");
    let second = draft.root().unwrap().children()[0].children()[1].id();
    draft.remove(second).unwrap();
    let edit = host.commit(&draft, Destination::Session).into_edit();
    host.write(&edit);
    let mut draft = host.draft("context_menu");
    set_text(&mut draft, "ls");
    let commit = host.commit(&draft, Destination::Permanent);
    assert_eq!(commit.clone().into_edit().patches[0].path, ["context_menu"]);
    let action = "context_menu/First/WriteChars".to_owned();
    assert_eq!(replaced(&commit), [(action.clone(), Layer::Saved)]);
    assert_eq!(commit.replaces()[0].current.len(), 2);
    host.write(&commit.into_edit());
    let state = host.inspect();
    for nodes in state.clients.values().chain([&state.saved]) {
        assert_eq!(texts(nodes), ["ls"]);
    }

    // The session hides the repeated action of client 2, so only the host knows about it.
    let mut host = Host::new("context_menu { First { WriteChars \"1\"; }; }\n", REPEATED);
    let root = ["context_menu".to_owned()];
    host.overrides = vec![Patch {
        node: editor::find_node(&host.inspect().saved, &root).cloned(),
        path: root.into(),
        reset: false,
    }];
    let mut draft = host.draft("context_menu");
    set_text(&mut draft, "ls");
    let Pending::Preview(preview) = draft.commit(Destination::Permanent).unwrap() else {
        panic!("permanent edits require a preview");
    };
    let refusal = host.try_stage(&preview.request()).err().unwrap();
    assert!(refusal.contains("ordered parent"), "{refusal}");
    let commit = host.commit(&draft, Destination::Permanent);
    assert_eq!(replaced(&commit), []);
    host.write(&commit.into_edit());
    for nodes in host.inspect().clients.values() {
        assert_eq!(texts(nodes), ["ls"]);
    }
}

#[path = "configuration_commits.rs"]
mod commits;
