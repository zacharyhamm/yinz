//! Choose the edit for a draft and find every change it makes that the user did not draft.
//! A [`Commit`] can only be built by that comparison.

use super::*;

/// An edit that is ready to write once the user has approved what it replaces.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    edit: Edit,
    replaces: Vec<Replacement>,
}

impl Commit {
    /// Every value the edit changes in a written layer beyond what the user drafted.
    pub fn replaces(&self) -> &[Replacement] {
        &self.replaces
    }

    pub fn into_edit(self) -> Edit {
        self.edit
    }
}

#[derive(Debug)]
pub enum Pending {
    Ready(Commit),
    /// Only the host knows what the edit leaves behind.
    Preview(Preview),
}

#[derive(Debug)]
pub struct Preview {
    draft: Draft,
    edit: Edit,
}

impl Preview {
    /// The request that returns this edit's result without applying it.
    pub fn request(&self) -> Edit {
        Edit {
            preview: true,
            ..self.edit.clone()
        }
    }

    pub fn finish(self, result: &ConfigurationSnapshot) -> Result<Commit> {
        if result.revision != self.edit.revision {
            bail!("The preview belongs to a different configuration inspection");
        }
        self.draft.compare_layers(self.edit, Some(result))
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
    /// The edit changes the section's own values or the order of its entries. Entries with
    /// changed values have their own replacements.
    pub section: bool,
}

impl Draft {
    /// Prepare the write. A permanent commit of an unchanged section saves what the editor
    /// showed, so values that only the session holds are kept.
    pub fn commit(&self, destination: Destination) -> Result<Pending> {
        let draft = self.with_entries_around_removals(&destination)?;
        let mut edit = draft.smallest_edit(&destination)?;
        if edit.is_none()
            && destination == Destination::Permanent
            && self.setting().is_none()
            && self.first.as_deref().unwrap_or(self).changes()?.is_empty()
        {
            edit = self.shown_against_saved()?.smallest_edit(&destination)?;
        }
        let edit = edit.unwrap_or_else(|| Edit {
            revision: self.snapshot.revision.clone(),
            destination,
            patches: vec![],
            reset: vec![],
            preview: false,
        });
        // Another configuration file can override a permanent write. Resets and removals
        // uncover a lower layer or a default. The inspection shows none of these.
        if edit.destination == Destination::Permanent
            || !edit.reset.is_empty()
            || edit.patches.iter().any(|patch| patch.node.is_none())
        {
            return Ok(Pending::Preview(Preview { draft, edit }));
        }
        draft.compare_layers(edit, None).map(Pending::Ready)
    }

    /// Try the narrow edit first. If the layers differ too much for it, write only the drafted
    /// values anyway, and whole entries only where that is not possible either.
    /// [`Self::compare_layers`] then reports what that overwrites.
    fn smallest_edit(&self, destination: &Destination) -> Result<Option<Edit>> {
        self.edit(destination.clone()).or_else(|error| {
            [Scope::Drafted, Scope::Entry]
                .into_iter()
                .find_map(|scope| self.scoped_edit(destination.clone(), scope).ok())
                .ok_or(error)
        })
    }

    /// List exactly the values that the edit changes in each written layer and the user did not
    /// draft. `result` is the host's preview. Without one, every layer takes the patches.
    fn compare_layers(&self, edit: Edit, result: Option<&ConfigurationSnapshot>) -> Result<Commit> {
        let percent = self
            .setting()
            .is_some_and(|setting| setting.kind == "number");
        let project = |nodes: &[Node]| -> Result<Option<Node>> {
            let mut root = projected(nodes, &self.name)?;
            for value in root.iter_mut().flat_map(|root| &mut root.arguments) {
                // The host stores an opacity of 42 as `42%`.
                let digits = value.as_str().and_then(|text| text.strip_suffix('%'));
                if percent
                    && let Some(number) = digits.and_then(|digits| digits.parse::<i64>().ok())
                {
                    *value = number.into();
                }
            }
            Ok(root)
        };
        let first = self.first.as_deref().unwrap_or(self);
        let opened = project(effective(&self.shown, &self.client))?;
        let edited = first.current().as_ref().map(diff_node);
        let path = [self.name.clone()];
        let mut replaces = vec![];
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
                None => patched(observed.as_ref(), &edit.patches),
            };
            if self.sets_value() && layer == Layer::Saved && after != edited {
                bail!(
                    "Nothing was saved. Another configuration file sets {} and overrides the managed configuration file. Change the setting in that file.",
                    self.name
                );
            }
            let comparison = Comparison {
                draft: first,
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
            comparison.compare(&path, &values, &mut replaces);
        }
        Ok(Commit { edit, replaces })
    }

    /// The values of this client that a permanent commit of this draft does not save. Empty for
    /// a draft without changes, because that saves everything the editor showed.
    pub fn left_out(&self) -> Result<Vec<Replacement>> {
        let first = self.first.as_deref().unwrap_or(self);
        if self.setting().is_some() || first.resets.is_empty() && first.changes()?.is_empty() {
            return Ok(vec![]);
        }
        let destination = Destination::Permanent;
        let draft = self.with_entries_around_removals(&destination)?;
        // The commit itself reports an edit that cannot be saved.
        let Ok(edit) = draft.smallest_edit(&destination) else {
            return Ok(vec![]);
        };
        let (patches, resets) = edit
            .map(|edit| (edit.patches, edit.reset))
            .unwrap_or_default();
        let after = |nodes: &[Node]| -> Result<Option<Node>> {
            Ok(patched(projected(nodes, &self.name)?.as_ref(), &patches))
        };
        let session = after(effective(&self.snapshot, &self.client))?;
        let saved = after(&self.snapshot.saved)?;
        let comparison = Comparison {
            draft: first,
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

/// The projected section after the host applies these patches to it.
fn patched(root: Option<&Node>, patches: &[Patch]) -> Option<Node> {
    fn set(nodes: &mut Vec<Node>, path: &[String], depth: usize, node: Option<&Node>) {
        let wanted = part_identity(&path[..depth], &path[depth]);
        let matches = |node: &Node| identity(&path[..depth], node) == wanted;
        let found = nodes.iter().position(matches);
        if depth + 1 < path.len() {
            let index = found.unwrap_or_else(|| {
                nodes.push(empty_node(&path[depth]));
                nodes.len() - 1
            });
            return set(&mut nodes[index].children, path, depth + 1, node);
        }
        nodes.retain(|node| !matches(node));
        if let Some(node) = node {
            nodes.insert(found.unwrap_or(nodes.len()), node.clone());
        }
    }
    let mut nodes: Vec<_> = root.cloned().into_iter().collect();
    for patch in patches.iter().filter(|patch| !patch.path.is_empty()) {
        set(&mut nodes, &patch.path, 0, patch.node.as_ref());
    }
    nodes.first().map(diff_node)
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
        let replacement = |section| Replacement {
            layer: self.layer.clone(),
            path: path.to_vec(),
            current: values.observed.iter().map(|&node| node.clone()).collect(),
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
            let presence = found.len() == start
                && values.observed.len() != values.after.len()
                && !self.whole_drafted(path, values);
            if own || presence {
                found.insert(start, replacement(true));
            }
            return;
        }
        let binding = path.len() == 3 && holds_bindings(&path[..2]);
        if let ([observed], [after]) = (&values.observed[..], &values.after[..])
            && !binding
            && self.fields_drafted(path, values)
            && !self.reorders(path, values)
        {
            self.compare_children(path, values, found);
            // A repeated entry has no path of its own, so name the entry around it.
            if found.len() > start && [observed, after].into_iter().any(|node| repeats(node)) {
                found.truncate(start);
                found.push(replacement(false));
            }
        } else if !self.whole_drafted(path, values) {
            found.push(replacement(false));
        }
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
    /// removed or reset setting gets whatever lies below it.
    fn setting_drafted(&self, path: &[String], values: &Values<'_>) -> bool {
        same(path, &values.observed, &values.opened)
            || self.draft.sets_value() && same(path, &values.observed, &values.earlier)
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
        let replaced = self.draft.replaced_at(path);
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

fn repeats(node: &Node) -> bool {
    let mut seen = HashSet::new();
    !node.children.iter().all(|child| seen.insert(key(child)))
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
pub(super) fn holds_bindings(path: &[String]) -> bool {
    matches!(path, [root, mode] if root == "keybinds" && concrete_mode(mode))
}

#[derive(Eq, Hash, PartialEq)]
enum Identity {
    Chord(KeyWithModifier),
    Key(String),
}

fn identity(parent: &[String], node: &Node) -> Identity {
    part_identity(parent, &key(node))
}

fn part_identity(parent: &[String], part: &str) -> Identity {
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
pub(super) fn within(path: &[String], outer: &[String]) -> bool {
    outer.len() <= path.len()
        && (0..outer.len()).all(|index| {
            part_identity(&path[..index], &path[index])
                == part_identity(&outer[..index], &outer[index])
        })
}

/// Every entry at this path in a projected section.
pub(super) fn entries_at<'a>(root: Option<&'a Node>, path: &[String]) -> Vec<&'a Node> {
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
