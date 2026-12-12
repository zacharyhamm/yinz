use anyhow::{Context, Result};
use serde_json::Value;
use yinz_types::data::CommandType;

enum Field {
    Key(&'static str),
    Index(&'static str),
}

impl Field {
    fn get_mut(self, value: &mut Value) -> Option<&mut Value> {
        match self {
            Self::Key(key) => value.get_mut(key),
            Self::Index(index) => value.get_mut(index.parse::<usize>().ok()?),
        }
    }

    fn matches(&self, segment: &str) -> bool {
        match self {
            Self::Key(key) | Self::Index(key) => segment == *key,
        }
    }
}

enum CommandSlot {
    Payload,
    Field(Field),
    RunAction(Field),
}

fn command_slot(tag: &str) -> Option<CommandSlot> {
    Some(match tag {
        "Write" => CommandSlot::Payload,
        "FsWrite" => CommandSlot::Field(Field::Key("contents")),
        "WriteToPaneId" => CommandSlot::Field(Field::Index("0")),
        "WebRequest" => CommandSlot::Field(Field::Index("3")),
        "RunAction" => CommandSlot::RunAction(Field::Index("0")),
        _ => return None,
    })
}

enum ActionSlot {
    Bytes(&'static str),
    Wrapper(&'static str),
}

fn action_slot(tag: &str) -> Option<ActionSlot> {
    Some(match tag {
        "Write" | "WriteToPaneId" => ActionSlot::Bytes("bytes"),
        "PaneNameInput" | "TabNameInput" | "SearchInput" => ActionSlot::Bytes("input"),
        "RenameTerminalPane" | "RenamePluginPane" | "RenameTab" | "RenamePaneByPaneId" => {
            ActionSlot::Bytes("name")
        },
        "SkipConfirm" => ActionSlot::Wrapper("action"),
        _ => return None,
    })
}

pub(crate) fn tagged_payload(value: &mut Value) -> Option<(&str, &mut Value)> {
    let object = value.as_object_mut()?;
    if object.len() != 1 {
        return None;
    }
    let (tag, payload) = object.iter_mut().next()?;
    Some((tag, payload))
}

pub(crate) fn command_field(value: &mut Value) -> Option<&mut Value> {
    let (tag, payload) = tagged_payload(value)?;
    match command_slot(tag)? {
        CommandSlot::Payload => Some(payload),
        CommandSlot::Field(field) => field.get_mut(payload),
        CommandSlot::RunAction(field) => action_field(field.get_mut(payload)?),
    }
}

fn action_field(mut value: &mut Value) -> Option<&mut Value> {
    loop {
        let (tag, payload) = tagged_payload(value)?;
        match action_slot(tag)? {
            ActionSlot::Bytes(key) => return payload.get_mut(key),
            ActionSlot::Wrapper(key) => value = payload.get_mut(key)?,
        }
    }
}

/// Whether a path in a bare command uses compact byte markers for binary output.
///
/// This describes wire positions. The command decoder validates the actual Value shape.
pub fn is_compact_command_byte_path(path: &[String]) -> bool {
    let Some((tag, rest)) = path.split_first() else {
        return false;
    };
    match (command_slot(tag), rest) {
        (Some(CommandSlot::Payload), []) => true,
        (Some(CommandSlot::Field(field)), [segment]) => field.matches(segment),
        (Some(CommandSlot::RunAction(field)), [segment, action @ ..]) if field.matches(segment) => {
            action_byte_path(action)
        },
        (None, _) => command_blob_position(path) == Some(CommandBlobPosition::Compact),
        _ => false,
    }
}

fn action_byte_path(mut path: &[String]) -> bool {
    while let [tag, field, rest @ ..] = path {
        match action_slot(tag) {
            Some(ActionSlot::Bytes(key)) => return field == key && rest.is_empty(),
            Some(ActionSlot::Wrapper(key)) if field == key => path = rest,
            _ => return false,
        }
    }
    false
}

fn index(value: &str) -> bool {
    value.parse::<usize>().is_ok()
}

fn comparison(tag: &str) -> bool {
    matches!(tag, "Eq" | "Ne" | "Gt" | "Gte" | "Lt" | "Lte")
}

fn filter_byte_path(path: &[String]) -> bool {
    match path {
        [operation, rest @ ..] if operation == "Not" => filter_byte_path(rest),
        [operation, item, rest @ ..]
            if (operation == "And" || operation == "Or") && index(item) =>
        {
            filter_byte_path(rest)
        },
        [operation, value, blob] if comparison(operation) => value == "1" && blob == "Blob",
        [operation, values, item, blob] if operation == "In" => {
            values == "1" && index(item) && blob == "Blob"
        },
        _ => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CommandBlobPosition {
    Compact,
    LegacyArray,
}

pub(crate) fn command_blob_position(path: &[String]) -> Option<CommandBlobPosition> {
    use CommandBlobPosition::{Compact, LegacyArray};

    let compact = match path {
        [command, def, attrs, attr, default, blob] if command == "DataDefineEntity" => {
            def == "def"
                && attrs == "attrs"
                && index(attr)
                && default == "default"
                && blob == "Blob"
        },
        [command, request, filter, rest @ ..]
            if matches!(command.as_str(), "DataFetch" | "DataCount" | "DataWatch")
                && request == "request"
                && filter == "filter" =>
        {
            filter_byte_path(rest)
        },
        [command, mutations, mutation, kind, rest @ ..]
            if command == "DataApply" && mutations == "mutations" && index(mutation) =>
        {
            match rest {
                [values, item, value, blob]
                    if values == "values" && (kind == "Put" || kind == "Update") =>
                {
                    index(item) && value == "1" && blob == "Blob"
                },
                [filter, operation, value, blob]
                    if kind == "Update"
                        && filter == "filter"
                        && comparison(operation)
                        && value == "1"
                        && blob == "Blob" =>
                {
                    return Some(LegacyArray);
                },
                [filter, rest @ ..]
                    if matches!(kind.as_str(), "Update" | "Delete" | "AssertRows")
                        && filter == "filter" =>
                {
                    filter_byte_path(rest)
                },
                _ => false,
            }
        },
        _ => false,
    };
    compact.then_some(Compact)
}

/// Event and reply paths describe canonical output and, where serde accepts a
/// positional struct, an additional Rust input path. Steel sees only the
/// canonical spelling, with its existing string-based array index matching.
#[derive(Clone, Copy)]
enum Segment {
    Key(&'static str),
    StructField(&'static str, usize),
    TupleIndex(usize, &'static str),
    Each,
}

impl Segment {
    fn matches(self, part: &str) -> bool {
        match self {
            Self::Key(key) | Self::StructField(key, _) | Self::TupleIndex(_, key) => key == part,
            Self::Each => index(part),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Slot {
    CommandStdout,
    CommandStderr,
    WebBody,
    PaneOutput,
    CommandOutput,
    WebChunk,
    RowBlob,
    CatalogDefault,
    FileContents,
    GitMetadata,
    GitConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Location {
    slot: Slot,
    indices: [usize; 2],
}

impl Location {
    pub(crate) fn fixed(slot: Slot) -> Self {
        Self::repeated(slot, 0, 0)
    }

    pub(crate) fn repeated(slot: Slot, outer: usize, inner: usize) -> Self {
        Self {
            slot,
            indices: [outer, inner],
        }
    }
}

pub(crate) struct Descriptor {
    slot: Slot,
    prefix: &'static [Segment],
    path: &'static [Segment],
}

use Segment::{Each, Key, StructField, TupleIndex};

const fn at(slot: Slot, path: &'static [Segment]) -> Descriptor {
    Descriptor {
        slot,
        prefix: &[],
        path,
    }
}

const ROW_BLOB: &[Segment] = &[StructField("rows", 1), Each, Each, Key("Blob")];

const fn row_blob(prefix: &'static [Segment]) -> Descriptor {
    Descriptor {
        slot: Slot::RowBlob,
        prefix,
        path: ROW_BLOB,
    }
}

pub(crate) const EVENT_SLOTS: &[Descriptor] = &[
    at(
        Slot::CommandStdout,
        &[Key("RunCommandResult"), TupleIndex(1, "1")],
    ),
    at(
        Slot::CommandStderr,
        &[Key("RunCommandResult"), TupleIndex(2, "2")],
    ),
    at(
        Slot::WebBody,
        &[Key("WebRequestResult"), TupleIndex(2, "2")],
    ),
    at(Slot::PaneOutput, &[Key("PaneOutput"), Key("data")]),
    at(Slot::CommandOutput, &[Key("RunCommandOutput"), Key("data")]),
    at(
        Slot::WebChunk,
        &[Key("WebRequestStreamChunk"), Key("chunk")],
    ),
    row_blob(&[Key("PluginDataChanged"), Key("rows")]),
];

const FETCH_SLOTS: &[Descriptor] = &[row_blob(&[])];
const WATCH_SLOTS: &[Descriptor] = &[row_blob(&[StructField("rows", 1)])];
const CATALOG_SLOTS: &[Descriptor] = &[at(
    Slot::CatalogDefault,
    &[
        Each,
        StructField("def", 2),
        StructField("attrs", 2),
        Each,
        StructField("default", 6),
        Key("Blob"),
    ],
)];
const GIT_SLOTS: &[Descriptor] = &[
    at(Slot::GitMetadata, &[StructField("metadata", 3)]),
    at(Slot::GitConfig, &[StructField("config", 4)]),
];
const FILE_SLOTS: &[Descriptor] = &[at(Slot::FileContents, &[])];

pub(crate) fn reply_slots(kind: &CommandType) -> &'static [Descriptor] {
    use crate::ReplyModel;
    match crate::reply_model(kind) {
        ReplyModel::FsRead => FILE_SLOTS,
        ReplyModel::DataFetch => FETCH_SLOTS,
        ReplyModel::DataWatch => WATCH_SLOTS,
        ReplyModel::DataCatalog => CATALOG_SLOTS,
        ReplyModel::GitProbe => GIT_SLOTS,
        _ => &[],
    }
}

impl Descriptor {
    fn segments(&self) -> impl Iterator<Item = Segment> + Clone {
        self.prefix.iter().chain(self.path).copied()
    }

    fn matches(&self, path: &[String]) -> bool {
        path.len() == self.prefix.len() + self.path.len()
            && self
                .segments()
                .zip(path)
                .all(|(segment, part)| segment.matches(part))
    }
}

/// Whether a canonical path in a bare event is delivered as bytes.
pub fn is_event_byte_path(path: &[String]) -> bool {
    EVENT_SLOTS.iter().any(|slot| slot.matches(path))
}

/// Whether a success reply to this command has typed byte positions.
pub fn has_typed_reply(kind: &CommandType) -> bool {
    !reply_slots(kind).is_empty()
}

/// Whether a canonical path in a bare success reply is delivered as bytes.
pub fn is_reply_byte_path(kind: &CommandType, path: &[String]) -> bool {
    reply_slots(kind).iter().any(|slot| slot.matches(path))
}

/// Visit exactly the typed leaves present in an owned JSON projection. The
/// surrounding model is validated by serde after extraction.
pub(crate) fn visit_slots(
    value: &mut Value,
    descriptors: &[Descriptor],
    positional: bool,
    mut visit: impl FnMut(Location, &mut Value) -> Result<()>,
) -> Result<()> {
    for descriptor in descriptors {
        walk(
            value,
            descriptor.segments(),
            positional,
            Location::fixed(descriptor.slot),
            0,
            &mut visit,
        )
        .with_context(|| format!("binary slot {:?}", descriptor.slot))?;
    }
    Ok(())
}

fn walk(
    value: &mut Value,
    mut path: impl Iterator<Item = Segment> + Clone,
    positional: bool,
    mut location: Location,
    depth: usize,
    visit: &mut impl FnMut(Location, &mut Value) -> Result<()>,
) -> Result<()> {
    let Some(segment) = path.next() else {
        return visit(location, value);
    };
    let child = match segment {
        Key(key) => value.get_mut(key),
        StructField(_, index) if positional && value.is_array() => value.get_mut(index),
        StructField(key, _) => value.get_mut(key),
        TupleIndex(index, _) => value.get_mut(index),
        Each => {
            if let Some(items) = value.as_array_mut() {
                for (index, item) in items.iter_mut().enumerate() {
                    location.indices[depth] = index;
                    walk(item, path.clone(), positional, location, depth + 1, visit)?;
                }
            }
            return Ok(());
        },
    };
    if let Some(child) = child {
        walk(child, path, positional, location, depth, visit)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn event_paths() -> Vec<String> {
    EVENT_SLOTS
        .iter()
        .map(|descriptor| {
            descriptor
                .segments()
                .map(|segment| match segment {
                    Key(key) | StructField(key, _) | TupleIndex(_, key) => format!("/{key}"),
                    Each => "/*".to_owned(),
                })
                .collect()
        })
        .collect()
}
