use super::history::LiveAgent;
use super::Screen;
use crate::ui::command_palette::{
    escape_literal, Entry, EntryKind, Field, Form, Outcome, PluginSection,
};
use crate::ui::prompt_picker;
use std::collections::{BTreeMap, HashMap};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use yinz_bus::command_palette::{
    AgentAction, AgentChoice, AgentLabelSource, AgentLabels, AgentLabelsRequest, AgentProject,
    AgentReply, AgentRequest, AgentSpawn, HistoryAction, Instruction, PromptRecord, SavedProject,
};
use yinz_bus::os_input_output::TerminalSource;
use yinz_bus::plugins::PluginInstruction;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    agent::control::{AgentOutcome, AgentPlacement},
    data::PaneInfo,
    internal_ids::ClientId,
};

static OPENING: AtomicU64 = AtomicU64::new(1);
const FIRST_VIEW: u64 = 1 << 63;

fn project_choices(project: &SavedProject, kind: Option<String>, groups: bool) -> Vec<AgentChoice> {
    let providers = kind.map_or_else(yinz_agent_runtime::launch::offered, |kind| vec![kind]);
    let agents = |placement: AgentPlacement, suffix: &str| {
        providers
            .iter()
            .map(|kind| AgentChoice {
                label: format!("Spawn {kind} agent{suffix}"),
                description: String::new(),
                action: AgentAction::ProjectFolder {
                    spawn: AgentSpawn {
                        kind: kind.clone(),
                        placement: placement.clone(),
                    },
                    project: project.clone(),
                },
            })
            .collect::<Vec<_>>()
    };
    let mut choices = agents(AgentPlacement::Automatic, "");
    choices.push(AgentChoice {
        label: "Open terminal".into(),
        description: project.root.display().to_string(),
        action: AgentAction::OpenTerminal(project.clone()),
    });
    choices.extend(agents(AgentPlacement::NewTab(None), " in new tab"));
    if groups {
        choices.extend(agents(AgentPlacement::NewTabGroup, " in new tab group"));
    }
    choices
}

fn show_choices(
    state: &mut super::CommandPaletteState,
    step: u64,
    title: String,
    choices: Vec<AgentChoice>,
) {
    state.widget.push_view(FIRST_VIEW + step, title.clone());
    let mut creation = None;
    let mut navigation = Vec::new();
    let entries = choices
        .into_iter()
        .enumerate()
        .map(|(i, choice)| {
            let id = format!("native-agent:{step}:{i}");
            match &choice.action {
                AgentAction::Checkout { path: None, .. } => creation = Some(id.clone()),
                AgentAction::Projects(_) => navigation.push(id.clone()),
                _ => {},
            }
            state.agents.actions.insert(id.clone(), choice.action);
            Entry {
                id,
                label: escape_literal(&choice.label),
                description: escape_literal(&choice.description),
                aliases: vec![choice.description],
                shortcut: String::new(),
                // Section rows use the widget’s grouped entry kind.
                kind: EntryKind::Plugin,
            }
        })
        .collect::<Vec<_>>();
    let status = entries.is_empty().then(|| "No projects available".into());
    state.widget.set_sections(vec![PluginSection {
        title: escape_literal(&title),
        entries,
        semantic: false,
        status,
    }]);
    if let Some(id) = creation {
        state.widget.set_worktree_creation(id, navigation);
    }
}

/// The past-prompt picker's list, freed with its view. Scoring runs off the screen thread.
struct PromptPicker {
    view: u64,
    /// `None` until the archive read returns.
    prompts: Option<Arc<[PromptRecord]>>,
    generation: u64,
    /// The generation whose results are on screen.
    shown: u64,
    /// Clears the search in flight when a newer query or the picker's end replaces it.
    active: Arc<AtomicBool>,
}

impl PromptPicker {
    fn cancel(&self) {
        self.active.store(false, Ordering::Release);
    }
}

impl Drop for PromptPicker {
    fn drop(&mut self) {
        self.cancel();
    }
}

const PROMPTS_UNREADABLE: &str = "Could not read past prompts";

#[derive(Clone, Copy)]
enum Submission {
    Launch,
    Save,
}

const SAVE_PENDING: &str =
    "Project save may still complete. Check Switch current project before retrying.";

pub(super) struct State {
    pub(super) opening: u64,
    pub(super) step: u64,
    source: PaneInfo,
    terminal_source: Option<TerminalSource>,
    pending: Option<(u64, Arc<AtomicBool>, AgentAction)>,
    pub(super) actions: HashMap<String, AgentAction>,
    pub(super) browsers: HashMap<u64, super::history::Browser>,
    submitted: Option<Submission>,
    pub(super) values: HashMap<String, Vec<String>>,
    pub(super) labels: BTreeMap<String, AgentLabels>,
    pub(super) list_positions: Option<HashMap<String, usize>>,
    pub(super) awaiting_peer_scan: bool,
    labels_loaded: bool,
    pending_opening_rows: usize,
    prompt_picker: Option<PromptPicker>,
    label_sources: Vec<AgentLabelSource>,
    label_revision: u64,
    labels_dirty: bool,
    labels_inflight: Option<u64>,
}

impl State {
    pub(super) fn new(source: PaneInfo, terminal_source: Option<TerminalSource>) -> Self {
        Self {
            opening: OPENING.fetch_add(1, Ordering::Relaxed),
            step: 0,
            source,
            terminal_source,
            pending: None,
            actions: HashMap::new(),
            browsers: HashMap::new(),
            submitted: None,
            values: HashMap::new(),
            labels: BTreeMap::new(),
            list_positions: None,
            awaiting_peer_scan: true,
            labels_loaded: false,
            pending_opening_rows: 0,
            prompt_picker: None,
            label_sources: Vec::new(),
            label_revision: 0,
            labels_dirty: true,
            labels_inflight: None,
        }
    }

    pub(super) fn order_live(
        &mut self,
        live: &mut [LiveAgent],
        presentations: &BTreeMap<String, crate::ui::command_palette::AgentPresentation>,
    ) {
        let finished = |agent: &LiveAgent| {
            presentations
                .get(&agent.entry_id())
                .is_some_and(|p| p.finished)
        };
        let by_priority = |a: &LiveAgent, b: &LiveAgent| {
            a.order(&self.labels, finished(a))
                .cmp(&b.order(&self.labels, finished(b)))
        };
        if let Some(positions) = &self.list_positions {
            let position = |agent: &LiveAgent| {
                positions
                    .get(&agent.palette_id())
                    .copied()
                    .unwrap_or(usize::MAX)
            };
            live.sort_by_cached_key(position);
            // Only surviving opening rows may move when the first labels arrive.
            if self.pending_opening_rows > 0 {
                self.pending_opening_rows =
                    live.partition_point(|a| position(a) < self.pending_opening_rows);
                if self.labels_loaded {
                    live[..self.pending_opening_rows].sort_by(by_priority);
                    self.pending_opening_rows = 0;
                }
            }
        } else {
            live.sort_by(by_priority);
            self.pending_opening_rows = if self.labels_loaded { 0 } else { live.len() };
        }
        self.list_positions = Some(
            live.iter()
                .enumerate()
                .map(|(i, agent)| (agent.palette_id(), i))
                .collect(),
        );
    }

    pub(super) fn refresh_labels(
        &mut self,
        sources: Vec<AgentLabelSource>,
        client: ClientId,
        senders: &yinz_bus::thread_bus::ThreadSenders,
    ) {
        if self.label_sources != sources {
            self.label_sources = sources;
            self.labels.clear();
            self.labels_loaded = false;
            self.invalidate_labels();
        }
        if self.labels_dirty && self.labels_inflight.is_none() {
            self.labels_dirty = false;
            if self.label_sources.is_empty() {
                return;
            }
            self.label_revision += 1;
            let revision = self.label_revision;
            senders
                .send_to_plugin(PluginInstruction::PaletteAgentLabels(AgentLabelsRequest {
                    client,
                    opening: self.opening,
                    revision,
                    sources: self.label_sources.clone(),
                }))
                .context("requesting palette agent labels")
                .non_fatal();
            self.labels_inflight = Some(revision);
        }
    }

    pub(super) fn invalidate_labels(&mut self) {
        self.label_revision += 1;
        self.labels_dirty = true;
    }

    pub(super) fn apply_labels(
        &mut self,
        opening: u64,
        revision: u64,
        labels: Result<BTreeMap<String, AgentLabels>, String>,
    ) {
        if self.opening != opening || self.labels_inflight != Some(revision) {
            return;
        }
        self.labels_inflight = None;
        if self.label_revision == revision {
            match labels {
                Ok(labels) => {
                    self.labels = labels;
                    self.labels_loaded = true;
                },
                Err(error) => log::error!("Could not read palette agent labels: {error}"),
            }
        }
    }

    pub(super) fn save_form(&mut self, widget: &crate::ui::command_palette::CommandPalette) {
        if let Some((id, values)) = widget.form_values()
            && !values.is_empty()
            && let Some(action) = self.actions.get(id)
        {
            self.values.insert(format!("{action:?}"), values);
        }
    }
    pub(super) fn discard_view(&mut self, view: u64) {
        if let Some(step) = view.checked_sub(FIRST_VIEW) {
            let prefix = format!("native-agent:{step}:");
            self.actions.retain(|id, _| !id.starts_with(&prefix));
        }
    }

    pub(super) fn owns_view(&self, view: u64) -> bool {
        view >= FIRST_VIEW
    }
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    fn prompt_pending(&self) -> bool {
        matches!(self.pending, Some((_, _, AgentAction::Prompt { .. })))
    }
    pub(super) fn cancel(&mut self) {
        if let Some((_, active, _)) = self.pending.take() {
            active.store(false, Ordering::Release);
        }
    }
}

const LAUNCH_AGENT: &str = "Launch agent";

/// What messages call an agent action.
fn agent_action_label(action: &AgentAction) -> &'static str {
    match action {
        AgentAction::History(HistoryAction::Resume { .. }) => "Resume agent",
        AgentAction::Duplicate { .. } => "Duplicate agent",
        AgentAction::Fork => "Fork agent",
        AgentAction::Prompt { .. } => "Send prompt",
        AgentAction::OpenTerminal(_) => "Open terminal",
        AgentAction::CreateProject => "Create project",
        AgentAction::AdoptProject(_) => "Adopt project",
        _ => LAUNCH_AGENT,
    }
}

impl Screen {
    pub(super) fn schedule_palette_agent_labels_tick(&self, client: ClientId) {
        let Some(state) = self.palette.command_palettes.get(&client) else {
            return;
        };
        let opening = state.agents.opening;
        let senders = self.core.bus.senders.clone();
        crate::global_async_runtime::get_tokio_runtime().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            senders
                .send_to_screen(yinz_bus::screen::ScreenInstruction::CommandPalette(
                    Instruction::AgentLabelsTick { client, opening },
                ))
                .context("refreshing palette agent replies")
                .non_fatal();
        });
    }

    pub(super) fn palette_agent_labels_tick(&mut self, client: ClientId, opening: u64) -> bool {
        let Some(state) = self
            .palette
            .command_palettes
            .get_mut(&client)
            .filter(|state| state.agents.opening == opening)
        else {
            return false;
        };
        // A slow archive read remains useful. Coalesce ticks until it completes;
        // only source changes invalidate that read's revision.
        state.agents.labels_dirty = true;
        self.schedule_palette_agent_labels_tick(client);
        true
    }

    /// Open the past-prompt picker over the agent view, which keeps its draft underneath.
    pub(super) fn open_prompt_picker(&mut self, client: ClientId) {
        let timezone = self
            .core
            .client_timezones
            .get(&client)
            .cloned()
            .unwrap_or_default();
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let Some(draft) = state.widget.agent_prompt_text() else {
            return;
        };
        // A poll still pending would otherwise be dropped once the view changes.
        state.agents.cancel();
        state.agents.step += 1;
        let view = FIRST_VIEW + state.agents.step;
        state
            .widget
            .push_view(view, prompt_picker::TITLE.to_owned());
        state.widget.set_query(prompt_picker::seed_query(&draft));
        state
            .widget
            .set_ranked_section(prompt_picker::section(&[], &[], "Loading prompts…"));
        state.agents.prompt_picker = Some(PromptPicker {
            view,
            prompts: None,
            generation: 0,
            shown: 0,
            active: Arc::new(AtomicBool::new(true)),
        });
        let request = AgentRequest {
            timezone,
            client,
            opening: state.agents.opening,
            step: view,
            source: state.agents.source.clone(),
            terminal_source: state.agents.terminal_source.clone(),
            action: AgentAction::PromptLibrary,
            values: vec![],
            active: Arc::new(AtomicBool::new(true)),
        };
        if let Err(error) = self
            .core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::PaletteAgent(Box::new(request)))
        {
            state
                .widget
                .set_ranked_section(prompt_picker::section(&[], &[], PROMPTS_UNREADABLE));
            state
                .widget
                .set_error(format!("{PROMPTS_UNREADABLE}: {error}"));
        }
    }

    pub(super) fn prompt_library_loaded(
        &mut self,
        client: ClientId,
        opening: u64,
        view: u64,
        prompts: Result<Arc<[PromptRecord]>, String>,
    ) {
        let Some(state) = self
            .palette
            .command_palettes
            .get_mut(&client)
            .filter(|state| state.agents.opening == opening && state.widget.view() == view)
        else {
            return;
        };
        let Some(picker) = state
            .agents
            .prompt_picker
            .as_mut()
            .filter(|picker| picker.view == view)
        else {
            return;
        };
        match prompts {
            Ok(prompts) => {
                picker.prompts = Some(prompts);
                self.search_prompt_picker(client);
            },
            Err(error) => {
                state.widget.set_ranked_section(prompt_picker::section(
                    &[],
                    &[],
                    PROMPTS_UNREADABLE,
                ));
                state.widget.set_error(error);
            },
        }
    }

    /// Follow a view or query change: score the new query, or drop a picker no longer on screen.
    pub(super) fn refresh_prompt_picker(&mut self, client: ClientId) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if state
            .agents
            .prompt_picker
            .as_ref()
            .is_some_and(|picker| picker.view != state.widget.view())
        {
            state.agents.prompt_picker = None;
            return;
        }
        self.search_prompt_picker(client);
    }

    fn search_prompt_picker(&mut self, client: ClientId) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        let opening = state.agents.opening;
        let query = state.widget.query().to_owned();
        let Some(picker) = state.agents.prompt_picker.as_mut() else {
            return;
        };
        let Some(prompts) = picker.prompts.clone() else {
            return;
        };
        // Remove stale choices so progress stays visible even in a long library.
        state
            .widget
            .set_ranked_section(prompt_picker::section(&[], &[], "Searching prompts…"));
        picker.cancel();
        picker.generation += 1;
        picker.active = Arc::new(AtomicBool::new(true));
        let (view, generation, active) = (picker.view, picker.generation, picker.active.clone());
        let senders = self.core.bus.senders.clone();
        crate::global_async_runtime::get_tokio_runtime().spawn_blocking(move || {
            let Some(matches) = prompt_picker::matches(&prompts, &query, &active) else {
                return;
            };
            senders
                .send_to_screen(yinz_bus::screen::ScreenInstruction::CommandPalette(
                    Instruction::PromptLibraryMatches {
                        client,
                        opening,
                        view,
                        generation,
                        matches,
                    },
                ))
                .context("replying with palette prompt matches")
                .non_fatal();
        });
    }

    /// Put the chosen prompt in the draft for editing. Nothing is sent until Enter there.
    pub(super) fn accept_prompt_picker(&mut self, client: ClientId, index: &str) -> bool {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return false;
        };
        let Some(picker) = &state.agents.prompt_picker else {
            return false;
        };
        // A delayed activation must still belong to this ranking.
        if picker.shown != picker.generation {
            return true;
        }
        let text = index.parse::<usize>().ok().and_then(|index| {
            let prompts = picker.prompts.as_ref()?;
            Some(prompts.get(index)?.text.clone())
        });
        let Some(text) = text else {
            return false;
        };
        state.agents.prompt_picker = None;
        state.widget.back();
        state.widget.set_agent_prompt(&text);
        self.refresh_palette_history(client, false);
        true
    }

    pub(super) fn request_palette_agent(
        &mut self,
        client: ClientId,
        action: AgentAction,
        values: Vec<String>,
    ) {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if state.agents.pending() {
            return;
        }
        if let Some(submission) = state.agents.submitted {
            let message = match submission {
                Submission::Save => SAVE_PENDING,
                Submission::Launch => {
                    "Launch already submitted. Inspect agents before reopening the palette."
                },
            };
            state.widget.set_error(message.into());
            return;
        }
        state.cancel_requests(&self.core.bus.senders, client);
        state.agents.submitted = match &action {
            AgentAction::CreateProject | AgentAction::AdoptProject(_) if !values.is_empty() => {
                Some(Submission::Save)
            },
            AgentAction::Current(_)
            | AgentAction::LaunchOnHost(_)
            | AgentAction::Duplicate { .. }
            | AgentAction::ProjectFolder { .. }
            | AgentAction::History(HistoryAction::Resume { .. })
            | AgentAction::Checkout { path: Some(_), .. } => Some(Submission::Launch),
            AgentAction::Checkout { .. } | AgentAction::NewProject(_) if !values.is_empty() => {
                Some(Submission::Launch)
            },
            _ => None,
        };
        state.agents.step += 1;
        let active = Arc::new(AtomicBool::new(true));
        state.agents.pending = Some((state.widget.view(), active.clone(), action.clone()));
        state.widget.set_busy(!matches!(action, AgentAction::History(ref a) if !matches!(a, HistoryAction::Resume { .. })));
        // Background history polls must leave submission errors visible.
        if state.widget.busy() {
            state.widget.clear_error();
        }
        let prompt = state.agents.prompt_pending();
        let label = agent_action_label(&action);
        let request = AgentRequest {
            timezone: self
                .core
                .client_timezones
                .get(&client)
                .cloned()
                .unwrap_or_default(),
            client,
            opening: state.agents.opening,
            step: state.agents.step,
            source: state.agents.source.clone(),
            terminal_source: state.agents.terminal_source.clone(),
            action,
            values,
            active,
        };
        if let AgentAction::History(action) = &request.action
            && !matches!(action, HistoryAction::Resume { .. })
        {
            // Show the initial list immediately. Debounce only the typing that follows.
            let delay_ms = match action {
                HistoryAction::ResumeSearch { query, .. } | HistoryAction::Search(query)
                    if query.text.is_empty() && query.filters.is_empty() =>
                {
                    0
                },
                HistoryAction::ResumeSearch { .. } | HistoryAction::Search(_) => 75,
                _ => 150,
            };
            let senders = self.core.bus.senders.clone();
            crate::global_async_runtime::get_tokio_runtime().spawn(async move {
                if delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                if !request.active.load(Ordering::Acquire) {
                    return;
                }
                let (opening, step) = (request.opening, request.step);
                if let Err(error) =
                    senders.send_to_plugin(PluginInstruction::PaletteAgent(Box::new(request)))
                {
                    senders
                        .send_to_screen(yinz_bus::screen::ScreenInstruction::CommandPalette(
                            yinz_bus::command_palette::Instruction::AgentReply {
                                client,
                                opening,
                                step,
                                reply: Err(format!("Could not read archive: {error}")),
                            },
                        ))
                        .non_fatal();
                }
            });
            return;
        }
        if let Err(error) = self
            .core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::PaletteAgent(Box::new(request)))
        {
            state.agents.cancel();
            state.agents.submitted = None;
            state.widget.set_busy(false);
            state.show_failure(label, &error.to_string());
            if prompt {
                self.schedule_palette_history_tick(client);
            }
        }
    }

    pub(super) fn agent_palette_outcome(&mut self, client: ClientId, outcome: &Outcome) -> bool {
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return false;
        };
        if *outcome == Outcome::Cancel && state.agents.pending() {
            let prompt = state.agents.prompt_pending();
            state.agents.cancel();
            state.widget.set_busy(false);
            if let Some(submission) = state.agents.submitted {
                let message = match submission {
                    Submission::Save => SAVE_PENDING,
                    Submission::Launch => "Stopped waiting. Launch may still complete. Inspect agents before retrying.",
                };
                state.widget.set_error(message.into());
            }
            if prompt {
                state
                    .widget
                    .set_error("Prompt may have been sent. Check the pane before retrying.".into());
                state.widget.finish_prompt_wait();
                self.schedule_palette_history_tick(client);
            }
            return true;
        }
        let (id, values) = match outcome {
            Outcome::Activate(id) => (id, state.widget.worktree_creation_values(id)),
            Outcome::Submit { id, values } => (id, values.clone()),
            _ => return false,
        };
        let Some(action) = state.agents.actions.get(id).cloned() else {
            return false;
        };
        self.request_palette_agent(client, action, values);
        true
    }

    pub(super) fn agent_palette_reply(
        &mut self,
        client: ClientId,
        opening: u64,
        step: u64,
        reply: Result<AgentReply, String>,
    ) {
        let groups = self.tab_groups_enabled();
        let Some(state) = self.palette.command_palettes.get_mut(&client) else {
            return;
        };
        if state.agents.opening != opening
            || state.agents.step != step
            || !state
                .agents
                .pending
                .as_ref()
                .is_some_and(|(view, active, _)| {
                    *view == state.widget.view() && active.load(Ordering::Acquire)
                })
        {
            return;
        }
        let Some((_, active, action)) = state.agents.pending.take() else {
            return;
        };
        active.store(false, Ordering::Release);
        let label = agent_action_label(&action);
        let prompt = matches!(action, AgentAction::Prompt { .. });
        let history_action = match &action {
            AgentAction::History(action) => Some(action.clone()),
            _ => None,
        };
        state.widget.set_busy(false);
        match reply {
            Ok(AgentReply::Prompted(response)) => {
                // `target_changed` also answers a prompt that was never sent. Only the
                // controller knows whether this one was a delivered reset. A peer answers a
                // delivered reset with `command_sent`.
                let reset = match &action {
                    AgentAction::Prompt {
                        pane_id,
                        peer: None,
                        submission_id,
                        ..
                    } if response.outcome == AgentOutcome::TargetChanged => {
                        self.agents.take_reported_reset(*pane_id, submission_id)
                    },
                    _ => None,
                };
                if reset.is_some()
                    || matches!(
                        response.outcome,
                        AgentOutcome::Ok
                            | AgentOutcome::Submitted
                            | AgentOutcome::Steered
                            | AgentOutcome::CommandSent
                    )
                {
                    if let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) {
                        browser.clear_prompt();
                    }
                    if !state.widget.agent_prompt_sent() {
                        state.widget.back();
                    }
                    // A command's message says that its acceptance is not verified.
                    let notice = response
                        .message
                        .filter(|_| response.outcome == AgentOutcome::CommandSent)
                        .or_else(|| reset.map(Into::into))
                        .unwrap_or_else(|| "Prompt sent".into());
                    super::notify(&self.core.bus.senders, notice);
                    self.refresh_palette_history(client, false);
                } else {
                    state.widget.set_error(
                        response
                            .message
                            .unwrap_or_else(|| format!("Prompt: {:?}", response.outcome)),
                    );
                    self.schedule_palette_history_tick(client);
                }
            },
            Err(error) => {
                state.agents.submitted = None;
                // The archive is read in the background, not by an action the user chose.
                if history_action
                    .as_ref()
                    .is_none_or(|action| matches!(action, HistoryAction::Resume { .. }))
                {
                    state.show_failure(label, &error);
                } else {
                    state.widget.agent_history_failed();
                    if let Some(browser) = state.agents.browsers.get_mut(&state.widget.view()) {
                        browser.read_error = Some(error.clone());
                    }
                    state.widget.set_error(error);
                }
                if prompt
                    || history_action.is_some_and(|action| {
                        !matches!(
                            action,
                            HistoryAction::Resume { .. } | HistoryAction::Event { .. }
                        )
                    })
                {
                    self.schedule_palette_history_tick(client);
                }
            },
            Ok(AgentReply::History(reply)) => {
                self.palette_history_reply(client, reply, history_action);
            },
            Ok(AgentReply::Choices { title, choices }) => {
                state.agents.submitted = None;
                show_choices(state, step, title, choices);
            },
            Ok(AgentReply::OpenTerminal(project)) => self.open_palette_terminal(client, project),
            Ok(AgentReply::ProjectSaved(project)) => {
                let name = &project.name;
                state.agents.submitted = None;
                state.agents.values.remove(&format!("{action:?}"));
                let (verb, spawn) = match action {
                    AgentAction::AdoptProject(spawn) => ("Adopted", spawn),
                    _ => ("Created", None),
                };
                super::notify(&self.core.bus.senders, format!("{verb} project {name}"));
                self.core.projects.insert(name.clone());
                self.core.last_project.remember(name);
                self.palette
                    .client_projects
                    .entry(client)
                    .or_default()
                    .current = Some(name.clone());
                state.widget.reset_to_root();
                state.agents.actions.clear();
                state.widget.clear_searches();
                // An explicit tab destination is already chosen. Continue with the checkout.
                if let Some(spawn) = &spawn
                    && spawn.placement != AgentPlacement::Automatic
                {
                    self.request_palette_agent(
                        client,
                        AgentAction::Worktrees {
                            spawn: spawn.clone(),
                            project: AgentProject::Saved(project),
                        },
                        vec![],
                    );
                    return;
                }
                show_choices(
                    state,
                    step,
                    format!("{verb} {name} · Open in"),
                    project_choices(&project, spawn.map(|s| s.kind), groups),
                );
            },
            Ok(AgentReply::ConfirmHost { question, launch }) => {
                state.agents.submitted = None;
                state
                    .widget
                    .push_view(FIRST_VIEW + step, "Launch on host".into());
                let id = format!("native-agent:{step}:host");
                state
                    .agents
                    .actions
                    .insert(id.clone(), AgentAction::LaunchOnHost(launch));
                state.widget.open_form(Form::new(
                    id,
                    escape_literal(&question),
                    vec![],
                    "Launch on host",
                    true,
                ));
            },
            Ok(AgentReply::Form {
                title,
                labels,
                submit,
                action,
            }) => {
                state.agents.submitted = None;
                state.widget.push_view(FIRST_VIEW + step, title.clone());
                if matches!(action, AgentAction::AdoptProject(_)) {
                    state.widget.set_description(
                        "Leave the name blank to keep the registered name. For an unregistered project, Yinz uses the folder name.".into(),
                    );
                }
                let id = format!("native-agent:{step}:form");
                state.agents.actions.insert(id.clone(), action.clone());
                state.widget.open_form(Form::new(
                    id,
                    escape_literal(&title),
                    labels
                        .iter()
                        .enumerate()
                        .map(|(index, label)| {
                            Field::text(
                                label,
                                state
                                    .agents
                                    .values
                                    .get(&format!("{action:?}"))
                                    .and_then(|values| values.get(index))
                                    .map(String::as_str)
                                    .unwrap_or(""),
                            )
                        })
                        .collect(),
                    &submit,
                    false,
                ));
            },
            Ok(AgentReply::Launched(response)) => {
                if response.outcome == AgentOutcome::Rejected
                    && response.spawned.is_none()
                    && response.launch_resources.is_none()
                {
                    state.agents.submitted = None;
                }
                if response.outcome == AgentOutcome::Ok
                    && let Some(spawned) = response.spawned
                {
                    super::notify(&self.core.bus.senders, format!("Completed: {label}"));
                    self.close_command_palette(client);
                    self.focus_pane_with_id(spawned.pane_id, false, false, client)
                        .context("focusing palette agent")
                        .non_fatal();
                    self.sync_scroll_mode_on_focus(client)
                        .context("syncing palette agent focus")
                        .non_fatal();
                    self.log_and_report_session_state()
                        .context("reporting palette agent focus")
                        .non_fatal();
                    return;
                }
                let mut message = response
                    .message
                    .unwrap_or_else(|| "Agent launch did not complete".into());
                let partial = response.launch_resources.is_some() || response.spawned.is_some();
                if let Some(resources) = response.launch_resources {
                    if let Some(cwd) = resources.cwd {
                        message.push_str(&format!("\nCheckout: {}", cwd.display()));
                    }
                    if let Some(branch) = resources.branch {
                        message.push_str(&format!("\nBranch: {branch}"));
                    }
                    if let Some(tab) = resources.created_tab_id {
                        message.push_str(&format!("\nCreated tab: {tab}"));
                    }
                }
                if let Some(spawned) = response.spawned {
                    message.push_str(&format!("\nCreated pane: {}", spawned.pane_id));
                }
                if partial {
                    state
                        .widget
                        .push_view(FIRST_VIEW + step, "Agent launch failed".into());
                    state.widget.open_text(escape_literal(&message));
                } else {
                    state.show_failure(label, &message);
                }
            },
        }
        if prompt && let Some(state) = self.palette.command_palettes.get_mut(&client) {
            state.widget.finish_prompt_wait();
        }
    }
}

impl crate::screen::CommandPaletteController {
    pub(in crate::screen) fn prompt_library_matches(
        &mut self,
        client: ClientId,
        opening: u64,
        view: u64,
        generation: u64,
        matches: Vec<usize>,
    ) {
        let Some(state) = self
            .command_palettes
            .get_mut(&client)
            .filter(|state| state.agents.opening == opening && state.widget.view() == view)
        else {
            return;
        };
        let Some(picker) = state
            .agents
            .prompt_picker
            .as_mut()
            .filter(|picker| picker.view == view && picker.generation == generation)
        else {
            return;
        };
        let Some(prompts) = picker.prompts.as_ref() else {
            return;
        };
        picker.shown = generation;
        state.widget.set_ranked_section(prompt_picker::section(
            prompts,
            &matches,
            "No matching prompts",
        ));
    }
}
