//! Bare plugin events, including the host's compact byte and pane ID projections.

use std::{borrow::Cow, collections::BTreeMap, path::PathBuf};

use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use yinz_types::{
    command::PaneTarget,
    compact_bytes::MAX_BYTES,
    data::{Event, HookPayload, KeybindsVec, PaneContents, PaneId, PaneInfo},
    input::actions::Action,
    pane_tabs::PaneTabsInfo,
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
                .or_else(|_| serde_json::to_value(json_form(event)))
                .context("projecting event")
        },
    };
    insert(scaffold, EVENT_SLOTS, buffers, false)
}

/// The event in the form that JSON can carry, for an event that serde has refused. A path that is
/// not UTF-8 is in its `to_string_lossy()` form, and an action that JSON cannot carry is in
/// its form for plugin events. One key binding or folder must not cost its plugin all the rest.
pub fn json_form(event: &Event) -> Event {
    let mut event = event.clone();
    match &mut event {
        Event::UserAction(action, ..) | Event::ActionComplete(action, ..) => {
            project_action(action);
        },
        Event::InitialKeybinds(keybinds) => project_keybinds(keybinds),
        Event::ModeUpdate(mode) => {
            project_keybinds(&mut mode.keybinds);
            [&mut mode.editor, &mut mode.shell]
                .into_iter()
                .flatten()
                .for_each(make_readable);
        },
        Event::CwdChanged(_, path, _)
        | Event::HostFolderChanged(path)
        | Event::Hook {
            payload: HookPayload::PaneExit {
                cwd: Some(path), ..
            },
            ..
        } => make_readable(path),
        Event::FileSystemCreate(files)
        | Event::FileSystemRead(files)
        | Event::FileSystemUpdate(files)
        | Event::FileSystemDelete(files) => {
            files.iter_mut().for_each(|(path, _)| make_readable(path));
        },
        Event::PaneUpdate(manifest) => manifest
            .panes
            .values_mut()
            .flatten()
            .for_each(make_pane_paths_readable),
        Event::PaneTabsUpdate(groups) => groups.iter_mut().for_each(make_tab_paths_readable),
        Event::SessionUpdate(sessions, _) => sessions
            .iter_mut()
            .flat_map(|session| session.panes.panes.values_mut())
            .flatten()
            .for_each(make_pane_paths_readable),
        _ => {},
    }
    event
}

fn project_keybinds(keybinds: &mut KeybindsVec) {
    keybinds
        .iter_mut()
        .flat_map(|(_, bindings)| bindings)
        .flat_map(|(_, actions)| actions)
        .for_each(project_action);
}

fn project_action(action: &mut Action) {
    if let Cow::Owned(projected) = action.for_plugin_event() {
        *action = projected;
    }
}

/// Put the paths of a pane that are not UTF-8 in their `to_string_lossy()` form.
pub fn make_pane_paths_readable(pane: &mut PaneInfo) {
    if let PaneTarget::Bubblewrap { root } = &mut pane.process.target {
        make_readable(root);
    }
    if let Some(tabs) = &mut pane.pane_tabs {
        make_tab_paths_readable(tabs);
    }
}

fn make_tab_paths_readable(group: &mut PaneTabsInfo) {
    group
        .tabs
        .iter_mut()
        .filter_map(|tab| tab.descriptor.initial_cwd.as_mut())
        .for_each(make_readable);
}

fn make_readable(path: &mut PathBuf) {
    if let Cow::Owned(readable) = path.to_string_lossy() {
        *path = readable.into();
    }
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
