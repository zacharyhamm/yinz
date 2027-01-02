//! The PTY half of a session update. No command is ever respawned here.
use super::Pty;
use crate::global_async_runtime::get_tokio_runtime as async_runtime;
use crate::os_input_output::ReleasedPane;
use std::{collections::HashMap, time::Instant};
use yinz_bus::{
    migration::{PtyRequest, ScreenRequest},
    pty::AdoptedTabPanes,
    screen::ScreenInstruction,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    data::{HeldTerminal, WarpedPane},
    input::command::RunCommand,
    internal_ids::{ProcessId, TerminalId},
};
use yinz_types::{
    pane_id::PaneId,
    session_migration::{MigrationOwnership, MigrationPhase, MigrationTab},
};

/// The source identity of each terminal payload of a migrated tab, in payload order.
///
/// A tab's payload lists its terminals tiled then floating, the order its terminal slots have in
/// the layout, so the slots name them. Every terminal slot needs exactly one saved state and every
/// state a terminal slot. This pairing decides which process is released or adopted under which
/// identity, which ownership record changes and whose output is replayed, so both sides settle it
/// before changing ownership: a damaged snapshot is refused instead of handing one terminal's
/// identity to another, or leaving one out.
fn migration_terminal_identities(tab: &MigrationTab) -> Result<Vec<TerminalId>> {
    let identities: Vec<TerminalId> = tab
        .slots
        .iter()
        .filter_map(|slot| match slot {
            PaneId::Terminal(id) => Some(*id),
            PaneId::Plugin(_) => None,
        })
        .collect();
    for (index, id) in identities.iter().enumerate() {
        let source = PaneId::Terminal(*id);
        anyhow::ensure!(
            !identities[..index].contains(id),
            "duplicate migration slot for {source}"
        );
        let states = tab
            .terminal_states
            .iter()
            .filter(|(state_id, _)| *state_id == source)
            .count();
        anyhow::ensure!(states > 0, "missing migration state for {source}");
        anyhow::ensure!(states == 1, "duplicate migration state for {source}");
    }
    if let Some((id, _)) = tab
        .terminal_states
        .iter()
        .find(|(id, _)| !matches!(id, PaneId::Terminal(terminal) if identities.contains(terminal)))
    {
        return Err(anyhow!("migration state for {id} has no terminal slot"));
    }
    let payloads = tab.payload.tiled_panes.len() + tab.payload.floating_panes.len();
    anyhow::ensure!(
        identities.len() == payloads,
        "migration terminal identity count changed: {} terminal slots for {payloads} terminal payloads",
        identities.len()
    );
    Ok(identities)
}

/// The local terminals this server released for an update, with each one's supervisor and command.
pub(super) struct ReleasedTerminals {
    operation: String,
    supervisors: HashMap<TerminalId, (ProcessId, RunCommand)>,
}

const LOST_TERMINAL: &[u8] = "\r\n\u{1b}[31m── this pane's supervisor ended during the session update; its programs are gone ──\u{1b}[0m\r\n".as_bytes();

/// Hold a terminal of `tab` that no server can attach to again, and say so below what it last
/// showed. `position` counts the tab's terminal payloads. Returns the payload that replaces it.
fn give_up_terminal(
    tab: &mut MigrationTab,
    position: usize,
    id: PaneId,
    held: HeldTerminal,
) -> Result<WarpedPane> {
    let pane = tab
        .payload
        .tiled_panes
        .iter_mut()
        .chain(&mut tab.payload.floating_panes)
        .nth(position)
        .context("missing payload of a lost terminal")?;
    pane.held = Some(held);
    pane.host_id = Default::default();
    pane.control_socket = Default::default();
    let pane = pane.clone();
    match tab
        .local_replay
        .iter_mut()
        .find(|(replayed, _)| *replayed == id)
    {
        Some((_, output)) => output.extend_from_slice(LOST_TERMINAL),
        None => tab.local_replay.push((id, LOST_TERMINAL.to_vec())),
    }
    Ok(pane)
}

impl Pty {
    fn preflight_migration(
        &self,
        terminals: &[TerminalId],
        held: &HashMap<TerminalId, HeldTerminal>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.pending_terminal_spawns.is_empty()
                && self.reruns.is_empty()
                && self.adopted_tabs.is_empty(),
            "terminal startup, restart, or tab adoption is still pending; retry once it finishes"
        );
        anyhow::ensure!(self.task_handles.keys().chain(self.terminal_launch_commands.keys()).all(|id|terminals.contains(id)),"a terminal was created outside the captured session layout; retry after placement finishes");
        let os = self
            .bus
            .os_input
            .as_ref()
            .context("missing terminal backend")?;
        let refusal = super::warp::first_refusal(terminals, |id| {
            if held.contains_key(&id) {
                return Ok(());
            }
            os.terminal_migration_address(id)
                .with_context(|| format!("preflight terminal_{id}"))?;
            anyhow::ensure!(
                self.reader_controls.contains_key(&id),
                "terminal_{id} has no cooperative output reader"
            );
            Ok(())
        });
        refusal.map_or(Ok(()), |(_, error)| Err(error))
    }

    pub(super) fn pause_terminal_readers(
        &mut self,
        terminals: &[TerminalId],
        deadline: Instant,
    ) -> Result<()> {
        let mut controls: Vec<_> = terminals
            .iter()
            .filter_map(|id| self.reader_controls.get(id).cloned())
            .collect();
        let already_paused: Vec<_> = controls.iter().map(|control| control.pause()).collect();
        let result = async_runtime().block_on(async {
            tokio::time::timeout_at(deadline.into(), async {
                for control in &mut controls {
                    control.wait_until_paused().await?;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("wait for terminal output to quiesce")?
        });
        if result.is_err() {
            // A pane transfer must not resume unrelated readers awaiting adoption,
            // or a selected reader that was already paused before this request.
            for (control, was_paused) in controls.iter().zip(already_paused) {
                if !was_paused {
                    control.resume();
                }
            }
        }
        result
    }

    fn resume_migration_readers(&mut self) {
        self.migration_readers_paused = false;
        for control in self.reader_controls.values() {
            control.resume();
        }
    }

    fn release_migration_owned(&mut self, id: TerminalId) -> Result<()> {
        let owned = self
            .bus
            .os_input
            .as_ref()
            .context("missing migration backend")?
            .owns_terminal_for_migration(id)
            .context("inspect destination ownership")?;
        if owned {
            self.pause_terminal_readers(
                &[id],
                Instant::now() + std::time::Duration::from_secs(10),
            )?;
            self.stop_readers_for_warp(&[id]);
            let release = self
                .bus
                .os_input
                .as_ref()
                .context("missing migration backend")?
                .release_terminal_for_warp(id, std::time::Duration::from_secs(10));
            if let Ok(released) = &release {
                self.report_discarded_input(id, released);
            }
            let retained = self
                .bus
                .os_input
                .as_ref()
                .context("missing migration backend")?
                .owns_terminal_for_migration(id)
                .context("verify destination handback")?;
            anyhow::ensure!(
                !retained,
                "terminal_{id} remains owned after handback: {release:?}"
            );
        }
        self.forget_released_terminal(id);
        Ok(())
    }

    /// The local supervisors of these terminals, to tell after the release whether one died.
    fn released_supervisors(
        &self,
        terminals: &[TerminalId],
        held: &HashMap<TerminalId, HeldTerminal>,
    ) -> HashMap<TerminalId, (ProcessId, RunCommand)> {
        let Some(os) = &self.bus.os_input else {
            return HashMap::new();
        };
        terminals
            .iter()
            .filter(|id| !held.contains_key(id))
            .filter_map(|id| match os.terminal_migration_address(*id) {
                Ok(ReleasedPane::Local(host)) => Some((
                    *id,
                    (host.host_pid, super::warp::warp_restart_command(self, *id)),
                )),
                _ => None,
            })
            .collect()
    }

    /// What to show for a terminal that this server released and cannot attach to again, if its
    /// supervisor is proven gone. Another server has no record of the release and gets nothing.
    fn lost_terminal(
        &self,
        operation: &str,
        id: TerminalId,
        pane: &WarpedPane,
    ) -> Option<HeldTerminal> {
        let released = self.migration_released.as_ref()?;
        if released.operation != operation || pane.remote.is_some() || pane.held.is_some() {
            return None;
        }
        let (host_pid, command) = released.supervisors.get(&id)?;
        self.bus
            .os_input
            .as_ref()?
            .released_supervisor_exited(*host_pid)
            .with_context(|| format!("inspect the supervisor of terminal_{id}"))
            .to_log()
            .unwrap_or(false)
            .then(|| HeldTerminal {
                launch_settings: Default::default(),
                command: command.clone(),
                first_run: false,
                exit_status: None,
                app: None,
            })
    }

    fn record_migration_handback(&mut self, id: TerminalId) -> Result<()> {
        if let Some((path, snapshot)) = self.migration_recovery_snapshot.as_mut() {
            for (_, ownership) in &mut snapshot.ownership {
                if matches!(ownership, MigrationOwnership::Destination { terminal_id } if *terminal_id == id)
                {
                    *ownership = MigrationOwnership::Released;
                }
            }
            yinz_bus::migration::save_snapshot(path, snapshot)
                .context("record destination terminal handback")?;
        }
        Ok(())
    }

    pub(super) fn session_migration(&mut self, request: PtyRequest) {
        match request {
            PtyRequest::PrepareUpdate {
                inventory,
                terminals,
                held,
                reply,
            } => {
                use yinz_types::session_migration::{MigrationPreparation, PreparationWork};
                let pending = !self.pending_terminal_spawns.is_empty()
                    || !self.reruns.is_empty()
                    || !self.adopted_tabs.is_empty()
                    || self
                        .task_handles
                        .keys()
                        .chain(self.terminal_launch_commands.keys())
                        .any(|id| !terminals.contains(id));
                let result = if pending {
                    Ok(MigrationPreparation::Waiting(vec![
                        PreparationWork::TerminalPlacement,
                    ]))
                } else {
                    self.preflight_migration(&terminals, &held)
                        .map(|()| MigrationPreparation::Ready(inventory))
                        .map_err(|error| format!("prepare terminal ownership: {error:#}"))
                };
                let _ = reply.send(result);
            },
            PtyRequest::Prepare {
                inventory,
                terminals,
                held,
                reply,
            } => {
                let result = self
                    .preflight_migration(&terminals, &held)
                    .map(|()| inventory)
                    .map_err(|e| format!("{e:#}"));
                let _ = reply.send(result);
            },
            PtyRequest::Pause {
                operation,
                terminals,
                held,
                deadline,
            } => {
                let result = (|| {
                    self.preflight_migration(&terminals, &held)?;
                    anyhow::ensure!(
                        Instant::now() < deadline,
                        "session migration deadline expired before pausing readers"
                    );
                    for id in held.keys() {
                        self.drain_held_reader_for_warp(*id, deadline)
                            .context("drain held terminal final output")?;
                    }
                    self.pause_terminal_readers(&terminals, deadline)?;
                    let os = self
                        .bus
                        .os_input
                        .as_ref()
                        .context("missing terminal backend")?;
                    terminals
                        .iter()
                        .map(|id| {
                            let address = if let Some(held) = held.get(id) {
                                crate::os_input_output::ReleasedPane::Held(held.clone())
                            } else {
                                os.terminal_migration_address(*id).with_context(|| {
                                    format!("read terminal_{id} recovery address")
                                })?
                            };
                            Ok((*id, address))
                        })
                        .collect::<Result<Vec<_>>>()
                })();
                if result.is_err() {
                    self.resume_migration_readers();
                }
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::SessionMigration(
                        ScreenRequest::ReadersPaused {
                            operation,
                            result: result.map_err(|e| format!("{e:#}")),
                        },
                    ))
                    .context("report paused migration readers")
                    .non_fatal();
            },
            PtyRequest::Release {
                operation,
                terminals,
                held,
                deadline,
                path,
            } => {
                // Readers have acknowledged that every byte they consumed was sent
                // to Screen, and Screen durably recorded the matching snapshot and
                // replay offsets before issuing this instruction.
                self.migration_released = Some(ReleasedTerminals {
                    operation: operation.clone(),
                    supervisors: self.released_supervisors(&terminals, &held),
                });
                let mut results = Vec::new();
                let mut document = yinz_bus::migration::load_snapshot(&path, &operation);
                let mut stopped = false;
                for id in terminals {
                    let command = held
                        .get(&id)
                        .map(|h| h.command.clone())
                        .unwrap_or_else(|| super::warp::warp_restart_command(self, id));
                    let result = (|| -> Result<_> {
                        anyhow::ensure!(!stopped, "release stopped after an earlier ownership error; terminal remains with source");
                        let document = document
                            .as_mut()
                            .map_err(|error| anyhow!("load release journal: {error:#}"))?;
                        document
                            .record_ownership(PaneId::Terminal(id), MigrationOwnership::Releasing);
                        yinz_bus::migration::save_snapshot(&path, document)
                            .context("record pending terminal release")?;
                        let result = if let Some(held) = held.get(&id) {
                            Ok(crate::os_input_output::ReleasedPane::Held(held.clone()))
                        } else {
                            self.release_terminal_for_warp(id, deadline)
                                .with_context(|| {
                                    format!("release terminal_{id} during session update")
                                })
                        };
                        document.record_ownership(
                            PaneId::Terminal(id),
                            if result.is_ok() {
                                MigrationOwnership::Released
                            } else {
                                MigrationOwnership::Uncertain
                            },
                        );
                        yinz_bus::migration::save_snapshot(&path, document)
                            .context("record terminal release outcome")?;
                        result
                    })();
                    stopped |= result.is_err();
                    results.push((
                        id,
                        result
                            .map(|pane| yinz_bus::warp::ReleasedPaneForWarp {
                                pane,
                                run_command: command,
                            })
                            .map_err(|e| format!("{e:#}")),
                    ));
                }
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::SessionMigration(
                        ScreenRequest::Released { operation, results },
                    ))
                    .context("report session release ownership")
                    .non_fatal();
            },
            PtyRequest::ReconcileSource {
                operation,
                path,
                client,
                reply,
            } => {
                let result = (|| -> Result<_> {
                    let mut snapshot = yinz_bus::migration::load_snapshot(&path, &operation)?;
                    // Every terminal is accounted for before any ownership changes: success lets
                    // Screen remove the source panes, so an omitted terminal would be lost.
                    let mut terminals = Vec::new();
                    for tab in &snapshot.tabs {
                        let identities = migration_terminal_identities(tab)
                            .context("refuse source reconciliation before changing ownership")?;
                        let payloads =
                            tab.payload.tiled_panes.iter().chain(&tab.payload.floating_panes);
                        terminals.extend(
                            identities
                                .into_iter()
                                .zip(payloads)
                                .map(|(id, pane)| (id, pane.held.is_some())),
                        );
                    }
                    for (id, held) in terminals {
                        let pane = PaneId::Terminal(id);
                        let owned = !held && self.bus.os_input.as_ref().context("missing source recovery backend")?
                            .owns_terminal_for_migration(id).context("inspect source terminal ownership")?;
                        if owned {
                            snapshot.record_ownership(pane, MigrationOwnership::Releasing);
                            yinz_bus::migration::save_snapshot(&path, &snapshot).context("record source reconciliation release")?;
                            // The original pause barrier already completed. Bypass
                            // ordinary warp preflight: a disconnected remote must
                            // drop its stale transport so its token can be resumed.
                            self.stop_readers_for_warp(&[id]);
                            let result = self.bus.os_input.as_ref().context("missing source recovery backend")?
                                .release_terminal_for_warp(id, std::time::Duration::from_secs(10));
                            if let Ok(released) = &result {
                                self.report_discarded_input(id, released);
                            }
                            let retained = self.bus.os_input.as_ref().context("missing source recovery backend")?
                                .owns_terminal_for_migration(id).context("verify source release ownership")?;
                            if retained {
                                snapshot.record_ownership(pane, MigrationOwnership::Uncertain);
                                yinz_bus::migration::save_snapshot(&path, &snapshot).context("record retained source ownership")?;
                                return Err(anyhow!("terminal_{id} is still owned by the source after reconciliation: {result:?}"));
                            }
                            // No local handle survives an uncertain remote ack.
                            // Its broker still arbitrates exclusive Resume; a
                            // disconnected network can refuse adoption safely.
                        }
                        if !held { self.forget_released_terminal(id); }
                        snapshot.record_ownership(pane, MigrationOwnership::Released);
                        yinz_bus::migration::save_snapshot(&path, &snapshot).context("record reconciled terminal ownership")?;
                    }
                    snapshot.phase = MigrationPhase::Released;
                    snapshot.errors.clear();
                    yinz_bus::migration::save_snapshot(&path, &snapshot).context("record recovered source release")?;
                    Ok(Box::new(snapshot))
                })().map_err(|error|format!("{error:#}"));
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::SessionMigration(
                        ScreenRequest::SourceReconciled {
                            operation,
                            path,
                            client,
                            reply,
                            result,
                        },
                    ))
                    .context("report reconciled source migration")
                    .non_fatal();
            },
            PtyRequest::Resume => {
                self.migration_owned = None;
                self.migration_released = None;
                self.migration_recovery_snapshot = None;
                self.resume_migration_readers();
            },
            PtyRequest::Abort { operation, reply } => {
                let result = (|| {
                    // Do not give back a local supervisor until every consumed
                    // replay byte is durable. An earlier disk error can be
                    // retried without losing the in-memory recovery payload.
                    if let Some((path, snapshot)) = &self.migration_recovery_snapshot {
                        anyhow::ensure!(snapshot.operation == operation, "stale destination abort");
                        yinz_bus::migration::save_snapshot(path, snapshot)
                            .context("retain consumed local output before destination handback")?;
                    }
                    let Some((owner, panes)) = self.migration_owned.take() else {
                        return Ok(());
                    };
                    if owner != operation {
                        self.migration_owned = Some((owner, panes));
                        return Err(anyhow!("stale destination abort"));
                    }
                    let mut uncertain = Vec::new();
                    let mut errors = Vec::new();
                    for (id, held) in panes {
                        if held {
                            self.give_back_adopted(id, true);
                        } else if let Err(error) = self.release_migration_owned(id) {
                            errors.push(format!("terminal_{id}: {error:#}"));
                            uncertain.push((id, held));
                            continue;
                        }
                        if let Err(error) = self.record_migration_handback(id) {
                            errors.push(format!("record terminal_{id} handback: {error:#}"));
                            uncertain.push((id, held));
                        }
                    }
                    if !uncertain.is_empty() {
                        self.migration_owned = Some((owner, uncertain));
                        return Err(anyhow!(
                            "destination handback incomplete: {}",
                            errors.join("; ")
                        ));
                    }
                    self.adopted_tabs.clear();
                    Ok(())
                })()
                .map_err(|e| format!("{e:#}"));
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::SessionMigration(
                        ScreenRequest::Aborted {
                            operation,
                            result,
                            reply,
                        },
                    ))
                    .context("acknowledge destination handback")
                    .non_fatal();
            },
            PtyRequest::Adopt {
                mut snapshot,
                client,
                path,
                reply,
            } => {
                self.migration_readers_paused = true;
                let mut adopted = Vec::new();
                let mut ownership = Vec::new();
                // The terminal recorded as `Adopting` whose attempt has no outcome yet.
                let mut attempted = None;
                let result: Result<Vec<AdoptedTabPanes>> = (|| {
                    // Pair every source identity before adopting even the first terminal.
                    let identities = match snapshot
                        .tabs
                        .iter()
                        .map(migration_terminal_identities)
                        .collect::<Result<Vec<_>>>()
                    {
                        Ok(identities) => identities,
                        Err(error) => {
                            let error = format!("{error:#}");
                            snapshot.errors.push(error.clone());
                            return Err(anyhow!(error));
                        },
                    };
                    for (tab_index, identities) in identities.into_iter().enumerate() {
                        let tab = &snapshot.tabs[tab_index];
                        let sources = [
                            tab.payload.tiled_panes.clone(),
                            tab.payload.floating_panes.clone(),
                        ];
                        let mut source_ids = identities.into_iter().enumerate();
                        let mut panes = AdoptedTabPanes {
                            tiled: vec![],
                            floating: vec![],
                        };
                        for (sources, destination) in sources
                            .into_iter()
                            .zip([&mut panes.tiled, &mut panes.floating])
                        {
                            for mut source in sources {
                                let (position, requested) = source_ids
                                    .next()
                                    .context("missing migration terminal identity")?;
                                let source_id = PaneId::Terminal(requested);
                                snapshot.record_ownership(source_id, MigrationOwnership::Adopting);
                                attempted = Some(requested);
                                yinz_bus::migration::save_snapshot(&path, &snapshot)
                                    .context("record pending destination adoption")?;
                                let mut adopted =
                                    self.adopt_terminal_with_id(&source, Some(requested));
                                if let Err(error) = &adopted
                                    && let Some(held) =
                                        self.lost_terminal(&snapshot.operation, requested, &source)
                                {
                                    log::error!(
                                        "update {}: terminal_{requested} is lost, its supervisor {} has exited: {error:#}",
                                        snapshot.operation,
                                        source.host_id
                                    );
                                    source = give_up_terminal(
                                        &mut snapshot.tabs[tab_index],
                                        position,
                                        source_id,
                                        held,
                                    )?;
                                    yinz_bus::migration::save_snapshot(&path, &snapshot)
                                        .context("record lost terminal")?;
                                    adopted = self.adopt_terminal_with_id(&source, Some(requested));
                                }
                                let mut pane = adopted.context("adopt session terminal")?;
                                ownership.push((pane.terminal_id, source.held.is_some()));
                                attempted = None;
                                snapshot.record_ownership(
                                    source_id,
                                    MigrationOwnership::Destination {
                                        terminal_id: pane.terminal_id,
                                    },
                                );
                                if source.remote.is_none() {
                                    let replay = &mut snapshot.tabs[tab_index].local_replay;
                                    if let Some((_, bytes)) =
                                        replay.iter_mut().find(|(id, _)| *id == source_id)
                                    {
                                        bytes.append(&mut pane.buffered);
                                        pane.buffered = bytes.clone();
                                    } else if !pane.buffered.is_empty() {
                                        replay.push((source_id, pane.buffered.clone()));
                                    }
                                }
                                yinz_bus::migration::save_snapshot(&path, &snapshot).context(
                                    "retain detached output and destination ownership before further adoption",
                                )?;
                                destination.push(pane);
                            }
                        }
                        adopted.push(panes);
                    }
                    Ok(adopted)
                })();
                if result.is_err() {
                    // No output has been applied to a destination emulator: retain
                    // original replay offsets so source recovery replays that output.
                    let mut uncertain = Vec::new();
                    let mut remaining = Vec::new();
                    let replay_saved = yinz_bus::migration::save_snapshot(&path, &snapshot).is_ok();
                    for (id, held) in &ownership {
                        let (id, held) = (*id, *held);
                        if !replay_saved {
                            remaining.push((id, held));
                        } else if held {
                            self.give_back_adopted(id, true);
                        } else if let Err(error) = self.release_migration_owned(id) {
                            uncertain.push(format!("release adopted terminal_{id}: {error:#}"));
                            remaining.push((id, held));
                            continue;
                        }
                        if replay_saved {
                            for (_, owner) in &mut snapshot.ownership {
                                if matches!(owner, MigrationOwnership::Destination { terminal_id } if *terminal_id == id)
                                {
                                    *owner = MigrationOwnership::Released;
                                }
                            }
                            if let Err(error) = yinz_bus::migration::save_snapshot(&path, &snapshot)
                            {
                                uncertain.push(format!(
                                    "record adopted terminal_{id} handback: {error:#}"
                                ));
                                remaining.push((id, held));
                            }
                        }
                    }
                    // This server is alive to say that the attempt failed and that it holds nothing,
                    // so the terminal is free again. Only a server that dies before it says so
                    // leaves an adoption that nobody can account for.
                    if let Some(id) = attempted.filter(|_| replay_saved)
                        && self.bus.os_input.as_ref().is_some_and(|os| {
                            os.owns_terminal_for_migration(id).is_ok_and(|owned| !owned)
                        })
                    {
                        snapshot
                            .record_ownership(PaneId::Terminal(id), MigrationOwnership::Released);
                    }
                    ownership = remaining;
                    snapshot.phase = yinz_types::session_migration::MigrationPhase::Recovery;
                    snapshot.errors.extend(uncertain);
                    if !replay_saved {
                        snapshot.errors.push("consumed local output is retained in the destination process; retry destination abort after restoring snapshot storage".into());
                    }
                    if let Err(error) = yinz_bus::migration::save_snapshot(&path, &snapshot) {
                        log::error!(
                            "update {}: could not record failed adoption: {error:#}",
                            snapshot.operation
                        );
                    }
                }
                self.migration_owned = Some((snapshot.operation.clone(), ownership));
                self.migration_recovery_snapshot = Some((path.clone(), (*snapshot).clone()));
                self.bus
                    .senders
                    .send_to_screen(ScreenInstruction::SessionMigration(
                        ScreenRequest::Adopted {
                            snapshot,
                            result: result.map_err(|e| format!("{e:#}")),
                            client,
                            path,
                            reply,
                        },
                    ))
                    .context("report session adoption")
                    .non_fatal();
            },
        }
    }
}
