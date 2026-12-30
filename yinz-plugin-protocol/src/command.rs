//! Decode compact byte fields without constructing a JSON value for every byte.

use crate::positions::command_field;
use anyhow::{Context, Result};
use serde_json::Value;
use yinz_types::{data::PluginCommand, input::actions::Action};

/// Decode an owned, bare command, preserving the legacy serde input shapes.
pub fn decode_command(mut value: Value) -> Result<PluginCommand> {
    let bytes = if let Some(field) = command_field(&mut value) {
        if field.is_object() {
            let bytes = yinz_types::compact_bytes::decode(field).context("decode command bytes")?;
            *field = Value::Array(Vec::new());
            Some(bytes)
        } else {
            None
        }
    } else {
        None
    };
    let mut command: PluginCommand =
        serde_json::from_value(value).context("decode plugin command")?;
    if let Some(bytes) = bytes {
        *command_bytes(&mut command).context("missing decoded command byte field")? = bytes;
    }
    Ok(command)
}

pub(crate) fn command_bytes(command: &mut PluginCommand) -> Option<&mut Vec<u8>> {
    match command {
        PluginCommand::Write(bytes)
        | PluginCommand::WriteToPaneId(bytes, _)
        | PluginCommand::WebRequest(_, _, _, bytes, _, _, _)
        | PluginCommand::FsWrite {
            contents: bytes, ..
        } => Some(bytes),
        PluginCommand::RunAction(action, _) => action_bytes(action),
        _ => None,
    }
}

pub(crate) fn action_bytes(mut action: &mut Action) -> Option<&mut Vec<u8>> {
    loop {
        match action {
            Action::Write { bytes, .. } | Action::WriteToPaneId { bytes, .. } => {
                return Some(bytes)
            },
            Action::PaneNameInput { input }
            | Action::TabNameInput { input }
            | Action::SearchInput { input } => return Some(input),
            Action::RenameTerminalPane { name, .. }
            | Action::RenamePluginPane { name, .. }
            | Action::RenameTab { name, .. }
            | Action::RenamePaneByPaneId { name, .. } => return Some(name),
            Action::SkipConfirm { action: inner } => action = inner,
            _ => return None,
        }
    }
}
