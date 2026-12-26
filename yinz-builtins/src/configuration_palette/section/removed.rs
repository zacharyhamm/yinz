//! Entries that this session or a saved change removed. The lists still show them, so that each
//! one can come back without the loss of other changes.

use super::{
    super::{form, plugin_lists::own_options, search::Searched},
    *,
};
use crate::configuration_drafts::{entries_at, holds_bindings};
use yinz_plugin_sdk::types::configuration::{Edit, Patch};

/// Sections whose forms can give an entry another name or key, and where the values tell which
/// entry it is. Many variables have the same value.
const RENAMES: [&str; 3] = ["keybinds", "plugin_runners", "plugins"];
/// A message names at most this many characters of entries that stay removed.
const NAMES_CHARS: usize = 60;

/// An entry that is gone.
#[derive(Clone)]
pub(in super::super) struct Removed {
    pub path: Vec<String>,
    /// The kind of edit that removed it.
    destination: Destination,
    /// What it was, if that is known.
    node: Option<Node>,
    /// Whether it is in another list than the entry that a message is about.
    elsewhere: bool,
    /// The edit that removed it, if that wrote the whole section. It has no record of its own.
    whole: Option<Rc<Whole>>,
    /// Its options, if the section has or had others with the same name.
    options: Option<String>,
    /// How many of the entries before it have the same path.
    earlier: usize,
}

/// What the removed entries tell about an entry that is there.
pub(in super::super) struct Neighbors {
    /// The one whose place it took under another name or key, or in another mode, if that is
    /// certain.
    pub replaced: Option<Removed>,
    /// Those that were removed in the same edit, as far as the records tell.
    near: Vec<Removed>,
    /// Those of the same list, and the near ones.
    pub beside: Vec<Removed>,
}

impl Removed {
    fn new(path: Vec<String>, destination: Destination, node: Option<Node>) -> Self {
        Self {
            path,
            destination,
            node,
            elsewhere: false,
            whole: None,
            options: None,
            earlier: 0,
        }
    }

    pub fn node(&self) -> Option<&Node> {
        self.node.as_ref()
    }

    /// The ID of a row for it. `id` is what tells its path from others.
    pub fn id(&self, id: &str) -> String {
        match self.earlier {
            0 => format!("removed:{id}"),
            earlier => format!("removed:{}:{id}", earlier + 1),
        }
    }

    /// The label with the options, if only they tell it from other entries.
    pub fn with_options(&self, label: String) -> String {
        match &self.options {
            Some(options) => format!("{label} ({options})"),
            None => label,
        }
    }

    /// Whether a saved change removed it, or else this session.
    pub fn is_saved(&self) -> bool {
        self.destination == Destination::Permanent
    }

    /// What the row of the entry has as its label.
    pub fn label(&self, opened: &Opened) -> String {
        let (parent, name) = (&self.path[..self.path.len() - 1], &self.path[1]);
        let tab = self.node.as_ref().and_then(|node| {
            let label = node.properties.get("label");
            label.and_then(|label| label.as_str())
        });
        match (self.path[0].as_str(), tab) {
            ("overlay_tab_plugins", Some(tab)) => tab.to_owned(),
            ("load_plugins" | "overlay_tab_plugins" | "plugin_text_sizes", _) => {
                let snapshot = opened.draft.snapshot();
                self.with_options(plugins::Shown::new(snapshot, &opened.site.client, name).label)
            },
            _ => entry_label(parent, &self.path[parent.len()]),
        }
    }

    /// What a message about another entry calls it.
    pub fn name(&self, opened: &Opened) -> String {
        if self.elsewhere {
            self.labels(opened).join(" / ")
        } else {
            self.label(opened)
        }
    }

    /// The names that lead to it from the page of the section.
    fn labels(&self, opened: &Opened) -> Vec<String> {
        let around =
            (1..self.path.len() - 1).map(|end| entry_label(&self.path[..end], &self.path[end]));
        around.chain([self.label(opened)]).collect()
    }

    /// A row that leads to the page with `Restore`. `label` is what the list calls the entry.
    pub fn row(&self, site: &Site, label: &str) -> Row {
        let (site, removed) = (site.clone(), self.clone());
        Row::removed(
            &self.id(&self.path[1..].join(":")),
            &[label, REMOVED],
            Searched::new(label, &[], &[REMOVED], ""),
            move |host, request| site.restore_page(host, &removed, request.scope().view),
        )
    }

    /// Whether `node` has the values of this entry under another name. A key without actions is no
    /// sign of that.
    fn holds(&self, node: &Node) -> bool {
        let values = |node: &Node| (node.arguments.clone(), node.children.clone());
        self.node.as_ref().is_some_and(|old| {
            old.properties == node.properties
                && match holds_bindings(&self.path[..self.path.len() - 1]) {
                    true => !node.children.is_empty() && bindings::do_the_same(old, node),
                    false => values(old) == values(node),
                }
        })
    }
}

impl Site {
    /// The page that brings back an entry of a list. `to` is the list that it goes back to.
    pub fn restore_page(&self, host: &mut Host<'_>, listed: &Removed, to: u64) -> Response {
        let opened = self.open(host, to)?;
        let mut removed = opened.removed(host);
        removed.retain(|removed| removed.path == listed.path);
        // Someone else can have changed the only entry at this path meanwhile.
        if removed.len() > 1 || listed.whole.is_some() {
            removed.retain(|removed| removed.node == listed.node);
        }
        let removed = removed.first();
        let removed = removed.ok_or_else(|| message("The entry is no longer removed"))?;
        show(opened.restore_form(removed)?)
    }
}

impl Opened {
    /// The entries that edits removed, as far as the configuration itself tells.
    fn removals(&self) -> Vec<Removed> {
        let (snapshot, section) = (self.draft.snapshot(), self.site.section.name);
        let depth = self.depth();
        let listed = self.draft.root().map(DraftNode::node);
        let gone = |path: &Vec<String>| {
            path[0] == section
                && path.len() == depth
                && entries_at(listed.as_ref(), path).is_empty()
        };
        let removed =
            |path: &Vec<String>, destination, node| Removed::new(path.clone(), destination, node);
        let mut found = vec![];
        let whole = self.session_whole();
        found.extend(whole.iter().flat_map(|whole| self.removed_from(whole)));
        for patch in &snapshot.overrides {
            let own = whole.is_none() && !self.draft.permanent_only();
            let removes = patch.node.is_none() && !patch.reset && own;
            if removes
                && gone(&patch.path)
                && let Some(node) = find(&snapshot.saved, &patch.path)
            {
                found.push(removed(&patch.path, Destination::Session, Some(node)));
            }
        }
        let managed = snapshot.managed.iter().filter(|path| gone(path));
        let managed = managed.filter(|_| !self.saved_as_whole());
        // One that is still saved was removed for the session.
        let managed = managed.filter(|path| find(&snapshot.saved, path).is_none());
        found.extend(managed.map(|path| removed(path, Destination::Permanent, None)));
        found
    }

    /// The entries that an edit of the whole section removed.
    fn removed_from(&self, whole: &Whole) -> Vec<Removed> {
        let shared = Rc::new(whole.clone());
        let gone = whole.removed().into_iter();
        let gone = gone.filter(|node| self.lacks(node));
        let removed = gone.map(|node| {
            let path = vec![REPEATS.to_owned(), node.name.clone()];
            Removed {
                whole: Some(shared.clone()),
                ..Removed::new(path, whole.destination.clone(), Some(node.clone()))
            }
        });
        removed.collect()
    }

    /// The entries that edits removed and that can come back.
    pub fn removed(&self, host: &mut Host<'_>) -> Vec<Removed> {
        let mut found = self.removals();
        let whole = self.saved_whole(host);
        found.extend(whole.iter().flat_map(|whole| self.removed_from(whole)));
        self.find_removed(host, &mut found);
        if self.site.section.name == REPEATS {
            let entries = self.entries().iter().map(DraftNode::node);
            let gone = found.iter().filter_map(|removed| removed.node.clone());
            let entries: Vec<_> = entries.chain(gone).collect();
            let mut paths: Vec<Vec<String>> = vec![];
            for removed in &mut found {
                let node = removed.node.as_ref();
                removed.options = node.and_then(|node| own_options(&entries, node));
                removed.earlier = paths.iter().filter(|path| **path == removed.path).count();
                paths.push(removed.path.clone());
            }
        }
        found
    }

    /// Find the values of the entries that saved changes removed. Those without any go.
    fn find_removed(&self, host: &mut Host<'_>, found: &mut Vec<Removed>) {
        let unknown = found.iter().filter(|removed| removed.node.is_none());
        let reset: Vec<_> = unknown.map(|removed| removed.path.clone()).collect();
        if reset.is_empty() {
            return;
        }
        // The inspection names a saved removal without its value. Only the host has the files.
        let below = send(
            host,
            Edit {
                revision: self.draft.snapshot().revision.clone(),
                destination: Destination::Permanent,
                patches: vec![],
                reset,
                preview: true,
            },
        );
        let Ok(below) = below else {
            self.site.kept.inspection.forget();
            return;
        };
        for removed in found.iter_mut() {
            if removed.node.is_none() {
                removed.node = find(&below.saved, &removed.path);
            }
        }
        // The user's own file can have lost an entry too.
        found.retain(|removed| removed.node.is_some());
    }

    /// The rows for the entries that edits removed. The list of the key modes shows only what a
    /// search finds, because each mode has its own page.
    pub fn removed_rows(&self, host: &mut Host<'_>) -> Vec<Row> {
        let section = self.site.section.name;
        if section == "hooks" {
            // Every event has a row already.
            return vec![];
        }
        let rows = self.removed(host).into_iter().map(|removed| {
            let row = removed.row(&self.site, &removed.labels(self).join(": "));
            if section == "keybinds" {
                row.found()
            } else {
                row
            }
        });
        rows.collect()
    }

    fn restore(&self, removed: &Removed) -> Result<Write, Error> {
        let draft = match &removed.whole {
            Some(whole) => self.take_back(whole, None, removed.node.as_ref())?,
            None => {
                let mut draft = self.draft.clone();
                draft.restore(removed.path.clone());
                draft
            },
        };
        let label = removed.labels(self).join(" / ");
        let (opened, gone) = (self.clone(), removed.clone());
        let changed = Rc::new(move |written: &ConfigurationSnapshot| {
            let client = &opened.site.client;
            let there = match (&gone.whole, &gone.node) {
                (Some(_), Some(node)) => listed(written, client, REPEATS).contains(node),
                _ => opened.lists(written, &gone.path),
            };
            if there {
                format!("{label} restored")
            } else {
                format!("{label} has no earlier value")
            }
        });
        let destination = removed.destination.clone();
        Ok(Write::new(draft, destination, self.to, changed))
    }

    fn restore_form(&self, removed: &Removed) -> Result<Form, Error> {
        let labels = removed.labels(self);
        let labels: Vec<_> = labels.iter().map(String::as_str).collect();
        let write = self.restore(removed)?;
        let mut form = form(&self.site.title(&labels), vec![], move |host, _| {
            write.clone().run(host, None)
        });
        form.submit_label = RESTORE.into();
        let why = match removed.destination {
            Destination::Session => "This session removed it. It is still saved.",
            Destination::Permanent => "A saved change removed it.",
        };
        let was = describe_values(removed.node.as_slice(), &removed.path, false);
        let was = (removed.node.is_some() && !was.is_empty())
            .then(|| format!("Was: {}", clip_marked(&single_line(&was), DETAIL_CHARS)));
        form.description = self.describe([why.to_owned()].into_iter().chain(was));
        Ok(form)
    }

    /// A button for the page of an entry that is always in the list, such as a hook.
    pub fn restore_button(&self, name: &str) -> Option<Choice> {
        let mut removals = self.removals().into_iter();
        let removed = removals.find(|removed| removed.path[1] == name)?;
        let write = self.restore(&removed).ok()?;
        Some(action("restore", RESTORE, move |host, _| {
            write.clone().run(host, None)
        }))
    }

    /// The entries that edits of one kind removed around `entry`.
    pub fn neighbors(
        &self,
        host: &mut Host<'_>,
        path: &[String],
        entry: &Node,
        destination: &Destination,
    ) -> Neighbors {
        let parent = &path[..path.len() - 1];
        let mut removed = self.removed(host);
        removed.retain(|removed| removed.destination == *destination);
        for removed in &mut removed {
            removed.elsewhere = !removed.path.starts_with(parent);
        }
        let snapshot = self.draft.snapshot();
        let records: Vec<_> = match destination {
            Destination::Session => {
                let overrides = snapshot.overrides.iter().filter(|patch| !patch.reset);
                overrides.map(|patch| &patch.path).collect()
            },
            Destination::Permanent => snapshot.managed.iter().collect(),
        };
        // A name that was used only in between is gone for good.
        let counts = |path: &Vec<String>| {
            self.lists(snapshot, path) || removed.iter().any(|removed| removed.path == *path)
        };
        let records: Vec<_> = records.into_iter().filter(|path| counts(path)).collect();
        // The form writes both as one edit, so their records are next to each other.
        let place = |path: &[String]| records.iter().position(|record| within(path, record));
        let adjacent = |removed: &Removed| {
            place(&removed.path)
                .zip(place(path))
                .is_some_and(|(old, new)| old.abs_diff(new) == 1)
        };
        let renames = RENAMES.contains(&self.site.section.name);
        let mut near = removed.clone();
        near.retain(|removed| renames && adjacent(removed));
        // A key that goes to another mode stays the same key.
        let only = |elsewhere: bool| {
            let mut pairs = near.iter().filter(|removed| {
                removed.elsewhere == elsewhere
                    && (!elsewhere || removed.path.last() == path.last())
                    && removed.holds(entry)
            });
            let first = pairs.next();
            first.filter(|_| pairs.next().is_none()).cloned()
        };
        let replaced = only(false).or_else(|| only(true));
        let mut beside = removed.clone();
        beside.retain(|removed| !removed.elsewhere || renames && adjacent(removed));
        Neighbors {
            replaced,
            near,
            beside,
        }
    }
}

impl Opened {
    /// The saved entries whose place the entries in `changes` took in this session, and those
    /// where that is not certain.
    fn taken_over(
        &self,
        host: &mut Host<'_>,
        changes: &[DraftChange],
    ) -> (Vec<Removed>, Vec<Removed>) {
        let (mut found, mut unsure): (Vec<Removed>, Vec<Removed>) = Default::default();
        let removals = self.removals();
        if removals.iter().all(Removed::is_saved) {
            return (found, unsure);
        }
        let nodes = themes::nodes(self.draft.snapshot(), &self.site.client);
        let depth = self.depth();
        let renamed = |change: &DraftChange, node: &Node| {
            let mut path = change.path[..depth - 1].to_vec();
            path.push(key(node));
            path
        };
        let (mut entries, mut written) = (vec![], vec![]);
        for change in changes {
            match (change.path.len(), &change.new) {
                (length, _) if length > depth => entries.push(change.path[..depth].to_vec()),
                (length, Some(new)) if length == depth => {
                    let old = change.old.iter().map(|old| renamed(change, old));
                    entries.extend(old.chain([renamed(change, new)]));
                    written.push(renamed(change, new));
                },
                _ => {},
            }
        }
        for path in entries {
            let Some(entry) = find(nodes, &path) else {
                continue;
            };
            let around = self.neighbors(host, &path, &entry, &Destination::Session);
            let (into, old) = match around.replaced {
                Some(old) => (&mut found, vec![old]),
                None => (&mut unsure, around.near),
            };
            for old in old {
                let known = into.iter().any(|other| other.path == old.path);
                // The change itself can give it a new value.
                if !known && !written.iter().any(|path| within(path, &old.path)) {
                    into.push(old);
                }
            }
        }
        unsure.retain(|old| found.iter().all(|other| other.path != old.path));
        (found, unsure)
    }

    /// If a saved entry took the place of another one in this session, its write also takes that one
    /// out of the saved configuration. Otherwise both would be there in the next session. The
    /// message names those that stay because the entry has other values too.
    pub(super) fn finish_renames(
        &self,
        host: &mut Host<'_>,
        write: &mut Write,
    ) -> Result<(), Error> {
        if write.destination == Destination::Session {
            return Ok(());
        }
        let (old, unsure) = self.taken_over(host, &write.draft.change_list());
        if old.is_empty() && unsure.is_empty() {
            return Ok(());
        }
        if self.site.section.name == "plugins" {
            for name in old.iter().map(|old| &old.path[1]) {
                let uses = plugins::uses(self.draft.snapshot(), SAVED, name);
                let title =
                    format!("The saved configuration still uses the name {name}. Remove it?");
                let question = Question::new(&title, uses.clone())?;
                write.first.extend(question.filter(|_| !uses.is_empty()));
            }
        }
        let all = old.iter().chain(&unsure);
        let mut names: Vec<_> = all.map(|old| (old.name(self), old)).collect();
        names.dedup_by(|a, b| a.0 == b.0);
        let names: Vec<_> = names
            .into_iter()
            .map(|(name, old)| (name, old.path.clone()))
            .collect();
        write.more = Rc::new(move |written| {
            let names = names.iter().map(|(name, path)| {
                let left = find(&written.saved, path).is_some();
                format!("{name} {}", if left { "is still saved" } else { "removed" })
            });
            let names: Vec<_> = names.collect();
            Some(clip_marked(&names.join(", "), NAMES_CHARS))
        });
        write.also = Rc::new(move |_, snapshot| {
            // Someone else can have brought it back or changed it.
            let same = |old: &&Removed| {
                let mut overrides = snapshot.overrides.iter();
                let removes = |patch: &Patch| patch.node.is_none() && !patch.reset;
                overrides.any(|patch| patch.path == old.path && removes(patch))
                    && find(&snapshot.saved, &old.path) == old.node
            };
            let patches = old.iter().filter(same).map(|old| Patch {
                path: old.path.clone(),
                node: None,
                reset: false,
            });
            Ok(patches.collect())
        });
        Ok(())
    }

    /// How many parts the path of an entry has.
    fn depth(&self) -> usize {
        match self.site.section.name {
            "keybinds" => 3,
            _ => 2,
        }
    }
}

/// The first entry at a path of a document.
pub(super) fn find(nodes: &[Node], path: &[String]) -> Option<Node> {
    let mut found = nodes.iter().flat_map(|node| entries_at(Some(node), path));
    found.next().cloned()
}

/// `Still removed: Alt f, Ctrl b`
pub(super) fn still_removed(opened: &Opened, removed: &[Removed]) -> Option<String> {
    let names: Vec<_> = removed.iter().map(|removed| removed.name(opened)).collect();
    (!names.is_empty()).then(|| {
        format!(
            "Still removed: {}",
            clip_marked(&names.join(", "), NAMES_CHARS)
        )
    })
}
