use super::{Builtin, Screen};
use crate::ui::command_palette::{
    escape_literal, CommandPalette, Entry, EntryKind, Field, Form, FormAction, Outcome,
    PluginSection, PEER_AGENT_PREFIX, PROMPT_LIBRARY_ACTION,
};
use crate::ui::prompt_picker;
use std::collections::{BTreeMap, HashMap};
use yinz_bus::command_palette::{
    query::{AgentQuery, ARCHIVE_FIELDS, ARCHIVE_SORTS, LIVE_FIELDS, RESUME_FIELDS},
    AgentAction, HistoryAction, HistoryHeader, HistoryReply, HistoryRow, Instruction, PromptPeer,
    ResumeScope,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    agent::AgentState,
    command_palette::Column,
    data::{PaneId, PaneInfo, PaneManifest, SessionInfo},
    input::actions::Action,
    internal_ids::{ClientId, HostId, SessionName, TabId, TabPosition},
};

pub(in crate::screen) enum LiveAgentTab<'a> {
    Local(TabId),
    Peer {
        socket_name: &'a SessionName,
        session: &'a SessionInfo,
        position: TabPosition,
    },
}

#[derive(Clone)]
pub(in crate::screen) struct LiveAgent {
    pub(in crate::screen) session: SessionName,
    pub(in crate::screen) current_session: bool,
    peer_socket: Option<SessionName>,
    peer_instance: Option<String>,
    unverified_scan: Option<u64>,
    host_id: Option<HostId>,
    pub(in crate::screen) pane: PaneInfo,
    pub(in crate::screen) metadata: BTreeMap<String, String>,
}

/// A peer can rename its socket and a pane can restart a different conversation.
#[derive(PartialEq, Eq, Hash)]
struct AgentPane {
    peer: Option<String>,
    pane: PaneId,
    provider: String,
}

#[derive(PartialEq, Eq)]
enum Conversation {
    Unbound,
    Run(String),
    Session(String),
}

impl Conversation {
    fn follows(&self, previous: &Self) -> bool {
        self == previous || matches!((previous, self), (Self::Unbound, Self::Run(_)))
    }
}

pub(super) struct AgentKey {
    agent: AgentPane,
    conversation: Conversation,
}

impl AgentKey {
    fn from_pane(peer: Option<&str>, pane: &PaneInfo) -> Option<(Self, AgentState)> {
        let agent = pane.process.agent.as_ref()?;
        let state = pane.process.program_status.agent_state(agent.state);
        if pane.process.exited || state == AgentState::Exited {
            return None;
        }
        let key = Self {
            agent: AgentPane {
                peer: peer.map(str::to_owned),
                pane: pane.id,
                provider: agent.kind.clone(),
            },
            conversation: match (&agent.session_id, &agent.run_id) {
                (Some(id), _) => Conversation::Session(id.clone()),
                (None, Some(id)) => Conversation::Run(id.clone()),
                _ => Conversation::Unbound,
            },
        };
        Some((key, state))
    }
}

fn now_us() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as i64
}

pub(in crate::screen) struct PendingAgents {
    attached_at: i64,
    // Keep the latest checkpoint finish even across a missed scan or socket rename.
    observed: HashMap<String, i64>,
    agents: HashMap<AgentPane, (Conversation, AgentState)>,
}

impl Default for PendingAgents {
    fn default() -> Self {
        Self {
            attached_at: now_us(),
            observed: HashMap::new(),
            agents: HashMap::new(),
        }
    }
}

impl PendingAgents {
    fn previous(&self, key: &AgentKey) -> Option<AgentState> {
        let (old, state) = self.agents.get(&key.agent)?;
        key.conversation.follows(old).then_some(*state)
    }

    pub(super) fn contains(&self, key: &AgentKey) -> bool {
        self.previous(key).is_some()
    }

    // One checkpoint contains every pane. Compare all its stamps to the same previous
    // cutoff, including when the instance is ambiguous and none may earn a badge.
    fn observe_checkpoint(&mut self, instance: &str, session: &SessionInfo) -> i64 {
        let since = self
            .observed
            .get(instance)
            .copied()
            .unwrap_or(self.attached_at);
        if let Some(&latest) = session.agent_finished_at_us.values().max()
            && latest > since
        {
            self.observed.insert(instance.to_owned(), latest);
        }
        since
    }
}

fn instance_counts(sessions: &BTreeMap<SessionName, SessionInfo>) -> HashMap<&str, usize> {
    let mut counts = HashMap::new();
    for instance in sessions
        .values()
        .filter_map(|s| s.web_peer_instance.as_deref())
    {
        *counts.entry(instance).or_default() += 1;
    }
    counts
}

fn verified_instance<'a>(
    session: &'a SessionInfo,
    counts: &HashMap<&str, usize>,
) -> Option<&'a str> {
    session
        .web_peer_instance
        .as_deref()
        .filter(|id| counts.get(id) == Some(&1))
}

impl Screen {
    /// Publish the transition even if the entire turn fits between two disk writes.
    pub(in crate::screen) fn agent_finish_times(
        &self,
        panes: &PaneManifest,
    ) -> BTreeMap<PaneId, i64> {
        let Some(previous) = self.core.peer_sessions_cache.get(&self.core.session_name) else {
            return BTreeMap::new();
        };
        let before: HashMap<_, _> = previous
            .panes
            .panes
            .values()
            .flatten()
            .filter_map(|pane| AgentKey::from_pane(None, pane))
            .map(|(key, state)| (key.agent, (key.conversation, state)))
            .collect();
        panes
            .panes
            .values()
            .flatten()
            .filter_map(|pane| {
                let (key, AgentState::Idle) = AgentKey::from_pane(None, pane)? else {
                    return None;
                };
                let (old, state) = before.get(&key.agent)?;
                if !key.conversation.follows(old) {
                    return None;
                }
                let at = match state {
                    AgentState::Busy => now_us(),
                    AgentState::Idle => *previous.agent_finished_at_us.get(&pane.id)?,
                    _ => return None,
                };
                Some((pane.id, at))
            })
            .collect()
    }

    /// Observe published panes even while the palette is closed. Each client keeps
    /// busy agents until they leave, wait, or finish and are seen by that client.
    pub(in crate::screen) fn track_finished_agents(&mut self, peer_scan: bool) {
        let counts = instance_counts(&self.core.peer_sessions_cache);
        for &client in self.core.connected_clients.borrow().iter() {
            let focused = self.get_active_pane_id(&client);
            let palette = self.palette.command_palettes.get_mut(&client);
            let inspecting = palette
                .as_ref()
                .and_then(|state| state.agents.browsers.get(&state.widget.view()))
                .and_then(|browser| browser.live.as_ref())
                .and_then(LiveAgent::identity_and_state)
                .map(|(key, _)| key);
            let pending = self.palette.pending_agents.entry(client).or_default();
            let mut next = HashMap::with_capacity(pending.agents.len());
            let mut peer_finished = false;
            for (name, session) in &self.core.peer_sessions_cache {
                let (peer, since) = if name == &self.core.session_name {
                    (None, i64::MAX)
                } else {
                    let Some(instance) = session.web_peer_instance.as_deref() else {
                        continue;
                    };
                    let since = pending.observe_checkpoint(instance, session);
                    let Some(instance) = verified_instance(session, &counts) else {
                        continue;
                    };
                    (Some(instance), since)
                };
                for pane in session.panes.panes.values().flatten() {
                    let Some((key, state)) = AgentKey::from_pane(peer, pane) else {
                        continue;
                    };
                    if state == AgentState::Idle {
                        let viewed = (peer.is_none() && focused == Some(pane.id))
                            || inspecting.as_ref().is_some_and(|old| {
                                old.agent == key.agent
                                    && key.conversation.follows(&old.conversation)
                            });
                        if viewed {
                            continue;
                        }
                        let previous = pending.previous(&key);
                        // A cached busy snapshot can predate attachment. Prefer the owner's
                        // timestamp when available, falling back to observed transitions.
                        let fresh =
                            match peer.and_then(|_| session.agent_finished_at_us.get(&pane.id)) {
                                Some(at) => *at > since,
                                None => previous == Some(AgentState::Busy),
                            };
                        if !fresh && previous != Some(AgentState::Idle) {
                            continue;
                        }
                        peer_finished |= peer.is_some() && fresh;
                    } else if state != AgentState::Busy {
                        continue;
                    }
                    next.insert(key.agent, (key.conversation, state));
                }
            }
            pending.agents = next;
            if peer_scan
                && let Some(state) = palette
                && std::mem::take(&mut state.agents.awaiting_peer_scan)
                && peer_finished
            {
                // The opening labels can arrive before the opening session scan.
                state.agents.list_positions = None;
            }
        }
    }
}

impl LiveAgent {
    fn identity_and_state(&self) -> Option<(AgentKey, AgentState)> {
        if self.unverified_scan.is_some() {
            return None;
        }
        AgentKey::from_pane(self.peer_instance.as_deref(), &self.pane)
    }

    pub(super) fn idle_key(&self) -> Option<AgentKey> {
        let (key, state) = self.identity_and_state()?;
        (state == AgentState::Idle).then_some(key)
    }

    /// Keep exact filters and Details consistent with the labels shown on live cards.
    pub(super) fn apply_labels(&mut self, labels: &yinz_bus::command_palette::AgentLabels) {
        if !labels.project.is_empty() {
            self.metadata
                .insert("project".into(), labels.project.clone());
        }
        if !labels.branch.is_empty() && labels.branch != "no branch" {
            self.metadata.insert("branch".into(), labels.branch.clone());
        }
    }

    pub(in crate::screen) fn id(&self) -> String {
        self.id_for(&self.session)
    }
    fn owner(&self) -> &SessionName {
        self.peer_socket.as_ref().unwrap_or(&self.session)
    }
    // A socket can change hands between scans, even before either checkpoint is renamed.
    pub(super) fn palette_id(&self) -> String {
        match &self.peer_instance {
            Some(key) => {
                let host = self.host_id.as_ref().map_or("", HostId::as_str);
                format!(
                    "{PEER_AGENT_PREFIX}{}:{host}:{key}:{}",
                    host.len(),
                    self.pane.id
                )
            },
            None => self.id_for(self.owner()),
        }
    }
    // Keep preview and position keys stable, but never carry an unverified choice across scans.
    pub(super) fn entry_id(&self) -> String {
        let id = self.palette_id();
        match self.unverified_scan {
            Some(scan) => format!("{PEER_AGENT_PREFIX}scan:{scan}:{id}"),
            None => id,
        }
    }
    fn id_for(&self, session: &SessionName) -> String {
        let host = self.host_id.as_ref().map_or("", HostId::as_str);
        format!(
            "live-agent:{}:{}:{}:{}",
            host.len(),
            host,
            session,
            self.pane.id
        )
    }
    pub(super) fn order<'a>(
        &'a self,
        labels: &'a BTreeMap<String, yinz_bus::command_palette::AgentLabels>,
        finished: bool,
    ) -> (
        u8,
        std::cmp::Reverse<Option<i64>>,
        yinz_types::agent::LiveAgentOrder<'a>,
    ) {
        let labels = labels.get(&self.palette_id());
        let priority = if finished {
            0
        } else if yinz_bus::command_palette::waiting_for_answer(&self.pane) {
            1
        } else {
            2
        };
        // Keep the panel's location and identity tie breakers, without its activity ranking.
        let location = yinz_types::agent::LiveAgentOrder::new(
            None,
            None,
            labels.map(|labels| labels.project.as_str()),
            labels.map(|labels| labels.branch.as_str()),
            self.pane.id,
            self.session.as_str(),
        );
        (
            priority,
            std::cmp::Reverse(labels.and_then(|l| l.last_prompt_at_ms)),
            location,
        )
    }
    pub(in crate::screen) fn label_source(
        &self,
        id: String,
    ) -> yinz_bus::command_palette::AgentLabelSource {
        yinz_bus::command_palette::AgentLabelSource {
            id,
            host: self.pane.process.host.clone(),
            cwd: self
                .pane
                .process
                .agent
                .as_ref()
                .and_then(|a| a.cwd.as_ref())
                .filter(|cwd| !cwd.is_empty())
                .or(self.pane.process.cwd.as_ref())
                .cloned(),
            run: self.run().zip(self.host_id.clone()).map(|(id, host_id)| {
                yinz_bus::command_palette::AgentRunSource {
                    id,
                    host_id,
                    session: self.session.clone(),
                    include_legacy: self.current_session,
                }
            }),
        }
    }

    pub(in crate::screen) fn presentation(
        &self,
    ) -> Option<crate::ui::command_palette::AgentPresentation> {
        crate::ui::command_palette::AgentPresentation::from_pane(&self.pane)
    }

    pub(in crate::screen) fn usage_unavailable(&self) -> Option<&'static str> {
        match &self.pane.process.target {
            _ if !self.current_session => Some("Quota unavailable for peer-session agents"),
            yinz_types::command::PaneTarget::Ssh { .. } => Some("Quota unavailable for SSH agents"),
            yinz_types::command::PaneTarget::Bubblewrap { .. } => {
                Some("Quota unavailable for isolated agents")
            },
            _ => None,
        }
    }

    pub(in crate::screen) fn header_overlay(
        &self,
        header: &mut HistoryHeader,
        labels: Option<&yinz_bus::command_palette::AgentLabels>,
    ) {
        header.live = Some(self.pane.clone());
        header.peer_session = (!self.current_session).then(|| self.session.to_string());
        if let Some(labels) = labels {
            header.project.clone_from(&labels.project);
            header.branch.clone_from(&labels.branch);
        }
        header.name = self.pane.title.clone();
        header.status = ["provider", "state"]
            .iter()
            .filter_map(|key| self.metadata.get(*key).cloned())
            .collect::<Vec<_>>()
            .join(" · ");
        header.location = ["session", "directory"]
            .iter()
            .filter_map(|key| self.metadata.get(*key).cloned())
            .collect::<Vec<_>>()
            .join(" · ");
        header.details = format!("{}\n{}", self.text(), header.details);
        header.task = self.pane.title.clone();
        if header.project.is_empty() {
            header.project = self.metadata.get("project").cloned().unwrap_or_default();
        }
        header.session_id = self
            .metadata
            .get("agent-session")
            .map(|id| format!("session {id}"))
            .unwrap_or_else(|| header.session_id.clone());
        if let Some(agent) = &self.pane.process.agent {
            header.status = format!(
                "[{}] · {} · {}",
                self.pane.id.legacy_parts().0,
                agent.kind,
                match agent.state {
                    yinz_types::agent::AgentState::Busy => "working",
                    yinz_types::agent::AgentState::Waiting => "needs input",
                    yinz_types::agent::AgentState::Idle => "idle",
                    yinz_types::agent::AgentState::Exited => "exited",
                }
            );
        }
    }

    pub(super) fn description(&self) -> String {
        ["provider", "state", "session", "directory"]
            .iter()
            .map(|k| {
                self.metadata
                    .get(*k)
                    .map(String::as_str)
                    .unwrap_or("Unavailable")
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
    fn same(&self, other: &Self) -> bool {
        self.entry_id() == other.entry_id()
            && self.pane.process.target == other.pane.process.target
            && self
                .pane
                .process
                .agent
                .as_ref()
                .zip(other.pane.process.agent.as_ref())
                .is_some_and(|(a, b)| {
                    a.kind == b.kind
                        && a.session_id == b.session_id
                        && a.run_id
                            .as_ref()
                            .is_none_or(|id| b.run_id.as_ref() == Some(id))
                })
    }
    pub(in crate::screen) fn run(&self) -> Option<String> {
        self.pane.process.agent.as_ref()?.history_run()
    }
    pub(in crate::screen) fn text(&self) -> String {
        let mut text = LIVE_FIELDS
            .iter()
            .map(|k| {
                format!(
                    "{k}: {}",
                    self.metadata
                        .get(*k)
                        .map(String::as_str)
                        .unwrap_or("Unavailable")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(a) = &self.pane.process.agent {
            text.push_str(&format!("\nWait needs a person: {}", a.wait_needs_a_person));
        }
        text
    }
}

fn history_button(id: impl Into<String>, label: impl Into<String>) -> Entry {
    Entry {
        id: id.into(),
        label: label.into(),
        description: String::new(),
        shortcut: String::new(),
        aliases: vec![],
        kind: EntryKind::Plugin,
    }
}

fn list_title(action: &HistoryAction) -> String {
    match action {
        HistoryAction::Workers { .. } => "Workers".into(),
        HistoryAction::ResumeSearch { scope, .. } => match scope {
            ResumeScope::All => "Resume past agent".into(),
            ResumeScope::Worktrees => "Choose a worktree".into(),
            ResumeScope::Directory(key) => format!("Resume in {}", escape_literal(key)),
        },
        _ => "Archived agents".into(),
    }
}

fn archive_columns() -> Vec<Column> {
    [
        ("Title", Some(28)),
        ("Provider", Some(9)),
        ("Model", Some(17)),
        ("Session", Some(16)),
        ("Outcome", Some(9)),
        ("Age", Some(3)),
        ("Details", None),
    ]
    .into_iter()
    .map(|(header, width)| Column {
        header: header.into(),
        width,
        max_lines: if header == "Title" { 3 } else { 2 },
        explains: width.is_none(),
    })
    .collect()
}

fn worker_for(action: &HistoryAction) -> Option<&str> {
    match action {
        HistoryAction::Conversation { worker, .. } => worker.as_deref(),
        HistoryAction::Tools { range, .. } => range.worker.as_deref(),
        _ => None,
    }
}

pub(super) struct Browser {
    live: Option<LiveAgent>,
    action: HistoryAction,
    rows: HashMap<String, HistoryAction>,
    sort_selection: Option<(String, AgentQuery)>,
    generation: u64,
    history_scope: Option<(String, yinz_bus::command_palette::HistoryScope)>,
    continuation: Option<HistoryAction>,
    history: HistoryCache,
    cached_history: HashMap<(String, yinz_bus::command_palette::HistoryScope), HistoryCache>,
    usage_checked: Option<std::time::Instant>,
    usage: Option<yinz_types::agent::control::ProviderUsage>,
    prompt: Option<PromptSubmission>,
    search_return: Option<HistoryAction>,
    pub(super) read_error: Option<String>,
}

#[derive(Default)]
struct HistoryCache {
    events: BTreeMap<u64, yinz_bus::command_palette::HistoryEvent>,
    earlier: Option<HistoryRow>,
    // An initial bounded context can be disjoint from the next tail page.
    pinned: bool,
    // Highest revision covered by the initial tail or live revision delivery.
    latest_received_revision: u64,
}

impl HistoryCache {
    fn merge(
        &mut self,
        activity_ranges: &[yinz_types::agent::history::Range],
        events: Vec<yinz_bus::command_palette::HistoryEvent>,
    ) {
        self.events.retain(|_, old| {
            old.range
                .as_ref()
                .is_none_or(|old| !activity_ranges.iter().any(|range| old.overlaps(range)))
        });
        self.events
            .extend(events.into_iter().map(|event| (event.revision, event)));
    }
}

struct PromptSubmission {
    live: LiveAgent,
    submission_id: String,
    values: Vec<String>,
}

impl Browser {
    // Query edits reset the widget selection before the archive starts loading.
    pub(super) fn remember_archive_selection(&mut self, widget: &CommandPalette) {
        if let HistoryAction::Search(query) = &self.action
            && let Some(id) = widget.held_id()
        {
            self.sort_selection = self.rows.contains_key(id).then(|| {
                let mut search = query.clone();
                search.filters.remove("sort");
                (id.to_owned(), search)
            });
        }
    }

    fn restore_archive_selection(&mut self, widget: &mut CommandPalette) {
        let (Some((id, previous)), HistoryAction::Search(query)) =
            (&self.sort_selection, &self.action)
        else {
            return;
        };
        let mut search = query.clone();
        search.filters.remove("sort");
        if search == *previous {
            widget.select_id(id);
        } else if search.filters == previous.filters {
            // Until the colon arrives, a partially typed sort token is free text.
            let (text, word) = search.text.rsplit_once(' ').unwrap_or(("", &search.text));
            if text == previous.text && "sort".starts_with(word) {
                return;
            }
        }
        self.sort_selection = None;
    }

    fn worker(&self) -> Option<&str> {
        worker_for(self.search_return.as_ref().unwrap_or(&self.action))
    }

    fn prompt_action(
        &mut self,
        targets: &[LiveAgent],
        values: &[String],
    ) -> Result<AgentAction, &'static str> {
        use yinz_types::agent::control::{valid_web_identity, valid_web_peer_instance};
        const LOST: &str = "Agent disappeared or changed identity. Draft kept.";
        const UNVERIFIED: &str = "Cannot verify the peer session. Draft kept.";
        if self.worker().is_some() {
            return Err("Cannot prompt a worker. Draft kept.");
        }
        let original = self.live.as_ref().ok_or(LOST)?;
        let mut matches = targets.iter().filter(|current| original.same(current));
        let live = matches.next().ok_or(LOST)?;
        if matches.next().is_some() {
            return Err(UNVERIFIED);
        }
        let agent = live.pane.process.agent.as_ref().ok_or(LOST)?;
        let session_id = agent
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or(
                "Agent has no conversation ID. Draft kept. Choose Focus to copy before leaving.",
            )?;
        let peer = if live.current_session {
            None
        } else {
            let instance = live
                .peer_instance
                .as_deref()
                .filter(|id| valid_web_peer_instance(id))
                .ok_or(UNVERIFIED)?;
            if !valid_web_identity(&agent.kind) || !valid_web_identity(session_id) {
                return Err(UNVERIFIED);
            }
            Some(PromptPeer {
                socket: live.peer_socket.clone().ok_or(UNVERIFIED)?,
                instance: instance.to_owned(),
                kind: agent.kind.clone(),
            })
        };
        // A retry follows the instance to its current socket, keeping the original submission ID.
        let submission_id = match &self.prompt {
            Some(prompt) if prompt.live.same(live) && prompt.values == values => {
                prompt.submission_id.clone()
            },
            _ => {
                let submission_id = uuid::Uuid::new_v4().to_string();
                self.prompt = Some(PromptSubmission {
                    live: live.clone(),
                    submission_id: submission_id.clone(),
                    values: values.to_vec(),
                });
                submission_id
            },
        };
        Ok(AgentAction::Prompt {
            pane_id: live.pane.id,
            session_id: Some(session_id.to_owned()),
            peer,
            submission_id,
        })
    }

    pub(super) fn clear_prompt(&mut self) {
        self.prompt = None;
    }
}

impl Screen {
    pub(super) fn refresh_palette_history_titles(&mut self) {
        for state in self.palette.command_palettes.values_mut() {
            state.widget.set_agent_header_flash(None, false);
        }
        if !self.palette.command_palettes.values().any(|state| {
            state
                .agents
                .browsers
                .get(&state.widget.view())
                .is_some_and(|browser| browser.live.is_some())
        }) {
            return;
        }
        let live = self.live_palette_agents();
        let flashing = self.flashing_palette_agent_ids(self.frame_now());
        for state in self.palette.command_palettes.values_mut() {
            let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) else {
                continue;
            };
            let Some(old) = &browser.live else {
                continue;
            };
            let Some(current) = live.iter().find(|agent| old.same(agent)) else {
                state.widget.set_agent_target_lost(true);
                continue;
            };
            let id = current.palette_id();
            state
                .widget
                .set_agent_header_flash(Some(id.clone()), flashing.contains(&id));
            let labels = state.agents.labels.get(&id);
            state.widget.refresh_agent_title(
                current.pane.clone(),
                labels.map(|l| l.project.clone()).unwrap_or_else(|| {
                    current.metadata.get("project").cloned().unwrap_or_default()
                }),
                labels.map(|l| l.branch.clone()).unwrap_or_default(),
            );
            // Leave run changes to the history tick, which also updates the query.
        }
    }
    pub(in crate::screen) fn live_palette_agents(&self) -> Vec<LiveAgent> {
        self.live_agents_with_tabs()
            .into_iter()
            .map(|(agent, _)| agent)
            .collect()
    }

    pub(in crate::screen) fn live_agents_with_tabs<'a>(
        &'a self,
    ) -> Vec<(LiveAgent, LiveAgentTab<'a>)> {
        let mut agents = Vec::new();
        let local_host = match self.core.bus.senders.context() {
            Ok(context) => &context.host_id,
            Err(error) => {
                log::error!("cannot list live agents: {error:#}");
                return agents;
            },
        };
        let instances = instance_counts(&self.core.peer_sessions_cache);
        let mut add = |session: &SessionName, pane: PaneInfo, tab: LiveAgentTab<'a>| {
            let Some(a) = &pane.process.agent else {
                return;
            };
            if pane.process.exited || a.state == yinz_types::agent::AgentState::Exited {
                return;
            }
            let (host_id, peer_socket, peer_instance) = match &tab {
                LiveAgentTab::Local(_) => (Some(local_host), None, None),
                LiveAgentTab::Peer {
                    session,
                    socket_name,
                    ..
                } => {
                    let instance = verified_instance(session, &instances).map(str::to_owned);
                    (
                        session.host_id.as_ref(),
                        Some((*socket_name).clone()),
                        instance,
                    )
                },
            };
            let mut metadata = BTreeMap::from([
                ("title".into(), pane.title.clone()),
                ("provider".into(), a.provider_name()),
                (
                    "state".into(),
                    pane.process
                        .program_status
                        .agent_state(a.state)
                        .to_string()
                        .to_lowercase(),
                ),
                ("source".into(), format!("{:?}", a.source).to_lowercase()),
                ("session".into(), session.to_string()),
                (
                    "target".into(),
                    match &pane.process.target {
                        yinz_types::command::PaneTarget::Local => "local".into(),
                        yinz_types::command::PaneTarget::Ssh { host } => host.clone(),
                        yinz_types::command::PaneTarget::Bubblewrap { root } => {
                            format!("Bubblewrap {}", root.display())
                        },
                    },
                ),
                ("pane".into(), pane.id.to_string()),
            ]);
            if let Some(host_id) = host_id {
                metadata.insert("host".into(), host_id.to_string());
            }
            for (k, v) in [
                ("directory", a.cwd.as_ref().or(pane.process.cwd.as_ref())),
                ("agent-session", a.session_id.as_ref()),
                ("run", a.run_id.as_ref()),
                ("detail", a.detail.as_ref()),
                ("waiting", a.waiting_on.as_ref()),
            ] {
                if let Some(v) = v {
                    metadata.insert(k.into(), v.clone());
                }
            }
            if session == &self.core.session_name
                && let Some(project) = self.core.pane_projects.get(&pane.id)
            {
                metadata.insert("project".into(), project.clone());
            }
            agents.push((
                LiveAgent {
                    session: session.clone(),
                    current_session: matches!(tab, LiveAgentTab::Local(_)),
                    unverified_scan: (peer_socket.is_some() && peer_instance.is_none())
                        .then_some(self.palette.peer_scan),
                    peer_socket,
                    peer_instance,
                    host_id: host_id.cloned(),
                    pane,
                    metadata,
                },
                tab,
            ));
        };
        for tab in self.core.tabs.values() {
            for pane in self.local_pane_infos(tab) {
                add(&self.core.session_name, pane, LiveAgentTab::Local(tab.id()));
            }
        }
        for (socket_name, session) in self
            .core
            .peer_sessions_cache
            .iter()
            .filter(|(_, session)| session.name != self.core.session_name)
        {
            for (&position, panes) in &session.panes.panes {
                for pane in panes {
                    add(
                        &session.name,
                        pane.clone(),
                        LiveAgentTab::Peer {
                            socket_name,
                            session,
                            position,
                        },
                    );
                }
            }
        }
        agents.sort_by_key(|(agent, _)| agent.id());
        agents
    }

    pub(in crate::screen) fn open_palette_history(
        &mut self,
        client: ClientId,
        live: Option<LiveAgent>,
        action: Option<HistoryAction>,
    ) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if let Some(key) = live.as_ref().and_then(LiveAgent::idle_key)
            && let Some(pending) = self.palette.pending_agents.get_mut(&client)
            && pending.contains(&key)
        {
            pending.agents.remove(&key.agent);
        }
        state.agents.cancel();
        state.agents.step += 1;
        let view = (1 << 63) + state.agents.step;
        let action = action.unwrap_or_else(|| {
            live.as_ref()
                .and_then(LiveAgent::run)
                .map(|id| HistoryAction::Run {
                    id,
                    from: None,
                    query: String::new(),
                })
                .unwrap_or_else(|| {
                    if live.is_some() {
                        HistoryAction::Run {
                            id: String::new(),
                            from: None,
                            query: String::new(),
                        }
                    } else {
                        HistoryAction::Search(AgentQuery::default())
                    }
                })
        });
        let title = if matches!(action, HistoryAction::Tools { .. }) {
            "Tool activity".into()
        } else if matches!(
            action,
            HistoryAction::Conversation {
                worker: Some(_),
                ..
            }
        ) {
            "Worker history".into()
        } else if live.is_some()
            || matches!(
                action,
                HistoryAction::Run { .. } | HistoryAction::Hit { .. }
            )
        {
            "Agent info".into()
        } else {
            list_title(&action)
        };
        state.widget.push_view(view, title.clone());
        let mut entries = Vec::new();
        if live.is_some() {
            entries.push(history_button("history-focus", "Focus"));
            // The target comes from the live pane. Composing needn't wait
            // for the initial archive read.
            if worker_for(&action).is_none()
                && matches!(
                    action,
                    HistoryAction::Run { .. }
                        | HistoryAction::Conversation { .. }
                        | HistoryAction::Tools { .. }
                )
            {
                entries.push(history_button("history-prompt", "Send prompt…"));
            }
        }
        if matches!(action, HistoryAction::Event { .. }) {
            // Accept local find keys immediately, even before the source arrives.
            state.widget.open_loading_agent_reader();
        } else if matches!(
            action,
            HistoryAction::Search(_)
                | HistoryAction::ResumeSearch { .. }
                | HistoryAction::Workers { .. }
        ) {
            if matches!(action, HistoryAction::Search(_)) {
                state.widget.set_table(archive_columns(), BTreeMap::new());
            }
            state.widget.set_sections(vec![PluginSection {
                title,
                entries,
                semantic: true,
                status: Some("Loading…".into()),
            }]);
        } else {
            if live.is_some() {
                entries.push(history_button("history-details", "Details"));
            }
            state.widget.set_agent_history(
                HistoryHeader {
                    worker: worker_for(&action).map(str::to_owned),
                    peer_session: live
                        .as_ref()
                        .filter(|agent| !agent.current_session)
                        .map(|agent| agent.session.to_string()),
                    live: live.as_ref().map(|agent| agent.pane.clone()),
                    name: live
                        .as_ref()
                        .map(|live| live.pane.title.clone())
                        .unwrap_or_else(|| "Agent info".into()),
                    status: live
                        .as_ref()
                        .map(LiveAgent::description)
                        .unwrap_or_default(),
                    started: "Unavailable".into(),
                    details: live.as_ref().map(LiveAgent::text).unwrap_or_default(),
                    ..Default::default()
                },
                vec![],
                entries,
                "Loading…".into(),
            );
        }
        let missing = live.as_ref().is_some_and(|live| live.run().is_none());
        state.agents.browsers.insert(
            view,
            Browser {
                live,
                action: action.clone(),
                rows: HashMap::new(),
                sort_selection: None,
                generation: 0,
                cached_history: HashMap::new(),
                history_scope: None,
                continuation: None,
                history: HistoryCache::default(),
                usage_checked: None,
                usage: None,
                prompt: None,
                search_return: None,
                read_error: None,
            },
        );
        if missing {
            self.palette_history_reply(
                client,
                HistoryReply::Run {
                    header: HistoryHeader {
                        name: "Recorded history unavailable".into(),
                        details: "No recorded history".into(),
                        ..Default::default()
                    },
                    suppressed_result_revisions: vec![],
                    activity_ranges: vec![],
                    events: vec![],
                    rows: vec![],
                    status: "No recorded history".into(),
                },
                None,
            );
        } else {
            self.request_palette_agent(client, AgentAction::History(action), vec![]);
        }
    }

    pub(super) fn palette_history_reply(
        &mut self,
        client: ClientId,
        reply: HistoryReply,
        request: Option<HistoryAction>,
    ) {
        let mut request = request;
        if matches!(request, Some(HistoryAction::Hit { .. }))
            && let HistoryReply::Run { rows, .. } = &reply
        {
            if let Some(context) = rows.iter().find(|r| r.id == "context") {
                request = Some(context.action.clone());
            } else if let Some(HistoryAction::Hit { id, revision }) = &request {
                request = Some(HistoryAction::Run {
                    id: id.clone(),
                    from: Some(*revision),
                    query: String::new(),
                });
            }
        }
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) else {
            return;
        };
        if let Some(error) = browser.read_error.take() {
            state.widget.resolve_error(&error, None);
        }
        let mut continuation = None;
        match reply {
            HistoryReply::Reader {
                header,
                markdown,
                tool,
            } => {
                state.widget.open_agent_reader(header, markdown, tool);
                // A retained event is immutable. Refreshing it would discard a
                // local find, fold or scroll. The parent polls again on return.
                return;
            },
            HistoryReply::Run {
                mut header,
                suppressed_result_revisions: _,
                activity_ranges,
                events,
                rows,
                status,
            } => {
                let mut rows = rows;
                header.searching =
                    matches!(&request, Some(HistoryAction::Run { query, .. }) if !query.is_empty());
                let mut events = events;
                if let Some((id, query)) = request.as_ref().and_then(HistoryAction::scope) {
                    let scope = (id.to_owned(), query.clone());
                    if browser.history_scope.as_ref() != Some(&scope) {
                        if let Some(old) = browser.history_scope.take() {
                            browser
                                .cached_history
                                .insert(old, std::mem::take(&mut browser.history));
                        }
                        browser.history = browser.cached_history.remove(&scope).unwrap_or_default();
                        browser.history_scope = Some(scope);
                        browser.continuation = None;
                    }
                    let older = matches!(
                        request,
                        Some(
                            HistoryAction::Conversation {
                                before: Some(_),
                                ..
                            } | HistoryAction::Tools {
                                before: Some(_),
                                ..
                            }
                        )
                    );
                    // Commit the new window and its cursor together on success.
                    // Keep the old window usable if Latest fails or is cancelled.
                    if browser.history.pinned && !older {
                        browser.history = HistoryCache::default();
                    }
                    if browser.history.events.is_empty() {
                        browser.history.pinned = older;
                    }
                    let mut earlier = None;
                    rows.retain(|row| match row.id.as_str() {
                        "continue" => {
                            continuation = Some(row.action.clone());
                            false
                        },
                        "earlier" => {
                            earlier = Some(row.clone());
                            false
                        },
                        "context" => false,
                        "received" => {
                            if !older
                                && let HistoryAction::Run {
                                    from: Some(next), ..
                                }
                                | HistoryAction::Conversation {
                                    after_revision: Some(next),
                                    ..
                                } = row.action
                            {
                                browser.history.latest_received_revision = browser
                                    .history
                                    .latest_received_revision
                                    .max(next.saturating_sub(1));
                            }
                            false
                        },
                        _ => true,
                    });
                    if older
                        || browser.history.events.is_empty()
                        || browser.history.earlier.is_none()
                    {
                        browser.history.earlier = earlier;
                    }
                    rows.extend(browser.history.earlier.clone());
                    browser.history.merge(&activity_ranges, events);
                    events = browser.history.events.values().cloned().collect();
                    events.sort_by_key(|e| (e.created_at_ms, e.revision));
                    browser.continuation = continuation.clone();
                    rows.retain(|r| !r.id.starts_with("event:"));
                    for event in &events {
                        rows.push(HistoryRow {
                            id: format!("event:{}", event.revision),
                            label: String::new(),
                            description: String::new(),
                            action: if header.searching {
                                HistoryAction::Hit {
                                    id: id.into(),
                                    revision: event.revision,
                                }
                            } else if let Some(range) = &event.range {
                                HistoryAction::Tools {
                                    id: id.into(),
                                    range: range.clone(),
                                    before: None,
                                }
                            } else {
                                HistoryAction::Event {
                                    id: id.into(),
                                    revision: event.revision,
                                }
                            },
                        });
                    }
                }
                let hit = if let HistoryAction::Hit { revision, .. } = browser.action {
                    if let Some(action) = &request {
                        browser.action = action.clone();
                    }
                    Some(revision)
                } else {
                    None
                };
                // Backfill reads have a cursor too. Only the action repeated
                // by the next tick determines whether End can follow the tail.
                header.pinned = matches!(
                    &browser.action,
                    HistoryAction::Conversation {
                        before: Some(_),
                        ..
                    } | HistoryAction::Tools {
                        before: Some(_),
                        ..
                    }
                ) || matches!(&browser.action, HistoryAction::Tools { range, .. } if range.end.is_some());
                header.worker = browser.worker().map(str::to_owned);
                // Resume launches the parent run. Offer it only on that archive.
                if browser.live.is_some() || header.worker.is_some() {
                    rows.retain(|row| !matches!(row.action, HistoryAction::Resume { .. }));
                }
                if let Some(live) = &browser.live {
                    live.header_overlay(&mut header, state.agents.labels.get(&live.palette_id()));
                    header.usage = browser.usage.clone();
                }
                let mut actions = Vec::new();
                if browser.live.is_some() {
                    actions.push(history_button("history-focus", "Focus"));
                    if header.worker.is_none() {
                        actions.push(history_button("history-prompt", "Send prompt…"));
                    }
                }
                browser.rows.clear();
                for row in rows {
                    let id = format!("history:{}:{}", state.widget.view(), row.id);
                    let event = matches!(
                        row.action,
                        HistoryAction::Event { .. } | HistoryAction::Hit { .. }
                    ) || row.id.starts_with("event:")
                        && matches!(row.action, HistoryAction::Tools { .. });
                    if !event {
                        actions.push(history_button(id.clone(), row.label));
                    }
                    browser.rows.insert(id, row.action);
                }
                actions.push(history_button("history-details", "Details"));
                let status = if status.contains("Partial") {
                    state.widget.set_error(status.clone());
                    status
                } else if continuation.is_some() && events.is_empty() {
                    "Searching history…".into()
                } else {
                    status
                };
                state
                    .widget
                    .set_agent_history(header, events, actions, status);
                if let Some(revision) = hit {
                    state.widget.select_agent_revision(revision);
                    // The context determines where clearing a query should return.
                    // Apply any edits made during the opening read only now.
                    if !state.widget.query().is_empty() {
                        self.refresh_palette_history(client, true);
                        return;
                    }
                }
            },
            HistoryReply::Rows {
                rows,
                mut archive,
                status,
            } => {
                browser.rows.clear();
                let mut entries = Vec::new();
                let mut cells = BTreeMap::new();
                let entry = |id: String, label: &str, description: &str| Entry {
                    description: escape_literal(description),
                    ..history_button(id, escape_literal(label))
                };
                let partial = status.starts_with("Partial results");
                if let HistoryAction::Search(query) = &browser.action {
                    let mut order = match query.archive_sort() {
                        "newest" => "Newest stored first".into(),
                        "oldest" => "Oldest stored first".into(),
                        field => format!("Sorted by {field} · A–Z"),
                    };
                    if partial {
                        order.push_str(" · Partial results");
                    }
                    entries.push(entry("history-filters".into(), "Sort and filter…", &order));
                }
                for r in rows {
                    let id = format!("history:{}:{}", state.widget.view(), r.id);
                    browser.rows.insert(id.clone(), r.action);
                    entries.push(entry(id.clone(), &r.label, &r.description));
                    if let Some(run) = archive.remove(&r.id) {
                        cells.insert(
                            id,
                            vec![
                                r.label,
                                run.provider,
                                run.settings.summary(),
                                run.session.to_string(),
                                run.outcome,
                                run.age,
                                r.description,
                            ],
                        );
                    }
                }
                if matches!(browser.action, HistoryAction::Search(_)) {
                    state.widget.set_table(archive_columns(), cells);
                }
                // In the resume picker Enter acts on the first matching run.
                if matches!(
                    browser.action,
                    HistoryAction::ResumeSearch {
                        scope: ResumeScope::All | ResumeScope::Directory(_),
                        ..
                    }
                ) {
                    entries.push(entry(
                        "history-filters".into(),
                        "Filters…",
                        &RESUME_FIELDS.join(" "),
                    ));
                }
                entries.push(history_button("history-refresh", "Refresh"));
                // A large archive normally has more results. Show the limit
                // above the list without clearing an Enter waiting for results.
                let mut title = list_title(&browser.action);
                if partial && !matches!(browser.action, HistoryAction::Search(_)) {
                    title.push_str(" · Partial results");
                }
                state.widget.set_sections(vec![PluginSection {
                    title,
                    entries,
                    semantic: true,
                    status: Some(status),
                }]);
                browser.restore_archive_selection(&mut state.widget);
            },
        }
        if let Some(action) = continuation {
            self.request_palette_agent(client, AgentAction::History(action), vec![]);
        }
        self.schedule_palette_history_tick(client);
        self.refresh_palette_usage(client);
    }

    pub(super) fn schedule_palette_history_tick(&mut self, client: ClientId) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let view = state.widget.view();
        let Some(browser) = state.agents.browsers.get_mut(&view) else {
            return;
        };
        if browser.live.is_none() {
            return;
        }
        browser.generation += 1;
        let generation = browser.generation;
        let senders = self.core.bus.senders.clone();
        let opening = state.agents.opening;
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            senders
                .send_to_screen(yinz_bus::screen::ScreenInstruction::CommandPalette(
                    Instruction::HistoryTick {
                        client,
                        opening,
                        view,
                        generation,
                    },
                ))
                .non_fatal();
        });
    }

    fn refresh_palette_usage(&mut self, client: ClientId) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let view = state.widget.view();
        let Some(browser) = state.agents.browsers.get_mut(&view) else {
            return;
        };
        let Some(live) = &browser.live else {
            return;
        };
        if browser
            .usage_checked
            .is_some_and(|at| at.elapsed().as_secs() < 60)
        {
            return;
        }
        browser.usage_checked = Some(std::time::Instant::now());
        let Some(agent) = &live.pane.process.agent else {
            return;
        };
        let provider = agent.provider_name();
        let reason = live.usage_unavailable();
        if let Some(reason) = reason {
            let usage = yinz_types::agent::control::ProviderUsage {
                provider,
                status: yinz_types::agent::control::ProviderUsageStatus::Unavailable,
                observed_at_ms: None,
                plan: None,
                windows: vec![],
                message: Some(reason.into()),
            };
            browser.usage = Some(usage.clone());
            state.widget.set_agent_usage(usage);
            return;
        }
        self.core
            .bus
            .senders
            .send_to_plugin(yinz_bus::plugins::PluginInstruction::PaletteAgent(
                Box::new(yinz_bus::command_palette::AgentRequest {
                    timezone: self
                        .core
                        .client_timezones
                        .get(&client)
                        .cloned()
                        .unwrap_or_default(),
                    client,
                    opening: state.agents.opening,
                    step: view,
                    source: live.pane.clone(),
                    terminal_source: None,
                    action: AgentAction::Usage { provider },
                    values: vec![],
                    active: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
                }),
            ))
            .context("requesting palette usage")
            .non_fatal();
    }

    pub(super) fn refresh_palette_history(&mut self, client: ClientId, query_changed: bool) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if query_changed
            && state
                .agents
                .browsers
                .get(&state.widget.view())
                .is_some_and(|browser| {
                    matches!(
                        browser.action,
                        HistoryAction::Hit { .. } | HistoryAction::Event { .. }
                    )
                })
        {
            return;
        }
        state.agents.cancel();
        state.widget.set_busy(false);
        let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) else {
            return;
        };
        if !query_changed {
            if browser.live.is_some() {
                let opening = state.agents.opening;
                let view = state.widget.view();
                let generation = browser.generation;
                self.palette_history_tick(client, opening, view, generation);
            } else if let Some(action) = browser.continuation.clone() {
                self.request_palette_agent(client, AgentAction::History(action), vec![]);
            }
            return;
        }
        state.widget.clear_error();
        if matches!(browser.action, HistoryAction::Workers { .. }) {
            let action = browser.action.clone();
            self.request_palette_agent(client, AgentAction::History(action), vec![]);
            return;
        }
        browser.rows.clear();
        state.widget.set_sections(vec![]);
        if state.widget.query().is_empty() {
            if let Some(action) = browser.search_return.take() {
                browser.action = action;
            }
        } else if let Some((id, _)) = browser.action.scope()
            && matches!(
                browser.action,
                HistoryAction::Conversation { .. } | HistoryAction::Tools { .. }
            )
        {
            let id = id.to_string();
            browser.search_return = Some(browser.action.clone());
            browser.action = HistoryAction::Run {
                id,
                from: None,
                query: state.widget.query().into(),
            };
        }
        let fields = if matches!(browser.action, HistoryAction::Search(_)) {
            ARCHIVE_FIELDS
        } else {
            RESUME_FIELDS
        };
        match &mut browser.action {
            HistoryAction::ResumeSearch {
                scope: ResumeScope::Worktrees,
                query,
            } => {
                query.text = state.widget.query().into();
            },
            HistoryAction::Search(query) | HistoryAction::ResumeSearch { query, .. } => {
                match AgentQuery::parse(state.widget.query(), fields) {
                    Ok(parsed) => *query = parsed,
                    Err(error) => {
                        state.widget.set_error(error);
                        return;
                    },
                }
            },
            HistoryAction::Run { query, from, .. } => {
                *query = state.widget.query().into();
                *from = None;
            },
            HistoryAction::Conversation { .. } | HistoryAction::Tools { .. } => {},
            _ => return,
        }
        browser.continuation = None;
        let action = browser.action.clone();
        state.widget.agent_search_pending();
        state.widget.set_sections(vec![PluginSection {
            title: "Agents".into(),
            entries: vec![],
            semantic: true,
            status: Some("Loading…".into()),
        }]);
        self.request_palette_agent(client, AgentAction::History(action), vec![]);
    }

    pub(super) fn palette_history_tick(
        &mut self,
        client: ClientId,
        opening: u64,
        view: u64,
        generation: u64,
    ) {
        let live = self.live_palette_agents();
        let Some(state) = self.palette.command_palettes.get_mut(&client).filter(|s| {
            s.agents.opening == opening && s.widget.view() == view && !s.agents.pending()
        }) else {
            return;
        };
        let Some(browser) = state.agents.browsers.get_mut(&view) else {
            return;
        };
        if browser.generation != generation || matches!(browser.action, HistoryAction::Event { .. })
        {
            return;
        }
        browser.generation += 1;
        let Some(old) = &browser.live else {
            return;
        };
        if let Some(mut current) = live.into_iter().find(|a| old.same(a)) {
            if let Some(labels) = state.agents.labels.get(&current.palette_id()) {
                current.apply_labels(labels);
            }
            if current.run() != old.run()
                && let HistoryAction::Run { id, from, .. } = &mut browser.action
            {
                *id = current.run().unwrap_or_default();
                *from = None;
                browser.history = HistoryCache::default();
                browser.cached_history.clear();
                browser.continuation = None;
                browser.history_scope = None;
                state.widget.agent_retarget_run();
            }
            browser.live = Some(current);
            state.widget.set_agent_target_lost(false);
        } else {
            // Keep the original identity and cursor. Only a matching pane
            // can restart delivery, even after the transient error is cleared.
            state.widget.set_agent_target_lost(true);
            self.schedule_palette_history_tick(client);
            return;
        }
        let missing = browser.live.as_ref().is_some_and(|a| a.run().is_none());
        if missing {
            self.palette_history_reply(
                client,
                HistoryReply::Run {
                    header: HistoryHeader {
                        name: "Recorded history unavailable".into(),
                        details: "No recorded history".into(),
                        ..Default::default()
                    },
                    suppressed_result_revisions: vec![],
                    activity_ranges: vec![],
                    events: vec![],
                    rows: vec![],
                    status: "No recorded history".into(),
                },
                None,
            );
        } else {
            let mut action = browser.action.clone();
            // A prompt can preempt the first read. Still open at the tail.
            let next = browser
                .history_scope
                .as_ref()
                .filter(|_| !browser.history.pinned)
                .map(|_| browser.history.latest_received_revision.saturating_add(1));
            match &mut action {
                HistoryAction::Run { from, query, .. } if query.is_empty() => *from = next,
                HistoryAction::Conversation {
                    before: None,
                    after_revision,
                    ..
                } => *after_revision = next,
                _ => {},
            }
            let action = browser.continuation.clone().unwrap_or(action);
            self.request_palette_agent(client, AgentAction::History(action), vec![]);
        }
    }

    pub(in crate::screen) fn live_agent_focus_action(
        &self,
        target: &LiveAgent,
    ) -> Result<Action, &'static str> {
        let Some(current) = self
            .live_palette_agents()
            .into_iter()
            .find(|a| target.same(a) && a.pane.focus.is_selectable && !a.pane.focus.is_suppressed)
        else {
            return Err("Agent disappeared or changed identity; Focus is unavailable");
        };
        Ok(if current.current_session {
            Action::FocusPaneByPaneId {
                pane_id: target.pane.id,
            }
        } else {
            Action::SwitchSession {
                name: current.owner().clone(),
                pane_id: Some(target.pane.id),
                tab_position: None,
                layout: None,
                cwd: None,
            }
        })
    }

    fn confirm_draft_exit(
        state: &mut super::CommandPaletteState,
        title: &str,
        discard: Option<(String, &str)>,
    ) {
        state.agents.cancel();
        state.agents.step += 1;
        state
            .widget
            .push_view((1 << 63) + state.agents.step, "Unsent draft".into());
        let mut form = Form::new(
            "history-copy-draft".into(),
            title.into(),
            vec![],
            "Copy draft and stay",
            true,
        );
        if let Some((id, label)) = discard {
            form.actions.push(FormAction {
                id,
                label: label.into(),
                description: String::new(),
            });
        }
        state.widget.open_form(form);
    }

    fn focus_palette_agent(&mut self, client: ClientId, target: LiveAgent, discard: bool) {
        let action = self.live_agent_focus_action(&target);
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if !discard && state.widget.unsent_agent_prompt().is_some() {
            match action {
                Ok(_) => Self::confirm_draft_exit(
                    state,
                    "Focus closes the palette and discards unsent drafts. Copy the most recent draft first?",
                    Some(("history-discard-focus".into(), "Discard and focus")),
                ),
                Err(message) => Self::confirm_draft_exit(state, message, None),
            }
            return;
        }
        let action = match action {
            Ok(action) => action,
            Err(message) => {
                state.show_failure("Focus agent", message);
                self.schedule_palette_history_tick(client);
                return;
            },
        };
        let (pane, tab) = (state.context.pane_id, state.context.tab_id);
        self.close_command_palette(client);
        self.dispatch_command_palette_action(pane, tab, action, client, "Focus agent".into());
    }

    fn submit_palette_prompt(&mut self, client: ClientId, values: &[String]) {
        let targets = self.live_palette_agents();
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        // Reject stale targets before interrupting polling. The provider
        // still verifies the pinned conversation during delivery.
        let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) else {
            return;
        };
        match browser.prompt_action(&targets, values) {
            Ok(action) => {
                // A background history request may still be pending while composing.
                state.agents.cancel();
                self.request_palette_agent(client, action, values.to_vec());
            },
            Err(message) => state.widget.set_error(message.into()),
        }
    }

    pub(super) fn history_palette_outcome(&mut self, client: ClientId, outcome: &Outcome) -> bool {
        if let Outcome::Submit { id, values } = outcome
            && id == "history-prompt"
        {
            self.submit_palette_prompt(client, values);
            return true;
        }
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return false;
        };
        if let Outcome::Submit { id, values } = outcome
            && let Some(fields) = (match id.as_str() {
                "archive-filter-form" => Some(ARCHIVE_FIELDS),
                "resume-filter-form" => Some(RESUME_FIELDS),
                "live-filter-form" => Some(LIVE_FIELDS),
                _ => None,
            })
        {
            let tokens = AgentQuery {
                text: values.first().cloned().unwrap_or_default(),
                filters: fields
                    .iter()
                    .copied()
                    .zip(values.iter().skip(1))
                    .filter(|&(key, value)| {
                        !value.is_empty() && (key != "sort" || value != ARCHIVE_SORTS[0])
                    })
                    .map(|(key, value)| (key.into(), value.clone()))
                    .collect(),
            }
            .tokens();
            if let Err(error) = AgentQuery::parse(&tokens, fields) {
                state.widget.set_error(error);
                return true;
            }
            state.widget.back();
            state.widget.set_query(tokens);
            self.refresh_palette_history(client, true);
            self.palette
                .refresh_plugin_palette(&self.core, client, false);
            return true;
        }
        if let Outcome::Submit { id, .. } = outcome
            && (matches!(id.as_str(), "history-copy-draft" | "history-discard-focus")
                || id.starts_with("history-discard-resume:"))
            && matches!(state.widget.form_values(), Some(("history-copy-draft", _)))
        {
            state.widget.back();
            if id == "history-copy-draft" {
                let result = self
                    .core
                    .tabs
                    .get(&state.context.tab_id)
                    .context("Original tab unavailable")
                    .and_then(|tab| {
                        tab.copy_text_to_client_clipboard(
                            client,
                            state
                                .widget
                                .unsent_agent_prompt()
                                .context("Draft unavailable")?,
                        )
                        .context("Copying palette draft")
                    });
                match result {
                    Ok(()) => state.widget.set_notice(
                        "Draft copy requested. Check the clipboard before leaving.".into(),
                    ),
                    Err(error) => state.widget.set_error(format!("Draft kept. {error:#}")),
                }
                self.refresh_palette_history(client, false);
            } else if let Some(row) = id.strip_prefix("history-discard-resume:") {
                // Resolve the exact action from the view that opened the form.
                if let Some(action @ HistoryAction::Resume { .. }) = state
                    .agents
                    .browsers
                    .get(&state.widget.view())
                    .and_then(|browser| browser.rows.get(row))
                    .cloned()
                {
                    self.request_palette_agent(client, AgentAction::History(action), vec![]);
                } else {
                    state
                        .widget
                        .set_error("Resume unavailable. Draft kept.".into());
                }
            } else if let Some(live) = state
                .agents
                .browsers
                .get(&state.widget.view())
                .and_then(|browser| browser.live.clone())
            {
                self.focus_palette_agent(client, live, true);
            }
            return true;
        }
        if let Outcome::FocusAgent(id) = outcome {
            if let Some(Builtin::Inspect(agent)) = state.actions.get(id) {
                let agent = agent.clone();
                self.focus_palette_agent(client, agent, false);
            }
            return true;
        }
        let Outcome::Activate(id) = outcome else {
            return false;
        };
        if id == "history-refresh" {
            self.refresh_palette_history(client, true);
            return true;
        }
        if id == PROMPT_LIBRARY_ACTION {
            self.open_prompt_picker(client);
            return true;
        }
        if let Some(index) = id.strip_prefix(prompt_picker::ENTRY_PREFIX) {
            return self.accept_prompt_picker(client, index);
        }
        if id == "history-filters" {
            self.palette.open_agent_filters(client);
            return true;
        }
        let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) else {
            return false;
        };
        if id == "history-focus" {
            if let Some(live) = browser.live.clone() {
                self.focus_palette_agent(client, live, false);
            }
            return true;
        }
        let Some(action) = browser.rows.get(id).cloned() else {
            return false;
        };
        match &action {
            HistoryAction::Resume { .. } => {
                if state.widget.unsent_agent_prompt().is_some() {
                    Self::confirm_draft_exit(
                        state,
                        "Resume closes the palette and discards unsent drafts. Copy the most recent draft first?",
                        Some((format!("history-discard-resume:{id}"), "Discard and resume")),
                    );
                    return true;
                }
                state.agents.cancel();
                self.request_palette_agent(client, AgentAction::History(action), vec![])
            },
            HistoryAction::Run { id, .. } if matches!(&browser.action, HistoryAction::Run { id: current, .. } if current == id) =>
            {
                state
                    .widget
                    .agent_page_request(matches!(action, HistoryAction::Run { from: None, .. }));
                browser.action = action.clone();
                // Latest from run-wide results leaves the worker or tool scope.
                browser.search_return = None;
                state.widget.set_query(String::new());
                state.widget.clear_error();
                state.agents.cancel();
                self.request_palette_agent(client, AgentAction::History(action), vec![]);
            },
            HistoryAction::Conversation { .. } | HistoryAction::Tools { .. }
                if action
                    .scope()
                    .as_ref()
                    .map(|(id, q)| (id.to_string(), q.clone()))
                    == browser.history_scope =>
            {
                let latest = matches!(
                    action,
                    HistoryAction::Conversation { before: None, .. }
                        | HistoryAction::Tools { before: None, .. }
                );
                state.widget.agent_page_request(latest);
                if latest {
                    browser.action = action.clone();
                }
                state.widget.clear_error();
                state.agents.cancel();
                self.request_palette_agent(client, AgentAction::History(action), vec![]);
            },
            _ => {
                let live = browser.live.clone().filter(|live| match &action {
                    HistoryAction::Search(_) | HistoryAction::ResumeSearch { .. } => false,
                    HistoryAction::Run { id, .. }
                    | HistoryAction::Conversation { id, .. }
                    | HistoryAction::Workers { id }
                    | HistoryAction::Tools { id, .. }
                    | HistoryAction::Hit { id, .. }
                    | HistoryAction::Event { id, .. }
                    | HistoryAction::Resume { id } => live.run().as_ref() == Some(id),
                });
                self.open_palette_history(client, live, Some(action));
            },
        }
        true
    }
}

#[cfg(test)]
#[path = "../unit/palette_history.rs"]
mod tests;

impl super::CommandPaletteController {
    pub(in crate::screen) fn palette_usage_reply(
        &mut self,
        client: ClientId,
        opening: u64,
        view: u64,
        mut usage: yinz_types::agent::control::ProviderUsage,
    ) {
        let Some(state) = self
            .command_palettes
            .get_mut(&client)
            .filter(|s| s.agents.opening == opening)
        else {
            return;
        };
        let Some(browser) = state.agents.browsers.get_mut(&view) else {
            return;
        };
        if usage.status != yinz_types::agent::control::ProviderUsageStatus::Ok
            && let Some(old) = &browser.usage
        {
            usage.windows = old.windows.clone();
            usage.observed_at_ms = old.observed_at_ms;
        }
        browser.usage = Some(usage.clone());
        if state.widget.view() == view {
            state.widget.set_agent_usage(usage);
        }
    }
    pub(in crate::screen) fn open_agent_filters(&mut self, client: ClientId) {
        let Some(state) = self.command_palettes.get_mut(&client) else {
            return;
        };
        state.agents.cancel();
        let (id, fields) = match state.agents.browsers.get(&state.widget.view()) {
            Some(browser) if matches!(browser.action, HistoryAction::Search(_)) => {
                ("archive-filter-form", ARCHIVE_FIELDS)
            },
            Some(_) => ("resume-filter-form", RESUME_FIELDS),
            None => ("live-filter-form", LIVE_FIELDS),
        };
        let query = match AgentQuery::parse(state.widget.query(), fields) {
            Ok(q) => q,
            Err(e) => {
                state.widget.set_error(e);
                return;
            },
        };
        state.agents.step += 1;
        state
            .widget
            .push_view((1 << 63) + state.agents.step, "Filters".into());
        state.widget.open_form(Form::new(
            id.into(),
            "Agent filters (blank removes filter)".into(),
            std::iter::once(Field::text("Search", &query.text))
                .chain(fields.iter().map(|key| {
                    if *key == "sort" {
                        return Field::choice_of(
                            "Sort by",
                            ARCHIVE_SORTS,
                            Some(query.archive_sort()),
                        );
                    }
                    Field::text(
                        key,
                        query.filters.get(*key).map(String::as_str).unwrap_or(""),
                    )
                }))
                .collect(),
            "Apply",
            false,
        ));
    }
}
