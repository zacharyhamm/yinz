//! The agent launcher: a modal that starts or forks an agent, and headless duplication.

use crate::common_ui::theme_changed;
use project_data::{
    agent_pane::{agent_pane, classify, AgentPane},
    location::Location,
    projects::{for_cwd, from_rows, Project, Registry},
    store,
};
use serde_json::Value;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::Rc,
};
use yinz_plugin_sdk::{
    protocol::LaunchReply,
    types::{
        agent::{
            launch::options::{
                effort_options, offered, permission_modes, DEFAULT_BASE, OFFERED, WORKTREE_PREFIX,
            },
            provider::{with_snapshot, AgentProvider},
            AgentSpawnSpec,
        },
        command::{CommandToRun, GitCheckout, PaneTarget},
        data::{EventType, MessageToPlugin, PaneId, PaneManifest, TabInfo, AGENT_PANE_CONTEXT},
        geometry::{FloatingPaneCoordinates, PercentOrFixed::Fixed},
        internal_ids::{PluginId, TerminalId},
        style::Styling,
    },
    ui::{
        dialog_event, finish_frame, viewport_window, Button, Checkbox, Combo, Dialog, Form,
        FormEvent, Rect, Select, Text, TextInput,
    },
    Capabilities, CommandResult, Error, Event, Host, PipeMessage, Plugin, PluginCommand, TaskId,
    TypedReply,
};

const CURRENT_DIRECTORY: &str = "(current directory)";
const AGENT_DEFAULT: &str = "Agent default";
const NOT_AN_AGENT: &str = "the focused pane is not an agent";
const LIST_HELP: &str = "<Enter> open  <↓/Tab> next  <Esc> back";
const DUPLICATE: &str = "duplicate_focused";

/// Validates a launch before any host command is sent.
pub type Plan = fn(&AgentSpawnSpec) -> Result<(CommandToRun, GitCheckout), String>;
/// The command that starts a kind of agent in another pane's folder and environment.
pub type CommandInContext = fn(&str, Option<PathBuf>, PaneTarget) -> Result<CommandToRun, String>;

pub struct NewAgent(Rc<RefCell<State>>);

impl NewAgent {
    /// Launch planning reads hook settings this crate does not link, so the runner supplies it.
    pub fn new(plan: Plan, command_in_context: CommandInContext) -> Self {
        Self(Rc::new(RefCell::new(State {
            launcher: Launcher {
                plan,
                command_in_context,
                providers: vec![],
            },
            dialog: new_dialog(),
            plugin_id: PluginId::new(0),
            directory: ".".into(),
            projects: Registry::new(),
            job: Job::New,
            panel: None,
            path_edited: false,
            error: None,
            note: None,
            requested_size: None,
            probes: vec![],
            epoch: 0,
            finished: false,
            theme: None,
        })))
    }
}

impl Plugin for NewAgent {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        pipe: true,
        ..Capabilities::NONE
    };

    fn pane(configuration: &BTreeMap<String, String>) -> bool {
        !enabled(configuration, DUPLICATE)
    }

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.0.borrow_mut().load(&configuration, &self.0, host);
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let mut state = self.0.borrow_mut();
        if state.finished {
            return false;
        }
        match event {
            Event::AgentProvidersChanged(providers) => {
                state.launcher.providers = providers;
                state.refresh_agents();
                true
            },
            Event::PaneUpdate(manifest) => {
                state.find_panel(&manifest);
                false
            },
            Event::TabUpdate(tabs) => {
                state.resize(&tabs, host);
                false
            },
            Event::Key(_) | Event::Mouse(_) if !state.headless() => {
                let event = dialog_event(&mut state.dialog, &event);
                state.form_event(event, &self.0, host)
            },
            Event::PastedText(text) if !state.headless() => {
                let Some(id) = state.dialog.form_mut().insert_pasted_text(&text) else {
                    return false;
                };
                state.changed(&id, &self.0, host);
                true
            },
            Event::ModeUpdate(mode) if !state.headless() => theme_changed(&mut state.theme, &mode),
            Event::Visible(false) if !state.headless() => {
                state.finish(None, host);
                false
            },
            _ => false,
        }
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        let mut state = self.0.borrow_mut();
        let Some(caller) = state.waiting_for_source() else {
            return false;
        };
        match message.name.as_str() {
            "agent_hello" => {
                subscribe_to_agents(host);
                false
            },
            "agent_snapshot" => {
                let Some(snapshot) = message.payload.as_deref().and_then(Snapshot::parse) else {
                    return false;
                };
                state.source_arrived(&caller, &snapshot, host)
            },
            _ => false,
        }
    }

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let mut state = self.0.borrow_mut();
        if state.headless() {
            return String::new();
        }
        let (help, status) = (state.help(), state.status(columns));
        state.dialog.set_help(Some(Text::new(help)));
        state.dialog.set_status(status);
        let buffer = state.dialog.render_buffer(Rect::new(0, 0, columns, rows));
        finish_frame(host, buffer).unwrap_or_else(|error| {
            host.log(&error.to_string());
            String::new()
        })
    }
}

/// The pane a fork or duplicate was asked for. The owning server checks the reference.
#[derive(Clone)]
struct Caller {
    id: TerminalId,
    pane_ref: String,
}

impl Caller {
    fn new(configuration: &BTreeMap<String, String>) -> Option<Self> {
        let id = configuration.get("caller_terminal_pane_id")?.parse().ok()?;
        let pane_ref = configuration.get("caller_terminal_pane_ref")?;
        (!pane_ref.is_empty()).then(|| Self {
            id: TerminalId::new(id),
            pane_ref: pane_ref.clone(),
        })
    }
}

enum Job {
    New,
    Fork {
        caller: Caller,
        source: Source,
    },
    /// Headless. Without a caller there is nothing to duplicate.
    Duplicate(Option<Caller>),
}

/// What the first agent snapshot said about the pane being forked.
enum Source {
    Waiting,
    Ready(Box<AgentPane>),
    Missing,
}

/// The fields read from an `agent_snapshot` payload.
struct Snapshot {
    panes: Vec<AgentPane>,
    manual_kinds: BTreeMap<u32, String>,
}

impl Snapshot {
    fn parse(payload: &str) -> Option<Self> {
        let mut reply: Value = serde_json::from_str(payload).ok()?;
        let reply = reply.as_object_mut()?;
        let mut take = |key| reply.remove(key).unwrap_or_default();
        Some(Self {
            panes: serde_json::from_value::<Option<_>>(take("panes"))
                .ok()?
                .unwrap_or_default(),
            manual_kinds: serde_json::from_value::<Option<_>>(take("manual_kinds"))
                .ok()?
                .unwrap_or_default(),
        })
    }
}

/// Launch planning and the options offered for the providers registered now.
struct Launcher {
    plan: Plan,
    command_in_context: CommandInContext,
    providers: Vec<AgentProvider>,
}

impl Launcher {
    fn with<T>(&self, read: impl FnOnce() -> T) -> T {
        with_snapshot(&self.providers, read)
    }

    fn offered(&self) -> Vec<String> {
        self.with(agents)
    }

    fn plan(&self, spec: &AgentSpawnSpec) -> Result<(), Error> {
        self.with(|| (self.plan)(spec))
            .map(drop)
            .map_err(Error::Message)
    }

    fn classify(&self, pane: &AgentPane, snapshot: &Snapshot) -> Option<(String, &'static str)> {
        self.with(|| classify(pane, &snapshot.manual_kinds))
    }

    fn selected_beside(
        &self,
        pane: &AgentPane,
        kind: &str,
        host: &mut Host<'_>,
    ) -> Result<CommandToRun, Error> {
        if yinz_plugin_sdk::types::agent::KINDS.contains(&kind) {
            return self.beside(pane, kind);
        }
        let providers = host
            .call(PluginCommand::GetAgentProviders, |reply| match reply {
                TypedReply::AgentProviders(providers)
                    if providers.iter().any(|p| p.kind == kind) =>
                {
                    Some(providers)
                },
                _ => None,
            })
            .map_err(|_| Error::Message("Provider is unavailable".into()))?;
        Self { providers, ..*self }.beside(pane, kind)
    }

    /// The command for `kind` where `pane` runs.
    fn beside(&self, pane: &AgentPane, kind: &str) -> Result<CommandToRun, Error> {
        let target = match &pane.bubblewrap {
            Some(root) => PaneTarget::bubblewrap(Path::new(root)),
            None => Ok(PaneTarget::parse_display(pane.host.as_deref())),
        };
        let cwd = folder(pane).map(PathBuf::from);
        target
            .and_then(|target| self.with(|| (self.command_in_context)(kind, cwd, target)))
            .map_err(Error::Message)
    }
}

struct State {
    launcher: Launcher,
    dialog: Dialog,
    plugin_id: PluginId,
    /// Where the modal was opened.
    directory: String,
    projects: Registry,
    job: Job,
    /// The overlay group to hide before focusing the launched pane.
    panel: Option<PaneId>,
    path_edited: bool,
    error: Option<String>,
    note: Option<String>,
    requested_size: Option<(usize, usize, usize)>,
    /// Git probes for the selected folder. A reply from an earlier epoch is ignored.
    probes: Vec<TaskId>,
    epoch: u64,
    /// Events can still be queued while the host closes the modal.
    finished: bool,
    theme: Option<Styling>,
}

impl State {
    fn load(
        &mut self,
        configuration: &BTreeMap<String, String>,
        shared: &Rc<RefCell<Self>>,
        host: &mut Host<'_>,
    ) {
        send(host, subscribe([EventType::AgentProvidersChanged]));
        let providers = host.call(PluginCommand::GetAgentProviders, |reply| match reply {
            TypedReply::AgentProviders(providers) => Some(providers),
            _ => None,
        });
        match providers {
            Ok(providers) => self.launcher.providers = providers,
            Err(error) => host.log(&error.to_string()),
        }
        self.refresh_agents();
        self.plugin_id = PluginId::new(host.context().plugin.id);
        if let Some(directory) = configuration.get("caller_cwd") {
            self.directory = directory.clone();
        }
        let caller = Caller::new(configuration);
        if enabled(configuration, DUPLICATE) {
            let missing = caller.is_none();
            self.job = Job::Duplicate(caller);
            if missing {
                notify(host, "duplicate needs a focused agent pane");
                self.finish(None, host);
                return;
            }
        } else {
            self.load_projects(host);
            self.fill_projects();
            if let Some(prompt) = configuration.get("initial_prompt") {
                self.set_text("prompt", prompt);
                if let Some(input) = self.input("prompt") {
                    input.set_cursor_position(0);
                }
            }
            if enabled(configuration, "fork_focused") {
                if let Some(caller) = caller {
                    self.dialog = fork_dialog(self.launcher.offered());
                    self.job = Job::Fork {
                        caller,
                        source: Source::Waiting,
                    };
                } else {
                    self.note = Some("fork needs a focused agent pane".into());
                }
            }
        }
        if self.waiting_for_source().is_some() {
            subscribe_to_agents(host);
        }
        send(
            host,
            subscribe([
                EventType::Key,
                EventType::Mouse,
                EventType::TabUpdate,
                EventType::PastedText,
                EventType::Visible,
                EventType::PaneUpdate,
                EventType::ModeUpdate,
            ]),
        );
        let title = match self.job {
            // No pane to configure.
            Job::Duplicate(_) => return,
            Job::Fork { .. } => "fork agent",
            Job::New => {
                self.probe_git(shared, host);
                "new agent"
            },
        };
        send(host, PluginCommand::SetSelectable(true));
        send(
            host,
            PluginCommand::RenamePluginPane(self.plugin_id, title.into()),
        );
    }

    fn headless(&self) -> bool {
        matches!(self.job, Job::Duplicate(_))
    }

    /// The pane still to be looked up. Only the first snapshot decides what it runs.
    fn waiting_for_source(&self) -> Option<Caller> {
        match &self.job {
            Job::Fork {
                caller,
                source: Source::Waiting,
            }
            | Job::Duplicate(Some(caller))
                if !self.finished =>
            {
                Some(caller.clone())
            },
            _ => None,
        }
    }

    fn text(&self, id: &str) -> String {
        self.dialog.form().text(id).to_owned()
    }

    fn checked(&self, id: &str) -> bool {
        self.dialog.form().checked(id)
    }

    fn index(&self, id: &str) -> usize {
        self.dialog
            .form()
            .select_by_id(id)
            .and_then(Select::selected_index)
            .unwrap_or(0)
    }

    fn input(&mut self, id: &str) -> Option<&mut TextInput> {
        self.dialog.form_mut().field_by_id_mut(id)?.input_mut()
    }

    fn set_text(&mut self, id: &str, text: &str) {
        if let Some(input) = self.input(id) {
            input.set_text(text.to_owned());
        }
    }

    fn set_checked(&mut self, id: &str, checked: bool) {
        if let Some(checkbox) = self.dialog.form_mut().checkbox_by_id_mut(id) {
            checkbox.set_checked(checked);
        }
    }

    fn suggest(&mut self, id: &str, suggestions: Vec<String>) {
        if let Some(combo) = self.dialog.form_mut().combo_by_id_mut(id) {
            combo.set_suggestions(suggestions);
        }
    }

    /// Offer `options` in a select, starting over from the first one after a `reset`.
    fn offer(&mut self, id: &str, options: Vec<String>, reset: bool) {
        if let Some(select) = self.dialog.form_mut().select_by_id_mut(id) {
            select.set_options(options);
            if reset {
                select.select_index(0);
            }
        }
    }

    fn refresh_agents(&mut self) {
        let selected = self.text("agent");
        if let Some(select) = self.dialog.form_mut().select_by_id_mut("agent") {
            select.set_options(self.launcher.offered());
            // A replacement provider needs an explicit choice, even after another refresh.
            if select.selected_option() != Some(selected.as_str()) {
                select.clear_selection();
            }
        }
        self.refresh_launch(selected != self.text("agent"));
    }

    fn refresh_launch(&mut self, reset: bool) {
        let kind = self.kind();
        let (efforts, modes) = self.launcher.with(|| {
            (
                with_default(effort_options(&kind)),
                with_default(permission_modes(&kind)),
            )
        });
        self.offer("effort", efforts, reset);
        self.offer("permission_mode", modes, reset);
    }

    fn kind(&self) -> String {
        self.text("agent").to_lowercase()
    }

    /// The registry is optional: without it the modal still launches here.
    fn load_projects(&mut self, host: &mut Host<'_>) {
        for def in store::shared_defs() {
            let define = PluginCommand::DataDefineEntity {
                namespace: Some(store::SHARED.into()),
                def,
                allow_destructive: false,
            };
            if !send(host, define) {
                return;
            }
        }
        let request = store::project_list_request().in_namespace(store::SHARED);
        match host.call(PluginCommand::DataFetch { request }, |reply| match reply {
            TypedReply::DataFetch(rows) => Some(rows),
            _ => None,
        }) {
            Ok(rows) => self.projects = from_rows(&rows),
            Err(error) => host.log(&error.to_string()),
        }
    }

    fn fill_projects(&mut self) {
        let active = self.project_at(&self.directory);
        let index = active.and_then(|active| {
            self.projects
                .values()
                .position(|project| project.name == active.name)
        });
        let names = self.projects.values().map(|project| project.name.clone());
        let options = std::iter::once(CURRENT_DIRECTORY.to_owned())
            .chain(names)
            .collect();
        self.offer("project", options, true);
        if let Some(select) = self.dialog.form_mut().select_by_id_mut("project") {
            select.select_index(index.map_or(0, |index| index + 1));
        }
        self.fill_worktree();
    }

    fn project_at(&self, directory: &str) -> Option<&Project> {
        for_cwd(&self.projects, &Location::local(directory))
    }

    /// The project chosen in the form, or `None` for the current directory.
    fn selected_project(&self) -> Option<&Project> {
        let index = self.index("project").checked_sub(1)?;
        self.projects.values().nth(index)
    }

    fn source_directory(&self) -> String {
        self.selected_project()
            .map_or(&self.directory, |project| &project.root)
            .clone()
    }

    fn fill_worktree(&mut self) {
        self.path_edited = false;
        let path = self
            .selected_project()
            .or_else(|| self.project_at(&self.directory))
            .and_then(|project| project.worktree_dir.clone());
        self.set_text("path", path.as_deref().unwrap_or(WORKTREE_PREFIX));
    }

    fn probe_git(&mut self, shared: &Rc<RefCell<Self>>, host: &mut Host<'_>) {
        self.cancel_probes(host);
        let branches = [
            "git",
            "for-each-ref",
            "--format=%(refname:short)",
            "--sort=-committerdate",
            "--count=200",
            "refs/heads",
        ];
        self.probe(&branches, Self::branches_listed, shared, host);
        let worktrees = ["git", "worktree", "list", "--porcelain"];
        self.probe(&worktrees, Self::worktrees_listed, shared, host);
    }

    fn probe(
        &mut self,
        argv: &[&str],
        listed: fn(&mut Self, &str),
        shared: &Rc<RefCell<Self>>,
        host: &mut Host<'_>,
    ) {
        let command = PluginCommand::RunCommand(
            argv.iter().map(|&argument| argument.to_owned()).collect(),
            BTreeMap::new(),
            self.source_directory().into(),
            BTreeMap::new(),
            None,
            None,
        );
        let state = Rc::downgrade(shared);
        let epoch = self.epoch;
        let started = host.run_command(command, move |host, result| {
            let Some(state) = state.upgrade() else {
                return Ok(());
            };
            let mut state = state.borrow_mut();
            if state.epoch == epoch
                && let Some(output) = listing(&result)
            {
                listed(&mut state, &output);
                host.request_render();
            }
            Ok(())
        });
        match started {
            Ok(task) => self.probes.push(task),
            Err(error) => host.log(&error.to_string()),
        }
    }

    fn cancel_probes(&mut self, host: &mut Host<'_>) {
        self.epoch += 1;
        for task in self.probes.drain(..) {
            if let Err(error) = host.cancel(task) {
                host.log(&error.to_string());
            }
        }
    }

    fn branches_listed(&mut self, output: &str) {
        let branches: Vec<_> = output
            .lines()
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned)
            .collect();
        self.suggest("base", branches.clone());
        self.suggest("branch", branches);
    }

    fn worktrees_listed(&mut self, output: &str) {
        let paths = worktree_paths(output);
        // A linked worktree can sit outside the project that registered its primary checkout.
        if !self.path_edited
            && self.selected_project().is_none()
            && let Some(primary) = paths.first()
            && let Some(path) = self
                .project_at(&self.directory)
                .or_else(|| self.project_at(primary))
                .and_then(|project| project.worktree_dir.clone())
        {
            self.set_text("path", &path);
        }
        self.suggest("path", worktree_directories(&paths));
    }

    /// Returns whether the modal needs drawing again.
    fn form_event(
        &mut self,
        event: FormEvent,
        shared: &Rc<RefCell<Self>>,
        host: &mut Host<'_>,
    ) -> bool {
        match event {
            FormEvent::ButtonPressed(_) => {
                if self.dialog.form().text("agent").is_empty() {
                    self.error = Some("Provider is unavailable. Choose an agent.".into());
                    return true;
                }
                let launched = match &self.job {
                    Job::Fork { caller, source } => self.fork(caller, source, host),
                    _ => self.submit(host),
                };
                match launched {
                    Ok(pane) => {
                        self.finish(Some(pane), host);
                        false
                    },
                    Err(error) => {
                        self.error = Some(user_text(error));
                        true
                    },
                }
            },
            FormEvent::Cancel => {
                self.finish(None, host);
                false
            },
            FormEvent::FieldChanged(id) => {
                self.changed(&id, shared, host);
                true
            },
            event => event.should_render(),
        }
    }

    fn changed(&mut self, id: &str, shared: &Rc<RefCell<Self>>, host: &mut Host<'_>) {
        let missing = matches!(
            self.job,
            Job::Fork {
                source: Source::Missing,
                ..
            }
        );
        self.error = missing.then(|| NOT_AN_AGENT.to_owned());
        match id {
            "path" => self.path_edited = true,
            "agent" => self.refresh_launch(true),
            "project" => {
                self.fill_worktree();
                self.probe_git(shared, host);
            },
            // A worktree needs a branch to hold.
            "create_branch" if !self.checked("create_branch") => {
                self.set_checked("worktree", false);
            },
            "worktree" if self.checked("worktree") => self.set_checked("create_branch", true),
            _ => {},
        }
    }

    fn submit(&self, host: &mut Host<'_>) -> Result<TerminalId, Error> {
        let branch = self.checked("create_branch");
        let worktree = branch && self.checked("worktree");
        let blank = |id| self.dialog.form().text(id).trim().is_empty();
        if branch && (blank("branch") || blank("base")) {
            return Err(Error::Message("branch and base are required".into()));
        }
        if worktree && blank("path") {
            return Err(Error::Message("worktree directory is required".into()));
        }
        let chosen = |id| (self.index(id) > 0).then(|| self.text(id));
        let mut spec = AgentSpawnSpec {
            kind: Some(self.text("agent")),
            model: Some(self.text("model")),
            effort: chosen("effort"),
            permission_mode: chosen("permission_mode"),
            prompt: Some(self.text("prompt")),
            branch: branch.then(|| self.text("branch")),
            base: Some(self.text("base")),
            worktree: branch.then_some(worktree),
            worktree_dir: worktree.then(|| self.text("path")),
            reuse: Some(self.checked("reuse")),
            allow_outside_worktree: Some(!worktree),
            ..Default::default()
        };
        self.launcher.plan(&spec)?;
        if !self.path_edited && self.selected_project().is_none() {
            // The host resolves its own default against the primary checkout.
            spec.worktree_dir = None;
        }
        let spawn = PluginCommand::SpawnAgent {
            spec,
            source_directory: Some(self.source_directory().into()),
            cwd: None,
            name: None,
            context: BTreeMap::new(),
            start_suppressed: false,
        };
        host.call(spawn, |reply| match reply {
            TypedReply::Launch(LaunchReply::SpawnAgent { pane_id, .. }) => Some(pane_id),
            _ => None,
        })
    }

    fn fork(
        &self,
        caller: &Caller,
        source: &Source,
        host: &mut Host<'_>,
    ) -> Result<TerminalId, Error> {
        match source {
            Source::Waiting => Err(Error::Message("still reading the focused pane".into())),
            Source::Missing => Err(Error::Message(NOT_AN_AGENT.into())),
            Source::Ready(pane) => {
                let kind = self.kind();
                let command = self.launcher.selected_beside(pane, &kind, host)?;
                open_beside(caller, &kind, command, host)
            },
        }
    }

    /// Consumes the snapshot for the pane being forked or duplicated.
    fn source_arrived(
        &mut self,
        caller: &Caller,
        snapshot: &Snapshot,
        host: &mut Host<'_>,
    ) -> bool {
        let found = find_source(caller, snapshot, host)
            .and_then(|pane| Some((self.launcher.classify(&pane, snapshot)?, pane)));
        let Job::Fork { source, .. } = &mut self.job else {
            let launched = found
                .ok_or_else(|| Error::Message(NOT_AN_AGENT.into()))
                .and_then(|((kind, origin), pane)| {
                    let command = if origin == "manual" {
                        self.launcher.beside(&pane, &kind)
                    } else {
                        self.launcher.selected_beside(&pane, &kind, host)
                    }?;
                    open_beside(caller, &kind, command, host)
                });
            match launched {
                Ok(pane) => self.finish(Some(pane), host),
                Err(error) => {
                    notify(host, &user_text(error));
                    self.finish(None, host);
                },
            }
            return false;
        };
        let Some(((kind, _), pane)) = found else {
            *source = Source::Missing;
            self.error = Some(NOT_AN_AGENT.into());
            return true;
        };
        self.note = Some(fork_note(&pane, &kind));
        *source = Source::Ready(Box::new(pane));
        // A fork usually hands the work to a different agent.
        if let Some(other) = OFFERED.iter().find(|offered| **offered != kind)
            && let Some(select) = self.dialog.form_mut().select_by_id_mut("agent")
            && select.selected_option().is_some()
        {
            select.select_option(&capitalized(other));
        }
        true
    }

    /// Close, after handing focus to a launched pane. Nothing launches or probes afterwards.
    fn finish(&mut self, launched: Option<TerminalId>, host: &mut Host<'_>) {
        self.finished = true;
        self.cancel_probes(host);
        if let Some(pane) = launched {
            if let Some(panel) = self.panel {
                send(host, PluginCommand::HidePaneWithId(panel));
            }
            send(host, PluginCommand::FocusTerminalPane(pane, false, false));
        }
        send(host, PluginCommand::CloseSelf);
    }

    fn find_panel(&mut self, manifest: &PaneManifest) {
        let own = PaneId::Plugin(self.plugin_id);
        if let Some(panes) = manifest
            .panes
            .values()
            .find(|panes| panes.iter().any(|pane| pane.id == own))
        {
            self.panel = panes
                .iter()
                .filter_map(|pane| pane.pane_tabs.as_ref())
                .find(|tabs| tabs.overlay_group)
                .map(|tabs| tabs.pane_id);
        }
    }

    /// Size the modal for the client's tab. An unchanged size is not sent again, so a modal
    /// the user dragged stays where they put it.
    fn resize(&mut self, tabs: &[TabInfo], host: &mut Host<'_>) {
        let Some(tab) = tabs.iter().find(|tab| tab.active).or(tabs.first()) else {
            return;
        };
        if self.headless() {
            return;
        }
        let rows = tab.viewport_rows.get();
        let columns = tab.display_area_columns.get();
        let height = (self.dialog.height() + 2).min(rows);
        let width = columns.div_ceil(2).min(60);
        let y = (rows / 5).min(rows - height);
        let size = (width, height, y);
        if self.requested_size == Some(size) {
            return;
        }
        let placement = FloatingPaneCoordinates {
            y: Some(Fixed(y)),
            width: (width > 0).then_some(Fixed(width)),
            height: (height > 0).then_some(Fixed(height)),
            ..Default::default()
        };
        let own = PaneId::Plugin(self.plugin_id);
        if send(
            host,
            PluginCommand::ChangeFloatingPanesCoordinates(vec![(own, placement)]),
        ) {
            self.requested_size = Some(size);
        }
    }

    fn help(&self) -> String {
        let form = self.dialog.form();
        let Some(field) = form.focused_id().and_then(|id| form.field_by_id(id)) else {
            return "<Enter> create  <Tab> next  <Esc> back".into();
        };
        if let Some(select) = field.select() {
            if select.is_open() {
                return "<Enter> choose  <↑↓> move  <Esc> close".into();
            }
            if field.id() == "permission_mode" {
                return self.permission_help();
            }
            return LIST_HELP.into();
        }
        if field.checkbox().is_some() {
            return "<Enter> toggle  <Tab> next  <Esc> back".into();
        }
        match field.combo() {
            Some(combo) if combo.is_open() => "<↑↓> pick  <Enter> use  <Esc> close",
            Some(_) if form.is_editing() => "<Enter> done  <↓> list  <Tab> next",
            None if form.is_editing() => "<Enter> done  <Tab> next  <Esc> back",
            _ => "<Enter> edit  <↓/Tab> next  <Esc> back",
        }
        .into()
    }

    fn permission_help(&self) -> String {
        let (kind, mode) = (self.kind(), self.text("permission_mode"));
        let provider = self
            .launcher
            .providers
            .iter()
            .find(|provider| provider.kind == kind);
        if let Some(description) =
            provider.and_then(|provider| provider.launch.permission_descriptions.get(&mode))
        {
            return description.clone();
        }
        match (kind.as_str(), mode.as_str()) {
            ("codex", "skip") => "Bypasses approvals AND sandbox",
            ("codex" | "muse", "never") => "No prompts; keeps sandbox setting",
            ("codex", "full-auto") => "Automatic mode with workspace sandbox",
            ("codex", "untrusted") => "Asks before any untrusted command",
            ("codex" | "muse", "on-request") => "Agent decides when to ask for approval",
            ("codex", "on-failure") => "Asks after a sandboxed command fails",
            ("claude", "skip" | "bypassPermissions") | ("agy", "skip") => {
                "Bypasses all permission checks"
            },
            ("claude", "acceptEdits") | ("agy", "accept-edits") => "Auto-approves file edits",
            ("claude", "dontAsk") => "Denies actions that need approval",
            ("claude" | "agy", "plan") => "Plans without making changes",
            ("claude", "auto") => "Automatic permission approval",
            ("claude", "manual") => "Requests manual permission approvals",
            ("cursor", "skip" | "force") => "Allows commands without approval",
            ("muse", "untrusted") => "Asks before untrusted tool calls",
            ("muse", "skip") => "No approvals/sandbox. Trusts dir 1 run",
            _ => "Uses the agent's permission settings",
        }
        .into()
    }

    fn status(&self, columns: usize) -> Option<Text> {
        if let Some(error) = &self.error {
            return Some(Text::new(error).color_all(3));
        }
        self.note
            .clone()
            .or_else(|| self.cut_prompt(columns))
            .map(Text::new)
    }

    /// The size of a prompt that its one row cannot show.
    fn cut_prompt(&self, columns: usize) -> Option<String> {
        let field = self.dialog.form().field_by_id("prompt")?;
        let input = field.input()?;
        let text = input.get_text();
        let label = format!("{}: ", field.label().content());
        let width = columns.saturating_sub(if columns > 4 { 4 } else { 0 });
        let (shown, _, hidden) = viewport_window(&label, text, input.get_cursor_position(), width);
        let lines = text.lines().count();
        let characters = text.chars().count();
        let cut =
            lines > 1 || hidden > 0 || shown.chars().count() < label.chars().count() + characters;
        cut.then(|| {
            format!(
                "prompt: {}, {}",
                count(lines, "line"),
                count(characters, "char")
            )
        })
    }
}

fn enabled(configuration: &BTreeMap<String, String>, key: &str) -> bool {
    configuration.get(key).is_some_and(|value| value == "true")
}

fn new_dialog() -> Dialog {
    let select = |options: Vec<String>| Select::new(options).max_visible_options(6);
    let combo = |text: &str| Combo::empty().with_text(text).max_visible_options(6);
    let form = Form::new()
        .select("project", "Project", select(vec![CURRENT_DIRECTORY.into()]))
        .select("agent", "Agent", select(agents()))
        .field("model", "Model (optional)", TextInput::empty())
        .select("effort", "Reasoning effort", select(with_default(vec![])))
        .select(
            "permission_mode",
            "Approval mode",
            select(with_default(vec![])),
        )
        .field("prompt", "Prompt (optional)", TextInput::empty())
        .checkbox(
            "create_branch",
            "Create and switch branch",
            Checkbox::new(true),
        )
        .combo("base", "Base", combo(DEFAULT_BASE))
        .combo("branch", "Branch", combo(""))
        .checkbox("worktree", "Use worktree", Checkbox::new(true))
        .combo(
            "path",
            "Worktree directory (from repo root)",
            combo(WORKTREE_PREFIX),
        )
        .checkbox(
            "reuse",
            "Reuse existing branch or worktree",
            Checkbox::new(false),
        )
        .button("create", Button::new("Create agent"));
    dialog("New agent", form)
}

fn fork_dialog(agents: Vec<String>) -> Dialog {
    let form = Form::new()
        .select("agent", "Agent", Select::new(agents).max_visible_options(6))
        .button("fork", Button::new("Fork agent"));
    dialog("Fork agent", form)
}

fn dialog(title: &str, form: Form) -> Dialog {
    Dialog::new(Text::new(title).color_all(2), form)
        .help(Text::new(LIST_HELP))
        .status_row()
}

/// The kinds offered by the registered providers, as the form shows them.
fn agents() -> Vec<String> {
    offered().iter().map(|kind| capitalized(kind)).collect()
}

fn with_default(options: Vec<String>) -> Vec<String> {
    std::iter::once(AGENT_DEFAULT.to_owned())
        .chain(options)
        .collect()
}

fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default()
}

fn count(number: usize, noun: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{plural}")
}

/// A probe's output, unless Git reported a failure. Some hosts report no exit code.
fn listing(result: &CommandResult) -> Option<String> {
    matches!(result.exit_code, None | Some(0))
        .then(|| String::from_utf8_lossy(&result.stdout).into_owned())
}

fn worktree_paths(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The directories that hold linked worktrees, relative to the primary checkout when inside it.
fn worktree_directories(paths: &[String]) -> Vec<String> {
    let Some((primary, linked)) = paths.split_first() else {
        return vec![];
    };
    let mut found = vec![];
    for path in linked {
        let parent = match path.rsplit_once('/') {
            Some(("", _)) | None => "/",
            Some((parent, _)) => parent,
        };
        let directory = match parent.strip_prefix(primary.as_str()) {
            Some("") => continue,
            Some(inside) => inside.strip_prefix('/').unwrap_or(parent),
            None => parent,
        };
        if !found.iter().any(|known| known == directory) {
            found.push(directory.to_owned());
        }
    }
    found
}

/// The folder an agent works in, which can differ from its pane's.
fn folder(pane: &AgentPane) -> Option<&str> {
    pane.agent
        .as_ref()
        .and_then(|agent| agent.cwd.as_deref())
        .filter(|cwd| !cwd.is_empty())
        .or(pane.cwd.as_deref())
}

fn fork_note(pane: &AgentPane, kind: &str) -> String {
    let mut note = format!("forking {kind}");
    if let Some(cwd) = folder(pane) {
        let name = cwd.split('/').rfind(|part| !part.is_empty()).unwrap_or(cwd);
        if !name.is_empty() {
            note += &format!(" in {name}");
        }
    }
    if let Some(host) = &pane.host {
        note += &format!(" on {host}");
    }
    note
}

/// The caller's pane. A hidden pane is missing from the snapshot, so ask the host for it.
fn find_source(caller: &Caller, snapshot: &Snapshot, host: &mut Host<'_>) -> Option<AgentPane> {
    let listed = snapshot
        .panes
        .iter()
        .find(|pane| pane.pane_id == caller.id.get());
    if let Some(pane) = listed {
        return Some(pane.clone());
    }
    let pane = PluginCommand::GetPaneInfo(PaneId::Terminal(caller.id));
    match host.call(pane, |reply| match reply {
        TypedReply::PaneInfo(pane) => Some(pane),
        _ => None,
    }) {
        Ok(pane) => pane.map(|pane| agent_pane(&pane, None)),
        Err(error) => {
            host.log(&error.to_string());
            None
        },
    }
}

fn open_beside(
    caller: &Caller,
    kind: &str,
    command: CommandToRun,
    host: &mut Host<'_>,
) -> Result<TerminalId, Error> {
    // Cursor's executable is cursor-agent. Inference would record the executable as the kind.
    let marker = if kind == "cursor" { kind } else { "true" };
    let context = BTreeMap::from([
        (AGENT_PANE_CONTEXT.into(), marker.into()),
        ("agent_agent_host_cwd".into(), "true".into()),
        (
            "agent_source_pane".into(),
            PaneId::Terminal(caller.id).to_string(),
        ),
        ("agent_source_pane_ref".into(), caller.pane_ref.clone()),
    ]);
    host.call(
        PluginCommand::OpenCommandPaneNearPlugin(command, context),
        |reply| match reply {
            TypedReply::Launch(LaunchReply::NullableTerminal(pane)) => Some(pane),
            _ => None,
        },
    )?
    .ok_or_else(|| Error::Message("could not open a pane".into()))
}

/// What the host or planner said, without the SDK's own prefix.
fn user_text(error: Error) -> String {
    error.into_user().to_string().trim().to_owned()
}

fn subscribe<const N: usize>(events: [EventType; N]) -> PluginCommand {
    PluginCommand::Subscribe(events.into())
}

fn subscribe_to_agents(host: &mut Host<'_>) {
    send(
        host,
        PluginCommand::MessageToPlugin(MessageToPlugin::new("agent_subscribe")),
    );
}

fn notify(host: &mut Host<'_>, message: &str) {
    send(host, PluginCommand::Notify(message.into(), None, None));
}

/// Send a command, log a refusal, and report whether the host accepted it.
fn send(host: &mut Host<'_>, command: PluginCommand) -> bool {
    match host.command(command) {
        Ok(_) => true,
        Err(error) => {
            host.log(&error.to_string());
            false
        },
    }
}

#[cfg(test)]
#[path = "unit/new_agent.rs"]
mod tests;
