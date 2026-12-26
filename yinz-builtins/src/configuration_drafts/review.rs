//! The user's own changes in a draft, for a review page and a count of unsaved changes.

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeKind {
    Added,
    Removed,
    Changed,
    /// The entries of `path` have another order. Changes to them have their own lines.
    Reordered,
    /// The value of the layer below will apply.
    Reset,
}

/// One change that the user made. Other clients' changes and other layers do not count.
#[derive(Clone, Debug, PartialEq)]
pub struct DraftChange {
    pub kind: ChangeKind,
    /// The entry's path now, or the one it had if it is gone.
    pub path: Vec<String>,
    /// The entry before and after the change. A renamed entry has another name in each.
    pub old: Option<Node>,
    pub new: Option<Node>,
}

impl Draft {
    /// What the user changed since the draft was opened or accepted. Empty without a change.
    pub fn change_list(&self) -> Vec<DraftChange> {
        let first = self.first();
        let (old, new) = (first.original.clone(), first.current());
        let path = first.full_path.clone();
        let mut found = vec![];
        match (&old, &new) {
            _ if old == new => {},
            (_, Some(_)) if first.setting().is_none() => {
                compare(&path, &first.opening, &first.live, &mut found);
            },
            _ => {
                let kind = match (&old, &new) {
                    (None, _) => ChangeKind::Added,
                    (_, None) => ChangeKind::Removed,
                    _ => ChangeKind::Changed,
                };
                found.push(DraftChange {
                    kind,
                    path,
                    old,
                    new,
                });
            },
        }
        let resets = first.resets.iter().map(|path| {
            let entry = first.original.as_ref().and_then(|_| first.opened(path));
            DraftChange {
                kind: ChangeKind::Reset,
                path: path.clone(),
                old: entry.map(DraftNode::node),
                new: None,
            }
        });
        found.extend(resets);
        found
    }

    /// The entries of the section that the user changed in place, before and after. An entry that
    /// was removed is not one of them, whatever was added.
    pub(crate) fn changed_entries(&self) -> Vec<[Node; 2]> {
        let first = self.first();
        let new = first.root().map_or(&[][..], DraftNode::children).iter();
        let pairs = new.filter_map(|new| {
            let mut old = first.opening.children.iter();
            let old = old.find(|old| old.id == new.id)?;
            Some([old.node(), new.node()])
        });
        pairs.filter(|[old, new]| old != new).collect()
    }
}

/// An entry, or one chord of a binding that has several.
struct Entry<'a> {
    source: &'a DraftNode,
    chord: Option<&'a Value>,
    part: String,
    identity: Identity,
}

impl Entry<'_> {
    fn node(&self) -> Node {
        let mut node = self.source.node();
        if let Some(chord) = self.chord {
            node.arguments = vec![chord.clone()];
        }
        node
    }
}

fn entries<'a>(path: &[String], node: &'a DraftNode) -> Vec<Entry<'a>> {
    let entry = |source: &'a DraftNode, chord: Option<&'a Value>| {
        let part = match chord {
            Some(chord) => format!("{}:{}", source.fields.name, serde_json::json!([chord])),
            None => key(&source.fields),
        };
        Entry {
            source,
            chord,
            identity: part_identity(path, &part),
            part,
        }
    };
    let mut entries = vec![];
    for child in &node.children {
        let chords = &child.fields.arguments;
        if holds_bindings(path) && is_chord_node(&child.fields.name) && chords.len() > 1 {
            entries.extend(chords.iter().map(|chord| entry(child, Some(chord))));
        } else {
            entries.push(entry(child, None));
        }
    }
    entries
}

fn compare(path: &[String], old: &DraftNode, new: &DraftNode, found: &mut Vec<DraftChange>) {
    // A child holds its own children apart, so this compares only the entry's own values.
    if old.fields != new.fields {
        found.push(DraftChange {
            kind: ChangeKind::Changed,
            path: path.to_vec(),
            old: Some(old.node()),
            new: Some(new.node()),
        });
        return;
    }
    let (before, after) = (entries(path, old), entries(path, new));
    let any = |_: &Entry<'_>, _: &Entry<'_>| true;
    let mut pairs = Pairs::new(&before, &after);
    pairs.find(|entry| (entry.source.id, entry.identity.clone()), any);
    // An equal entry can come from another one, which took the name. Nothing changes then.
    pairs.find(
        |entry| entry.identity.clone(),
        |old, new| unchanged(path, old, new),
    );
    // A renamed entry keeps its ID.
    pairs.find(|entry| entry.source.id, any);
    // Removing an entry and adding it again changes it.
    pairs.find(|entry| entry.identity.clone(), any);
    let bindings = holds_bindings(path);
    for (entry, other) in before.iter().zip(&pairs.of_old) {
        let Some(other) = other.map(|index| &after[index]) else {
            found.push(DraftChange {
                kind: ChangeKind::Removed,
                path: [path, std::slice::from_ref(&entry.part)].concat(),
                old: Some(entry.node()),
                new: None,
            });
            continue;
        };
        let path = [path, std::slice::from_ref(&other.part)].concat();
        if !bindings && entry.identity == other.identity {
            compare(&path, entry.source, other.source, found);
            continue;
        }
        let (old, new) = (entry.node(), other.node());
        if entry.identity != other.identity || !same(&path, &[&old], &[&new]) {
            found.push(DraftChange {
                kind: ChangeKind::Changed,
                path,
                old: Some(old),
                new: Some(new),
            });
        }
    }
    let added = after.iter().zip(&pairs.taken).filter(|(_, taken)| !**taken);
    found.extend(added.map(|(entry, _)| DraftChange {
        kind: ChangeKind::Added,
        path: [path, std::slice::from_ref(&entry.part)].concat(),
        old: None,
        new: Some(entry.node()),
    }));
    if ordered(path) && !pairs.of_old.iter().flatten().is_sorted() {
        found.push(DraftChange {
            kind: ChangeKind::Reordered,
            path: path.to_vec(),
            old: Some(old.node()),
            new: Some(new.node()),
        });
    }
}

/// Whether two entries with the same name below `path` hold the same values.
fn unchanged(path: &[String], old: &Entry<'_>, new: &Entry<'_>) -> bool {
    let bindings = holds_bindings(path);
    let path = [path, std::slice::from_ref(&new.part)].concat();
    if bindings {
        return same(&path, &[&old.node()], &[&new.node()]);
    }
    let mut found = vec![];
    compare(&path, old.source, new.source, &mut found);
    found.is_empty()
}

/// Which old entry became which new one.
struct Pairs<'a> {
    old: &'a [Entry<'a>],
    new: &'a [Entry<'a>],
    of_old: Vec<Option<usize>>,
    taken: Vec<bool>,
}

impl<'a> Pairs<'a> {
    fn new(old: &'a [Entry<'a>], new: &'a [Entry<'a>]) -> Self {
        Self {
            old,
            new,
            of_old: vec![None; old.len()],
            taken: vec![false; new.len()],
        }
    }

    /// Pair the entries that are left, have the same name and fit, in their order.
    fn find<K: Eq + std::hash::Hash>(
        &mut self,
        name: impl Fn(&Entry<'_>) -> K,
        fits: impl Fn(&Entry<'_>, &Entry<'_>) -> bool,
    ) {
        let mut free = HashMap::<K, std::collections::VecDeque<usize>>::new();
        for (index, entry) in self.new.iter().enumerate() {
            if !self.taken[index] {
                free.entry(name(entry)).or_default().push_back(index);
            }
        }
        for (entry, pair) in self.old.iter().zip(&mut self.of_old) {
            if pair.is_none() {
                *pair = free.get_mut(&name(entry)).and_then(|free| {
                    let next = free.front().copied();
                    let next = next.filter(|&index| fits(entry, &self.new[index]))?;
                    free.pop_front();
                    Some(next)
                });
                if let Some(index) = *pair {
                    self.taken[index] = true;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../unit/configuration_review.rs"]
mod tests;
