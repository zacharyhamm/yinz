use super::*;
use serde_json::json;

pub(crate) fn node(name: &str, arguments: Vec<Value>, children: Vec<Node>) -> Node {
    Node {
        name: name.into(),
        arguments,
        properties: BTreeMap::new(),
        children,
    }
}

pub(crate) fn leaf(name: &str) -> Node {
    node(name, vec![], vec![])
}

pub(crate) fn section(name: &str, children: Vec<Node>) -> Node {
    node(name, vec![], children)
}

pub(crate) fn snapshot(saved: Node) -> ConfigurationSnapshot {
    ConfigurationSnapshot {
        revision: "opening-revision".into(),
        sections: vec![saved.name.clone()],
        saved: vec![saved.clone()],
        clients: BTreeMap::from([("1".into(), vec![saved])]),
        catalog: vec![],
        overrides: vec![],
        notice: String::new(),
        actions: vec![],
        action_properties: BTreeMap::new(),
        action_children: BTreeMap::new(),
        section_timing: BTreeMap::new(),
        templates: BTreeMap::new(),
        managed: vec![],
    }
}

fn patch(path: &[&str], node: Node) -> Patch {
    Patch {
        path: path.iter().map(|part| (*part).into()).collect(),
        node: Some(node),
        reset: false,
    }
}

fn open_draft(state: &ConfigurationSnapshot, name: &str) -> Draft {
    Draft::open(Rc::new(state.clone()), "1", name).unwrap()
}

fn at(draft: &Draft, position: &[usize]) -> NodeId {
    draft.root().unwrap().at(position).unwrap().id()
}

fn wire(edit: &Draft, destination: Destination) -> Edit {
    edit.edit(destination).unwrap().unwrap()
}

fn conflict(draft: &Draft, destination: Destination, message: &str) {
    let error = draft.edit(destination).unwrap_err().to_string();
    assert!(
        error.contains(message),
        "{error:?} should contain {message:?}"
    );
}

#[test]
fn entries_keep_their_identity_through_moves() {
    for (root, repeated) in [("context_menu", "separator"), ("keybinds", "shared_among")] {
        let state = snapshot(section(
            root,
            vec![leaf(repeated), leaf(repeated), leaf("third")],
        ));
        let mut draft = open_draft(&state, root);
        let first = at(&draft, &[0]);
        let second = at(&draft, &[1]);
        let parent = at(&draft, &[]);
        assert_ne!(first, second);
        draft.move_child(parent, first, 2).unwrap();
        assert_eq!(at(&draft, &[0]), second);
        let foreign = at(&open_draft(&state, root), &[1]);
        assert!(draft.remove(foreign).is_err());
        draft.remove(second).unwrap();
        assert!(draft.entry(second).is_err());
        assert!(draft.move_child(parent, first, 99).is_err());
        assert_eq!(
            draft.root().unwrap().node().children,
            [leaf("third"), leaf(repeated)]
        );
    }
}

#[test]
fn ordered_insert_remove_and_replace_use_the_smallest_safe_payload() {
    let state = snapshot(section("context_menu", vec![leaf("A"), leaf("B")]));
    let mut draft = open_draft(&state, "context_menu");
    let root = at(&draft, &[]);
    let inserted = draft.stage_insert(root, 1, leaf("separator")).unwrap();
    let separator = draft.apply(inserted, false).unwrap();
    let edit = wire(&draft, Destination::Permanent);
    assert_eq!(
        edit.patches,
        [patch(
            &["context_menu"],
            section(
                "context_menu",
                vec![leaf("A"), leaf("separator"), leaf("B")]
            )
        )]
    );
    draft.remove(separator).unwrap();
    assert!(draft.edit(Destination::Session).unwrap().is_none());

    let inserted = draft.stage_insert(root, 2, leaf("C")).unwrap();
    let c = draft.apply(inserted, false).unwrap();
    let replaced = draft
        .stage_replace(c, node("C", vec![json!("edited")], vec![]))
        .unwrap();
    assert_eq!(draft.apply(replaced, false).unwrap(), c);
    let edit = wire(&draft, Destination::Session);
    assert_eq!(
        edit.patches,
        [patch(
            &["context_menu", "C"],
            node("C", vec![json!("edited")], vec![])
        )]
    );
    draft.remove(at(&draft, &[0])).unwrap();
    let edit = wire(&draft, Destination::Permanent);
    assert_eq!(
        edit.patches[0],
        Patch {
            path: vec!["context_menu".into(), "A".into()],
            node: None,
            reset: false
        }
    );
}

#[test]
fn ordered_replacement_conflicts_when_replaying_existing_records_can_move_a_sibling() {
    let state = snapshot(section(
        "context_menu",
        vec![leaf("A"), leaf("B"), leaf("C")],
    ));
    let mut session = state.clone();
    session.overrides = vec![
        patch(&["context_menu", "B"], leaf("B")),
        patch(&["context_menu", "C"], leaf("C")),
    ];
    let mut draft = open_draft(&session, "context_menu");
    let change = draft
        .stage_replace(at(&draft, &[1]), node("B", vec![json!("shortcut")], vec![]))
        .unwrap();
    draft.apply(change, false).unwrap();
    conflict(&draft, Destination::Session, "preserve order");
    conflict(&draft, Destination::Permanent, "preserve order");

    let mut hidden = open_draft(&state, "context_menu");
    let change = hidden
        .stage_replace(
            at(&hidden, &[1]),
            node("B", vec![json!("shortcut")], vec![]),
        )
        .unwrap();
    hidden.apply(change, false).unwrap();
    conflict(&hidden, Destination::Permanent, "preserve order");
    assert_eq!(
        wire(&hidden, Destination::Session).patches[0].path,
        ["context_menu", "B"]
    );
}

#[test]
fn repeated_entries_preserve_the_unedited_payload_or_conflict() {
    let initial = section(
        "context_menu",
        vec![
            leaf("separator"),
            section("Open", vec![leaf("Copy")]),
            leaf("separator"),
        ],
    );
    let state = snapshot(initial.clone());
    let mut draft = open_draft(&state, "context_menu");
    draft.remove(at(&draft, &[2])).unwrap();
    let mut desired = initial.clone();
    desired.children.pop();
    assert_eq!(
        wire(&draft, Destination::Session).patches,
        [patch(&["context_menu"], desired)]
    );

    let mut changed = state.clone();
    changed.saved[0].children[1].children = vec![leaf("Quit")];
    let mut draft = open_draft(&changed, "context_menu");
    draft.remove(at(&draft, &[2])).unwrap();
    conflict(&draft, Destination::Permanent, "unrelated values");
    let mut equal_override = state.clone();
    equal_override.overrides.push(patch(
        &["context_menu", "Open"],
        initial.children[1].clone(),
    ));
    let mut draft = open_draft(&equal_override, "context_menu");
    draft.remove(at(&draft, &[2])).unwrap();
    conflict(&draft, Destination::Session, "overlapping session override");
    let repeated = snapshot(section(
        "context_menu",
        vec![
            section("Open", vec![leaf("Quit")]),
            section("Open", vec![leaf("Copy")]),
        ],
    ));
    let mut draft = open_draft(&repeated, "context_menu");
    let first = at(&draft, &[0]);
    let second = at(&draft, &[1]);
    assert!(draft.reset(second, true).is_err());
    let replacement = section("Open", vec![leaf("NoOp")]);
    let ordered = draft.stage_replace(second, replacement.clone()).unwrap();
    assert_eq!(draft.apply(ordered, false).unwrap(), second);
    assert_eq!(at(&draft, &[0]), first);
    assert_eq!(
        wire(&draft, Destination::Session).patches,
        [patch(
            &["context_menu"],
            section(
                "context_menu",
                vec![repeated.saved[0].children[0].clone(), replacement]
            )
        ),]
    );
}

#[test]
fn cross_layer_ambiguity_and_presence_are_checked_even_for_narrow_paths() {
    let initial = section(
        "context_menu",
        vec![section(
            "Open",
            vec![node("Action", vec![json!("Copy")], vec![])],
        )],
    );
    let mut state = snapshot(initial.clone());
    state.saved[0].children.push(initial.children[0].clone());
    let mut draft = open_draft(&state, "context_menu");
    draft
        .set_argument(at(&draft, &[0, 0]), 0, Scalar::Text, "Quit")
        .unwrap();
    conflict(&draft, Destination::Permanent, "Ambiguous");

    state.saved = vec![initial.clone()];
    let mut other = initial.clone();
    other.children.push(initial.children[0].clone());
    state.clients.insert("2".into(), vec![other]);
    let mut draft = open_draft(&state, "context_menu");
    draft
        .set_argument(at(&draft, &[0, 0]), 0, Scalar::Text, "Quit")
        .unwrap();
    conflict(&draft, Destination::Session, "Ambiguous");

    let existing = node("yinz:strider", vec![], vec![]);
    let mut state = snapshot(section(
        "overlay_tab_plugins",
        vec![leaf("yinz:configuration")],
    ));
    state.saved[0].children.push(existing.clone());
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    let insert = draft.stage_insert(at(&draft, &[]), 1, existing).unwrap();
    draft.apply(insert, false).unwrap();
    conflict(&draft, Destination::Permanent, "Insertion would replace");

    let mut state = snapshot(keymap(vec![binding(&["Ctrl c"], &["Copy"])]));
    let temporary = binding(&["Ctrl x"], &["NoOp"]);
    state.clients.get_mut("1").unwrap()[0].children[0]
        .children
        .push(temporary.clone());
    let path = ["keybinds", "normal", "bind:[\"Ctrl x\"]"];
    state.overrides.push(patch(&path, temporary));
    let mut saved = state.clone();
    // A key mode without bindings is the same as one that is not there.
    saved.saved[0].children.clear();
    for state in [state, saved] {
        let mut draft = open_draft(&state, "keybinds");
        draft.remove(at(&draft, &[0, 1])).unwrap();
        for destination in [Destination::Session, Destination::Permanent] {
            assert_eq!(
                wire(&draft, destination).patches,
                [Patch {
                    path: path.map(str::to_owned).to_vec(),
                    node: None,
                    reset: false,
                }]
            );
        }
    }

    // A plugin has more than its options.
    let plugin = node("mine", vec![], vec![leaf("option")]);
    let mut state = snapshot(section("plugins", vec![plugin]));
    state.saved[0].children.clear();
    let mut draft = open_draft(&state, "plugins");
    draft.remove(at(&draft, &[0, 0])).unwrap();
    conflict(
        &draft,
        Destination::Permanent,
        "Missing configuration ancestor",
    );
}

/// A whole section would hide what the user later writes into the file by hand.
#[test]
fn the_first_entries_of_a_section_are_written_one_by_one() {
    let entry = |name: &str| node(name, vec![json!("x")], vec![]);
    for (name, path) in [
        ("env", vec!["env"]),
        ("plugin_runners", vec!["plugin_runners"]),
        ("plugin_text_sizes", vec!["plugin_text_sizes"]),
        ("keybinds", vec!["keybinds", "tab"]),
    ] {
        let (first, second) = match name {
            "keybinds" => (binding(&["a"], &["Quit"]), binding(&["b"], &["Copy"])),
            _ => (entry("FIRST"), entry("SECOND")),
        };
        let mut state = snapshot(section(name, vec![]));
        if name != "keybinds" {
            state.saved.clear();
            state.clients.get_mut("1").unwrap().clear();
        }
        let mut draft = open_draft(&state, name);
        let mut parent = at(&draft, &[]);
        if name == "keybinds" {
            let mode = draft.stage_insert(parent, 0, section("tab", vec![first.clone()]));
            parent = draft.apply(mode.unwrap(), false).unwrap();
        } else {
            let insert = draft.stage_insert(parent, 0, first.clone()).unwrap();
            draft.apply(insert, false).unwrap();
        }
        let insert = draft.stage_insert(parent, 1, second.clone()).unwrap();
        draft.apply(insert, false).unwrap();
        let expected = [&first, &second].map(|node| {
            let part = key(node);
            patch(&[&path[..], &[&part]].concat(), node.clone())
        });
        let session = !draft.permanent_only();
        for destination in BOTH
            .into_iter()
            .filter(|it| session || *it == Destination::Permanent)
        {
            let commit = committed(&draft, destination.clone());
            assert!(commit.replaces().is_empty() && commit.overridden().is_empty());
            let edit = commit.into_edit();
            assert_eq!(edit.patches, expected, "{name}");
            let after = written(&state, &edit);
            let saved = destination == Destination::Permanent;
            let layers = after.clients.values().chain(saved.then_some(&after.saved));
            for layer in layers {
                let mut found = layer.iter().flat_map(|node| &node.children);
                let entries = match path.len() {
                    1 => layer[0].children.clone(),
                    _ => found.next().unwrap().children.clone(),
                };
                assert_eq!(entries, [first.clone(), second.clone()], "{name}");
            }

            // Nothing is left to ask about when the last entry goes again.
            let mut draft = open_draft(&after, name);
            let position: Vec<_> = path.iter().map(|_| 0).collect();
            draft.reset(at(&draft, &position), true).unwrap();
            let commit = committed(&draft, destination);
            assert!(commit.replaces().is_empty());
            assert_eq!(commit.into_edit().reset, [expected[0].path.clone()]);
        }
    }
}

#[test]
fn a_session_without_a_section_is_saved_entry_by_entry() {
    let entry = |name: &str| node(name, vec![json!("80%")], vec![]);
    let saved = section("plugin_text_sizes", vec![entry("a"), entry("b")]);
    let mut state = snapshot(saved);
    state.clients.get_mut("1").unwrap().clear();
    let draft = open_draft(&state, "plugin_text_sizes");
    let commit = committed(&draft, Destination::Permanent);
    let removed = ["a", "b"].map(|name| Patch {
        path: vec!["plugin_text_sizes".into(), name.into()],
        node: None,
        reset: false,
    });
    assert_eq!(commit.into_edit().patches, removed);
}

/// It is a change without an effect, and not a wish to save what the session has.
#[test]
fn an_empty_key_mode_writes_nothing() {
    let mut state = snapshot(keymap(vec![binding(&["a"], &["Quit"])]));
    state.saved = vec![keymap(vec![])];
    let mut draft = open_draft(&state, "keybinds");
    let insert = draft.stage_insert(at(&draft, &[]), 1, leaf("tab")).unwrap();
    draft.apply(insert, false).unwrap();
    assert!(draft.has_edits());
    for destination in BOTH {
        assert!(committed(&draft, destination)
            .into_edit()
            .patches
            .is_empty());
    }
}

#[test]
fn a_removed_entry_is_restored_by_its_path() {
    let state = snapshot(section("env", vec![node("A", vec![json!("1")], vec![])]));
    let restored = |state: &ConfigurationSnapshot| {
        let mut draft = open_draft(state, "env");
        draft.restore(vec!["env".into(), "B".into()]);
        draft
    };
    let draft = restored(&state);
    assert!(draft.has_edits());
    assert_eq!(draft.change_list()[0].kind, ChangeKind::Reset);
    // Another client's change does not lose it.
    let mut fresh = state.clone();
    fresh.revision = "fresh".into();
    for layer in fresh.clients.values_mut().chain([&mut fresh.saved]) {
        layer[0].children.clear();
    }
    let draft = draft.rebase(Rc::new(fresh)).unwrap();
    assert!(draft.newer(&Destination::Permanent).unwrap().is_empty());
    let pending = draft.commit(Destination::Permanent).unwrap();
    let commit = settled(draft.snapshot(), pending, |state, edit| {
        assert_eq!(edit.reset, [["env", "B"]]);
        let entry = node("B", vec![json!("2")], vec![]);
        written(
            state,
            &Edit {
                patches: vec![patch(&["env", "B"], entry)],
                reset: vec![],
                ..edit.clone()
            },
        )
    });
    // The user asked for this value, whatever it is.
    assert!(commit.unwrap().replaces().is_empty());
}

pub(crate) fn keymap(bindings: Vec<Node>) -> Node {
    section("keybinds", vec![section("normal", bindings)])
}

pub(crate) fn binding(chords: &[&str], actions: &[&str]) -> Node {
    node(
        "bind",
        chords.iter().map(|chord| json!(chord)).collect(),
        actions.iter().map(|name| leaf(name)).collect(),
    )
}

#[test]
fn confirmed_binding_replacement_touches_only_claimed_chords() {
    let grouped = binding(&["Ctrl Shift a", "Ctrl b"], &["Quit", "Copy"]);
    let mut state = snapshot(keymap(vec![grouped, binding(&["Ctrl c"], &["NoOp"])]));
    state.overrides.push(patch(
        &["keybinds", "normal", "bind:[\"Ctrl c\"]"],
        binding(&["Ctrl c"], &["NoOp"]),
    ));
    let mut draft = open_draft(&state, "keybinds");
    let mode = at(&draft, &[0]);
    let original = at(&draft, &[0, 0]);
    let insert = || binding(&["ctrl A"], &["Copy", "Quit"]);
    let staged = draft.stage_insert(mode, 2, insert()).unwrap();
    assert_eq!(staged.collisions()[0].0, original);
    assert!(draft.apply(staged, false).is_err());
    let stale = draft.stage_insert(mode, 2, insert()).unwrap();
    let action = at(&draft, &[0, 0, 0]);
    draft
        .set_property(action, "example", Scalar::Text, "changed")
        .unwrap();
    assert!(draft.apply(stale, true).is_err());
    let change = draft.stage_replace(action, leaf("Quit")).unwrap();
    draft.apply(change, false).unwrap();
    let staged = draft.stage_insert(mode, 2, insert()).unwrap();
    draft.apply(staged, true).unwrap();
    assert_eq!(at(&draft, &[0, 0]), original);
    assert_eq!(
        draft.root().unwrap().children()[0].children()[0].node(),
        binding(&["Ctrl b"], &["Quit", "Copy"])
    );
    let edit = wire(&draft, Destination::Permanent);
    assert_eq!(
        edit.patches,
        [patch(
            &["keybinds", "normal", "bind:[\"Ctrl Shift a\"]"],
            binding(&["Ctrl Shift a"], &["Copy", "Quit"])
        )]
    );
    assert_eq!(edit.revision, "opening-revision");
    assert_eq!(edit.destination, Destination::Permanent);
}

#[test]
fn chord_field_changes_validate_the_actions_of_the_moved_binding() {
    let grouped = binding(&["Ctrl x", "Ctrl z"], &["Copy", "Quit"]);
    let neighbor = binding(&["Ctrl c"], &["NoOp"]);
    let mut state = snapshot(keymap(vec![grouped, neighbor.clone()]));
    state.overrides.push(patch(
        &["keybinds", "normal", "bind:[\"Ctrl c\"]"],
        neighbor.clone(),
    ));
    let different = vec![keymap(vec![
        binding(&["Ctrl x"], &["Quit"]),
        binding(&["Ctrl z"], &["Copy", "Quit"]),
        neighbor,
    ])];
    for changed in [
        {
            let mut changed = state.clone();
            changed.saved = different.clone();
            changed
        },
        {
            let mut changed = state.clone();
            changed.clients.insert("2".into(), different);
            changed
        },
    ] {
        let mut draft = open_draft(&changed, "keybinds");
        let id = at(&draft, &[0, 0]);
        let action = at(&draft, &[0, 0, 0]);
        draft.set_argument(id, 0, Scalar::Text, "ctrl y").unwrap();
        for destination in [Destination::Session, Destination::Permanent] {
            conflict(&draft, destination, "would copy binding actions");
        }
        assert_eq!(at(&draft, &[0, 0, 0]), action);
        let explicit = draft
            .stage_replace(id, binding(&["Ctrl y", "Ctrl z"], &["Copy", "Quit"]))
            .unwrap();
        draft.apply(explicit, false).unwrap();
        assert_eq!(wire(&draft, Destination::Permanent).patches.len(), 2);
    }

    let mut draft = open_draft(&state, "keybinds");
    draft
        .set_argument(at(&draft, &[0, 0]), 0, Scalar::Text, "Ctrl y")
        .unwrap();
    for destination in [Destination::Session, Destination::Permanent] {
        assert_eq!(
            wire(&draft, destination).patches,
            [
                Patch {
                    path: ["keybinds", "normal", "bind:[\"Ctrl x\"]"]
                        .map(str::to_owned)
                        .to_vec(),
                    node: None,
                    reset: false,
                },
                patch(
                    &["keybinds", "normal", "bind:[\"Ctrl y\"]"],
                    binding(&["Ctrl y"], &["Copy", "Quit"])
                ),
            ]
        );
    }
}

#[test]
fn wire_distinct_chord_aliases_conflict_across_layers_and_overrides() {
    let mut state = snapshot(keymap(vec![
        binding(&["Ctrl Shift a"], &["Copy"]),
        binding(&["Ctrl b"], &["NoOp"]),
    ]));
    state.clients.get_mut("1").unwrap()[0].children[0].children[0].arguments =
        vec![json!("Ctrl A")];
    let unrelated = patch(
        &["keybinds", "normal", "bind:[\"Ctrl b\"]"],
        binding(&["Ctrl b"], &["NoOp"]),
    );
    state.overrides.push(unrelated.clone());
    let mut draft = open_draft(&state, "keybinds");
    draft.remove(at(&draft, &[0, 0])).unwrap();
    conflict(&draft, Destination::Permanent, "different wire paths");
    assert_eq!(state.overrides, [unrelated]);

    state.clients.get_mut("1").unwrap()[0] = state.saved[0].clone();
    state.overrides.push(patch(
        &["keybinds", "normal"],
        section("normal", vec![binding(&["Ctrl A"], &["Copy"])]),
    ));
    let mut draft = open_draft(&state, "keybinds");
    draft.remove(at(&draft, &[0, 0])).unwrap();
    conflict(&draft, Destination::Session, "different wire paths");
}

#[test]
fn binding_action_reorder_preserves_configuration_and_rejects_normalization() {
    for input in ["Ctrl a", "ctrl a", "not a chord"] {
        let custom = node(
            "LaunchOrFocusPlugin",
            vec![json!("yinz:strider")],
            vec![node("bind", vec![json!(input)], vec![])],
        );
        let state = snapshot(keymap(vec![node(
            "bind",
            vec![json!("Ctrl x")],
            vec![custom.clone(), leaf("NoOp")],
        )]));
        let mut draft = open_draft(&state, "keybinds");
        draft
            .move_child(at(&draft, &[0, 0]), at(&draft, &[0, 0, 1]), 0)
            .unwrap();
        if input == "Ctrl a" {
            assert_eq!(
                wire(&draft, Destination::Session).patches,
                [patch(
                    &["keybinds", "normal", "bind:[\"Ctrl x\"]"],
                    node("bind", vec![json!("Ctrl x")], vec![leaf("NoOp"), custom])
                ),]
            );
        } else {
            assert!(draft.edit(Destination::Session).is_err());
            assert!(draft.edit(Destination::Permanent).is_err());
        }
    }
}

#[test]
fn covering_override_blocks_partial_replacement_but_allows_explicit_scope() {
    let original = section(
        "context_menu",
        vec![section(
            "Open",
            vec![node("Action", vec![json!("Copy")], vec![])],
        )],
    );
    let mut state = snapshot(original.clone());
    state.overrides.push(patch(&["context_menu"], original));
    let mut draft = open_draft(&state, "context_menu");
    draft
        .set_argument(at(&draft, &[0, 0]), 0, Scalar::Text, "Quit")
        .unwrap();
    conflict(
        &draft,
        Destination::Permanent,
        "overlapping session override",
    );
    draft
        .replace_section(section("context_menu", vec![leaf("separator")]))
        .unwrap();
    assert_eq!(
        wire(&draft, Destination::Permanent).patches[0].path,
        ["context_menu"]
    );
}

#[test]
fn validates_scalar_input_and_distinguishes_explicit_reconciliation() {
    let integer = Scalar::Integer {
        minimum: None,
        maximum: None,
    };
    for value in [-9_007_199_254_740_991_i64, 0, 9_007_199_254_740_991] {
        assert_eq!(integer.parse(&value.to_string()).unwrap(), json!(value));
    }
    for value in [
        "",
        "-",
        "+1",
        "1.5",
        "1e2",
        " 1",
        "1 ",
        "٢",
        "-9007199254740992",
        "9007199254740992",
        "9223372036854775808",
    ] {
        assert!(integer.parse(value).is_err(), "{value:?}");
    }
    assert!(Scalar::Boolean.parse("perhaps").is_err());
    assert!(Scalar::Choice(&["on".into()]).parse(" on ").is_err());

    let mut state = snapshot(node("scroll_buffer_size", vec![json!(4)], vec![]));
    state.catalog.push(ConfigurationSetting {
        name: "scroll_buffer_size".into(),
        label: String::new(),
        kind: "number".into(),
        choices: vec![],
        minimum: Some(1),
        maximum: Some(12),
        help: String::new(),
        timing: "On next session start".into(),
        path: vec![],
        default: String::new(),
        category: String::new(),
        range: None,
    });
    state.clients.get_mut("1").unwrap()[0].arguments = vec![json!(7)];
    let mut draft = open_draft(&state, "scroll_buffer_size");
    assert!(draft.edit(Destination::Session).unwrap().is_none());
    assert!(draft.set_scalar("13").is_err());
    assert!(draft.set_scalar("0").is_err());
    assert_eq!(draft.root().unwrap().node().arguments, [json!(7)]);
    for value in ["7", "4"] {
        draft.set_scalar(value).unwrap();
        conflict(&draft, Destination::Session, "permanently");
        let edit = wire(&draft, Destination::Permanent);
        assert_eq!(
            edit.patches[0].node.as_ref().unwrap().arguments,
            [json!(value.parse::<i32>().unwrap())]
        );
    }

    state.clients.get_mut("1").unwrap()[0] = state.saved[0].clone();
    state
        .overrides
        .push(patch(&["scroll_buffer_size"], state.saved[0].clone()));
    let mut draft = open_draft(&state, "scroll_buffer_size");
    draft.set_scalar("4").unwrap();
    assert_eq!(
        wire(&draft, Destination::Permanent).patches,
        state.overrides
    );
    let root = at(&draft, &[]);
    draft.reset(root, true).unwrap();
    conflict(&draft, Destination::Permanent, "overlap");
}

#[test]
fn exact_text_opaque_values_and_absent_fallbacks() {
    let mut option = node("A", vec![json!("  original\n")], vec![]);
    option.properties.insert("opaque".into(), Value::Null);
    let state = snapshot(section("env", vec![option]));
    let mut draft = Draft::open(Rc::new(state.clone()), "absent", "env").unwrap();
    assert_eq!(draft.original(), draft.saved().unwrap());
    let id = at(&draft, &[0]);
    draft.set_argument(id, 0, Scalar::Text, "").unwrap();
    assert_eq!(
        draft.root().unwrap().children()[0].node().arguments,
        [json!("")]
    );
    conflict(&draft, Destination::Permanent, "boolean or number");
    draft
        .set_argument(id, 0, Scalar::Text, "  original\n")
        .unwrap();
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());
    let root = at(&draft, &[]);
    assert!(draft.stage_insert(root, 99, leaf("bad")).is_err());
    assert!(draft.stage_insert(root, 1, leaf("")).is_err());

    let mut empty = state.clone();
    empty.saved.clear();
    let draft = Draft::open(Rc::new(empty.clone()), "absent", "env").unwrap();
    assert!(draft.original().is_none());
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());

    let mut state = snapshot(section(
        "ui",
        vec![node("text", vec![json!("old")], vec![])],
    ));
    state.saved.push(leaf("terminal"));
    assert!(Draft::open(Rc::new(state.clone()), "absent", "terminal").is_err());
    let mut draft = open_draft(&state, "ui");
    let text = at(&draft, &[0]);
    for input in ["  text\n", ""] {
        draft.set_argument(text, 0, Scalar::Text, input).unwrap();
        assert_eq!(
            wire(&draft, Destination::Session).patches[0]
                .node
                .as_ref()
                .unwrap()
                .arguments,
            [json!(input)]
        );
    }
}

#[test]
fn resets_are_distinct_coalesced_and_must_be_disjoint() {
    let state = snapshot(section("context_menu", vec![leaf("A"), leaf("B")]));
    for destination in [Destination::Session, Destination::Permanent] {
        let mut draft = open_draft(&state, "context_menu");
        let root = at(&draft, &[]);
        let a = at(&draft, &[0]);
        let b = at(&draft, &[1]);
        draft.reset(a, true).unwrap();
        draft.reset(a, true).unwrap();
        let reset = wire(&draft, destination.clone());
        assert_eq!(reset.reset, [vec!["context_menu".to_string(), "A".into()]]);
        assert!(reset.patches.is_empty());
        let add = draft.stage_insert(root, 2, leaf("C")).unwrap();
        let c = draft.apply(add, false).unwrap();
        let edit = wire(&draft, destination.clone());
        assert_eq!(edit.reset, reset.reset);
        assert_eq!(edit.patches, [patch(&["context_menu", "C"], leaf("C"))]);
        draft.remove(c).unwrap();
        draft.move_child(root, b, 0).unwrap();
        conflict(&draft, destination.clone(), "overlap");
        draft.move_child(root, b, 1).unwrap();
        draft.remove(a).unwrap();
        conflict(&draft, destination.clone(), "overlap");
        draft.reset(a, false).unwrap();
        let edit = wire(&draft, destination);
        assert!(edit.reset.is_empty());
        assert!(edit.patches[0].node.is_none());
        assert!(!edit.patches[0].reset);
    }
}

#[test]
fn env_is_a_map_and_uses_the_combined_wire_batch_limit() {
    let state = snapshot(section(
        "env",
        (0..1026)
            .map(|i| node(&format!("key{i}"), vec![json!("old")], vec![]))
            .collect(),
    ));
    let mut draft = open_draft(&state, "env");
    let ids: Vec<_> = draft
        .root()
        .unwrap()
        .children()
        .iter()
        .map(DraftNode::id)
        .collect();
    let parent = at(&draft, &[]);
    draft.move_child(parent, ids[1025], 0).unwrap();
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());
    for &id in &ids[..1023] {
        draft.set_argument(id, 0, Scalar::Text, "new").unwrap();
    }
    draft.reset(ids[1025], true).unwrap();
    let mixed = wire(&draft, Destination::Permanent);
    assert_eq!(mixed.patches.len(), 1023);
    assert_eq!(mixed.reset.len(), 1);
    draft
        .set_argument(ids[1023], 0, Scalar::Text, "new")
        .unwrap();
    conflict(&draft, Destination::Permanent, "limit 1024");
    draft.reset(ids[1025], false).unwrap();
    assert_eq!(wire(&draft, Destination::Permanent).patches.len(), 1024);
    draft
        .set_argument(ids[1024], 0, Scalar::Text, "new")
        .unwrap();
    conflict(&draft, Destination::Permanent, "limit 1024");
    conflict(&draft, Destination::Session, "permanently");
}

#[test]
fn background_plugin_order_is_local_even_when_locations_repeat() {
    let plugin = |value| {
        section(
            "yinz:strider",
            vec![node("example", vec![json!(value)], vec![])],
        )
    };
    let state = snapshot(section(
        "load_plugins",
        vec![plugin("one"), leaf("yinz:configuration"), plugin("two")],
    ));
    let mut draft = open_draft(&state, "load_plugins");
    let parent = at(&draft, &[]);
    let moved = at(&draft, &[2]);
    draft.move_child(parent, moved, 0).unwrap();
    assert_eq!(at(&draft, &[0]), moved);
    for destination in [Destination::Session, Destination::Permanent] {
        assert!(draft.edit(destination).unwrap().is_none());
    }
    let mut whole = open_draft(&state, "load_plugins");
    whole.replace_section(draft.root().unwrap().node()).unwrap();
    assert!(whole.edit(Destination::Permanent).unwrap().is_none());
    let insert = draft
        .stage_insert(parent, 0, leaf("yinz:status-bar"))
        .unwrap();
    draft.apply(insert, false).unwrap();
    assert_eq!(
        wire(&draft, Destination::Permanent).patches,
        [patch(
            &["load_plugins", "yinz:status-bar"],
            leaf("yinz:status-bar")
        ),]
    );
}

#[test]
fn hooks_order_is_local_and_value_changes_stay_narrow() {
    let entry = |name, value| node(name, vec![json!(value)], vec![]);
    let mut agent_exit = entry("agent_exit", "yinz:agent-exit");
    agent_exit.children = vec![entry("alpha", "one"), entry("beta", "two")];
    let mut state = snapshot(section(
        "hooks",
        vec![
            agent_exit,
            entry("context_menu", ""),
            entry("notification", ""),
        ],
    ));
    state.saved[0].children[0].children[0] = entry("alpha", "saved");
    state.overrides.push(patch(
        &["hooks", "agent_exit", "alpha"],
        entry("alpha", "one"),
    ));
    let mut draft = open_draft(&state, "hooks");
    let agent_exit = at(&draft, &[0]);
    let beta = at(&draft, &[0, 1]);
    draft.move_child(agent_exit, beta, 0).unwrap();
    let mut whole_hook = open_draft(&state, "hooks");
    let replace = whole_hook
        .stage_replace(
            at(&whole_hook, &[0]),
            draft.root().unwrap().children()[0].node(),
        )
        .unwrap();
    whole_hook.apply(replace, false).unwrap();
    let menu = at(&draft, &[1]);
    draft.move_child(at(&draft, &[]), menu, 0).unwrap();
    let mut whole = open_draft(&state, "hooks");
    whole.replace_section(draft.root().unwrap().node()).unwrap();
    for destination in [Destination::Session, Destination::Permanent] {
        assert!(draft.edit(destination.clone()).unwrap().is_none());
        assert!(whole_hook.edit(destination.clone()).unwrap().is_none());
        assert!(whole.edit(destination).unwrap().is_none());
    }
    draft
        .set_argument(menu, 0, Scalar::Text, "yinz:context-menu")
        .unwrap();
    for destination in [Destination::Session, Destination::Permanent] {
        assert_eq!(
            wire(&draft, destination).patches,
            [patch(
                &["hooks", "context_menu"],
                entry("context_menu", "yinz:context-menu")
            )]
        );
    }
    draft
        .set_argument(beta, 0, Scalar::Text, "changed")
        .unwrap();
    for destination in [Destination::Session, Destination::Permanent] {
        assert_eq!(
            wire(&draft, destination).patches,
            [
                patch(
                    &["hooks", "context_menu"],
                    entry("context_menu", "yinz:context-menu")
                ),
                patch(&["hooks", "agent_exit", "beta"], entry("beta", "changed")),
            ]
        );
    }
}

#[test]
fn themes_cannot_carry_name_only_inspection_nodes() {
    let original = section("themes", vec![leaf("dark"), leaf("light")]);
    let state = snapshot(original);
    let mut draft = open_draft(&state, "themes");
    let root = at(&draft, &[]);
    draft
        .set_property(root, "changed", Scalar::Text, "value")
        .unwrap();
    conflict(&draft, Destination::Session, "full theme");
}

const BOTH: [Destination; 2] = [Destination::Session, Destination::Permanent];

/// What the layers hold when every written layer takes the patches as they are. The real
/// host is covered by the round trips in `src/unit/builtin_packaging`.
pub(crate) fn written(state: &ConfigurationSnapshot, edit: &Edit) -> ConfigurationSnapshot {
    fn set(nodes: &mut Vec<Node>, parent: &[String], path: &[String], node: Option<&Node>) {
        let (part, tail) = path.split_first().unwrap();
        let wanted = part_of(parent, part);
        let found = nodes
            .iter()
            .position(|node| part_of(parent, &key(node)) == wanted);
        match (found, node) {
            (Some(index), _) if !tail.is_empty() => {
                let path = [parent, std::slice::from_ref(part)].concat();
                set(&mut nodes[index].children, &path, tail, node);
                if parent.is_empty() && groups_entries(&path) && nodes[index] == empty_node(part) {
                    nodes.remove(index);
                }
            },
            (Some(index), Some(node)) => nodes[index] = node.clone(),
            (Some(_), None) => nodes.retain(|node| part_of(parent, &key(node)) != wanted),
            (None, Some(node)) if tail.is_empty() => nodes.push(node.clone()),
            (None, None) if parent.is_empty() || tail.is_empty() => {},
            (None, node) => {
                let group = [parent, std::slice::from_ref(part)].concat();
                assert!(
                    groups_entries(&group) && tail.len() == 1,
                    "the host would create an empty parent for {path:?}"
                );
                nodes.extend(node.map(|node| Node {
                    children: vec![node.clone()],
                    ..empty_node(part)
                }));
            },
        }
    }
    fn part_of(parent: &[String], part: &str) -> String {
        match (parent, chord_path(part)) {
            ([root, _], Ok(Some((_, args)))) if root == "keybinds" && args.len() == 1 => {
                format!("{:?}", parse_chord(&args[0]).unwrap())
            },
            _ => part.to_owned(),
        }
    }
    let mut after = state.clone();
    let mut layers: Vec<_> = after.clients.values_mut().collect();
    if edit.destination == Destination::Permanent {
        layers.push(&mut after.saved);
    }
    for layer in layers {
        *layer = layer.iter().map(diff_node).collect();
        for path in &edit.reset {
            set(layer, &[], path, None);
        }
        for patch in &edit.patches {
            set(layer, &[], &patch.path, patch.node.as_ref());
        }
    }
    after
}

/// Finish a commit against the result that [`written`] gives.
fn committed(draft: &Draft, destination: Destination) -> Commit {
    settled(
        draft.snapshot(),
        draft.commit(destination).unwrap(),
        written,
    )
    .unwrap()
}

/// Answer every request of a commit with `host`.
pub(crate) fn settled(
    state: &ConfigurationSnapshot,
    mut pending: Pending,
    host: impl Fn(&ConfigurationSnapshot, &Edit) -> ConfigurationSnapshot,
) -> Result<Commit> {
    loop {
        pending = match pending {
            Pending::Ready(commit) => return Ok(commit),
            Pending::Preview(preview) => {
                let request = preview.request();
                assert!(request.preview);
                preview.finish(&host(state, &request))?
            },
        };
    }
}

/// Finish a commit whose edit leaves `after` behind.
fn finished(preview: Preview, after: &ConfigurationSnapshot) -> Result<Commit> {
    let pending = preview.finish(after)?;
    settled(after, pending, written)
}

/// Every listed value as `path @ layer = names or values`.
fn listed(draft: &Draft, destination: Destination) -> Vec<String> {
    let commit = committed(draft, destination);
    let replaces = commit.replaces().iter();
    replaces
        .map(|replacement| {
            let layer = match &replacement.layer {
                Layer::Saved => "saved".to_owned(),
                Layer::Client(id) => id.clone(),
            };
            let current: Vec<_> = replacement
                .current
                .iter()
                .map(|node| {
                    if is_chord_node(&node.name) || replacement.section {
                        let children = node.children.iter().map(|child| child.name.as_str());
                        children.collect::<Vec<_>>().join("+")
                    } else {
                        let mut values: Vec<_> =
                            node.arguments.iter().map(Value::to_string).collect();
                        values.extend(node.properties.values().map(Value::to_string));
                        values.join("+")
                    }
                })
                .collect();
            format!("{} @ {layer} = {current:?}", replacement.path.join("/"))
        })
        .collect()
}

/// Client 1 holds `first`, client 2 `second`, and the file `saved`.
pub(crate) fn layers(first: Node, second: Node, saved: Node) -> ConfigurationSnapshot {
    let mut state = snapshot(first);
    state.clients.insert("2".into(), vec![second]);
    state.saved = vec![saved];
    state
}

pub(crate) fn location(name: &str, value: &str) -> Node {
    Node {
        properties: BTreeMap::from([("location".into(), json!(value))]),
        ..leaf(name)
    }
}

fn rename(draft: &mut Draft, position: &[usize], name: &str) {
    let id = at(draft, position);
    let node = Node {
        name: name.into(),
        ..draft.entry(id).unwrap().node()
    };
    let change = draft.stage_replace(id, node).unwrap();
    draft.apply(change, true).unwrap();
}

fn add(draft: &mut Draft, parent: &[usize], node: Node) -> NodeId {
    let parent = at(draft, parent);
    let end = draft.entry(parent).unwrap().children().len();
    let change = draft.stage_insert(parent, end, node).unwrap();
    draft.apply(change, true).unwrap()
}

#[test]
fn commit_falls_back_to_the_smallest_scope_that_every_layer_accepts() {
    // A changed middle entry of an ordered section.
    for root in ["context_menu", "overlay_tab_plugins"] {
        let state = snapshot(section(
            root,
            ["a", "b", "c"].map(|name| location(name, name)).to_vec(),
        ));
        let mut draft = open_draft(&state, root);
        let id = at(&draft, &[1]);
        draft
            .set_property(id, "location", Scalar::Text, "new")
            .unwrap();
        let commit = committed(&draft, Destination::Permanent);
        assert!(commit.replaces().is_empty());
        let edit = commit.into_edit();
        assert_eq!(edit.patches.len(), 1);
        let changed = edit.patches[0].node.as_ref().unwrap();
        let order = changed.children.iter().map(|child| child.name.as_str());
        assert_eq!(order.collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(changed.children[1].properties["location"], "new");
    }
    // An entry that exists only in the session.
    let base = || vec![location("a", "one")];
    let with = |extra| section("plugins", [base(), vec![extra]].concat());
    let mut state = snapshot(with(location("b", "two")));
    state.saved = vec![section("plugins", base())];
    state
        .overrides
        .push(patch(&["plugins", "b"], location("b", "two")));
    for destination in BOTH {
        let mut draft = open_draft(&state, "plugins");
        let id = at(&draft, &[1]);
        draft
            .set_property(id, "location", Scalar::Text, "new")
            .unwrap();
        let commit = committed(&draft, destination.clone());
        // The file never had the entry that the editor showed.
        let expected = match destination {
            Destination::Session => vec![],
            Destination::Permanent => vec![Replacement {
                layer: Layer::Saved,
                path: vec!["plugins".into(), "b".into()],
                current: vec![],
                effective: None,
                section: false,
            }],
        };
        assert_eq!(commit.replaces(), expected);
        assert_eq!(
            commit.into_edit().patches,
            [patch(&["plugins", "b"], location("b", "new"))],
            "{destination:?}"
        );
    }
    // A chord that a session edit removed.
    let quit = || binding(&["Ctrl x"], &["Quit"]);
    let path = ["keybinds", "normal", "bind:[\"Ctrl x\"]"];
    let mut state = snapshot(keymap(vec![binding(&["Ctrl c"], &["Copy"])]));
    state.saved = vec![keymap(vec![binding(&["Ctrl c"], &["Copy"]), quit()])];
    state.overrides.push(Patch {
        node: None,
        ..patch(&path, quit())
    });
    for destination in BOTH {
        let mut draft = open_draft(&state, "keybinds");
        add(&mut draft, &[0], binding(&["Ctrl x"], &["NoOp"]));
        conflict(&draft, destination.clone(), "Insertion would replace");
        let edit = committed(&draft, destination).into_edit();
        assert_eq!(
            edit.patches,
            [patch(&path, binding(&["Ctrl x"], &["NoOp"]))]
        );
    }
}

#[test]
fn wider_commits_keep_the_errors_that_are_not_about_layers() {
    let refused = |draft: &Draft, destination, message: &str| {
        let error = draft.commit(destination).unwrap_err().to_string();
        assert!(error.contains(message), "{error}");
    };
    let mut state = snapshot(section("env", vec![node("A", vec![json!("1")], vec![])]));
    state
        .section_timing
        .insert("env".into(), "On next session start".into());
    let mut draft = open_draft(&state, "env");
    let id = at(&draft, &[0]);
    draft.set_argument(id, 0, Scalar::Text, "2").unwrap();
    refused(
        &draft,
        Destination::Session,
        "can only be saved permanently",
    );
    assert!(draft.commit(Destination::Permanent).is_ok());

    // A reset that overlaps the entry written by the same draft.
    let state = snapshot(section("plugins", vec![location("a", "1")]));
    let mut draft = open_draft(&state, "plugins");
    let id = at(&draft, &[0]);
    draft
        .set_property(id, "location", Scalar::Text, "2")
        .unwrap();
    draft.reset(id, true).unwrap();
    let narrow = draft.edit(Destination::Session).unwrap_err().to_string();
    refused(&draft, Destination::Session, &narrow);
}

#[test]
fn commits_list_the_bindings_of_other_layers_that_they_replace() {
    let keys = |action: &str| {
        keymap(vec![
            binding(&["Ctrl a"], &["Copy"]),
            binding(&["Ctrl b"], &[action]),
        ])
    };
    let state = layers(keys("Quit"), keys("Detach"), keys("Quit"));
    let target = "keybinds/normal/bind:[\"Ctrl b\"] @ 2 = [\"Detach\"]";
    for destination in BOTH {
        // Move one chord onto another.
        let mut draft = open_draft(&state, "keybinds");
        let id = at(&draft, &[0, 0]);
        let moved = binding(&["Ctrl b"], &["Copy"]);
        let change = draft.stage_replace(id, moved).unwrap();
        draft.apply(change, true).unwrap();
        assert_eq!(listed(&draft, destination.clone()), [target]);

        let mut draft = open_draft(&state, "keybinds");
        draft.remove(at(&draft, &[0, 1])).unwrap();
        assert_eq!(listed(&draft, destination.clone()), [target]);

        // Editing the actions of one binding replaces all of them.
        let mut draft = open_draft(&state, "keybinds");
        rename(&mut draft, &[0, 1, 0], "NoOp");
        assert_eq!(listed(&draft, destination.clone()), [target]);
    }
    // The spelling of a chord and its group do not matter.
    let grouped = keymap(vec![binding(&["ctrl b", "ctrl a"], &["Quit"])]);
    let state = layers(keys("Quit"), grouped, keys("Quit"));
    let mut draft = open_draft(&state, "keybinds");
    draft.remove(at(&draft, &[0, 1])).unwrap();
    // Only the whole section has a path for both spellings. Client 2 has another action for
    // the chord that nobody edited.
    let target = "keybinds/normal/bind:[\"ctrl a\"] @ 2 = [\"Quit\"]";
    assert_eq!(listed(&draft, Destination::Session), [target]);
}

#[test]
fn saved_only_differences_are_listed_only_for_permanent_commits() {
    let keys = |action: &str| keymap(vec![binding(&["Ctrl b"], &[action])]);
    let state = layers(keys("Quit"), keys("Quit"), keys("Detach"));
    let mut draft = open_draft(&state, "keybinds");
    rename(&mut draft, &[0, 0, 0], "NoOp");
    assert_eq!(listed(&draft, Destination::Session), [""; 0]);
    assert_eq!(
        listed(&draft, Destination::Permanent),
        ["keybinds/normal/bind:[\"Ctrl b\"] @ saved = [\"Detach\"]"]
    );
}

#[test]
fn replacing_an_existing_entry_lists_every_differing_layer() {
    type Entry = fn(&str, &str) -> Node;
    let cases: [(&str, Entry); 5] = [
        ("plugins", location),
        ("overlay_tab_plugins", location),
        ("load_plugins", location),
        ("hooks", |name, value| {
            node(name, vec![json!(value)], vec![])
        }),
        ("env", |name, value| node(name, vec![json!(value)], vec![])),
    ];
    for (root, entry) in cases {
        let names = if root == "hooks" {
            ["after_new_pane", "after_new_tab"]
        } else {
            ["a", "b"]
        };
        let of = |value: &str| section(root, vec![entry(names[0], "same"), entry(names[1], value)]);
        let state = layers(of("one"), of("two"), of("three"));
        for destination in BOTH {
            if root == "env" && destination == Destination::Session {
                continue;
            }
            let mut expected = vec![];
            if destination == Destination::Permanent {
                expected.push(format!("{root}/{} @ saved = {:?}", names[1], ["\"three\""]));
            }
            expected.push(format!("{root}/{} @ 2 = {:?}", names[1], ["\"two\""]));
            for adding in [false, true] {
                let mut draft = open_draft(&state, root);
                if adding {
                    add(&mut draft, &[], entry(names[1], "new"));
                } else {
                    rename(&mut draft, &[0], names[1]);
                }
                let check = |draft: &Draft, step: &str| {
                    let mut found = listed(draft, destination.clone());
                    // A whole ordered section also reports the changed order.
                    found.retain(|line| {
                        line.contains(names[1]) && !line.starts_with(&format!("{root} @"))
                    });
                    assert_eq!(
                        found, expected,
                        "{root} adding={adding} {destination:?} {step}"
                    );
                };
                check(&draft, "once");
                let copy = draft.clone();
                check(&copy, "cloned");
                let index = usize::from(adding);
                let id = at(&draft, &[index]);
                let fields = entry(names[1], "later");
                draft
                    .replace_fields(id, fields.arguments, fields.properties)
                    .unwrap();
                check(&draft, "edited");
                let mut fresh = state.clone();
                fresh.revision = "fresh".into();
                let draft = draft.rebase(Rc::new(fresh)).unwrap();
                check(&draft, "rebased");
            }
            // The same change made only to the fields of the same entry is approved as shown.
            let mut draft = open_draft(&state, root);
            let id = at(&draft, &[1]);
            let fields = entry(names[1], "new");
            draft
                .replace_fields(id, fields.arguments, fields.properties)
                .unwrap();
            assert_eq!(listed(&draft, destination), [""; 0], "{root}");
        }
    }
}

#[test]
fn commits_list_nothing_for_values_that_stay_or_were_shown() {
    let plugins = |value: &str| section("plugins", vec![location("a", value)]);
    let replace = |state: &ConfigurationSnapshot| {
        let mut draft = open_draft(state, "plugins");
        add(&mut draft, &[], location("a", "new"));
        draft
    };
    for destination in BOTH {
        // Equal layers.
        let draft = replace(&layers(plugins("1"), plugins("1"), plugins("1")));
        assert_eq!(listed(&draft, destination.clone()), [""; 0]);
        // The other layers already hold the new value.
        let draft = replace(&layers(plugins("1"), plugins("new"), plugins("new")));
        assert_eq!(listed(&draft, destination.clone()), [""; 0]);
        // The layers have no entry, and the editor showed one.
        let none = || section("plugins", vec![]);
        let draft = replace(&layers(plugins("1"), none(), none()));
        let found = listed(&draft, destination.clone());
        assert!(
            found.contains(&"plugins/a @ 2 = []".to_owned()),
            "{found:?}"
        );
        // A new entry that no layer has.
        let mut draft = open_draft(&layers(none(), none(), none()), "plugins");
        add(&mut draft, &[], location("a", "new"));
        assert_eq!(listed(&draft, destination.clone()), [""; 0]);
        // An unchanged draft still gives an edit to send.
        let draft = open_draft(&layers(plugins("1"), plugins("2"), plugins("1")), "plugins");
        let commit = committed(&draft, destination);
        assert_eq!(commit.replaces(), []);
        assert!(commit.into_edit().patches.is_empty());
    }
}

fn flag(value: bool) -> Node {
    node("flag", vec![json!(value)], vec![])
}

/// One boolean setting, with a value for client 1, client 2 and the file.
fn setting_layers(first: bool, second: bool, saved: bool) -> ConfigurationSnapshot {
    let mut state = layers(flag(first), flag(second), flag(saved));
    state.sections.clear();
    state.catalog = vec![ConfigurationSetting {
        name: "flag".into(),
        label: "flag".into(),
        kind: "boolean".into(),
        choices: vec!["Enabled".into(), "Disabled".into()],
        minimum: None,
        maximum: None,
        help: String::new(),
        timing: "Applies to this session".into(),
        path: vec![],
        default: String::new(),
        category: String::new(),
        range: None,
    }];
    state
}

fn preview(draft: &Draft, destination: Destination) -> Preview {
    match draft.commit(destination).unwrap() {
        Pending::Preview(preview) => preview,
        Pending::Ready(commit) => panic!("{commit:?} needs a preview"),
    }
}

#[test]
fn setting_a_scalar_lists_nothing_and_removing_it_follows_the_layers() {
    let state = setting_layers(true, false, false);
    for destination in BOTH {
        let mut draft = open_draft(&state, "flag");
        draft.set_scalar("Disabled").unwrap();
        assert_eq!(listed(&draft, destination.clone()), [""; 0]);
        let mut draft = open_draft(&state, "flag");
        draft.remove(at(&draft, &[])).unwrap();
        let mut expected = vec!["flag @ 2 = [\"false\"]"];
        if destination == Destination::Permanent {
            expected.insert(0, "flag @ saved = [\"false\"]");
        }
        assert_eq!(listed(&draft, destination), expected);
    }
}

#[test]
fn resets_list_only_what_the_host_preview_changes() {
    let reset = |state: &ConfigurationSnapshot| {
        let draft = open_draft(state, "flag");
        draft.reset_only(at(&draft, &[])).unwrap()
    };
    for destination in BOTH {
        // An untouched default.
        let state = setting_layers(true, true, true);
        let pending = preview(&reset(&state), destination.clone());
        assert_eq!(pending.request().reset, [["flag"]]);
        assert!(pending.request().patches.is_empty());
        assert_eq!(finished(pending, &state).unwrap().replaces(), []);

        // A session override hides a saved value, which the reset keeps.
        let state = setting_layers(false, false, true);
        let after = setting_layers(true, true, true);
        let pending = preview(&reset(&state), destination.clone());
        assert_eq!(finished(pending, &after).unwrap().replaces(), []);

        // Only client 2 had a value that nobody saw.
        let state = setting_layers(false, true, true);
        let after = setting_layers(false, false, true);
        let pending = preview(&reset(&state), destination.clone());
        let commit = finished(pending, &after).unwrap();
        assert_eq!(commit.replaces().len(), 1);
        assert_eq!(commit.replaces()[0].layer, Layer::Client("2".into()));

        let mut other = after.clone();
        other.revision = "another".into();
        assert!(finished(preview(&reset(&state), destination), &other).is_err());
    }
    // The same override over a managed value, which a permanent reset removes.
    let state = setting_layers(false, false, true);
    let mut after = setting_layers(true, true, true);
    after.saved.clear();
    let commit = finished(preview(&reset(&state), Destination::Permanent), &after).unwrap();
    assert_eq!(
        commit.replaces(),
        [Replacement {
            layer: Layer::Saved,
            path: vec!["flag".into()],
            current: vec![flag(true)],
            effective: None,
            section: false,
        }]
    );
}

#[test]
fn resetting_a_section_names_the_entries_it_changes() {
    let plugins =
        |value: &str| section("plugins", vec![location("a", "same"), location("b", value)]);
    let state = layers(plugins("1"), plugins("2"), plugins("1"));
    let mut draft = open_draft(&state, "plugins");
    // Other changes do not belong to a reset.
    add(&mut draft, &[], location("c", "new"));
    let draft = draft.reset_only(at(&draft, &[])).unwrap();
    for destination in BOTH {
        let pending = preview(&draft, destination);
        assert!(pending.request().patches.is_empty());
        let after = layers(plugins("1"), plugins("1"), plugins("1"));
        let commit = finished(pending, &after).unwrap();
        assert_eq!(commit.replaces().len(), 1);
        assert_eq!(commit.replaces()[0].path, ["plugins", "b"]);
        assert_eq!(commit.replaces()[0].current, [location("b", "2")]);
    }
}

#[test]
fn permanent_patches_follow_the_preview_when_another_file_wins() {
    let plugins = |value: &str| section("plugins", vec![location("a", value)]);
    let state = layers(plugins("1"), plugins("2"), plugins("3"));
    let mut draft = open_draft(&state, "plugins");
    add(&mut draft, &[], location("a", "new"));
    // A later file keeps its own value. The write changes neither the file nor client 2, and
    // client 1 gets that value instead of the drafted one.
    let after = layers(plugins("3"), plugins("2"), plugins("3"));
    let commit = finished(preview(&draft, Destination::Permanent), &after).unwrap();
    let changed = |commit: &Commit| -> Vec<(Layer, Vec<Node>)> {
        let replaces = commit.replaces().iter();
        replaces
            .map(|value| (value.layer.clone(), value.current.clone()))
            .collect()
    };
    let client = |id: &str, value| (Layer::Client(id.into()), vec![location("a", value)]);
    assert_eq!(changed(&commit), [client("1", "1")]);
    assert_eq!(commit.overridden(), [["plugins", "a"]]);
    let commit = finished(
        preview(&draft, Destination::Permanent),
        &layers(plugins("3"), plugins("3"), plugins("3")),
    )
    .unwrap();
    assert_eq!(changed(&commit), [client("1", "1"), client("2", "2")]);
    // Without such a file the entry arrives.
    let commit = committed(&draft, Destination::Permanent);
    assert_eq!(commit.overridden(), [[""; 0]; 0]);

    // The save changes nothing at all here, so the drafted entry is the only sign of that.
    let env = |value: &str| section("env", vec![node("A", vec![json!(value)], vec![])]);
    let state = layers(env("1"), env("1"), env("1"));
    let mut draft = open_draft(&state, "env");
    draft
        .set_argument(at(&draft, &[0]), 0, Scalar::Text, "new")
        .unwrap();
    let commit = finished(preview(&draft, Destination::Permanent), &state).unwrap();
    assert_eq!(commit.replaces(), []);
    assert_eq!(commit.overridden(), [["env", "A"]]);
}

/// A commit never claims to have saved a setting that another file decides.
#[test]
fn a_setting_that_another_file_overrides_is_refused() {
    let mut draft = open_draft(&setting_layers(true, true, true), "flag");
    draft.set_scalar("Disabled").unwrap();
    let pending = preview(&draft, Destination::Permanent);
    let error = finished(pending, &setting_layers(true, true, true));
    let error = error.unwrap_err().to_string();
    assert!(error.contains("Nothing was saved"), "{error}");
    assert!(error.contains("flag"), "{error}");
}

#[test]
fn fields_can_be_added_and_removed_while_shifted_ones_stay_guarded() {
    let tab = |values: &[&str]| {
        section(
            "plugins",
            vec![node(
                "a",
                values.iter().map(|value| json!(value)).collect(),
                vec![],
            )],
        )
    };
    let mut state = layers(tab(&["x", "y"]), tab(&["x", "y"]), tab(&["x", "y"]));
    let mut draft = open_draft(&state, "plugins");
    let id = at(&draft, &[0]);
    draft
        .replace_fields(id, vec![json!("y")], BTreeMap::new())
        .unwrap();
    for destination in BOTH {
        assert_eq!(listed(&draft, destination.clone()), [""; 0]);
        assert!(draft.edit(destination).is_ok());
    }
    // Client 2 has another value at the argument that moves.
    state.clients.insert("2".into(), vec![tab(&["x", "z"])]);
    let mut draft = open_draft(&state, "plugins");
    let id = at(&draft, &[0]);
    draft
        .replace_fields(id, vec![json!("y")], BTreeMap::new())
        .unwrap();
    assert!(draft.edit(Destination::Session).is_err());
    assert_eq!(
        listed(&draft, Destination::Session),
        ["plugins/a @ 2 = [\"\\\"x\\\"+\\\"z\\\"\"]"]
    );
    let keys = snapshot(keymap(vec![binding(&["Ctrl a"], &["Quit"])]));
    let mut draft = open_draft(&keys, "keybinds");
    let id = at(&draft, &[0, 0]);
    assert!(draft
        .replace_fields(id, vec![json!("Ctrl b")], BTreeMap::new())
        .is_err());
}

#[test]
fn current_choices_stay_valid_when_the_catalog_drops_them() {
    let mut state = snapshot(node("flag", vec![json!("old")], vec![]));
    state.sections.clear();
    state.catalog = setting_layers(true, true, true).catalog;
    state.catalog[0].kind = "choice".into();
    state.catalog[0].choices = vec!["new".into()];
    let mut draft = open_draft(&state, "flag");
    draft.set_scalar("old").unwrap();
    assert!(draft.set_scalar("other").is_err());
    draft.set_scalar("new").unwrap();
    assert!(draft.set_scalar("old").is_err());
}

#[test]
fn rebased_settings_write_the_drafted_value_wherever_it_differs() {
    let state = setting_layers(false, false, true);
    let mut fresh = setting_layers(true, true, true);
    fresh.revision = "fresh".into();
    let mut draft = open_draft(&state, "flag");
    draft.set_scalar("Disabled").unwrap();
    let draft = draft.rebase(Rc::new(fresh.clone())).unwrap();
    let again = draft.rebase(Rc::new(fresh.clone())).unwrap();
    for (draft, destination) in [&draft, &again]
        .into_iter()
        .flat_map(|draft| BOTH.map(|destination| (draft, destination)))
    {
        assert_eq!(draft.root().unwrap().node(), flag(false));
        let edit = committed(draft, destination.clone()).into_edit();
        assert_eq!(edit.revision, "fresh");
        assert_eq!(edit.patches, [patch(&["flag"], flag(false))]);
        // The saved value is the one from before the reload.
        assert_eq!(
            listed(draft, destination),
            ["flag @ 1 = [\"true\"]", "flag @ 2 = [\"true\"]"]
        );
    }
    // Only the saved value is newer.
    let state = setting_layers(false, false, false);
    let mut draft = open_draft(&state, "flag");
    draft.set_scalar("Disabled").unwrap();
    let mut saved = setting_layers(false, false, true);
    saved.revision = "fresh".into();
    let draft = draft.rebase(Rc::new(saved)).unwrap();
    assert_eq!(
        listed(&draft, Destination::Permanent),
        ["flag @ saved = [\"true\"]"]
    );
    let commit = committed(&draft, Destination::Session);
    assert!(commit.into_edit().patches.is_empty());

    // A session save reaches a client that differs, even if this one already has the value.
    let mut draft = open_draft(&setting_layers(false, true, false), "flag");
    draft.set_scalar("Disabled").unwrap();
    let edit = committed(&draft, Destination::Session).into_edit();
    assert_eq!(edit.patches, [patch(&["flag"], flag(false))]);

    // A removal and a reset look at the fresh layers.
    let state = setting_layers(true, true, true);
    fresh.clients.insert("2".into(), vec![flag(false)]);
    let mut draft = open_draft(&state, "flag");
    draft.remove(at(&draft, &[])).unwrap();
    let draft = draft.rebase(Rc::new(fresh.clone())).unwrap();
    assert_eq!(
        listed(&draft, Destination::Session),
        ["flag @ 2 = [\"false\"]"]
    );
    let draft = open_draft(&state, "flag");
    let draft = draft.reset_only(at(&draft, &[])).unwrap();
    let draft = draft.rebase(Rc::new(fresh)).unwrap();
    let request = preview(&draft, Destination::Session).request();
    assert_eq!(
        (request.revision.as_str(), request.reset),
        ("fresh", vec![vec!["flag".to_owned()]])
    );
}

fn tabs(entries: &[(&str, &str)]) -> Node {
    section(
        "overlay_tab_plugins",
        entries
            .iter()
            .map(|(name, value)| location(name, value))
            .collect(),
    )
}

pub(crate) fn refreshed(node: Node) -> ConfigurationSnapshot {
    let mut state = layers(node.clone(), node.clone(), node);
    state.revision = "fresh".into();
    state
}

fn children(edit: &Edit) -> Vec<(String, Value)> {
    assert_eq!(edit.patches.len(), 1, "{edit:?}");
    let node = edit.patches[0].node.as_ref().unwrap();
    let children = node.children.iter();
    children
        .map(|child| (child.name.clone(), child.properties["location"].clone()))
        .collect()
}

#[test]
fn rebased_entries_keep_their_place_and_list_newer_values() {
    let old = [("a", "1"), ("b", "1")];
    let state = refreshed(tabs(&old));
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    let id = at(&draft, &[0]);
    draft
        .set_property(id, "location", Scalar::Text, "mine")
        .unwrap();
    for destination in BOTH {
        // Another client appended an entry.
        let fresh = refreshed(tabs(&[("a", "1"), ("b", "1"), ("c", "1")]));
        let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
        // A second reload applies the same changes again.
        let rebased = rebased.rebase(Rc::new(fresh)).unwrap();
        let commit = committed(&rebased, destination.clone());
        assert_eq!(commit.replaces(), []);
        let edit = commit.into_edit();
        assert_eq!(edit.revision, "fresh");
        if destination == Destination::Permanent {
            let order = [("a", "mine"), ("b", "1"), ("c", "1")];
            assert_eq!(
                children(&edit),
                order.map(|(name, value)| (name.to_owned(), json!(value)))
            );
        }
        // Another client changed the same entry.
        let fresh = refreshed(tabs(&[("a", "theirs"), ("b", "1")]));
        let rebased = draft.rebase(Rc::new(fresh)).unwrap();
        let found = listed(&rebased, destination);
        assert!(
            found.contains(&"overlay_tab_plugins/a @ 1 = [\"\\\"theirs\\\"\"]".to_owned()),
            "{found:?}"
        );
    }
}

#[test]
fn rebased_orders_list_what_they_drop_and_lost_targets_fail() {
    let state = refreshed(tabs(&[("a", "1"), ("b", "1")]));
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    draft
        .move_child(at(&draft, &[]), at(&draft, &[1]), 0)
        .unwrap();
    let fresh = Rc::new(refreshed(tabs(&[("a", "1"), ("b", "1"), ("c", "1")])));
    let rebased = draft.rebase(fresh).unwrap();
    for destination in BOTH {
        let found = listed(&rebased, destination);
        assert!(
            found.contains(&"overlay_tab_plugins/c @ 1 = [\"\\\"1\\\"\"]".to_owned()),
            "{found:?}"
        );
    }

    // Another client removed the edited entry, so the draft puts it back.
    let plugins = |names: &[&str]| {
        section(
            "plugins",
            names.iter().map(|name| location(name, "1")).collect(),
        )
    };
    let state = refreshed(plugins(&["a", "b"]));
    let mut draft = open_draft(&state, "plugins");
    let id = at(&draft, &[0]);
    draft
        .set_property(id, "location", Scalar::Text, "mine")
        .unwrap();
    let fresh = Rc::new(refreshed(plugins(&["b"])));
    let rebased = draft.rebase(fresh.clone()).unwrap();
    for destination in BOTH {
        let found = listed(&rebased, destination);
        assert!(
            found.contains(&"plugins/a @ 1 = []".to_owned()),
            "{found:?}"
        );
    }
    let mut draft = open_draft(&state, "plugins");
    draft.remove(at(&draft, &[0])).unwrap();
    let rebased = draft.rebase(fresh.clone()).unwrap();
    assert_eq!(rebased.edit(Destination::Session).unwrap(), None);
    let mut draft = open_draft(&state, "plugins");
    draft.reset(at(&draft, &[0]), true).unwrap();
    let error = draft.rebase(fresh).unwrap_err().to_string();
    assert!(error.contains("no longer exists"), "{error}");
}

#[test]
fn rebased_bindings_leave_the_other_chords_of_a_fresh_group_alone() {
    let state = refreshed(keymap(vec![binding(&["Ctrl a"], &["Quit"])]));
    let group = || binding(&["Ctrl a", "Ctrl b"], &["Quit"]);
    let fresh = Rc::new(refreshed(keymap(vec![group()])));
    let mut draft = open_draft(&state, "keybinds");
    rename(&mut draft, &[0, 0, 0], "NoOp");
    let rebased = draft.rebase(fresh.clone()).unwrap();
    let mode = rebased.root().unwrap().children()[0].node();
    assert_eq!(mode.children[0], binding(&["Ctrl b"], &["Quit"]));
    assert_eq!(mode.children[1].children, [leaf("NoOp")]);
    for destination in BOTH {
        let edit = committed(&rebased, destination).into_edit();
        assert_eq!(edit.patches.len(), 1, "{edit:?}");
        assert_eq!(
            edit.patches[0].node.as_ref().unwrap().children,
            [leaf("NoOp")]
        );
    }
    let mut draft = open_draft(&state, "keybinds");
    draft.remove(at(&draft, &[0, 0])).unwrap();
    let rebased = draft.rebase(fresh).unwrap();
    let mode = rebased.root().unwrap().children()[0].node();
    assert_eq!(mode.children, [binding(&["Ctrl b"], &["Quit"])]);
}

fn alias(location: &str, cwd: &str) -> Node {
    let properties = [("location", location), ("cwd", cwd)];
    let entry = Node {
        properties: properties
            .map(|(name, value)| (name.to_owned(), json!(value)))
            .into(),
        ..leaf("a")
    };
    section("plugins", vec![entry])
}

#[test]
fn a_reload_lists_every_layer_that_an_unedited_field_replaces() {
    let state = layers(
        alias("one", "/session"),
        alias("one", "/saved"),
        alias("one", "/saved"),
    );
    let mut draft = open_draft(&state, "plugins");
    let id = at(&draft, &[0]);
    draft
        .set_property(id, "location", Scalar::Text, "mine")
        .unwrap();
    let other = "plugins/a @ 2 = [\"\\\"/saved\\\"+\\\"one\\\"\"]";
    let saved = other.replace("@ 2", "@ saved");
    let own = other.replace("@ 2", "@ 1");
    assert_eq!(listed(&draft, Destination::Session), [other]);
    assert_eq!(listed(&draft, Destination::Permanent), [&saved, other]);
    // Client 1 loses its override before the draft is submitted.
    let fresh = Rc::new(refreshed(alias("one", "/saved")));
    let once = draft.rebase(fresh.clone()).unwrap();
    let twice = once.rebase(fresh).unwrap();
    for draft in [once, twice] {
        assert_eq!(listed(&draft, Destination::Session), [&own, other]);
        assert_eq!(
            listed(&draft, Destination::Permanent),
            [&saved, &own, other]
        );
    }
}

/// Try each combination of two values for both fields in every layer, before and after a
/// reload. The user edits only `location`.
#[test]
fn reloaded_field_edits_list_exactly_the_layers_they_replace() {
    let values = ["x", "y"];
    let all: Vec<_> = values
        .iter()
        .flat_map(|location| values.map(|cwd| (*location, cwd)))
        .collect();
    let opened = ("x", "x");
    let after = ("y", "x");
    let state_of = |layers_of: [(&str, &str); 3]| {
        let [first, second, saved] = layers_of.map(|(location, cwd)| alias(location, cwd));
        layers(first, second, saved)
    };
    let mut lists = 0;
    for (&second, &saved) in all.iter().flat_map(|a| all.iter().map(move |b| (a, b))) {
        let mut draft = open_draft(&state_of([opened, second, saved]), "plugins");
        let id = at(&draft, &[0]);
        draft
            .set_property(id, "location", Scalar::Text, after.0)
            .unwrap();
        for (&new_first, &new_second) in all.iter().flat_map(|a| all.iter().map(move |b| (a, b))) {
            for &new_saved in &all {
                let mut fresh = state_of([new_first, new_second, new_saved]);
                fresh.revision = "fresh".into();
                let rebased = draft.rebase(Rc::new(fresh)).unwrap();
                for destination in BOTH {
                    let permanent = destination == Destination::Permanent;
                    let commit = committed(&rebased, destination);
                    let written = !commit.clone().into_edit().patches.is_empty();
                    let case = (second, saved, new_first, new_second, new_saved, permanent);
                    if !written {
                        assert_eq!(new_first, after, "{case:?}");
                        assert_eq!(new_second, after, "{case:?}");
                        assert!(!permanent || new_saved == after, "{case:?}");
                    }
                    let layers = [
                        (Layer::Saved, saved, new_saved),
                        (Layer::Client("1".into()), opened, new_first),
                        (Layer::Client("2".into()), second, new_second),
                    ];
                    let expected: Vec<_> = layers
                        .into_iter()
                        .filter(|(layer, ..)| written && (permanent || *layer != Layer::Saved))
                        .filter(|(_, earlier, observed)| {
                            let edited_only = observed == earlier && observed.1 == after.1;
                            *observed != after && *observed != opened && !edited_only
                        })
                        .map(|(layer, ..)| layer)
                        .collect();
                    let replaces = commit.replaces().iter();
                    let found: Vec<_> = replaces.map(|value| value.layer.clone()).collect();
                    assert_eq!(found, expected, "{case:?}");
                    lists += usize::from(!found.is_empty());
                }
            }
        }
    }
    assert!(lists > 0);
}

/// Edit two entries, then try each combination of the opened, the drafted and a newer value for
/// both in every layer after a reload.
#[test]
fn reloaded_edits_reach_every_written_layer_that_lacks_them() {
    type Section = fn(&str, &str) -> Node;
    let sections: [Section; 3] = [
        |a, b| section("plugins", vec![location("a", a), location("b", b)]),
        |a, b| tabs(&[("a", a), ("b", b)]),
        |a, b| keymap(vec![binding(&["Ctrl a"], &[a]), binding(&["Ctrl b"], &[b])]),
    ];
    let values = ["Quit", "NoOp", "Detach"];
    let [old, mine, theirs] = values;
    let pairs: Vec<_> = values
        .iter()
        .flat_map(|a| values.map(|b| (*a, b)))
        .collect();
    for build in sections {
        let mut draft = {
            let node = build(old, old);
            open_draft(
                &layers(node.clone(), node.clone(), node),
                &build(old, old).name,
            )
        };
        for index in [0, 1] {
            if draft.name() == "keybinds" {
                rename(&mut draft, &[0, index, 0], mine);
            } else {
                let id = at(&draft, &[index]);
                draft
                    .set_property(id, "location", Scalar::Text, mine)
                    .unwrap();
            }
        }
        // In the second case, an earlier reload found both edits in every layer.
        let held = Rc::new(refreshed(build(mine, mine)));
        let reloaded = draft.rebase(held).unwrap();
        for destination in BOTH {
            let commit = committed(&reloaded, destination);
            assert!(commit.into_edit().patches.is_empty());
        }
        for draft in [draft, reloaded] {
            for (&first, &second) in pairs.iter().flat_map(|a| pairs.iter().map(move |b| (a, b))) {
                for &saved in &pairs {
                    let mut fresh = layers(
                        build(first.0, first.1),
                        build(second.0, second.1),
                        build(saved.0, saved.1),
                    );
                    fresh.revision = "fresh".into();
                    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
                    for destination in BOTH {
                        let permanent = destination == Destination::Permanent;
                        let case = (draft.name(), first, second, saved, permanent);
                        let commit = committed(&rebased, destination);
                        let after = written(&fresh, &commit.clone().into_edit());
                        let drafted = [build(mine, mine)];
                        assert_eq!(after.clients["1"], drafted, "{case:?}");
                        assert_eq!(after.clients["2"], drafted, "{case:?}");
                        let kept = [build(saved.0, saved.1)];
                        let expected = if permanent { &drafted } else { &kept };
                        assert_eq!(&after.saved, expected, "{case:?}");
                        // Only the newer value is new to the user.
                        let mut newer = vec![first.0, first.1, second.0, second.1];
                        if permanent {
                            newer.extend([saved.0, saved.1]);
                        }
                        newer.retain(|value| *value == theirs);
                        assert_eq!(commit.replaces().len(), newer.len(), "{case:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn reloaded_additions_and_removals_reach_the_layers_that_lack_them() {
    let plugins = |names: &[&str]| {
        let entries = names.iter().map(|name| location(name, "1"));
        section("plugins", entries.collect())
    };
    let opened = plugins(&["a", "b"]);
    let state = layers(opened.clone(), opened.clone(), opened.clone());
    let mut draft = open_draft(&state, "plugins");
    rename(&mut draft, &[0], "c");
    let reload = |draft: &Draft, first: Node| {
        let mut fresh = layers(first, opened.clone(), opened.clone());
        fresh.revision = "fresh".into();
        draft.rebase(Rc::new(fresh)).unwrap()
    };
    for destination in BOTH {
        let rebased = reload(&draft, plugins(&["c", "b"]));
        let commit = committed(&rebased, destination);
        assert_eq!(
            commit.clone().into_edit().patches,
            [
                Patch {
                    node: None,
                    ..patch(&["plugins", "a"], leaf("a"))
                },
                patch(&["plugins", "c"], location("c", "1")),
            ]
        );
    }

    // The client has no such section any more. The other entries stay.
    let mut draft = open_draft(&state, "plugins");
    draft.remove(at(&draft, &[0])).unwrap();
    let mut fresh = state.clone();
    fresh.clients.insert("1".into(), vec![]);
    let rebased = draft.rebase(Rc::new(fresh)).unwrap();
    for destination in BOTH {
        let edit = committed(&rebased, destination).into_edit();
        assert_eq!(edit.patches.len(), 1);
        assert_eq!(edit.patches[0].path, ["plugins", "a"]);
        assert_eq!(edit.patches[0].node, None);
    }

    // A nested value is removed where the entry around it is still there.
    let nested = |value: Option<&str>| {
        let mut entry = location("a", "1");
        entry
            .children
            .extend(value.map(|value| node("size", vec![json!(value)], vec![])));
        section("plugins", vec![entry, location("b", "1")])
    };
    let state = refreshed(nested(Some("big")));
    let mut draft = open_draft(&state, "plugins");
    draft.remove(at(&draft, &[0, 0])).unwrap();
    let mut fresh = state.clone();
    fresh.clients.insert("1".into(), vec![nested(None)]);
    let rebased = draft.rebase(Rc::new(fresh)).unwrap();
    let edit = committed(&rebased, Destination::Permanent).into_edit();
    assert_eq!(edit.patches[0].path, ["plugins", "a", "size"]);
}

/// The host creates missing parents without their values, so removing a nested value needs the
/// entry around it in every written layer.
#[test]
fn nested_removals_put_back_the_entry_that_another_client_removed() {
    let entry = |value: Option<&str>| {
        let mut entry = location("a", "1");
        entry
            .children
            .extend(value.map(|value| node("size", vec![json!(value)], vec![])));
        entry
    };
    let full = entry(Some("big"));
    let trimmed = entry(None);
    let with = |a: Option<&Node>, b: &str| {
        let entries = a.cloned().into_iter().chain([location("b", b)]);
        section("plugins", entries.collect())
    };
    // `None` stands for a layer without the entry. The expected layers have it put back.
    let (full, gone, trim) = (Some(&full), None, Some(&trimmed));
    for (first, second, saved, session, permanent) in [
        (gone, full, full, &["1"][..], &["1"][..]),
        (full, gone, full, &["2"], &["2"]),
        (trim, gone, full, &[], &["2"]),
        (gone, gone, full, &[], &["1", "2"]),
        (gone, full, gone, &["1"], &["saved", "1"]),
        (gone, trim, gone, &[], &[]),
        (gone, gone, gone, &[], &[]),
    ] {
        for unrelated in [false, true] {
            // A different saved value keeps the edit of `b` from being narrow.
            let opened = with(full, "1");
            let state = layers(opened.clone(), opened.clone(), with(full, "0"));
            let mut draft = open_draft(&state, "plugins");
            draft.remove(at(&draft, &[0, 0])).unwrap();
            let b = if unrelated { "mine" } else { "1" };
            if unrelated {
                let id = at(&draft, &[1]);
                draft.set_property(id, "location", Scalar::Text, b).unwrap();
            }
            let mut fresh = layers(with(first, "1"), with(second, "1"), with(saved, "0"));
            fresh.revision = "fresh".into();
            let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
            let again = rebased.rebase(Rc::new(fresh.clone())).unwrap();
            for (destination, restored) in BOTH.into_iter().zip([session, permanent]) {
                let is_permanent = destination == Destination::Permanent;
                let case = (first, second, saved, unrelated, is_permanent);
                let expected: Vec<_> = restored
                    .iter()
                    .map(|layer| format!("plugins/a @ {layer} = []"))
                    .collect();
                for draft in [&rebased, &again] {
                    let found = listed(draft, destination.clone());
                    assert_eq!(found, expected, "{case:?}");
                    let commit = committed(draft, destination.clone());
                    let after = written(&fresh, &commit.into_edit());
                    let check = |name: &str, nodes: &[Node], old: Option<&Node>, b: &str| {
                        let kept = old.is_some() || restored.contains(&name);
                        let mut want = with(kept.then_some(&trimmed), b);
                        let mut got = nodes[0].clone();
                        for root in [&mut want, &mut got] {
                            root.children.sort_by(|a, b| a.name.cmp(&b.name));
                        }
                        assert_eq!(got, want, "{name} {case:?}");
                    };
                    check("1", &after.clients["1"], first, b);
                    check("2", &after.clients["2"], second, b);
                    if is_permanent {
                        check(
                            "saved",
                            &after.saved,
                            saved,
                            if unrelated { b } else { "0" },
                        );
                    } else {
                        assert_eq!(after.saved, fresh.saved, "{case:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn entries_put_back_around_a_nested_removal_keep_their_place_and_newer_siblings() {
    let item = |name: &str, actions: &[&str]| {
        node(
            name,
            vec![],
            actions.iter().map(|name| leaf(name)).collect(),
        )
    };
    let menu = |entries: Vec<Node>| section("context_menu", entries);
    let opened = menu(vec![
        item("a", &["Copy"]),
        item("b", &["Copy", "Quit"]),
        item("c", &["Copy"]),
    ]);
    let state = refreshed(opened.clone());
    let mut draft = open_draft(&state, "context_menu");
    draft.remove(at(&draft, &[1, 1])).unwrap();
    let mut fresh = state;
    let shorter = menu(vec![
        item("a", &["Copy"]),
        item("c", &["Copy"]),
        item("d", &["Copy"]),
    ]);
    fresh.clients.insert("1".into(), vec![shorter]);
    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
    for destination in BOTH {
        let edit = committed(&rebased, destination).into_edit();
        let after = written(&fresh, &edit);
        let expected = menu(vec![
            item("a", &["Copy"]),
            item("b", &["Copy"]),
            item("c", &["Copy"]),
            item("d", &["Copy"]),
        ]);
        assert_eq!(after.clients["1"], [expected]);
    }

    // Only the missing level is put back, so the newer value next to it stays.
    let plugin = |location: &str, group: Option<Vec<Node>>| {
        let mut entry = self::location("a", location);
        entry
            .children
            .extend(group.map(|children| node("group", vec![], children)));
        section("plugins", vec![entry])
    };
    let opened = plugin("1", Some(vec![leaf("x"), leaf("y")]));
    let state = refreshed(opened);
    let mut draft = open_draft(&state, "plugins");
    draft.remove(at(&draft, &[0, 0, 0])).unwrap();
    let mut fresh = state;
    fresh
        .clients
        .insert("1".into(), vec![plugin("newer", None)]);
    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
    for destination in BOTH {
        let commit = committed(&rebased, destination);
        // The location that only client 1 has stays, so only the group is new there.
        let [value] = commit.replaces() else {
            panic!("{commit:?}");
        };
        assert_eq!(value.layer, Layer::Client("1".into()));
        assert_eq!(value.path, ["plugins", "a", "group"]);
        assert_eq!(value.current, []);
        let after = written(&fresh, &commit.into_edit());
        assert_eq!(after.clients["1"], [plugin("newer", Some(vec![leaf("y")]))]);
    }
}

#[test]
fn newer_fields_of_other_entries_do_not_count_as_edits() {
    let state = layers(
        tabs(&[("a", "1"), ("b", "1")]),
        tabs(&[("a", "1"), ("b", "5")]),
        tabs(&[("a", "1"), ("b", "1")]),
    );
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    let id = at(&draft, &[0]);
    draft
        .set_property(id, "location", Scalar::Text, "mine")
        .unwrap();
    // Client 1 changes `b`, and the draft writes the whole section.
    let mut fresh = state;
    fresh.revision = "fresh".into();
    fresh
        .clients
        .insert("1".into(), vec![tabs(&[("a", "1"), ("b", "2")])]);
    let rebased = draft.rebase(Rc::new(fresh)).unwrap();
    assert!(listed(&rebased, Destination::Permanent)
        .contains(&"overlay_tab_plugins/b @ 2 = [\"\\\"5\\\"\"]".to_owned()));
}

/// A session write that has to replace a whole section lists what a differing client loses, and
/// a narrower one leaves that client's other entries alone.
#[test]
fn session_commits_list_or_keep_the_unedited_entries_of_a_differing_client() {
    let opened = tabs(&[("a", "1"), ("b", "1"), ("c", "1")]);
    let state = refreshed(opened.clone());
    // Meanwhile client 1 loses `c`, and client 2 keeps it.
    let mut fresh = layers(tabs(&[("a", "1"), ("b", "1")]), opened.clone(), opened);
    fresh.revision = "newer".into();
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    let id = at(&draft, &[0]);
    draft
        .set_property(id, "location", Scalar::Text, "mine")
        .unwrap();
    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
    let commit = committed(&rebased, Destination::Session);
    assert_eq!(commit.replaces(), []);
    let after = written(&fresh, &commit.into_edit());
    let expected = tabs(&[("a", "mine"), ("b", "1"), ("c", "1")]);
    assert_eq!(after.clients["2"], [expected]);

    // A new order needs the whole section, which here comes from the draft.
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    let parent = at(&draft, &[]);
    draft.move_child(parent, at(&draft, &[1]), 0).unwrap();
    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
    assert_eq!(
        listed(&rebased, Destination::Session),
        ["overlay_tab_plugins/c @ 1 = []"]
    );
    // Without a reload, the order and the entry that only client 2 has are at stake.
    let second = tabs(&[("c", "1"), ("d", "1"), ("a", "1"), ("b", "1")]);
    let state = layers(
        tabs(&[("a", "1"), ("b", "1"), ("c", "1")]),
        second,
        tabs(&[("a", "1"), ("b", "1"), ("c", "1")]),
    );
    let mut draft = open_draft(&state, "overlay_tab_plugins");
    let parent = at(&draft, &[]);
    draft.move_child(parent, at(&draft, &[1]), 0).unwrap();
    assert_eq!(
        listed(&draft, Destination::Session),
        [
            "overlay_tab_plugins @ 2 = [\"c+d+a+b\"]",
            "overlay_tab_plugins/d @ 2 = [\"\\\"1\\\"\"]",
        ]
    );
}

/// Menu separators have no names, so they are compared as one value and by their positions.
#[test]
fn menus_with_repeated_separators_list_only_undrafted_changes() {
    let item = |name: &str, action: &str| section(name, vec![leaf(action)]);
    let menu = |last: Option<Node>, separators: usize| {
        let mut entries = vec![item("A", "Copy"), leaf("separator"), item("B", "Quit")];
        entries.extend((1..separators).map(|_| leaf("separator")));
        entries.extend(last);
        section("context_menu", entries)
    };
    let opened = menu(Some(item("C", "NoOp")), 2);
    let state = refreshed(opened.clone());
    let mut draft = open_draft(&state, "context_menu");
    rename(&mut draft, &[2, 0], "Detach");
    assert_eq!(listed(&draft, Destination::Permanent), [""; 0]);
    // Moving or removing a separator is the user's own change too.
    let mut moved = open_draft(&state, "context_menu");
    let parent = at(&moved, &[]);
    moved.move_child(parent, at(&moved, &[3]), 4).unwrap();
    assert_eq!(listed(&moved, Destination::Permanent), [""; 0]);
    let mut removed = open_draft(&state, "context_menu");
    removed.remove(at(&removed, &[1])).unwrap();
    assert_eq!(listed(&removed, Destination::Permanent), [""; 0]);

    // The session loses an item and gains a separator.
    let session = menu(None, 3);
    let mut fresh = layers(session.clone(), session, opened);
    fresh.revision = "newer".into();
    let rebased = draft.rebase(Rc::new(fresh)).unwrap();
    assert_eq!(
        listed(&rebased, Destination::Permanent),
        [
            "context_menu/separator @ saved = [\"\", \"\"]",
            "context_menu/C @ saved = [\"\"]",
        ]
    );
}

#[test]
fn unchanged_sections_save_what_the_editor_showed() {
    let plugins = |entries: &[(&str, &str)]| {
        let entries = entries.iter().map(|(name, value)| location(name, value));
        section("plugins", entries.collect())
    };
    let shown = plugins(&[("a", "tried"), ("b", "1"), ("c", "new")]);
    let mut state = layers(
        shown.clone(),
        shown.clone(),
        plugins(&[("a", "1"), ("b", "1"), ("d", "gone")]),
    );
    state
        .overrides
        .push(patch(&["plugins", "a"], location("a", "tried")));
    let draft = open_draft(&state, "plugins");
    assert_eq!(draft.edit(Destination::Permanent).unwrap(), None);
    let commit = committed(&draft, Destination::Session);
    assert!(commit.into_edit().patches.is_empty());
    let commit = committed(&draft, Destination::Permanent);
    let removed = Patch {
        node: None,
        ..patch(&["plugins", "d"], leaf("d"))
    };
    assert_eq!(
        commit.clone().into_edit().patches,
        [
            removed,
            patch(&["plugins", "a"], location("a", "tried")),
            patch(&["plugins", "c"], location("c", "new")),
        ]
    );
    assert_eq!(
        listed(&draft, Destination::Permanent),
        [
            "plugins/a @ saved = [\"\\\"1\\\"\"]",
            "plugins/d @ saved = [\"\\\"gone\\\"\"]",
            "plugins/c @ saved = []",
        ]
    );
    let after = written(&state, &commit.into_edit());
    assert_eq!(after.saved, [shown]);

    // A value that another client applied meanwhile is not saved unseen.
    let mut fresh = state.clone();
    fresh.revision = "fresh".into();
    for nodes in fresh.clients.values_mut() {
        nodes[0].children[1] = location("b", "theirs");
        nodes[0].children[0] = location("a", "theirs");
    }
    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
    let commit = committed(&rebased, Destination::Session);
    assert!(commit.into_edit().patches.is_empty());
    let edit = committed(&rebased, Destination::Permanent).into_edit();
    let after = written(&fresh, &edit);
    assert_eq!(
        after.saved[0].children[..2],
        state.clients["1"][0].children[..2]
    );
    let found = listed(&rebased, Destination::Permanent);
    for layer in ["1", "2"] {
        let line = format!("plugins/a @ {layer} = [\"\\\"theirs\\\"\"]");
        assert!(found.contains(&line), "{found:?}");
    }
}

#[test]
fn unchanged_sections_save_their_order_and_their_absence() {
    let shown = tabs(&[("b", "1"), ("a", "1")]);
    let mut state = layers(
        shown.clone(),
        shown.clone(),
        tabs(&[("a", "1"), ("b", "1")]),
    );
    let draft = open_draft(&state, "overlay_tab_plugins");
    let commit = committed(&draft, Destination::Permanent);
    assert_eq!(commit.replaces().len(), 1);
    assert!(commit.replaces()[0].section);
    assert_eq!(
        commit.into_edit().patches,
        [patch(&["overlay_tab_plugins"], shown)]
    );
    // The session removed the section.
    for nodes in state.clients.values_mut() {
        nodes.clear();
    }
    let draft = open_draft(&state, "overlay_tab_plugins");
    let commit = committed(&draft, Destination::Permanent);
    assert!(!commit.replaces().is_empty());
    let edit = commit.into_edit();
    assert_eq!(edit.patches.len(), 1);
    assert_eq!(edit.patches[0].node, None);
    // No layer has it.
    state.saved.clear();
    let draft = open_draft(&state, "overlay_tab_plugins");
    let commit = committed(&draft, Destination::Permanent);
    assert!(commit.into_edit().patches.is_empty());
}

#[test]
fn edits_of_entries_that_a_layer_repeats_write_the_entry_around_them() {
    let action = |text: &str| node("WriteChars", vec![json!(text)], vec![]);
    let menu = |actions: &[&str]| {
        let actions = actions.iter().map(|text| action(text)).collect();
        section("context_menu", vec![node("First", vec![], actions)])
    };
    let state = layers(menu(&["1"]), menu(&["1"]), menu(&["1", "2"]));
    let mut draft = open_draft(&state, "context_menu");
    let id = at(&draft, &[0, 0]);
    draft.set_argument(id, 0, Scalar::Text, "ls").unwrap();
    let commit = committed(&draft, Destination::Session);
    assert_eq!(commit.replaces(), []);
    let path = ["context_menu", "First", "WriteChars"];
    assert_eq!(commit.into_edit().patches, [patch(&path, action("ls"))]);
    assert_eq!(
        listed(&draft, Destination::Permanent),
        ["context_menu/First/WriteChars @ saved = [\"\\\"1\\\"\", \"\\\"2\\\"\"]"]
    );
    let commit = committed(&draft, Destination::Permanent);
    assert_eq!(
        commit.into_edit().patches,
        [patch(&path[..1], menu(&["ls"]))]
    );

    // After a reload nothing tells which of the two actions the user edited.
    let fresh = Rc::new(refreshed(menu(&["1", "2"])));
    let rebased = draft.rebase(fresh).unwrap();
    assert_eq!(rebased.root().unwrap().node(), menu(&["ls"]));
    for destination in BOTH {
        let found = listed(&rebased, destination);
        assert!(
            found[0].starts_with("context_menu/First/WriteChars @"),
            "{found:?}"
        );
    }

    // A reset cannot grow to the entry around it, so the error names that entry.
    let mut draft = open_draft(&state, "context_menu");
    draft.reset(at(&draft, &[0, 0]), true).unwrap();
    let error = draft
        .commit(Destination::Permanent)
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        "Reset First instead. WriteChars cannot be reset on its own."
    );
}

#[test]
fn values_inside_a_hook_that_a_layer_disables_write_the_whole_hook() {
    let hooks = |plugin: &str, cwd: &str| {
        let cwd = node("cwd", vec![json!(cwd)], vec![]);
        let hook = node("agent_exit", vec![json!(plugin)], vec![cwd]);
        section("hooks", vec![hook])
    };
    let disabled = section("hooks", vec![node("agent_exit", vec![json!("")], vec![])]);
    let state = layers(hooks("x", "1"), hooks("x", "1"), disabled);
    let mut draft = open_draft(&state, "hooks");
    let id = at(&draft, &[0, 0]);
    draft.set_argument(id, 0, Scalar::Text, "2").unwrap();
    let commit = committed(&draft, Destination::Permanent);
    assert_eq!(commit.replaces().len(), 1);
    assert_eq!(commit.replaces()[0].layer, Layer::Saved);
    let [patch] = &commit.into_edit().patches[..] else {
        panic!("one hook was edited");
    };
    assert_eq!(patch.path, ["hooks", "agent_exit"]);
}
