use super::*;
use serde_json::json;

fn node(name: &str, arguments: Vec<Value>, children: Vec<Node>) -> Node {
    Node {
        name: name.into(),
        arguments,
        properties: BTreeMap::new(),
        children,
    }
}

fn leaf(name: &str) -> Node {
    node(name, vec![], vec![])
}

fn section(name: &str, children: Vec<Node>) -> Node {
    node(name, vec![], children)
}

fn snapshot(saved: Node) -> ConfigurationSnapshot {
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
    }
}

fn patch(path: &[&str], node: Node) -> Patch {
    Patch {
        path: path.iter().map(|part| (*part).into()).collect(),
        node: Some(node),
        reset: false,
    }
}

fn open_draft<'a>(state: &'a ConfigurationSnapshot, name: &'a str) -> Draft<'a> {
    Draft::open(state, "1", name).unwrap()
}

fn at(draft: &Draft<'_>, position: &[usize]) -> NodeId {
    draft.root().unwrap().at(position).unwrap().id()
}

fn wire(edit: &Draft<'_>, destination: Destination) -> Edit {
    edit.edit(destination).unwrap().unwrap()
}

fn conflict(draft: &Draft<'_>, destination: Destination, message: &str) {
    let error = draft.edit(destination).unwrap_err().to_string();
    assert!(
        error.contains(message),
        "{error:?} should contain {message:?}"
    );
}

#[test]
fn opening_positions_follow_identity_through_moves_and_reject_other_projections() {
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
        assert_eq!(
            draft
                .resolve_opening_position(&state, "1", root, &[1])
                .unwrap(),
            second
        );
        draft.move_child(parent, first, 2).unwrap();
        assert_eq!(at(&draft, &[0]), second);
        assert_eq!(
            draft
                .resolve_opening_position(&state, "1", root, &[1])
                .unwrap(),
            second
        );
        assert!(draft
            .resolve_opening_position(&state, "2", root, &[1])
            .is_err());
        assert!(draft
            .resolve_opening_position(&state, "1", "env", &[1])
            .is_err());
        let mut changed = state.clone();
        changed.clients.get_mut("1").unwrap()[0].children[1]
            .arguments
            .push(json!("other projection"));
        assert!(draft
            .resolve_opening_position(&changed, "1", root, &[1])
            .is_err());
        changed.revision.push('2');
        assert!(draft
            .resolve_opening_position(&changed, "1", root, &[1])
            .is_err());
        let foreign = at(&open_draft(&state, root), &[1]);
        assert!(draft.remove(foreign).is_err());
        draft.remove(second).unwrap();
        assert!(draft
            .resolve_opening_position(&state, "1", root, &[1])
            .is_err());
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
    state.saved[0].children.clear();
    let mut draft = open_draft(&state, "keybinds");
    draft.remove(at(&draft, &[0, 1])).unwrap();
    conflict(
        &draft,
        Destination::Permanent,
        "Missing configuration ancestor",
    );
}

fn keymap(bindings: Vec<Node>) -> Node {
    section("keybinds", vec![section("normal", bindings)])
}

fn binding(chords: &[&str], actions: &[&str]) -> Node {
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
    let mut draft = Draft::open(&state, "absent", "env").unwrap();
    assert_eq!(draft.original(), draft.saved().unwrap());
    let id = at(&draft, &[0]);
    draft.set_argument(id, 0, Scalar::Text, "").unwrap();
    assert_eq!(
        draft.root().unwrap().children()[0].node().arguments,
        [json!("")]
    );
    conflict(&draft, Destination::Permanent, "whole number");
    draft
        .set_argument(id, 0, Scalar::Text, "  original\n")
        .unwrap();
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());
    let root = at(&draft, &[]);
    assert!(draft.stage_insert(root, 99, leaf("bad")).is_err());
    assert!(draft.stage_insert(root, 1, leaf("")).is_err());

    let mut empty = state.clone();
    empty.saved.clear();
    let draft = Draft::open(&empty, "absent", "env").unwrap();
    assert!(draft.original().is_none());
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());

    let mut state = snapshot(section(
        "ui",
        vec![node("text", vec![json!("old")], vec![])],
    ));
    state.saved.push(leaf("terminal"));
    assert!(Draft::open(&state, "absent", "terminal").is_err());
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
