//! Drafts for one section of a configuration inspection. The editor owns application and storage.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::atomic::{AtomicU64, Ordering},
};

use serde_json::Value;
use yinz_errors::prelude::*;
use yinz_plugin_sdk::types::{
    configuration::{ConfigurationSetting, ConfigurationSnapshot, Destination, Edit, Node, Patch},
    data::{InputMode, KeyWithModifier},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct NodeId(u64);

#[derive(Clone, Debug)]
pub struct DraftNode {
    id: NodeId,
    fields: Node,
    children: Vec<Self>,
}

impl DraftNode {
    fn new(mut fields: Node) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let children = std::mem::take(&mut fields.children);
        Self {
            id: NodeId(NEXT_ID.fetch_add(1, Ordering::Relaxed)),
            fields,
            children: children.into_iter().map(Self::new).collect(),
        }
    }

    pub fn id(&self) -> NodeId {
        self.id
    }

    pub fn children(&self) -> &[Self] {
        &self.children
    }

    pub fn node(&self) -> Node {
        Node {
            children: self.children.iter().map(Self::node).collect(),
            ..self.fields.clone()
        }
    }

    fn replace(&mut self, mut replacement: Self) {
        replacement.id = self.id;
        if self
            .children
            .iter()
            .map(Self::node)
            .eq(replacement.children.iter().map(Self::node))
        {
            replacement.children = std::mem::take(&mut self.children);
        }
        *self = replacement;
    }

    fn position(&self, id: NodeId, indices: &mut Vec<usize>) -> bool {
        if self.id == id {
            return true;
        }
        for (index, child) in self.children.iter().enumerate() {
            indices.push(index);
            if child.position(id, indices) {
                return true;
            }
            indices.pop();
        }
        false
    }

    fn at(&self, indices: &[usize]) -> Option<&Self> {
        indices
            .iter()
            .try_fold(self, |node, &i| node.children.get(i))
    }

    fn at_mut(&mut self, indices: &[usize]) -> Option<&mut Self> {
        indices
            .iter()
            .try_fold(self, |node, &i| node.children.get_mut(i))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Placement {
    Insert(NodeId, usize),
    Replace(NodeId),
}

#[derive(Debug, PartialEq)]
pub struct PendingChange {
    placement: Placement,
    node: Node,
    target: Option<Node>,
    collisions: Vec<(NodeId, Node)>,
}

impl PendingChange {
    pub fn collisions(&self) -> &[(NodeId, Node)] {
        &self.collisions
    }
}

pub enum Scalar<'a> {
    Boolean,
    Text,
    Choice(&'a [String]),
    Integer {
        minimum: Option<u64>,
        maximum: Option<u64>,
    },
}

impl Scalar<'_> {
    pub fn parse(&self, input: &str) -> Result<Value> {
        match self {
            Self::Boolean => match input {
                "Enabled" | "true" => Ok(Value::Bool(true)),
                "Disabled" | "false" => Ok(Value::Bool(false)),
                _ => bail!("Expected a boolean choice"),
            },
            Self::Text => Ok(Value::from(input)),
            Self::Choice(choices) if choices.iter().any(|choice| choice == input) => {
                Ok(Value::from(input))
            },
            Self::Choice(_) => bail!("Choose a catalog value"),
            Self::Integer { minimum, maximum } => {
                const SAFE_INTEGER: i64 = 9_007_199_254_740_991;
                let digits = input.strip_prefix('-').unwrap_or(input);
                if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    bail!("Enter a whole number in range");
                }
                let value: i64 = input.parse().context("Enter a whole number in range")?;
                if !(-SAFE_INTEGER..=SAFE_INTEGER).contains(&value)
                    || minimum.is_some_and(|min| i128::from(value) < i128::from(min))
                    || maximum.is_some_and(|max| i128::from(value) > i128::from(max))
                {
                    bail!("Enter a whole number in range");
                }
                Ok(Value::from(value))
            },
        }
    }
}

pub struct Draft<'a> {
    snapshot: &'a ConfigurationSnapshot,
    client: &'a str,
    name: &'a str,
    setting: Option<&'a ConfigurationSetting>,
    original: Option<&'a Node>,
    opening: DraftNode,
    live: DraftNode,
    explicit: BTreeSet<NodeId>,
    resets: BTreeSet<NodeId>,
    unset: bool,
}

impl<'a> Draft<'a> {
    pub fn open(
        snapshot: &'a ConfigurationSnapshot,
        client: &'a str,
        name: &'a str,
    ) -> Result<Self> {
        let setting = snapshot.catalog.iter().find(|setting| setting.name == name);
        if setting.is_none() && !snapshot.sections.iter().any(|section| section == name) {
            bail!("Configuration section {name:?} is outside the palette's editing scope");
        }
        let original = root(effective(snapshot, client), name)?;
        let live = DraftNode::new(original.cloned().unwrap_or_else(|| Node {
            name: name.to_owned(),
            arguments: vec![],
            properties: BTreeMap::new(),
            children: vec![],
        }));
        Ok(Self {
            snapshot,
            client,
            name,
            setting,
            original,
            opening: live.clone(),
            live,
            explicit: BTreeSet::new(),
            resets: BTreeSet::new(),
            unset: false,
        })
    }

    pub fn root(&self) -> Option<&DraftNode> {
        (!self.unset).then_some(&self.live)
    }

    pub fn original(&self) -> Option<&Node> {
        self.original
    }

    pub fn saved(&self) -> Result<Option<&Node>> {
        root(&self.snapshot.saved, self.name)
    }

    pub fn resolve_opening_position(
        &self,
        snapshot: &ConfigurationSnapshot,
        client: &str,
        name: &str,
        indices: &[usize],
    ) -> Result<NodeId> {
        if self.original.is_none()
            || snapshot.revision != self.snapshot.revision
            || client != self.client
            || name != self.name
            || root(effective(snapshot, client), name)? != self.original
        {
            bail!("The selection belongs to a different configuration inspection");
        }
        let id = self
            .opening
            .at(indices)
            .context("Unknown opening position")?
            .id;
        self.position(id)?;
        Ok(id)
    }

    pub fn set_scalar(&mut self, input: &str) -> Result<()> {
        let setting = self.setting.context("Select a catalog setting")?;
        let kind = match setting.kind.as_str() {
            "boolean" => Scalar::Boolean,
            "number" => Scalar::Integer {
                minimum: setting.minimum,
                maximum: setting.maximum,
            },
            _ if !setting.choices.is_empty() => Scalar::Choice(&setting.choices),
            _ => Scalar::Text,
        };
        let value = kind.parse(input)?;
        if self.unset {
            self.live = DraftNode::new(Node {
                name: self.name.into(),
                arguments: vec![value],
                properties: BTreeMap::new(),
                children: vec![],
            });
            self.unset = false;
        } else {
            self.live.fields.arguments = vec![value];
        }
        self.explicit.insert(self.live.id);
        Ok(())
    }

    pub fn set_argument(
        &mut self,
        id: NodeId,
        index: usize,
        kind: Scalar<'_>,
        input: &str,
    ) -> Result<()> {
        let indices = self.position(id)?;
        self.validate_field_target(&indices)?;
        let mut node = self
            .live
            .at(&indices)
            .context("Missing draft entry")?
            .fields
            .clone();
        let value = node.arguments.get_mut(index).context("Unknown argument")?;
        *value = kind.parse(input)?;
        if self.is_binding(&indices, &node) {
            let change = self.stage_replace(id, self.with_children(&indices, node)?)?;
            if !change.collisions.is_empty() {
                bail!("Confirm the binding replacement before changing this chord");
            }
            self.apply_change(change, false, false)?;
        } else {
            self.live
                .at_mut(&indices)
                .context("Missing draft entry")?
                .fields = node;
        }
        Ok(())
    }

    pub fn set_property(
        &mut self,
        id: NodeId,
        name: &str,
        kind: Scalar<'_>,
        input: &str,
    ) -> Result<()> {
        let indices = self.position(id)?;
        self.validate_field_target(&indices)?;
        if name.is_empty() {
            bail!("A property needs a name");
        }
        let value = kind.parse(input)?;
        self.live
            .at_mut(&indices)
            .context("Missing draft entry")?
            .fields
            .properties
            .insert(name.into(), value);
        Ok(())
    }

    fn validate_field_target(&self, indices: &[usize]) -> Result<()> {
        if indices.is_empty() && self.setting.is_some() {
            bail!("Use the catalog to edit this setting");
        }
        Ok(())
    }

    fn with_children(&self, indices: &[usize], mut fields: Node) -> Result<Node> {
        fields.children = self
            .live
            .at(indices)
            .context("Missing draft entry")?
            .children
            .iter()
            .map(DraftNode::node)
            .collect();
        Ok(fields)
    }

    pub fn stage_insert(&self, parent: NodeId, index: usize, node: Node) -> Result<PendingChange> {
        self.stage(Placement::Insert(parent, index), node)
    }

    pub fn stage_replace(&self, id: NodeId, node: Node) -> Result<PendingChange> {
        self.stage(Placement::Replace(id), node)
    }

    fn place(&self, placement: Placement) -> Result<(Vec<usize>, usize)> {
        match placement {
            Placement::Insert(parent, index) => Ok((self.position(parent)?, index)),
            Placement::Replace(id) => {
                let mut indices = self.position(id)?;
                let index = indices
                    .pop()
                    .context("Use replace_section to replace the root")?;
                Ok((indices, index))
            },
        }
    }

    fn stage(&self, placement: Placement, mut node: Node) -> Result<PendingChange> {
        let (parent, index) = self.place(placement)?;
        let parent_node = self.live.at(&parent).context("Missing parent")?;
        if index > parent_node.children.len() || self.setting.is_some() {
            bail!("Invalid configuration insertion or replacement target");
        }
        validate_payload(&node, parent.len() + 1)?;
        if self.name == "keybinds" && parent.is_empty() && concrete_mode(&node.name) {
            validate_mode_input(&node)?;
        }
        let mode =
            self.name == "keybinds" && parent.len() == 1 && concrete_mode(&parent_node.fields.name);
        let binding = mode && is_chord_node(&node.name);
        let chords = if binding {
            let chords = chord_set(&node)?;
            normalize_arguments(&mut node.arguments)?;
            chords
        } else {
            HashSet::new()
        };
        let target = match placement {
            Placement::Replace(_) => Some(parent_node.children[index].node()),
            Placement::Insert(..) => None,
        };
        let new_key = key(&node);
        let changes_key = target.as_ref().is_none_or(|target| key(target) != new_key);
        let repeats = allows_repeat(
            self.name,
            &parent_node.fields.name,
            &node.name,
            parent.len(),
        );
        let collisions = parent_node
            .children
            .iter()
            .enumerate()
            .filter_map(|(i, child)| {
                if target.is_some() && i == index {
                    return None;
                }
                let collides = if binding && is_chord_node(&child.fields.name) {
                    chord_set(&child.fields).map(|keys| !keys.is_disjoint(&chords))
                } else {
                    Ok(changes_key && !repeats && key(&child.fields) == new_key)
                };
                match collides {
                    Ok(false) => None,
                    other => Some(other.map(|_| (child.id, child.node()))),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        if !binding && collisions.len() > 1 {
            bail!("Select a specific repeated entry to replace");
        }
        Ok(PendingChange {
            placement,
            node,
            target,
            collisions,
        })
    }

    pub fn apply(&mut self, change: PendingChange, confirmed: bool) -> Result<NodeId> {
        self.apply_change(change, confirmed, true)
    }

    fn apply_change(
        &mut self,
        change: PendingChange,
        confirmed: bool,
        whole: bool,
    ) -> Result<NodeId> {
        if self.stage(change.placement, change.node.clone())? != change {
            bail!("The target or its collisions changed. Review the replacement again");
        }
        if !confirmed && !change.collisions.is_empty() {
            bail!("Confirm the replacement of the existing entries");
        }
        let (indices, index) = self.place(change.placement)?;
        let binding = self.is_binding_at(&indices, &change.node);
        let claimed = if binding {
            chord_set(&change.node)?
        } else {
            HashSet::new()
        };
        let children = &mut self
            .live
            .at_mut(&indices)
            .context("Missing parent")?
            .children;
        let incumbent = match change.placement {
            Placement::Replace(id) => Some(id),
            Placement::Insert(..) if !binding => change.collisions.first().map(|(id, _)| *id),
            Placement::Insert(..) => None,
        };
        // Calculate residuals before changing the target or any sibling.
        let residuals = if binding {
            change
                .collisions
                .iter()
                .map(|(id, node)| {
                    let args = node
                        .arguments
                        .iter()
                        .filter_map(|arg| match parse_chord(arg) {
                            Ok(chord) if claimed.contains(&chord) => None,
                            other => Some(other.map(|_| arg.clone())),
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((*id, args))
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            vec![]
        };
        let replacement = DraftNode::new(change.node);
        let id = incumbent.unwrap_or(replacement.id);
        if let Some(id) = incumbent {
            let target = children
                .iter_mut()
                .find(|child| child.id == id)
                .context("Missing replacement target")?;
            target.replace(replacement);
        } else {
            children.insert(index, replacement);
        }
        for (id, args) in residuals {
            if let Some(index) = children.iter().position(|child| child.id == id) {
                if args.is_empty() {
                    children.remove(index);
                } else {
                    children[index].fields.arguments = args;
                }
            }
        }
        if !binding
            && let (Placement::Replace(_), Some((id, _))) =
                (change.placement, change.collisions.first())
        {
            children.retain(|child| child.id != *id);
        }
        if whole {
            self.explicit.insert(id);
        }
        Ok(id)
    }

    pub fn replace_section(&mut self, node: Node) -> Result<()> {
        if node.name != self.name || self.setting.is_some() {
            bail!("The replacement must name the draft section");
        }
        validate_payload(&node, 0)?;
        if self.name == "keybinds" {
            for mode in node
                .children
                .iter()
                .filter(|mode| concrete_mode(&mode.name))
            {
                validate_mode_input(mode)?;
            }
        }
        let replacement = DraftNode::new(node);
        if self.unset {
            self.live = replacement;
            self.unset = false;
        } else {
            self.live.replace(replacement);
        }
        self.explicit.insert(self.live.id);
        Ok(())
    }

    pub fn move_child(&mut self, parent: NodeId, child: NodeId, index: usize) -> Result<()> {
        let indices = self.position(parent)?;
        let children = &mut self
            .live
            .at_mut(&indices)
            .context("Missing parent")?
            .children;
        let from = children
            .iter()
            .position(|entry| entry.id == child)
            .context("The entry is not a child of this parent")?;
        if index >= children.len() {
            bail!("Move position is outside this collection");
        }
        let child = children.remove(from);
        children.insert(index, child);
        Ok(())
    }

    pub fn remove(&mut self, id: NodeId) -> Result<()> {
        let mut indices = self.position(id)?;
        if let Some(index) = indices.pop() {
            self.live
                .at_mut(&indices)
                .context("Missing parent")?
                .children
                .remove(index);
        } else {
            self.unset = true;
        }
        Ok(())
    }

    /// Stage a reset against the opening entry. Its lower-layer value is unavailable here.
    pub fn reset(&mut self, id: NodeId, enabled: bool) -> Result<()> {
        if enabled {
            self.position(id)?;
            self.reset_path(id)?;
            self.resets.insert(id);
        } else {
            self.resets.remove(&id);
        }
        Ok(())
    }

    fn position(&self, id: NodeId) -> Result<Vec<usize>> {
        let mut indices = vec![];
        if self.unset || !self.live.position(id, &mut indices) {
            bail!("The entry is no longer in this draft");
        }
        Ok(indices)
    }

    fn is_binding(&self, indices: &[usize], node: &Node) -> bool {
        indices
            .split_last()
            .is_some_and(|(_, parent)| self.is_binding_at(parent, node))
    }

    fn is_binding_at(&self, parent: &[usize], node: &Node) -> bool {
        self.name == "keybinds"
            && parent.len() == 1
            && is_chord_node(&node.name)
            && self
                .live
                .at(parent)
                .is_some_and(|mode| concrete_mode(&mode.fields.name))
    }

    fn reset_path(&self, id: NodeId) -> Result<Vec<String>> {
        let mut indices = vec![];
        if !self.opening.position(id, &mut indices)
            || (self.original.is_none() && !indices.is_empty())
        {
            bail!("Reset needs an opening configuration entry");
        }
        let mut path = vec![self.name.to_owned()];
        let mut parent = &self.opening;
        for index in indices {
            let child = &parent.children[index];
            let part = key(&child.fields);
            if parent
                .children
                .iter()
                .filter(|sibling| key(&sibling.fields) == part)
                .count()
                != 1
            {
                bail!("Reset target is ambiguous at {part:?}");
            }
            path.push(part);
            parent = child;
        }
        Ok(path)
    }
}

fn effective<'a>(snapshot: &'a ConfigurationSnapshot, client: &str) -> &'a [Node] {
    snapshot
        .clients
        .get(client)
        .map_or(snapshot.saved.as_slice(), Vec::as_slice)
}

fn root<'a>(nodes: &'a [Node], name: &str) -> Result<Option<&'a Node>> {
    unique(nodes, name)
}

fn concrete_mode(name: &str) -> bool {
    name.bytes().all(|b| !b.is_ascii_uppercase()) && name.parse::<InputMode>().is_ok()
}

fn is_chord_node(name: &str) -> bool {
    matches!(name, "bind" | "unbind")
}

fn allows_repeat(root: &str, parent: &str, child: &str, depth: usize) -> bool {
    parent == "bind"
        || root == "context_menu"
            && (depth == 0 || child == "separator" || (depth == 1 && parent != "separator"))
        || parent == "keybinds" && matches!(child, "shared" | "shared_among" | "shared_except")
}

fn key(node: &Node) -> String {
    if is_chord_node(&node.name) {
        format!(
            "{}:{}",
            node.name,
            serde_json::to_string(&node.arguments).unwrap_or_default()
        )
    } else {
        node.name.clone()
    }
}

fn unique<'a>(nodes: &'a [Node], part: &str) -> Result<Option<&'a Node>> {
    let mut matches = nodes.iter().filter(|node| key(node) == part);
    let found = matches.next();
    if matches.next().is_some() {
        bail!("Ambiguous configuration path component {part:?}");
    }
    Ok(found)
}

fn parse_chord(value: &Value) -> Result<KeyWithModifier> {
    let input = value.as_str().context("A binding key must be text")?;
    input
        .parse()
        .map_err(|error| anyhow!("Invalid key {input:?}: {error}"))
}

fn chord_set(node: &Node) -> Result<HashSet<KeyWithModifier>> {
    let keys = node
        .arguments
        .iter()
        .map(parse_chord)
        .collect::<Result<HashSet<_>>>()?;
    if keys.is_empty() || keys.len() != node.arguments.len() {
        bail!("A binding needs distinct key chords");
    }
    Ok(keys)
}

fn validate_mode_input(mode: &Node) -> Result<()> {
    let mut seen = HashSet::new();
    for binding in mode
        .children
        .iter()
        .filter(|node| is_chord_node(&node.name))
    {
        for chord in chord_set(binding)? {
            if !seen.insert(chord) {
                bail!("A chord is ambiguous in a concrete key mode");
            }
        }
    }
    Ok(())
}

fn normalize_arguments(arguments: &mut [Value]) -> Result<()> {
    for value in arguments {
        *value = Value::from(parse_chord(value)?.to_keybind_string());
    }
    Ok(())
}

fn validate_payload(node: &Node, depth: usize) -> Result<()> {
    if depth > 32 || node.name.is_empty() || node.properties.contains_key("") {
        bail!("Configuration nesting is too deep or a name is empty");
    }
    for value in node.arguments.iter().chain(node.properties.values()) {
        if !value.is_string() && !value.is_boolean() && value.as_i64().is_none() {
            bail!("Expected text, boolean or whole number");
        }
    }
    for child in &node.children {
        validate_payload(child, depth + 1)?;
    }
    Ok(())
}

impl Draft<'_> {
    pub fn edit(&self, destination: Destination) -> Result<Option<Edit>> {
        let placeholder = self.live.node();
        let current = if self.unset
            || (self.original.is_none()
                && placeholder == self.opening.node()
                && !self.explicit.contains(&self.live.id))
        {
            None
        } else {
            Some(placeholder)
        };
        let path = vec![self.name.to_owned()];
        let scalar_set = self.setting.is_some() && self.explicit.contains(&self.live.id);
        if !self.unset && self.resets.is_empty() && !scalar_set && current.as_ref() == self.original
        {
            return Ok(None);
        }

        let permanent = destination == Destination::Permanent;
        if !permanent
            && (self.name == "env"
                || self
                    .setting
                    .is_some_and(|setting| startup_only(&setting.timing))
                || self
                    .snapshot
                    .section_timing
                    .get(self.name)
                    .is_some_and(|timing| startup_only(timing)))
        {
            bail!("This configuration setting can only be saved permanently");
        }
        let before = self.original.map(diff_node);
        let after = current.as_ref().map(diff_node);
        let documents = std::iter::once(self.snapshot.saved.as_slice())
            .chain(self.snapshot.clients.values().map(Vec::as_slice))
            .map(|document| root(document, self.name).map(|node| node.map(diff_node)))
            .collect::<Result<Vec<_>>>()?;
        let overrides = self
            .snapshot
            .overrides
            .iter()
            .filter(|patch| patch.path.first() == path.first())
            .map(|patch| Ok((patch, expanded_paths(&patch.path)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut diff = Diff {
            permanent,
            scalar: self.setting.is_some(),
            opening: &self.opening,
            live: &self.live,
            documents,
            overrides,
            whole: BTreeSet::new(),
            patches: vec![],
        };
        for &id in &self.explicit {
            let Ok(indices) = self.position(id) else {
                continue;
            };
            let mut parts = path.clone();
            let mut parent = &self.live;
            for index in indices {
                parent = &parent.children[index];
                parts.push(key(&parent.fields));
            }
            diff.whole.extend(expanded_paths(&parts)?);
        }
        if self.unset
            || (scalar_set
                && (before != after
                    || permanent
                        && (diff.documents[0].as_ref() != after.as_ref()
                            || !diff.overrides.is_empty())))
        {
            diff.emit(&path, before.as_ref(), after.as_ref(), true)?;
        } else {
            diff.compare(&path, before.as_ref(), after.as_ref())?;
        }
        let mut resets = BTreeSet::new();
        for &id in &self.resets {
            for mut path in expanded_paths(&self.reset_path(id)?)? {
                if self.name == "keybinds"
                    && let Some(part) = path.get(2)
                    && let Some((_, args)) = chord_path(part)?
                {
                    let chord = parse_chord(&args[0])?;
                    let wire = diff.binding_path(&path[..2], &chord, &path[2])?;
                    path[2] = wire;
                }
                diff.check_path(&path, true)?;
                resets.insert(path);
            }
        }

        if diff.patches.len() + resets.len() > 1024 {
            bail!("Too many configuration edits (limit 1024)");
        }
        let mut paths: Vec<_> = diff
            .patches
            .iter()
            .map(|patch| patch.path.as_slice())
            .chain(resets.iter().map(Vec::as_slice))
            .collect();
        paths.sort_unstable();
        if let Some(pair) = paths.windows(2).find(|pair| pair[1].starts_with(pair[0])) {
            bail!("Configuration edits overlap at {:?}", pair[0]);
        }
        diff.check_replay_order(before.as_ref(), &resets, &paths)?;
        Ok((!paths.is_empty()).then(|| Edit {
            revision: self.snapshot.revision.clone(),
            destination,
            patches: diff.patches,
            reset: resets.into_iter().collect(),
        }))
    }
}

fn startup_only(timing: &str) -> bool {
    matches!(timing, "On next session start" | "On next client start")
}

fn chord_path(part: &str) -> Result<Option<(&str, Vec<Value>)>> {
    let Some((name, args)) = part.split_once(':').filter(|(name, _)| is_chord_node(name)) else {
        return Ok(None);
    };
    let args: Vec<Value> = serde_json::from_str(args).context("Invalid binding path")?;
    if args.is_empty() {
        bail!("A binding path needs a chord");
    }
    Ok(Some((name, args)))
}

fn expanded_paths(path: &[String]) -> Result<Vec<Vec<String>>> {
    let mut path = path.to_vec();
    if path.first().is_none_or(|root| root != "keybinds") {
        return Ok(vec![path]);
    }
    for part in path.iter_mut().skip(2) {
        if let Some((name, mut args)) = chord_path(part)? {
            normalize_arguments(&mut args)?;
            *part = format!(
                "{name}:{}",
                serde_json::to_string(&args).context("Invalid binding path")?
            );
        }
    }
    if let Some((name, args)) = path
        .get(2)
        .map(|part| chord_path(part))
        .transpose()?
        .flatten()
    {
        return args
            .into_iter()
            .map(|arg| {
                let mut single = path.clone();
                single[2] = format!("{name}:{}", serde_json::json!([arg]));
                Ok(single)
            })
            .collect();
    }
    Ok(vec![path])
}

fn diff_node(root: &Node) -> Node {
    let mut root = root.clone();
    if root.name == "hooks" {
        for hook in &mut root.children {
            hook.children.sort_by(|a, b| a.name.cmp(&b.name));
        }
    } else if root.name == "keybinds" {
        for mode in root
            .children
            .iter_mut()
            .filter(|node| concrete_mode(&node.name))
        {
            mode.children = mode
                .children
                .iter()
                .flat_map(|node| {
                    if is_chord_node(&node.name) && node.arguments.len() > 1 {
                        node.arguments
                            .iter()
                            .map(|arg| Node {
                                arguments: vec![arg.clone()],
                                ..node.clone()
                            })
                            .collect()
                    } else {
                        vec![node.clone()]
                    }
                })
                .collect();
        }
    }
    root
}

// Host map sections have a canonical display order independent of edit-record order.
fn ordered(parent: &[String]) -> bool {
    match parent.first().map(String::as_str) {
        None | Some("env" | "themes" | "plugins" | "ui" | "web") => false,
        Some("load_plugins") if parent.len() == 1 => false,
        Some("hooks" | "keybinds") => parent.len() > 2,
        _ => true,
    }
}

fn intersects(left: &[String], right: &[String]) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn lookup<'a>(
    document: Option<&'a Node>,
    path: &[String],
    missing_leaf: bool,
) -> Result<Option<&'a Node>> {
    let Some((name, tail)) = path.split_first() else {
        bail!("An edit must name a configuration entry");
    };
    if path.len() > 32 || path.iter().any(String::is_empty) {
        bail!("Invalid configuration path {path:?}");
    }
    let mut node = document.filter(|node| key(node) == *name);
    for (index, part) in tail.iter().enumerate() {
        let parent = node.with_context(|| format!("Missing configuration ancestor of {path:?}"))?;
        if name == "themes" && index == 1 && parent.children.is_empty() {
            bail!("Load the full theme before editing its contents");
        }
        node = unique(&parent.children, part)?;
    }
    if !missing_leaf && node.is_none() {
        bail!("Missing configuration entry at {path:?}");
    }
    Ok(node)
}

struct Diff<'a> {
    permanent: bool,
    scalar: bool,
    opening: &'a DraftNode,
    live: &'a DraftNode,
    documents: Vec<Option<Node>>,
    overrides: Vec<(&'a Patch, Vec<Vec<String>>)>,
    whole: BTreeSet<Vec<String>>,
    patches: Vec<Patch>,
}

impl Diff<'_> {
    fn compare(
        &mut self,
        path: &[String],
        before: Option<&Node>,
        after: Option<&Node>,
    ) -> Result<()> {
        if before == after {
            return Ok(());
        }
        let (Some(before_node), Some(after_node)) = (before, after) else {
            return self.emit(path, before, after, true);
        };
        if matches!(path, [section] if matches!(section.as_str(), "hooks" | "load_plugins"))
            && before_node.arguments == after_node.arguments
            && before_node.properties == after_node.properties
            && same_entries(
                before_node.children.iter(),
                after_node.children.iter().collect(),
            )
        {
            return Ok(());
        }
        if self.whole.contains(path) {
            return self.emit(path, before, after, true);
        }
        if before_node.arguments != after_node.arguments
            || before_node.properties != after_node.properties
        {
            return self.emit(path, before, after, false);
        }

        if path.len() == 2 && path[0] == "keybinds" && concrete_mode(&path[1]) {
            return self.compare_bindings(path, &before_node.children, &after_node.children);
        }
        // Writing a binding as one unit keeps its actions ordered, including repeated actions.
        if path.len() == 3 && path[0] == "keybinds" && is_chord_node(&before_node.name) {
            return self.emit(path, before, after, false);
        }
        let old: Vec<_> = before_node.children.iter().map(key).collect();
        let new: Vec<_> = after_node.children.iter().map(key).collect();
        let groups = |keys: &[String]| {
            let mut groups = BTreeMap::<String, Vec<usize>>::new();
            for (index, key) in keys.iter().enumerate() {
                groups.entry(key.clone()).or_default().push(index);
            }
            groups
        };
        let old_groups = groups(&old);
        let new_groups = groups(&new);
        for part in old_groups.keys().chain(new_groups.keys()) {
            let old_indices = old_groups.get(part).map_or(&[][..], Vec::as_slice);
            let new_indices = new_groups.get(part).map_or(&[][..], Vec::as_slice);
            if old_indices.len() > 1 || new_indices.len() > 1 {
                let old_entries = old_indices.iter().map(|&i| &before_node.children[i]);
                let new_entries = new_indices.iter().map(|&i| &after_node.children[i]);
                let same = if path == ["load_plugins"] {
                    same_entries(old_entries, new_entries.collect())
                } else {
                    old_entries.eq(new_entries)
                };
                if !same {
                    return self.emit(path, before, after, false);
                }
            }
        }
        if ordered(path)
            && !old
                .iter()
                .filter(|part| new_groups.contains_key(*part))
                .chain(new.iter().filter(|part| !old_groups.contains_key(*part)))
                .eq(&new)
        {
            return self.emit(path, before, after, false);
        }
        for (part, node) in old.iter().zip(&before_node.children) {
            if !new_groups.contains_key(part) {
                self.emit(
                    &[path, std::slice::from_ref(part)].concat(),
                    Some(node),
                    None,
                    true,
                )?;
            }
        }
        for (part, node) in new.iter().zip(&after_node.children) {
            if new_groups[part].len() == 1 {
                let old_node = old_groups
                    .get(part)
                    .map(|indices| &before_node.children[indices[0]]);
                self.compare(
                    &[path, std::slice::from_ref(part)].concat(),
                    old_node,
                    Some(node),
                )?;
            }
        }
        Ok(())
    }

    fn compare_bindings(&mut self, path: &[String], before: &[Node], after: &[Node]) -> Result<()> {
        let old = bindings(before)?;
        let new = bindings(after)?;
        // Visit chords in wire-tree order. Semantic chord equality and hashing differ from Ord.
        let mut visited = HashSet::new();
        for node in before.iter().chain(after) {
            let chord = parse_chord(&node.arguments[0])?;
            if !visited.insert(chord.clone()) {
                continue;
            }
            let previous = old.get(&chord).copied();
            let next = new.get(&chord).copied();
            if let (Some(a), Some(b)) = (previous, next)
                && (&a.name, &a.properties, &a.children) == (&b.name, &b.properties, &b.children)
            {
                continue;
            }
            let entered = next.or(previous).context("Missing binding")?;
            let mut canonical = entered.clone();
            normalize_arguments(&mut canonical.arguments)?;
            let wire = self.binding_path(path, &chord, &key(&canonical))?;
            let wire_path = [path, &[wire]].concat();
            let replacement = next
                .map(|node| {
                    let mut node = node.clone();
                    let (_, args) = chord_path(&wire_path[2])?.context("Invalid binding target")?;
                    if !wire_path[2].starts_with(&format!("{}:", node.name)) {
                        bail!("Binding kind differs between configuration layers");
                    }
                    node.arguments = args;
                    Ok(node)
                })
                .transpose()?;
            let explicit = self.whole.contains(&[path, &[key(&canonical)]].concat());
            if !explicit && let (Some(next), Some(replacement)) = (next, &replacement) {
                self.check_moved_binding(path, next, replacement)?;
            }
            self.emit(
                &wire_path,
                previous,
                replacement.as_ref(),
                explicit || next.is_none() || previous.is_none(),
            )?;
        }
        Ok(())
    }

    fn check_moved_binding(&self, path: &[String], next: &Node, replacement: &Node) -> Result<()> {
        let binding = self
            .live
            .children
            .iter()
            .find(|mode| mode.fields.name == path[1])
            .and_then(|mode| {
                mode.children.iter().find(|entry| {
                    entry.fields.name == next.name
                        && entry.fields.arguments.contains(&next.arguments[0])
                })
            })
            .context("Missing live binding")?;
        let Some(original) = self
            .opening
            .children
            .iter()
            .find(|mode| mode.fields.name == path[1])
            .and_then(|mode| mode.children.iter().find(|entry| entry.id == binding.id))
        else {
            return Ok(());
        };
        if chord_set(&original.fields)?.contains(&parse_chord(&next.arguments[0])?) {
            return Ok(());
        }
        let remaining = chord_set(&binding.fields)?;
        for arg in &original.fields.arguments {
            let chord = parse_chord(arg)?;
            if remaining.contains(&chord) {
                continue;
            }
            let mut source = original.node();
            source.arguments = vec![arg.clone()];
            let wire = self.binding_path(path, &chord, &key(&source))?;
            let source_path = [path, &[wire]].concat();
            for root in &self.documents {
                let observed = lookup(root.as_ref(), &source_path, true)?;
                if !observed.is_some_and(|node| carried_matches(&source, replacement, node)) {
                    bail!("Changing the chord would copy binding actions or fields at {source_path:?}");
                }
            }
            if self
                .overrides
                .iter()
                .flat_map(|(_, paths)| paths)
                .any(|other| intersects(&source_path, other))
            {
                bail!("Changing the chord would reconcile a session override at {source_path:?}");
            }
        }
        Ok(())
    }

    fn binding_path(
        &self,
        parent: &[String],
        chord: &KeyWithModifier,
        default: &str,
    ) -> Result<String> {
        let mut keys = BTreeSet::new();
        for root in &self.documents {
            let Some(mode) = lookup(root.as_ref(), parent, true)? else {
                continue;
            };
            if let Some(node) = bindings(&mode.children)?.get(chord) {
                let key = key(node);
                let path = [parent, std::slice::from_ref(&key)].concat();
                if expanded_paths(&path)?.as_slice() != std::slice::from_ref(&path) {
                    bail!("Binding normalization changes the inspected path {path:?}");
                }
                keys.insert(key);
            }
        }
        for (patch, paths) in &self.overrides {
            for path in paths {
                if path.starts_with(parent)
                    && let Some(part) = path.get(2)
                    && let Some((_, args)) = chord_path(part)?
                    && parse_chord(&args[0])? == *chord
                {
                    keys.insert(part.clone());
                }
            }
            if parent.starts_with(&patch.path)
                && let Some(node) = &patch.node
            {
                let mode = if patch.path == parent {
                    Some(node)
                } else {
                    unique(&node.children, &parent[1])?
                };
                if let Some(mode) = mode {
                    for entry in mode
                        .children
                        .iter()
                        .filter(|entry| is_chord_node(&entry.name))
                    {
                        for arg in &entry.arguments {
                            let parsed = parse_chord(arg)?;
                            if parsed == *chord {
                                keys.insert(format!(
                                    "{}:{}",
                                    entry.name,
                                    serde_json::json!([parsed.to_keybind_string()])
                                ));
                            }
                        }
                    }
                }
            }
        }
        if keys.len() > 1 {
            bail!("Binding uses different wire paths across configuration layers: {keys:?}");
        }
        Ok(keys.pop_first().unwrap_or_else(|| default.to_owned()))
    }

    fn check_path(&self, path: &[String], missing_leaf: bool) -> Result<()> {
        for root in &self.documents {
            lookup(root.as_ref(), path, missing_leaf)?;
        }
        Ok(())
    }

    fn emit(
        &mut self,
        path: &[String],
        before: Option<&Node>,
        after: Option<&Node>,
        whole: bool,
    ) -> Result<()> {
        let normalized = expanded_paths(path)?;
        if normalized.len() != 1 || normalized[0] != path {
            bail!("Configuration normalization changes the edit path {path:?}");
        }
        let insertion = before.is_none() && after.is_some();
        // A whole binding can supply a chord missing from another layer.
        let whole_binding = whole
            && matches!(path, [root, mode, _] if root == "keybinds" && concrete_mode(mode))
            && after.is_some_and(|node| is_chord_node(&node.name));
        for root in &self.documents {
            let observed = lookup(
                root.as_ref(),
                path,
                after.is_none() || insertion || self.scalar || whole_binding,
            )?;
            // Scalar settings have explicit reconciliation intent even if the selected
            // client has no value. Insertion of a collection entry has no such intent.
            if insertion && observed.is_some() && !self.scalar {
                bail!("Insertion would replace an entry in a different layer at {path:?}");
            }
            if !whole
                && let (Some(before), Some(after)) = (before, after)
                && !observed.is_some_and(|observed| carried_matches(before, after, observed))
            {
                bail!("Replacement would copy unrelated values at {path:?}");
            }
        }
        let overridden = self.overrides.iter().flat_map(|(_, paths)| paths);
        if !whole
            && overridden.clone().any(|other| {
                intersects(path, other) && !(other == path && no_carried_values(before, after))
            })
        {
            bail!("Replacement would reconcile an overlapping session override at {path:?}");
        }
        if insertion && path.len() > 1 && overridden.clone().any(|other| path.starts_with(other)) {
            bail!("Insertion overlaps an existing session override at {path:?}");
        }
        let mut node = after.cloned();
        if let Some(node) = &mut node {
            if path.last() != Some(&key(node)) {
                bail!("Replacement name must match its target");
            }
            validate_payload(node, path.len() - 1)?;
            if path[0] == "themes"
                && ((path.len() == 1
                    && node.children.iter().any(|child| child.children.is_empty()))
                    || (path.len() == 2 && node.children.is_empty()))
            {
                bail!("Load the full theme before replacing it");
            }
            if path[0] == "keybinds" {
                check_binding_payload(node, path.len() - 1)?;
            }
        }
        self.patches.push(Patch {
            path: path.to_vec(),
            node,
            reset: false,
        });
        Ok(())
    }

    fn check_replay_order(
        &self,
        before: Option<&Node>,
        resets: &BTreeSet<Vec<String>>,
        touched: &[&[String]],
    ) -> Result<()> {
        let operations = self
            .patches
            .iter()
            .map(|patch| (patch.path.as_slice(), patch.node.is_some()))
            .chain(resets.iter().map(|path| (path.as_slice(), false)));
        let overrides = self.overrides.iter().flat_map(|(_, paths)| paths);
        for (path, writes_leaf) in operations {
            if !self.permanent && !overrides.clone().any(|other| intersects(path, other)) {
                continue;
            }
            for (i, part) in path.iter().enumerate().skip(1) {
                // Removing or resetting a record can move a surviving ordered ancestor.
                if !writes_leaf && i + 1 == path.len() {
                    break;
                }
                let parent = &path[..i];
                if !ordered(parent) {
                    continue;
                }
                let entry = &path[..=i];
                // Dropping an exact session record cannot move a saved entry when no other edit
                // record can rebuild it or cover the reset.
                if !self.permanent
                    && resets.contains(path)
                    && lookup(self.documents[0].as_ref(), entry, true)?.is_some()
                    && !overrides
                        .clone()
                        .any(|other| other != path && intersects(entry, other))
                    && !touched
                        .iter()
                        .any(|other| *other != path && intersects(entry, other))
                {
                    continue;
                }
                // A replayed record can create any missing ancestor at the end of its siblings.
                if lookup(before, entry, true)?.is_some() {
                    for root in &self.documents {
                        let parent = lookup(root.as_ref(), parent, false)?
                            .context("Missing ordered parent")?;
                        if parent
                            .children
                            .last()
                            .is_some_and(|last| key(last) != *part)
                        {
                            bail!("Cannot preserve order when replaying the edit at {path:?}");
                        }
                    }
                }
                // Permanent writes reach the client bases before surviving session records replay.
                if self.permanent
                    && self.overrides.iter().any(|(record, paths)| {
                        paths.iter().any(|other| {
                            other.starts_with(parent)
                                && other.get(i).is_some_and(|sibling| sibling != part)
                                && (record.node.is_some() || record.reset || other.len() > i + 1)
                                && !touched.iter().any(|path| other.starts_with(path))
                        })
                    })
                {
                    bail!("Cannot preserve order when replaying session overrides after saving {path:?}");
                }
            }
        }
        Ok(())
    }
}

fn same_entries<'a>(old: impl Iterator<Item = &'a Node>, mut new: Vec<&Node>) -> bool {
    for entry in old {
        let Some(index) = new.iter().position(|other| *other == entry) else {
            return false;
        };
        new.swap_remove(index);
    }
    new.is_empty()
}

fn bindings(nodes: &[Node]) -> Result<HashMap<KeyWithModifier, &Node>> {
    let mut bindings = HashMap::new();
    for node in nodes {
        if !is_chord_node(&node.name) || node.arguments.len() != 1 {
            bail!("A concrete key mode needs one chord per wire binding");
        }
        if bindings
            .insert(parse_chord(&node.arguments[0])?, node)
            .is_some()
        {
            bail!("A chord is ambiguous in a concrete key mode");
        }
    }
    Ok(bindings)
}

fn check_binding_payload(node: &mut Node, depth: usize) -> Result<()> {
    if depth == 1 && !concrete_mode(&node.name) {
        bail!("Shared key groups have no concrete editor path");
    }
    if is_chord_node(&node.name) {
        let mut normalized = node.arguments.clone();
        normalize_arguments(&mut normalized)?;
        if depth == 2 {
            node.arguments = normalized;
        } else if normalized != node.arguments {
            bail!("Binding normalization would change a nested configuration value");
        }
    }
    for child in &mut node.children {
        check_binding_payload(child, depth + 1)?;
    }
    Ok(())
}

fn no_carried_values(before: Option<&Node>, after: Option<&Node>) -> bool {
    matches!((before, after), (Some(before), Some(after))
        if before.properties.is_empty() && after.properties.is_empty()
            && before.children.is_empty() && after.children.is_empty()
            && before.arguments.len() == 1 && after.arguments.len() == 1
            && before.arguments != after.arguments)
}

// For a reordered or repeated collection the inspected sibling sequence is the proof
// that a containing replacement carries the same entries. For fields compare only
// values that the draft did not change.
fn carried_matches(before: &Node, after: &Node, observed: &Node) -> bool {
    before.arguments.len() == observed.arguments.len()
        && before
            .arguments
            .iter()
            .zip(&observed.arguments)
            .enumerate()
            .all(|(i, (old, actual))| after.arguments.get(i) != Some(old) || old == actual)
        && before
            .properties
            .keys()
            .chain(observed.properties.keys())
            .all(|name| {
                let old = before.properties.get(name);
                old != after.properties.get(name) || old == observed.properties.get(name)
            })
        && before.children == observed.children
}

#[cfg(test)]
#[path = "unit/configuration_drafts.rs"]
mod tests;
