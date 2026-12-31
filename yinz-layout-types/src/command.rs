//! Trigger a command
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use yinz_core::command::PaneTarget;
use yinz_core::geometry::Direction;
use yinz_core::internal_ids::ClientId;

#[derive(Debug, Clone)]
pub enum TerminalAction {
    OpenFile(OpenFilePayload),
    RunCommand(RunCommand),
}

impl TerminalAction {
    pub fn change_cwd(&mut self, new_cwd: PathBuf) {
        match self {
            TerminalAction::OpenFile(open_file_payload) => {
                open_file_payload.cwd = Some(new_cwd);
            },
            TerminalAction::RunCommand(run_command) => {
                run_command.cwd = Some(new_cwd);
            },
        }
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenFilePayload {
    pub path: PathBuf,
    pub line_number: Option<usize>,
    pub cwd: Option<PathBuf>,
    pub originating_plugin: Option<OriginatingPlugin>,
}

impl Default for OpenFilePayload {
    fn default() -> Self {
        OpenFilePayload {
            path: PathBuf::new(),
            line_number: None,
            cwd: None,
            originating_plugin: None,
        }
    }
}

impl OpenFilePayload {
    pub fn new(path: PathBuf, line_number: Option<usize>, cwd: Option<PathBuf>) -> Self {
        OpenFilePayload {
            path,
            line_number,
            cwd,
            originating_plugin: None,
        }
    }
    pub fn with_originating_plugin(mut self, originating_plugin: OriginatingPlugin) -> Self {
        self.originating_plugin = Some(originating_plugin);
        self
    }
}

/// Keep saved layouts and IPC compatible with the original flat AgentInfo record.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ResumableAgent {
    #[serde(flatten)]
    pub agent: yinz_agent_types::AgentInfo,
    #[serde(
        default,
        skip_serializing_if = "yinz_agent_types::AgentSettings::is_empty"
    )]
    pub launch_settings: yinz_agent_types::AgentSettings,
}

impl From<yinz_agent_types::AgentInfo> for Box<ResumableAgent> {
    fn from(agent: yinz_agent_types::AgentInfo) -> Self {
        Box::new(ResumableAgent {
            agent,
            launch_settings: Default::default(),
        })
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Deserialize, Default, Serialize, PartialEq, Eq)]
pub struct RunCommand {
    /// Conversation to restore when launching a saved agent pane.
    /// Boxed to keep saved metadata off the stack in recursive Action decoding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub resume_agent: Option<Box<ResumableAgent>>,
    /// Launch-time palette retained by the supervisor across adoption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub agent_theme: Option<yinz_agent_types::theme::AgentThemeLaunch>,
    #[serde(alias = "cmd")]
    pub command: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub hold_on_close: bool,
    #[serde(default)]
    pub hold_on_start: bool,
    #[serde(default)]
    pub originating_plugin: Option<OriginatingPlugin>,
    #[serde(default)]
    pub use_terminal_title: bool,
    /// The machine this command runs on. See `PaneTarget`.
    #[serde(default)]
    pub target: PaneTarget,
    /// Run the default login shell of the machine this pane runs on, and ignore
    /// `command`.
    ///
    /// Only meaningful with a remote `target`: which shell a user has, and
    /// where their home directory is, are facts about *that* machine, and the
    /// machine asking for the pane cannot know either. So nothing is resolved
    /// here — the broker on the far side reads its own passwd entry, exactly as
    /// sshd does for an interactive session. Shipping this side's `$SHELL`
    /// instead would name a path that need not even exist there.
    #[serde(default)]
    pub remote_default_shell: bool,
    /// Fail the launch when `cwd` is not an available directory, instead of starting in the
    /// directory inherited from the session. Applies to one launch; saved layouts drop it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_cwd: bool,
    /// Only for the initial local launch. The PTY host receives the descriptor separately.
    #[serde(skip)]
    pub project_directory: Option<ProjectDirectory>,
}

#[derive(Clone, Debug)]
pub struct ProjectDirectory(pub std::sync::Arc<std::fs::File>);

impl PartialEq for ProjectDirectory {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ProjectDirectory {}

impl std::fmt::Debug for RunCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Transient settings are not part of command diagnostics or layout snapshots.
        f.debug_struct("RunCommand")
            .field("agent_theme", &self.agent_theme)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("hold_on_close", &self.hold_on_close)
            .field("hold_on_start", &self.hold_on_start)
            .field("originating_plugin", &self.originating_plugin)
            .field("use_terminal_title", &self.use_terminal_title)
            .field("target", &self.target)
            .field("remote_default_shell", &self.remote_default_shell)
            .finish()
    }
}

impl std::fmt::Display for RunCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A pane whose shell is chosen on the far machine has no command to
        // print, and an empty string here would reach pane frames and client
        // listings as a blank. The host is the truthful thing to say about it
        // until that machine reports back the argv it actually started.
        if self.is_remote_default_shell() {
            // Named the way the held-pane banner reads it — "Waiting to run:
            // login shell on build-box" — rather than as a bare host.
            return write!(
                f,
                "login shell on {}",
                self.display_host().as_deref().unwrap_or_default()
            );
        }
        let mut command: String = self
            .command
            .as_path()
            .as_os_str()
            .to_string_lossy()
            .to_string();
        let mut args = self.args.iter().peekable();
        while let Some(arg) = args.next() {
            // Filter before joining: data-directory paths can contain spaces, and
            // a stringified command no longer has reliable argument boundaries.
            if arg == "--extension"
                && args
                    .peek()
                    .is_some_and(|value| yinz_agent_types::is_pi_extension_argument(value))
            {
                args.next();
                continue;
            }
            command.push(' ');
            command.push_str(arg);
        }
        write!(f, "{}", command)
    }
}

/// Intermediate representation
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Default, Serialize, PartialEq, Eq)]
pub struct RunCommandAction {
    /// Only a CLI shell request with an explicit directory sets this. An empty
    /// executable by itself is still an ordinary (invalid) command.
    #[serde(skip)]
    pub use_default_shell: bool,
    #[serde(rename = "cmd")]
    pub command: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub direction: Option<Direction>,
    #[serde(default)]
    pub hold_on_close: bool,
    #[serde(default)]
    pub hold_on_start: bool,
    #[serde(default)]
    pub originating_plugin: Option<OriginatingPlugin>,
    #[serde(default)]
    pub use_terminal_title: bool,
    /// See `RunCommand::target`.
    #[serde(default)]
    pub target: PaneTarget,
    /// See `RunCommand::remote_default_shell`.
    #[serde(default)]
    pub remote_default_shell: bool,
}

impl From<RunCommandAction> for RunCommand {
    fn from(action: RunCommandAction) -> Self {
        RunCommand {
            resume_agent: None,
            agent_theme: None,
            command: action.command,
            args: action.args,
            cwd: action.cwd,
            hold_on_close: action.hold_on_close,
            hold_on_start: action.hold_on_start,
            originating_plugin: action.originating_plugin,
            use_terminal_title: action.use_terminal_title,
            target: action.target,
            remote_default_shell: action.remote_default_shell,
            require_cwd: false,
            project_directory: None,
        }
    }
}

impl From<RunCommand> for RunCommandAction {
    fn from(run_command: RunCommand) -> Self {
        RunCommandAction {
            use_default_shell: false,
            command: run_command.command,
            args: run_command.args,
            cwd: run_command.cwd,
            direction: None,
            hold_on_close: run_command.hold_on_close,
            hold_on_start: run_command.hold_on_start,
            originating_plugin: run_command.originating_plugin,
            use_terminal_title: run_command.use_terminal_title,
            target: run_command.target,
            remote_default_shell: run_command.remote_default_shell,
        }
    }
}

impl RunCommandAction {
    pub fn new(mut command: Vec<String>) -> Self {
        if command.is_empty() {
            Default::default()
        } else {
            RunCommandAction {
                command: PathBuf::from(command.remove(0)),
                args: command,
                ..Default::default()
            }
        }
    }
    pub fn populate_originating_plugin(&mut self, originating_plugin: OriginatingPlugin) {
        self.originating_plugin = Some(originating_plugin);
    }
}

impl RunCommand {
    pub fn new(command: PathBuf) -> Self {
        RunCommand {
            command,
            ..Default::default()
        }
    }
    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }
    /// The predicate every consumer should use, rather than reading the flag.
    ///
    /// `remote_default_shell` without a host asks this machine to resolve a
    /// shell it was never told to resolve, and an empty command is how a
    /// mistyped command already arrives. Requiring both keeps such a pane on
    /// the ordinary `CommandNotFound` path instead of quietly logging the user
    /// in somewhere.
    pub fn is_remote_default_shell(&self) -> bool {
        self.remote_default_shell && self.target.is_remote()
    }
    /// `PaneTarget::display` of this command's target.
    pub fn display_host(&self) -> Option<String> {
        self.target.display()
    }
    /// The spawn has slow work to resolve first (an ssh connection, a VM to boot,
    /// a Bubblewrap environment's launch checks) and happens off the pty thread; a
    /// held pane waits for the user instead.
    pub fn defers_spawn(&self) -> bool {
        !self.target.is_local() && !self.hold_on_start
    }
    /// A start failure is shown in the pane rather than closing it: always for
    /// a remote target, whose connection failures the user has to read, and otherwise only when asked.
    pub fn shows_start_failure(&self) -> bool {
        self.hold_on_close || !self.target.is_local()
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OriginatingPlugin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub generation: Option<u64>,
    pub plugin_id: yinz_core::internal_ids::PluginId,
    pub client_id: ClientId,
    pub context: std::collections::BTreeMap<String, String>,
}

impl OriginatingPlugin {
    pub fn new(
        plugin_id: yinz_core::internal_ids::PluginId,
        client_id: ClientId,
        context: std::collections::BTreeMap<String, String>,
    ) -> Self {
        OriginatingPlugin {
            generation: None,
            plugin_id,
            client_id,
            context,
        }
    }
}

#[cfg(test)]
#[path = "unit/command_tests.rs"]
mod tests;
