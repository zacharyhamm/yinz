use super::super::tests::{binding, keymap, layers, leaf as bare, node, section, snapshot};
use super::*;
use serde_json::json;

fn open(state: &ConfigurationSnapshot, name: &str) -> Draft {
    Draft::open(Rc::new(state.clone()), "1", name).unwrap()
}

fn at(draft: &Draft, position: &[usize]) -> NodeId {
    draft.root().unwrap().at(position).unwrap().id()
}

fn insert(draft: &mut Draft, parent: &[usize], index: usize, node: Node) {
    let change = draft.stage_insert(at(draft, parent), index, node).unwrap();
    draft.apply(change, true).unwrap();
}

fn replace(draft: &mut Draft, position: &[usize], node: Node) {
    let change = draft.stage_replace(at(draft, position), node).unwrap();
    draft.apply(change, true).unwrap();
}

fn variable(name: &str, value: &str) -> Node {
    node(name, vec![json!(value)], vec![])
}

/// Each change as `sign path: old > new`, with arguments or the names of nested entries.
fn lines(draft: &Draft) -> Vec<String> {
    let text = |node: Option<&Node>| {
        node.map_or_else(String::new, |node| {
            let nested = node.children.iter().map(|child| child.name.clone());
            let arguments = node.arguments.iter().map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            });
            let values: Vec<_> = arguments.chain(nested).collect();
            format!("{}={}", node.name, values.join("+"))
        })
    };
    let changes = draft.change_list().into_iter();
    changes
        .map(|change| {
            let sign = match change.kind {
                ChangeKind::Added => '+',
                ChangeKind::Removed => '-',
                ChangeKind::Changed => '~',
                ChangeKind::Reordered => '^',
                ChangeKind::Reset => '<',
            };
            let (old, new) = (text(change.old.as_ref()), text(change.new.as_ref()));
            format!("{sign} {}: {old} > {new}", change.path.join("/"))
        })
        .collect()
}

#[test]
fn entries_are_listed_as_added_removed_and_changed() {
    let env = section(
        "env",
        vec![variable("A", "1"), variable("B", "2"), variable("C", "3")],
    );
    let mut draft = open(&snapshot(env), "env");
    assert_eq!(lines(&draft), [""; 0]);
    draft
        .set_argument(at(&draft, &[0]), 0, Scalar::Text, "9")
        .unwrap();
    draft.remove(at(&draft, &[1])).unwrap();
    insert(&mut draft, &[], 2, variable("D", "4"));
    assert_eq!(
        lines(&draft),
        ["~ env/A: A=1 > A=9", "- env/B: B=2 > ", "+ env/D:  > D=4"]
    );
    // The old value again is no change.
    draft
        .set_argument(at(&draft, &[0]), 0, Scalar::Text, "1")
        .unwrap();
    insert(&mut draft, &[], 3, variable("B", "2"));
    assert_eq!(lines(&draft), ["+ env/D:  > D=4"]);
}

#[test]
fn a_renamed_entry_is_one_change() {
    let env = section("env", vec![variable("A", "1"), variable("B", "2")]);
    let state = snapshot(env);
    let mut draft = open(&state, "env");
    replace(&mut draft, &[0], variable("Z", "1"));
    assert_eq!(lines(&draft), ["~ env/Z: A=1 > Z=1"]);
    // The new name was taken.
    let mut draft = open(&state, "env");
    replace(&mut draft, &[0], variable("B", "1"));
    assert_eq!(lines(&draft), ["~ env/B: A=1 > B=1", "- env/B: B=2 > "]);
    // Both names come back with their old values.
    replace(&mut draft, &[0], variable("B", "2"));
    insert(&mut draft, &[], 1, variable("A", "1"));
    assert_eq!(lines(&draft), [""; 0]);
}

#[test]
fn nested_values_have_their_own_lines() {
    let alias = |cwd: &str| {
        let mut alias = section("a", vec![variable("cwd", cwd), variable("key", "k")]);
        alias.properties.insert("location".into(), json!("one"));
        alias
    };
    let state = snapshot(section("plugins", vec![alias("/old"), bare("b")]));
    let mut draft = open(&state, "plugins");
    draft
        .set_argument(at(&draft, &[0, 0]), 0, Scalar::Text, "/new")
        .unwrap();
    draft.remove(at(&draft, &[0, 1])).unwrap();
    assert_eq!(
        lines(&draft),
        [
            "~ plugins/a/cwd: cwd=/old > cwd=/new",
            "- plugins/a/key: key=k > "
        ]
    );
    // A change of the entry's own values covers what is inside it.
    draft
        .set_property(at(&draft, &[0]), "location", Scalar::Text, "two")
        .unwrap();
    let changes = draft.change_list();
    let [change] = &changes[..] else {
        panic!("{changes:?}");
    };
    assert_eq!(change.path, ["plugins", "a"]);
    assert_eq!(change.old, Some(alias("/old")));
    assert_eq!(
        change.new,
        draft.root().unwrap().children()[0].node().into()
    );
}

#[test]
fn moves_count_only_where_the_order_matters() {
    let entries = || vec![bare("A"), bare("B"), bare("C")];
    let state = snapshot(section("context_menu", entries()));
    let mut draft = open(&state, "context_menu");
    let (root, moved) = (at(&draft, &[]), at(&draft, &[2]));
    draft.move_child(root, moved, 0).unwrap();
    assert_eq!(
        lines(&draft),
        ["^ context_menu: context_menu=A+B+C > context_menu=C+A+B"]
    );
    draft.remove(at(&draft, &[1])).unwrap();
    assert_eq!(lines(&draft).len(), 2);
    // A new entry between the others does not move them.
    let mut draft = open(&state, "context_menu");
    insert(&mut draft, &[], 1, bare("separator"));
    insert(&mut draft, &[], 3, bare("separator"));
    let added = "+ context_menu/separator:  > separator=";
    assert_eq!(lines(&draft), [added, added]);
    let mut draft = open(&snapshot(section("env", entries())), "env");
    let (root, moved) = (at(&draft, &[]), at(&draft, &[2]));
    draft.move_child(root, moved, 0).unwrap();
    assert_eq!(lines(&draft), [""; 0]);
}

#[test]
fn bindings_are_listed_by_chord() {
    let state = snapshot(keymap(vec![
        binding(&["Ctrl Shift a", "Ctrl b"], &["Quit"]),
        binding(&["Ctrl c"], &["Copy"]),
    ]));
    let mut draft = open(&state, "keybinds");
    // This takes one chord from the group, in another spelling.
    insert(&mut draft, &[0], 2, binding(&["ctrl A"], &["NoOp"]));
    assert_eq!(
        lines(&draft),
        ["~ keybinds/normal/bind:[\"Ctrl A\"]: bind=Ctrl Shift a+Quit > bind=Ctrl A+NoOp"]
    );
    // Another key for the same binding.
    let mut draft = open(&state, "keybinds");
    replace(&mut draft, &[0, 1], binding(&["Ctrl d"], &["Copy"]));
    assert_eq!(
        lines(&draft),
        ["~ keybinds/normal/bind:[\"Ctrl d\"]: bind=Ctrl c+Copy > bind=Ctrl d+Copy"]
    );
    // A changed action is a change of its binding.
    let mut draft = open(&state, "keybinds");
    insert(&mut draft, &[0, 1], 1, bare("NoOp"));
    assert_eq!(
        lines(&draft),
        ["~ keybinds/normal/bind:[\"Ctrl c\"]: bind=Ctrl c+Copy > bind=Ctrl c+Copy+NoOp"]
    );
}

#[test]
fn whole_sections_and_resets_are_listed() {
    let env = || section("env", vec![variable("A", "1")]);
    let state = snapshot(env());
    let mut draft = open(&state, "env");
    draft.remove(at(&draft, &[])).unwrap();
    assert_eq!(lines(&draft), ["- env: env=A > "]);
    let draft = open(&state, "env");
    let reset = draft.reset_only(at(&draft, &[0])).unwrap();
    assert_eq!(lines(&reset), ["< env/A: A=1 > "]);
    // A section that no layer has yet.
    let mut state = snapshot(bare("other"));
    state.sections = vec!["env".into()];
    let mut draft = open(&state, "env");
    assert_eq!(lines(&draft), [""; 0]);
    insert(&mut draft, &[], 0, variable("A", "1"));
    assert_eq!(lines(&draft), ["+ env/A:  > A=1"]);
}

#[test]
fn settings_are_one_change_at_their_full_path() {
    let state = || {
        let mut state = snapshot(section("terminal", vec![variable("font", "Mono")]));
        state.catalog = vec![super::super::settings::tests::setting(
            "terminal.font",
            "text",
            timing::OPEN_WINDOWS,
        )];
        state
    };
    let mut draft = open(&state(), "terminal.font");
    draft.set_scalar("Mono").unwrap();
    assert_eq!(lines(&draft), [""; 0]);
    draft.set_scalar("Sans").unwrap();
    assert_eq!(lines(&draft), ["~ terminal/font: font=Mono > font=Sans"]);
    draft.unset().unwrap();
    assert_eq!(lines(&draft), ["- terminal/font: font=Mono > "]);
    let mut empty = state();
    empty.clients.insert("1".into(), vec![]);
    let mut draft = open(&empty, "terminal.font");
    draft.set_scalar("Sans").unwrap();
    assert_eq!(lines(&draft), ["+ terminal/font:  > font=Sans"]);
}

/// Another client's changes are not the user's own.
#[test]
fn a_rebased_draft_lists_only_its_own_changes() {
    let env = |a: &str, names: &[&str]| {
        let mut entries = vec![variable("A", a)];
        entries.extend(names.iter().map(|name| variable(name, "x")));
        section("env", entries)
    };
    let same = |node: Node| layers(node.clone(), node.clone(), node);
    let mut draft = open(&same(env("1", &["B"])), "env");
    draft
        .set_argument(at(&draft, &[0]), 0, Scalar::Text, "mine")
        .unwrap();
    let mut fresh = same(env("theirs", &["C"]));
    fresh.revision = "fresh".into();
    let rebased = draft.rebase(Rc::new(fresh.clone())).unwrap();
    assert_eq!(lines(&rebased), ["~ env/A: A=1 > A=mine"]);
    let permanent = Destination::Permanent;
    let newer = rebased.newer(&permanent).unwrap();
    assert_eq!(newer[0].layer, Layer::Client("1".into()));
    assert_eq!(newer[1].layer, Layer::Saved);
    for newer in &newer {
        assert_eq!(newer.path, ["env", "A"]);
        assert_eq!(newer.opened, [variable("A", "1")]);
        assert_eq!(newer.now, [variable("A", "theirs")]);
    }

    // After the user accepts the current values, further edits survive another reload.
    let mut accepted = rebased.accept();
    assert_eq!(lines(&accepted), ["~ env/A: A=theirs > A=mine"]);
    insert(&mut accepted, &[], 2, variable("D", "4"));
    fresh.revision = "fresher".into();
    let rebased = accepted.rebase(Rc::new(fresh)).unwrap();
    assert_eq!(rebased.newer(&permanent).unwrap(), []);
    assert_eq!(
        lines(&rebased),
        ["~ env/A: A=theirs > A=mine", "+ env/D:  > D=4"]
    );
}

#[test]
fn a_rebase_reports_newer_entries_by_what_the_draft_does_to_them() {
    let menu = |names: &[&str]| {
        section(
            "context_menu",
            names.iter().map(|name| bare(name)).collect(),
        )
    };
    let same = |node: Node| {
        let mut state = layers(node.clone(), node.clone(), node);
        state.revision = "fresh".into();
        Rc::new(state)
    };
    let session = Destination::Session;
    let mut added = open(&same(menu(&["A", "B"])), "context_menu");
    insert(&mut added, &[], 2, variable("C", "mine"));
    let mut moved = open(&same(menu(&["A", "B"])), "context_menu");
    let (root, first) = (at(&moved, &[]), at(&moved, &[0]));
    moved.move_child(root, first, 1).unwrap();

    // An unrelated new entry does not concern an added one, but a new order would drop it.
    let fresh = same(menu(&["A", "B", "D"]));
    let rebased = added.rebase(fresh.clone()).unwrap();
    assert_eq!(rebased.newer(&session).unwrap(), []);
    let rebased = moved.rebase(fresh).unwrap();
    let newer = rebased.newer(&session).unwrap();
    assert_eq!(newer.len(), 1);
    assert_eq!(newer[0].path, ["context_menu"]);
    assert_eq!(newer[0].now, [menu(&["A", "B", "D"])]);

    // Someone added an entry with the same name.
    let rebased = added.rebase(same(menu(&["A", "B", "C"]))).unwrap();
    let newer = rebased.newer(&session).unwrap();
    assert_eq!(newer.len(), 1);
    assert_eq!(newer[0].path, ["context_menu", "C"]);
    assert_eq!(
        (&newer[0].opened, &newer[0].now),
        (&vec![], &vec![bare("C")])
    );

    let mut taken = open(&same(menu(&["A", "B"])), "context_menu");
    let reset = taken.reset_only(at(&taken, &[0])).unwrap();
    let mut fresh = menu(&["A", "B"]);
    fresh.children[0].arguments = vec![json!("newer")];
    let rebased = reset.rebase(same(fresh)).unwrap();
    assert_eq!(
        rebased.newer(&session).unwrap()[0].path,
        ["context_menu", "A"]
    );
    // Someone else already removed the entry that the draft removes.
    taken.remove(at(&taken, &[0])).unwrap();
    let rebased = taken.rebase(same(menu(&["B"]))).unwrap();
    assert_eq!(rebased.newer(&session).unwrap(), []);
}

#[test]
fn plugin_runners_have_no_order_and_are_only_saved() {
    let runner = |name: &str, tokens: &[&str], env: &[(&str, &str)]| {
        let env: Vec<_> = env
            .iter()
            .map(|(name, value)| variable(name, value))
            .collect();
        let tokens = tokens.iter().map(|token| json!(token)).collect();
        node(name, tokens, vec![section("env", env)])
    };
    let table = section(
        "plugin_runners",
        vec![
            runner("deno", &["deno", "run"], &[("A", "1"), ("B", "2")]),
            runner("node", &["node"], &[]),
        ],
    );
    let mut state = layers(table.clone(), table.clone(), table);
    let timing = timing::RUNNERS.to_owned();
    state.section_timing.insert("plugin_runners".into(), timing);
    let mut draft = open(&state, "plugin_runners");
    // Neither a new order of the runners nor one of their variables is a change.
    let (root, last) = (at(&draft, &[]), at(&draft, &[1]));
    draft.move_child(root, last, 0).unwrap();
    let (env, last) = (at(&draft, &[1, 0]), at(&draft, &[1, 0, 1]));
    draft.move_child(env, last, 0).unwrap();
    assert_eq!(lines(&draft), [""; 0]);
    assert!(draft.edit(Destination::Permanent).unwrap().is_none());

    draft.set_argument(last, 0, Scalar::Text, "3").unwrap();
    insert(&mut draft, &[], 2, runner("bun", &["bun"], &[]));
    assert!(draft.permanent_only());
    let error = draft.edit(Destination::Session).unwrap_err().to_string();
    assert!(error.contains("permanently"), "{error}");
    let edit = draft.edit(Destination::Permanent).unwrap().unwrap();
    let paths: Vec<_> = edit
        .patches
        .iter()
        .map(|patch| patch.path.join("/"))
        .collect();
    assert_eq!(paths, ["plugin_runners/deno/env/B", "plugin_runners/bun"]);
    assert_eq!(
        lines(&draft),
        [
            "~ plugin_runners/deno/env/B: B=2 > B=3",
            "+ plugin_runners/bun:  > bun=bun+env"
        ]
    );
}
