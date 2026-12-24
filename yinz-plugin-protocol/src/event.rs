//! Bare plugin events, including the host's compact byte and pane ID projections.

use std::{borrow::Cow, collections::BTreeMap};

use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use yinz_types::{
    compact_bytes::MAX_BYTES,
    data::{Event, ModeInfo, PaneContents, PaneId},
    input::actions::Action,
};

use crate::{
    binary_data::{extract, finish, insert, project_rows, restore_rows, take, Bindings},
    positions::{tagged_payload, Location, Slot, EVENT_SLOTS},
};

/// Encode an event with compact markers at its typed binary positions.
pub fn encode_event(event: &Event) -> Result<Value> {
    encode(event).context("serializing plugin event")
}

fn encode(event: &Event) -> Result<Value> {
    let mut buffers = Bindings::new();
    let mut bind = |slot, bytes| {
        buffers.insert(Location::fixed(slot), bytes);
    };
    let scaffold = match event {
        Event::RunCommandResult(code, stdout, stderr, context) => {
            bind(Slot::CommandStdout, stdout.as_slice());
            bind(Slot::CommandStderr, stderr.as_slice());
            json!({"RunCommandResult": [code, [], [], context]})
        },
        Event::WebRequestResult(status, headers, body, context) => {
            bind(Slot::WebBody, body.as_slice());
            json!({"WebRequestResult": [status, headers, [], context]})
        },
        Event::PaneOutput {
            pane_id,
            data,
            context,
        } => {
            bind(Slot::PaneOutput, data.as_slice());
            json!({"PaneOutput": {"pane_id": pane_id, "data": [], "context": context}})
        },
        Event::RunCommandOutput {
            data,
            stderr,
            context,
        } => {
            bind(Slot::CommandOutput, data.as_slice());
            json!({"RunCommandOutput": {"data": [], "stderr": stderr, "context": context}})
        },
        Event::WebRequestStreamChunk {
            stream_id,
            chunk,
            done,
            error,
        } => {
            bind(Slot::WebChunk, chunk.as_slice());
            json!({"WebRequestStreamChunk": {
                "stream_id": stream_id, "chunk": [], "done": done, "error": error,
            }})
        },
        Event::PluginDataChanged {
            watch_id,
            rows,
            truncated,
        } => {
            let (rows, row_buffers) = project_rows(rows)?;
            buffers = row_buffers;
            json!({"PluginDataChanged": {"watch_id": watch_id, "rows": rows, "truncated": truncated}})
        },
        Event::PaneRenderReport(panes) => {
            let panes: BTreeMap<_, _> = panes
                .iter()
                .map(|(pane_id, contents)| (pane_id.to_string(), contents))
                .collect();
            return serde_json::to_value(panes)
                .map(|panes| json!({"PaneRenderReport": panes}))
                .context("projecting pane render report");
        },
        _ => {
            return serde_json::to_value(event)
                .or_else(|error| match project_actions(event) {
                    Some(event) => serde_json::to_value(event),
                    None => Err(error),
                })
                .context("projecting event")
        },
    };
    insert(scaffold, EVENT_SLOTS, buffers, false)
}

/// The event with its actions in the form that JSON can carry. One key binding must not cost
/// its plugin every other binding.
fn project_actions(event: &Event) -> Option<Event> {
    let mut event = event.clone();
    let project = |action: &mut Action| {
        if let Cow::Owned(projected) = action.for_plugin_event() {
            *action = projected;
        }
    };
    match &mut event {
        Event::UserAction(action, ..) | Event::ActionComplete(action, ..) => project(action),
        Event::InitialKeybinds(keybinds) | Event::ModeUpdate(ModeInfo { keybinds, .. }) => keybinds
            .iter_mut()
            .flat_map(|(_, bindings)| bindings)
            .flat_map(|(_, actions)| actions)
            .for_each(project),
        _ => return None,
    }
    Some(event)
}

/// Decode an owned bare event with compact markers or legacy arrays in typed fields.
pub fn decode_event(value: Value) -> Result<Event> {
    decode_with_limit(value, MAX_BYTES).context("decoding plugin event")
}

pub(crate) fn decode_with_limit(mut value: Value, limit: usize) -> Result<Event> {
    if let Some(("PaneRenderReport", panes)) = tagged_payload(&mut value) {
        let panes: BTreeMap<String, PaneContents> =
            serde_json::from_value(panes.take()).context("decoding pane render report")?;
        return panes
            .into_iter()
            .map(|(key, contents)| {
                let id = key
                    .parse::<PaneId>()
                    .map_err(|error| anyhow!("invalid pane key {key:?}: {error}"))?;
                ensure!(id.to_string() == key, "noncanonical pane key {key:?}");
                Ok((id, contents))
            })
            .collect::<Result<_>>()
            .map(Event::PaneRenderReport);
    }
    let mut buffers = extract(&mut value, EVENT_SLOTS, limit, false)?;
    let mut event = serde_json::from_value(value).context("decoding event fields")?;
    let mut field = |slot| take(&mut buffers, Location::fixed(slot));
    match &mut event {
        Event::RunCommandResult(_, stdout, stderr, _) => {
            *stdout = field(Slot::CommandStdout)?;
            *stderr = field(Slot::CommandStderr)?;
        },
        Event::WebRequestResult(_, _, body, _) => *body = field(Slot::WebBody)?,
        Event::PaneOutput { data, .. } => *data = field(Slot::PaneOutput)?,
        Event::RunCommandOutput { data, .. } => *data = field(Slot::CommandOutput)?,
        Event::WebRequestStreamChunk { chunk, .. } => *chunk = field(Slot::WebChunk)?,
        Event::PluginDataChanged { rows, .. } => restore_rows(rows, &mut buffers)?,
        _ => {},
    }
    finish(&buffers)?;
    Ok(event)
}
