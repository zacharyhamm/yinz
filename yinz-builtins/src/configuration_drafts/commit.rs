//! Choose the edit for a draft and find every change it makes that the user did not draft.
//! A [`Commit`] can only be built by that comparison.

use super::*;

/// An edit that is ready to write once the user has approved what it replaces.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    edit: Edit,
    replaces: Vec<Replacement>,
    overridden: Vec<Vec<String>>,
}

impl Commit {
    /// Every value the edit changes in a written layer beyond what the user drafted.
    pub fn replaces(&self) -> &[Replacement] {
        &self.replaces
    }

    /// The drafted entries that a save leaves as they are, because another configuration file
    /// sets them. A setting has none, because its commit is refused.
    pub fn overridden(&self) -> &[Vec<String>] {
        &self.overridden
    }

    pub fn into_edit(self) -> Edit {
        self.edit
    }
}

#[derive(Debug)]
pub enum Pending {
    Ready(Commit),
    /// Only the host knows what the edit leaves behind, or how it stores the drafted values.
    Preview(Preview),
}

/// A question to the host. Pass its answer to [`Self::finish`] or [`Self::refused`].
#[derive(Debug)]
pub struct Preview {
    draft: Draft,
    /// The draft that gives the edit. It is another one if an unchanged section is saved.
    source: Draft,
    edit: Edit,
    scope: Scope,
    /// What the edit leaves behind. Once this is known, the request asks for the host's own
    /// form of the draft.
    result: Option<ConfigurationSnapshot>,
}

impl Preview {
    /// A request that changes nothing.
    pub fn request(&self) -> Edit {
        let edit = match &self.result {
            None => self.edit.clone(),
            Some(_) => self.draft.form_request(),
        };
        Edit {
            preview: true,
            ..edit
        }
    }

    pub fn finish(mut self, reply: &ConfigurationSnapshot) -> Result<Pending> {
        if reply.revision != self.edit.revision {
            bail!("The preview belongs to a different configuration inspection");
        }
        if let Some(result) = &self.result {
            let clients = &reply.clients;
            let nodes = clients.get(&self.draft.client);
            let nodes = nodes.or_else(|| clients.values().next());
            let nodes = nodes.context("The preview is missing a client")?;
            let form = self.draft.project(nodes)?;
            let commit = self.draft.compare_layers(self.edit, Some(result), form)?;
            return Ok(Pending::Ready(commit));
        }
        // A respelled plugin URL cannot reconcile clients at the typed leaf path.
        if self.edit.destination == Destination::Permanent && self.draft.name == "load_plugins" {
            let saved = self.draft.project(&reply.saved)?;
            if self.edit.patches.iter().any(|patch| {
                patch.path.len() == 2
                    && patch.node.is_some()
                    && entries_at(saved.as_ref(), &patch.path).is_empty()
            }) {
                return self
                    .refused()?
                    .context("Cannot apply the saved plugin to this session");
            }
        }
        let commit = self.compare_typed(reply);
        // The host can respell a value or leave out a default, so what looks undrafted can be
        // the user's own edit.
        let plain = |it: &Commit| it.replaces.is_empty() && it.overridden.is_empty();
        if self.draft.has_other_form()? && !commit.as_ref().is_ok_and(plain) {
            self.result = Some(reply.clone());
            return Ok(Pending::Preview(self));
        }
        commit.map(Pending::Ready)
    }

    /// The host refused the request. `None` means that the draft cannot be written, for the
    /// reason that the host gave.
    pub fn refused(self) -> Result<Option<Pending>> {
        if let Some(result) = &self.result {
            // The edit itself was accepted.
            return self.compare_typed(result).map(Pending::Ready).map(Some);
        }
        // The host applies an edit to layers that the inspection does not show. One of them
        // can repeat an entry that the edit names.
        let destination = &self.edit.destination;
        for scope in self.scope.wider() {
            if let Ok(Some(edit)) = self.source.scoped_edit(destination.clone(), scope)
                && edit.patches != self.edit.patches
            {
                return Ok(Some(Pending::Preview(Self {
                    edit,
                    scope,
                    ..self
                })));
            }
        }
        Ok(None)
    }

    /// Compare with the drafted values as the user entered them.
    fn compare_typed(&self, result: &ConfigurationSnapshot) -> Result<Commit> {
        let form = self.draft.typed_form(result)?;
        let edit = self.edit.clone();
        self.draft.compare_layers(edit, Some(result), form)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Layer {
    Saved,
    Client(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Replacement {
    pub layer: Layer,
    pub path: Vec<String>,
    /// The layer's value before the edit. Empty if it is not set, longer than one if repeated.
    pub current: Vec<Node>,
    /// Effective values to show when a shortcut differs from the draft. Background plugins always
    /// have them, because a save can take in what the session changed or give the session back
    /// what it removed.
    pub effective: Option<Vec<Node>>,
    /// The edit changes the section's own values or the order of its entries. Entries with
    /// changed values have their own replacements.
    pub section: bool,
}

impl Draft {
    /// Prepare the write. A permanent commit of an unchanged section saves what the editor
    /// showed, so values that only the session holds are kept.
    pub fn commit(&self, destination: Destination) -> Result<Pending> {
        let draft = self.with_entries_around_removals(&destination)?;
        let mut source = draft.clone();
        let (mut scope, mut edit) = draft.smallest_edit(&destination)?;
        if edit.is_none()
            && destination == Destination::Permanent
            && self.setting().is_none()
            && !self.first().has_edits()
        {
            source = self.shown_against_saved()?;
            (scope, edit) = source.smallest_edit(&destination)?;
        }
        let edit = edit.unwrap_or_else(|| Edit {
            revision: self.snapshot.revision.clone(),
            destination,
            patches: vec![],
            reset: vec![],
            preview: false,
        });
        // Only the host knows how another configuration file, a lower layer or its own spelling
        // changes the result. A setting that replaces the value on screen needs no such answer.
        if edit.destination == Destination::Session && self.sets_value() {
            let form = draft.current();
            let commit = draft.compare_layers(edit.clone(), None, form)?;
            if commit.replaces.is_empty() {
                return Ok(Pending::Ready(commit));
            }
        }
        Ok(Pending::Preview(Preview {
            draft,
            source,
            edit,
            scope,
            result: None,
        }))
    }

    /// Try the narrow edit first. If the layers differ too much for it, write only the drafted
    /// values anyway, then whole entries, and the whole section only where nothing else is
    /// possible. [`Self::compare_layers`] then reports what that overwrites.
    fn smallest_edit(&self, destination: &Destination) -> Result<(Scope, Option<Edit>)> {
        let mut refusal = match self.edit(destination.clone()) {
            Ok(edit) => return Ok((Scope::Narrow, edit)),
            Err(error) => error,
        };
        for scope in Scope::Narrow.wider() {
            match self.scoped_edit(destination.clone(), scope) {
                Ok(edit) => return Ok((scope, edit)),
                // A whole section has no layers to conflict with, so this is the real reason.
                Err(error) if self.resets.is_empty() => refusal = error,
                Err(_) => {},
            }
        }
        match self.reset_advice(destination) {
            Some(advice) => Err(refusal).context(advice),
            None => Err(refusal),
        }
    }

    /// Name the entry to reset instead of one that has no edit of its own.
    fn reset_advice(&self, destination: &Destination) -> Option<String> {
        if !self.first().changes().ok()?.is_empty() {
            return None;
        }
        let path = self.resets.first()?;
        for end in (self.full_path.len()..path.len()).rev() {
            let reset = self.reset_only(self.opened(&path[..end])?.id).ok()?;
            if reset.edit(destination.clone()).is_ok() {
                let (parent, entry) = (&path[end - 1], path.last()?);
                return Some(format!(
                    "Reset {parent} instead. {entry} cannot be reset on its own."
                ));
            }
        }
        None
    }

    pub(super) fn first(&self) -> &Self {
        self.first.as_deref().unwrap_or(self)
    }

    /// Whether the host can store this draft in another form than the user entered it, and can
    /// show that form. Only a session edit does, because no other file overrides it.
    fn has_other_form(&self) -> Result<bool> {
        Ok(!self.permanent_only()
            && !self.snapshot.clients.is_empty()
            && (self.sets_value() || !self.first().changes()?.is_empty()))
    }

    /// An edit that gives every client exactly what this draft makes of the section.
    fn form_request(&self) -> Edit {
        Edit {
            revision: self.snapshot.revision.clone(),
            destination: Destination::Session,
            patches: vec![Patch {
                path: self.full_path.clone(),
                node: self.first().current(),
                reset: false,
            }],
            reset: vec![],
            preview: true,
        }
    }

    /// The drafted section as the user entered it. `result` is what the edit leaves behind.
    fn typed_form(&self, result: &ConfigurationSnapshot) -> Result<Option<Node>> {
        let first = self.first();
        let mut form = first.current().as_ref().map(diff_node);
        if !self.permanent_only() {
            return Ok(form);
        }
        // The session cannot show the host's form of these values. A file that overrides a
        // drafted value keeps its own, so a value that changes there is the drafted one.
        let before = self.project(&self.snapshot.saved)?;
        let after = self.project(&result.saved)?;
        if self.setting().is_some() {
            let stored = self.sets_value() && after.is_some() && before != after;
            return Ok(if stored { after } else { form });
        }
        let opened = diff_node(&first.opening.node());
        if let (Some(form), Some(after)) = (&mut form, &after) {
            respell(form, Some(&opened), before.as_ref(), after);
        }
        // The host leaves out an empty section.
        Ok(form.filter(|form| !form.children.is_empty() || after.is_some()))
    }

    /// List exactly the values that the edit changes in each written layer and the user did not
    /// draft. `result` is the host's preview. Without one, every layer takes the edited value.
    /// `edited` is the setting or section with the user's edits.
    fn compare_layers(
        &self,
        edit: Edit,
        result: Option<&ConfigurationSnapshot>,
        edited: Option<Node>,
    ) -> Result<Commit> {
        let project = |nodes: &[Node]| self.project(nodes);
        let opened = project(effective(&self.shown, &self.client))?;
        let (mut replaces, mut overridden) = (vec![], vec![]);
        let saved = (edit.destination == Destination::Permanent).then_some(Layer::Saved);
        let clients = self.snapshot.clients.keys().cloned().map(Layer::Client);
        for layer in saved.into_iter().chain(clients) {
            let observed = project(layer.nodes(&self.snapshot).unwrap_or_default())?;
            let earlier = project(layer.nodes(&self.shown).unwrap_or_default())?;
            let after = match result {
                Some(result) => project(
                    layer
                        .nodes(result)
                        .context("The preview is missing a client")?,
                )?,
                None => edited.clone(),
            };
            let decided = self.sets_value() || self.unset && self.setting().is_some();
            if decided && layer == Layer::Saved && after != edited {
                bail!(
                    "Nothing was saved. Another configuration file sets {} and overrides the managed configuration file. Change the setting in that file.",
                    self.name
                );
            }
            if layer == Layer::Saved && self.setting().is_none() {
                let drafted = self.first().changes()?.into_iter().map(|patch| patch.path);
                overridden.extend(drafted.filter(|path| {
                    let [old, new, drafted] =
                        [&observed, &after, &edited].map(|root| entries_at(root.as_ref(), path));
                    same(path, &old, &new) && !same(path, &new, &drafted)
                }));
            }
            let comparison = Comparison {
                draft: self,
                resets: &edit.reset,
                layer,
            };
            let values = Values {
                observed: observed.iter().collect(),
                after: after.iter().collect(),
                opened: opened.iter().collect(),
                edited: edited.iter().collect(),
                earlier: earlier.iter().collect(),
            };
            comparison.compare(&self.full_path, &values, &mut replaces);
        }
        Ok(Commit {
            edit,
            replaces,
            overridden,
        })
    }

    /// The values of this client that a permanent commit of this draft does not save. Empty for
    /// a draft without changes, because that saves everything the editor showed.
    pub fn left_out(&self) -> Result<Vec<Replacement>> {
        let first = self.first();
        if self.setting().is_some() || first.resets.is_empty() && first.changes()?.is_empty() {
            return Ok(vec![]);
        }
        let destination = Destination::Permanent;
        let draft = self.with_entries_around_removals(&destination)?;
        // The commit itself reports an edit that cannot be saved.
        let Ok((_, edit)) = draft.smallest_edit(&destination) else {
            return Ok(vec![]);
        };
        let (patches, resets) = edit
            .map(|edit| (edit.patches, edit.reset))
            .unwrap_or_default();
        let after = |nodes: &[Node]| -> Result<Option<Node>> {
            Ok(patched(self.project(nodes)?.as_ref(), &patches))
        };
        let session = after(effective(&self.snapshot, &self.client))?;
        let saved = after(&self.snapshot.saved)?;
        let comparison = Comparison {
            draft: self,
            resets: &[],
            layer: Layer::Client(self.client.clone()),
        };
        // Nothing counts as drafted here, so this finds every difference.
        let values = Values {
            observed: session.iter().collect(),
            after: saved.iter().collect(),
            ..Values::default()
        };
        let mut found = vec![];
        comparison.compare(std::slice::from_ref(&self.name), &values, &mut found);
        found.retain(|value| !resets.iter().any(|reset| within(&value.path, reset)));
        Ok(found)
    }

    /// Whether the entry at this path, or an entry around it, took another entry's place.
    fn replaced_at(&self, path: &[String]) -> bool {
        (1..=path.len()).any(|end| {
            let entry = self.live.find(&path[..end]);
            entry.is_none_or(|entry| self.replaced.contains(&entry.id))
        })
    }
}

/// Give each value in `typed` that the user drafted, and that the edit changes, the form that the
/// host stores. Other values stay, so that a lost one is still found.
fn respell(typed: &mut Node, opened: Option<&Node>, before: Option<&Node>, after: &Node) {
    let none = empty_node("");
    let [was, old] = [opened, before].map(|node| node.unwrap_or(&none));
    if typed.arguments != was.arguments && old.arguments != after.arguments {
        typed.arguments.clone_from(&after.arguments);
    }
    for (name, value) in &mut typed.properties {
        let [was, old, new] = [was, old, after].map(|node| node.properties.get(name));
        if let Some(new) = new
            && was != Some(value)
            && old != Some(new)
        {
            value.clone_from(new);
        }
    }
    typed.children.retain_mut(|child| {
        let part = key(child);
        let [was, old, new] = [was, old, after].map(|node| {
            let mut found = node.children.iter().filter(|other| key(other) == part);
            found.next().filter(|_| found.next().is_none())
        });
        match new {
            Some(new) => respell(child, was, old, new),
            // The host leaves out a block that the user emptied.
            None if was != Some(child) => return *child != empty_node(&part),
            None => {},
        }
        true
    });
}

/// Give the entry at `path` this value. `nodes` are the entries at `depth` of that path.
fn set_entry(nodes: &mut Vec<Node>, path: &[String], depth: usize, node: Option<&Node>) {
    let wanted = part_identity(&path[..depth], &path[depth]);
    let matches = |node: &Node| identity(&path[..depth], node) == wanted;
    let found = nodes.iter().position(matches);
    if depth + 1 < path.len() {
        let index = found.unwrap_or_else(|| {
            nodes.push(empty_node(&path[depth]));
            nodes.len() - 1
        });
        return set_entry(&mut nodes[index].children, path, depth + 1, node);
    }
    nodes.retain(|node| !matches(node));
    if let Some(node) = node {
        nodes.insert(found.unwrap_or(nodes.len()), node.clone());
    }
}

/// The projected section after the host applies these patches to it.
fn patched(root: Option<&Node>, patches: &[Patch]) -> Option<Node> {
    let mut nodes: Vec<_> = root.cloned().into_iter().collect();
    for patch in patches.iter().filter(|patch| !patch.path.is_empty()) {
        set_entry(&mut nodes, &patch.path, 0, patch.node.as_ref());
    }
    nodes.first().map(diff_node)
}

/// Add a patch for one more entry to an edit. A patch around that entry takes the change in.
pub(crate) fn add_patch(edit: &mut Edit, patch: Patch) {
    let mut patches = edit.patches.iter_mut();
    let Some(around) = patches.find(|around| within(&patch.path, &around.path)) else {
        return edit.patches.push(patch);
    };
    let mut nodes: Vec<_> = around.node.take().into_iter().collect();
    let depth = around.path.len() - 1;
    if !nodes.is_empty() || patch.node.is_some() {
        set_entry(&mut nodes, &patch.path, depth, patch.node.as_ref());
    }
    around.node = nodes.pop();
}

impl Layer {
    fn nodes<'a>(&self, snapshot: &'a ConfigurationSnapshot) -> Option<&'a [Node]> {
        match self {
            Self::Saved => Some(&snapshot.saved),
            Self::Client(id) => snapshot.clients.get(id).map(Vec::as_slice),
        }
    }
}

/// The entries at one path. A repeated entry counts as one value.
#[derive(Default)]
struct Values<'a> {
    /// The written layer before and after the edit.
    observed: Vec<&'a Node>,
    after: Vec<&'a Node>,
    /// The section before and after the user's own edits.
    opened: Vec<&'a Node>,
    edited: Vec<&'a Node>,
    /// The written layer when the editor opened. Differs from `observed` after a reload.
    earlier: Vec<&'a Node>,
}

impl<'a> Values<'a> {
    fn sides(&self) -> [&Vec<&'a Node>; 5] {
        [
            &self.observed,
            &self.after,
            &self.opened,
            &self.edited,
            &self.earlier,
        ]
    }

    fn sides_mut(&mut self) -> [&mut Vec<&'a Node>; 5] {
        [
            &mut self.observed,
            &mut self.after,
            &mut self.opened,
            &mut self.edited,
            &mut self.earlier,
        ]
    }

    /// The entries below, in the order in which the layer and then the result name them.
    fn children(&self, path: &[String]) -> Vec<(&'a Node, Self)> {
        let mut indices = HashMap::<Identity, usize>::new();
        let mut children = Vec::<(&Node, Self)>::new();
        for (side, nodes) in self.sides().into_iter().enumerate() {
            for &node in nodes {
                for child in &node.children {
                    let index = *indices.entry(identity(path, child)).or_insert_with(|| {
                        children.push((child, Self::default()));
                        children.len() - 1
                    });
                    children[index].1.sides_mut()[side].push(child);
                }
            }
        }
        children
    }

    /// The order of the entries below. A number tells repeated entries apart.
    fn orders(&self) -> [HashMap<(String, usize), usize>; 5] {
        self.sides().map(|nodes| {
            let mut seen = HashMap::<String, usize>::new();
            let children = nodes.iter().flat_map(|node| &node.children).enumerate();
            children
                .map(|(index, child)| {
                    let name = key(child);
                    let count = seen.entry(name.clone()).or_default();
                    *count += 1;
                    ((name, *count), index)
                })
                .collect()
        })
    }
}

/// Finds the changes to one layer that the user did not draft.
struct Comparison<'a> {
    /// Holds the user's own edits.
    draft: &'a Draft,
    resets: &'a [Vec<String>],
    layer: Layer,
}

impl Comparison<'_> {
    fn compare(&self, path: &[String], values: &Values<'_>, found: &mut Vec<Replacement>) {
        if same(path, &values.observed, &values.after) {
            return;
        }
        let binding = path.len() == 3 && holds_bindings(&path[..2]);
        let replacement = |section| Replacement {
            layer: self.layer.clone(),
            path: path.to_vec(),
            current: values.observed.iter().map(|&node| node.clone()).collect(),
            effective: (self.draft.name == "load_plugins"
                || binding && !same(path, &values.after, &values.edited))
            .then(|| values.after.iter().map(|&node| node.clone()).collect()),
            section,
        };
        if self.draft.setting().is_some() {
            if !self.setting_drafted(path, values) {
                found.push(replacement(false));
            }
            return;
        }
        let start = found.len();
        if path.len() == 1 || holds_bindings(path) {
            self.compare_children(path, values, found);
            let own = !self.fields_drafted(path, values) || self.reorders(path, values);
            // Nothing below names a section that only appears or disappears.
            let presence = !groups_entries(path)
                && found.len() == start
                && values.observed.len() != values.after.len()
                && !self.whole_drafted(path, values);
            if own || presence {
                found.insert(start, replacement(true));
            }
            return;
        }
        if binding
            && values.opened.is_empty()
            && values.observed.is_empty()
            && let ([after], [edited]) = (&values.after[..], &values.edited[..])
            && after.children != edited.children
            && self.same_unnamed_messages(path, after, edited)
        {
            return;
        }
        if values.observed.len() == 1
            && values.after.len() == 1
            && !binding
            && self.fields_drafted(path, values)
            && !self.reorders(path, values)
        {
            self.compare_children(path, values, found);
        } else if !self.whole_drafted(path, values) {
            found.push(replacement(false));
        }
    }

    // Each parse assigns a fresh name to an unnamed message. A preexisting saved
    // binding could supply an explicit name through a later file, so never mask it.
    fn same_unnamed_messages(&self, path: &[String], after: &Node, edited: &Node) -> bool {
        if !edited
            .children
            .iter()
            .any(|a| matches!(a.name.as_str(), "MessagePlugin" | "MessagePluginId"))
        {
            return false;
        }
        let Ok(saved) = self.draft.project(&self.draft.snapshot.saved) else {
            return false;
        };
        if !entries_at(saved.as_ref(), path).is_empty() {
            return false;
        }
        let typed = self.draft.first().current().as_ref().map(diff_node);
        let entries = entries_at(typed.as_ref(), path);
        let [binding] = &entries[..] else {
            return false;
        };
        let mut form = edited.clone();
        for ((action, actual), input) in form
            .children
            .iter_mut()
            .zip(&after.children)
            .zip(&binding.children)
        {
            if (input.name == "MessagePluginId"
                || input.name == "MessagePlugin" && input.arguments.is_empty())
                && !input.children.iter().any(|child| child.name == "name")
                && let Some(name) = action
                    .children
                    .iter_mut()
                    .find(|child| child.name == "name")
                && let Some(stored) = actual.children.iter().find(|child| child.name == "name")
            {
                name.arguments.clone_from(&stored.arguments);
            }
        }
        same(path, &[after], &[&form])
    }

    fn compare_children(&self, path: &[String], values: &Values<'_>, found: &mut Vec<Replacement>) {
        for (child, values) in values.children(path) {
            self.compare(&[path, &[key(child)]].concat(), &values, found);
        }
    }

    fn reset_at(&self, path: &[String]) -> bool {
        self.resets.iter().any(|reset| within(path, reset))
    }

    /// A submitted value is the whole setting, so only a newer value is unknown to the user. A
    /// removed or reset setting gets whatever lies below it. Where the session has no say, the
    /// value that the user saw is the layer's own.
    fn setting_drafted(&self, path: &[String], values: &Values<'_>) -> bool {
        same(path, &values.observed, &values.opened)
            || (self.draft.sets_value() || self.draft.permanent_only())
                && same(path, &values.observed, &values.earlier)
    }

    /// Whether the layer goes from what the editor showed to exactly what the user made of it.
    /// A reset entry gets whatever lies below it.
    fn whole_drafted(&self, path: &[String], values: &Values<'_>) -> bool {
        same(path, &values.observed, &values.opened)
            && (self.reset_at(path)
                || !same(path, &values.opened, &values.edited)
                    && same(path, &values.after, &values.edited))
    }

    /// Whether the user edited each argument and property that changes on this entry, and the
    /// layer gets exactly the edited value. The layer may have held another value there since
    /// the editor opened, unless the user put a different entry in this place.
    fn fields_drafted(&self, path: &[String], values: &Values<'_>) -> bool {
        let reset = self.reset_at(path);
        let replaced = self.draft.first().replaced_at(path);
        let none = empty_node("");
        let [observed, after, opened, edited, earlier] =
            values.sides().map(|nodes| *nodes.first().unwrap_or(&&none));
        let drafted = |sides: [Option<&Value>; 5]| {
            let [observed, after, opened, edited, earlier] = sides;
            observed == after
                || reset && observed == opened
                || opened != edited
                    && after == edited
                    && (observed == opened || !replaced && observed == earlier)
        };
        let nodes = [observed, after, opened, edited, earlier];
        let mut names = observed.properties.keys().chain(after.properties.keys());
        if !names.all(|name| drafted(nodes.map(|node| node.properties.get(name)))) {
            return false;
        }
        let arguments = nodes.map(|node| &node.arguments);
        let length = observed.arguments.len();
        if arguments.iter().all(|arguments| arguments.len() == length) {
            return (0..length).all(|index| drafted(arguments.map(|all| all.get(index))));
        }
        // Adding or removing an argument moves the others.
        let [observed, after, opened, edited, earlier] = arguments;
        observed == after
            || reset && observed == opened
            || opened != edited
                && after == edited
                && (observed == opened
                    || !replaced && observed == earlier && carried_values(opened, edited, observed))
    }

    /// Whether the edit moves entries that the layer keeps, other than as the user moved them.
    fn reorders(&self, path: &[String], values: &Values<'_>) -> bool {
        if !ordered(path) {
            return false;
        }
        let reset = self.reset_at(path);
        let [observed, after, opened, edited, _] = values.orders();
        let mut kept: Vec<_> = observed
            .iter()
            .filter(|(name, _)| after.contains_key(*name))
            .collect();
        kept.sort_unstable_by_key(|(_, index)| **index);
        let before = |order: &HashMap<_, usize>, a, b| {
            let (a, b) = (order.get(a)?, order.get(b)?);
            Some(a < b)
        };
        kept.iter().enumerate().any(|(index, (a, _))| {
            kept[index + 1..].iter().any(|(b, _)| {
                before(&after, a, b) == Some(false)
                    && !(before(&opened, a, b) == Some(true)
                        && (reset || before(&edited, a, b) == Some(false)))
            })
        })
    }
}

pub(super) fn same(path: &[String], left: &[&Node], right: &[&Node]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    match path {
        // The path already names the chord, which layers can spell differently.
        [parent @ .., _] if holds_bindings(parent) => {
            let value = |node: &Node| (node.name.clone(), node.properties.clone());
            let mut pairs = left.iter().zip(right);
            pairs.all(|(a, b)| value(a) == value(b) && a.children == b.children)
        },
        [root, _] if root == "load_plugins" => same_entries(left.iter().copied(), right.to_vec()),
        _ => left == right,
    }
}

/// Whether this path names a key mode whose entries each bind one chord.
pub(crate) fn holds_bindings(path: &[String]) -> bool {
    matches!(path, [root, mode] if root == "keybinds" && concrete_mode(mode))
}

/// What tells an entry from its siblings.
#[derive(Clone, Eq, Hash, PartialEq)]
pub(super) enum Identity {
    Chord(KeyWithModifier),
    Key(String),
}

fn identity(parent: &[String], node: &Node) -> Identity {
    part_identity(parent, &key(node))
}

pub(super) fn part_identity(parent: &[String], part: &str) -> Identity {
    if holds_bindings(parent)
        && let Ok(Some((_, args))) = chord_path(part)
        && let [arg] = &args[..]
        && let Ok(chord) = parse_chord(arg)
    {
        return Identity::Chord(chord);
    }
    Identity::Key(part.to_owned())
}

/// Whether `path` names the entry at `outer` or one inside it.
pub(crate) fn within(path: &[String], outer: &[String]) -> bool {
    outer.len() <= path.len()
        && (0..outer.len()).all(|index| {
            part_identity(&path[..index], &path[index])
                == part_identity(&outer[..index], &outer[index])
        })
}

/// Every entry at this path in a projected section.
pub(crate) fn entries_at<'a>(root: Option<&'a Node>, path: &[String]) -> Vec<&'a Node> {
    let mut found: Vec<_> = root
        .into_iter()
        .filter(|root| path.first() == Some(&root.name))
        .collect();
    for (depth, part) in path.iter().enumerate().skip(1) {
        let parent = &path[..depth];
        let wanted = part_identity(parent, part);
        found = found
            .into_iter()
            .flat_map(|node| &node.children)
            .filter(|child| identity(parent, child) == wanted)
            .collect();
    }
    found
}

#[cfg(test)]
#[path = "../unit/configuration_commits.rs"]
mod tests;
