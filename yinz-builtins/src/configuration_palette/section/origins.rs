//! Which entry these pages changed into which. The configuration has only the result, and a change
//! looks there like the removal of one entry and the addition of another.

use super::*;

/// What the entries of [`REPEATS`] that these pages changed are in the layer below. Each layer has
/// its own record, because an entry can go back in one of them and stay changed in the other. An
/// entry without a record is in both layers, or it can be a new one.
#[derive(Default)]
pub(super) struct Origins {
    /// Saved entries, and what the session has in their place.
    session: Links,
    /// Entries of the user's own files, and what is saved in their place.
    saved: Links,
}

/// Pairs of an entry of the layer below and the one that took its place.
#[derive(Default)]
struct Links(Vec<[Node; 2]>);

impl Links {
    fn of(&self, entry: &Node) -> Option<&Node> {
        let mut links = self.0.iter();
        links.find_map(|[old, new]| (new == entry).then_some(old))
    }

    /// Carry the records over to what the entries of this layer became.
    fn follow(&mut self, changes: &[[Node; 2]]) {
        let followed = changes.iter().map(|[old, new]| {
            let origin = self.of(old).unwrap_or(old);
            [origin.clone(), new.clone()]
        });
        let followed: Vec<_> = followed.collect();
        self.0
            .retain(|[_, entry]| changes.iter().flatten().all(|node| node != entry));
        self.0.extend(followed);
    }

    /// Forget the entries that are gone. One that is added later is not the same, even with the
    /// same options.
    fn settle(&mut self, lists: &[&[Node]]) {
        let links = &mut self.0;
        links.retain(|[_, new]| lists.iter().any(|list| list.contains(new)));
        let back = |link: &[Node; 2]| {
            let mut lists = lists.iter();
            lists.any(|list| link.iter().all(|node| list.contains(node)))
        };
        // An entry that is in the list again counts as itself. If it was another one before, that
        // is the one whose place is taken.
        while let Some(index) = links.iter().position(back) {
            let [old, new] = links.swap_remove(index);
            let index = links.iter().position(|[_, entry]| *entry == old);
            let older = index.map(|index| links.swap_remove(index));
            let older = older.filter(|[older, _]| *older != new);
            links.extend(older.map(|[older, _]| [older, new]));
        }
    }
}

impl Origins {
    /// What an entry was in the layer below the one that `destination` writes.
    pub fn of(&self, destination: &Destination, entry: &Node) -> Option<&Node> {
        match destination {
            Destination::Session => self.session.of(entry),
            Destination::Permanent => self.saved.of(entry),
        }
    }

    /// Add the changes of a draft that the host holds now.
    pub fn add(
        &mut self,
        draft: &Draft,
        destination: &Destination,
        written: &ConfigurationSnapshot,
    ) {
        self.forget_old(draft.snapshot());
        let saved = listed(draft.snapshot(), SAVED, REPEATS);
        let shown = draft.original().map_or(&[][..], |node| &node.children);
        // The entries of the written layer before and after.
        let (before, after) = match destination {
            Destination::Session => (shown, sessions(written).concat()),
            Destination::Permanent => (saved, listed(written, SAVED, REPEATS).to_vec()),
        };
        // The host can store the options in another order.
        let stored = |new: Node| {
            if after.contains(&new) {
                return Some(new);
            }
            let mut added = after.iter().filter(|node| {
                node.name == new.name && !before.contains(node) && !shown.contains(node)
            });
            let found = added.next()?;
            added.all(|node| node == found).then(|| found.clone())
        };
        let changed = draft.changed_entries().into_iter();
        // An entry for another plugin is another entry.
        let changed = changed.filter(|[old, new]| old.name == new.name);
        let changed = changed.filter_map(|[old, new]| Some([old, stored(new)?]));
        // One that only the session has is in no layer below.
        let changed = changed.filter_map(|[old, new]| {
            let is_saved = saved.contains(&old);
            let below = self.session.of(&old).cloned();
            let below = below.or_else(|| is_saved.then(|| old.clone()))?;
            let old = match destination {
                Destination::Session => old,
                Destination::Permanent => below,
            };
            Some([old, new])
        });
        let mut changes: Vec<_> = changed.collect();
        if *destination == Destination::Permanent {
            // A save can take in what the session changed earlier.
            let earlier = self.session.0.iter().filter(|[_, new]| {
                after.contains(new) && changes.iter().all(|[_, other]| other != new)
            });
            let earlier: Vec<_> = earlier.cloned().collect();
            changes.extend(earlier);
        }
        // An entry that stays, or that was there before, is not part of a change.
        let [olds, news] =
            [0, 1].map(|side| Vec::from_iter(changes.iter().map(|it| it[side].clone())));
        changes.retain(|[old, new]| {
            (!after.contains(old) || news.contains(old))
                && (!before.contains(new) || olds.contains(new))
        });
        match destination {
            Destination::Session => self.session.follow(&changes),
            Destination::Permanent => self.saved.follow(&changes),
        }
        self.forget_old(written);
    }

    /// Keep only what still tells how a layer differs from the one below.
    pub fn forget_old(&mut self, snapshot: &ConfigurationSnapshot) {
        let saved = listed(snapshot, SAVED, REPEATS);
        self.session.settle(&sessions(snapshot));
        let links = &mut self.session.0;
        links.retain(|[old, new]| saved.contains(old) && !saved.contains(new));
        self.saved.settle(&[saved]);
    }
}

/// The entries that each client has.
fn sessions(snapshot: &ConfigurationSnapshot) -> Vec<&[Node]> {
    let clients = snapshot.clients.keys();
    clients.map(|it| listed(snapshot, it, REPEATS)).collect()
}
