//! A seeded check of every commit: what the user did not draft is left alone or listed, what
//! they did draft arrives, and nothing else is listed.
//!
//! It compares the layers value by value and shares no code with the comparison that it checks.
//! The host is a model that stores every node as it is, which allows many drafts.
//! `configuration_commits.rs` in `src/unit/builtin_packaging` checks fewer drafts with the real one.

use super::super::tests::{layers, settled, written};
use super::*;
use serde_json::json;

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

/// Values by the path of their entry and their own name.
type Facts = BTreeMap<(Vec<String>, String), Value>;

/// One kind of section. Names do not repeat, so every value has one path.
#[derive(Clone, Copy)]
struct Kind {
    root: &'static str,
    names: &'static [&'static str],
    /// The names of the values inside an entry.
    nested: &'static [&'static str],
    ordered: bool,
    nested_ordered: bool,
}

const OVERLAY_TABS: Kind = Kind {
    root: "overlay_tab_plugins",
    names: &["a", "b", "c", "d"],
    nested: &[],
    ordered: true,
    nested_ordered: false,
};

const CONTEXT_MENU: Kind = Kind {
    root: "context_menu",
    names: &["a", "b", "c", "d"],
    nested: &["Copy", "Quit", "Write"],
    ordered: true,
    nested_ordered: true,
};

const PLUGINS: Kind = Kind {
    root: "plugins",
    names: &["a", "b", "c"],
    nested: &["p", "q"],
    ordered: false,
    nested_ordered: false,
};

/// Only saved, so no session preview shows how the host spells it.
const PLUGIN_RUNNERS: Kind = Kind {
    root: "plugin_runners",
    names: &["a", "b", "c"],
    nested: &["p", "q"],
    ordered: false,
    nested_ordered: false,
};

const LOAD_PLUGINS: Kind = Kind {
    root: "load_plugins",
    names: &["a", "b", "c"],
    nested: &["p", "q"],
    ordered: false,
    nested_ordered: true,
};

const KEYBINDS: Kind = Kind {
    root: "keybinds",
    names: &["Ctrl a", "Ctrl b", "Ctrl c"],
    nested: &["Copy", "Quit", "Detach"],
    ordered: false,
    nested_ordered: true,
};

const VALUES: [&str; 3] = ["1", "2", "3"];

impl Kind {
    fn binds(&self) -> bool {
        self.root == "keybinds"
    }

    fn child(&self, name: &str, random: &mut Random) -> Node {
        Node {
            name: name.into(),
            arguments: if self.binds() {
                vec![]
            } else {
                vec![json!(random.pick(&VALUES))]
            },
            ..empty_node(name)
        }
    }

    fn entry(&self, name: &str, random: &mut Random) -> Node {
        let mut entry = empty_node(name);
        if self.binds() {
            entry.name = "bind".into();
            entry.arguments = vec![json!(name)];
            let action = random.pick(self.nested);
            entry.children = vec![self.child(action, random)];
            return entry;
        }
        if self.root != "context_menu" {
            for property in ["label", "cwd"] {
                if property == "label" || random.one_in(2) {
                    let value = json!(random.pick(&VALUES));
                    entry.properties.insert(property.into(), value);
                }
            }
        }
        for name in self.nested {
            if random.one_in(2) {
                entry.children.push(self.child(name, random));
            }
        }
        entry
    }

    /// The node around the entries.
    fn section(&self, entries: Vec<Node>) -> Node {
        let mut section = empty_node(self.root);
        if self.binds() {
            let mut mode = empty_node("normal");
            mode.children = entries;
            section.children = vec![mode];
        } else {
            section.children = entries;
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
        self.section(entries)
    }

    fn named(&self, node: &Node, name: &str) -> bool {
        if self.binds() {
            node.arguments == [json!(name)]
        } else {
            node.name == name
        }
    }

    /// What another client could have done to this section.
    fn mutate(&self, section: &mut Node, random: &mut Random) {
        let entries = if self.binds() {
            &mut section.children[0].children
        } else {
            &mut section.children
        };
        for _ in 0..=random.below(2) {
            let name = random.pick(self.names);
            let found = entries.iter().position(|node| self.named(node, name));
            match (found, random.below(4)) {
                (None, _) => {
                    let index = random.below(entries.len() + 1);
                    entries.insert(index, self.entry(name, random));
                },
                (Some(index), 0) => drop(entries.remove(index)),
                (Some(index), 1) => {
                    let entry = entries.remove(index);
                    let index = random.below(entries.len() + 1);
                    entries.insert(index, entry);
                },
                (Some(index), _) => {
                    // Change one part and keep the rest.
                    let newer = self.entry(name, random);
                    let entry = &mut entries[index];
                    if random.one_in(2) && !self.binds() {
                        entry.properties = newer.properties;
                    } else {
                        entry.children = newer.children;
                    }
                },
            }
        }
    }

    /// One edit that the palette offers.
    fn edit(&self, draft: &mut Draft, random: &mut Random) {
        let section = draft.root().unwrap();
        let parent = if self.binds() {
            &section.children()[0]
        } else {
            section
        };
        let (parent, ids) = (
            parent.id(),
            parent
                .children()
                .iter()
                .map(DraftNode::id)
                .collect::<Vec<_>>(),
        );
        let name = random.pick(self.names);
        // A menu allows repeated names, where others replace the entry. See [`Kind`].
        let repeats = |id| {
            self.root == "context_menu"
                && draft
                    .entry(parent)
                    .unwrap()
                    .children()
                    .iter()
                    .any(|child| Some(child.id()) != id && child.node().name == name)
        };
        if ids.is_empty() || random.one_in(5) {
            if repeats(None) {
                return;
            }
            let node = self.entry(name, random);
            let change = draft.stage_insert(parent, ids.len(), node).unwrap();
            draft.apply(change, true).unwrap();
            return;
        }
        let id = random.pick(&ids);
        let node = draft.entry(id).unwrap().node();
        let nested: Vec<_> = draft.entry(id).unwrap().children().to_vec();
        match random.below(6) {
            0 => draft.remove(id).unwrap(),
            1 => {
                let index = random.below(ids.len());
                draft.move_child(parent, id, index).unwrap();
            },
            2 if !repeats(Some(id)) => {
                let mut renamed = self.entry(name, random);
                renamed.children = node.children;
                let change = draft.stage_replace(id, renamed).unwrap();
                draft.apply(change, true).unwrap();
            },
            3 if !nested.is_empty() && !self.binds() => {
                draft.remove(random.pick(&nested).id()).unwrap();
            },
            4 if !self.nested.is_empty() => {
                let child = self.child(random.pick(self.nested), random);
                let change = draft.stage_insert(id, nested.len(), child).unwrap();
                let repeats = node.children.iter().any(|old| old.name == change.node.name);
                if !repeats || !(self.binds() || self.root == "context_menu") {
                    draft.apply(change, true).unwrap();
                }
            },
            _ if !node.properties.is_empty() => {
                let mut properties = node.properties;
                let value = json!(random.pick(&VALUES));
                properties.insert(random.pick(&["label", "cwd"]).into(), value);
                draft
                    .replace_fields(id, node.arguments, properties)
                    .unwrap();
            },
            _ if !nested.is_empty() && !self.binds() => {
                let value = random.pick(&VALUES);
                let child = random.pick(&nested).id();
                draft.set_argument(child, 0, Scalar::Text, value).unwrap();
            },
            _ => {},
        }
    }

    /// Every value in the section. A binding is one value.
    fn facts(&self, section: Option<&Node>) -> Facts {
        let mut facts = BTreeMap::new();
        let mut pending: Vec<_> = section
            .map(|node| (vec![node.name.clone()], node))
            .into_iter()
            .collect();
        while let Some((path, node)) = pending.pop() {
            if path.len() > 1 {
                let fact = |name: &str| (path.clone(), name.to_owned());
                if self.binds() && path.len() == 3 {
                    facts.insert(fact("actions"), json!(node.children));
                    continue;
                }
                facts.insert(fact("exists"), json!(true));
                facts.insert(fact("arguments"), json!(node.arguments));
                for (name, value) in &node.properties {
                    facts.insert(fact(&format!("property {name}")), value.clone());
                }
            }
            for child in &node.children {
                pending.push(([&path[..], &[key(child)]].concat(), child));
            }
        }
        facts
    }

    /// The pairs of entries that keep an order, by the path around them.
    fn orders(&self, section: Option<&Node>) -> BTreeSet<(Vec<String>, String, String)> {
        let mut pairs = BTreeSet::new();
        let Some(section) = section.filter(|_| !self.binds()) else {
            return pairs;
        };
        let root = vec![section.name.clone()];
        let nested = section.children.iter().map(|entry| {
            (
                [&root[..], &[key(entry)]].concat(),
                entry,
                self.nested_ordered,
            )
        });
        let lists = nested.chain([(root.clone(), section, self.ordered)]);
        for (path, node, _) in lists.filter(|(.., ordered)| *ordered) {
            for (index, first) in node.children.iter().enumerate() {
                for second in &node.children[index + 1..] {
                    pairs.insert((path.clone(), key(first), key(second)));
                }
            }
        }
        pairs
    }
}

#[derive(Debug, Default)]
struct Counts {
    commits: usize,
    refused: usize,
    listed: usize,
    silent: usize,
}

/// Check one commit against the values before and after it.
fn check(
    kind: Kind,
    draft: &Draft,
    opened: &ConfigurationSnapshot,
    edited: Option<&Node>,
    destination: Destination,
    counts: &mut Counts,
    case: &str,
) {
    let state = draft.snapshot();
    let pending = draft.commit(destination.clone());
    let commit = match pending.and_then(|pending| settled(state, pending, written)) {
        Ok(commit) => commit,
        Err(error) => {
            counts.refused += 1;
            panic!("{case}: {error}");
        },
    };
    counts.commits += 1;
    let after = written(state, &commit.clone().into_edit());
    let permanent = destination == Destination::Permanent;
    if !permanent {
        assert_eq!(after.saved, state.saved, "{case}");
    }
    let shown = opened.clients["1"].first();
    let (shown_facts, edited_facts) = (kind.facts(shown), kind.facts(edited));
    let (shown_order, edited_order) = (kind.orders(shown), kind.orders(edited));
    let mut written_layers: Vec<_> = state.clients.keys().cloned().map(Layer::Client).collect();
    if permanent {
        written_layers.push(Layer::Saved);
    }
    for value in commit.replaces() {
        assert!(written_layers.contains(&value.layer), "{case}: {value:?}");
    }
    for layer in written_layers {
        let root = |snapshot: &ConfigurationSnapshot| {
            let nodes = match &layer {
                Layer::Saved => &snapshot.saved,
                Layer::Client(id) => &snapshot.clients[id],
            };
            nodes.first().cloned()
        };
        let (earlier, old, new) = (root(opened), root(state), root(&after));
        let case = format!("{case} {layer:?}\nold {old:#?}\nnew {new:#?}\n{commit:#?}");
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
            if !drafted || old != shown && old != earlier {
                assert!(names(&fact.0), "{fact:?} is not listed: {case}");
            }
        }
        for (fact, value) in &edited_facts {
            if shown_facts.get(fact) != Some(value) {
                assert_eq!(new_facts.get(fact), Some(value), "{fact:?} is lost: {case}");
            }
        }
        for fact in shown_facts.keys() {
            if !edited_facts.contains_key(fact) {
                assert_eq!(new_facts.get(fact), None, "{fact:?} stays: {case}");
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
                    "{pair:?} moves unlisted: {case}"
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
                paths.any(|path| path.starts_with(&value.path)) || unseen()
            };
            assert!(reason, "{value:?} was drafted: {case}");
        }
        if listed.is_empty() {
            counts.silent += 1;
        } else {
            counts.listed += 1;
        }
    }
}

/// Every undrafted change is listed, every drafted edit arrives, and nothing drafted is listed.
fn check_drafts(kind: Kind) {
    let mut counts = Counts::default();
    for seed in 0..1_500 {
        let mut random = Random(seed);
        let base = kind.generate(&mut random);
        let vary = |from: &Node, random: &mut Random| {
            let mut section = from.clone();
            if random.one_in(2) {
                kind.mutate(&mut section, random);
            }
            section
        };
        let opened = layers(
            base.clone(),
            vary(&base, &mut random),
            vary(&base, &mut random),
        );
        let mut draft = Draft::open(Rc::new(opened.clone()), "1", kind.root).unwrap();
        for _ in 0..=random.below(2) {
            kind.edit(&mut draft, &mut random);
        }
        let edited = draft.root().map(DraftNode::node);
        if edited.as_ref() == Some(&base) {
            continue;
        }
        for reloaded in [false, true] {
            if reloaded {
                let first = vary(&opened.clients["1"][0], &mut random);
                let second = vary(&opened.clients["2"][0], &mut random);
                let mut fresh = layers(first, second, vary(&opened.saved[0], &mut random));
                fresh.revision = "fresh".into();
                draft = draft.rebase(Rc::new(fresh)).unwrap();
            }
            // The review page counts a draft as changed exactly when there is something to write.
            let changes = draft.first().changes().unwrap();
            let listed = draft.change_list();
            assert_eq!(
                listed.is_empty(),
                changes.is_empty(),
                "{} {seed} {reloaded}: {listed:#?}\n{changes:#?}",
                kind.root
            );
            let destinations = [Destination::Session, Destination::Permanent];
            for destination in &destinations[usize::from(draft.permanent_only())..] {
                let case = format!("{} {seed} {reloaded} {destination:?}", kind.root);
                let edited = edited.as_ref();
                check(
                    kind,
                    &draft,
                    &opened,
                    edited,
                    destination.clone(),
                    &mut counts,
                    &case,
                );
            }
        }
    }
    eprintln!("{}: {counts:?}", kind.root);
    // Both outcomes are common, so the checks above are not vacuous.
    assert!(counts.listed > 500, "{}: {counts:?}", kind.root);
    assert!(counts.silent > 500, "{}: {counts:?}", kind.root);
    assert_eq!(counts.refused, 0, "{}: {counts:?}", kind.root);
}

#[test]
fn overlay_tab_commits_list_every_undrafted_change() {
    check_drafts(OVERLAY_TABS);
}

#[test]
fn context_menu_commits_list_every_undrafted_change() {
    check_drafts(CONTEXT_MENU);
}

#[test]
fn plugin_alias_commits_list_every_undrafted_change() {
    check_drafts(PLUGINS);
}

#[test]
fn plugin_runner_commits_list_every_undrafted_change() {
    check_drafts(PLUGIN_RUNNERS);
}

#[test]
fn background_plugin_commits_list_every_undrafted_change() {
    check_drafts(LOAD_PLUGINS);
}

#[test]
fn key_binding_commits_list_every_undrafted_change() {
    check_drafts(KEYBINDS);
}
