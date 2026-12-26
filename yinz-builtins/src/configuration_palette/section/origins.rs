//! Which entry these pages changed into which. The configuration has only the result, and a change
//! looks there like the removal of one entry and the addition of another.

use super::*;

/// The entries of [`REPEATS`] that these pages changed, each with what it was before, the latest
/// first. An entry that is not here can be a new one.
#[derive(Default)]
pub(super) struct Origins(Vec<(Node, Vec<Node>)>);

/// The entries of each layer.
fn layers(snapshot: &ConfigurationSnapshot) -> Vec<&[Node]> {
    let clients = snapshot.clients.keys().map(String::as_str);
    let layers = clients.chain([SAVED]);
    layers.map(|it| listed(snapshot, it, REPEATS)).collect()
}

impl Origins {
    pub fn of(&self, entry: &Node) -> &[Node] {
        let found = self.0.iter().find(|(node, _)| node == entry);
        found.map_or(&[], |(_, before)| before)
    }

    /// Add the changes of a draft that the host holds now.
    pub fn add(&mut self, draft: &Draft, written: &ConfigurationSnapshot) {
        let there = layers(written).concat();
        let before = layers(draft.snapshot()).concat();
        for [old, new] in draft.changed_entries() {
            // An entry for another plugin is another entry.
            if old.name != new.name {
                continue;
            }
            // The host can store the options in another order.
            let mut added: Vec<_> = there.iter().filter(|node| node.name == new.name).collect();
            if !added.contains(&&new) {
                added.retain(|node| !before.contains(node));
                added.dedup();
            } else {
                added = vec![&new];
            }
            let [new] = added[..] else {
                continue;
            };
            let mut origin = vec![old.clone()];
            origin.extend_from_slice(self.of(&old));
            // This change can go back to an earlier one.
            if let Some(index) = origin.iter().position(|node| node == new) {
                origin.drain(..=index);
            }
            self.0.retain(|(node, _)| node != new);
            self.0.push((new.clone(), origin));
        }
    }

    /// Forget the entries that are gone. One that is added later is not the same, even with the
    /// same options. Neither is an entry that is in a list again beside the one that it became.
    pub fn forget_old(&mut self, snapshot: &ConfigurationSnapshot) {
        let layers = layers(snapshot);
        self.0.retain_mut(|(node, origin)| {
            let around: Vec<_> = layers.iter().filter(|it| it.contains(node)).collect();
            let back = |old: &Node| around.iter().any(|nodes| nodes.contains(old));
            let end = origin.iter().position(back);
            origin.truncate(end.unwrap_or(origin.len()));
            !around.is_empty() && !origin.is_empty()
        });
    }
}
