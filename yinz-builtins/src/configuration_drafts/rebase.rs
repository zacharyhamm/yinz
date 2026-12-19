//! Carry a draft over to a newer inspection after the configuration changed.

use super::{commit::holds_bindings, *};

/// Names no client. A draft opened for it shows the saved configuration.
const SAVED: &str = "";

type Changes = (Vec<Patch>, Vec<Vec<String>>);

/// The edits of a setting, kept from before a reload. A session save that matched the opening
/// value stays empty, even if the fresh value differs.
#[derive(Clone, Debug)]
pub(super) struct Frozen {
    session: Result<Changes, String>,
    permanent: Result<Changes, String>,
}

impl Frozen {
    fn new(draft: &Draft) -> Self {
        let changes = |destination| {
            let edit = draft.edit(destination).map_err(|error| error.to_string())?;
            Ok(edit
                .map(|edit| (edit.patches, edit.reset))
                .unwrap_or_default())
        };
        Self {
            session: changes(Destination::Session),
            permanent: changes(Destination::Permanent),
        }
    }

    pub(super) fn edit(
        &self,
        snapshot: &ConfigurationSnapshot,
        destination: Destination,
    ) -> Result<Option<Edit>> {
        let changes = match destination {
            Destination::Session => &self.session,
            Destination::Permanent => &self.permanent,
        };
        let (patches, reset) = changes.clone().map_err(|error| anyhow!(error))?;
        Ok((!patches.is_empty() || !reset.is_empty()).then(|| Edit {
            revision: snapshot.revision.clone(),
            destination,
            patches,
            reset,
            preview: false,
        }))
    }
}

impl Draft {
    /// Apply this draft's own changes to a fresh inspection. Entries that other clients added
    /// stay in place, unless the draft itself changed the order of their section. Finish the
    /// draft first: another rebase starts again from the edits made before the first one.
    pub fn rebase(&self, fresh: Rc<ConfigurationSnapshot>) -> Result<Self> {
        if self.setting().is_some() {
            return Ok(Self {
                snapshot: fresh,
                frozen: Some(Frozen::new(self)),
                ..self.clone()
            });
        }
        // An earlier reload can hide an edit that its client already had.
        let first = self.first.clone();
        let first = first.unwrap_or_else(|| Rc::new(self.clone()));
        let mut draft = first.replayed(fresh, &self.client)?;
        for &id in &first.resets {
            let target = draft
                .opening
                .find(&first.reset_path(id)?)
                .context("The entry to reset no longer exists")?
                .id;
            draft.reset(target, true)?;
        }
        draft.first = Some(first);
        Ok(draft)
    }

    /// For a draft without edits: everything the editor showed, as a change to the saved
    /// configuration.
    pub(super) fn shown_against_saved(&self) -> Result<Self> {
        let first = self.first.as_deref().unwrap_or(self);
        let saved = Self::open(first.snapshot.clone(), SAVED, &self.name)?;
        let source = Self {
            live: first.live.clone(),
            unset: first.original.is_none() && saved.original.is_some(),
            ..saved
        };
        if self.first.is_none() {
            return Ok(source);
        }
        source.replayed(self.snapshot.clone(), SAVED)
    }

    /// Open the section for `client` and apply this draft's own changes to it.
    fn replayed(&self, fresh: Rc<ConfigurationSnapshot>, client: &str) -> Result<Self> {
        let mut draft = Self {
            shown: self.shown.clone(),
            ..Self::open(fresh, client, &self.name)?
        };
        for patch in self.changes()? {
            draft.replay(self, &patch)?;
        }
        let carry = |marks: &BTreeSet<NodeId>, draft: &Self| {
            marks
                .iter()
                .filter_map(|&id| draft.live.find(&self.path(id).ok()?))
                .map(DraftNode::id)
                .collect::<Vec<_>>()
        };
        let explicit = carry(&self.explicit, &draft);
        let replaced = carry(&self.replaced, &draft);
        draft.explicit.extend(explicit);
        draft.replaced.extend(replaced);
        Ok(draft)
    }

    /// This draft's changes by entry, without regard to the other layers.
    pub(super) fn changes(&self) -> Result<Vec<Patch>> {
        let path = vec![self.name.clone()];
        if self.unset {
            return Ok(vec![Patch {
                path,
                node: None,
                reset: false,
            }]);
        }
        let before = diff_node(&self.opening.node());
        let after = diff_node(&self.live.node());
        let mut diff = Diff {
            permanent: true,
            scalar: false,
            wide: true,
            reapplied: false,
            opening: &self.opening,
            live: &self.live,
            documents: vec![Some(before.clone())],
            overrides: vec![],
            whole: self.whole_paths()?,
            patches: vec![],
        };
        diff.compare(&path, Some(&before), Some(&after))?;
        Ok(diff.patches)
    }

    fn replay(&mut self, source: &Self, patch: &Patch) -> Result<()> {
        let path = &patch.path[..];
        if path.len() == 1 {
            return match &patch.node {
                Some(node) => self.replace_section(node.clone()),
                None => self.remove(self.live.id),
            };
        }
        if let [parent @ .., part] = path
            && holds_bindings(parent)
        {
            return self.replay_binding(parent, part, patch.node.as_ref());
        }
        let current = self.live.node();
        // The section itself always matches.
        let depth = (1..=path.len())
            .rev()
            .find(|&end| self.live.find(&path[..end]).is_some())
            .unwrap_or(1);
        if depth < path.len() && !entries_at(Some(&current), &path[..=depth]).is_empty() {
            bail!(
                "An entry this draft changes now appears more than once: {:?}",
                &path[..=depth]
            );
        }
        let Some(found) = self.live.find(&path[..depth]) else {
            bail!("The draft section is missing");
        };
        let (id, end) = (found.id, found.children.len());
        match &patch.node {
            Some(node) if depth == path.len() => self.overwrite(id, node.clone()),
            None if depth == path.len() => self.remove(id),
            // Another client already removed the entry.
            None => Ok(()),
            Some(_) => {
                // Put back the whole entry that another client removed.
                self.put_back(id, end, source, &path[..=depth])
            },
        }
    }

    /// This draft with the entries around nested values that the user removed and that a layer
    /// `destination` writes still holds. An edit reaches every written layer, so where such an
    /// entry is gone the host would create it without its values.
    pub(super) fn with_entries_around_removals(&self, destination: &Destination) -> Result<Self> {
        let mut draft = self.clone();
        let Some(first) = &self.first else {
            return Ok(draft);
        };
        let saved = (*destination == Destination::Permanent).then_some(&self.snapshot.saved);
        let written = saved.into_iter().chain(self.snapshot.clients.values());
        let written = written
            .map(|nodes| projected(nodes, &self.name))
            .collect::<Result<Vec<_>>>()?;
        for Patch { path, node, .. } in first.changes()? {
            let held = |root: &Option<Node>| !entries_at(root.as_ref(), &path).is_empty();
            if node.is_some() || !written.iter().any(held) {
                continue;
            }
            // A binding is one entry, and replaying it already needed its key mode.
            let missing = (2..path.len()).find(|&end| draft.live.find(&path[..end]).is_none());
            let Some(end) = missing else {
                continue;
            };
            let find = |root: &DraftNode| root.find(&path[..end - 1]).cloned();
            let (Some(parent), Some(source)) = (find(&draft.live), find(&first.live)) else {
                bail!("Missing draft entry");
            };
            // Keep its place among the entries that are still there.
            let earlier = source.children.iter().map(|child| key(&child.fields));
            let index = earlier
                .take_while(|part| *part != path[end - 1])
                .filter_map(|part| {
                    let mut siblings = parent.children.iter();
                    siblings.position(|child| key(&child.fields) == part)
                })
                .max()
                .map_or(0, |index| index + 1);
            draft.put_back(parent.id, index, first, &path[..end])?;
        }
        Ok(draft)
    }

    /// Insert the entry that `source` drafts at `path`.
    fn put_back(
        &mut self,
        parent: NodeId,
        index: usize,
        source: &Self,
        path: &[String],
    ) -> Result<()> {
        let entry = source.live.find(path).context("Missing draft entry")?;
        let change = self.stage_insert(parent, index, entry.node())?;
        self.apply(change, true).map(drop)
    }

    fn replay_binding(&mut self, parent: &[String], part: &str, node: Option<&Node>) -> Result<()> {
        let (_, args) = chord_path(part)?.context("Invalid binding path")?;
        let chord = parse_chord(args.first().context("Invalid binding path")?)?;
        let mode = self
            .live
            .find(parent)
            .with_context(|| format!("The key mode {:?} no longer exists", parent[1]))?;
        let (mode_id, end) = (mode.id, mode.children.len());
        let mut occupied = None;
        for entry in &mode.children {
            if is_chord_node(&entry.fields.name) && chord_set(&entry.fields)?.contains(&chord) {
                occupied = Some((entry.id, entry.fields.arguments.clone()));
            }
        }
        match (occupied, node) {
            (Some((id, arguments)), Some(node)) if arguments.len() == 1 => {
                // Keep the spelling that the fresh layers use.
                let node = Node {
                    arguments,
                    ..node.clone()
                };
                self.overwrite(id, node)
            },
            (_, Some(node)) => {
                let change = self.stage_insert(mode_id, end, node.clone())?;
                self.apply(change, true).map(drop)
            },
            (Some((id, arguments)), None) if arguments.len() == 1 => self.remove(id),
            (Some((id, mut arguments)), None) => {
                arguments.retain(|arg| !parse_chord(arg).is_ok_and(|other| other == chord));
                let indices = self.position(id)?;
                let entry = self.live.at_mut(&indices).context("Missing draft entry")?;
                entry.fields.arguments = arguments;
                Ok(())
            },
            (None, None) => Ok(()),
        }
    }

    fn overwrite(&mut self, id: NodeId, node: Node) -> Result<()> {
        let indices = self.position(id)?;
        let entry = self.live.at_mut(&indices).context("Missing draft entry")?;
        entry.replace(DraftNode::new(node));
        Ok(())
    }
}
