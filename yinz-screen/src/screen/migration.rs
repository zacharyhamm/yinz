//! Whole-session migration. The source keeps both its screen thread and its
//! recovery snapshot until ownership has been acknowledged by the destination.
use super::{PreparedTabWarp, Screen};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};
use yinz_bus::{
    migration::{self, PtyRequest, RenameOutcome, Reply, ScreenRequest},
    pty::PtyInstruction,
    screen::{AtCommit, Migrating, ScreenInstruction},
};
use yinz_ipc::ipc::ServerToClientMsg;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    data::{HeldTerminal, WarpedPane, WarpedTab},
    input::layout::Run,
    internal_ids::{ClientId, PluginId, SessionName, TabId, TerminalId},
    pane_id::PaneId,
    session_migration::*,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Pausing,
    Releasing,
    Released,
    Adopting,
    Adopted,
    Finishing,
    Repairing,
    Recovery,
    Recovering,
}

pub(super) struct MigrationState {
    operation: String,
    path: PathBuf,
    stage: Stage,
    snapshot: SessionMigrationSnapshot,
    prepared: Vec<(TabId, PreparedTabWarp)>,
    held: HashMap<TerminalId, HeldTerminal>,
    deadline: Instant,
    release_reply: Option<Reply<SessionMigrationSnapshot>>,
    adoption_reply: Option<Reply<SessionMigrationMap>>,
    finish_replies: Vec<Reply<()>>,
    pending_tabs: HashMap<TabId, MigrationTab>,
    replay_tabs: HashSet<TabId>,
    pending_host_drain: Option<Vec<(TerminalId, crate::os_input_output::ReleasedPane)>>,
    /// The coordinator takes this source's unapplied agent reports for the replacement,
    /// so the snapshot may carry lifecycle tracking.
    forward_agent_reports: bool,
    destination_pane_metadata: bool,
}

/// The session name that a source gave up to its replacement.
pub(super) struct GivenUpName {
    pub(super) name: SessionName,
    /// The recovery run of the replacement, if it noted one.
    replacement_run: Option<String>,
}

impl GivenUpName {
    /// A source gives its name up while the replacement still has a private one, under which it
    /// noted its run. The run moves to the session's folder together with the name.
    pub(super) fn new(
        name: SessionName,
        operation: &str,
        paths: &yinz_runtime::RuntimePaths,
    ) -> Self {
        let private = yinz_types::session_update::replacement_name(operation).into();
        let replacement_run =
            yinz_runtime::session_recovery::recorded(&paths.session_info_folder(&private))
                .context("read the recovery run of the replacement")
                .to_log()
                .ok()
                .flatten();
        Self {
            name,
            replacement_run,
        }
    }

    /// Removes what the replacement saved in `folder`, the one of this name. A replacement that
    /// died with the name could not take it along, and it would keep the source from taking the
    /// name back. The caller holds the claim to the name, so no server is using the folder.
    ///
    /// Every server notes a run of its own when it starts. If the folder has another one, a
    /// session was started under this name since, and what it saved stays. Without a run, the
    /// replacement died before it moved its own, unless there is a layout to resurrect.
    pub(super) fn remove_leftovers(&self, folder: &Path) -> Result<()> {
        let leftover = match yinz_runtime::session_recovery::recorded(folder)? {
            Some(run) => self.replacement_run.as_ref() == Some(&run),
            None => yinz_runtime::session_checkpoint::saved_layout(folder)?.is_none(),
        };
        if !leftover {
            return Ok(());
        }
        match std::fs::remove_dir_all(folder) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).context("remove what the replacement saved under the session's name")
            },
            _ => Ok(()),
        }
    }
}

struct ReleaseCompletion {
    remove_tabs: Vec<(TabId, PreparedTabWarp)>,
    receipts_lost: bool,
}

/// How many plugins an update names while it waits for them, and how many columns their locations
/// share. The names go into a toast of six rows of 46 columns, which drops what does not fit, and
/// into a notice that the server refuses above 8 KiB, which ends the update.
const NAMED_PLUGINS: usize = 5;
const NAMED_LOCATION_COLS: usize = 60;

/// `location` for people to read in at most `cols` columns. A Git plugin's descriptor is reduced
/// to its repository. The end is kept: it tells plugins of one host or directory apart.
fn short_location(location: &str, cols: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    use yinz_types::input::plugins::MANIFEST_NAME;

    let readable = match yinz_runtime::plugin_location::git_plugin_from_descriptor(location) {
        Ok(plugin) => {
            let repo = plugin.repo.trim_end_matches('/');
            let repo = repo.strip_suffix(".git").unwrap_or(repo);
            let repo = repo.split_once("://").map_or(repo, |(_, rest)| rest);
            // `git@host:path` and `https://user:token@host/path`.
            let repo = match repo.split_once('@') {
                Some((user, rest)) if !user.contains('/') => rest,
                _ => repo,
            };
            format!("{repo}/{}", plugin.entrypoint.display())
        },
        Err(_) => location.to_owned(),
    };
    let readable = readable
        .strip_suffix(MANIFEST_NAME)
        .and_then(|directory| directory.strip_suffix('/'))
        .filter(|directory| !directory.is_empty())
        .unwrap_or(&readable);
    // A character without a width counts as well, or any number of them would fit.
    let width = |character: char| character.width().unwrap_or(0).max(1);
    if readable.chars().map(width).sum::<usize>() <= cols {
        return readable.to_owned();
    }
    let mut left = cols.saturating_sub(1);
    let mut start = readable.len();
    for (index, character) in readable.char_indices().rev() {
        let Some(rest) = left.checked_sub(width(character)) else {
            break;
        };
        left = rest;
        start = index;
    }
    format!("…{}", &readable[start..])
}

type PreparedSessionMigration = (
    SessionMigrationInventory,
    Vec<(TabId, PreparedTabWarp)>,
    Vec<TerminalId>,
    HashMap<TerminalId, HeldTerminal>,
);

impl Screen {
    fn prepare_update(
        &mut self,
        operation: &str,
        client: ClientId,
        reply: Reply<MigrationPreparation>,
    ) -> Result<()> {
        migration::validate_operation(operation)?;
        anyhow::ensure!(
            self.transfer.migration.is_none(),
            "this session already has an active migration"
        );
        anyhow::ensure!(
            self.transfer
                .preparing_migration
                .as_deref()
                .is_none_or(|active| active == operation),
            "another session migration is preparing"
        );
        self.revoke_provisional_epoch();
        self.transfer.preparing_migration = Some(operation.into());
        // Stop accepting new routed actions and attachments, while admitting
        // completion events for work already dispatched to the other threads.
        self.core
            .bus
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        let mut pending = Vec::new();
        if !self.core.watcher_clients.is_empty() {
            for watcher in self.core.watcher_clients.keys() {
                self.core
                    .bus
                    .senders
                    .send_to_server(
                        yinz_bus::server_instruction::ServerInstruction::DetachSession(
                            vec![*watcher],
                            None,
                        ),
                    )
                    .context("disconnect update watcher")?;
            }
            pending.push(PreparationWork::WatcherDisconnect);
        }
        if self.warp.has_in_flight_work() {
            pending.push(PreparationWork::PaneTransfer);
        }
        if self.has_pending_tabs() {
            pending.push(PreparationWork::Layout);
        }
        let loading = self.loading_plugin_ids();
        if !loading.is_empty() || self.core.pending_overlay_tabs.is_some() {
            pending.push(PreparationWork::PluginLoad);
        }
        if !loading.is_empty() {
            self.check_plugin_loads(loading)?;
        }
        for tab in self.core.tabs.values_mut() {
            tab.prepare_migration()
                .context("prepare tab for session update")?;
            if tab.migration_pending() && !pending.contains(&PreparationWork::TerminalPlacement) {
                pending.push(PreparationWork::TerminalPlacement);
            }
            if tab.get_all_pane_ids().iter().any(|id| {
                tab.get_terminal_mut(*id)
                    .is_some_and(|pane| pane.is_forward_paused())
            }) && !pending.contains(&PreparationWork::HostReply)
            {
                pending.push(PreparationWork::HostReply);
            }
        }
        if !pending.is_empty() {
            let _ = reply.send(Ok(MigrationPreparation::Waiting(pending)));
            return Ok(());
        }
        self.retire_tooltips(None);
        let plugins: Vec<_> = self
            .core
            .tabs
            .values_mut()
            .flat_map(|tab| tab.prepare_migration_overlays())
            .collect();
        for id in plugins {
            self.cleanup_closed_pane(id);
            self.core
                .bus
                .senders
                .send_to_pty(PtyInstruction::ClosePane(id, None))
                .context("unload transient plugin UI for session update")?;
        }
        let (inventory, _, terminals, held) = self.migration_inventory(client)?;
        self.core
            .bus
            .senders
            .send_to_pty(PtyInstruction::SessionMigration(
                PtyRequest::PrepareUpdate {
                    inventory,
                    terminals,
                    held,
                    reply,
                },
            ))
            .context("preflight prepared terminals")
    }

    /// The reader's final chunk can itself contain a host query. Keep processing
    /// its reply, then fence the resulting PTY writes before taking the snapshot.
    pub(super) fn advance_migration_drain(&mut self) {
        if !self
            .transfer
            .migration
            .as_ref()
            .is_some_and(|state| state.pending_host_drain.is_some())
            || self.core.migration_output_pending()
        {
            return;
        }
        if let Some(state) = self.transfer.migration.as_mut()
            && let Some(addresses) = state.pending_host_drain.take()
        {
            let operation = state.operation.clone();
            self.session_migration(ScreenRequest::ReadersPaused {
                operation,
                result: Ok(addresses),
            });
        }
    }

    /// Only a request for the active migration may unseal: a stale or mismatched one must not
    /// reopen a source whose acknowledged reports the coordinator already handed over.
    fn unseal_agent_reports(&self, operation: &str) {
        if !self
            .transfer
            .migration
            .as_ref()
            .is_some_and(|state| state.operation == operation)
        {
            return;
        }
        self.core
            .bus
            .senders
            .agent_reports_sealed
            .lock()
            .map(|mut sealed| *sealed = false)
            .map_err(|_| anyhow!("agent report seal poisoned"))
            .non_fatal();
    }

    pub(super) fn migration_blocks_normal_work(&self) -> bool {
        self.transfer.preparing_migration.is_none()
            && self
                .core
                .bus
                .senders
                .session_update_quiesced
                .load(std::sync::atomic::Ordering::Acquire)
    }
    pub(super) fn migration_reports_suspended(&self) -> bool {
        self.core
            .bus
            .senders
            .session_update_quiesced
            .load(std::sync::atomic::Ordering::Acquire)
            && self.transfer.preparing_migration.is_none()
            && !self
                .transfer
                .migration
                .as_ref()
                .is_some_and(|state| state.stage == Stage::Finishing)
    }

    pub(super) fn migration_inventory(
        &mut self,
        client: ClientId,
    ) -> Result<PreparedSessionMigration> {
        anyhow::ensure!(
            self.core.watcher_clients.is_empty(),
            "disconnect read-only watchers and retry the session update"
        );
        anyhow::ensure!(
            !self.warp.has_in_flight_work(),
            "a pane transfer is already active"
        );
        anyhow::ensure!(
            !self.has_pending_tabs(),
            "a layout is still being applied; retry after it finishes"
        );
        let loading = self.loading_plugin_ids();
        if !loading.is_empty() {
            let names = self.describe_loading_plugins().join(", ");
            // A source update asks for the inventory before it prepares the session.
            self.check_plugin_loads(loading)?;
            anyhow::bail!("{PLUGINS_STILL_LOADING}: {names}");
        }
        let mut ordered: Vec<_> = self
            .core
            .tabs
            .values()
            .map(|tab| (tab.position(), tab.id()))
            .collect();
        ordered.sort_by_key(|(position, _)| *position);
        let mut prepared = Vec::new();
        let mut tabs = Vec::new();
        let mut terminals = Vec::new();
        let mut held = HashMap::new();
        let mut remote_hosts = std::collections::BTreeSet::new();
        for (_, id) in ordered {
            let (_, ids, tab) = self
                .check_tab_can_be_warped(Some(id), client)
                .map_err(|e| anyhow!("{e}"))?;
            let current = self
                .core
                .tabs
                .get(&id)
                .context("migration tab disappeared")?;
            current
                .migration_state()
                .map_err(|e| anyhow!("tab {id}: {e}"))?;
            for pane_id in current.get_all_pane_ids() {
                anyhow::ensure!(tab.slots.contains(&pane_id),"pane {pane_id:?} has no transferable layout slot; close transient overlays before updating");
            }
            for pane_id in &tab.slots {
                let pane = current
                    .get_pane_with_id(*pane_id)
                    .context("missing migration pane")?;
                if let PaneId::Terminal(terminal) = pane_id {
                    let pane = pane
                        .terminal()
                        .with_context(|| format!("terminal_{terminal} has no terminal state"))?;
                    pane.validate_migration()
                        .map_err(|e| anyhow!("terminal_{terminal} cannot be migrated: {e}"))?;
                    if let Some(state) = pane.held_for_warp() {
                        held.insert(*terminal, state);
                    }
                    if let Some(host) = self
                        .core
                        .bus
                        .os_input
                        .as_ref()
                        .and_then(|os| os.remote_pane_host(*terminal))
                    {
                        remote_hosts.insert(host);
                    }
                }
            }
            tabs.push(TabInventory {
                tab_id: id,
                title: current.name().to_owned(),
                panes: tab.slots.clone(),
            });
            terminals.extend(ids);
            prepared.push((id, tab));
        }
        anyhow::ensure!(!tabs.is_empty(), "there are no tabs to migrate");
        let clients = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .map(|id| ClientFocus {
                client_id: ClientId::new(id.get()),
                source_generation: id.generation(),
                tab_id: self.core.active_tab_ids.get(id).copied(),
                pane_id: self.get_active_pane_id(id),
                tab_history: self.core.tab_history.get(id).cloned().unwrap_or_default(),
                pane_history: self.core.pane_history.get(id).cloned().unwrap_or_default(),
                mode_info: self
                    .core
                    .mode_info
                    .get(id)
                    .unwrap_or(&self.core.default_mode_info)
                    .clone(),
                marked_panes: self
                    .core
                    .current_pane_group
                    .borrow()
                    .clone_inner()
                    .remove(id)
                    .unwrap_or_default(),
            })
            .collect();
        Ok((
            SessionMigrationInventory {
                format: SESSION_MIGRATION_FORMAT,
                session_name: self.core.session_name.clone(),
                instance_id: self.core.instance_id.to_string(),
                tabs,
                clients,
                remote_hosts: remote_hosts.into_iter().collect(),
                global_last_active_tab: self.core.global_last_active_tab_id,
                tab_group_preferences: self
                    .core
                    .tab_groups
                    .iter()
                    .map(|(id, group)| (*id, group.preferred))
                    .collect(),
                paneless_plugins: self
                    .core
                    .paneless_plugins
                    .iter()
                    .filter(|(id, _)| !self.core.failed_paneless_plugins.contains(id))
                    .map(|(_, run)| run.clone())
                    .collect(),
                display_size: Some(self.surface_size()),
            },
            prepared,
            terminals,
            held,
        ))
    }

    /// Every instruction that can change structure, input, focus, or pane state
    /// waits behind the handoff. Output drains up to the cooperative reader
    /// barrier; placement messages are admitted only while adopting.
    pub(super) fn defer_for_migration(
        &mut self,
        event: ScreenInstruction,
    ) -> Option<ScreenInstruction> {
        if (self.migration_blocks_normal_work() || self.transfer.preparing_migration.is_some())
            && let ScreenInstruction::AddPlugin(request) = &event
            && request.owned_tooltip
        {
            self.core.unloaded_plugins.insert(request.plugin_id);
            self.unload_paneless_plugin(request.plugin_id);
            return None;
        }
        // A source that takes its session back has yet to restore the tab or the pane that the
        // plugin's pane was requested for, so the pane waits until the handoff commits.
        if matches!(event, ScreenInstruction::AddPlugin(_))
            && self.transfer.migration.as_ref().is_some_and(|state| {
                state.stage == Stage::Adopting && self.took_session_back(state)
            })
        {
            self.transfer.migration_deferred.push_back(event);
            return None;
        }
        self.transfer.defer_for_migration(event, false)
    }

    /// An event popped from the deferred queue already holds its place in order, so it must
    /// not queue behind later reports for its pane again.
    pub(super) fn defer_replayed_for_migration(
        &mut self,
        event: ScreenInstruction,
    ) -> Option<ScreenInstruction> {
        self.transfer.defer_for_migration(event, true)
    }

    pub(super) fn next_migration_event(&mut self) -> Option<ScreenInstruction> {
        if self.transfer.preparing_migration.is_none() && !self.migration_blocks_normal_work() {
            self.transfer.migration_deferred.pop_front()
        } else {
            self.transfer.next_deferred_plugin_report()
        }
    }

    /// Whether the session in `state` is this server's own, back after a handoff that failed.
    fn took_session_back(&self, state: &MigrationState) -> bool {
        state.snapshot.inventory.instance_id == self.core.instance_id.to_string()
    }

    /// Point the plugin panes that a recovered source held back at the tabs and panes its own
    /// snapshot restored in place of the ones they were requested for. A pane that a tab holds
    /// now under the requested id is that pane, as when a failed commit is tried again. A plugin
    /// pane that was to replace a pane that did not return floats instead.
    fn retarget_deferred_plugin_panes(&mut self) {
        let Some(state) = self.transfer.migration.as_ref() else {
            return;
        };
        if !self.took_session_back(state) {
            return;
        }
        let map = &state.snapshot.mapping;
        for event in &mut self.transfer.migration_deferred {
            let ScreenInstruction::AddPlugin(request) = event else {
                continue;
            };
            request.tab_id = request.tab_id.and_then(|tab| {
                map.tabs
                    .iter()
                    .find_map(|(from, to)| (*from == tab).then_some(*to))
            });
            if let Some(replaced) = request.pane_id_to_replace {
                request.pane_id_to_replace = map
                    .panes
                    .iter()
                    .find_map(|(from, to)| (*from == replaced).then_some(*to))
                    .or_else(|| {
                        let held = self
                            .core
                            .tabs
                            .values()
                            .any(|tab| tab.has_pane_with_pid(&replaced));
                        held.then_some(replaced)
                    });
                if request.pane_id_to_replace.is_none() {
                    request.should_be_in_place = false;
                    request.should_float = Some(true);
                }
            }
        }
    }

    /// The plugins the screen has recorded as loading.
    fn loading_plugin_ids(&self) -> std::collections::BTreeSet<PluginId> {
        self.core
            .resolving_plugins
            .keys()
            .chain(&self.core.animating_plugin_loads)
            .copied()
            .collect()
    }

    /// Asks the plugin thread, which alone knows, whether the plugins still load. It answers with
    /// `PluginLoadsEnded` for those that do not, so a record that missed the end of its load holds
    /// up a session update until a later poll or a retry, not for good.
    fn check_plugin_loads(&self, loading: std::collections::BTreeSet<PluginId>) -> Result<()> {
        self.core
            .bus
            .senders
            .send_to_plugin(yinz_bus::plugins::PluginInstruction::CheckLoads(
                loading.into_iter().collect(),
            ))
            .context("check plugin loads for session update")
    }

    /// `id` as the CLI takes it, with what it was loaded from in at most `cols` columns.
    fn describe_plugin(&self, id: PluginId, cols: usize) -> String {
        let pane_id = PaneId::Plugin(id);
        let pane = || {
            let tab = self.tab_containing_pane(pane_id)?;
            match tab.get_pane_with_id(pane_id)?.invoked_with() {
                Some(Run::Plugin(run)) => Some(run),
                _ => None,
            }
        };
        match self.core.resolving_plugins.get(&id).or_else(pane) {
            Some(run) => format!(
                "plugin_{id} ({})",
                short_location(&run.location_string(), cols)
            ),
            None => format!("plugin_{id}"),
        }
    }

    /// What a preparation that waits for [`PreparationWork::PluginLoad`] waits for: the first few
    /// by name, then how many more there are.
    fn describe_loading_plugins(&self) -> Vec<String> {
        let loading = self.loading_plugin_ids();
        let overlay = self.core.pending_overlay_tabs.as_ref();
        let named = loading.len().min(NAMED_PLUGINS);
        let unnamed = loading.len() - named;
        let cols = NAMED_LOCATION_COLS / (named + usize::from(overlay.is_some())).max(1);
        loading
            .into_iter()
            .take(named)
            .map(|id| self.describe_plugin(id, cols))
            .chain(overlay.map(|pending| {
                format!(
                    "overlay {}",
                    short_location(pending.loading_location(), cols)
                )
            }))
            .chain((unnamed > 0).then(|| format!("{unnamed} more")))
            .collect()
    }

    /// The plugin thread is not loading `plugins`, whatever the screen last heard.
    pub(super) fn plugin_loads_ended(&mut self, plugins: Vec<PluginId>) -> Result<()> {
        for id in plugins {
            self.core.resolving_plugins.remove(&id);
            self.core.animating_plugin_loads.remove(&id);
        }
        self.sync_animation_clock(std::time::Instant::now())?;
        self.render()
    }

    fn remove_migration_tabs(&mut self, prepared: &[(TabId, PreparedTabWarp)]) {
        for (id, prepared) in prepared {
            if let Some(tab) = self.core.tabs.get_mut(id) {
                let removed = tab.extract_warp_panes(&prepared.slots);
                for pane in removed {
                    // The process is already released. Never send ClosePane for
                    // a live terminal: that would terminate its supervisor.
                    let pane_id = pane.pid();
                    // A held pane went to the new server with its scrollback dump, if any, and an
                    // app's pane without one. This server can get either back under the same ID.
                    let retire = match pane_id {
                        PaneId::Plugin(_) => Some(PtyInstruction::ClosePane(pane_id, None)),
                        PaneId::Terminal(_)
                            if pane
                                .terminal()
                                .is_some_and(|term| term.is_held() || term.app().is_some()) =>
                        {
                            Some(PtyInstruction::CloseDepartedPane(pane_id))
                        },
                        PaneId::Terminal(_) => None,
                    };
                    if let Some(retire) = retire {
                        self.core
                            .bus
                            .senders
                            .send_to_pty(retire)
                            .context("retire source pane without a process")
                            .non_fatal();
                    }
                    self.clear_nested_guest(pane_id);
                }
            }
            self.empty_and_close_tab(*id);
        }
    }

    pub(super) fn session_migration(&mut self, request: ScreenRequest) {
        match request {
            ScreenRequest::NativeUpdate(work) => self.native_update(work),
            ScreenRequest::PrepareUpdate {
                operation,
                client,
                reply,
            } => {
                if let Err(error) = self.prepare_update(&operation, client, reply.clone()) {
                    let _ = reply.send(Err(format!("prepare update {operation}: {error:#}")));
                }
            },
            ScreenRequest::LoadingPlugins { reply } => {
                let _ = reply.send(Ok(self.describe_loading_plugins()));
            },
            ScreenRequest::Prepare {
                operation,
                client,
                reply,
            } => {
                let result: Result<()> = (|| {
                    migration::validate_operation(&operation)?;
                    anyhow::ensure!(
                        self.transfer.migration.is_none(),
                        "this session already has an active migration"
                    );
                    let (inventory, _, terminals, held) = self.migration_inventory(client)?;
                    self.core
                        .bus
                        .senders
                        .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Prepare {
                            inventory,
                            terminals,
                            held,
                            reply: reply.clone(),
                        }))
                        .context("preflight every terminal")
                })();
                if let Err(e) = result {
                    let _ = reply.send(Err(format!("{e:#}")));
                }
            },
            ScreenRequest::Release {
                operation,
                snapshot,
                client,
                deadline,
                forward_agent_reports,
                destination_pane_metadata,
                destination_app_panes,
                reply,
            } => {
                let result: Result<()> = (|| {
                    migration::validate_operation(&operation)?;
                    if let Some(state) = &self.transfer.migration {
                        anyhow::ensure!(
                            state.operation == operation,
                            "another session migration is active"
                        );
                        if state.stage == Stage::Released {
                            let _ = reply.send(Ok(state.snapshot.clone()));
                            return Ok(());
                        }
                        return Err(anyhow!(
                            "session migration is already in progress; inspect its journal"
                        ));
                    }
                    anyhow::ensure!(
                        self.transfer
                            .preparing_migration
                            .as_deref()
                            .is_none_or(|active| active == operation),
                        "another session migration is preparing"
                    );
                    let (inventory, prepared, ids, held) = self.migration_inventory(client)?;
                    anyhow::ensure!(
                        destination_app_panes || held.values().all(|pane| pane.app.is_none()),
                        "destination does not support panes for apps; close them and retry"
                    );
                    let terminals = self.core.terminal_owners(&ids, &held);
                    let document = SessionMigrationSnapshot {
                        format: SESSION_MIGRATION_FORMAT,
                        operation: operation.clone(),
                        inventory,
                        phase: MigrationPhase::Prepared,
                        tabs: vec![],
                        mapping: Default::default(),
                        errors: vec![],
                        ownership: vec![],
                        terminals,
                    };
                    migration::save_snapshot(&snapshot, &document)?;
                    self.revoke_provisional_epoch();
                    self.transfer.begin_release(
                        snapshot,
                        document,
                        prepared,
                        held,
                        deadline,
                        forward_agent_reports,
                        destination_pane_metadata,
                        reply.clone(),
                    );
                    self.core
                        .bus
                        .senders
                        .session_update_quiesced
                        .store(true, std::sync::atomic::Ordering::Release);
                    let (tx, rx) = std::sync::mpsc::channel();
                    if let Err(error) = self
                        .core
                        .bus
                        .senders
                        .send_to_plugin(yinz_bus::plugins::PluginInstruction::QuiesceForUpdate {
                            operation: operation.clone(),
                            reply: tx,
                        })
                        .context("quiesce plugin persistence")
                    {
                        self.transfer.cancel_migration_preparation(
                            &self.core.bus.senders,
                            format!("{error:#}"),
                        );
                        return Ok(());
                    }
                    let senders = self.core.bus.senders.clone();
                    std::thread::spawn(move || {
                        let result = rx
                            .recv_timeout(std::time::Duration::from_secs(65))
                            .map_err(|e| format!("wait for plugin persistence: {e}"))
                            .and_then(|reply| reply);
                        senders
                            .send_to_screen(ScreenInstruction::SessionMigration(
                                ScreenRequest::PluginsPaused { operation, result },
                            ))
                            .context("report plugin quiescence")
                            .non_fatal();
                    });
                    Ok(())
                })();
                if let Err(e) = result {
                    let _ = reply.send(Err(format!("{e:#}")));
                }
            },
            ScreenRequest::PluginsPaused { operation, result } => {
                self.transfer
                    .plugins_paused(&self.core.bus.senders, operation, result);
            },
            ScreenRequest::ReadersPaused { operation, result } => {
                let Some(state) = self.transfer.migration.as_ref() else {
                    return;
                };
                if state.operation != operation || state.stage != Stage::Pausing {
                    return;
                }
                let (tx, rx) = crossbeam::channel::bounded(1);
                let deadline = state.deadline;
                let senders = self.core.bus.senders.clone();
                if let Err(error) = senders.send_to_pty_writer(
                    yinz_bus::pty_writer::PtyWriteInstruction::MigrationBarrier {
                        deadline,
                        reply: tx,
                    },
                ) {
                    self.session_migration(ScreenRequest::InputDrained {
                        operation,
                        result: Err(format!("drain migration input: {error:#}")),
                    });
                    return;
                }
                std::thread::spawn(move || {
                    let result = result.and_then(|addresses| {
                        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            .map_err(|e| format!("drain migration input: {e}"))
                            .and_then(|r| r)
                            .map(|()| addresses)
                    });
                    senders
                        .send_to_screen(ScreenInstruction::SessionMigration(
                            ScreenRequest::InputDrained { operation, result },
                        ))
                        .context("report drained migration input")
                        .non_fatal();
                });
            },
            ScreenRequest::InputDrained { operation, result } => {
                self.transfer
                    .input_drained(&mut self.core, &self.agents, operation, result);
            },
            ScreenRequest::Released { operation, results } => {
                if let Some(release) = self.transfer.record_release(&operation, results) {
                    self.remove_migration_tabs(&release.remove_tabs);
                    self.transfer
                        .finish_release(&operation, release.receipts_lost);
                }
            },
            ScreenRequest::Adopt {
                operation,
                snapshot,
                client,
                reply,
            } => {
                // A source re-adopting its own snapshot owns the session's hooks again.
                self.unseal_agent_reports(&operation);
                let result: Result<()> = (|| {
                    let mut document = migration::load_snapshot(&snapshot, &operation)?;
                    if let Some(state) = self.transfer.migration.as_ref()
                        && state.operation == operation
                        && state.stage == Stage::Recovery
                        && state.prepared.is_empty()
                    {
                        // A destination or cold rollback can fail after partial
                        // adoption. Hand back this process's ownership before retrying
                        // from its original grid and durable detached output.
                        let (aborted, received) = crossbeam::channel::bounded(1);
                        self.core
                            .bus
                            .senders
                            .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Abort {
                                operation: operation.clone(),
                                reply: aborted,
                            }))
                            .context("reconcile failed source readoption")?;
                        if let Some(state) = self.transfer.migration.as_mut() {
                            state.stage = Stage::Recovering;
                        }
                        let senders = self.core.bus.senders.clone();
                        let retry_reply = reply.clone();
                        std::thread::spawn(move || {
                            let result = received
                                .recv_timeout(std::time::Duration::from_secs(120))
                                .map_err(|error| {
                                    format!("wait for source readoption handback: {error}")
                                })
                                .and_then(|result| result);
                            match result {
                                Ok(()) => {
                                    if let Err(error) = senders.send_to_screen(
                                        ScreenInstruction::SessionMigration(ScreenRequest::Adopt {
                                            operation,
                                            snapshot,
                                            client,
                                            reply: retry_reply.clone(),
                                        }),
                                    ) {
                                        let _ = retry_reply.send(Err(format!(
                                            "retry source readoption: {error:#}"
                                        )));
                                    }
                                },
                                Err(error) => {
                                    let _ = retry_reply.send(Err(error));
                                },
                            }
                        });
                        return Ok(());
                    }
                    if let Some(state) = self.transfer.migration.as_mut()
                        && state.operation == operation
                        && matches!(state.stage, Stage::Releasing | Stage::Recovery)
                        && !state.prepared.is_empty()
                        && document.inventory.instance_id == self.core.instance_id.to_string()
                    {
                        state.stage = Stage::Recovering;
                        if let Some(release) = state.release_reply.take() {
                            let _ = release
                                .send(Err("source recovery superseded the release request".into()));
                        }
                        self.core
                            .bus
                            .senders
                            .send_to_pty(PtyInstruction::SessionMigration(
                                PtyRequest::ReconcileSource {
                                    operation,
                                    path: snapshot,
                                    client,
                                    reply: reply.clone(),
                                },
                            ))
                            .context("reconcile partially released source ownership")?;
                        return Ok(());
                    }
                    if let Some(state) = &self.transfer.migration {
                        anyhow::ensure!(
                            state.operation == operation,
                            "another migration is active"
                        );
                        if state.stage == Stage::Adopted {
                            let _ = reply.send(Ok(state.snapshot.mapping.clone()));
                            return Ok(());
                        }
                        anyhow::ensure!(
                            state.stage == Stage::Released,
                            "migration ownership is not ready for adoption"
                        );
                    }
                    anyhow::ensure!(
                        matches!(
                            document.phase,
                            MigrationPhase::Released | MigrationPhase::Recovery
                        ),
                        "snapshot is not released and adoptable"
                    );
                    anyhow::ensure!(
                        document.errors.is_empty(),
                        "snapshot has unresolved ownership errors; recover those before adoption"
                    );
                    anyhow::ensure!(self.core.tabs.values().all(|tab|tab.get_all_pane_ids().iter().all(|id|!matches!(id,PaneId::Terminal(_)))),"replacement session already contains live or held terminals; refusing to overwrite them");
                    for tab in &document.tabs {
                        tab.payload
                            .validate_relationships()
                            .map_err(|e| anyhow!("{e}"))?;
                    }
                    self.revoke_provisional_epoch();
                    self.transfer.native_capture = self
                        .provisional_adoption_budget(&operation, &document.inventory.instance_id);
                    for run in &document.inventory.paneless_plugins {
                        self.core
                            .bus
                            .senders
                            .send_to_plugin(
                                yinz_bus::plugins::PluginInstruction::LoadBackgroundPlugin(
                                    run.clone(),
                                    client,
                                ),
                            )
                            .context("recreate migrated paneless plugin")?;
                    }
                    // Host placement works while guest executors are paused.
                    // Keep rollback plugins paused too: their queued unloads
                    // precede replacement loads, which start only after Finish.
                    document.phase = MigrationPhase::Adopting;
                    migration::save_snapshot(&snapshot, &document)?;
                    self.core
                        .bus
                        .senders
                        .session_update_quiesced
                        .store(true, std::sync::atomic::Ordering::Release);
                    self.transfer
                        .begin_adoption(snapshot.clone(), document.clone(), reply.clone());
                    self.core
                        .bus
                        .senders
                        .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Adopt {
                            snapshot: Box::new(document),
                            client,
                            path: snapshot,
                            reply: reply.clone(),
                        }))
                        .context("adopt recorded session terminals")
                })();
                if let Err(e) = result {
                    let _ = reply.send(Err(format!("{e:#}")));
                }
            },
            ScreenRequest::Adopted {
                snapshot,
                result,
                client,
                path,
                reply,
            } => {
                let Some((mut state, tabs)) =
                    self.transfer.adoption_result(*snapshot, result, &reply)
                else {
                    return;
                };
                let placement = state.place_adopted_tabs(tabs, |tab, panes| {
                    self.place_adopted_tab_at(
                        tab.payload.clone(),
                        panes,
                        client,
                        true,
                        None,
                        None,
                        None,
                        Some(tab.source_tab_id),
                    )
                });
                self.transfer.finish_placing_tabs(state, path, placement);
            },
            ScreenRequest::SourceReconciled {
                operation,
                path,
                client,
                reply,
                result,
            } => {
                if let Some(prepared) = self.transfer.source_reconciled(&operation, result, &reply)
                {
                    self.remove_migration_tabs(&prepared);
                    self.session_migration(ScreenRequest::Adopt {
                        operation,
                        snapshot: path,
                        client,
                        reply,
                    });
                }
            },
            ScreenRequest::Abort { operation, reply } => {
                if self
                    .transfer
                    .migration
                    .as_ref()
                    .is_some_and(|state| state.operation == operation)
                {
                    self.disarm_provisional_text();
                }
                self.unseal_agent_reports(&operation);
                self.transfer
                    .abort(&self.core.bus.senders, operation, reply)
            },
            ScreenRequest::Aborted {
                operation,
                result,
                reply,
            } => {
                let Some(state) = self.transfer.begin_handback_completion(&operation, &reply)
                else {
                    return;
                };
                if result.is_ok() {
                    // PTY acknowledged handback. Detach the destination's pane objects
                    // without sending ClosePane to the live terminals.
                    let ids: Vec<_> = self.core.tabs.keys().copied().collect();
                    for id in ids {
                        if let Some(tab) = self.core.tabs.get_mut(&id) {
                            let pane_ids = tab.get_all_pane_ids();
                            let _ = tab.extract_warp_panes(&pane_ids);
                        }
                        self.core.tabs.remove(&id);
                        self.warp.pending_warp_relationships.remove(&id);
                    }
                    self.core.active_tab_ids.clear();
                    self.active_tabs_changed();
                }
                self.transfer.finish_handback(state, result, reply);
            },
            ScreenRequest::TabReplayed { operation, tab } => {
                self.transfer.tab_replayed(&operation, tab);
                self.finish_migration_replay();
            },
            ScreenRequest::Rename {
                operation,
                name,
                client,
                reply,
            } => {
                let result = (|| -> Result<RenameOutcome> {
                    let state = self
                        .transfer
                        .migration
                        .as_ref()
                        .context("no migration is active")?;
                    anyhow::ensure!(
                        state.operation == operation
                            && matches!(state.stage, Stage::Released | Stage::Adopted),
                        "migration is not ready to rename its endpoint"
                    );
                    if self.core.session_name == name {
                        let ownership = self
                            .core
                            .bus
                            .senders
                            .session_ownership
                            .as_ref()
                            .and_then(std::sync::Weak::upgrade)
                            .context("missing migration session ownership")?;
                        let paths = self.core.bus.senders.context()?.paths.clone();
                        let destination = paths.socket_dir().join(&name);
                        let endpoint = ownership.socket_path();
                        if endpoint != destination {
                            let private = endpoint
                                .file_name()
                                .context("private session endpoint has no name")?
                                .to_string_lossy()
                                .into_owned()
                                .into();
                            ownership
                                .relocate(&destination)
                                .context("publish migrated session endpoint")?;
                            // This server noted its run under the private name. The session is
                            // public by now, so a failure is not one of the update: if the run
                            // is not moved, a crash is just not followed by an offer to recover
                            // the session.
                            yinz_runtime::session_recovery::relocate(
                                &paths.session_info_folder(&private),
                                &paths.session_info_folder(&name),
                            )
                            .context("publish the recovery run of a migrated session")
                            .non_fatal();
                            self.save_session(None)
                                .context("save published migration checkpoint")?;
                        }
                    } else {
                        // Migration moves an endpoint while transferred
                        // supervisors retain the original logical session.
                        // Relabeling or enumerating detached panes here would
                        // alter ownership outside this migration snapshot.
                        let given_up = if state.stage == Stage::Released {
                            let paths = &self.core.bus.senders.context()?.paths;
                            let name = self.core.session_name.clone();
                            Some(GivenUpName::new(name, &operation, paths))
                        } else {
                            None
                        };
                        let refusal = self
                            .rename_session_with_pty_relabel(name.clone(), false)
                            .context("rename migration session endpoint")?;
                        if let Some(refusal) = refusal {
                            // The requester tries again, so this is not a failure yet.
                            if refusal.checkpoint_busy {
                                log::warn!("{}", refusal.message);
                                return Ok(RenameOutcome::CheckpointBusy(refusal.message));
                            }
                            let refusal = refusal.message;
                            log::error!("{refusal}");
                            if let Some(os_input) = &self.core.bus.os_input {
                                os_input
                                    .send_to_client(
                                        client,
                                        ServerToClientMsg::LogError {
                                            lines: vec![refusal.clone()],
                                        },
                                    )
                                    .non_fatal();
                            }
                            return Err(anyhow!(refusal));
                        }
                        self.transfer.given_up_name = given_up;
                    }
                    anyhow::ensure!(
                        self.core.session_name == name,
                        "session endpoint rename was refused"
                    );
                    Ok(RenameOutcome::Renamed)
                })()
                .map_err(|e| format!("{e:#}"));
                let _ = reply.send(result);
            },
            ScreenRequest::Finish { operation, reply } => {
                if self
                    .transfer
                    .completed_migration
                    .as_ref()
                    .is_some_and(|(completed, _, _)| completed == &operation)
                {
                    let _ = reply.send(Ok(()));
                    return;
                }
                let result = (|| -> Result<()> {
                    let state = self
                        .transfer
                        .migration
                        .as_mut()
                        .context("no migration is active")?;
                    anyhow::ensure!(
                        state.operation == operation,
                        "stale session migration finish"
                    );
                    if state.stage == Stage::Finishing {
                        state.finish_replies.push(reply.clone());
                        return Ok(());
                    }
                    anyhow::ensure!(
                        matches!(state.stage, Stage::Adopted | Stage::Repairing),
                        "session migration is not ready to commit"
                    );
                    if state.stage == Stage::Adopted {
                        self.retarget_deferred_plugin_panes();
                    }
                    let state = self
                        .transfer
                        .migration
                        .as_mut()
                        .context("no migration is active")?;
                    state.stage = Stage::Finishing;
                    state.finish_replies.push(reply.clone());
                    // Paused background services must see the complete restored
                    // manifest before running again. Intermediate removal or
                    // placement reports could otherwise delete durable latches.
                    if let Err(error) = self.log_and_report_session_state() {
                        self.session_migration(ScreenRequest::PluginsResumed {
                            operation: operation.clone(),
                            result: Err(format!(
                                "publish restored session before plugin resume: {error:#}"
                            )),
                        });
                        return Ok(());
                    }
                    let (tx, rx) = std::sync::mpsc::channel();
                    if let Err(error) = self.core.bus.senders.send_to_plugin(
                        yinz_bus::plugins::PluginInstruction::ResumeAfterUpdate {
                            operation: operation.clone(),
                            reply: tx,
                        },
                    ) {
                        self.session_migration(ScreenRequest::PluginsResumed {
                            operation: operation.clone(),
                            result: Err(format!("resume migrated plugins: {error:#}")),
                        });
                        return Ok(());
                    }
                    let senders = self.core.bus.senders.clone();
                    std::thread::spawn(move || {
                        let result = rx
                            .recv_timeout(std::time::Duration::from_secs(65))
                            .map_err(|error| format!("wait for migrated plugin readiness: {error}"))
                            .and_then(|result| result);
                        senders
                            .send_to_screen(ScreenInstruction::SessionMigration(
                                ScreenRequest::PluginsResumed { operation, result },
                            ))
                            .context("report migrated plugin readiness")
                            .non_fatal();
                    });
                    Ok(())
                })();
                if let Err(error) = result {
                    let _ = reply.send(Err(format!("{error:#}")));
                }
            },
            ScreenRequest::PluginsResumed { operation, result } => {
                let Some(state) = self.transfer.migration.as_mut() else {
                    return;
                };
                if state.operation != operation || state.stage != Stage::Finishing {
                    return;
                }
                let replies = std::mem::take(&mut state.finish_replies);
                if result.is_err() {
                    self.disarm_provisional_text();
                }
                let activation = (|| -> Result<()> {
                    let state = self
                        .transfer
                        .migration
                        .as_ref()
                        .context("migration disappeared before commit")?;
                    self.core
                        .bus
                        .senders
                        .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Resume))
                        .context("resume migrated terminal output")?;
                    for tab in self.core.tabs.values_mut() {
                        for id in tab.get_all_pane_ids() {
                            if let Some(term) = tab.get_terminal_mut(id) {
                                term.set_warp_pending(false);
                            }
                        }
                    }
                    let map = state.snapshot.mapping.panes.clone();
                    let source =
                        state.snapshot.inventory.instance_id == self.core.instance_id.to_string();
                    // Process exit notifications may have arrived while readers
                    // were paused. Preserve those, mapping source IDs on rollback;
                    // stale structural callbacks must not target reused IDs.
                    // A slot given up for a plugin that will not fill it is one of these.
                    // Agent reports are kept too: the hook was acknowledged, and carried
                    // lifecycle tracking would otherwise miss the transition it reported.
                    // So are plugin reports, which are still here when Finish failed at once.
                    // So is what a client said of its terminal or its request to repaint it, which
                    // it does not repeat.
                    self.transfer.migration_deferred.retain_mut(|event| {
                        if event.profile().migration.at_commit == AtCommit::Apply {
                            return true;
                        }
                        let id = match event {
                            event if terminal_report(event).is_some() => return true,
                            ScreenInstruction::HoldPane(id, ..)
                            | ScreenInstruction::ClosePane(id, ..)
                            | ScreenInstruction::GiveUpSlot(id) => id,
                            ScreenInstruction::AgentReport(report, _) => &mut report.pane_id,
                            _ => return false,
                        };
                        if source {
                            if let Some((_, to)) = map.iter().find(|(from, _)| from == id) {
                                *id = *to;
                            } else {
                                return false;
                            }
                        }
                        true
                    });
                    self.core
                        .bus
                        .senders
                        .session_update_quiesced
                        .store(false, std::sync::atomic::Ordering::Release);
                    Ok(())
                })()
                .map_err(|error| format!("{error:#}"));
                let result = match activation {
                    Ok(()) => {
                        if result.is_ok() {
                            if self.transfer.native_capture.is_none() {
                                self.rearm_provisional_text_after_finish(&operation);
                            }
                            if let Some(state) = self.transfer.migration.take() {
                                self.transfer.native_epoch =
                                    Some(yinz_bus::native_update::ReceiptEpoch::new());
                                self.transfer.completed_migration = Some((
                                    operation.clone(),
                                    state.snapshot.inventory,
                                    state.snapshot.mapping,
                                ));
                            }
                        } else if let Some(state) = self.transfer.migration.as_mut() {
                            // The coordinator has durably committed to this
                            // owner before Finish. Keep terminals usable so a
                            // client can repair plugin load errors,
                            // retaining the receipt and backups for Finish retry.
                            state.stage = Stage::Repairing;
                        }
                        result
                    },
                    Err(error) => {
                        if let Some(state) = self.transfer.migration.as_mut() {
                            state.stage = Stage::Adopted;
                        }
                        Err(error)
                    },
                };
                for reply in replies {
                    let _ = reply.send(result.clone());
                }
            },
            ScreenRequest::TakeAgentReports { operation, reply } => {
                let result = (|| -> Result<()> {
                    let state = self
                        .transfer
                        .migration
                        .as_ref()
                        .context("no migration is active")?;
                    anyhow::ensure!(
                        state.operation == operation
                            && state.stage == Stage::Released
                            && state.forward_agent_reports,
                        "only a released source that carried agent tracking hands over its reports"
                    );
                    let senders = &self.core.bus.senders;
                    *senders
                        .agent_reports_sealed
                        .lock()
                        .map_err(|_| anyhow!("agent report seal poisoned"))? = true;
                    // Every report the router accepted before the seal is already queued
                    // ahead of this marker.
                    senders
                        .send_to_screen(ScreenInstruction::SessionMigration(
                            ScreenRequest::AgentReportsSealed {
                                operation,
                                reply: reply.clone(),
                            },
                        ))
                        .context("queue agent report handover")
                })();
                if let Err(error) = result {
                    let _ = reply.send(Err(format!("{error:#}")));
                }
            },
            ScreenRequest::AgentReportsSealed { operation, reply } => {
                let result = match &self.transfer.migration {
                    Some(state) if state.operation == operation && state.stage == Stage::Released => {
                        // Clones: a rollback still replays these on this server.
                        Ok(self
                            .transfer
                            .migration_deferred
                            .iter()
                            .filter_map(|event| match event {
                                ScreenInstruction::AgentReport(report, _) => Some(report.clone()),
                                _ => None,
                            })
                            .collect())
                    },
                    _ => Err("session migration left the released stage before its agent reports were handed over".into()),
                };
                let _ = reply.send(result);
            },
            ScreenRequest::ReplayAgentReports {
                operation,
                reports,
                reply,
            } => {
                let result = match &self.transfer.migration {
                    Some(state)
                        if state.operation == operation && state.stage == Stage::Adopted =>
                    {
                        // The source accepted these before this server owned the session
                        // name, so they precede anything this server deferred itself.
                        let accepted_at = Instant::now();
                        for report in reports.into_iter().rev() {
                            self.transfer
                                .migration_deferred
                                .push_front(ScreenInstruction::AgentReport(report, accepted_at));
                        }
                        Ok(())
                    },
                    _ => Err(
                        "only an adopted replacement can replay the source's agent reports".into(),
                    ),
                };
                let _ = reply.send(result);
            },
            ScreenRequest::RestoreClient {
                operation,
                source,
                destination,
                reply,
            } => {
                let result = (|| -> Result<()> {
                    let (inventory, mapping) = if let Some(state) = &self.transfer.migration {
                        anyhow::ensure!(
                            state.operation == operation
                                && matches!(
                                    state.stage,
                                    Stage::Adopted | Stage::Finishing | Stage::Repairing
                                ),
                            "session migration is not ready to restore clients"
                        );
                        (
                            state.snapshot.inventory.clone(),
                            state.snapshot.mapping.clone(),
                        )
                    } else {
                        let (completed, inventory, mapping) = self
                            .transfer
                            .completed_migration
                            .as_ref()
                            .context("no completed migration has client state")?;
                        anyhow::ensure!(
                            completed == &operation,
                            "stale migration client restoration"
                        );
                        (inventory.clone(), mapping.clone())
                    };
                    let focus = inventory
                        .clients
                        .iter()
                        .find(|client| client.client_id == source)
                        .context("source client was not captured by this migration")?;
                    self.restore_migration_client(focus, destination, &mapping)?;
                    self.migrated_client_returned(source);
                    self.force_client_repaint(destination);
                    self.transfer
                        .pending_update_client_ready
                        .insert(destination, (operation.clone(), source));
                    self.render().context("render restored migration client")?;
                    Ok(())
                })()
                .map_err(|error| format!("{error:#}"));
                let _ = reply.send(result);
            },
        }
    }

    fn restore_migration_client(
        &mut self,
        focus: &ClientFocus,
        destination: ClientId,
        mapping: &SessionMigrationMap,
    ) -> Result<()> {
        anyhow::ensure!(
            self.core.connected_clients.borrow().contains(&destination),
            "migration client has not attached"
        );
        let tab = |id: TabId| {
            mapping
                .tabs
                .iter()
                .find(|(from, _)| *from == id)
                .map(|(_, to)| *to)
        };
        let pane = |id: PaneId| {
            mapping
                .panes
                .iter()
                .find(|(from, _)| *from == id)
                .map(|(_, to)| *to)
        };
        let mut mode = focus.mode_info.clone();
        mode.session_name = Some(self.core.session_name.clone());
        // The cutout belongs to the destination's own window, which reports it once
        // and again only when it changes: keep any report it already made.
        // Likewise its connection: the source recorded how the old one was made.
        let own = self.core.mode_info.get(&destination);
        mode.top_cutout = own.and_then(|mode_info| mode_info.top_cutout);
        mode.over_ssh = own.and_then(|mode_info| mode_info.over_ssh);
        mode.over_quic = own.and_then(|mode_info| mode_info.over_quic);
        mode.predictive_echo = own.and_then(|mode_info| mode_info.predictive_echo);
        self.core.mode_info.insert(destination, mode.clone());
        for tab in self.core.tabs.values_mut() {
            tab.change_mode_info(mode.clone(), destination);
        }
        // A late reattach can follow a natural process exit or a plugin repair
        // that replaced its pane. Keep the valid focus chosen by AddClient
        // when the original target has since disappeared.
        if let Some(tab_id) = focus.tab_id.and_then(tab)
            && let Some(position) = self.core.tabs.get(&tab_id).map(|tab| tab.position())
        {
            self.switch_active_tab(position, None, true, destination)
                .context("restore migrated client tab")?;
            // Switching only logs that the client had no tab to leave.
            anyhow::ensure!(
                self.tab_serving_client(&destination) == Some(tab_id),
                "client {destination} could not be placed in migrated tab {tab_id}"
            );
            if let Some(pane_id) = focus.pane_id.and_then(pane)
                && self
                    .core
                    .tabs
                    .get(&tab_id)
                    .is_some_and(|tab| tab.get_pane_with_id(pane_id).is_some())
            {
                self.core
                    .tabs
                    .get_mut(&tab_id)
                    .context("missing migrated focus tab")?
                    .focus_pane_with_id(pane_id, false, false, destination)
                    .context("restore migrated client pane")?;
            }
        }
        self.core.tab_history.insert(
            destination,
            focus
                .tab_history
                .iter()
                .filter_map(|id| tab(*id))
                .filter(|id| self.core.tabs.contains_key(id))
                .collect(),
        );
        self.core.pane_history.insert(
            destination,
            focus
                .pane_history
                .iter()
                .filter_map(|id| pane(*id))
                .filter(|id| {
                    self.core
                        .tabs
                        .values()
                        .any(|tab| tab.get_pane_with_id(*id).is_some())
                })
                .collect(),
        );
        self.core
            .current_pane_group
            .borrow_mut()
            .restore_client_group(
                destination,
                focus
                    .marked_panes
                    .iter()
                    .filter_map(|id| pane(*id))
                    .filter(|id| {
                        self.core
                            .tabs
                            .values()
                            .any(|tab| tab.get_pane_with_id(*id).is_some())
                    })
                    .collect(),
            );
        self.broadcast_mode_update(mode, Some(destination))
            .context("restore migrated mode presentation")?;
        Ok(())
    }

    /// The tab `client` sees and types into, if that tab also counts the client: a client whose
    /// tab does not receives no frames and reaches nothing.
    fn tab_serving_client(&self, client: &ClientId) -> Option<TabId> {
        self.core.active_tab_ids.get(client).copied().filter(|id| {
            self.core
                .tabs
                .get(id)
                .is_some_and(|tab| tab.has_connected_client(client))
        })
    }

    /// Puts every attached client that has no tab in the restored tab it was in, or in the
    /// default one. Releasing the last tab leaves all of the source's clients without a tab.
    ///
    /// All of them are placed before the state of any is restored: in a mirrored session a
    /// switch moves every client, and moves only those that the tab it leaves counts.
    fn return_clients_to_restored_tabs(
        &mut self,
        inventory: &SessionMigrationInventory,
        restored_tab: impl Fn(TabId) -> Option<TabId>,
    ) -> Result<()> {
        let stranded: Vec<ClientId> = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .copied()
            .filter(|client| self.tab_serving_client(client).is_none())
            .collect();
        let mut destinations = HashSet::new();
        for client in &stranded {
            let captured = inventory
                .clients
                .iter()
                .find(|focus| focus.source_attachment() == *client)
                .and_then(|focus| focus.tab_id);
            let tab_id = captured
                .into_iter()
                .chain([inventory.global_last_active_tab])
                .filter_map(&restored_tab)
                .find(|id| self.core.tabs.contains_key(id))
                .or_else(|| self.core.tabs.keys().next().copied())
                .with_context(|| format!("no restored tab for client {client}"))?;
            let mode = self.core.mode_info.get(client).cloned();
            let tab = self
                .core
                .tabs
                .get_mut(&tab_id)
                .context("missing restored tab")?;
            let was_unviewed = tab.has_no_connected_clients();
            tab.add_client(*client, mode)
                .with_context(|| format!("return client {client} to restored tab {tab_id}"))?;
            if was_unviewed {
                tab.visible(true)
                    .with_context(|| format!("show restored tab {tab_id}"))?;
            }
            self.update_client_tab_focus(*client, tab_id);
            destinations.insert(tab_id);
        }
        if stranded.is_empty() {
            return Ok(());
        }
        self.active_tabs_changed();
        for tab_id in destinations {
            // An incomplete reflow retries on the next frame.
            self.recompute_tab_size(tab_id)
                .context("size a restored tab for its clients")
                .non_fatal();
            self.ready_tab_for_viewers(tab_id);
            self.await_first_plugin_frames(tab_id);
        }
        // Their terminals still show what the released tabs drew.
        for client in stranded {
            self.force_client_repaint(client);
        }
        self.render().context("render the returned clients")
    }

    fn finish_migration_replay(&mut self) {
        let Some(mut state) = self.transfer.take_replayed_adoption() else {
            return;
        };
        let saved = self
            .restore_migration_focus(&state.snapshot.inventory, &state.snapshot.mapping)
            .and_then(|()| {
                state.stage = Stage::Adopted;
                state.snapshot.phase = MigrationPhase::Adopted;
                migration::save_snapshot(&state.path, &state.snapshot)
            });
        let state = self.transfer.migration.insert(state);
        if let Err(error) = saved {
            self.disarm_provisional_text();
            self.transfer.fail_migration_adoption(format!("{error:#}"));
        } else if let Some(reply) = state.adoption_reply.take() {
            let _ = reply.send(Ok(state.snapshot.mapping.clone()));
        }
    }

    pub(super) fn restore_migration_focus(
        &mut self,
        inventory: &SessionMigrationInventory,
        mapping: &SessionMigrationMap,
    ) -> Result<()> {
        let restoring_source = inventory.instance_id == self.core.instance_id.to_string();
        self.await_migrated_clients(inventory);
        let mapped_tab = |id: TabId| {
            mapping
                .tabs
                .iter()
                .find(|(from, _)| *from == id)
                .map(|(_, to)| *to)
        };
        if restoring_source {
            self.return_clients_to_restored_tabs(inventory, mapped_tab)
                .context("return attached clients to the restored session")?;
        }
        if let Some(tab) = mapped_tab(inventory.global_last_active_tab) {
            // Placing tabs focuses the bootstrap coordinator on each new tab.
            // Its eventual disconnect must not replace the restored default
            // with whichever tab happened to be placed last.
            let bootstrap_clients: Vec<_> = self
                .core
                .connected_clients
                .borrow()
                .iter()
                .copied()
                .filter(|id| {
                    !restoring_source
                        || !inventory
                            .clients
                            .iter()
                            .any(|focus| focus.source_attachment() == *id)
                })
                .collect();
            let position = self
                .core
                .tabs
                .get(&tab)
                .context("missing migrated default tab")?
                .position();
            for client in bootstrap_clients {
                self.switch_active_tab(position, None, true, client)
                    .context("restore migration bootstrap focus")?;
            }
            self.core.global_last_active_tab_id = tab;
        }
        // After the bootstrap clients: in a mirrored session their switch took every client along.
        for focus in &inventory.clients {
            // Numeric client IDs belong to a server incarnation. A replacement
            // bootstrap connection can happen to reuse an original user's ID.
            if restoring_source
                && self
                    .core
                    .connected_clients
                    .borrow()
                    .contains(&focus.source_attachment())
            {
                self.restore_migration_client(focus, focus.source_attachment(), mapping)?;
            }
        }
        for (id, preferred) in &inventory.tab_group_preferences {
            if let Some(group) = self.core.tab_groups.get_mut(id) {
                group.preferred = preferred.and_then(mapped_tab);
            }
        }
        Ok(())
    }

    fn rearm_provisional_text_after_finish(&mut self, operation: &str) {
        let Some(state) = &self.transfer.migration else {
            return;
        };
        let Some(budget) =
            self.provisional_adoption_budget(operation, &state.snapshot.inventory.instance_id)
        else {
            return;
        };
        let mapped: HashSet<_> = state
            .snapshot
            .mapping
            .panes
            .iter()
            .map(|(_, to)| *to)
            .collect();
        for tab in self.core.tabs.values_mut() {
            for pane in tab.get_all_pane_ids() {
                if mapped.contains(&pane)
                    && let Some(terminal) = tab.get_terminal_mut(pane)
                {
                    terminal.set_provisional_text_budget(Some(budget.clone()));
                }
            }
        }
        self.transfer.native_capture = Some(budget);
    }

    pub(super) fn finish_migration_tab(&mut self, tab_id: TabId, slots: &[PaneId]) {
        let Some(mut state) = self.transfer.migration.take() else {
            return;
        };
        let Some(source) = state.pending_tabs.remove(&tab_id) else {
            self.transfer.migration = Some(state);
            return;
        };
        let result: Result<()> = (|| {
            anyhow::ensure!(
                source.slots.len() == slots.len(),
                "migrated layout slot count changed"
            );
            let mut payloads = source
                .payload
                .tiled_panes
                .iter()
                .chain(&source.payload.floating_panes);
            for (source_id, destination_id) in source.slots.iter().zip(slots) {
                match (source_id, destination_id) {
                    (PaneId::Plugin(_), PaneId::Plugin(_)) => {},
                    (PaneId::Terminal(_), PaneId::Terminal(_)) => {
                        let held = payloads.next().and_then(|pane| pane.held.as_ref());
                        let (_, saved) = source
                            .terminal_states
                            .iter()
                            .find(|(id, _)| id == source_id)
                            .with_context(|| format!("missing migration state for {source_id}"))?;
                        let terminal = self.core.tabs.get_mut(&tab_id)
                            .and_then(|tab| tab.get_terminal_mut(*destination_id))
                            .with_context(|| format!("destination {destination_id} for {source_id} has no placed terminal"))?;
                        terminal
                            .restore_migration_state(saved.clone())
                            .map_err(|e| anyhow!("restore {source_id}: {e}"))?;
                        // An app's pane is never held, and its app still runs.
                        if let Some(held) =
                            held.filter(|held| held.app.is_none() && !terminal.is_held())
                        {
                            // Its supervisor died after this state was captured, so the state is
                            // of a running program. It ends like one whose exit arrives during
                            // the handoff: once this commits, so that a failed attempt runs no
                            // exit hooks. Unlike that one it is always held.
                            let queued = self.transfer.take_queued_exit(*source_id);
                            self.transfer.migration_deferred.push_back(
                                ScreenInstruction::HoldPane(
                                    *destination_id,
                                    held.exit_status.or(queued),
                                    held.command.clone(),
                                ),
                            );
                        }
                        terminal.set_provisional_text_budget(self.transfer.native_capture.clone());
                    },
                    _ => {
                        return Err(anyhow!(
                        "migration slot {source_id} has wrong destination kind {destination_id}"
                    ))
                    },
                }
            }
            state
                .snapshot
                .mapping
                .panes
                .extend(source.slots.iter().copied().zip(slots.iter().copied()));
            self.core
                .tabs
                .get_mut(&tab_id)
                .context("missing migrated tab state")?
                .restore_migration_state(source.state, &state.snapshot.mapping.panes)
                .context("restore tab behavior")?;
            migration::save_snapshot(&state.path, &state.snapshot)?;
            Ok(())
        })();
        self.transfer.migration = Some(state);
        if let Err(error) = result {
            self.disarm_provisional_text();
            self.transfer.fail_migration_adoption(format!("{error:#}"));
        }
    }
}

impl crate::screen::MigrationController {
    /// Drops the exits queued for a terminal that is given up, and returns the first status they
    /// report. A supervisor that dies between the pause and its release queues one that would
    /// close the pane, and an earlier placement of the same terminal queued its hold. What a user
    /// or a waiting command asked for stays queued.
    fn take_queued_exit(&mut self, terminal: PaneId) -> Option<i32> {
        let mut exit_status = None;
        self.migration_deferred.retain(|event| match event {
            ScreenInstruction::HoldPane(id, status, _)
            | ScreenInstruction::ClosePane(id, None, None, status)
                if *id == terminal =>
            {
                exit_status = exit_status.or(*status);
                false
            },
            _ => true,
        });
        exit_status
    }
    pub(in crate::screen) fn migration_tab_pending(&self, tab: TabId) -> bool {
        self.migration
            .as_ref()
            .is_some_and(|s| s.pending_tabs.contains_key(&tab))
    }
    pub(in crate::screen) fn fail_migration_adoption(&mut self, error: String) {
        if let Some(state) = self.migration.as_mut() {
            state.stage = Stage::Recovery;
            state.snapshot.phase = MigrationPhase::Recovery;
            state.snapshot.errors.push(error.clone());
            migration::save_snapshot(&state.path, &state.snapshot)
                .context("record failed session placement")
                .non_fatal();
            if let Some(reply) = state.adoption_reply.take() {
                let _ = reply.send(Err(error));
            }
        }
    }
}

impl super::Screen {
    /// Ends the adoption of another server's session, if one is under way, because of `error`.
    pub(super) fn fail_adoption_in_progress(&mut self, error: &anyhow::Error) {
        if self
            .transfer
            .migration
            .as_ref()
            .is_some_and(|state| state.stage == Stage::Adopting)
        {
            self.disarm_provisional_text();
            self.transfer
                .fail_migration_adoption(format!("session adoption failed: {error:#}"));
        }
    }
}

impl super::MigrationController {
    pub(super) fn on_client_removed(&mut self, client_id: ClientId) {
        self.pending_update_client_ready.remove(&client_id);
    }
}

impl super::MigrationController {
    /// The next report of what became of a plugin that the handoff held back, once it commits.
    /// The event loop asks before it receives anything newer, which could undo the report.
    fn next_deferred_plugin_report(&mut self) -> Option<ScreenInstruction> {
        if self.migration.as_ref()?.stage != Stage::Finishing {
            return None;
        }
        let position = self
            .migration_deferred
            .iter_mut()
            .position(|event| event.profile().migration.at_commit == AtCommit::Apply)?;
        self.migration_deferred.remove(position)
    }

    /// Holds `event` back in order unless its profile admits it at this point of the
    /// migration.
    pub(super) fn defer_for_migration(
        &mut self,
        mut event: ScreenInstruction,
        replayed: bool,
    ) -> Option<ScreenInstruction> {
        let Some(state) = &self.migration else {
            if self.preparing_migration.is_some() && !event.profile().migration.preparing {
                self.migration_deferred.push_back(event);
                return None;
            }
            return Some(event);
        };
        // Finish is the coordinator's irreversible commit boundary. Plugin
        // startup callbacks must be able to complete their normal host work
        // before the readiness acknowledgement; old deferred source events
        // remain separate and are discarded when commit completes, except the
        // plugin reports that `next_deferred_plugin_report` applies first.
        let finishing = matches!(state.stage, Stage::Finishing | Stage::Repairing);
        let admitted = finishing
            || match event.profile().migration.migrating {
                Migrating::Always => true,
                Migrating::Adopted => state.stage == Stage::Adopted,
                Migrating::Adopting => state.stage == Stage::Adopting,
                Migrating::Never => false,
            };
        // A plugin's pane ends the wait for its repository, or its run without a pane. If a
        // report of either is held back, the pane must stay behind it, or the commit would begin
        // the wait again, take the pane away or send the plugin its events twice.
        let precedes_plugin_report = !finishing
            && matches!(&event, ScreenInstruction::AddPlugin(request)
            if self.migration_deferred.iter().any(|deferred| {
                matches!(deferred, ScreenInstruction::PluginResolving { plugin_id, .. }
                    | ScreenInstruction::PluginPaneless { plugin_id, .. }
                    | ScreenInstruction::UpdateBackgroundPluginSubscriptions(plugin_id, ..)
                    if *plugin_id == request.plugin_id)
            }));
        // Deferred reports replay only after plugins resume. A newer report about the same agent
        // or terminal must queue behind them, or the older state would overwrite it.
        // A replayed report is already in order; requeueing it would invert or cycle them.
        let overtakes = !replayed
            && self
                .migration_deferred
                .iter()
                .any(|deferred| report_updates(&event, deferred));
        if admitted && !precedes_plugin_report && !overtakes {
            Some(event)
        } else {
            self.migration_deferred.push_back(event);
            None
        }
    }
}

#[cfg(test)]
impl super::MigrationController {
    pub(super) fn migration_stage_for_test(&self) -> Option<Stage> {
        self.migration.as_ref().map(|state| state.stage)
    }

    /// Puts the controller at `stage` of a handoff, or preparing one when `stage` is `None`,
    /// without the work that reaches it, so a test can ask what each point admits.
    pub(super) fn enter_migration_stage_for_test(&mut self, stage: Option<Stage>) {
        self.migration_deferred.clear();
        let Some(stage) = stage else {
            self.migration = None;
            self.preparing_migration = Some("admission test".into());
            return;
        };
        self.preparing_migration = None;
        self.migration = Some(MigrationState {
            operation: "admission test".into(),
            path: PathBuf::new(),
            stage,
            snapshot: SessionMigrationSnapshot {
                format: SESSION_MIGRATION_FORMAT,
                operation: "admission test".into(),
                inventory: SessionMigrationInventory {
                    format: SESSION_MIGRATION_FORMAT,
                    session_name: yinz_types::internal_ids::SessionName::new("source"),
                    instance_id: String::new(),
                    tabs: vec![],
                    clients: vec![],
                    remote_hosts: vec![],
                    global_last_active_tab: TabId::new(0),
                    tab_group_preferences: vec![],
                    paneless_plugins: vec![],
                    display_size: None,
                },
                phase: MigrationPhase::Prepared,
                tabs: vec![],
                mapping: Default::default(),
                errors: vec![],
                ownership: vec![],
                terminals: vec![],
            },
            prepared: vec![],
            held: HashMap::new(),
            deadline: Instant::now(),
            release_reply: None,
            adoption_reply: None,
            finish_replies: vec![],
            pending_tabs: HashMap::new(),
            replay_tabs: HashSet::new(),
            pending_host_drain: None,
            forward_agent_reports: false,
            destination_pane_metadata: false,
        });
    }
}

/// The client whose terminal `event` describes or asks to repaint. A client reports the state of
/// its terminal when it attaches and then only when it changes. It asks for a repaint once and
/// waits for the answer.
fn terminal_report(event: &ScreenInstruction) -> Option<ClientId> {
    use ScreenInstruction as I;
    match event {
        I::RecomputeTabSize(client, _)
        | I::TerminalPixelDimensions(client, _)
        | I::PaneMetrics(client, _)
        | I::TopRowCutout(client, _)
        | I::TerminalBackgroundColor(client, _)
        | I::TerminalForegroundColor(client, _)
        | I::TerminalColorRegisters(client, _)
        | I::HostTerminalThemeChanged(client, _)
        | I::HostTerminalFocusChanged(client, _)
        | I::HostTerminalParked(client, _)
        | I::WindowVisibility(client, _)
        | I::NativeRenderRequest(client, _)
        | I::NavigationShortcuts(client, _)
        | I::RequestRepaint(client)
        | I::SetStructuredRenderSupport {
            client_id: client, ..
        }
        | I::SetKittyGraphicsSupport {
            client_id: client, ..
        }
        | I::SetKeyboardCapability {
            client_id: client, ..
        }
        | I::SetSixelSupport {
            client_id: client, ..
        }
        | I::SetSynchronizedOutputSupport {
            client_id: client, ..
        } => Some(*client),
        _ => None,
    }
}

/// Whether `newer` reports the state that `older` reported, of the same agent or terminal.
fn report_updates(newer: &ScreenInstruction, older: &ScreenInstruction) -> bool {
    match (newer, older) {
        (ScreenInstruction::AgentReport(newer, _), ScreenInstruction::AgentReport(older, _)) => {
            newer.pane_id == older.pane_id
        },
        _ => {
            std::mem::discriminant(newer) == std::mem::discriminant(older)
                && terminal_report(newer).is_some()
                && terminal_report(newer) == terminal_report(older)
        },
    }
}

/// Without a coordinator that forwards this source's acknowledged agent reports, a hook
/// deferred here never reaches the destination, so captured tracking could predate it.
fn omit_agent_tracking(snapshot: &mut SessionMigrationSnapshot) {
    for tab in &mut snapshot.tabs {
        for pane in tab
            .payload
            .tiled_panes
            .iter_mut()
            .chain(tab.payload.floating_panes.iter_mut())
        {
            pane.agent_tracking = None;
        }
    }
}

fn resume_migration_plugins(senders: &yinz_bus::thread_bus::ThreadSenders, operation: &str) {
    let (reply, _) = std::sync::mpsc::channel();
    senders
        .send_to_plugin(yinz_bus::plugins::PluginInstruction::ResumeAfterUpdate {
            operation: operation.into(),
            reply,
        })
        .context("resume plugins after session update")
        .non_fatal();
}

impl super::MigrationController {
    fn begin_release(
        &mut self,
        path: PathBuf,
        document: SessionMigrationSnapshot,
        prepared: Vec<(TabId, PreparedTabWarp)>,
        held: HashMap<TerminalId, HeldTerminal>,
        deadline: Instant,
        forward_agent_reports: bool,
        destination_pane_metadata: bool,
        reply: Reply<SessionMigrationSnapshot>,
    ) {
        self.preparing_migration = None;
        self.migration = Some(MigrationState {
            operation: document.operation.clone(),
            path,
            stage: Stage::Pausing,
            snapshot: document,
            prepared,
            held,
            deadline,
            release_reply: Some(reply),
            adoption_reply: None,
            finish_replies: vec![],
            pending_tabs: HashMap::new(),
            replay_tabs: Default::default(),
            pending_host_drain: None,
            forward_agent_reports,
            destination_pane_metadata,
        });
    }

    fn begin_adoption(
        &mut self,
        path: PathBuf,
        document: SessionMigrationSnapshot,
        reply: Reply<SessionMigrationMap>,
    ) {
        self.migration = Some(MigrationState {
            operation: document.operation.clone(),
            path,
            stage: Stage::Adopting,
            snapshot: document,
            prepared: vec![],
            held: HashMap::new(),
            deadline: Instant::now(),
            release_reply: None,
            adoption_reply: Some(reply),
            finish_replies: vec![],
            pending_tabs: HashMap::new(),
            replay_tabs: Default::default(),
            pending_host_drain: None,
            forward_agent_reports: false,
            destination_pane_metadata: false,
        });
    }

    fn record_release(
        &mut self,
        operation: &str,
        results: Vec<(
            TerminalId,
            Result<yinz_bus::warp::ReleasedPaneForWarp, String>,
        )>,
    ) -> Option<ReleaseCompletion> {
        let state = self
            .migration
            .as_mut()
            .filter(|s| s.operation == operation && s.stage == Stage::Releasing)?;
        // PTY durably records each transition before reporting the batch.
        // Retain those receipts rather than overwriting them with the
        // screen's older pre-release snapshot.
        let reloaded = migration::load_snapshot(&state.path, operation);
        let receipts_lost = reloaded.is_err();
        match reloaded {
            Ok(document) => {
                state.snapshot = document;
                state.snapshot.errors.clear();
            },
            Err(error) => {
                state.snapshot.errors =
                    vec![format!("reload terminal release receipts: {error:#}")];
            },
        }
        state
            .snapshot
            .errors
            .extend(results.into_iter().filter_map(|(id, result)| {
                result.err().map(|error| format!("terminal_{id}: {error}"))
            }));
        let remove_tabs = if state.snapshot.errors.is_empty() {
            state.stage = Stage::Released;
            state.snapshot.phase = MigrationPhase::Released;
            state.prepared.clone()
        } else {
            state.stage = Stage::Recovery;
            state.snapshot.phase = MigrationPhase::Recovery;
            vec![]
        };
        Some(ReleaseCompletion {
            remove_tabs,
            receipts_lost,
        })
    }

    fn finish_release(&mut self, operation: &str, receipts_lost: bool) {
        let Some(state) = self.migration.as_mut().filter(|s| s.operation == operation) else {
            return;
        };
        // Without the PTY's durable receipts, this screen copy still
        // records pre-release ownership; never write it over them.
        let saved = if receipts_lost {
            Ok(())
        } else {
            migration::save_snapshot(&state.path, &state.snapshot)
        };
        if let Some(reply) = state.release_reply.take() {
            let result=saved.and_then(|()| {
                        anyhow::ensure!(state.stage==Stage::Released,"some terminal releases are uncertain; retain both servers and recover operation {} from {}",state.operation,state.path.display());
                        Ok(state.snapshot.clone())
                    }).map_err(|e|format!("{e:#}"));
            let _ = reply.send(result);
        }
    }

    fn take_pausing(&mut self, operation: &str) -> Option<MigrationState> {
        self.migration
            .take_if(|s| s.operation == operation && s.stage == Stage::Pausing)
    }

    fn release_terminals(
        &mut self,
        mut state: MigrationState,
        terminals: Vec<TerminalId>,
    ) -> PtyRequest {
        state.stage = Stage::Releasing;
        let instruction = PtyRequest::Release {
            operation: state.operation.clone(),
            terminals,
            held: state.held.clone(),
            deadline: state.deadline,
            path: state.path.clone(),
        };
        self.migration = Some(state);
        instruction
    }

    fn revert_unsent_release(&mut self) {
        // Sending failed, so no terminal ownership changed.
        // Revert the journal before allowing source actions.
        if let Some(state) = self.migration.as_mut() {
            state.stage = Stage::Pausing;
            state.snapshot.phase = MigrationPhase::Prepared;
            migration::save_snapshot(&state.path, &state.snapshot)
                .context("record untouched source after send failure")
                .non_fatal();
        }
    }

    fn abort(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        operation: String,
        reply: Reply<()>,
    ) {
        match self.migration.as_ref() {
            None => {
                if self
                    .preparing_migration
                    .as_deref()
                    .is_some_and(|active| active != operation)
                {
                    let _ = reply.send(Err("a different session migration is preparing".into()));
                } else {
                    self.preparing_migration = None;
                    senders
                        .session_update_quiesced
                        .store(false, std::sync::atomic::Ordering::Release);
                    let _ = reply.send(Ok(()));
                }
            },
            Some(state) if state.operation != operation => {
                let _ = reply.send(Err("a different session migration is active".into()));
            },
            Some(state) if state.stage == Stage::Released && state.prepared.is_empty() => {
                // A lost handback acknowledgement must be retryable. Source
                // releases retain their prepared tabs and still require adoption.
                // The source may already have updated this shared snapshot;
                // a repeated destination acknowledgement must not rewrite it.
                let _ = reply.send(Ok(()));
            },
            Some(state) if state.stage == Stage::Pausing => {
                self.migration = None;
                senders
                    .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Resume))
                    .context("resume cancelled source preparation")
                    .non_fatal();
                resume_migration_plugins(senders, &operation);
                senders
                    .session_update_quiesced
                    .store(false, std::sync::atomic::Ordering::Release);
                let _ = reply.send(Ok(()));
            },
            Some(state)
                if matches!(
                    state.stage,
                    Stage::Adopting | Stage::Adopted | Stage::Recovery
                ) && state.prepared.is_empty() =>
            {
                let sent = senders
                    .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Abort {
                        operation,
                        reply: reply.clone(),
                    }))
                    .context("release destination before source recovery");
                match sent {
                    Ok(()) => {
                        if let Some(state) = self.migration.as_mut() {
                            state.stage = Stage::Recovering;
                        }
                    },
                    Err(error) => {
                        let _ = reply.send(Err(format!("{error:#}")));
                    },
                }
            },
            Some(_) => {
                let _=reply.send(Err("source terminal ownership has changed or is changing; restore the durable snapshot before resuming".into()));
            },
        }
    }

    fn tab_replayed(&mut self, operation: &str, tab: TabId) {
        if let Some(state) = self.migration.as_mut()
            && state.operation == operation
            && state.stage == Stage::Adopting
        {
            state.replay_tabs.remove(&tab);
        }
    }
}

impl super::ScreenCore {
    fn migration_output_pending(&mut self) -> bool {
        self.tabs.values_mut().any(|tab| {
            tab.get_all_pane_ids().iter().any(|id| {
                tab.get_terminal_mut(*id)
                    .is_some_and(|pane| pane.is_forward_paused())
            })
        })
    }

    /// What runs each terminal before any of them is paused. One whose address the backend
    /// refuses gets no entry: the pause asks for the same address and decides then.
    fn terminal_owners(
        &self,
        terminals: &[TerminalId],
        held: &HashMap<TerminalId, HeldTerminal>,
    ) -> Vec<(PaneId, TerminalOwner)> {
        terminals
            .iter()
            .filter_map(|id| {
                let owner = if held.contains_key(id) {
                    TerminalOwner::Held
                } else {
                    let address = self
                        .bus
                        .os_input
                        .as_ref()?
                        .terminal_migration_address(*id)
                        .with_context(|| format!("record what runs terminal_{id}"));
                    match address {
                        Ok(address) => self.terminal_owner(&address),
                        Err(error) => {
                            log::warn!("{error:#}");
                            return None;
                        },
                    }
                };
                Some((PaneId::Terminal(*id), owner))
            })
            .collect()
    }

    fn terminal_owner(&self, address: &crate::os_input_output::ReleasedPane) -> TerminalOwner {
        use crate::os_input_output::ReleasedPane;
        match address {
            ReleasedPane::Held(_) => TerminalOwner::Held,
            ReleasedPane::Remote(_) => TerminalOwner::Remote,
            ReleasedPane::Local(host) => TerminalOwner::Supervisor {
                pid: host.host_pid.get(),
                incarnation: self.bus.os_input.as_ref().and_then(|os| {
                    os.process_incarnation(host.host_pid)
                        .with_context(|| format!("identify supervisor {}", host.host_pid))
                        .to_log()
                        .ok()
                }),
            },
        }
    }

    fn migration_tab_snapshot(
        &self,
        agents: &super::AgentController,
        id: TabId,
        prepared: &mut PreparedTabWarp,
        addresses: &HashMap<TerminalId, crate::os_input_output::ReleasedPane>,
    ) -> Result<MigrationTab> {
        let tab = self
            .tabs
            .get(&id)
            .context("missing source tab during snapshot")?;
        prepared.capture_pane_metadata(tab);
        let mut terminal_states = Vec::new();
        let mut serialize = |pane_id: &PaneId| -> Result<WarpedPane> {
            let PaneId::Terminal(terminal) = pane_id else {
                return Err(anyhow!("plugin occupies a terminal migration slot"));
            };
            let pane = tab
                .get_pane_with_id(*pane_id)
                .context("missing source terminal during snapshot")?;
            let terminal_pane = pane
                .terminal()
                .with_context(|| format!("missing source terminal_{terminal}"))?;
            let state = terminal_pane
                .migration_state()
                .map_err(|e| anyhow!("terminal_{terminal}: {e}"))?;
            terminal_states.push((*pane_id, state));
            let address = Screen::warp_address(
                addresses
                    .get(terminal)
                    .context("missing terminal recovery address")?
                    .clone(),
            )
            .map_err(|e| anyhow!("{e}"))?;
            Ok(WarpedPane {
                held: address.held,
                host_id: address.host_id,
                control_socket: address.control_socket,
                remote: address.remote,
                caption: (!pane.has_explicit_title() && pane.custom_title().is_none())
                    .then(|| pane.current_title()),
                bracketed_paste: terminal_pane.supports_bracketed_paste(),
                agent: terminal_pane.agent_info().cloned(),
                agent_input: agents.warped_agent_input(self, *pane_id),
                agent_tracking: agents.migration_agent_tracking(self, *pane_id),
                ..Default::default()
            })
        };
        let tiled_panes = prepared
            .tiled_panes
            .iter()
            .map(&mut serialize)
            .collect::<Result<_>>()?;
        let floating_panes = prepared
            .floating_panes
            .iter()
            .map(&mut serialize)
            .collect::<Result<_>>()?;
        Ok(MigrationTab {
            source_tab_id: id,
            slots: prepared.slots.clone(),
            terminal_states,
            local_replay: vec![],
            state: tab.migration_state().map_err(|e| anyhow!("{e}"))?,
            payload: WarpedTab {
                source_instance_id: Some(self.instance_id.to_string()),
                relationships: prepared.relationships.clone(),
                name: prepared.name.clone(),
                user_named: prepared.user_named,
                tiled_layout: prepared.tiled_layout.clone(),
                floating_layout: prepared.floating_layout.clone(),
                tiled_panes,
                floating_panes,
                hide_floating_panes: prepared.hide_floating_panes,
            },
        })
    }
}

impl super::MigrationController {
    fn cancel_migration_preparation(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        error: String,
    ) {
        let Some(mut state) = self.migration.take() else {
            return;
        };
        if state.stage != Stage::Pausing {
            self.migration = Some(state);
            return;
        }
        senders
            .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Resume))
            .context("resume untouched migration source")
            .non_fatal();
        resume_migration_plugins(senders, &state.operation);
        senders
            .session_update_quiesced
            .store(false, std::sync::atomic::Ordering::Release);
        if let Some(reply) = state.release_reply.take() {
            let _ = reply.send(Err(error));
        }
    }

    fn plugins_paused(
        &mut self,
        senders: &yinz_bus::thread_bus::ThreadSenders,
        operation: String,
        result: Result<(), String>,
    ) {
        let Some(mut state) = self.take_pausing(&operation) else {
            return;
        };
        match result {
            Ok(()) => {
                let terminals = state
                    .prepared
                    .iter()
                    .flat_map(|(_, tab)| tab.tiled_panes.iter().chain(&tab.floating_panes))
                    .filter_map(|id| match id {
                        PaneId::Terminal(id) => Some(*id),
                        _ => None,
                    })
                    .collect();
                let instruction = PtyRequest::Pause {
                    operation,
                    terminals,
                    held: state.held.clone(),
                    deadline: state.deadline,
                };
                self.migration = Some(state);
                if let Err(error) = senders
                    .send_to_pty(PtyInstruction::SessionMigration(instruction))
                    .context("pause session output readers")
                {
                    self.cancel_migration_preparation(senders, format!("{error:#}"));
                }
            },
            Err(error) => {
                resume_migration_plugins(senders, &operation);
                senders
                    .session_update_quiesced
                    .store(false, std::sync::atomic::Ordering::Release);
                if let Some(reply) = state.release_reply.take() {
                    let _ = reply.send(Err(error));
                }
            },
        }
    }
    fn input_drained(
        &mut self,
        core: &mut super::ScreenCore,
        agents: &super::AgentController,
        operation: String,
        result: Result<Vec<(TerminalId, crate::os_input_output::ReleasedPane)>, String>,
    ) {
        let Some(mut state) = self.take_pausing(&operation) else {
            return;
        };
        if result.is_ok() && core.migration_output_pending() {
            state.pending_host_drain = result.ok();
            self.migration = Some(state);
            return;
        }
        let prepared = (|| {
            let addresses: HashMap<_, _> =
                result.map_err(|e| anyhow!("{e}"))?.into_iter().collect();
            anyhow::ensure!(
                Instant::now() < state.deadline,
                "migration expired before terminal ownership changed"
            );
            state.snapshot.tabs = state
                .prepared
                .iter_mut()
                .map(|(id, tab)| core.migration_tab_snapshot(agents, *id, tab, &addresses))
                .collect::<Result<_>>()?;
            if !state.destination_pane_metadata {
                for tab in &state.snapshot.tabs {
                    anyhow::ensure!(
                        !tab.has_pane_metadata().map_err(|e| anyhow!(e))?,
                        "destination does not support pane metadata"
                    );
                }
            }
            if !state.forward_agent_reports {
                omit_agent_tracking(&mut state.snapshot);
            }
            state.snapshot.phase = MigrationPhase::Releasing;
            state.snapshot.ownership = addresses
                .keys()
                .map(|id| (PaneId::Terminal(*id), MigrationOwnership::Source))
                .collect();
            state.snapshot.terminals = addresses
                .iter()
                .map(|(id, address)| (PaneId::Terminal(*id), core.terminal_owner(address)))
                .collect();
            anyhow::ensure!(
                Instant::now() < state.deadline,
                "migration expired while serializing its terminals"
            );
            migration::save_snapshot(&state.path, &state.snapshot)?;
            Ok(addresses.keys().copied().collect())
        })();
        match prepared {
            Ok(terminals) => {
                let instruction = self.release_terminals(state, terminals);
                if let Err(error) = core
                    .bus
                    .senders
                    .send_to_pty(PtyInstruction::SessionMigration(instruction))
                    .context("release durably recorded session terminals")
                {
                    self.revert_unsent_release();
                    self.cancel_migration_preparation(&core.bus.senders, format!("{error:#}"));
                }
            },
            Err(error) => {
                core.bus
                    .senders
                    .send_to_pty(PtyInstruction::SessionMigration(PtyRequest::Resume))
                    .context("resume untouched source session")
                    .non_fatal();
                resume_migration_plugins(&core.bus.senders, &state.operation);
                core.bus
                    .senders
                    .session_update_quiesced
                    .store(false, std::sync::atomic::Ordering::Release);
                if let Some(reply) = state.release_reply {
                    let _ = reply.send(Err(format!("{error:#}")));
                }
            },
        }
    }
}

impl super::MigrationController {
    fn take_replayed_adoption(&mut self) -> Option<MigrationState> {
        self.migration.take_if(|state| {
            state.stage == Stage::Adopting
                && state.pending_tabs.is_empty()
                && state.replay_tabs.is_empty()
        })
    }
}

impl MigrationState {
    fn place_adopted_tabs(
        &mut self,
        adopted: Vec<yinz_bus::pty::AdoptedTabPanes>,
        mut place: impl FnMut(&MigrationTab, yinz_bus::pty::AdoptedTabPanes) -> Result<()>,
    ) -> Result<()> {
        for (tab, panes) in self.snapshot.tabs.iter().zip(adopted) {
            let destination = tab.source_tab_id;
            self.pending_tabs.insert(destination, tab.clone());
            self.replay_tabs.insert(destination);
            self.snapshot
                .mapping
                .tabs
                .push((tab.source_tab_id, destination));
            place(tab, panes)?;
        }
        Ok(())
    }
}

impl super::MigrationController {
    fn adoption_result(
        &mut self,
        snapshot: SessionMigrationSnapshot,
        result: Result<Vec<yinz_bus::pty::AdoptedTabPanes>, String>,
        reply: &Reply<SessionMigrationMap>,
    ) -> Option<(MigrationState, Vec<yinz_bus::pty::AdoptedTabPanes>)> {
        let Some(state) = self.migration.as_mut() else {
            let _ = reply.send(Err("destination migration disappeared".into()));
            return None;
        };
        if state.operation != snapshot.operation {
            let _ = reply.send(Err("stale session adoption result".into()));
            return None;
        }
        state.snapshot = snapshot;
        match result {
            Ok(tabs) => self.migration.take().map(|state| (state, tabs)),
            Err(error) => {
                state.stage = Stage::Recovery;
                let _ = reply.send(Err(error));
                None
            },
        }
    }

    fn finish_placing_tabs(
        &mut self,
        mut state: MigrationState,
        path: PathBuf,
        result: Result<()>,
    ) {
        state.path = path;
        self.migration = Some(state);
        if let Err(error) = result {
            self.fail_migration_adoption(format!("{error:#}"));
        }
    }

    fn source_reconciled(
        &mut self,
        operation: &str,
        result: Result<Box<SessionMigrationSnapshot>, String>,
        reply: &Reply<SessionMigrationMap>,
    ) -> Option<Vec<(TabId, PreparedTabWarp)>> {
        let Some(state) = self.migration.as_mut() else {
            let _ = reply.send(Err(
                "source migration disappeared during reconciliation".into()
            ));
            return None;
        };
        if state.operation != operation || state.stage != Stage::Recovering {
            let _ = reply.send(Err("stale source reconciliation result".into()));
            return None;
        }
        match result {
            Err(error) => {
                state.stage = Stage::Recovery;
                let _ = reply.send(Err(error));
                None
            },
            Ok(snapshot) => {
                state.snapshot = *snapshot;
                state.stage = Stage::Released;
                Some(state.prepared.clone())
            },
        }
    }

    fn begin_handback_completion(
        &mut self,
        operation: &str,
        reply: &Reply<()>,
    ) -> Option<MigrationState> {
        match &self.migration {
            None => {
                let _ = reply.send(Err("destination migration disappeared during abort".into()));
            },
            Some(state) if state.operation != operation => {
                let _ = reply.send(Err("stale migration abort".into()));
            },
            Some(_) => return self.migration.take(),
        }
        None
    }

    fn finish_handback(
        &mut self,
        mut state: MigrationState,
        result: Result<(), String>,
        reply: Reply<()>,
    ) {
        let result = result.and_then(|()| {
            state.pending_tabs.clear();
            state.snapshot.phase = MigrationPhase::Released;
            state.snapshot.errors.clear();
            state.snapshot.mapping = Default::default();
            for (_, owner) in &mut state.snapshot.ownership {
                *owner = MigrationOwnership::Released;
            }
            migration::save_snapshot(&state.path, &state.snapshot).map_err(|e| format!("{e:#}"))
        });
        state.stage = if result.is_ok() {
            Stage::Released
        } else {
            Stage::Recovery
        };
        self.migration = Some(state);
        let _ = reply.send(result);
    }
}
