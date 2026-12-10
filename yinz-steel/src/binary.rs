//! Compact transport for fields whose host API type is a byte sequence.
//!
//! The marker is interpreted only at those typed positions. Ordinary JSON, including objects
//! with the same key, always crosses the general bridge unchanged.

#[cfg(test)]
#[path = "unit/binary_command.rs"]
mod command;
pub use yinz_plugin_protocol::decode_command;

use anyhow::Result;
use serde_json::Value;
use steel::rvals::SteelVal;

pub use yinz_types::compact_bytes::{MARKER, MAX_BYTES};

pub fn encode(bytes: &[u8]) -> Result<Value> {
    Ok(yinz_types::compact_bytes::encode(bytes)?)
}

pub fn decode(value: &Value) -> Result<Vec<u8>> {
    Ok(yinz_types::compact_bytes::decode(value)?)
}

pub(crate) fn reply(command: &Value, value: &Value) -> Result<SteelVal> {
    let command = command
        .get("__yinz_runtime")
        .and_then(|value| value.get("command"))
        .unwrap_or(command);
    let name = command
        .as_object()
        .and_then(|command| command.keys().next())
        .map(String::as_str);
    match name {
        Some("FsRead") => crate::bridge::to_typed(value, |path| path.is_empty()),
        Some("GetPaneGitProbe") => crate::bridge::to_typed(
            value,
            |path| matches!(path, [field] if field == "metadata" || field == "config"),
        ),
        Some("DataFetch") => crate::bridge::to_typed(value, rows_byte_path),
        Some("DataWatch") => crate::bridge::to_typed(value, |path| {
            path.first().is_some_and(|key| key == "rows") && rows_byte_path(&path[1..])
        }),
        Some("DataCatalog") => crate::bridge::to_typed(value, catalog_byte_path),
        _ => crate::to_scheme(value),
    }
}

pub(crate) fn event(value: &Value) -> Result<SteelVal> {
    crate::bridge::to_typed(value, |path| match path {
        [event, field] => match event.as_str() {
            "PaneOutput" | "RunCommandOutput" => field == "data",
            "WebRequestStreamChunk" => field == "chunk",
            "RunCommandResult" => field == "1" || field == "2",
            "WebRequestResult" => field == "2",
            _ => false,
        },
        [event, rows, rest @ ..] if event == "PluginDataChanged" && rows == "rows" => {
            rows_byte_path(rest)
        },
        _ => false,
    })
}

fn rows_byte_path(path: &[String]) -> bool {
    matches!(path, [rows, row, column, blob] if rows == "rows" && index(row) && index(column) && blob == "Blob")
}
fn index(value: &str) -> bool {
    value.parse::<usize>().is_ok()
}
fn catalog_byte_path(path: &[String]) -> bool {
    matches!(path, [entity, def, attrs, attr, default, blob] if index(entity) && def == "def" && attrs == "attrs" && index(attr) && default == "default" && blob == "Blob")
}
pub(crate) fn decode_utf8(value: SteelVal) -> Result<String> {
    match value {
        SteelVal::ByteVector(bytes) => bytes.with_bytes(|bytes| {
            anyhow::ensure!(bytes.len() <= MAX_BYTES, "UTF-8 input exceeds 64 MiB");
            Ok(String::from_utf8_lossy(bytes).into_owned())
        }),
        _ => Ok(String::from_utf8_lossy(&decode(&crate::from_scheme(&value)?)?).into_owned()),
    }
}

// Paths are validated by the host's typed PluginCommand/Action decoder as well.
pub(crate) fn command_byte_path(path: &[String]) -> bool {
    let path = if path.first().is_some_and(|part| part == "__yinz_runtime") {
        if path.get(1).is_some_and(|part| part == "command") {
            &path[2..]
        } else {
            return false;
        }
    } else {
        path
    };
    yinz_plugin_protocol::is_compact_command_byte_path(path)
}

/// Expand typed binary fields for harnesses that record ordinary JSON commands.
/// Other fields, including subscription ordering and marker-shaped user data, stay unchanged.
pub fn expand_command_bytes(mut command: Value) -> Result<Value> {
    fn expand(value: &mut Value, path: &mut Vec<String>) -> Result<()> {
        anyhow::ensure!(path.len() <= 64, "command nesting exceeds 64");
        if command_byte_path(path) && value.is_object() {
            *value = serde_json::to_value(decode(value)?)?;
            return Ok(());
        }
        match value {
            Value::Array(values) => {
                for (index, value) in values.iter_mut().enumerate() {
                    path.push(index.to_string());
                    expand(value, path)?;
                    path.pop();
                }
            },
            Value::Object(values) => {
                for (key, value) in values.iter_mut() {
                    path.push(key.clone());
                    expand(value, path)?;
                    path.pop();
                }
            },
            _ => {},
        }
        Ok(())
    }
    expand(&mut command, &mut Vec::new())?;
    Ok(command)
}
