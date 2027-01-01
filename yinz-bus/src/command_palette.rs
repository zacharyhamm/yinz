//! Private host routing for native and Deno palettes. Guests cannot supply host requests.
use std::sync::{atomic::AtomicBool, Arc};
use std::{fs::File, path::PathBuf};
use yinz_types::agent::{control::AgentPlacement, AgentSettings};
use yinz_types::command_palette::{Command, Message, Scope};
use yinz_types::internal_ids::{ClientId, PluginId};

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Owner {
    pub plugin_id: PluginId,
    pub generation: u64,
    /// Shared instances serve every client; ordinary instances serve their owner only.
    pub client_id: Option<ClientId>,
}

#[derive(Clone, Debug)]
pub struct Delivery {
    pub owner: Owner,
    pub client: ClientId,
    pub message: Message,
    /// Invalidated synchronously by screen input, before debounce or executor delivery.
    pub active: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Debug)]
pub enum Instruction {
    AgentLabels {
        client: ClientId,
        opening: u64,
        revision: u64,
        labels: Result<std::collections::BTreeMap<String, AgentLabels>, String>,
    },
    AgentLabelsTick {
        client: ClientId,
        opening: u64,
    },
    UsageReply {
        client: ClientId,
        opening: u64,
        view: u64,
        usage: yinz_types::agent::control::ProviderUsage,
    },
    HistoryTick {
        client: ClientId,
        opening: u64,
        view: u64,
        generation: u64,
    },
    AgentReply {
        client: ClientId,
        opening: u64,
        step: u64,
        reply: Result<AgentReply, String>,
    },
    PromptLibraryLoaded {
        client: ClientId,
        opening: u64,
        view: u64,
        prompts: Result<Arc<[PromptRecord]>, String>,
    },
    PromptLibraryMatches {
        client: ClientId,
        opening: u64,
        view: u64,
        generation: u64,
        matches: Vec<usize>,
    },
    Command {
        owner: Owner,
        client: ClientId,
        unavailable: Arc<AtomicBool>,
        command: Command,
    },
    Dispose {
        plugin_id: PluginId,
        generation: u64,
    },
    Discover {
        client: ClientId,
        opening: u64,
        revision: u64,
    },
    Refresh {
        client: ClientId,
        scope: Scope,
    },
    /// Only the originating execution can retract its warning.
    ErrorResolved {
        client: ClientId,
        request: Arc<AtomicBool>,
        error: String,
    },
    Timeout {
        owner: Owner,
        client: ClientId,
        scope: Scope,
    },
    /// The session list has waited long enough for the plugin that provides it to register.
    LaunchTimeout {
        client: ClientId,
        opening: u64,
        revision: u64,
    },
}

/// Match the state displayed by both live lists, including OSC 7501 overrides.
pub fn waiting_for_answer(pane: &yinz_types::data::PaneInfo) -> bool {
    use yinz_types::agent::{AgentState, AgentWaitReason};
    use yinz_types::program_status::BlockedKind;

    let Some(agent) = &pane.process.agent else {
        return false;
    };
    let status = &pane.process.program_status;
    status.agent_state(agent.state) == AgentState::Waiting
        && match status.current.as_ref().and_then(|record| record.kind) {
            Some(kind) => kind == BlockedKind::Question,
            None => {
                agent.state == AgentState::Waiting
                    && agent.wait_reason == Some(AgentWaitReason::Question)
            },
        }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentLabels {
    pub project: String,
    pub branch: String,
    pub last_reply: Option<AgentReplyPreview>,
    pub last_prompt_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentReplyPreview {
    pub revision: u64,
    pub created_at_ms: Option<i64>,
    /// Literal single-line assistant text, at most 512 Unicode scalar values.
    pub text: String,
    /// The archived text exceeded the preview bound before terminal-width fitting.
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub struct AgentLabelsRequest {
    pub client: ClientId,
    pub opening: u64,
    pub revision: u64,
    pub sources: Vec<AgentLabelSource>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLabelSource {
    pub id: String,
    pub host: Option<String>,
    pub cwd: Option<String>,
    pub run: Option<AgentRunSource>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentRunSource {
    pub id: String,
    /// The recording server's host, independent of an agent's SSH target.
    pub host_id: yinz_types::internal_ids::HostId,
    pub session: yinz_types::internal_ids::SessionName,
    /// The local palette can also read history recorded before host attribution.
    pub include_legacy: bool,
}

/// One distinct prompt offered for reuse, newest use first in its list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptRecord {
    pub text: Arc<str>,
    pub description: String,
}

/// Native palette requests never cross the plugin wire boundary.
#[derive(Clone, Debug)]
pub struct AgentRequest {
    pub timezone: yinz_runtime::client_time::ClientTimeZone,
    pub client: ClientId,
    pub opening: u64,
    pub step: u64,
    pub source: yinz_types::data::PaneInfo,
    /// Captured when the palette opens, for duplicate and fork.
    pub terminal_source: Option<crate::os_input_output::TerminalSource>,
    pub action: AgentAction,
    pub values: Vec<String>,
    pub active: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub struct PromptPeer {
    pub socket: yinz_types::internal_ids::SessionName,
    pub instance: String,
    pub kind: String,
}

/// The provider and placement chosen before browsing projects and worktrees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSpawn {
    pub kind: String,
    pub placement: AgentPlacement,
}

impl AgentSpawn {
    pub fn automatic(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            placement: AgentPlacement::Automatic,
        }
    }
}

#[derive(Clone, Debug)]
pub enum AgentAction {
    Usage {
        provider: String,
    },
    PromptLibrary,
    Prompt {
        pane_id: yinz_types::pane_id::PaneId,
        session_id: Option<String>,
        peer: Option<PromptPeer>,
        submission_id: String,
    },
    History(HistoryAction),
    NewProject(AgentSpawn),
    /// Create a project, then offer what to open in it.
    CreateProject,
    /// Remember an existing folder without initializing or changing its contents.
    AdoptProject(Option<AgentSpawn>),
    OpenTerminal(SavedProject),
    Start {
        spawn: AgentSpawn,
        project: Option<String>,
    },
    Projects(AgentSpawn),
    Worktrees {
        spawn: AgentSpawn,
        project: AgentProject,
    },
    Checkout {
        spawn: AgentSpawn,
        project: AgentProject,
        path: Option<std::path::PathBuf>,
    },
    ProjectFolder {
        spawn: AgentSpawn,
        project: SavedProject,
    },
    LaunchOnHost(Box<HostLaunch>),
    Current(AgentSpawn),
    Duplicate {
        kind: Option<String>,
    },
    Fork,
}

/// A sandboxed caller can approve only the destination shown by the host.
/// Keep the submitted choices and open directories across the confirmation.
#[derive(Clone, Debug)]
pub struct HostLaunch {
    pub spawn: AgentSpawn,
    pub destination: HostDestination,
}

#[derive(Clone, Debug)]
pub enum HostDestination {
    Checkout {
        project: AgentProject,
        path: Option<PathBuf>,
        branch: Option<String>,
        directory: Arc<File>,
        git_directory: Arc<File>,
        destination: PathBuf,
    },
    Folder(SavedProject),
    NewProject {
        name: String,
        destination: PathBuf,
        resolved: PathBuf,
        parent: Arc<File>,
    },
}

#[derive(Clone, Debug)]
pub enum AgentProject {
    Registered(String),
    Saved(SavedProject),
    Repository(std::path::PathBuf),
}

#[derive(Clone, Debug)]
pub struct AgentChoice {
    pub label: String,
    pub description: String,
    pub action: AgentAction,
}

#[derive(Clone, Debug)]
pub enum AgentReply {
    Prompted(yinz_types::agent::control::AgentResponse),
    History(HistoryReply),
    Choices {
        title: String,
        choices: Vec<AgentChoice>,
    },
    Form {
        title: String,
        labels: Vec<String>,
        submit: String,
        action: AgentAction,
    },
    ConfirmHost {
        question: String,
        launch: Box<HostLaunch>,
    },
    Launched(yinz_types::agent::control::AgentResponse),
    /// A successful registration replaces the form with launch choices.
    ProjectSaved(SavedProject),
    OpenTerminal(SavedProject),
}

/// Keep the directory open while choices or launches can still refer to its inode.
#[derive(Clone, Debug)]
pub struct SavedProject {
    pub name: String,
    pub root: std::path::PathBuf,
    pub directory: Arc<std::fs::File>,
}

#[path = "palette_query.rs"]
pub mod query;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResumeScope {
    All,
    Worktrees,
    /// Exact location key, including the remote host when present.
    Directory(String),
}

#[derive(Clone, Debug)]
pub enum HistoryAction {
    Tools {
        id: String,
        range: yinz_types::agent::history::Range,
        before: Option<yinz_types::agent::history::Cursor>,
    },
    Conversation {
        id: String,
        worker: Option<String>,
        before: Option<yinz_types::agent::history::Cursor>,
        /// Inclusive revision delivery cursor; used with `before: None` for live refreshes.
        after_revision: Option<u64>,
    },
    Workers {
        id: String,
    },
    Hit {
        id: String,
        revision: u64,
    },
    Search(query::AgentQuery),
    ResumeSearch {
        scope: ResumeScope,
        query: query::AgentQuery,
    },
    Run {
        id: String,
        from: Option<u64>,
        query: String,
    },
    Event {
        id: String,
        revision: u64,
    },
    Resume {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum HistoryScope {
    Conversation(Option<String>),
    Tools(yinz_types::agent::history::Range),
    Search(String),
}

impl HistoryAction {
    /// Identity of a history view, independent of its current page cursor.
    pub fn scope(&self) -> Option<(&str, HistoryScope)> {
        match self {
            Self::Run { id, query, .. } => Some((
                id,
                if query.is_empty() {
                    HistoryScope::Conversation(None)
                } else {
                    HistoryScope::Search(query.clone())
                },
            )),
            Self::Conversation { id, worker, .. } => {
                Some((id, HistoryScope::Conversation(worker.clone())))
            },
            Self::Tools { id, range, .. } => Some((id, HistoryScope::Tools(range.clone()))),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HistoryRow {
    pub id: String,
    pub label: String,
    pub description: String,
    pub action: HistoryAction,
}

/// Archive table cells in addition to the row's title and preview.
#[derive(Clone, Debug)]
pub struct ArchiveColumns {
    pub provider: String,
    pub settings: AgentSettings,
    pub session: yinz_types::internal_ids::SessionName,
    pub outcome: String,
    pub age: String,
}

/// Identity from the archive read, independent of any live header overlay.
#[derive(Clone, Debug)]
pub struct RecordedConversation {
    pub run: String,
    pub host_id: yinz_types::internal_ids::HostId,
    pub session: yinz_types::internal_ids::SessionName,
    pub kind: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryHeader {
    pub recorded: Option<Box<RecordedConversation>>,
    /// The active refresh cursor stops before the live tail.
    pub pinned: bool,
    /// Whether the returned rows are run search hits.
    pub searching: bool,
    pub worker: Option<String>,
    /// The Yinz session owning a live peer pane, distinct from a provider conversation ID.
    pub peer_session: Option<String>,
    pub live: Option<yinz_types::data::PaneInfo>,
    pub settings: AgentSettings,
    pub branch: String,
    pub name: String,
    pub status: String,
    pub location: String,
    pub started: String,
    pub details: String,
    pub task: String,
    pub project: String,
    pub session_id: String,
    pub usage: Option<yinz_types::agent::control::ProviderUsage>,
}

impl HistoryHeader {
    pub fn session_usage(&self) -> Option<&yinz_types::agent::SessionUsage> {
        // Workers retain the root pane for Focus, but its usage belongs to the root.
        if self.worker.is_some() {
            return None;
        }
        self.live.as_ref()?.process.session_usage.as_ref()
    }

    pub fn settings(&self) -> &AgentSettings {
        self.live
            .as_ref()
            .map_or(&self.settings, |pane| &pane.process.agent_settings)
    }

    pub fn settings_text(&self, separator: &str) -> String {
        let settings = self.settings();
        let mut labels = Vec::new();
        if let Some(model) = &settings.model {
            labels.push(format!("Model: {model}"));
        }
        if let Some(effort) = &settings.effort {
            labels.push(format!("Effort: {effort}"));
        }
        labels.join(separator)
    }

    pub fn details_text(&self) -> String {
        let mut text = self.settings_text("\n");
        if !text.is_empty() && !self.details.is_empty() {
            text.push('\n');
        }
        text.push_str(&self.details);
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEvent {
    pub range: Option<yinz_types::agent::history::Range>,
    pub tool_calls: usize,
    pub revision: u64,
    pub kind: String,
    pub time: String,
    pub created_at_ms: Option<i64>,
    pub markdown: String,
    pub truncated: bool,
}

#[derive(Clone, Debug)]
pub enum HistoryReply {
    Run {
        header: HistoryHeader,
        /// Result records superseded by messages in this conversation page.
        suppressed_result_revisions: Vec<u64>,
        /// Replace cached activity intersecting these intervals before merging
        /// events. An interval with no event explicitly clears stale activity.
        activity_ranges: Vec<yinz_types::agent::history::Range>,
        events: Vec<HistoryEvent>,
        rows: Vec<HistoryRow>,
        status: String,
    },
    Reader {
        header: String,
        markdown: String,
        tool: String,
    },
    Rows {
        rows: Vec<HistoryRow>,
        /// Keyed by run ID. Worker and resume lists have no table.
        archive: std::collections::BTreeMap<String, ArchiveColumns>,
        status: String,
    },
}

#[cfg(test)]
#[path = "unit/history_scope.rs"]
mod history_scope_tests;
