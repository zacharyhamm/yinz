//! A seeded check of every commit against the real configuration editor: what the user did not
//! draft is left alone or listed, what they did draft arrives, and nothing else is listed.
//!
//! It compares the layers value by value and shares no code with the comparison that it checks.
//! The drafts repeat names and actions, and hold values that the host respells or leaves out.

use super::*;
use std::collections::BTreeSet;
use yinz_builtins::configuration_drafts::DraftNode;

/// SplitMix64. The fixed seeds make every run check the same drafts.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((value ^ (value >> 31)) % limit as u64).unwrap()
    }

    fn one_in(&mut self, chance: usize) -> bool {
        self.below(chance) == 0
    }

    fn pick<T: Clone>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())].clone()
    }
}

/// Values by the path of their entry and their own name. Repeated entries share a path.
type Facts = BTreeMap<(Vec<String>, String), Vec<Value>>;

/// One kind of section, with the parts that its entries are made of.
#[derive(Clone, Copy)]
struct Kind {
    root: &'static str,
    names: &'static [&'static str],
    /// KDL for the values of an entry itself, and for the nodes inside it.
    fields: &'static [&'static str],
    nested: &'static [&'static str],
    ordered: bool,
    nested_ordered: bool,
}

/// `Locked`, `increase left` and the false flag are not what the host writes.
const ACTIONS: &[&str] = &[
    "Copy",
    "WriteChars \"1\"",
    "WriteChars \"2\"",
    "SwitchToMode \"Locked\"",
    "Resize \"increase left\"",
    "LaunchOrFocusPlugin \"yinz:strider\" { floating false; }",
];

/// The host stores `true` as a boolean.
const SETTINGS: &[&str] = &[
    "cwd \"/one\"",
    "cwd \"/two\"",
    "flag \"true\"",
    "flag \"x\"",
];

const OVERLAY_TABS: Kind = Kind {
    root: "overlay_tab_plugins",
    names: &[
        "yinz:strider",
        "yinz:tab-bar",
        "yinz:configuration",
        "file:/a/plugin.kdl",
    ],
    fields: &["", "label=\"1\"", "label=\"2\""],
    nested: &[],
    ordered: true,
    nested_ordered: false,
};

const CONTEXT_MENU: Kind = Kind {
    root: "context_menu",
    names: &["First", "Second", "Third", "separator"],
    fields: &["", "shortcut=\"1\""],
    nested: ACTIONS,
    ordered: true,
    nested_ordered: true,
};

const PLUGINS: Kind = Kind {
    root: "plugins",
    names: &["a", "b", "c"],
    fields: &[
        "location=\"yinz:strider\"",
        "location=\"file:/a/plugin.kdl\"",
    ],
    nested: SETTINGS,
    ordered: false,
    nested_ordered: false,
};

const PLUGIN_TEXT_SIZES: Kind = Kind {
    root: "plugin_text_sizes",
    names: &["a", "yinz:strider", "yinz:tab-bar", "file:/a/plugin.kdl"],
    fields: &["\"compact\"", "\"normal\""],
    nested: &[],
    ordered: false,
    nested_ordered: false,
};

const LOAD_PLUGINS: Kind = Kind {
    root: "load_plugins",
    names: &["yinz:strider", "yinz:tab-bar", "file:/a/plugin.kdl"],
    fields: &[""],
    nested: SETTINGS,
    ordered: false,
    nested_ordered: false,
};

const HOOKS: Kind = Kind {
    root: "hooks",
    names: &["agent_exit", "pane_exit", "session_start"],
    fields: &["\"\"", "\"yinz:strider\"", "\"file:/a/plugin.kdl\""],
    nested: SETTINGS,
    ordered: false,
    nested_ordered: false,
};

const KEYBINDS: Kind = Kind {
    root: "keybinds",
    names: &["Ctrl a", "ctrl b", "Alt c"],
    fields: &[""],
    nested: ACTIONS,
    ordered: false,
    nested_ordered: true,
};

const ENV: Kind = Kind {
    root: "env",
    names: &["A", "B", "C"],
    fields: &["\"1\"", "\"2\"", "3", "\"1\" \"2\""],
    nested: &[],
    ordered: false,
    nested_ordered: false,
};

const PLUGIN_RUNNERS: Kind = Kind {
    root: "plugin_runners",
    names: &["a", "b", "c"],
    fields: &["\"one\"", "\"two\"", "\"one\" \"run\""],
    nested: &[
        "env { A \"1\"; }",
        "env { A \"2\"; B \"1\"; }",
        "env { A \"3\"; }",
        "env { }",
    ],
    ordered: false,
    nested_ordered: false,
};

impl Kind {
    fn binds(&self) -> bool {
        self.root == "keybinds"
    }

    /// Whether a session refuses these edits.
    fn permanent_only(&self) -> bool {
        ["env", "plugin_runners"].contains(&self.root)
    }

    fn name(&self, random: &mut Random) -> String {
        random.pick(self.names).to_owned()
    }

    fn nested(&self, random: &mut Random) -> Node {
        parsed(random.pick(self.nested))
    }

    fn entry(&self, name: &str, random: &mut Random) -> Node {
        let mut entry = if self.binds() {
            parsed(&format!("bind {name:?}"))
        } else {
            parsed(&format!("{name:?} {}", random.pick(self.fields)))
        };
        if name == "separator" {
            return parsed(name);
        }
        for _ in 0..random.below(4) {
            if !self.nested.is_empty() {
                let nested = self.nested(random);
                // Only lists of actions can repeat a name.
                let mut children = entry.children.iter();
                if self.nested_ordered || children.all(|child| child.name != nested.name) {
                    entry.children.push(nested);
                }
            }
        }
        if self.nested_ordered && entry.children.is_empty() {
            entry.children.push(self.nested(random));
        }
        entry
    }

    /// The node around the entries.
    fn section(&self, entries: Vec<Node>) -> Node {
        let mut section = parsed(self.root);
        section.children = entries;
        if self.binds() {
            let mut mode = parsed("normal");
            mode.children = std::mem::take(&mut section.children);
            let cleared = json!({"clear-defaults": true});
            section.properties = serde_json::from_value(cleared).unwrap();
            section.children = vec![mode];
        }
        section
    }

    fn generate(&self, random: &mut Random) -> Node {
        let mut entries = vec![];
        for name in self.names {
            if !random.one_in(4) {
                let index = random.below(entries.len() + 1);
                entries.insert(index, self.entry(name, random));
            }
        }
        if self.root == "context_menu" && random.one_in(3) {
            let name = self.name(random);
            entries.push(self.entry(&name, random));
        }
        self.section(entries)
    }

    /// One edit that the palette offers. `false` if the draft does not allow it.
    fn edit(&self, draft: &mut Draft, random: &mut Random) -> bool {
        let Some(section) = draft.root() else {
            return false;
        };
        let parent = if self.binds() {
            let mut modes = section.children().iter();
            modes.find(|mode| mode.node().name == "normal").unwrap()
        } else {
            section
        };
        let entries = parent.children().iter();
        let ids: Vec<_> = entries
            .filter(|entry| !self.binds() || entry.node().name == "bind")
            .map(DraftNode::id)
            .collect();
        let (parent, end) = (parent.id(), parent.children().len());
        let name = self.name(random);
        if ids.is_empty() || random.one_in(5) {
            let staged = draft.stage_insert(parent, end, self.entry(&name, random));
            return staged.is_ok_and(|change| draft.apply(change, true).is_ok());
        }
        let id = random.pick(&ids);
        let node = draft.entry(id).unwrap().node();
        let nested: Vec<_> = draft.entry(id).unwrap().children().to_vec();
        match random.below(8) {
            0 => draft.remove(id).is_ok(),
            1 => draft.move_child(parent, id, random.below(end)).is_ok(),
            2 => {
                let mut renamed = self.entry(&name, random);
                renamed.children = node.children;
                let staged = draft.stage_replace(id, renamed);
                staged.is_ok_and(|change| draft.apply(change, true).is_ok())
            },
            3 if nested.len() > usize::from(self.nested_ordered) => {
                draft.remove(random.pick(&nested).id()).is_ok()
            },
            4 if nested.len() > 1 => {
                let moved = random.pick(&nested).id();
                draft
                    .move_child(id, moved, random.below(nested.len()))
                    .is_ok()
            },
            5 | 6 if !self.nested.is_empty() => {
                let child = self.nested(random);
                // A runner has one block of variables, so another one takes its place.
                let single = self.root == "plugin_runners" && !nested.is_empty();
                let target = random.below(nested.len() + usize::from(!single));
                let staged = match nested.get(target) {
                    Some(old) => draft.stage_replace(old.id(), child),
                    None => draft.stage_insert(id, nested.len(), child),
                };
                staged.is_ok_and(|change| draft.apply(change, true).is_ok())
            },
            _ if !self.binds() => {
                let newer = self.entry(&node.name, random);
                let edited = draft.replace_fields(id, newer.arguments, newer.properties);
                edited.is_ok()
            },
            _ => false,
        }
    }

    /// Every value in the section. A binding is one value.
    fn facts(&self, section: Option<&Node>) -> Facts {
        let mut facts = Facts::new();
        let mut pending: Vec<_> = section
            .map(|node| (vec![node.name.clone()], node))
            .into_iter()
            .collect();
        while let Some((path, node)) = pending.pop() {
            let mut add = |name: &str, value| {
                let fact = facts.entry((path.clone(), name.to_owned()));
                fact.or_default().push(value);
            };
            if self.binds() && path.len() == 3 {
                add("actions", json!(node.children));
                continue;
            }
            if path.len() > 1 {
                add("arguments", json!(node.arguments));
                for (name, value) in &node.properties {
                    add(&format!("property {name}"), value.clone());
                }
            }
            for child in node.children.iter().rev() {
                pending.push(([&path[..], &[editor::node_key(child)]].concat(), child));
            }
        }
        facts
    }

    /// The pairs of entries that keep an order, by the path around them. A number tells
    /// repeated entries apart.
    fn orders(&self, section: Option<&Node>) -> BTreeSet<(Vec<String>, String, String)> {
        let mut pairs = BTreeSet::new();
        let Some(section) = section.filter(|_| !self.binds()) else {
            return pairs;
        };
        let root = vec![section.name.clone()];
        let nested = section.children.iter().map(|entry| {
            let path = [&root[..], &[editor::node_key(entry)]].concat();
            (path, entry, self.nested_ordered)
        });
        let lists = nested.chain([(root.clone(), section, self.ordered)]);
        for (path, node, _) in lists.filter(|(.., ordered)| *ordered) {
            let mut seen = BTreeMap::<_, usize>::new();
            let names: Vec<_> = node
                .children
                .iter()
                .map(|child| {
                    let count = seen.entry(child.name.clone()).or_default();
                    *count += 1;
                    format!("{} {count}", child.name)
                })
                .collect();
            for (index, first) in names.iter().enumerate() {
                for second in &names[index + 1..] {
                    pairs.insert((path.clone(), first.clone(), second.clone()));
                }
            }
        }
        pairs
    }
}

/// One KDL node as the editor reads it.
fn parsed(text: &str) -> Node {
    let edit = format!("{} {{ set \"x\" {{ {text}; }}; }}", editor::EDITS_BLOCK);
    let document: kdl::KdlDocument = edit.parse().unwrap();
    let mut patches = editor::patches_from_kdl(&document.nodes()[0]).unwrap();
    patches.remove(0).node.unwrap()
}

fn whole(section: &Node) -> Patch {
    Patch {
        path: vec![section.name.clone()],
        node: Some(section.clone()),
        reset: false,
    }
}

/// The section as the host stores it, or `None` if the host refuses it.
fn stored(config: &Config, section: &Node) -> Option<Option<Node>> {
    let config = editor::apply(config, &[whole(section)]).ok()?;
    let nodes = editor::inspection_document(&config, None, true).ok()?;
    Some(nodes.into_iter().find(|node| node.name == section.name))
}

#[derive(Debug, Default)]
struct Counts {
    commits: usize,
    refused: usize,
    listed: usize,
    silent: usize,
}

/// Check one commit against the values before and after it. Return whether it listed nothing.
fn check(
    kind: Kind,
    host: &Host,
    draft: &Draft,
    opened: &ConfigurationSnapshot,
    typed: &Node,
    destination: Destination,
    counts: &mut Counts,
    case: &str,
) -> Option<bool> {
    let state = draft.snapshot();
    let commit = match host.try_commit(draft, destination.clone()) {
        Ok(commit) => commit,
        Err(error) => {
            // The widest edit is the whole section, so the host must refuse that as well.
            let section = draft.root().unwrap().node();
            let edit = Edit {
                revision: state.revision.clone(),
                destination,
                patches: vec![whole(&section)],
                reset: vec![],
                preview: true,
            };
            assert!(host.try_stage(&edit).is_err(), "{case}: {error}");
            counts.refused += 1;
            return None;
        },
    };
    counts.commits += 1;
    let (_, after, _) = host.stage(&commit.clone().into_edit());
    let permanent = destination == Destination::Permanent;
    if !permanent {
        assert_eq!(after.saved, state.saved, "{case}");
    }
    let root = |nodes: &[Node]| nodes.iter().find(|node| node.name == kind.root).cloned();
    let shown = root(&opened.clients["1"]);
    let edited = stored(&host.client("1"), typed).unwrap_or_else(|| Some(typed.clone()));
    let (shown_facts, edited_facts) = (kind.facts(shown.as_ref()), kind.facts(edited.as_ref()));
    let typed_facts = kind.facts(Some(typed));
    let (shown_order, edited_order) = (kind.orders(shown.as_ref()), kind.orders(edited.as_ref()));
    let mut written_layers: Vec<_> = state.clients.keys().cloned().map(Layer::Client).collect();
    if permanent {
        written_layers.push(Layer::Saved);
    }
    for value in commit.replaces() {
        assert!(written_layers.contains(&value.layer), "{case}: {value:?}");
    }
    for layer in written_layers {
        let root = |snapshot: &ConfigurationSnapshot| match &layer {
            Layer::Saved => root(&snapshot.saved),
            Layer::Client(id) => root(&snapshot.clients[id]),
        };
        let (earlier, old, new) = (root(opened), root(state), root(&after));
        let case = || {
            format!("{case} {layer:?}\nshown {shown:#?}\nedited {edited:#?}\nold {old:#?}\nnew {new:#?}\n{commit:#?}")
        };
        let listed: Vec<_> = commit
            .replaces()
            .iter()
            .filter(|value| value.layer == layer)
            .collect();
        let names = |path: &[String]| {
            let mut entries = listed.iter().filter(|value| !value.section);
            entries.any(|value| path.starts_with(&value.path))
        };
        let earlier = kind.facts(earlier.as_ref());
        let (old_facts, new_facts) = (kind.facts(old.as_ref()), kind.facts(new.as_ref()));
        // Paths with a change that the user has to approve, and those with any change.
        let mut unapproved = vec![];
        let facts: BTreeSet<_> = old_facts.keys().chain(new_facts.keys()).collect();
        for fact in facts {
            let [old, new, shown, edited, earlier] = [
                &old_facts,
                &new_facts,
                &shown_facts,
                &edited_facts,
                &earlier,
            ]
            .map(|facts| facts.get(fact));
            if old == new {
                continue;
            }
            let drafted = shown != edited && new == edited;
            if !drafted || old != shown {
                unapproved.push(fact.0.clone());
            }
            // A layer can take a typed value that means nothing in the section on screen.
            let typed = typed_facts.get(fact);
            let drafted = drafted || shown != typed && new == typed;
            if !drafted || old != shown && old != earlier {
                assert!(names(&fact.0), "{fact:?} is not listed: {}", case());
            }
        }
        for fact in shown_facts.keys().chain(edited_facts.keys()) {
            let edited = edited_facts.get(fact);
            if shown_facts.get(fact) != edited {
                // The host gives this plugin another name. It can be there already.
                let respelled = kind.root == "load_plugins"
                    && fact.0[1] == "file:///a/plugin.kdl"
                    && old_facts.keys().any(|(path, _)| fact.0.starts_with(path));
                // The host keeps this node only around a variable.
                let empty = kind.root == "plugin_runners" && fact.0.len() == 3;
                let new = new_facts.get(fact);
                assert!(
                    respelled || empty || new == edited,
                    "{fact:?} is lost: {}",
                    case()
                );
            }
        }
        let (old_order, new_order) = (kind.orders(old.as_ref()), kind.orders(new.as_ref()));
        let mut moved = BTreeSet::new();
        for pair @ (path, first, second) in &old_order {
            let flipped = (path.clone(), second.clone(), first.clone());
            if new_order.contains(&flipped)
                && !(shown_order.contains(pair) && edited_order.contains(&flipped))
            {
                moved.insert(path.clone());
                let mut listed = listed.iter();
                assert!(
                    names(path) || listed.any(|value| value.section && value.path == *path),
                    "{pair:?} moves unlisted: {}",
                    case()
                );
            }
        }
        for value in &listed {
            let reason = if value.section {
                moved.contains(&value.path)
            } else {
                let mut paths = unapproved.iter().chain(&moved);
                let below = |facts: &Facts| -> Facts {
                    let facts = facts.iter();
                    facts
                        .filter(|((path, _), _)| path.starts_with(&value.path))
                        .map(|(fact, value)| (fact.clone(), value.clone()))
                        .collect()
                };
                // An entry that goes away as a whole is drafted only if the user saw all of it.
                let unseen =
                    || below(&new_facts).is_empty() && below(&old_facts) != below(&shown_facts);
                // Repeated entries have one path, so they count as one value.
                let group = |section: &Option<Node>| -> Vec<Node> {
                    let entries = section.iter().flat_map(|section| section.children.clone());
                    let named = |entry: &Node| value.path[1..] == [editor::node_key(entry)];
                    entries.filter(named).collect()
                };
                let repeated = || {
                    let groups = [&shown, &edited, &old, &new].map(group);
                    groups.iter().any(|group| group.len() > 1) && groups[0] != groups[2]
                };
                paths.any(|path| path.starts_with(&value.path)) || unseen() || repeated()
            };
            assert!(reason, "{value:?} was drafted: {}", case());
        }
        if listed.is_empty() {
            counts.silent += 1;
        } else {
            counts.listed += 1;
        }
    }
    Some(commit.replaces().is_empty())
}

/// A host whose files hold a generated section.
fn generated(kind: Kind, random: &mut Random) -> Option<Host> {
    let base = kind.generate(random);
    stored(&Config::default(), &base)?;
    let edits = editor::patches_to_kdl(&[whole(&base)]).unwrap();
    // The default key bindings would take most of the time.
    let bindings = if kind.binds() {
        ""
    } else {
        "keybinds clear-defaults=true { }"
    };
    Some(Host::new(&format!("{bindings}\n{edits}\n"), ""))
}

/// What someone else does to the section, through the same palette.
fn interfere(kind: Kind, host: &mut Host, random: &mut Random) {
    for _ in 0..random.below(3) {
        let mut draft = host.draft(kind.root);
        kind.edit(&mut draft, random);
        let session = !kind.permanent_only() && !random.one_in(3);
        let destination = BOTH[usize::from(!session)].clone();
        if let Ok(commit) = host.try_commit(&draft, destination) {
            host.write(&commit.into_edit());
        }
    }
}

/// Every undrafted change is listed, every drafted edit arrives, and nothing drafted is listed.
fn check_drafts(kind: Kind, seeds: std::ops::Range<u64>) {
    let mut counts = Counts::default();
    for seed in seeds.clone() {
        let mut random = Random(seed);
        let Some(mut host) = generated(kind, &mut random) else {
            continue;
        };
        // One edit while all layers agree needs no question.
        let lone = seed % 3 == 0;
        if !lone {
            if random.one_in(2) {
                // Client 2 has a configuration of its own.
                let other = whole(&kind.generate(&mut random));
                if let Ok(config) = editor::apply(&host.clients["2"], &[other]) {
                    host.clients.insert("2".into(), config);
                }
            }
            interfere(kind, &mut host, &mut random);
        }
        let opened = host.inspect();
        let mut draft = host.draft(kind.root);
        let edits = if lone { 1 } else { 1 + random.below(2) };
        for _ in 0..edits {
            kind.edit(&mut draft, &mut random);
        }
        let Some(typed) = draft.root().map(DraftNode::node) else {
            continue;
        };
        if draft.original() == Some(&typed) {
            continue;
        }
        for reloaded in [false, true] {
            if reloaded {
                if lone {
                    break;
                }
                interfere(kind, &mut host, &mut random);
                draft = draft.rebase(Rc::new(host.inspect())).unwrap();
            }
            for destination in BOTH {
                if kind.permanent_only() && destination == Destination::Session {
                    continue;
                }
                let case = format!("{} {seed} {reloaded} {destination:?}", kind.root);
                let silent = check(
                    kind,
                    &host,
                    &draft,
                    &opened,
                    &typed,
                    destination,
                    &mut counts,
                    &case,
                );
                assert!(!lone || silent != Some(false), "{case} asks");
            }
        }
    }
    eprintln!("{}: {counts:?}", kind.root);
    // Require both outcomes per section. Some subsequent batches contain only safe edits.
    if seeds.start == 0 {
        assert!(counts.listed > 0, "{}: {counts:?}", kind.root);
    }
    assert!(counts.silent > 0, "{}: {counts:?}", kind.root);
    assert!(
        counts.refused < counts.commits / 2,
        "{}: {counts:?}",
        kind.root
    );
}

/// Every kind in several tests, because one would take too long.
macro_rules! seeded {
    ($($kind:ident: $constant:expr,)*) => {$(
        mod $kind {
            use super::*;

            fn part(index: u64) {
                const SEEDS: u64 = 12;
                check_drafts($constant, index * SEEDS..(index + 1) * SEEDS);
            }

            #[test]
            fn commits_list_every_undrafted_change_1() {
                part(0);
            }

            #[test]
            fn commits_list_every_undrafted_change_2() {
                part(1);
            }

            #[test]
            fn commits_list_every_undrafted_change_3() {
                part(2);
            }

            #[test]
            fn commits_list_every_undrafted_change_4() {
                part(3);
            }
        }
    )*};
}

seeded! {
    overlay_tabs: OVERLAY_TABS,
    context_menu: CONTEXT_MENU,
    plugin_aliases: PLUGINS,
    background_plugins: LOAD_PLUGINS,
    plugin_text_sizes: PLUGIN_TEXT_SIZES,
    hooks: HOOKS,
    key_bindings: KEYBINDS,
    environment: ENV,
    plugin_runners: PLUGIN_RUNNERS,
}
