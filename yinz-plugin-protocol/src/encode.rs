use crate::{
    command::command_bytes,
    positions::{command_blob_position, command_field, tagged_payload, CommandBlobPosition},
    validate_command_native_metadata,
};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::fmt;
use yinz_types::{
    compact_bytes::{self, MAX_BYTES},
    data::{CommandType, ContextMenuItem, PluginCommand},
    plugin_data::{DataValue, Mutation, Pred},
};

/// Encode an owned command as a bare JSON value for [`crate::decode_command`].
///
/// Native-only metadata, nonfinite typed numbers and oversized compact payloads or
/// typed Blobs produce errors. The host receives the actor separately and applies
/// service-specific rules, including timer scheduling.
pub fn encode_command(mut command: PluginCommand) -> Result<Value> {
    validate_command_native_metadata(&command)?;
    let kind = CommandType::from(&command);

    if let PluginCommand::SetTimeout(seconds) = &command {
        ensure!(
            seconds.get().is_finite(),
            "SetTimeout: expected finite seconds"
        );
    }
    let bytes = command_bytes(&mut command)
        .map(|bytes| compact_marker(bytes).with_context(|| format!("encode {kind} bytes")))
        .transpose()?;
    let blobs = stage_data(&mut command, &kind)?;

    // Let the oversized legacy Blob fixture detect entry before serde allocates an array.
    #[cfg(test)]
    ensure!(
        !REJECT_PROJECTION.get(),
        "command reached the JSON projection"
    );
    let mut wire = serde_json::to_value(&command).with_context(|| format!("encode {kind}"))?;

    if let Some(marker) = bytes {
        let field = command_field(&mut wire)
            .with_context(|| format!("{kind}: missing command byte field"))?;
        replace_placeholder(field, marker).with_context(|| format!("{kind} byte field"))?;
    }
    for (path, marker) in blobs {
        let field = wire
            .pointer_mut(&path.pointer())
            .with_context(|| format!("{path}: missing Blob field"))?;
        replace_placeholder(field, marker).with_context(|| path.to_string())?;
    }
    if let PluginCommand::SetContextMenu { items, .. } = &command {
        encode_menu_actions(&mut wire, items)?;
    }
    Ok(wire)
}

#[cfg(test)]
thread_local! {
    pub(crate) static REJECT_PROJECTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn compact_marker(bytes: &mut Vec<u8>) -> Result<Value> {
    let marker = compact_bytes::encode(bytes).context("encode compact payload")?;
    *bytes = Vec::new();
    Ok(marker)
}

fn replace_placeholder(field: &mut Value, marker: Value) -> Result<()> {
    ensure!(
        field.as_array().is_some_and(Vec::is_empty),
        "expected an empty byte array"
    );
    *field = marker;
    Ok(())
}

fn encode_menu_actions(wire: &mut Value, items: &[ContextMenuItem]) -> Result<()> {
    let (_, payload) = tagged_payload(wire)
        .filter(|(tag, _)| *tag == "SetContextMenu")
        .context("SetContextMenu: expected a tagged payload")?;
    let projected_items = payload
        .get_mut("items")
        .and_then(Value::as_array_mut)
        .context("SetContextMenu: expected an items array")?;
    ensure!(
        projected_items.len() == items.len(),
        "SetContextMenu: unexpected items length"
    );
    for (index, (item, projected)) in items.iter().zip(projected_items).enumerate() {
        let object = projected
            .as_object_mut()
            .with_context(|| format!("SetContextMenu.items[{index}]: expected an object"))?;
        // ContextMenuItem omits actions in events. Only the command includes them.
        if !item.actions.is_empty() {
            let actions = item
                .actions
                .iter()
                .enumerate()
                .map(|(action_index, action)| {
                    serde_json::to_value(action).with_context(|| {
                        format!("SetContextMenu.items[{index}].actions[{action_index}]")
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            object.insert("actions".into(), Value::Array(actions));
        }
    }
    Ok(())
}

// Segments here are canonical keys and decimal indices from the typed model.
// All keys are static and require no JSON pointer escaping.
#[derive(Clone)]
struct Path(Vec<String>);

impl Path {
    fn with(&mut self, suffix: &[&str], stage: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        let depth = self.0.len();
        self.0.extend(suffix.iter().map(|part| (*part).to_owned()));
        let result = stage(self);
        self.0.truncate(depth);
        result
    }

    fn pointer(&self) -> String {
        format!("/{}", self.0.join("/"))
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, part) in self.0.iter().enumerate() {
            if part.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                write!(f, "[{part}]")?;
            } else if index == 0 {
                f.write_str(part)?;
            } else {
                write!(f, ".{part}")?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct StagedBlobs(Vec<(Path, Value)>);

impl StagedBlobs {
    fn value(&mut self, path: &mut Path, value: &mut DataValue) -> Result<()> {
        match value {
            DataValue::Real(number) => {
                ensure!(number.is_finite(), "{path}.Real: expected a finite number");
            },
            DataValue::Blob(bytes) => path.with(&["Blob"], |path| {
                ensure!(
                    bytes.len() <= MAX_BYTES,
                    "{path}: binary payload exceeds 64 MiB"
                );
                match command_blob_position(&path.0)
                    .with_context(|| format!("{path}: unknown typed Blob position"))?
                {
                    CommandBlobPosition::Compact => self.0.push((
                        path.clone(),
                        compact_marker(bytes).with_context(|| path.to_string())?,
                    )),
                    CommandBlobPosition::LegacyArray => (),
                }
                Ok(())
            })?,
            _ => (),
        }
        Ok(())
    }

    fn values(&mut self, path: &mut Path, values: &mut [(String, DataValue)]) -> Result<()> {
        for (index, (_, value)) in values.iter_mut().enumerate() {
            path.with(&["values", &index.to_string(), "1"], |path| {
                self.value(path, value)
            })?;
        }
        Ok(())
    }

    fn filter(&mut self, path: &mut Path, pred: &mut Pred) -> Result<()> {
        let (op, value) = match pred {
            Pred::Eq(_, value) => ("Eq", value),
            Pred::Ne(_, value) => ("Ne", value),
            Pred::Gt(_, value) => ("Gt", value),
            Pred::Gte(_, value) => ("Gte", value),
            Pred::Lt(_, value) => ("Lt", value),
            Pred::Lte(_, value) => ("Lte", value),
            Pred::In(_, values) => {
                for (index, value) in values.iter_mut().enumerate() {
                    path.with(&["In", "1", &index.to_string()], |path| {
                        self.value(path, value)
                    })?;
                }
                return Ok(());
            },
            Pred::And(children) => return self.branches(path, "And", children),
            Pred::Or(children) => return self.branches(path, "Or", children),
            Pred::Not(pred) => return path.with(&["Not"], |path| self.filter(path, pred)),
            Pred::IsNull(_) | Pred::NotNull(_) | Pred::Prefix(..) | Pred::Contains(..) => {
                return Ok(())
            },
        };
        path.with(&[op, "1"], |path| self.value(path, value))
    }

    fn branches(&mut self, path: &mut Path, op: &str, children: &mut [Pred]) -> Result<()> {
        for (index, child) in children.iter_mut().enumerate() {
            path.with(&[op, &index.to_string()], |path| self.filter(path, child))?;
        }
        Ok(())
    }

    fn mutation(&mut self, path: &mut Path, mutation: &mut Mutation) -> Result<()> {
        match mutation {
            Mutation::Put { values, .. } => path.with(&["Put"], |path| self.values(path, values)),
            Mutation::Update { filter, values, .. } => path.with(&["Update"], |path| {
                path.with(&["filter"], |path| self.filter(path, filter))?;
                self.values(path, values)
            }),
            Mutation::Delete { filter, .. } => {
                path.with(&["Delete", "filter"], |path| self.filter(path, filter))
            },
            Mutation::AssertRows { filter, .. } => {
                path.with(&["AssertRows", "filter"], |path| self.filter(path, filter))
            },
        }
    }
}

fn stage_data(command: &mut PluginCommand, kind: &CommandType) -> Result<Vec<(Path, Value)>> {
    let mut staged = StagedBlobs::default();
    match command {
        PluginCommand::DataDefineEntity { def, .. } => {
            let mut path = Path(vec![
                "DataDefineEntity".into(),
                "def".into(),
                "attrs".into(),
            ]);
            for (index, attr) in def.attrs.iter_mut().enumerate() {
                if let Some(value) = &mut attr.default {
                    path.with(&[&index.to_string(), "default"], |path| {
                        staged.value(path, value)
                    })?;
                }
            }
        },
        PluginCommand::DataFetch { request }
        | PluginCommand::DataCount { request }
        | PluginCommand::DataWatch { request, .. } => {
            if let Some(filter) = &mut request.filter {
                let mut path = Path(vec![kind.to_string(), "request".into(), "filter".into()]);
                staged.filter(&mut path, filter)?;
            }
        },
        PluginCommand::DataApply { mutations, .. } => {
            let mut path = Path(vec!["DataApply".into(), "mutations".into()]);
            for (index, mutation) in mutations.iter_mut().enumerate() {
                path.with(&[&index.to_string()], |path| {
                    staged.mutation(path, mutation)
                })?;
            }
        },
        _ => (),
    }
    Ok(staged.0)
}
