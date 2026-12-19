//! Choose the edit for a draft and find the values it replaces that the user was not shown.
//! A [`Commit`] can only be built by that comparison.

use super::*;

/// An edit that is ready to write once the user has approved what it replaces.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    edit: Edit,
    replaces: Vec<Replacement>,
}

impl Commit {
    /// Every value the edit changes in another layer, other than the one the user saw.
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

    /// Try the narrow edit first. If the layers differ too much for it, replace whole entries.
    /// [`Self::compare_layers`] then reports what that overwrites.
    fn smallest_edit(&self, destination: &Destination) -> Result<Option<Edit>> {
        self.edit(destination.clone()).or_else(|error| {
            self.scoped_edit(destination.clone(), true)
                .map_err(|_| error)
        })
    }

    /// List exactly the values that the edit changes and the user was not shown. Without a
    /// preview, every layer gets the patched values.
    fn compare_layers(&self, edit: Edit, result: Option<&ConfigurationSnapshot>) -> Result<Commit> {
        let project = |nodes: &[Node]| projected(nodes, &self.name);
        let shown = project(effective(&self.shown, &self.client))?;
        let first = self.first.as_deref().unwrap_or(self);
        let mut comparison = Comparison {
            draft: self,
            opened: diff_node(&first.opening.node()),
            edited: diff_node(&first.live.node()),
            drafted: diff_node(&self.live.node()),
            layer: Layer::Saved,
            replaces: vec![],
        };
        let saved = (edit.destination == Destination::Permanent).then_some(Layer::Saved);
        let clients = self.snapshot.clients.keys().cloned().map(Layer::Client);
        for layer in saved.into_iter().chain(clients) {
            let observed = project(layer.nodes(&self.snapshot).unwrap_or_default())?;
            let earlier = project(layer.nodes(&self.shown).unwrap_or_default())?;
            let after = result
                .map(|result| {
                    project(
                        layer
                            .nodes(result)
                            .context("The preview is missing a client")?,
                    )
                })
                .transpose()?;
            comparison.layer = layer;
            let patches = edit.patches.iter();
            let targets = patches
                // The submitted value is the whole setting, so there is nothing else to show.
                .filter(|patch| self.setting().is_none() || patch.node.is_none())
                .map(|patch| (&patch.path, patch.node.as_ref()))
                .chain(edit.reset.iter().map(|path| (path, None)));
            for (path, node) in targets {
                let values = Values {
                    observed: entries_at(observed.as_ref(), path),
                    after: match &after {
                        Some(after) => entries_at(after.as_ref(), path),
                        None => node.into_iter().collect(),
                    },
                    shown: entries_at(shown.as_ref(), path),
                    earlier: entries_at(earlier.as_ref(), path),
                };
                comparison.compare(path.clone(), &values);
            }
        }
        let replaces = comparison.replaces;
        Ok(Commit { edit, replaces })
    }

    /// Whether the entry at this path, or an entry around it, took another entry's place.
    fn replaced_at(&self, path: &[String]) -> bool {
        (1..=path.len()).any(|end| {
            let entry = self.live.find(&path[..end]);
            entry.is_none_or(|entry| self.replaced.contains(&entry.id))
        })
    }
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
    observed: Vec<&'a Node>,
    after: Vec<&'a Node>,
    /// What the editor showed when it opened.
    shown: Vec<&'a Node>,
    /// This layer when the editor opened. Differs from `observed` after a reload.
    earlier: Vec<&'a Node>,
}

impl<'a> Values<'a> {
    fn sides(&self) -> [&Vec<&'a Node>; 4] {
        [&self.observed, &self.after, &self.shown, &self.earlier]
    }

    fn sides_mut(&mut self) -> [&mut Vec<&'a Node>; 4] {
        [
            &mut self.observed,
            &mut self.after,
            &mut self.shown,
            &mut self.earlier,
        ]
    }
}

struct Comparison<'a> {
    draft: &'a Draft,
    /// The section before and after the user's own edits.
    opened: Node,
    edited: Node,
    /// The section to write. After a reload it also holds newer values.
    drafted: Node,
    layer: Layer,
    replaces: Vec<Replacement>,
}

impl Comparison<'_> {
    fn compare(&mut self, path: Vec<String>, values: &Values<'_>) {
        if same(&path, &values.observed, &values.after) {
            return;
        }
        let section = match path.len() {
            1 => self.draft.setting().is_none(),
            _ => holds_bindings(&path),
        };
        let replacement = |path, section| Replacement {
            layer: self.layer.clone(),
            path,
            current: values.observed.iter().map(|&node| node.clone()).collect(),
            section,
        };
        if !section {
            if !same(&path, &values.observed, &values.shown) && !self.field_edit(&path, values) {
                let replacement = replacement(path, false);
                self.replaces.push(replacement);
            }
            return;
        }
        let fields = |nodes: &[&Node]| {
            let node = nodes.first();
            node.map(|node| (node.arguments.clone(), node.properties.clone()))
                .unwrap_or_default()
        };
        let old = fields(&values.observed);
        if old != fields(&values.after) && old != fields(&values.shown)
            || ordered(&path) && reorders(values)
        {
            let replacement = replacement(path.clone(), true);
            self.replaces.push(replacement);
        }
        let mut names = vec![];
        let mut children = HashMap::<Identity, Values<'_>>::new();
        for (side, nodes) in values.sides().into_iter().enumerate() {
            for child in nodes.iter().flat_map(|node| &node.children) {
                let entry = children.entry(identity(&path, child)).or_insert_with(|| {
                    names.push(child);
                    Values::default()
                });
                entry.sides_mut()[side].push(child);
            }
        }
        for child in names {
            if let Some(values) = children.get(&identity(&path, child)) {
                self.compare([path.as_slice(), &[key(child)]].concat(), values);
            }
        }
    }

    /// Whether this layer differs from the opened entry only in fields that the user edited,
    /// and gets exactly the edited values.
    fn field_edit(&self, path: &[String], values: &Values<'_>) -> bool {
        let draft = self.draft;
        let same_entry = draft
            .opening
            .find(path)
            .zip(draft.live.find(path))
            .is_some_and(|(before, after)| before.id == after.id);
        let [opened, edited, after] = [&self.opened, &self.edited, &self.drafted]
            .map(|section| entries_at(Some(section), path));
        let ([opened], [edited], [after], [observed]) =
            (&opened[..], &edited[..], &after[..], &values.observed[..])
        else {
            return false;
        };
        same_entry
            && !draft.replaced_at(path)
            && carried_matches(&without_edits(opened, edited, after), after, observed)
            && same(path, &values.after, &[after])
            && same(path, &values.observed, &values.earlier)
    }
}

/// The entry to write, but with the opened value wherever it holds the user's version. Only
/// values that the user edited then differ from the entry to write.
fn without_edits(opened: &Node, edited: &Node, after: &Node) -> Node {
    let mut node = after.clone();
    if after.arguments == edited.arguments {
        node.arguments.clone_from(&opened.arguments);
    }
    if after.children == edited.children {
        node.children.clone_from(&opened.children);
    }
    for name in opened.properties.keys().chain(edited.properties.keys()) {
        if after.properties.get(name) == edited.properties.get(name) {
            match opened.properties.get(name) {
                Some(value) => node.properties.insert(name.clone(), value.clone()),
                None => node.properties.remove(name),
            };
        }
    }
    node
}

/// Whether the edit moves entries that the layer keeps, unless the editor showed their order.
fn reorders(values: &Values<'_>) -> bool {
    let keys = |nodes: &[&Node]| -> Vec<String> {
        nodes
            .iter()
            .flat_map(|node| &node.children)
            .map(key)
            .collect()
    };
    let (old, new) = (keys(&values.observed), keys(&values.after));
    if old == new || old == keys(&values.shown) {
        return false;
    }
    let sorted = |keys: &[String]| {
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        keys
    };
    let once = |keys: &[String], name: &String| keys.iter().filter(|key| *key == name).count() == 1;
    let kept = |keys: &[String]| -> Vec<String> {
        let keys = keys.iter();
        keys.filter(|name| once(&old, name) && once(&new, name))
            .cloned()
            .collect()
    };
    sorted(&old) == sorted(&new) || kept(&old) != kept(&new)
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
