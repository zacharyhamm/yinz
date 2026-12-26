use crate::observe::{Observation, PendingWait, WaitingNotification};
use agent_proto::{
    agents::{self, AgentPane, AgentStatus, HookFeed, HookPhase},
    location::Location,
    panes, paths, projects,
    service_api::{self, AgentCounts, CountsReply, Subscribers, Subscription},
    store::{self, Backend, Owner, SessionRows, TabProject},
    wire::PollReply,
};
use std::collections::{BTreeMap, BTreeSet};
use yinz_tile::prelude::provider::AgentProvider;
use yinz_tile::prelude::*;

#[derive(Default)]
pub struct BootstrapLookup {
    /// Empty or unsuccessful lookups supply no command evidence.
    pub command: Option<Vec<String>>,
    pub cwd: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PaneChange {
    Closed,
    Replaced,
    Exited,
    CommandReleased,
    Location {
        tab: Option<TabId>,
        checkout: Option<Location>,
        bubblewrap: Option<String>,
    },
    /// An accepted submission, or the end of a conversation in this pane. `submitted` is the
    /// uncut prompt text, and `None` when there is none to keep.
    Prompt {
        conversation: String,
        submitted: Option<String>,
    },
}

#[derive(Debug, Default)]
pub struct Effects {
    pub panes: Vec<(TerminalId, PaneChange)>,
    pub waiting: Vec<WaitingNotification>,
}

impl Effects {
    /// Add the effects of a later change.
    pub(crate) fn append(&mut self, later: Self) {
        self.panes.extend(later.panes);
        self.waiting.extend(later.waiting);
    }
}

/// Some panes and tabs of this session, by the ids that its rows have.
#[derive(Clone, Debug, Default)]
pub(crate) struct Ids {
    panes: BTreeSet<u32>,
    tabs: BTreeSet<TabId>,
}

impl Ids {
    pub(crate) fn is_empty(&self) -> bool {
        self.panes.is_empty() && self.tabs.is_empty()
    }

    fn remove(&mut self, other: &Self) {
        self.panes.retain(|id| !other.panes.contains(id));
        self.tabs.retain(|id| !other.tabs.contains(id));
    }

    fn delete_mutations(&self, rows: &SessionRows) -> Vec<Mutation> {
        let mut writes = Vec::new();
        if !self.panes.is_empty() {
            writes.push(rows.delete_kinds_mutation(self.panes.iter().copied()));
        }
        if !self.tabs.is_empty() {
            writes.push(rows.delete_tab_projects_mutation(self.tabs.iter().copied()));
        }
        writes
    }
}

/// Complete enrichment supplied by the caller for the current owner.
#[derive(Default)]
pub struct Enrichment {
    pub repositories: BTreeMap<Location, projects::Repository>,
    pub summaries: agents::Summaries,
    pub runs: Vec<agents::AgentRunHeader>,
    pub weekly_remaining_by_pane: BTreeMap<u32, Option<u8>>,
    pub weekly_stale_by_pane: BTreeMap<u32, bool>,
}

#[derive(Default)]
pub(crate) struct Checkout {
    screen: Option<String>,
    screen_deferred: bool,
    bootstrap: Option<String>,
    pty: Option<String>,
    pub(crate) hook: Option<String>,
}

impl Checkout {
    fn observe_screen(&mut self, cwd: Option<String>, replaced: bool) {
        if replaced {
            // Screen can still be reporting the retired process's cached CWD.
            self.screen_deferred = true;
            self.pty = None;
            self.bootstrap = None;
            self.hook = None;
        }
        if let Some(cwd) = cwd
            && self.screen.as_ref() != Some(&cwd)
        {
            self.screen_deferred = replaced;
            self.screen = Some(cwd);
            self.bootstrap = None;
        }
    }

    pub(crate) fn observe_pty(&mut self, cwd: String) {
        self.pty = Some(cwd);
        self.hook = None;
    }

    pub(crate) fn current(&self) -> Option<String> {
        self.hook
            .as_ref()
            .or(self.pty.as_ref())
            .or(self.bootstrap.as_ref())
            .or(self.screen.as_ref().filter(|_| !self.screen_deferred))
            .cloned()
    }
}

/// The serial and the host of the process in a pane. A pane has no serial before its first rerun.
pub(crate) type ProcessIdentity = (Option<u64>, Option<String>);

pub struct State {
    owner: Owner,
    /// Where the kinds and tab projects are. This session's name has no part in it.
    ///
    /// `legacy_session` is cleared once the rows from before the update are known to be imported.
    rows: SessionRows,
    pub(crate) providers: Vec<AgentProvider>,
    pub(crate) view: PollReply,
    pending_manifest: Option<PaneManifest>,
    pub(crate) pending_observations: Vec<Observation>,
    tabs: BTreeSet<TabId>,
    /// What the last settled report had, whatever has become of the view since.
    settled: Option<Ids>,
    /// What the first settled report had and has not closed since. An old row about anything else
    /// is from an earlier session.
    importable: Ids,
    /// Closed panes and tabs whose rows are not deleted yet.
    pub(crate) pending_cleanup: Ids,
    focus_candidates: Option<BTreeSet<PaneId>>,
    bootstrapped: bool,
    // A delayed reply identifies terminals by number and cannot prove their incarnation.
    bootstrap_blocked: BTreeSet<u32>,
    // The screen's launch command is independent of the PTY's foreground samples.
    serials: BTreeMap<u32, u64>,
    launch_commands: BTreeMap<u32, String>,
    pub(crate) commands: BTreeMap<u32, Option<String>>,
    pub(crate) checkouts: BTreeMap<u32, Checkout>,
    pub(crate) pending_release: BTreeSet<u32>,
    pub(crate) waits: BTreeMap<u32, PendingWait>,
    subscribers: Subscribers,
    snapshot_seq: u64,
    counts_seq: u64,
    published_snapshot: Option<String>,
    published_counts: Option<CountsReply>,
    counts: CountsReply,
}

impl State {
    pub fn new(rows: SessionRows, providers: Vec<AgentProvider>) -> Self {
        Self {
            owner: Owner::new(rows.host_id.clone(), SessionName::default()),
            rows,
            providers,
            view: PollReply {
                panes: None,
                suppressed_panes: Vec::new(),
                activity: BTreeMap::new(),
                manual_kinds: BTreeMap::new(),
                yinz_session_name: SessionName::default(),
                repositories: BTreeMap::new(),
                tab_projects: BTreeMap::new(),
                focused: None,
                last_focused_agent: None,
                summaries: BTreeMap::new(),
                hooks: BTreeMap::new(),
                runs: Vec::new(),
            },
            pending_manifest: None,
            pending_observations: Vec::new(),
            tabs: BTreeSet::new(),
            settled: None,
            importable: Ids::default(),
            pending_cleanup: Ids::default(),
            focus_candidates: None,
            bootstrapped: false,
            bootstrap_blocked: BTreeSet::new(),
            serials: BTreeMap::new(),
            launch_commands: BTreeMap::new(),
            commands: BTreeMap::new(),
            checkouts: BTreeMap::new(),
            pending_release: BTreeSet::new(),
            waits: BTreeMap::new(),
            subscribers: Subscribers::default(),
            snapshot_seq: 0,
            counts_seq: 0,
            published_snapshot: None,
            published_counts: None,
            counts: CountsReply::default(),
        }
    }

    pub fn owner(&self) -> &Owner {
        &self.owner
    }

    pub(crate) fn rows(&self) -> &SessionRows {
        &self.rows
    }

    pub fn snapshot(&self) -> &PollReply {
        &self.view
    }

    pub fn bootstrapped(&self) -> bool {
        self.bootstrapped
    }

    pub(crate) fn has_counts_subscriber(&self) -> bool {
        self.subscribers
            .count_recipients(true, None)
            .next()
            .is_some()
    }

    pub(crate) fn has_tab(&self, id: TabId) -> bool {
        self.tabs.contains(&id)
    }

    /// The agent kind of a pane the normal list shows. Hidden panes have none here.
    pub(crate) fn visible_agent(&self, id: u32) -> Option<(&AgentPane, String)> {
        let pane = self
            .view
            .panes
            .iter()
            .flatten()
            .find(|pane| pane.pane_id == id)?;
        Some((pane, self.kind(pane)?))
    }

    pub(crate) fn kind(&self, pane: &AgentPane) -> Option<String> {
        provider::with_snapshot(&self.providers, || {
            agents::classify(pane, &self.view.manual_kinds).map(|(kind, _)| kind)
        })
    }

    /// Record an assignment after its row is committed.
    pub(crate) fn record_assignment(&mut self, tab: TabId, project: String) {
        self.view.tab_projects.insert(tab, project);
    }

    /// Record a registration after its row is committed.
    pub(crate) fn record_manual_kind(&mut self, id: u32, kind: String) {
        self.view.manual_kinds.insert(id, kind);
        self.update_classification();
    }

    pub fn replace_providers(&mut self, providers: Vec<AgentProvider>) {
        self.providers = providers;
        self.update_classification();
    }

    /// Retry when the startup reply has no current session or a newer report is still settling.
    /// The lookup results must belong to this bootstrap reply.
    pub fn bootstrap(
        &mut self,
        current: Option<SessionInfo>,
        mut lookups: BTreeMap<TerminalId, BootstrapLookup>,
        backend: &impl Backend,
    ) -> (Effects, Result<()>) {
        let Some(session) = current.filter(|session| session.is_current_session) else {
            return (Effects::default(), Ok(()));
        };
        if self.bootstrapped || self.is_settling() {
            return (Effects::default(), Ok(()));
        }

        let older_owner = self.owner.is_known() && self.owner.yinz_session_name != session.name;
        if !self.owner.is_known() {
            self.set_owner(session.name);
        }
        let mut effects = Effects::default();
        if self.view.panes.is_none() && !older_owner {
            effects = self.settle(&session.panes, &session.tabs, false, lookups);
        } else if !older_owner {
            for fallback in session.panes.panes.into_values().flatten() {
                let PaneId::Terminal(id) = fallback.id else {
                    continue;
                };
                if self.bootstrap_blocked.contains(&id.get())
                    || self.serials.get(&id.get()).copied() != fallback.process.process_serial
                {
                    continue;
                }
                let observed = self.commands.contains_key(&id.get());
                let Some(pane) = self.pane_mut(id.get()) else {
                    continue;
                };
                let previous = pane.clone();
                let lookup = lookups.remove(&id).unwrap_or_default();
                let mut command = None;
                if !observed && pane.host == fallback.process.host {
                    // A report has only the launch command. What runs now replaces it.
                    command = lookup
                        .command
                        .filter(|argv| !argv.is_empty())
                        .map(|argv| argv.join(" "));
                    pane.command = command
                        .clone()
                        .or_else(|| pane.command.take())
                        .or(fallback.process.terminal_command);
                }
                let cwd = if pane.cwd.is_none() && pane.host == fallback.process.host {
                    lookup.cwd.or(fallback.process.cwd).map(normalized)
                } else {
                    None
                };
                if cwd.is_some() {
                    pane.cwd.clone_from(&cwd);
                }
                if let Some(change) = location_change(pane, Some(&previous)) {
                    effects.panes.push((id, change));
                }
                if command.is_some() {
                    self.commands.insert(id.get(), command);
                }
                if cwd.is_some() {
                    self.checkouts.entry(id.get()).or_default().bootstrap = cwd;
                }
            }
        }
        self.bootstrapped = self.view.panes.is_some();
        if self.bootstrapped {
            self.bootstrap_blocked.clear();
        }
        self.update_classification();
        (effects, self.refresh_metadata(backend))
    }

    /// A bare pane report can answer liveness queries while its positional join is pending.
    pub fn stage_panes(&mut self, manifest: PaneManifest) {
        if let Some(previous) = &self.pending_manifest {
            self.pending_observations.retain(|input| {
                let identity = |view: &PaneManifest| {
                    view.panes
                        .values()
                        .flatten()
                        .find(|p| p.id == PaneId::Terminal(input.pane()))
                        .map(|p| (p.process.process_serial, p.process.host.clone()))
                };
                identity(previous) == identity(&manifest)
            });
        }
        self.pending_manifest = Some(manifest);
    }

    pub fn live_terminals(&self) -> BTreeSet<u32> {
        self.pending_manifest.as_ref().map_or_else(
            || self.all_panes().map(|pane| pane.pane_id).collect(),
            panes::manifest_pane_ids,
        )
    }

    pub(crate) fn process_identity(&self, id: u32) -> ProcessIdentity {
        if let Some(manifest) = &self.pending_manifest {
            return manifest
                .panes
                .values()
                .flatten()
                .find(|p| p.id == PaneId::Terminal(TerminalId::new(id)))
                .map(|p| (p.process.process_serial, p.process.host.clone()))
                .unwrap_or_default();
        }
        (
            self.serials.get(&id).copied(),
            self.all_panes()
                .find(|p| p.pane_id == id)
                .and_then(|p| p.host.clone()),
        )
    }

    pub(crate) fn is_settling(&self) -> bool {
        self.pending_manifest.is_some()
    }

    /// The caller pairs this tab report with the staged panes from the same screen report.
    pub fn settle_tabs(&mut self, tabs: &[TabInfo]) -> Effects {
        let Some(manifest) = self.pending_manifest.take() else {
            return Effects::default();
        };
        self.settle(&manifest, tabs, true, BTreeMap::new())
    }

    /// Current SessionInfo contains its own coherent pane/tab pair. Matching client tabs,
    /// if supplied, carry the client's active tab and visible layer.
    pub fn session_update(
        &mut self,
        current: Option<SessionInfo>,
        client_tabs: Option<&[TabInfo]>,
        backend: &impl Backend,
    ) -> (Effects, Result<()>) {
        let Some(session) = current.filter(|session| session.is_current_session) else {
            return (Effects::default(), Ok(()));
        };
        if self.owner.is_known() && self.owner.yinz_session_name != session.name {
            self.pending_observations.clear();
        }
        if self.is_settling() {
            self.stage_panes(session.panes.clone());
        }
        let owner_changed = self.set_owner(session.name);
        let effects = self.settle(
            &session.panes,
            client_tabs.unwrap_or(&session.tabs),
            !owner_changed,
            BTreeMap::new(),
        );
        if owner_changed && self.is_settling() && self.view.panes.is_some() {
            self.view.panes = None;
            self.view.suppressed_panes.clear();
            self.view.activity.clear();
            self.view.hooks.clear();
            self.launch_commands.clear();
            self.commands.clear();
            self.checkouts.clear();
            self.pending_release.clear();
            self.waits.clear();
            self.tabs.clear();
        }
        let metadata = if owner_changed {
            self.refresh_metadata(backend)
        } else {
            Ok(())
        };
        (effects, metadata)
    }

    /// Take a new name. It is the same session, so its registered kinds and tab projects stay.
    fn set_owner(&mut self, name: SessionName) -> bool {
        if self.owner.yinz_session_name == name {
            return false;
        }
        if self.owner.is_known() {
            self.published_counts = None;
            self.published_snapshot = None;
        }
        self.owner.yinz_session_name = name.clone();
        self.view.yinz_session_name = name;
        self.view.repositories.clear();
        self.view.summaries.clear();
        self.view.runs.clear();
        self.view.focused = None;
        self.view.last_focused_agent = None;
        self.focus_candidates = None;
        self.counts = CountsReply::default();

        true
    }

    fn settle(
        &mut self,
        manifest: &PaneManifest,
        tabs: &[TabInfo],
        same_owner: bool,
        mut lookups: BTreeMap<TerminalId, BootstrapLookup>,
    ) -> Effects {
        let positions: BTreeSet<_> = tabs.iter().map(|tab| tab.position).collect();
        let tab_ids: BTreeSet<_> = tabs.iter().map(|tab| tab.tab_id).collect();
        if positions.len() != tabs.len()
            || tab_ids.len() != tabs.len()
            || manifest
                .panes
                .keys()
                .any(|position| !positions.contains(position))
        {
            self.stage_panes(manifest.clone());
            return Effects::default();
        }
        self.pending_manifest = None;
        let first_replay = self.view.panes.is_none() && !self.pending_observations.is_empty();
        let previous: BTreeMap<_, _> = self
            .all_panes()
            .map(|pane| (pane.pane_id, pane.clone()))
            .collect();
        let mut visible = panes::terminal_panes(manifest, tabs);
        let mut suppressed = panes::suppressed_terminal_panes(manifest, tabs);
        let live = panes::manifest_pane_ids(manifest);
        let serials: BTreeMap<_, _> = manifest
            .panes
            .values()
            .flatten()
            .filter_map(|p| match p.id {
                PaneId::Terminal(id) => Some((id.get(), p.process.process_serial?)),
                _ => None,
            })
            .collect();
        let previous_serials = std::mem::replace(&mut self.serials, serials);
        self.commands.retain(|id, _| live.contains(id));
        self.checkouts.retain(|id, _| live.contains(id));
        let mut effects = Effects::default();
        for id in previous.keys().filter(|id| !live.contains(id)).copied() {
            self.reset_incarnation(id);
            self.launch_commands.remove(&id);
            if same_owner {
                effects
                    .panes
                    .push((TerminalId::new(id), PaneChange::Closed));
            }
        }
        self.settle_ids(Ids {
            panes: live,
            tabs: tab_ids.clone(),
        });
        self.tabs = tab_ids;

        let pending_commands: BTreeSet<_> = self
            .pending_observations
            .iter()
            .filter_map(|input| match input {
                Observation::Command { pane, .. } => Some(pane.get()),
                _ => None,
            })
            .collect();
        for pane in visible.iter_mut().chain(&mut suppressed) {
            let id = pane.pane_id;
            let old = previous.get(&id);
            let launch_changed = match &pane.command {
                Some(command) => self
                    .launch_commands
                    .insert(id, command.clone())
                    .is_some_and(|old| old != *command),
                None => {
                    self.launch_commands.remove(&id);
                    false
                },
            };
            // Defer detection from a launch command when a newer live command is queued.
            if pending_commands.contains(&id)
                && provider::with_snapshot(&self.providers, || {
                    pane.command
                        .as_deref()
                        .and_then(agents::kind_from_command)
                        .is_some()
                })
            {
                pane.command = None;
            }
            let confirmed = old.is_some()
                && self
                    .serials
                    .get(&id)
                    .is_some_and(|serial| previous_serials.get(&id) != Some(serial));
            let replaced = confirmed
                || old.is_some_and(|old| {
                    pane.status == AgentStatus::Running
                        && (old.status != AgentStatus::Running || launch_changed)
                });
            let moved = old.is_some_and(|old| pane.host != old.host);
            // The first report of a new remote pane has no host. Its process can report a command
            // before the next one, which adds the host. A process on another host has a serial.
            let first_host = moved
                && old.is_some_and(|old| old.host.is_none())
                && !previous_serials.contains_key(&id)
                && !self.serials.contains_key(&id);
            if moved || confirmed {
                self.checkouts.remove(&id);
            }
            if (moved && !first_host) || confirmed {
                self.commands.remove(&id);
                self.pending_release.remove(&id);
                if !self.bootstrapped {
                    self.bootstrap_blocked.insert(id);
                }
            }
            if let Some(old) = old {
                if replaced {
                    self.reset_incarnation(id);
                    effects
                        .panes
                        .push((TerminalId::new(id), PaneChange::Replaced));
                } else if !moved || first_host {
                    pane.command = pane.command.take().or_else(|| old.command.clone());
                    pane.detected.clone_from(&old.detected);
                }
            }
            let checkout = self.checkouts.entry(id).or_default();
            checkout.observe_screen(pane.cwd.take().map(normalized), replaced && !confirmed);
            if !self.bootstrap_blocked.contains(&id)
                && let Some(lookup) = lookups.remove(&TerminalId::new(id))
            {
                if let Some(argv) = lookup.command.filter(|argv| !argv.is_empty()) {
                    self.commands
                        .entry(id)
                        .or_insert_with(|| Some(argv.join(" ")));
                }
                if let Some(cwd) = lookup.cwd {
                    checkout.bootstrap = Some(normalized(cwd));
                }
            }
            if let Some(command) = self.commands.get(&id) {
                pane.command.clone_from(command);
            }
            let exited = |pane: &AgentPane| {
                pane.status != AgentStatus::Running
                    || pane
                        .provider_agent
                        .as_ref()
                        .is_some_and(|a| a.state == AgentState::Exited)
            };
            if exited(pane) {
                if old.is_none_or(|old| !exited(old)) {
                    effects
                        .panes
                        .push((TerminalId::new(id), PaneChange::Exited));
                }
                self.forget_observations(id);
            } else if let Some(feed) = pane.provider_agent.as_ref().and_then(HookFeed::from_agent) {
                self.set_feed(id, feed, false);
            } else if old
                .and_then(|old| old.provider_agent.as_ref())
                .and_then(HookFeed::from_agent)
                .is_some()
                || pane
                    .provider_agent
                    .as_ref()
                    .and_then(|agent| agent.session_id.as_ref())
                    .zip(self.view.hooks.get(&id))
                    .is_some_and(|(session, feed)| *session != feed.session_id)
            {
                self.clear_feed(id);
            }
            pane.cwd = self.checkouts.get(&id).and_then(Checkout::current);
            if !first_replay
                && let Some(change) = location_change(pane, if confirmed { None } else { old })
            {
                effects.panes.push((TerminalId::new(id), change));
            }
        }
        self.view.panes = Some(visible);
        self.view.suppressed_panes = suppressed;
        let (focused, candidates) = settled_focus(manifest, tabs);
        self.view.focused = focused;
        self.focus_candidates = Some(candidates);
        self.update_classification();

        for input in std::mem::take(&mut self.pending_observations) {
            self.apply_observation(input, &mut effects);
        }
        if first_replay {
            // Publish the first checkout only after all queued observations are applied.
            effects
                .panes
                .retain(|(_, change)| !matches!(change, PaneChange::Location { .. }));
            effects.panes.extend(self.all_panes().filter_map(|pane| {
                location_change(pane, None).map(|change| (TerminalId::new(pane.pane_id), change))
            }));
        }
        self.deliver_waits(&mut effects);
        effects
    }

    /// Find what has closed since the last settled report. A rename in between changes nothing.
    fn settle_ids(&mut self, open: Ids) {
        // A reused ID belongs to the new pane or tab, even if an earlier delete failed.
        self.pending_cleanup.remove(&open);
        match self.settled.replace(open.clone()) {
            None => self.importable = open,
            Some(mut closed) => {
                closed.remove(&open);
                self.importable.remove(&closed);
                self.pending_cleanup.panes.extend(closed.panes);
                self.pending_cleanup.tabs.extend(closed.tabs);
            },
        }
        self.forget_closed();
    }

    fn forget_closed(&mut self) {
        let closed = &self.pending_cleanup;
        self.view
            .manual_kinds
            .retain(|id, _| !closed.panes.contains(id));
        self.view
            .tab_projects
            .retain(|id, _| !closed.tabs.contains(id));
    }

    fn reset_incarnation(&mut self, id: u32) {
        if self.view.last_focused_agent == Some(id) {
            self.view.last_focused_agent = None;
        }
        self.commands.remove(&id);
        self.pending_release.remove(&id);
        self.forget_observations(id);
        if !self.bootstrapped {
            self.bootstrap_blocked.insert(id);
        }
    }

    pub(crate) fn forget_observations(&mut self, id: u32) {
        self.view.activity.remove(&id);
        self.view.summaries.remove(&id);
        self.clear_feed(id);
    }

    pub(crate) fn all_panes(&self) -> impl Iterator<Item = &AgentPane> {
        self.view
            .panes
            .iter()
            .flatten()
            .chain(&self.view.suppressed_panes)
    }

    /// A pane of the current view, unless a newer report is about to replace the view.
    pub(crate) fn settled_pane(&self, id: TerminalId) -> Option<&AgentPane> {
        self.all_panes()
            .find(|pane| pane.pane_id == id.get() && !self.is_settling())
    }

    pub(crate) fn pane_mut(&mut self, id: u32) -> Option<&mut AgentPane> {
        self.view
            .panes
            .iter_mut()
            .flatten()
            .chain(&mut self.view.suppressed_panes)
            .find(|pane| pane.pane_id == id)
    }

    pub(crate) fn update_classification(&mut self) {
        provider::with_snapshot(&self.providers, || {
            for pane in self
                .view
                .panes
                .iter_mut()
                .flatten()
                .chain(&mut self.view.suppressed_panes)
            {
                if let Some(kind) = pane.command.as_deref().and_then(agents::kind_from_command) {
                    pane.detected = Some(kind);
                    self.pending_release.remove(&pane.pane_id);
                }
            }
            let visible = self.view.panes.as_deref().unwrap_or_default();
            let known =
                |pane: &AgentPane| agents::classify(pane, &self.view.manual_kinds).is_some();
            if let Some(id) = self.view.focused
                && visible.iter().any(|pane| pane.pane_id == id && known(pane))
            {
                self.view.last_focused_agent = Some(id);
            }
            if let Some(id) = self.view.last_focused_agent
                && !visible
                    .iter()
                    .chain(&self.view.suppressed_panes)
                    .any(|pane| pane.pane_id == id && known(pane))
            {
                self.view.last_focused_agent = None;
            }
            self.view.activity.retain(|id, _| {
                visible
                    .binary_search_by_key(id, |pane| pane.pane_id)
                    .is_ok_and(|index| activity_candidate(&visible[index], &self.view.manual_kinds))
            });
        });
    }

    /// Delete the rows of closed panes and tabs. A failed delete is tried again next time.
    pub(crate) fn apply_cleanup(&mut self, backend: &impl Backend) -> Result<()> {
        if self.is_settling() || self.pending_cleanup.is_empty() {
            return Ok(());
        }
        let writes = self.pending_cleanup.delete_mutations(&self.rows);
        self.write_rows(backend, writes)
            .context("removing closed pane and tab metadata")?;
        self.pending_cleanup = Ids::default();
        Ok(())
    }

    /// Write rows of this session, in one batch with the import if that has not happened yet.
    ///
    /// So no import can come after a newer value and overwrite it, or after a delete and bring
    /// the row back.
    pub(crate) fn write_rows(
        &mut self,
        backend: &impl Backend,
        writes: Vec<Mutation>,
    ) -> Result<()> {
        let mut batch = self.pending_import(backend)?;
        let imports = !batch.is_empty();
        batch.extend(writes.iter().cloned());
        let written = match backend.apply(batch) {
            // Another instance can have imported first. The conflict is then not about `writes`.
            Err(WriteError::Conflict(_)) if imports && self.pending_import(backend)?.is_empty() => {
                backend.apply(writes)
            },
            written => written,
        };
        written.map_err(|error| anyhow!("{error}"))?;
        self.rows.incarnation.legacy_session = None;
        Ok(())
    }

    /// The import, if it has not happened yet.
    fn pending_import(&mut self, backend: &impl Backend) -> Result<Vec<Mutation>> {
        if self.rows.incarnation.legacy_session.is_none() {
            return Ok(Vec::new());
        }
        if self.settled.is_none() {
            return Err(anyhow!("the panes of this session are not known yet"));
        }
        let read = |request| fetch(backend, request);
        let kinds = self.rows.read_kinds(read)?;
        let projects = self.rows.read_tab_projects(read)?;
        Ok(self.import_of(kinds.old, projects.old))
    }

    /// The import of what these old rows say about the panes and tabs that it is for. Empty if
    /// it has happened, which this notes.
    fn import_of(
        &mut self,
        kinds: Option<BTreeMap<u32, String>>,
        projects: Option<BTreeMap<TabId, TabProject>>,
    ) -> Vec<Mutation> {
        let (Some(mut kinds), Some(mut projects)) = (kinds, projects) else {
            self.rows.incarnation.legacy_session = None;
            return Vec::new();
        };
        kinds.retain(|id, _| self.importable.panes.contains(id));
        projects.retain(|id, _| self.importable.tabs.contains(id));
        self.rows.import_mutations(&kinds, &projects)
    }

    /// Whether the rows from before an update can be imported now and have not been.
    pub(crate) fn can_import(&self) -> bool {
        self.rows.incarnation.legacy_session.is_some()
            && self.settled.is_some()
            && !self.is_settling()
    }

    /// Refresh both maps atomically, and import the rows from before an update. A failed read
    /// keeps the maps, and a failed import leaves them with the old rows.
    pub fn refresh_metadata(&mut self, backend: &impl Backend) -> Result<()> {
        if !self.owner.is_known() {
            return Ok(());
        }
        let import = self.read_metadata(backend)?;
        if import.is_empty() {
            return Ok(());
        }
        match backend.apply(import) {
            Ok(_) => self.rows.incarnation.legacy_session = None,
            // Another instance imported first.
            Err(WriteError::Conflict(_)) if self.read_metadata(backend)?.is_empty() => {},
            Err(error) => {
                return Err(anyhow!("{error}")).context("importing metadata from before the update")
            },
        }
        Ok(())
    }

    /// Read both maps. Returns the import that is due.
    fn read_metadata(&mut self, backend: &impl Backend) -> Result<Vec<Mutation>> {
        let read = |request| fetch(backend, request);
        let mut kinds = self.rows.read_kinds(read)?;
        let mut assignments = self.rows.read_tab_projects(read)?;
        let projects = fetch(backend, store::project_list_request())?;

        if self.settled.is_some() {
            if let Some(old) = &mut kinds.old {
                old.retain(|id, _| self.importable.panes.contains(id));
            }
            if let Some(old) = &mut assignments.old {
                old.retain(|id, _| self.importable.tabs.contains(id));
            }
        }
        let import = if self.can_import() {
            self.import_of(kinds.old.clone(), assignments.old.clone())
        } else {
            Vec::new()
        };
        let registry = projects::from_rows(&projects);
        let ids = projects::row_ids(&projects);
        self.view.tab_projects = assignments
            .merged()
            .into_iter()
            .filter(|(_, assigned)| assigned.project_id > 0)
            .filter_map(|(tab, assigned)| {
                let project = DataRowId::new(assigned.project_id);
                let mut matches = registry.iter().filter(|(name, entry)| {
                    ids.get(*name) == Some(&project) || entry.replaced_ids.contains(&project)
                });
                let (name, _) = matches.next()?;
                matches.next().is_none().then(|| (tab, name.clone()))
            })
            .collect();
        self.view.manual_kinds = kinds.merged();
        self.forget_closed();
        self.update_classification();
        Ok(import)
    }

    pub(crate) fn clear_feed(&mut self, id: u32) {
        self.view.hooks.remove(&id);
        self.waits.remove(&id);
        if let Some(checkout) = self.checkouts.get_mut(&id) {
            checkout.hook = None;
        }
    }

    pub(crate) fn set_feed(&mut self, id: u32, feed: HookFeed, live_hook: bool) {
        if self
            .view
            .hooks
            .get(&id)
            .is_some_and(|old| old.session_id != feed.session_id)
            && let Some(checkout) = self.checkouts.get_mut(&id)
        {
            checkout.hook = None;
        }
        if feed.phase != HookPhase::Waiting {
            self.waits.remove(&id);
        } else {
            let new_wait = self.view.hooks.get(&id).is_none_or(|old| {
                old.phase != HookPhase::Waiting || old.session_id != feed.session_id
            });
            if new_wait {
                self.waits.insert(
                    id,
                    PendingWait {
                        conversation: feed.session_id.clone(),
                        matched: false,
                    },
                );
            }
            if let Some(wait) = self.waits.get_mut(&id)
                && live_hook
                && wait.conversation == feed.session_id
            {
                wait.matched = true;
            }
        }
        self.view.hooks.insert(id, feed);
    }

    pub(crate) fn deliver_waits(&mut self, effects: &mut Effects) {
        let Some(candidates) = &self.focus_candidates else {
            return;
        };
        provider::with_snapshot(&self.providers, || {
            self.waits.retain(|id, wait| {
                if !wait.matched {
                    return true;
                }
                if candidates.contains(&PaneId::Terminal(TerminalId::new(*id)))
                    && self.view.focused != Some(*id)
                {
                    return true;
                }
                if self.view.focused != Some(*id)
                    && let Some(pane) = self.view.panes.iter().flatten().find(|p| p.pane_id == *id)
                    && let Some(feed) = self.view.hooks.get(id)
                {
                    let kind = agents::classify(pane, &self.view.manual_kinds)
                        .map(|(kind, _)| agents::kind_cell(&kind, None, true));
                    effects.waiting.push(WaitingNotification {
                        pane: TerminalId::new(*id),
                        text: agents::waiting_toast(*id, kind.as_deref(), feed),
                    });
                }
                false
            });
        });
    }

    fn refresh_counts(&mut self) {
        self.counts.counts = provider::with_snapshot(&self.providers, || {
            AgentCounts::from_rows(&agents::strip_rows(
                self.view.panes.as_deref().unwrap_or_default(),
                &self.view.manual_kinds,
                &self.view.activity,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &self.view.summaries,
                &self.view.hooks,
            ))
        });
    }

    // Location publication failed. Answer only the requester from the last published view.
    pub(crate) fn reply_to_subscription(
        &mut self,
        request: Subscription<'_>,
    ) -> Result<Vec<MessageToPlugin>> {
        let Some(id) = self.subscribers.register(request) else {
            return Ok(vec![]);
        };
        Ok(vec![match request {
            Subscription::Snapshot(open) => {
                let published = self
                    .published_snapshot
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()
                    .context("reading published snapshot")?;
                self.snapshot_seq += 1;
                service_api::snapshot(
                    id,
                    self.snapshot_seq,
                    published.as_ref().unwrap_or(&self.view),
                    open.open_request,
                )?
            },
            Subscription::Counts(_) => {
                if self.published_counts.is_none() {
                    self.refresh_counts();
                }
                self.counts_seq += 1;
                service_api::counts(
                    id,
                    self.counts_seq,
                    self.published_counts.as_ref().unwrap_or(&self.counts),
                )?
            },
        }])
    }

    /// Compare both streams after applying the complete enrichment. Explicit requests
    /// can reply from the settled view even while an ordinary publication is deferred.
    pub fn publish(
        &mut self,
        mut enrichment: Enrichment,
        force_snapshot: bool,
        subscription: Option<Subscription<'_>>,
    ) -> Result<Vec<MessageToPlugin>> {
        let requester = subscription.and_then(|request| self.subscribers.register(request));
        let opening = match subscription {
            Some(Subscription::Snapshot(request)) => Some(request),
            _ => None,
        };
        let count_requester = match subscription {
            Some(Subscription::Counts(_)) => requester,
            _ => None,
        };
        let settling = self.is_settling();
        if !settling {
            enrichment.runs.sort_by(|a, b| a.id.cmp(&b.id));
            self.view.repositories = enrichment.repositories;
            self.view.summaries = enrichment.summaries;
            self.view.runs = enrichment.runs;
            self.counts.weekly_remaining_by_pane = enrichment.weekly_remaining_by_pane;
            self.counts.weekly_stale_by_pane = enrichment.weekly_stale_by_pane;
        }
        self.refresh_counts();
        let payload = serde_json::to_string(&self.view).context("serializing service state")?;
        let snapshot_changed = !settling && self.published_snapshot.as_ref() != Some(&payload);
        let counts_changed = !settling && self.published_counts.as_ref() != Some(&self.counts);
        let send_snapshot = snapshot_changed || force_snapshot || opening.is_some();
        let send_counts = counts_changed || count_requester.is_some();
        let mut messages = Vec::new();
        if send_snapshot {
            for (recipient, token) in self.subscribers.snapshot_recipients(opening) {
                messages.push(service_api::snapshot(
                    recipient,
                    self.snapshot_seq + 1,
                    &self.view,
                    token,
                )?);
            }
        }
        if send_counts {
            for recipient in self
                .subscribers
                .count_recipients(counts_changed, count_requester)
            {
                messages.push(service_api::counts(
                    recipient,
                    self.counts_seq + 1,
                    &self.counts,
                )?);
            }
        }
        self.snapshot_seq += u64::from(send_snapshot);
        self.counts_seq += u64::from(send_counts);
        if !settling {
            self.published_snapshot = Some(payload);
            self.published_counts = Some(self.counts.clone());
        }
        Ok(messages)
    }
}

fn settled_focus(manifest: &PaneManifest, tabs: &[TabInfo]) -> (Option<u32>, BTreeSet<PaneId>) {
    let mut active_count = 0;
    let mut candidates = BTreeSet::new();
    for tab in tabs.iter().filter(|tab| tab.active) {
        active_count += 1;
        candidates.extend(
            manifest
                .panes
                .get(&tab.position)
                .into_iter()
                .flatten()
                .filter(|pane| {
                    pane.focus.is_focused
                        && pane.focus.is_floating == tab.are_floating_panes_visible
                        && (!pane.focus.is_suppressed || pane.focus.is_stack_list_member)
                })
                .map(|pane| pane.id),
        );
    }
    let focused = match candidates.first() {
        Some(PaneId::Terminal(id)) if active_count == 1 && candidates.len() == 1 => Some(id.get()),
        _ => None,
    };
    (focused, candidates)
}

pub(crate) fn activity_candidate(pane: &AgentPane, manual: &BTreeMap<u32, String>) -> bool {
    pane.status == AgentStatus::Running
        && pane
            .provider_agent
            .as_ref()
            .is_none_or(|agent| agent.state != AgentState::Exited)
        && agents::classify(pane, manual).is_some()
}

pub(crate) fn normalized(cwd: String) -> String {
    paths::normalize(&cwd).unwrap_or(cwd)
}

pub(crate) fn location_change(pane: &AgentPane, old: Option<&AgentPane>) -> Option<PaneChange> {
    let location = |pane: &AgentPane| PaneChange::Location {
        tab: pane.tab.as_ref().map(|(id, _)| *id),
        checkout: pane.checkout_location(),
        bubblewrap: pane.bubblewrap.clone(),
    };
    let current = location(pane);
    (old.map(location).as_ref() != Some(&current)).then_some(current)
}

fn fetch(backend: &impl Backend, request: FetchRequest) -> Result<DataRows> {
    let rows = backend
        .fetch(&request)
        .map_err(|err| anyhow!("fetching {}: {err}", request.entity))?;
    if rows.truncated {
        return Err(anyhow!("incomplete metadata from {}", request.entity));
    }
    Ok(rows)
}

#[cfg(test)]
#[path = "unit/state.rs"]
pub(crate) mod tests;
