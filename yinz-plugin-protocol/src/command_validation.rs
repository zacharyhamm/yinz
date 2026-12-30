use anyhow::{ensure, Result};
use std::fmt;
use yinz_types::{
    data::{
        CommandOrPlugin, InputMode, KeyWithModifier, OriginatingPlugin, PluginCommand, WarpedPane,
        WarpedTab,
    },
    input::{
        actions::Action,
        command::RunCommandAction,
        layout::{FloatingPaneLayout, Run, SwapFloatingLayout, SwapTiledLayout, TiledPaneLayout},
    },
    internal_ids::ClientId,
};

/// Reject native-only metadata that the established plugin command wire would discard.
///
/// [`crate::encode_command`] calls this on the borrowed command before staging bytes or
/// serializing the wire value. Errors identify the command, nested variant and field.
/// Collection indices are zero-based, including constraint values in map iteration order.
///
/// Success covers native metadata only. The encoder handles serialization, scalar finiteness
/// and per-payload byte limits. The host handles selector resolution and permissions.
pub fn validate_command_native_metadata(command: &PluginCommand) -> Result<()> {
    let mut path = Path::default();
    match command {
        PluginCommand::DisconnectConfirmedClients(ids) => {
            for id in ids {
                validate_client_id(&path, "DisconnectConfirmedClients", Some(*id))?;
            }
            Ok(())
        },
        PluginCommand::GetClientTimezone { client_id } => {
            validate_client_id(&path, "GetClientTimezone.client_id", *client_id)
        },
        PluginCommand::GetLocalUtcOffset { client_id, .. } => {
            validate_client_id(&path, "GetLocalUtcOffset.client_id", *client_id)
        },
        PluginCommand::RunAction(action, _) => path.with(&[Field("RunAction"), Index(0)], |path| {
            validate_action(path, action)
        }),
        PluginCommand::RebindKeys { keys_to_rebind, .. } => {
            validate_rebound_keys(&mut path, "RebindKeys.keys_to_rebind", keys_to_rebind)
        },
        PluginCommand::RebindKeysGuarded {
            keys_to_rebind,
            expected,
            ..
        } => {
            validate_rebound_keys(
                &mut path,
                "RebindKeysGuarded.keys_to_rebind",
                keys_to_rebind,
            )?;
            for (mode, (_, bindings)) in expected.keybinds.iter().enumerate() {
                for (binding, (_, actions)) in bindings.iter().enumerate() {
                    for (index, action) in actions.iter().enumerate() {
                        path.with(
                            &[
                                Field("RebindKeysGuarded.expected.keybinds"),
                                Index(mode),
                                Index(1),
                                Index(binding),
                                Index(1),
                                Index(index),
                            ],
                            |path| validate_action(path, action),
                        )?;
                    }
                }
            }
            Ok(())
        },
        PluginCommand::SetInputLayer { layer: Some(layer) } => {
            for (binding_index, binding) in layer.bindings.iter().enumerate() {
                for (index, action) in binding.actions.iter().enumerate() {
                    path.with(
                        &[
                            Field("SetInputLayer.layer.bindings"),
                            Index(binding_index),
                            Field("actions"),
                            Index(index),
                        ],
                        |path| validate_action(path, action),
                    )?;
                }
            }
            Ok(())
        },
        PluginCommand::SetContextMenu { items, .. } => {
            for (item_index, item) in items.iter().enumerate() {
                for (index, action) in item.actions.iter().enumerate() {
                    path.with(
                        &[
                            Field("SetContextMenu.items"),
                            Index(item_index),
                            Field("actions"),
                            Index(index),
                        ],
                        |path| validate_action(path, action),
                    )?;
                }
            }
            Ok(())
        },
        _ => Ok(()),
    }
}

fn validate_rebound_keys(
    path: &mut Path,
    field: &'static str,
    keys_to_rebind: &[(InputMode, KeyWithModifier, Vec<Action>)],
) -> Result<()> {
    for (binding, (_, _, actions)) in keys_to_rebind.iter().enumerate() {
        for (index, action) in actions.iter().enumerate() {
            path.with(
                &[Field(field), Index(binding), Index(2), Index(index)],
                |path| validate_action(path, action),
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Segment {
    Field(&'static str),
    Index(usize),
}
use Segment::{Field, Index};

#[derive(Default)]
struct Path(Vec<Segment>);

impl Path {
    fn with(
        &mut self,
        suffix: &[Segment],
        check: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let depth = self.0.len();
        self.0.extend_from_slice(suffix);
        let result = check(self);
        self.0.truncate(depth);
        result
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (position, segment) in self.0.iter().enumerate() {
            match segment {
                Field(field) => {
                    if position != 0 {
                        f.write_str(".")?;
                    }
                    f.write_str(field)?;
                },
                Index(index) => write!(f, "[{index}]")?,
            }
        }
        Ok(())
    }
}

fn validate_client_id(path: &Path, suffix: &str, client_id: Option<ClientId>) -> Result<()> {
    ensure!(
        client_id.and_then(ClientId::generation).is_none(),
        "{path}{suffix}: attachment generation is native-only"
    );
    Ok(())
}

fn validate_origin(path: &Path, origin: Option<&OriginatingPlugin>) -> Result<()> {
    validate_client_id(
        path,
        ".originating_plugin.client_id",
        origin.map(|origin| origin.client_id),
    )
}

fn validate_action_command(
    path: &mut Path,
    field: &'static str,
    command: Option<&RunCommandAction>,
) -> Result<()> {
    if let Some(command) = command {
        path.with(&[Field(field)], |path| {
            validate_origin(path, command.originating_plugin.as_ref())
        })?;
    }
    Ok(())
}

fn validate_action(path: &mut Path, mut action: &Action) -> Result<()> {
    while let Action::SkipConfirm { action: inner } = action {
        path.0.push(Field("SkipConfirm.action"));
        action = inner;
    }
    match action {
        Action::EditFile { payload, .. } => path.with(&[Field("EditFile.payload")], |path| {
            validate_origin(path, payload.originating_plugin.as_ref())
        }),
        Action::Run { command, .. } => validate_action_command(path, "Run.command", Some(command)),
        Action::NewBlockingPane { command, .. } => {
            validate_action_command(path, "NewBlockingPane.command", command.as_ref())
        },
        Action::NewFloatingPane { command, .. } => {
            validate_action_command(path, "NewFloatingPane.command", command.as_ref())
        },
        Action::NewTiledPane { command, .. } => {
            validate_action_command(path, "NewTiledPane.command", command.as_ref())
        },
        Action::NewInPlacePane { command, .. } => {
            validate_action_command(path, "NewInPlacePane.command", command.as_ref())
        },
        Action::NewStackedPane { command, .. } => {
            validate_action_command(path, "NewStackedPane.command", command.as_ref())
        },
        Action::NewTab {
            initial_panes,
            tiled_layout,
            floating_layouts,
            swap_tiled_layouts,
            swap_floating_layouts,
            ..
        } => path.with(&[Field("NewTab")], |path| {
            for (index, pane) in initial_panes.iter().flatten().enumerate() {
                if let CommandOrPlugin::Command(command) = pane {
                    path.with(
                        &[Field("initial_panes"), Index(index), Field("Command")],
                        |path| validate_origin(path, command.originating_plugin.as_ref()),
                    )?;
                }
            }
            validate_tab_layouts(
                path,
                tiled_layout.as_ref(),
                floating_layouts,
                swap_tiled_layouts.as_deref(),
                swap_floating_layouts.as_deref(),
            )
        }),
        Action::OverrideLayout { tabs, .. } => {
            for (index, tab) in tabs.iter().enumerate() {
                path.with(&[Field("OverrideLayout.tabs"), Index(index)], |path| {
                    validate_tab_layouts(
                        path,
                        Some(&tab.tiled_layout),
                        &tab.floating_layouts,
                        tab.swap_tiled_layouts.as_deref(),
                        tab.swap_floating_layouts.as_deref(),
                    )
                })?;
            }
            Ok(())
        },
        Action::AdoptPane { payload, .. } => {
            walk(path, Some("AdoptPane.payload"), Node::Pane(payload))
        },
        Action::AdoptTab { payload } => walk(path, Some("AdoptTab.payload"), Node::Tab(payload)),
        _ => Ok(()),
    }
}

fn validate_tab_layouts(
    path: &mut Path,
    tiled: Option<&TiledPaneLayout>,
    floating: &[FloatingPaneLayout],
    swap_tiled: Option<&[SwapTiledLayout]>,
    swap_floating: Option<&[SwapFloatingLayout]>,
) -> Result<()> {
    if let Some(tiled) = tiled {
        walk(path, Some("tiled_layout"), Node::Tiled(tiled))?;
    }
    path.with(&[Field("floating_layouts")], |path| {
        validate_floating(path, floating)
    })?;
    for (swap, (layouts, _)) in swap_tiled.into_iter().flatten().enumerate() {
        for (constraint, layout) in layouts.values().enumerate() {
            path.with(
                &[
                    Field("swap_tiled_layouts"),
                    Index(swap),
                    Index(0),
                    Index(constraint),
                ],
                |path| walk(path, None, Node::Tiled(layout)),
            )?;
        }
    }
    for (swap, (layouts, _)) in swap_floating.into_iter().flatten().enumerate() {
        for (constraint, panes) in layouts.values().enumerate() {
            path.with(
                &[
                    Field("swap_floating_layouts"),
                    Index(swap),
                    Index(0),
                    Index(constraint),
                ],
                |path| validate_floating(path, panes),
            )?;
        }
    }
    Ok(())
}

fn validate_layout_run(path: &mut Path, location: &[Segment], run: Option<&Run>) -> Result<()> {
    if let Some(Run::Command(command)) = run {
        path.with(location, |path| {
            path.with(&[Field("Command")], |path| {
                validate_origin(path, command.originating_plugin.as_ref())
            })
        })?;
    }
    Ok(())
}

fn validate_floating(path: &mut Path, panes: &[FloatingPaneLayout]) -> Result<()> {
    for (index, pane) in panes.iter().enumerate() {
        validate_layout_run(path, &[Index(index), Field("run")], pane.run.as_ref())?;
    }
    Ok(())
}

fn validate_warped_pane(path: &mut Path, pane: &WarpedPane) -> Result<()> {
    ensure!(
        pane.terminal_state_warning.is_none(),
        "{path}.terminal_state_warning: field is native-only"
    );
    ensure!(
        pane.recovery_output.is_empty(),
        "{path}.recovery_output: field is native-only"
    );
    if let Some(tracking) = &pane.agent_tracking {
        for (index, turn) in tracking.events.turns.iter().enumerate() {
            ensure!(turn.payload_loss_sequence.is_none(), "{path}.agent_tracking.events.turns[{index}].payload_loss_sequence: field is native-only");
        }
    }
    if let Some(held) = &pane.held {
        path.with(&[Field("held.command")], |path| {
            validate_origin(path, held.command.originating_plugin.as_ref())
        })?;
    }
    if let Some(remote) = &pane.remote {
        path.with(&[Field("remote.cmd")], |path| {
            validate_origin(path, remote.cmd.originating_plugin.as_ref())
        })?;
    }
    Ok(())
}

enum Node<'a> {
    Tiled(&'a TiledPaneLayout),
    Floating(&'a [FloatingPaneLayout]),
    Pane(&'a WarpedPane),
    Tab(&'a WarpedTab),
}

struct Visit<'a> {
    depth: usize,
    field: Option<&'static str>,
    index: Option<usize>,
    node: Node<'a>,
}

// Visit in depth-first order. A pending visit saves its parent's path length and just the
// edge to the next node, so deep chains don't copy their ancestors' paths.
fn walk(path: &mut Path, field: Option<&'static str>, root: Node<'_>) -> Result<()> {
    path.with(&[], |path| {
        let mut pending = vec![Visit {
            depth: path.0.len(),
            field,
            index: None,
            node: root,
        }];
        while let Some(Visit {
            depth,
            field,
            index,
            node,
        }) = pending.pop()
        {
            path.0.truncate(depth);
            if let Some(field) = field {
                path.0.push(Field(field));
            }
            if let Some(index) = index {
                path.0.push(Index(index));
            }
            let depth = path.0.len();
            match node {
                Node::Tiled(layout) => {
                    validate_layout_run(path, &[Field("run")], layout.run.as_ref())?;
                    for (index, run) in layout.run_instructions_to_ignore.iter().enumerate() {
                        validate_layout_run(
                            path,
                            &[Field("run_instructions_to_ignore"), Index(index)],
                            run.as_ref(),
                        )?;
                    }
                    pending.extend(layout.children.iter().enumerate().rev().map(
                        |(index, child)| Visit {
                            depth,
                            field: Some("children"),
                            index: Some(index),
                            node: Node::Tiled(child),
                        },
                    ));
                },
                Node::Pane(pane) => {
                    validate_warped_pane(path, pane)?;
                    if let Some(group) = &pane.group {
                        pending.push(Visit {
                            depth,
                            field: Some("group"),
                            index: None,
                            node: Node::Tab(group),
                        });
                    }
                },
                Node::Tab(tab) => {
                    for (field, panes) in [
                        ("floating_panes", &tab.floating_panes),
                        ("tiled_panes", &tab.tiled_panes),
                    ] {
                        pending.extend(panes.iter().enumerate().rev().map(|(index, pane)| Visit {
                            depth,
                            field: Some(field),
                            index: Some(index),
                            node: Node::Pane(pane),
                        }));
                    }
                    pending.push(Visit {
                        depth,
                        field: Some("floating_layout"),
                        index: None,
                        node: Node::Floating(&tab.floating_layout),
                    });
                    pending.push(Visit {
                        depth,
                        field: Some("tiled_layout"),
                        index: None,
                        node: Node::Tiled(&tab.tiled_layout),
                    });
                },
                Node::Floating(panes) => validate_floating(path, panes)?,
            }
        }
        Ok(())
    })
}
