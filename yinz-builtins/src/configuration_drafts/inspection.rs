//! What an inspection says about one setting or entry, without a draft.

use super::{
    settings::{DISABLED, ENABLED},
    *,
};

/// Each of the two can turn pane frames off.
pub const PANE_FRAMES: &str = "pane_frames";
pub const FRAME_STYLE: &str = "pane_frame_style";

/// What decides the value that a client uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Origin {
    /// No file and no session change sets it.
    Default,
    /// The configuration files. For an entry of a section this includes what Yinz ships.
    Saved,
    /// Only this session has the value, or only this session lacks it. A start option or
    /// `action reconfigure` can be the reason too.
    Session,
}

/// One setting or entry in the layers of an inspection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State<'a> {
    /// What the configuration files set.
    pub saved: Option<&'a Node>,
    /// What this client's configuration holds. The host fills in the default of many settings.
    pub client: Option<&'a Node>,
    /// The value that a file or this session sets, where a form starts. `None` stands for the
    /// default.
    pub configured: Option<&'a Node>,
    /// `configured`, or the default if the host filled it in.
    pub effective: Option<&'a Node>,
    pub origin: Origin,
    /// Whether a session change covers it or a part of it, so that there is one to undo.
    pub overridden: bool,
    /// Whether a saved palette edit covers it or a part of it, so that there is one to forget.
    pub managed: bool,
}

impl State<'_> {
    /// The value in effect as text for users. Never an invented one.
    pub fn text(&self, setting: &ConfigurationSetting) -> String {
        match self.effective {
            Some(node) => value_text(&setting.kind, node),
            None if setting.default.is_empty() => "Not set".into(),
            None => setting.default.clone(),
        }
    }
}

/// A value of a setting of this kind as text for users.
pub fn value_text(kind: &str, node: &Node) -> String {
    if kind == "mapping" {
        if node.children.is_empty() {
            return "None".into();
        }
        return node
            .children
            .iter()
            .map(|child| {
                let value = match child.arguments.as_slice() {
                    [value @ Value::String(text)]
                        if text.contains(", ") || text.starts_with('"') =>
                    {
                        value.to_string()
                    },
                    _ => value_text("text", child),
                };
                format!("{}={value}", child.name)
            })
            .collect::<Vec<_>>()
            .join(", ");
    }
    if kind == "list" && node.arguments.is_empty() {
        return "None".into();
    }
    let switches = matches!(kind, "boolean" | "depth");
    let values = node.arguments.iter().map(|value| match value {
        // The text of a plugin option can look like a switch.
        Value::Bool(on) if switches => if *on { ENABLED } else { DISABLED }.to_owned(),
        // Quotes show a value that would look like nothing or like another one.
        Value::String(text)
            if !text.is_empty() && text.trim() == text && !text.contains(char::is_control) =>
        {
            text.clone()
        },
        other => other.to_string(),
    });
    values.collect::<Vec<_>>().join(", ")
}

/// Finds the state of settings and entries for one client. Build one for each inspection.
pub struct Inspection<'a> {
    snapshot: &'a ConfigurationSnapshot,
    client: &'a [Node],
    overrides: Records,
    managed: Records,
}

impl<'a> Inspection<'a> {
    pub fn new(snapshot: &'a ConfigurationSnapshot, client: &str) -> Self {
        let managed = snapshot.managed.iter().map(|path| (&path[..], Record::Set));
        Self {
            snapshot,
            client: effective(snapshot, client),
            overrides: Records::overrides(snapshot),
            managed: Records::new(managed),
        }
    }

    /// The state of one catalog setting.
    pub fn setting(&self, setting: &ConfigurationSetting) -> State<'a> {
        let path = setting.full_path();
        let [saved, client] = self.find(&path);
        self.describe(&path, saved, client, Some(setting))
    }

    /// The state of one entry of a section. A repeated entry gives its first one.
    pub fn entry(&self, path: &[String]) -> State<'a> {
        let [saved, client] = self.find(path);
        self.describe(path, saved, client, None)
    }

    fn find(&self, path: &[String]) -> [Option<&'a Node>; 2] {
        [&self.snapshot.saved[..], self.client].map(|nodes| {
            let mut found = nodes.iter().flat_map(|node| entries_at(Some(node), path));
            found.next()
        })
    }

    /// The state of every catalog setting, in the order of the catalog. This reads each layer
    /// once, so it is cheaper than asking for each setting.
    pub fn catalog(&self) -> Vec<State<'a>> {
        let catalog = &self.snapshot.catalog;
        let paths: Vec<_> = catalog
            .iter()
            .map(ConfigurationSetting::full_path)
            .collect();
        let [saved, client] = [&self.snapshot.saved[..], self.client].map(|nodes| {
            let mut found = Found::new(&paths);
            found.read(nodes, &mut vec![]);
            found.nodes
        });
        let states = catalog.iter().zip(&paths).map(|(setting, path)| {
            let [saved, client] = [&saved, &client].map(|nodes| nodes.get(&path[..]).copied());
            self.describe(path, saved, client, Some(setting))
        });
        states.collect()
    }

    /// Whether the client's value is what the host fills in without a configured one. A start
    /// option or `action reconfigure` can set another value, and leaves no record.
    fn is_default(&self, setting: &ConfigurationSetting, node: &Node) -> bool {
        // The catalog does not always say what the default is.
        let default =
            setting.default.is_empty() || value_text(&setting.kind, node) == setting.default;
        match setting.name.as_str() {
            "mouse_hover_pane_highlight"
            | "mouse_hover_tips"
            | "mouse_hover_bars"
            | "mouse_hover_plugins" => {
                let effects = top_level(self.client, "mouse_hover_effects");
                default || effects.is_some_and(|effects| effects.arguments == node.arguments)
            },
            PANE_FRAMES if self.turns_frames_off(FRAME_STYLE) => without_frames(node),
            FRAME_STYLE if self.turns_frames_off(PANE_FRAMES) => without_frames(node),
            _ => default,
        }
    }

    /// Whether this one of the two settings for pane frames certainly has a value that turns
    /// frames off, which is then the default of the other one. If a start option turned them off,
    /// nothing tells which of the two it set, so both count as set in the session.
    pub fn turns_frames_off(&self, name: &str) -> bool {
        let last = |name: &str| self.overrides.last(&[name.to_owned()]);
        let other = match name {
            PANE_FRAMES => FRAME_STYLE,
            _ => PANE_FRAMES,
        };
        let sets = match last(name) {
            Some(Record::Set) => true,
            Some(Record::Removed) => false,
            Some(Record::Reset) | None => {
                top_level(&self.snapshot.saved, name).is_some()
                    || last(other) == Some(Record::Removed)
            },
        };
        sets && top_level(self.client, name).is_some_and(without_frames)
    }

    fn describe(
        &self,
        path: &[String],
        saved: Option<&'a Node>,
        client: Option<&'a Node>,
        setting: Option<&ConfigurationSetting>,
    ) -> State<'a> {
        let permanent_only = setting.is_some_and(ConfigurationSetting::permanent_only);
        let last = self.overrides.last(path);
        let overridden = last.is_some_and(|record| record != Record::Reset);
        // The host fills in defaults only at the top level.
        let filled = client.filter(|node| {
            let default = |setting| permanent_only || self.is_default(setting, node);
            path.len() == 1 && setting.is_none_or(default)
        });
        let origin = match (saved, client) {
            (Some(_), _) if permanent_only => Origin::Saved,
            (None, _) if permanent_only => Origin::Default,
            _ if overridden => Origin::Session,
            (None, Some(_)) if filled.is_none() => Origin::Session,
            (None, _) => Origin::Default,
            (Some(saved), Some(client)) if same(path, &[saved], &[client]) => Origin::Saved,
            (Some(_), _) => Origin::Session,
        };
        let configured = match origin {
            Origin::Default => None,
            Origin::Saved => saved,
            Origin::Session if last == Some(Record::Removed) => None,
            Origin::Session => client,
        };
        State {
            saved,
            client,
            configured,
            effective: configured.or(filled),
            origin,
            overridden,
            managed: self.managed.hold(path),
        }
    }
}

fn top_level<'a>(nodes: &'a [Node], name: &str) -> Option<&'a Node> {
    nodes.iter().find(|node| node.name == name)
}

/// Whether this value of [`PANE_FRAMES`] or [`FRAME_STYLE`] turns pane frames off.
fn without_frames(node: &Node) -> bool {
    let value = node.arguments.first();
    value.is_some_and(|value| *value == false || *value == "none")
}

/// The nodes at known paths in one layer.
struct Found<'a, 'p> {
    wanted: HashSet<&'p [String]>,
    /// The paths of the nodes to look inside.
    around: HashSet<&'p [String]>,
    nodes: HashMap<Vec<String>, &'a Node>,
}

impl<'a, 'p> Found<'a, 'p> {
    fn new(paths: &'p [Vec<String>]) -> Self {
        let around = paths.iter().flat_map(|path| {
            let ends = 1..path.len();
            ends.map(|end| &path[..end])
        });
        Self {
            wanted: paths.iter().map(Vec::as_slice).collect(),
            around: around.collect(),
            nodes: HashMap::new(),
        }
    }

    fn read(&mut self, nodes: &'a [Node], path: &mut Vec<String>) {
        for node in nodes {
            path.push(key(node));
            if self.wanted.contains(&path[..]) {
                self.nodes.entry(path.clone()).or_insert(node);
            }
            if self.around.contains(&path[..]) {
                self.read(&node.children, path);
            }
            path.pop();
        }
    }
}

/// What one edit record does to its path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Record {
    Set,
    Removed,
    /// Takes back the records before it.
    Reset,
}

/// Edit records by path, to find those around and below an entry without reading them all.
pub(super) struct Records {
    /// The last record at each path, with its place in the order.
    at: HashMap<Vec<Identity>, (usize, Record)>,
    /// The last record below each path that is not a reset.
    below: HashMap<Vec<Identity>, usize>,
}

impl Records {
    pub(super) fn new<'a>(records: impl Iterator<Item = (&'a [String], Record)>) -> Self {
        let (mut at, mut below) = (HashMap::new(), HashMap::new());
        for (index, (path, record)) in records.enumerate() {
            let path = identities(path);
            if record != Record::Reset {
                for end in 1..path.len() {
                    below.insert(path[..end].to_vec(), index);
                }
            }
            at.insert(path, (index, record));
        }
        Self { at, below }
    }

    pub(super) fn overrides(snapshot: &ConfigurationSnapshot) -> Self {
        Self::new(snapshot.overrides.iter().map(|patch| {
            let record = match &patch.node {
                _ if patch.reset => Record::Reset,
                Some(_) => Record::Set,
                None => Record::Removed,
            };
            (&patch.path[..], record)
        }))
    }

    /// The record that decides the entry at this path. One below it counts as a value.
    fn last(&self, path: &[String]) -> Option<Record> {
        let path = identities(path);
        let around = (1..=path.len()).filter_map(|end| self.at.get(&path[..end]).copied());
        let below = self.below.get(&path[..]).map(|&index| (index, Record::Set));
        let last = around.chain(below).max_by_key(|(index, _)| *index);
        last.map(|(_, record)| record)
    }

    /// Whether a record is in force at, around or below this path.
    pub(super) fn hold(&self, path: &[String]) -> bool {
        self.last(path)
            .is_some_and(|record| record != Record::Reset)
    }
}

fn identities(path: &[String]) -> Vec<Identity> {
    let parts = path.iter().enumerate();
    parts
        .map(|(index, part)| part_identity(&path[..index], part))
        .collect()
}

#[cfg(test)]
#[path = "../unit/configuration_inspection.rs"]
mod tests;
