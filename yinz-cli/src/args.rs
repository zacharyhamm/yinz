use crate::options::CliOptions;
use crate::setup::Setup;
use clap::builder::styling::{AnsiColor, Color, Style, Styles};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::PathBuf;
use yinz_types::geometry::{Direction, Resize};
use yinz_types::input::native_terminal::QuicKeepAlive;
use yinz_types::input::options::Options;
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::keys::KeyWithModifier;
use {
    yinz_runtime::consts::YINZ_CONFIG_DIR_ENV, yinz_runtime::consts::YINZ_CONFIG_FILE_ENV,
    yinz_types::input::layout::PluginUserConfiguration, yinz_types::input::options::PaneFrameStyle,
};
use {yinz_types::data::InputMode, yinz_types::data::UnblockCondition};

const SKIP_PLUGIN_CACHE_HELP: &str = "Compatibility no-op. Rebuild and restage external plugins or use the manifest build command. Rebuild Yinz for builtins.";

const fn ansi(color: AnsiColor) -> Style {
    Style::new().fg_color(Some(Color::Ansi(color)))
}

const CLI_STYLES: Styles = Styles::styled()
    .header(ansi(AnsiColor::Yellow))
    .usage(ansi(AnsiColor::Yellow))
    .literal(ansi(AnsiColor::Green))
    .placeholder(Style::new())
    .error(ansi(AnsiColor::Red))
    .valid(ansi(AnsiColor::Green))
    .invalid(ansi(AnsiColor::Yellow));

/// Reject invalid session names and sockets that would exceed `sockaddr_un.sun_path` under `paths`'
/// socket dir. Checked once the process has resolved its paths, since argument parsing runs
/// before any path is known.
pub fn validate_session_socket(
    name: &str,
    paths: &yinz_runtime::RuntimePaths,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        yinz_runtime::session_socket::validate_session_name(name)?;
        let limit = paths.max_session_name_bytes();
        if name.len() > limit {
            let dir = paths.socket_dir().display();
            return Err(if limit == 0 {
                format!("Socket directory {dir} leaves no room for a session name. Use a shorter YINZ_SOCKET_DIR.")
            } else {
                format!("Session name must be at most {limit} bytes in socket directory {dir}.")
            });
        };
    };

    Ok(())
}

#[derive(Parser, Default, Debug, Clone, Serialize, Deserialize)]
#[clap(
    version,
    name = "yinz",
    about = "A terminal workspace with batteries included",
    styles = CLI_STYLES,
    args_override_self = true
)]
pub struct CliArgs {
    /// Maximum panes on screen, caution: opening more panes will close old ones
    #[clap(long, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    pub max_panes: Option<usize>,

    /// Change where yinz looks for plugins
    #[clap(long, value_parser, overrides_with = "data_dir")]
    pub data_dir: Option<PathBuf>,

    /// Run server listening at the specified socket path
    #[clap(long, value_parser, hide = true, overrides_with = "server")]
    pub server: Option<PathBuf>,

    /// Internal: operation whose replacement client is reconnecting.
    #[clap(long, hide = true)]
    #[serde(default)]
    pub update_resume: Option<String>,
    #[clap(long, hide = true)]
    #[serde(default)]
    pub update_source_client: Option<u32>,

    /// Internal: original client terminal settings, before raw mode (JSON or null).
    #[clap(long, hide = true, requires = "server")]
    pub server_termios: Option<String>,

    /// Private selection made by the explicitly named local native opener.
    #[clap(long, hide = true, requires = "server", value_parser = parse_named_startup)]
    pub named_native_startup: Option<yinz_runtime::session_checkpoint::NamedStartup>,

    /// Internal: run as a pane's pty supervisor, reading its control channel from
    /// fd 3. Spawned by the server, never by a user. The value is a
    /// `<session>/<pane>` label that only exists to make `ps` readable.
    #[clap(long, value_parser, hide = true, overrides_with = "pty_host")]
    pub pty_host: Option<String>,

    /// Specify name of a new session
    #[clap(long, short, overrides_with = "session")]
    pub session: Option<String>,

    /// Name of a predefined layout inside the layout directory or the path to a layout file
    /// if inside a session (or using the --session flag) will be added to the session as a new tab
    /// or tabs, otherwise will start a new session
    #[clap(short, long, value_parser, overrides_with = "layout")]
    pub layout: Option<PathBuf>,

    /// Raw KDL layout string to use directly (instead of a file path)
    /// if inside a session (or using the --session flag) will be added to the session as a new tab
    /// or tabs, otherwise will start a new session
    #[clap(long, value_parser, conflicts_with_all = &["layout", "new_session_with_layout"])]
    pub layout_string: Option<String>,

    /// Name of a predefined layout inside the layout directory or the path to a layout file
    /// Will always start a new session, even if inside an existing session
    #[clap(short, long, value_parser, overrides_with = "new_session_with_layout")]
    pub new_session_with_layout: Option<PathBuf>,

    /// Change where yinz looks for the configuration file
    #[clap(short, long, overrides_with = "config", env = YINZ_CONFIG_FILE_ENV, value_parser)]
    pub config: Option<PathBuf>,

    /// Change where yinz looks for the configuration directory
    #[clap(long, overrides_with = "config_dir", env = YINZ_CONFIG_DIR_ENV, value_parser)]
    pub config_dir: Option<PathBuf>,

    /// Operate on sessions on this host or SSH config alias through OpenSSH.
    /// Without a subcommand, start a new session and attach to it.
    /// The remote host names the session unless --session names it; a name that is already
    /// taken there, running or resurrectable, is refused. Configure the session on the remote host.
    #[clap(long, global = true, value_name = "HOST", overrides_with = "remote")]
    pub remote: Option<String>,

    #[clap(subcommand)]
    pub command: Option<Command>,

    /// Specify emitting additional debug information
    #[clap(short, long, value_parser)]
    pub debug: bool,
}

impl CliArgs {
    pub fn is_setup_clean(&self) -> bool {
        matches!(&self.command, Some(Command::Setup(setup)) if setup.clean)
    }
    pub fn options(&self) -> Option<Options> {
        let raw = match self.command.as_ref()? {
            Command::Options(options) => options.as_ref(),
            Command::Sessions(Sessions::Attach { options, .. }) => {
                let SessionCommand::Options(raw) = options.as_deref()?;
                raw
            },
            Command::Terminal(args) => args.session_options()?,
            _ => return None,
        };
        Some(raw.clone().into())
    }

    /// Drop the layout that this command names. It is for the session that the command starts,
    /// not for those the same client opens later. Returns whether there was one.
    pub fn forget_start_layout(&mut self) -> bool {
        let file = self.layout.take();
        let text = self.layout_string.take();
        let new_session = self.new_session_with_layout.take();
        file.is_some() || text.is_some() || new_session.is_some()
    }

    /// Parse process arguments, preserving the positional session named `options`.
    pub fn try_parse_invocation(
        argv: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Result<Self, clap::Error> {
        use clap::error::{ContextKind, ContextValue, ErrorKind};

        let argv: Vec<_> = argv.into_iter().map(Into::into).collect();
        let mut parsed = Self::try_parse_from(&argv);
        let ambiguous_child = |args: &Self| {
            matches!(&args.command, Some(Command::Terminal(terminal))
                if terminal.session_name.is_none() && terminal.session_options() == Some(&CliOptions::default()))
        };
        match &mut parsed {
            Ok(args) if ambiguous_child(args) => {},
            Err(error)
                if error.kind() == ErrorKind::UnknownArgument
                    && argv.iter().any(|arg| arg == "terminal")
                    && argv.iter().any(|arg| arg == "options") =>
            {
                // Allow the misplaced flag in this diagnostic parse so Clap can
                // still see a global --remote that follows it. The original
                // parse determines whether the invocation is valid.
                let diagnostic = Self::command();
                let root_flags: Vec<_> = diagnostic
                    .get_arguments()
                    .filter(|arg| matches!(arg.get_id().as_str(), "layout" | "session"))
                    .cloned()
                    .collect();
                let partial = diagnostic
                    .mut_subcommand("terminal", |terminal| {
                        let create = terminal
                            .get_arguments()
                            .find(|arg| arg.get_id() == "create")
                            .cloned();
                        // Leave help to the real parser for the selected grammar.
                        terminal.mut_subcommand("options", |options| {
                            options
                                .disable_help_flag(true)
                                .args(root_flags)
                                .args(create)
                        })
                    })
                    .ignore_errors(true)
                    .try_get_matches_from(&argv)
                    .and_then(|mut matches| Self::from_arg_matches_mut(&mut matches));
                let Ok(args) = partial else { return parsed };
                if let Some(Command::Terminal(terminal)) = &args.command
                    && terminal.session_options().is_some()
                    && let Some(ContextValue::String(flag)) = error.get(ContextKind::InvalidArg)
                    && let Some(hint) = terminal.misplaced_option_hint(flag, args.remote.is_some())
                {
                    error.remove(ContextKind::SuggestedArg);
                    error.remove(ContextKind::Usage);
                    error.insert(
                        ContextKind::Suggested,
                        ContextValue::StyledStrs(vec![hint.into()]),
                    );
                }
                if !ambiguous_child(&args) {
                    return parsed;
                }
            },
            _ => return parsed,
        }
        let literal = Self::command().mut_subcommand("terminal", |terminal| {
            clap::Command::new("terminal")
                .override_usage(TERMINAL_USAGE)
                .args(terminal.get_arguments().cloned())
        });
        match literal.try_get_matches_from(&argv) {
            Ok(mut matches) => Self::from_arg_matches_mut(&mut matches),
            // Display the complete parent help, including its subcommands,
            // inherited flag descriptions and examples.
            Err(error) if error.kind() == ErrorKind::DisplayHelp => {
                Self::try_parse_from([argv[0].as_os_str(), "terminal".as_ref(), "--help".as_ref()])
            },
            // If neither grammar recognizes the flag, retain the original
            // child diagnostic. Otherwise the positional parser got farther.
            Err(error)
                if error.kind() == ErrorKind::UnknownArgument
                    && parsed.as_ref().is_err_and(|child| {
                        child.get(ContextKind::InvalidArg) == error.get(ContextKind::InvalidArg)
                    }) =>
            {
                parsed
            },
            Err(error) => Err(error),
        }
    }
}

/// Manage executable builtins, and manifest plugins.
#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Plugins {
    /// Install configured repository plugins; omit aliases to select all.
    Install { aliases: Vec<String> },
    /// Update installed branches; tags and commits stay pinned. Reload explicitly to use updates.
    Update { aliases: Vec<String> },
    /// Show repository revisions or inspect builtin tags, aliases, URLs, and session IDs.
    /// Omit targets to show all configured repository revisions without fetching.
    Status { aliases: Vec<String> },
    /// Read bundled plugin documentation without a source checkout.
    Docs {
        /// index, guide (manifests and Rust clock), runners, sdk (Rust), protocol, schema (raw JSON Schema), testing or repositories.
        #[clap(default_value = "index")]
        section: String,
    },
    /// List registered builtins and managed sources, or inspect session plugins with --running.
    List {
        #[clap(long)]
        running: bool,
        #[clap(long, requires = "running")]
        json: bool,
    },
    /// Call a command that a running plugin registered, and print its reply.
    /// `plugins list --running --json` shows the commands. Waits up to 30 seconds.
    /// Put `--` before a payload that starts with a hyphen.
    Call {
        name: String,
        payload: Option<String>,
    },
    /// Print the session's effective keybindings as JSON, with the plugin that bound each key.
    /// A null plugin means that the configuration bound it. The bindings are those of the last
    /// active client. The command palette, key interception and key passthrough can still take
    /// a key first.
    Keys {
        /// Show only this key, in every mode. Quote a key that has a modifier, such as "Ctrl y".
        #[clap(value_parser = crate::actions::keys::parse_key)]
        key: Option<KeyWithModifier>,
    },
    /// Start a plugin in the background, reusing an existing identity without changing focus.
    Start {
        name: String,
        /// Select the exact configuration as a JSON object of string values.
        #[clap(long)]
        configuration_json: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Stop all client copies of a plugin identity and remove its registrations.
    Stop {
        name: String,
        /// Select the exact configuration as a JSON object of string values.
        #[clap(long)]
        configuration_json: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Check SDK registration by builtin tag, alias, or yinz: URL.
    /// Check plugin.kdl by managed name, alias, absolute path, ./path, ../path,
    /// file: URL, or --file.
    /// Manifest checks never build and only launch code with --handshake.
    Check {
        /// Launch the manifest runner through Describe under the startup deadline, stopping before Load.
        #[clap(long)]
        handshake: bool,
        name: Option<String>,
        #[clap(short, long, value_parser, conflicts_with = "name")]
        file: Option<PathBuf>,
        #[clap(long)]
        json: bool,
    },
    /// Reload an existing identity in place. Missing plugins require `plugins start`.
    /// Accepts a builtin tag, managed name, alias, path, URL or plugin_N.
    Reload {
        name: String,
        /// Compatibility spelling. All reloads preserve existing placement.
        #[clap(long)]
        headless: bool,
        /// Select the exact configuration as a JSON object of string values.
        #[clap(long)]
        configuration_json: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Report runtime status and historical logs by name, alias, path, URL or plugin_N.
    Log {
        name: String,
        #[clap(short, long, default_value = "50")]
        lines: usize,
        /// Select the exact configuration as a JSON object of string values.
        #[clap(long)]
        configuration_json: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Where plugins are written and read from.
    Dir,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Data {
    /// Discover shared and private entities and their schema owners.
    Catalog {
        #[clap(long)]
        namespace: Option<String>,
    },
    /// Fetch a page using existing FetchRequest JSON.
    Fetch {
        #[clap(long)]
        namespace: String,
        #[clap(long)]
        file: PathBuf,
    },
    /// Count matching rows using existing FetchRequest JSON.
    Count {
        #[clap(long)]
        namespace: String,
        #[clap(long)]
        file: PathBuf,
    },
    /// Apply a Mutation JSON array atomically. Replacements require revision guards.
    Apply {
        #[clap(long)]
        namespace: String,
        #[clap(long)]
        file: PathBuf,
    },
    /// Index an agent archive that is too large for sessions to index. Close other sessions first.
    ///
    /// Works on this machine's data directory, without a session. Sessions index the archive in the
    /// background, unless that would block shared data for too long. Then they log that they gave
    /// up, and conversations stay slower to open. This command has no time limit. While it writes
    /// the index, changes that other sessions make to shared data fail after 5 seconds.
    /// Interrupting it leaves the archive as it was.
    IndexArchive,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Skills {
    List,
    Show {
        name: String,
    },
    /// Install bundled skills into agents' skills directories.
    Install {
        names: Vec<String>,
        #[clap(long, value_name = "AGENT_OR_PLUGIN", help = SKILL_AGENT_HELP)]
        agent: Option<String>,
        /// Install directly into this skills directory instead of the agent's own.
        #[clap(long)]
        dest: Option<PathBuf>,
        #[clap(long)]
        dry_run: bool,
        #[clap(long)]
        force: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
pub enum HookAgent {
    Claude,
    Codex,
    Muse,
    Agy,
    Pi,
    All,
}

const SKILL_AGENT_HELP: &str = "Install for one agent: claude, codex, muse, agy, pi, \
    or the path to a plugin.kdl or plugin directory whose agent provider declares a skills \
    directory. The default (all) covers only built-in agents. --dest overrides the directory.";

const HOOK_AGENT_HELP: &str = "Choose a built-in agent by name. \
    The user-level default (all) covers only built-in hook targets. \
    For custom providers, pass the same source path to install, status and uninstall \
    (plugin.kdl or plugin directory).";

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Hooks {
    /// Write hook scripts and add them to the agents' settings.
    ///
    /// Idempotent: running it again rewrites the script and replaces the entries it
    /// put there before, leaving everything else in the file alone.
    Install {
        #[clap(long, value_name = "AGENT_OR_PLUGIN", help = format!("{HOOK_AGENT_HELP} Project operations default to Claude."))]
        agent: Option<String>,
        /// Install into this project's `.claude/settings.local.json` (not committed)
        /// instead of `~/.claude/settings.json`.
        ///
        /// Claude Code merges hooks across both rather than one overriding the
        /// other, so an install in each fires every hook twice. An older install in
        /// the project's committed `settings.json` is moved out.
        #[clap(long)]
        project: bool,
        /// The project folder to install for, instead of the current one. Implies
        /// `--project`.
        #[clap(long, value_name = "DIR")]
        project_dir: Option<PathBuf>,
        /// Print what would be written, and write nothing.
        #[clap(long)]
        dry_run: bool,
    },
    /// Remove the hook entries. Without `--project`, also remove the script that
    /// every project install shares.
    Uninstall {
        #[clap(long, value_name = "AGENT_OR_PLUGIN", help = format!("{HOOK_AGENT_HELP} Project operations default to Claude."))]
        agent: Option<String>,
        /// Uninstall from this project's `.claude/settings.local.json` (and its
        /// committed `settings.json`, if an older install is still in it).
        #[clap(long)]
        project: bool,
        /// The project folder to uninstall from, instead of the current one. Implies
        /// `--project`.
        #[clap(long, value_name = "DIR")]
        project_dir: Option<PathBuf>,
    },
    /// Say what is wired up, and what would stop it working.
    Status {
        #[clap(long, value_name = "AGENT_OR_PLUGIN", help = format!("{HOOK_AGENT_HELP} Project operations default to Claude."))]
        agent: Option<String>,
        /// Inspect Claude or Antigravity project hooks in this folder alongside user hooks.
        #[clap(long, value_name = "DIR")]
        project_dir: Option<PathBuf>,
    },
}

/// Unix-only, because `yinz_server::pty_host` is: an ungated variant would
/// still parse elsewhere, find no handler in `main`, fall past the whole
/// dispatch chain and quietly start a normal session instead.
#[cfg(unix)]
#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum PtyHosts {
    /// List the pane supervisors that are currently running.
    List {
        /// Print a JSON array instead of a table.
        #[clap(long)]
        json: bool,
        /// List panes held by the yinz broker on another machine instead of
        /// supervisors on this one.
        ///
        /// A remote pane's supervisor is on that machine, so it leaves nothing
        /// here to enumerate — the broker holding it is the only thing that can
        /// say what survived.
        #[clap(long)]
        host: Option<String>,
    },
    /// Terminate one supervisor and the process it is running.
    Kill {
        /// Supervisor ID from `yinz pty-host list`. A unique prefix is enough.
        host_id: String,
    },
    /// Terminate every supervisor, and every process they are running.
    KillAll,
    /// Adopt a surviving pane into a session, putting it back on screen.
    ///
    /// The counterpart to `list`: what to do about a supervisor that outlived the
    /// server that started it.
    Adopt {
        /// Supervisor ID from `yinz pty-host list`. A unique prefix is enough.
        ///
        /// With `--host`, this is a pane token from
        /// `yinz pty-host list --host <machine>` instead, and must be given in
        /// full: a token means something only to the broker that issued it, and
        /// this side has nothing to match a prefix against.
        host_id: String,
        /// Adopt a pane held by the yinz broker on this machine, rather than a
        /// supervisor on the local one.
        ///
        /// If a session is still attached to the pane, the broker first asks
        /// whether that session is there, which can take 15 seconds, or a few
        /// minutes if output is stuck on its link. The pane is adopted if there
        /// is no answer.
        #[clap(long)]
        host: Option<String>,
        /// Session to adopt the pane into. Defaults to the current session.
        #[clap(long, short)]
        session: Option<String>,
        /// Land the pane in the session's focused tab instead of a new tab.
        #[clap(long, conflicts_with = "floating")]
        focused_tab: bool,
        /// Land the pane floating in the session's focused tab.
        #[clap(long, conflicts_with = "focused_tab")]
        floating: bool,
    },
}

/// Native terminal help for the global --remote flag.
const TERMINAL_REMOTE_HELP: &str = "Open the window on a session on this SSH host or ssh_config \
     alias through OpenSSH. Attach to SESSION_NAME, create it there with --create, or without a \
     name attach to the host's only running session, choose among several, or create one if empty. Configure the session on the remote host.";

const TERMINAL_USAGE: &str = "yinz terminal [OPTIONS] [SESSION_NAME] [options [SESSION_OPTIONS]...]\n       yinz terminal [OPTIONS] -- SESSION_NAME\n       yinz terminal --index <N> [OPTIONS] [options <SESSION_OPTION>...]";

const TERMINAL_CREATE_EXAMPLE: &str = "yinz terminal --create demo options --pane-frames false";

fn native_options_help(cmd: clap::Command) -> clap::Command {
    cmd.about("Override configuration for a local native session")
        .override_usage("yinz terminal [OPTIONS] [SESSION_NAME] options [SESSION_OPTIONS]...")
        .before_help(
            "Select the session with the positional SESSION_NAME or the root --session flag.",
        )
        .after_help(format!(
            "Create a named session with overrides:\n  {TERMINAL_CREATE_EXAMPLE}"
        ))
        .mut_arg("session_name", |arg| {
            arg.help("Set session_name in the session configuration")
        })
        .mut_arg("attach_to_session", |arg| {
            arg.help("Set attach_to_session in the session configuration")
        })
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Command {
    /// Open a native GPU terminal window.
    #[command(
        disable_help_subcommand = true,
        override_usage = TERMINAL_USAGE,
        after_help = "Examples:\n  yinz terminal --create demo options --pane-frames false\n  yinz terminal demo options --help\n  yinz terminal --create -- options          Create the literal session named options\n  yinz --session=options terminal --create options --pane-frames false\n  yinz terminal --remote HOST NAME           Attach to session NAME on HOST over SSH\n  yinz terminal --remote HOST NAME --create  Create NAME on HOST if it does not exist\n  yinz terminal --remote HOST                Choose, attach or create on HOST\n\nHOST is an ssh_config alias or user@host, reached with key or agent authentication.",
        // The global --remote help describes `yinz --remote`; describe this command's use.
        defer = |cmd| cmd.mut_args(|arg| if arg.get_id() == "remote" {
            arg.help(TERMINAL_REMOTE_HELP).long_help(None)
        } else {
            arg
        }).mut_subcommand("options", native_options_help)
    )]
    Terminal(TerminalArgs),
    /// Start a Wayland app that a yinz terminal window on this machine draws in this pane (Linux)
    ///
    /// The app gets the keys of the pane, Ctrl+c included. Until a window has drawn the app, Ctrl+c
    /// asks it to close. Closing the pane always does.
    #[clap(override_usage = "yinz open <COMMAND> [ARGS]...")]
    Open {
        /// The app to start, and its arguments. Options for yinz go before it
        // One value, so that everything after the app's name belongs to the app, `--` included.
        #[clap(required = true, trailing_var_arg = true, value_name = "COMMAND")]
        command: Vec<OsString>,
    },
    /// Install the latest stable GitHub release into the current installation.
    Update {
        /// Include prereleases when selecting the highest published SemVer release.
        #[clap(long, conflicts_with_all = ["recover", "resume_client", "client", "session"])]
        #[serde(default)]
        prerelease: bool,
        /// Recover this installation, or resume the recorded update for --session on its server host.
        #[clap(long, group = "update_recovery", conflicts_with_all = ["prerelease", "resume_client", "client"])]
        #[serde(default)]
        recover: bool,
        /// Retry replacement of this original client in an interrupted session update.
        #[clap(long, group = "update_recovery", requires_all = ["client", "session"], value_parser = clap::value_parser!(u32).range(1..))]
        resume_client: Option<u32>,
        /// Current attached client to replace, from `yinz action list-clients`.
        #[clap(long, requires_all = ["resume_client", "session"], value_parser = clap::value_parser!(u32).range(1..))]
        client: Option<u32>,
        /// Accept session update OPERATION in this installation. Only for a command that
        /// `update --recover --session` printed on the server host.
        #[clap(long, value_name = "OPERATION", requires = "recover", conflicts_with_all = ["rolled_back", "session"])]
        #[serde(default)]
        committed: Option<String>,
        /// Undo session update OPERATION in this installation. Only for a command that
        /// `update --recover --session` printed on the server host.
        #[clap(
            long,
            value_name = "OPERATION",
            requires = "recover",
            conflicts_with = "session"
        )]
        #[serde(default)]
        rolled_back: Option<String>,
        /// Session whose update is being recovered; run this on its server host.
        #[clap(long, requires = "update_recovery")]
        session: Option<String>,
    },
    /// Internal versioned remote CLI administration.
    #[clap(hide = true)]
    RemoteCommand { request: String },
    /// Internal read-only SSH session discovery.
    #[clap(hide = true)]
    RemoteSessions {
        /// JSON array of exact session names, including saved sessions.
        #[clap(long, conflicts_with_all = ["recovery", "dismiss_recovery"])]
        check_names: Option<String>,
        #[clap(long)]
        recovery: bool,
        #[clap(long)]
        dismiss_recovery: Option<String>,
        #[clap(long)]
        client_version: String,
        #[clap(long)]
        contract_version: usize,
        /// Clients that predate bootstrap versioning omit it, and get a mismatch error.
        #[clap(long, default_value_t = 0)]
        bootstrap_version: usize,
    },
    /// Internal SSH session bootstrap.
    #[clap(hide = true)]
    RemoteSession {
        #[clap(long)]
        client_version: String,
        #[clap(long)]
        contract_version: usize,
        /// Clients that predate bootstrap versioning omit it, and get a mismatch error.
        #[clap(long, default_value_t = 0)]
        bootstrap_version: usize,
        #[clap(long)]
        create: bool,
        /// Create a new session, refusing a name that is taken; the remote names it when no
        /// name is given.
        #[clap(long, conflicts_with = "create")]
        new: bool,
        #[clap(long, hide = true)]
        configuration_options: Option<String>,
        /// The part of `configuration_options` that the client's command line gave.
        #[clap(long, hide = true)]
        command_line_options: Option<String>,
        #[clap(long, hide = true)]
        client_termios: Option<String>,
        #[clap(long, hide = true)]
        terminal_window_size: Option<String>,
        #[clap(required_unless_present = "new")]
        session_name: Option<String>,
    },
    /// Internal QUIC relay to one session, started over SSH.
    ///
    /// Prints where the relay listens, then holds it until stdin says `keep`. Input that ends
    /// without that ends the relay.
    #[clap(hide = true)]
    RemoteRelay {
        #[clap(long)]
        client_version: String,
        #[clap(long)]
        contract_version: usize,
        #[clap(long)]
        bootstrap_version: usize,
        /// The only client certificate the relay accepts. Parsed after the version check, so that a
        /// future format is reported as a mismatch.
        #[clap(long)]
        client_fingerprint: String,
        /// Older clients omit this and expect the original cadence.
        #[clap(long, default_value = "500")]
        keep_alive_ms: QuicKeepAlive,
        /// Set by the command when it starts itself again as the relay process.
        #[clap(long, hide = true)]
        detached: bool,
        session_name: String,
    },
    /// Internal local end of a QUIC tunnel: connects to a relay and serves a private socket.
    ///
    /// The first line of stdin is the client's identity. The tunnel ends when stdin does.
    #[clap(hide = true)]
    RemoteTunnel {
        /// Address and UDP port of the relay; host names are not resolved.
        #[clap(long, value_name = "IP:PORT")]
        relay: std::net::SocketAddr,
        /// SHA-256 digest of the relay's certificate, as 64 hex digits.
        #[clap(long, value_name = "HEX")]
        relay_fingerprint: String,
        /// Match the relay even when launched by an older client.
        #[clap(long, default_value = "500")]
        keep_alive_ms: QuicKeepAlive,
        /// Absolute path of the Unix socket to create. It must not exist yet.
        #[clap(long, value_name = "PATH")]
        socket: PathBuf,
    },
    /// Prepare a persistent project Bubblewrap environment (Linux).
    #[clap(subcommand)]
    Bubblewrap(Bubblewrap),
    /// Find, launch and control agents in explicit terminal panes.
    // Running servers from before the rename still launch `yinz hocus codex`.
    #[clap(subcommand, alias = "hocus")]
    Agent(Agent),

    /// Inspect and install portable coding-agent skills.
    #[clap(subcommand)]
    Skills(Skills),
    /// Query and atomically update the selected session's plugin data.
    #[clap(subcommand)]
    Data(Data),

    /// Change the behaviour of yinz
    #[clap(name = "options", value_parser)]
    Options(Box<CliOptions>),

    /// Setup yinz and check its configuration
    #[clap(name = "setup", value_parser)]
    Setup(Setup),

    /// Send actions to a specific session
    #[clap(visible_alias = "ac")]
    #[clap(subcommand)]
    Action(Box<CliAction>),

    /// Explore existing yinz sessions
    #[clap(flatten)]
    Sessions(Sessions),

    /// Subscribe to pane render updates (viewport and scrollback)
    #[clap(override_usage(
        "yinz [--session <OTHER SESSION NAME>] subscribe [OPTIONS] --pane-id..."
    ))]
    Subscribe(SubscribeCli),

    /// Stream the session's state events as JSON lines: what plugins see as PaneUpdate,
    /// TabUpdate, CommandPaneExited, CwdChanged and the rest. One object per line,
    /// `{"event": <type>, "payload": <the event>}`, until the session ends.
    #[clap(override_usage("yinz [--session <OTHER SESSION NAME>] events [--type <EVENT>]..."))]
    Events(EventsCli),

    /// Manage builtins and plugin.kdl manifests.
    #[clap(subcommand)]
    Plugins(Plugins),

    /// Install, inspect or remove coding-agent hooks.
    #[clap(subcommand)]
    Hooks(Hooks),

    /// Inspect the local mobile web setup.
    #[clap(subcommand)]
    Web(Web),

    /// Set or clear the local web password and revoke web sessions.
    SetPassword {
        /// Read one password line from stdin (at most 1024 bytes).
        #[clap(long, conflicts_with_all = ["clear", "revoke_sessions"])]
        password_stdin: bool,
        /// Remove the password and sessions; close enabled web listeners.
        #[clap(long, conflicts_with = "revoke_sessions")]
        clear: bool,
        /// Keep the password and invalidate all web sessions.
        #[clap(long)]
        revoke_sessions: bool,
    },

    /// Inspect and clean up detached pane supervisors. Panes outlive a server
    /// that was killed rather than shut down, and this is how you find them.
    #[cfg(unix)]
    #[clap(subcommand, name = "pty-host")]
    PtyHosts(PtyHosts),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Subcommand)]
pub enum Web {
    /// Show configured policy, active listeners, browser sessions and Tailscale diagnostics.
    Status {
        /// HTTPS port for the suggested tailscale serve command (default: config hint or 7443).
        #[clap(long, value_parser = clap::value_parser!(u16).range(1..))]
        https_port: Option<u16>,
    },
}

/// A terminal pane named the way `action` documents it: `terminal_7`, or `7` for short.
/// Plugin panes are refused, because no agent runs in one.
pub(crate) fn parse_terminal_pane_number(value: &str) -> Result<u32, String> {
    match value.parse() {
        Ok(yinz_types::pane_id::PaneId::Terminal(id)) => Ok(id.get()),
        Ok(yinz_types::pane_id::PaneId::Plugin(_)) => Err(
            "expected a terminal pane ID, such as terminal_7 or 7; plugin panes do not run agents"
                .to_owned(),
        ),
        Err(error) => Err(format!(
            "invalid terminal pane ID {value:?} (expected terminal_7 or 7): {error}"
        )),
    }
}

fn parse_agent_target(value: &str) -> Result<yinz_types::pane_id::PaneId, String> {
    parse_terminal_pane_number(value).map(|id| {
        yinz_types::pane_id::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(id))
    })
}

impl Agent {
    /// Whether the caller asked for machine-readable output, including for errors. Archive
    /// replies are JSON either way.
    pub fn json(&self) -> bool {
        match self {
            Agent::Claude { .. }
            | Agent::CodexUntracked { .. }
            | Agent::Codex { .. }
            | Agent::CodexReport
            | Agent::Muse { .. }
            | Agent::MuseReport => false,
            Agent::Archive(archive) => archive.json(),
            Agent::Question { .. } | Agent::Permission { .. } => true,
            Agent::Watch { json, .. }
            | Agent::Register { json, .. }
            | Agent::List { json, .. }
            | Agent::CloseCompleted { json, .. }
            | Agent::CloseoutSupport { json }
            | Agent::CaptureController { json, .. }
            | Agent::NotifyIfYielded { json, .. }
            | Agent::CloseoutSnapshot { json, .. }
            | Agent::CloseoutClose { json, .. }
            | Agent::Status { json, .. }
            | Agent::Show { json, .. }
            | Agent::Hide { json, .. }
            | Agent::LaunchSupport { json }
            | Agent::LaunchStatus { json, .. }
            | Agent::Spawn { json, .. }
            | Agent::Restart { json, .. }
            | Agent::Prompt { json, .. }
            | Agent::Wait { json, .. }
            | Agent::Read { json, .. }
            | Agent::Recover { json, .. }
            | Agent::ClearDraft { json, .. }
            | Agent::SendKeys { json, .. } => *json,
        }
    }
}

fn parse_agent_timeout(value: &str) -> Result<std::time::Duration, String> {
    let timeout = humantime::parse_duration(value).map_err(|error| error.to_string())?;
    if timeout < std::time::Duration::from_millis(1)
        || timeout > std::time::Duration::from_millis(yinz_types::agent::control::MAX_TIMEOUT_MS)
    {
        return Err("timeout must be between 1ms and 24h".to_owned());
    }
    Ok(timeout)
}

fn parse_agent_state(value: &str) -> Result<yinz_types::agent::AgentState, String> {
    yinz_types::agent::AgentState::parse_lenient(value)
        .ok_or_else(|| "expected busy, waiting, idle or exited".to_owned())
}

fn parse_submission_id(value: &str) -> Result<String, String> {
    yinz_types::agent::control::validate_submission_id(value).map_err(str::to_owned)?;
    Ok(value.to_owned())
}

#[derive(Debug, Default, Parser, Clone, Serialize, Deserialize)]
pub struct AgentWatchFilters {
    #[clap(long, value_parser = parse_agent_target)]
    pub pane: Vec<yinz_types::pane_id::PaneId>,
    #[clap(long)]
    pub project: Vec<String>,
    #[clap(long)]
    pub kind: Vec<String>,
    #[clap(long)]
    pub lifecycle_type: Vec<String>,
    #[clap(long)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Subcommand)]
pub enum Bubblewrap {
    /// Accept the current declaration and rerun its provisioning and checks.
    Prepare {
        #[clap(long)]
        project: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Agent {
    /// Run Claude with a launch-time source palette snapshot.
    Claude {
        #[clap(long, default_value = "claude")]
        command: PathBuf,
        #[clap(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    #[clap(hide = true)]
    CodexUntracked {
        #[clap(long, default_value = "codex")]
        command: PathBuf,
        #[clap(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run Codex with pane tracking while retaining its shared background daemon.
    Codex {
        #[clap(long, default_value = "codex")]
        command: PathBuf,
        #[clap(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Receive a Codex hook and route it by its conversation id.
    #[clap(hide = true)]
    CodexReport,
    /// Run Muse with pane tracking, binding its session id back to this pane.
    Muse {
        #[clap(long, default_value = "muse")]
        command: PathBuf,
        #[clap(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Receive a Muse hook and route it by its session id.
    #[clap(hide = true)]
    MuseReport,

    /// Follow normalized agent lifecycle events in this session.
    Watch {
        #[clap(flatten)]
        filters: AgentWatchFilters,
        #[clap(long)]
        json: bool,
    },
    #[clap(flatten)]
    Archive(crate::agent_archive::AgentArchive),
    /// Register a terminal pane through the persistent agent service.
    Register {
        /// The terminal pane, such as terminal_7 or 7.
        #[clap(value_parser = parse_terminal_pane_number)]
        pane_id: u32,
        kind: String,
        /// Report errors as JSON too; successful registration always returns JSON.
        #[clap(long)]
        #[serde(default)]
        json: bool,
    },
    /// List agents and their reported lifecycle state.
    List {
        #[clap(long)]
        project: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Capture the invoking controller turn and its pane watch cursor together.
    CaptureController {
        #[clap(value_parser = parse_agent_target)]
        target: Option<yinz_types::pane_id::PaneId>,
        #[clap(long)]
        pane_ref: String,
        #[clap(long)]
        json: bool,
    },
    /// Notify the referenced controller if its observed question or idle completion is still current.
    NotifyIfYielded {
        #[clap(long)]
        pane_ref: String,
        /// Controller snapshot identity as JSON.
        #[clap(long)]
        fence: String,
        #[clap(
            long,
            required_unless_present = "input_revision",
            conflicts_with = "input_revision"
        )]
        question_token: Option<String>,
        #[clap(long, required_unless_present = "question_token")]
        input_revision: Option<u64>,
        /// Last delivery boundary in Unix milliseconds. Defaults to five seconds from now.
        #[clap(long)]
        expires_at_unix_ms: Option<u64>,
        message: String,
        #[clap(long)]
        json: bool,
    },
    /// Negotiate guarded controller close-out support.
    CloseoutSupport {
        #[clap(long)]
        json: bool,
    },
    /// Sample the controller identity and current turn without closing it.
    CloseoutSnapshot {
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        #[clap(long)]
        json: bool,
    },
    /// Close only the controller matching the explicitly authorized JSON fence.
    CloseoutClose {
        #[clap(long)]
        fence: String,
        #[clap(long)]
        json: bool,
    },
    /// Close an idle worker after its result has been saved. Unconsumed composer
    /// input is discarded; identity, correlation and outstanding work still block.
    CloseCompleted {
        #[clap(long)]
        submission: String,
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        #[clap(long)]
        conversation: String,
        #[clap(long)]
        json: bool,
    },
    /// Inspect an agent's identity, readiness and reporting source.
    Status {
        /// Terminal pane ID, such as terminal_7 or 7.
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// Require this agent conversation to still occupy the pane.
        #[clap(long)]
        conversation: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Read the versioned launch capability and server incarnation before saving an intent.
    LaunchSupport {
        #[clap(long)]
        json: bool,
    },
    /// Observe the original launch. Never creates a pane or repeats preparation.
    LaunchStatus {
        #[clap(value_parser = parse_submission_id)]
        launch_id: String,
        #[clap(long)]
        json: bool,
    },
    /// Launch an agent with the shared launch planner and return its actual pane and checkout.
    /// Preserve keyboard focus, including when the worker needs another tab.
    /// Refresh existing Claude hooks with `yinz hooks install --agent claude` to prevent duplicate reports.
    Spawn {
        /// Caller-chosen identity, qualified as SERVER_INSTANCE.ID. Save before sending.
        #[clap(long, value_parser = parse_submission_id)]
        launch_id: Option<String>,
        /// Join this controller’s worker stack. Its tab’s active tiled layout places the stack in one slot.
        #[clap(long, value_parser = parse_agent_target, conflicts_with_all = ["tab", "new_tab", "suppressed"])]
        stack_for: Option<yinz_types::pane_id::PaneId>,
        /// Join the worker stack of the terminal identified by its full pane reference.
        #[clap(long, conflicts_with_all = ["stack_for", "tab_for_ref", "tab", "new_tab", "suppressed"])]
        stack_for_ref: Option<String>,
        /// Place the worker in the referenced terminal’s current tab.
        #[clap(long, conflicts_with_all = ["stack_for", "tab", "new_tab", "suppressed"])]
        tab_for_ref: Option<String>,
        /// Initial destination: stable numeric tab ID, including zero, not tab-bar position.
        /// Does not assign a project or change focus. Requires a matching running server.
        #[clap(long, conflicts_with = "new_tab", value_name = "ID")]
        tab: Option<usize>,
        /// Create an unfocused tab, optionally named. Later moves may relocate the pane.
        /// --project selects the checkout; tab assignments still take precedence in project listings.
        #[clap(long, num_args = 0..=1, value_name = "NAME")]
        new_tab: Option<Option<String>>,
        /// Keep the agent running hidden in the current tab, or in --tab ID.
        #[clap(long, conflicts_with = "new_tab")]
        #[serde(default)]
        suppressed: bool,
        #[clap(long, help = format!("Agent kind (native: {}; loaded manifest plugins add more). Overrides the JSON kind", yinz_types::agent::KINDS.join(", ")))]
        kind: Option<String>,
        /// Read a JSON launch object from a file, or '-' for stdin. Flags override JSON fields.
        /// JSON also accepts command, args, env and hooks; opening prompts are not allowed.
        #[clap(long)]
        file: Option<PathBuf>,
        /// Select a registered project's checkout; --cwd overrides its directory.
        #[clap(long)]
        project: Option<String>,
        /// Create and remember an empty Git repository on main; requires --destination.
        /// Rejects project, cwd, SSH, branch, base, worktree, reuse and resume options.
        #[clap(long, value_name = "NAME", conflicts_with_all = ["project", "cwd", "remote_host", "branch", "base", "worktree", "worktree_dir", "reuse", "resume"])]
        new_project: Option<String>,
        /// Exact new repository root; its parent must exist and the destination must be absent.
        /// Requires --new-project. Failed launches retain the repository and registration.
        #[clap(long, value_name = "PATH")]
        destination: Option<PathBuf>,
        /// Run over SSH in an existing absolute --cwd; requires --allow-outside-worktree.
        #[clap(long)]
        remote_host: Option<String>,
        /// Put --branch in a separate worktree (default: true); false switches the checkout.
        #[clap(long)]
        worktree: Option<bool>,
        /// Working directory; defaults to the project checkout or current local directory.
        #[clap(long)]
        cwd: Option<PathBuf>,
        /// Create this branch, in a worktree by default; collisions get a fresh branch name.
        #[clap(long)]
        branch: Option<String>,
        #[clap(long, help = format!("Cut --branch from this ref (default: {})", yinz_agent_runtime::launch::DEFAULT_BASE))]
        base: Option<String>,
        #[clap(long, help = format!("Parent directory for worktrees, relative to the primary checkout (default: {})", yinz_agent_runtime::launch::WORKTREE_PREFIX))]
        worktree_dir: Option<String>,
        /// Provider model ID or an alias supported by the selected agent.
        #[clap(long)]
        model: Option<String>,
        /// Reasoning effort supported by the selected agent and model.
        #[clap(long)]
        effort: Option<String>,
        /// Agent-specific permission mode; 'skip' requests its supported bypass mode.
        /// Managed Codex resumes cannot use this option. Choose a mode for a new conversation.
        #[clap(long)]
        permission_mode: Option<String>,
        /// Resume a conversation by ID, or 'last' for the most recent.
        /// For managed Codex launches, omit --permission-mode when resuming.
        #[clap(long)]
        resume: Option<String>,
        /// Reuse an existing branch or worktree when its name is taken.
        #[clap(long)]
        reuse: bool,
        /// Permit launching outside a linked Git worktree.
        #[clap(long)]
        allow_outside_worktree: bool,
        /// Use the project environment accepted by `yinz bubblewrap prepare`.
        #[clap(long)]
        bubblewrap: bool,
        /// Let a sandboxed Codex run `yinz` commands. Codex's sandbox blocks Unix socket
        /// connections unless it has network access, so this also allows the internet.
        #[clap(long)]
        allow_yinz: bool,
        /// Write KEY=JSON to the new pane's metadata when it is placed. Repeatable; keys
        /// must be distinct. Requires a server that advertises the pane-metadata launch feature.
        #[clap(long = "metadata", value_name = "KEY=JSON")]
        #[serde(default)]
        metadata: Vec<String>,
        /// Print the launch outcome, actual pane, directory and branch as JSON.
        #[clap(long)]
        json: bool,
    },
    /// Restore an agent as tiled in its owning tab without changing focus.
    Show {
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        #[clap(long)]
        conversation: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Hide an agent's pane while its process continues to run.
    Hide {
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        #[clap(long)]
        conversation: Option<String>,
        #[clap(long)]
        json: bool,
    },
    /// Restart an exited, held agent in its own pane with an optional opening prompt.
    Restart {
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// Resume the pane's remembered conversation, or start fresh.
        #[clap(long)]
        session: yinz_types::agent::control::AgentRestartSession,
        /// Optional opening prompt; pass either TEXT or --file.
        text: Option<String>,
        #[clap(long)]
        file: Option<PathBuf>,
        #[clap(long)]
        json: bool,
    },
    /// Submit to an idle agent, replacing its draft, and wait for acknowledgement or the resulting turn.
    /// Clears the composer before every prompt, including unrecognized layouts. Does not interrupt work or answer dialogs.
    /// Claude delivery removes U+200B and U+202E; other characters and Codex text are preserved.
    Prompt {
        /// Terminal pane ID, such as terminal_7 or 7.
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// The prompt. Pass either TEXT or --file, not both.
        text: Option<String>,
        /// Read the prompt from a UTF-8 file, or from standard input with '-'.
        #[clap(long)]
        file: Option<PathBuf>,
        /// Require this provider conversation to still occupy the pane.
        #[clap(long)]
        conversation: Option<String>,
        /// Identify this submission so its exact result can be retrieved with `wait --submission`.
        /// Defaults to a generated UUID. Save an explicit ID before sending if the caller may
        /// lose the response. After uncertainty, wait for this ID instead of resubmitting.
        #[clap(long, value_parser = parse_submission_id)]
        submission: Option<String>,
        /// Ignored compatibility option: explicit prompts always replace drafts.
        #[clap(long, hide = true)]
        preserve_draft: bool,
        /// Wait for this turn's outcome after the agent acknowledges the prompt. If the agent
        /// reports work still running in the background, the reply sets `background`;
        /// `agent wait --until idle` returns its final answer.
        #[clap(long)]
        wait: bool,
        /// Total deadline, including acknowledgement (default: 30s, or 10m with --wait).
        #[clap(long, value_parser = parse_agent_timeout)]
        timeout: Option<std::time::Duration>,
        #[clap(long)]
        json: bool,
    },
    /// Wait for a submission's exact outcome, or observe a reported state without sending input.
    /// A successful idle state wait returns the final
    /// text of the last completed turn. It also waits for background work that the agent reports,
    /// such as subagents, to end. For Claude, this includes agents, workflows and Bash in its
    /// session registry.
    Wait {
        /// Terminal pane ID, such as terminal_7 or 7.
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// Require this provider conversation to still occupy the pane.
        #[clap(long)]
        conversation: Option<String>,
        /// Retrieve the original submission's outcome, including failure, after a timeout or
        /// needs_input. Uses the ID returned by prompt; results are retained in this live session.
        #[clap(long, conflicts_with = "until", value_parser = parse_submission_id)]
        submission: Option<String>,
        /// Reported state to wait for: busy, waiting, idle, or exited.
        #[clap(long, default_value = "idle", value_parser = parse_agent_state)]
        until: yinz_types::agent::AgentState,
        /// Observation deadline; a timeout does not cancel the agent's work.
        #[clap(long, default_value = "30s", value_parser = parse_agent_timeout)]
        timeout: std::time::Duration,
        #[clap(long)]
        json: bool,
    },
    /// Read the agent's terminal output. Plain text includes ghost suggestions and cannot
    /// establish whether the composer contains a draft. Do not infer a draft from suggestion text.
    Read {
        /// Terminal pane ID, such as terminal_7 or 7.
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// Require this provider conversation to still occupy the pane.
        #[clap(long)]
        conversation: Option<String>,
        /// Maximum terminal lines (1–100000), including internal blank rows. Remove blank
        /// padding at both ends. Trailing blank rows do not count toward the limit.
        #[clap(long, default_value_t = 80, value_parser = clap::value_parser!(u32).range(1..=100_000))]
        lines: u32,
        #[clap(long)]
        json: bool,
    },
    /// Discard the inspected composer draft and restore readiness only after verification.
    ClearDraft {
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        #[clap(long)]
        conversation: String,
        /// Exact input revision from the inspected status. Never refresh and retry automatically.
        #[clap(long)]
        input_revision: u64,
        /// Explicitly authorize discarding the inspected draft.
        #[clap(long, required = true)]
        confirm_discard: bool,
        /// Confirm work stopped despite a stale busy or waiting report.
        #[clap(long)]
        interrupted: bool,
        #[clap(long, default_value = "30s", value_parser = parse_agent_timeout)]
        timeout: std::time::Duration,
        #[clap(long)]
        json: bool,
    },
    /// Restore readiness after inspecting the pane and clearing any draft. Plain terminal text
    /// includes ghost suggestions and cannot establish whether the composer contains a draft.
    /// Also clears reported background work. Verify first that the work stopped.
    Recover {
        /// Terminal pane ID, such as terminal_7 or 7.
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// Pin the expected conversation; pass an empty value when the pane reports
        /// no session, as a fresh Muse or AGY pane does before its first turn binds one.
        #[clap(long)]
        conversation: String,
        /// Confirm deliberately that the composer is empty. Do not infer this from `agent read`
        /// or treat suggestion text as a draft. Clear actual input through the terminal UI first.
        #[clap(long, required = true)]
        confirm_empty: bool,
        /// Also reset a busy or waiting agent to idle. Verify in the terminal UI that the agent
        /// stopped its turn without reporting it, such as after an Esc interrupt.
        #[clap(long)]
        interrupted: bool,
        #[clap(long)]
        json: bool,
    },
    /// For a hook of the agent in this pane: offer a question in the web app and wait for the
    /// answer. Reads the question group as JSON from stdin, prints one JSON outcome, and exits 0
    /// only if it was answered. Stop the command to withdraw the question.
    Question {
        /// The agent's kind, as its reports to the session name it.
        #[clap(long)]
        kind: String,
        /// The conversation that asks, as the agent's reports name it.
        #[clap(long)]
        conversation: String,
    },
    /// For a hook of the agent in this pane: request permission to use a tool in the web app and
    /// wait for the decision. Reads `{"tool": NAME, "input": ARGUMENTS}` as JSON from stdin, prints
    /// one JSON outcome, and exits 0 only if the user allowed it. Stop the command to withdraw the
    /// request.
    Permission {
        /// The agent's kind, as its reports to the session name it.
        #[clap(long)]
        kind: String,
        /// The conversation that asks, as the agent's reports name it.
        #[clap(long)]
        conversation: String,
    },
    /// Deliberately send keys to an agent's terminal UI.
    SendKeys {
        /// Terminal pane ID, such as terminal_7 or 7.
        #[clap(value_parser = parse_agent_target)]
        target: yinz_types::pane_id::PaneId,
        /// One key per argument. Quote modifiers, such as "Ctrl u". Named keys include Esc,
        /// Enter, and Down (example: Down Enter). Unsupported aliases: Ctrl+u, ctrl-u, C-u,
        /// Escape, Return.
        #[clap(required = true, num_args = 1..=1024)]
        keys: Vec<String>,
        /// Require this provider conversation to still occupy the pane.
        #[clap(long)]
        conversation: Option<String>,
        #[clap(long)]
        json: bool,
    },
}

fn parse_macro_arg(value: &str) -> Result<(String, String), String> {
    value
        .split_once('=')
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .ok_or_else(|| "expected NAME=VALUE".to_owned())
}

fn parse_configuration_json(value: &str) -> Result<PluginUserConfiguration, serde_json::Error> {
    serde_json::from_str(value)
}

#[cfg(test)]
#[path = "unit/agent_cli_tests.rs"]
mod agent_cli_tests;

#[derive(Debug, Parser, Clone, Serialize, Deserialize)]
pub struct SubscribeCli {
    /// Pane ID(s) to subscribe to (e.g. terminal_1, plugin_2, or bare number like 1)
    #[clap(
        short,
        long,
        required = true,
        num_args(1..)
    )]
    pub pane_id: Vec<String>,

    /// Include scrollback lines in initial delivery.
    /// Bare --scrollback = all scrollback, --scrollback N = last N lines.
    #[clap(
        short,
        long,
        default_missing_value = "0",
        num_args(0..=1)
    )]
    pub scrollback: Option<usize>,

    /// Output format
    #[clap(short, long, default_value = "raw", value_enum)]
    pub format: SubscribeFormat,

    /// Preserve ANSI styling in the output
    #[clap(long)]
    pub ansi: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ValueEnum)]
pub enum SubscribeFormat {
    Raw,
    Json,
}

#[derive(Debug, Parser, Clone, Serialize, Deserialize)]
pub struct EventsCli {
    #[clap(flatten)]
    #[serde(default)]
    pub filters: AgentWatchFilters,
    #[clap(skip)]
    #[serde(default)]
    pub text: bool,
    /// Event type(s) to stream, as PaneUpdate or pane_update. Every streamable event when
    /// none is given; an unknown or unstreamable name lists what is.
    #[clap(short = 't', long = "type", visible_alias = "event-type", num_args(1..))]
    pub event_type: Vec<String>,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum SessionCommand {
    /// Change the behaviour of yinz
    #[clap(name = "options")]
    Options(CliOptions),
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum Sessions {
    /// List sessions with responding sessions first, oldest socket modification time first
    #[clap(visible_alias = "ls")]
    ListSessions {
        /// Do not add colors and formatting to the list (useful for parsing)
        #[clap(short, long)]
        no_formatting: bool,

        /// Print just the session name
        #[clap(short, long)]
        short: bool,

        /// Include exited sessions that can be resurrected
        #[clap(long)]
        exited: bool,

        /// Reverse the display order without changing attachment indices
        #[clap(short, long)]
        reverse: bool,
    },
    /// List existing plugin aliases
    #[clap(visible_alias = "la")]
    ListAliases,
    /// Attach to a session
    #[clap(visible_alias = "a")]
    Attach {
        /// Name of the session to attach to. Without one, attaches to the only running session,
        /// or opens a picker on a terminal when there are several or remembered SSH hosts.
        /// Remote sessions are discovered with SSH key/agent authentication; local choices
        /// switch sessions when invoked inside Yinz.
        #[clap(value_parser)]
        session_name: Option<String>,

        /// Create a session if one does not exist.
        #[clap(short, long, value_parser)]
        create: bool,

        /// Create a detached session in the background if one does not exist
        #[clap(short('b'), long, value_parser)]
        create_background: bool,

        /// Zero-based index of a responding local session, oldest socket modification time first
        #[clap(long, value_parser)]
        index: Option<usize>,

        /// Change the behaviour of yinz
        #[clap(subcommand, name = "options")]
        options: Option<Box<SessionCommand>>,

        /// If resurrecting a dead session, immediately run all its commands on startup
        #[clap(short, long)]
        force_run_commands: bool,
    },

    /// Watch a session (read-only)
    #[clap(visible_alias = "w")]
    Watch {
        /// Name of the session to watch
        #[clap(value_parser)]
        session_name: Option<String>,
    },

    /// Kill a specific session
    ///
    /// Also terminates any detached pane supervisors an earlier crash of that session
    /// left behind (see `yinz pty-host list`).
    #[clap(visible_alias = "k")]
    KillSession {
        /// Name of target session
        #[clap(value_parser)]
        target_session: Option<String>,
    },

    /// Delete a specific session
    #[clap(visible_alias = "d")]
    DeleteSession {
        /// Name of target session
        #[clap(value_parser)]
        target_session: Option<String>,
        /// Kill the session if it's running before deleting it
        #[clap(short, long)]
        force: bool,
    },

    /// Kill all sessions
    #[clap(visible_alias = "ka")]
    KillAllSessions {
        /// Automatic yes to prompts
        #[clap(short, long, value_parser)]
        yes: bool,
    },

    /// Delete all sessions
    #[clap(visible_alias = "da")]
    DeleteAllSessions {
        /// Automatic yes to prompts
        #[clap(short, long, value_parser)]
        yes: bool,
        /// Kill the sessions if they're running before deleting them
        #[clap(short, long)]
        force: bool,
    },

    /// Run a command in a new pane
    /// Returns: Created pane ID (format: terminal_<id>)
    #[clap(visible_alias = "r")]
    Run {
        /// Command to run
        #[clap(last(true), required(true))]
        command: Vec<String>,

        /// Direction to open the new pane in
        #[clap(short, long, value_parser, conflicts_with("floating"))]
        direction: Option<Direction>,

        /// Change the working directory of the new pane
        #[clap(long, value_parser)]
        cwd: Option<PathBuf>,

        /// Open the new pane in floating mode
        #[clap(short, long)]
        floating: bool,

        /// Open the new pane in place of the current pane, temporarily suspending it
        #[clap(short, long, conflicts_with("floating"), conflicts_with("direction"))]
        in_place: bool,

        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,

        /// Name of the new pane
        #[clap(short, long, value_parser)]
        name: Option<String>,

        /// Close the pane immediately when its command exits
        #[clap(short, long)]
        close_on_exit: bool,

        /// Start the command suspended, only running after you first presses ENTER
        #[clap(short, long)]
        start_suspended: bool,

        /// The x coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        x: Option<String>,
        /// The y coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        y: Option<String>,
        /// The width if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        width: Option<String>,
        /// The height if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        height: Option<String>,
        /// Whether to pin a floating pane so that it is always on top
        #[clap(long, requires("floating"))]
        pinned: Option<bool>,
        /// Position this pane against the whole session surface and draw it above the tab's panes
        #[clap(long, requires("floating"))]
        overlay: Option<bool>,
        /// As --overlay, but the pane keeps focus until it closes itself. For a pane that has no
        /// way to learn it was defocused, and would be stranded on screen if focus moved.
        #[clap(long, requires("floating"))]
        modal: Option<bool>,
        #[clap(long, conflicts_with("floating"), conflicts_with("direction"))]
        stacked: bool,
        /// Block until the command has finished and its pane has been closed. Exits with the
        /// command's status, or with 2 if there is none because the pane or the session was closed
        /// first, the pane moved to another session or a signal ended the command
        #[clap(long)]
        blocking: bool,

        /// Block until the command exits successfully (exit status 0) OR its pane has been closed.
        /// Exits with the same status as --blocking
        #[clap(
            long,
            conflicts_with("blocking"),
            conflicts_with("block_until_exit_failure"),
            conflicts_with("block_until_exit")
        )]
        block_until_exit_success: bool,

        /// Block until the command exits with failure (non-zero exit status, or ended by a signal)
        /// OR its pane has been closed. Exits with the same status as --blocking
        #[clap(
            long,
            conflicts_with("blocking"),
            conflicts_with("block_until_exit_success"),
            conflicts_with("block_until_exit")
        )]
        block_until_exit_failure: bool,

        /// Block until the command exits (regardless of exit status) OR its pane has been closed.
        /// Exits with the same status as --blocking
        #[clap(
            long,
            conflicts_with("blocking"),
            conflicts_with("block_until_exit_success"),
            conflicts_with("block_until_exit_failure")
        )]
        block_until_exit: bool,
        /// if set, will open the pane near the current one rather than following the user's focus
        #[clap(long)]
        near_current_pane: bool,
        #[clap(
            long,
            help = "if set, will open the pane without changing the focus of any client, placing it relative to the pane the command was issued from"
        )]
        no_focus: bool,
        /// start this pane without a border (warning: will make it impossible to move with the
        /// mouse)
        #[clap(short, long, value_parser)]
        borderless: Option<bool>,
        /// Target a specific tab by ID
        #[clap(
            long,
            value_parser,
            conflicts_with("near_current_pane"),
            conflicts_with("in_place")
        )]
        tab_id: Option<TabId>,
    },
    /// Load a plugin
    ///
    /// On success, the last line is the Plugin ID (format: plugin_<id>).
    /// A configured overlay requires a pane declaration and can return an existing slot's ID.
    /// A Git plugin's ID can arrive while it is still loading.
    ///
    /// An ordinary open prints a "runs headless" line before the ID if the plugin is already
    /// known to be headless. A queued manifest build can return only the ID before compilation
    /// finishes. No headless notice follows. Check yinz plugins list --running --json for the
    /// eventual pane and latest_error fields.
    #[clap(visible_alias = "p")]
    Plugin {
        /// Plugin URL, can either start with file: or yinz:
        #[clap(last(true), required(true))]
        url: String,

        /// Plugin configuration
        #[clap(short, long, value_parser)]
        configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,

        /// Open the new pane in floating mode
        #[clap(short, long)]
        floating: bool,

        /// Open the new pane in place of the current pane, temporarily suspending it
        #[clap(short, long, conflicts_with("floating"))]
        in_place: bool,

        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,

        #[clap(short, long, help = SKIP_PLUGIN_CACHE_HELP)]
        skip_plugin_cache: bool,
        /// The x coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        x: Option<String>,
        /// The y coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        y: Option<String>,
        /// The width if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        width: Option<String>,
        /// The height if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        height: Option<String>,
        /// Whether to pin a floating pane so that it is always on top
        #[clap(long, requires("floating"))]
        pinned: Option<bool>,
        /// Position this pane against the whole session surface and draw it above the tab's panes
        #[clap(long, requires("floating"))]
        overlay: Option<bool>,
        /// As --overlay, but the pane keeps focus until it closes itself. For a pane that has no
        /// way to learn it was defocused, and would be stranded on screen if focus moved.
        #[clap(long, requires("floating"))]
        modal: Option<bool>,
        #[clap(
            long,
            help = "if set, will open the plugin pane without changing the focus of any client, placing it relative to the pane the command was issued from"
        )]
        no_focus: bool,
        /// start this pane without a border (warning: will make it impossible to move with the
        /// mouse)
        #[clap(short, long, value_parser)]
        borderless: Option<bool>,
        /// Target a specific tab by ID
        #[clap(long, value_parser, conflicts_with("in_place"))]
        tab_id: Option<TabId>,
    },
    /// Edit file with default $EDITOR / $VISUAL
    /// Returns: Created pane ID (format: terminal_<id>)
    #[clap(visible_alias = "e")]
    Edit {
        file: PathBuf,

        /// Open the file in the specified line number
        #[clap(short, long, value_parser)]
        line_number: Option<usize>,

        /// Direction to open the new pane in
        #[clap(short, long, value_parser, conflicts_with("floating"))]
        direction: Option<Direction>,

        /// Open the new pane in place of the current pane, temporarily suspending it
        #[clap(short, long, conflicts_with("floating"), conflicts_with("direction"))]
        in_place: bool,

        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,

        /// Open the new pane in floating mode
        #[clap(short, long)]
        floating: bool,

        /// Change the working directory of the editor
        #[clap(long, value_parser)]
        cwd: Option<PathBuf>,
        /// The x coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        x: Option<String>,
        /// The y coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        y: Option<String>,
        /// The width if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        width: Option<String>,
        /// The height if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        height: Option<String>,
        /// Whether to pin a floating pane so that it is always on top
        #[clap(long, requires("floating"))]
        pinned: Option<bool>,
        /// Position this pane against the whole session surface and draw it above the tab's panes
        #[clap(long, requires("floating"))]
        overlay: Option<bool>,
        /// As --overlay, but the pane keeps focus until it closes itself. For a pane that has no
        /// way to learn it was defocused, and would be stranded on screen if focus moved.
        #[clap(long, requires("floating"))]
        modal: Option<bool>,
        /// if set, will open the pane near the current one rather than following the user's focus
        #[clap(long)]
        near_current_pane: bool,
        #[clap(
            long,
            help = "if set, will open the pane without changing the focus of any client, placing it relative to the pane the command was issued from"
        )]
        no_focus: bool,
        /// start this pane without a border (warning: will make it impossible to move with the
        /// mouse)
        #[clap(short, long, value_parser)]
        borderless: Option<bool>,
        /// Target a specific tab by ID
        #[clap(
            long,
            value_parser,
            conflicts_with("near_current_pane"),
            conflicts_with("in_place")
        )]
        tab_id: Option<TabId>,
    },
    /// Send data to one or more plugins, launch them if they are not running.
    #[clap(override_usage(
        r#"
yinz pipe [OPTIONS] [--] <PAYLOAD>

* Send data to a specific plugin:

yinz pipe --plugin file:/path/to/my/plugin.kdl --name my_pipe_name -- my_arbitrary_data

* To all running plugins (that are listening):

yinz pipe --name my_pipe_name -- my_arbitrary_data

* Pipe data into this command's STDIN and get output from the plugin on this command's STDOUT

tail -f /tmp/my-live-logfile | yinz pipe --name logs --plugin file:/path/to/my-plugin/plugin.kdl | wc -l
"#
    ))]
    Pipe {
        /// Focus a newly auto-launched plugin pane, revealing floating panes when applicable.
        /// Does not focus an existing or already-loading destination.
        #[clap(long, requires("plugin"))]
        #[serde(default)]
        focus_plugin: bool,
        /// The name of the pipe
        #[clap(short, long, value_parser, display_order(1))]
        name: Option<String>,
        /// The data to send down this pipe (if blank, will listen to STDIN)
        payload: Option<String>,

        #[clap(short, long, value_parser, display_order(2))]
        /// Comma-separated key=value arguments for the pipe
        args: Option<PluginUserConfiguration>,
        /// The plugin url (eg. file:/tmp/my-plugin/plugin.kdl) to direct this pipe to, if not specified,
        /// will be sent to running plugins. If specified and not running, the plugin will be
        /// launched floating by default if it declares a pane, without changing focus or
        /// revealing a hidden floating layer; otherwise it runs headless.
        #[clap(short, long, value_parser, display_order(3))]
        plugin: Option<String>,
        /// The plugin configuration (note: the same plugin with different configuration is
        /// considered a different plugin for the purposes of determining the pipe destination)
        #[clap(short('c'), long, value_parser, display_order(4))]
        plugin_configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "plugin_configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,
    },
}

fn parse_wait_pane(value: &str) -> Result<yinz_types::pane_id::PaneId, String> {
    value.parse().map_err(|error| format!("{error}"))
}

#[derive(Debug, Clone, Subcommand, Serialize, Deserialize)]
pub enum Wait {
    /// Wait for literal viewport content, process exit, or pane disappearance.
    PaneWait {
        #[clap(value_parser = parse_wait_pane)]
        pane_id: yinz_types::pane_id::PaneId,
        #[clap(long, conflicts_with_all = ["exited", "closed"], required_unless_present_any = ["exited", "closed"])]
        contains: Option<String>,
        #[clap(long, conflicts_with = "closed")]
        exited: bool,
        #[clap(long)]
        closed: bool,
        #[clap(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum CliAction {
    #[clap(flatten)]
    Wait(Wait),
    #[clap(flatten)]
    Operations(crate::operations::Operations),
    #[clap(flatten)]
    Projects(crate::projects::Projects),
    /// Write bytes to the terminal.
    Write {
        bytes: Vec<u8>,
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Write characters to the terminal.
    WriteChars {
        chars: String,
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Paste text to the terminal (using bracketed paste mode).
    Paste {
        chars: String,
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Send one or more keys to the terminal (e.g., "Ctrl a", "F1", "Alt Shift b")
    SendKeys {
        /// Keys to send as space-separated strings
        #[clap(value_parser, required = true)]
        keys: Vec<String>,

        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// [increase|decrease] the focused panes area at the [left|down|up|right] border.
    Resize {
        resize: Resize,
        direction: Option<Direction>,
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Change focus to the next pane
    FocusNextPane,
    /// Change focus to the previous pane
    FocusPreviousPane,
    /// Focus a specific pane by its ID
    FocusPaneId {
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3
        pane_id: String,
    },
    /// Move a visible pane and its hidden contents to another session. Plugins restart.
    WarpPane {
        /// Name of the session to move the pane to
        #[clap(long, short)]
        to_session: String,
        /// Visible pane, eg. terminal_1, plugin_2 or 3. Moves its whole stack list if present.
        #[clap(long)]
        pane_id: Option<String>,
        /// Land the pane in the target session's focused tab instead of a new tab
        #[clap(long, conflicts_with = "floating")]
        focused_tab: bool,
        /// Land the pane floating in the target session's focused tab
        #[clap(long, conflicts_with = "focused_tab")]
        floating: bool,
    },
    /// Move a tab, with everything running in it, to another session
    WarpTab {
        /// Name of the session to move the tab to
        #[clap(long, short, conflicts_with = "from_session")]
        to_session: Option<String>,
        /// Name of the session to bring a tab from. Requires --tab-id.
        #[clap(long, short, conflicts_with = "to_session")]
        from_session: Option<String>,
        /// The stable ID of the tab to move. Defaults to the focused tab, and is required with
        /// --from-session.
        #[clap(long)]
        tab_id: Option<TabId>,
    },
    /// Change focus to the last focused frame
    FocusLastPane,
    /// Focus the native pane tab bar.
    FocusPaneTabs,
    /// Select the previous plugin in the current pane tabs.
    PreviousPaneTab,
    /// Select the next plugin in the current pane tabs.
    NextPaneTab,
    /// Move the focused pane in the specified direction. [right|left|up|down]
    MoveFocus {
        direction: Direction,
    },
    /// Move focus to the pane or tab (if on screen edge) in the specified direction
    /// [right|left|up|down]
    MoveFocusOrTab {
        direction: Direction,
    },
    /// Change the location of the focused pane in the specified direction or rotate forwrads
    /// [right|left|up|down]
    MovePane {
        direction: Option<Direction>,
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Rotate the location of the previous pane backwards
    MovePaneBackwards {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Clear all buffers for a focused pane
    Clear {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Dumps the viewport and optionally scrollback of a pane to a file or STDOUT
    DumpScreen {
        /// File path to dump the pane content to. If omitted, prints to STDOUT.
        /// With --remote, the file is written on the remote host.
        #[clap(long, value_parser)]
        path: Option<PathBuf>,

        /// Dump the pane with full scrollback and the latest output, even if the pane is scrolled up
        #[clap(short, long)]
        full: bool,

        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3). If not specified, dumps the focused pane.
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,

        /// Preserve ANSI styling in the dump output
        #[clap(short, long)]
        ansi: bool,
    },
    /// Dump current layout to stdout
    DumpLayout,
    /// Save the current session state to disk immediately
    SaveSession,
    /// Open the pane scrollback in your default editor
    EditScrollback {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,

        /// Preserve ANSI styling in the scrollback dump
        #[clap(short, long)]
        ansi: bool,
    },
    /// Scroll up in the focused pane
    ScrollUp {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll down in focus pane.
    ScrollDown {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll down to bottom in focus pane.
    ScrollToBottom {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll up to top in focus pane.
    ScrollToTop {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll up one page in focus pane.
    PageScrollUp {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll down one page in focus pane.
    PageScrollDown {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll up half page in focus pane.
    HalfPageScrollUp {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Scroll down half page in focus pane.
    HalfPageScrollDown {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Toggle between fullscreen focus pane and normal layout.
    ToggleFullscreen {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    #[clap(
        about = "Toggle between fullscreen over the entire display (including the UI bars) and normal layout"
    )]
    ToggleNoUiFullscreen {
        #[clap(
            short,
            long,
            value_parser,
            help = "Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)"
        )]
        pane_id: Option<String>,
    },
    /// Toggle frames around panes in the UI
    TogglePaneFrames,
    SetPaneFrameStyle {
        #[clap(value_parser = crate::options::pane_frame_style_parser())]
        style: PaneFrameStyle,
    },
    /// Toggle between sending text commands to all panes on the current tab and normal mode.
    ToggleActiveSyncTab {
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Open a new pane in the specified direction [right|down]
    /// If no direction is specified, will try to use the biggest available space.
    /// Returns: Created pane ID (format: terminal_<id> or plugin_<id>)
    NewPane {
        /// Direction to open the new pane in
        #[clap(short, long, value_parser, conflicts_with("floating"))]
        direction: Option<Direction>,

        #[clap(last(true))]
        command: Vec<String>,

        #[clap(short, long, conflicts_with("command"), conflicts_with("direction"))]
        plugin: Option<String>,

        /// Change the working directory of the new pane
        #[clap(long, value_parser)]
        cwd: Option<PathBuf>,

        /// Open the new pane in floating mode
        #[clap(short, long)]
        floating: bool,

        /// Open the new pane in place of the current pane, temporarily suspending it
        #[clap(short, long, conflicts_with("floating"), conflicts_with("direction"))]
        in_place: bool,

        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,

        /// The pane to replace when opening in place, eg. terminal_1, plugin_2 or 3 (only
        /// effective with --in-place; defaults to the focused pane)
        #[clap(
            long,
            value_parser,
            requires("in_place"),
            conflicts_with("near_current_pane")
        )]
        pane_id: Option<String>,

        /// Name of the new pane
        #[clap(short, long, value_parser)]
        name: Option<String>,

        /// Close the pane immediately when its command exits
        #[clap(short, long, requires("command"))]
        close_on_exit: bool,
        /// Start the command suspended, only running it after the you first press ENTER
        #[clap(short, long, requires("command"))]
        start_suspended: bool,
        /// Run the pane on another machine over ssh, given as an ssh destination
        /// (a host, an alias from your ssh config, or user@host). Needs a yinz
        /// of the same version on its PATH there. With no command, opens that
        /// machine's default login shell, like a plain ssh would.
        #[clap(long, value_parser, conflicts_with("plugin"))]
        remote_host: Option<String>,
        #[clap(long, value_parser)]
        configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,
        #[clap(long, value_parser, help = SKIP_PLUGIN_CACHE_HELP)]
        skip_plugin_cache: bool,
        /// The x coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        x: Option<String>,
        /// The y coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        y: Option<String>,
        /// The width if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        width: Option<String>,
        /// The height if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        height: Option<String>,
        /// Whether to pin a floating pane so that it is always on top
        #[clap(long, requires("floating"))]
        pinned: Option<bool>,
        /// Position this pane against the whole session surface and draw it above the tab's panes
        #[clap(long, requires("floating"))]
        overlay: Option<bool>,
        /// As --overlay, but the pane keeps focus until it closes itself. For a pane that has no
        /// way to learn it was defocused, and would be stranded on screen if focus moved.
        #[clap(long, requires("floating"))]
        modal: Option<bool>,
        #[clap(long, conflicts_with("floating"), conflicts_with("direction"))]
        stacked: bool,
        /// Block until the command has finished and its pane has been closed. Exits with the
        /// command's status, or with 2 if there is none because the pane or the session was closed
        /// first, the pane moved to another session or a signal ended the command
        #[clap(short, long)]
        blocking: bool,

        /// Block until the command exits successfully (exit status 0) OR its pane has been closed.
        /// Exits with the same status as --blocking
        #[clap(
            long,
            conflicts_with("blocking"),
            conflicts_with("block_until_exit_failure"),
            conflicts_with("block_until_exit")
        )]
        block_until_exit_success: bool,

        /// Block until the command exits with failure (non-zero exit status, or ended by a signal)
        /// OR its pane has been closed. Exits with the same status as --blocking
        #[clap(
            long,
            conflicts_with("blocking"),
            conflicts_with("block_until_exit_success"),
            conflicts_with("block_until_exit")
        )]
        block_until_exit_failure: bool,

        /// Block until the command exits (regardless of exit status) OR its pane has been closed.
        /// Exits with the same status as --blocking
        #[clap(
            long,
            conflicts_with("blocking"),
            conflicts_with("block_until_exit_success"),
            conflicts_with("block_until_exit_failure")
        )]
        block_until_exit: bool,

        #[clap(skip)]
        unblock_condition: Option<UnblockCondition>,

        /// if set, will open the pane near the current one rather than following the user's focus
        #[clap(long)]
        near_current_pane: bool,
        #[clap(
            long,
            help = "if set, will open the pane without changing the focus of any client, placing it relative to the pane the command was issued from"
        )]
        no_focus: bool,
        /// start this pane without a border (warning: will make it impossible to move with the
        /// mouse)
        #[clap(long, value_parser)]
        borderless: Option<bool>,
        /// Target a specific tab by ID
        #[clap(
            long,
            value_parser,
            conflicts_with("near_current_pane"),
            conflicts_with("in_place")
        )]
        tab_id: Option<TabId>,
    },
    /// Open the specified file in a new yinz pane with your default EDITOR
    /// Returns: Created pane ID (format: terminal_<id>)
    Edit {
        file: PathBuf,

        /// Direction to open the new pane in
        #[clap(short, long, value_parser, conflicts_with("floating"))]
        direction: Option<Direction>,

        /// Open the file in the specified line number
        #[clap(short, long, value_parser)]
        line_number: Option<usize>,

        /// Open the new pane in floating mode
        #[clap(short, long)]
        floating: bool,

        /// Open the new pane in place of the current pane, temporarily suspending it
        #[clap(short, long, conflicts_with("floating"), conflicts_with("direction"))]
        in_place: bool,

        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,

        /// Change the working directory of the editor
        #[clap(long, value_parser)]
        cwd: Option<PathBuf>,
        /// The x coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        x: Option<String>,
        /// The y coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long, requires("floating"))]
        y: Option<String>,
        /// The width if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        width: Option<String>,
        /// The height if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long, requires("floating"))]
        height: Option<String>,
        /// Whether to pin a floating pane so that it is always on top
        #[clap(long, requires("floating"))]
        pinned: Option<bool>,
        /// Position this pane against the whole session surface and draw it above the tab's panes
        #[clap(long, requires("floating"))]
        overlay: Option<bool>,
        /// As --overlay, but the pane keeps focus until it closes itself. For a pane that has no
        /// way to learn it was defocused, and would be stranded on screen if focus moved.
        #[clap(long, requires("floating"))]
        modal: Option<bool>,
        /// if set, will open the pane near the current one rather than following the user's focus
        #[clap(long)]
        near_current_pane: bool,
        #[clap(
            long,
            help = "if set, will open the pane without changing the focus of any client, placing it relative to the pane the command was issued from"
        )]
        no_focus: bool,
        /// start this pane without a border (warning: will make it impossible to move with the
        /// mouse)
        #[clap(short, long, value_parser)]
        borderless: Option<bool>,
        /// Target a specific tab by ID
        #[clap(
            long,
            value_parser,
            conflicts_with("near_current_pane"),
            conflicts_with("in_place")
        )]
        tab_id: Option<TabId>,
    },
    /// Switch input mode of all connected clients [locked|pane|tab|resize|move|search|session]
    SwitchMode {
        input_mode: InputMode,
    },
    /// Embed focused pane if floating or float focused pane if embedded
    TogglePaneEmbedOrFloating {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Toggle the visibility of all floating panes in the current Tab, open one if none exist
    ToggleFloatingPanes {
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Show all floating panes in the specified tab (or active tab if tab_id is not provided).
    ///
    /// Returns exit code 0 if state was changed, 2 if already visible, 1 if tab not found.
    ShowFloatingPanes {
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Hide all floating panes in the specified tab (or active tab if tab_id is not provided).
    ///
    /// Returns exit code 0 if state was changed, 2 if already hidden, 1 if tab not found.
    HideFloatingPanes {
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Check if floating panes are visible in the specified tab (or active tab).
    ///
    /// Prints "true" to stdout and exits 0 if visible.
    /// Prints "false" to stdout and exits 1 if not visible.
    AreFloatingPanesVisible {
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Close the focused pane.
    ClosePane {
        /// Close the terminal identified by its full YINZ_PANE_REF.
        #[clap(long, conflicts_with = "pane_id")]
        pane_ref: Option<String>,
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Renames the focused pane
    RenamePane {
        name: String,
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Remove a previously set pane name
    UndoRenamePane {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Create and focus a group with a fresh tab. Prints the new group ID.
    NewTabGroup {
        #[clap(short, long)]
        name: Option<String>,
    },
    /// List groups with their IDs, displayed names, active state, and tab IDs.
    ListTabGroups {
        #[clap(short, long)]
        json: bool,
    },
    /// Print the current group's name and ID, or its full record as JSON.
    CurrentTabGroupInfo {
        #[clap(short, long)]
        json: bool,
    },
    /// Focus the remembered tab in a group by stable ID.
    GoToTabGroupById {
        id: u32,
    },
    /// Focus a group by exact displayed name; duplicate names select the lowest ID.
    GoToTabGroupName {
        name: String,
        /// Create when missing and print the new group ID.
        #[clap(short, long)]
        create: bool,
    },
    /// Rename the current group or a group by ID. Project names can override this name.
    RenameTabGroup {
        name: String,
        #[clap(long)]
        group_id: Option<u32>,
    },
    /// Close every tab in the current group or a group by ID.
    CloseTabGroup {
        #[clap(long)]
        group_id: Option<u32>,
    },
    /// Rename a group by stable ID.
    RenameTabGroupById {
        id: u32,
        name: String,
    },
    /// Close every tab in a group by stable ID.
    CloseTabGroupById {
        id: u32,
    },
    /// Focus the next group, wrapping at the end.
    GoToNextTabGroup,
    /// Focus the previous group, wrapping at the start.
    GoToPreviousTabGroup,
    /// Focus a tab by its one-based index within the current group.
    GoToTabInGroup {
        index: TabNumber,
    },
    /// Move the focused pane to the next group and follow it.
    MovePaneToNextTabGroup,
    /// Move the focused pane to the previous group and follow it.
    MovePaneToPreviousTabGroup,
    /// Go to the next tab.
    GoToNextTab,
    /// Go to the previous tab.
    GoToPreviousTab,
    /// Close the current tab.
    CloseTab {
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Go to tab with index [index]
    GoToTab {
        index: TabNumber,
    },
    /// Go to tab with name [name]
    ///
    /// Returns: When --create is used and tab is created, outputs the tab ID as a single number
    GoToTabName {
        name: String,
        /// Create a tab if one does not exist.
        #[clap(short, long, value_parser)]
        create: bool,
    },
    /// Renames the focused pane
    RenameTab {
        name: String,
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Remove a previously set tab name
    UndoRenameTab {
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Go to tab with stable ID
    GoToTabById {
        id: u64,
    },
    /// Close tab with stable ID
    CloseTabById {
        id: u64,
    },
    /// Rename tab by stable ID
    RenameTabById {
        id: u64,
        name: String,
    },
    /// Create a new tab, optionally with a specified tab layout and name
    ///
    /// Returns: The created tab's ID as a single number on stdout. A layout with several tabs
    /// prints one ID per line. With one of the --block-until-exit flags, the ID of the command's
    /// pane is printed instead (format: terminal_<id>), and the exit status is the command's, or 2
    /// if it has none.
    ///
    /// If the tab is not confirmed within 30 seconds, an error is printed and the exit status is 2.
    /// The tab may still open.
    NewTab {
        /// Layout to use for the new tab
        #[clap(short, long, value_parser, conflicts_with = "layout_string")]
        layout: Option<PathBuf>,

        /// Raw KDL layout string to use directly (instead of a layout file path)
        #[clap(long, value_parser, conflicts_with = "layout")]
        layout_string: Option<String>,

        /// Default folder to look for layouts
        #[clap(long, value_parser, requires("layout"))]
        layout_dir: Option<PathBuf>,

        /// Name of the new tab
        #[clap(short, long, value_parser)]
        name: Option<String>,

        /// Change the working directory of the new tab
        #[clap(short, long, value_parser)]
        cwd: Option<PathBuf>,

        /// Optional initial command to run in the new tab
        #[clap(value_parser, conflicts_with("initial_plugin"), last(true))]
        initial_command: Vec<String>,

        /// Initial plugin to load in the new tab
        #[clap(long, value_parser, conflicts_with("initial_command"))]
        initial_plugin: Option<String>,

        /// Close the pane immediately when its command exits
        #[clap(long, requires("initial_command"))]
        close_on_exit: bool,

        /// Start the command suspended, only running it after you first press ENTER
        #[clap(long, requires("initial_command"))]
        start_suspended: bool,

        /// Block until the command exits successfully (exit status 0) OR its pane has been closed
        ///
        /// The layout needs an empty pane for the command. If it has several tabs, each runs the
        /// command, and the next one opens when the command has succeeded in the one before.
        #[clap(
            long,
            requires("initial_command"),
            conflicts_with("block_until_exit_failure"),
            conflicts_with("block_until_exit")
        )]
        block_until_exit_success: bool,

        /// Block until the command exits with failure (non-zero exit status, or ended by a signal)
        /// OR its pane has been closed
        ///
        /// The layout needs an empty pane for the command. If it has several tabs, the first
        /// failure ends the wait, and the tabs after it do not open.
        #[clap(
            long,
            requires("initial_command"),
            conflicts_with("block_until_exit_success"),
            conflicts_with("block_until_exit")
        )]
        block_until_exit_failure: bool,

        /// Block until the command exits (regardless of exit status) OR its pane has been closed
        ///
        /// The layout needs an empty pane for the command. If it has several tabs, each runs the
        /// command, and the next one opens when the command has succeeded in the one before.
        #[clap(
            long,
            requires("initial_command"),
            conflicts_with("block_until_exit_success"),
            conflicts_with("block_until_exit_failure")
        )]
        block_until_exit: bool,

        #[clap(
            long,
            help = "if set, will create the tab without changing the focus of any client"
        )]
        no_focus: bool,
    },
    /// Move the focused tab in the specified direction. [right|left]
    MoveTab {
        direction: Direction,
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    PreviousSwapLayout {
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    NextSwapLayout {
        /// Target a specific tab by ID
        #[clap(short, long, value_parser)]
        tab_id: Option<TabId>,
    },
    /// Override the layout of the active tab
    OverrideLayout {
        /// Path to the layout file
        #[clap(
            value_parser,
            required_unless_present = "layout_string",
            conflicts_with = "layout_string"
        )]
        layout: Option<PathBuf>,

        /// Raw KDL layout string to use directly (instead of a layout file path)
        #[clap(long, value_parser, conflicts_with = "layout")]
        layout_string: Option<String>,

        /// Default folder to look for layouts
        #[clap(long, value_parser)]
        layout_dir: Option<PathBuf>,

        /// Retain existing terminal panes that do not fit in the layout (default: false)
        #[clap(long)]
        retain_existing_terminal_panes: bool,

        /// Retain existing plugin panes that do not fit with the layout default: false)
        #[clap(long)]
        retain_existing_plugin_panes: bool,

        /// Only apply the layout to the active tab (uses just the first layout tab if it has
        /// multiple)
        #[clap(long)]
        apply_only_to_active_tab: bool,
    },
    /// Query all tab names
    QueryTabNames,
    StartOrReloadPlugin {
        url: String,
        #[clap(short, long, value_parser)]
        configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,
    },
    /// Launch a plugin or focus an existing instance
    ///
    /// On success, the last line is the Plugin ID (format: plugin_<id>).
    /// A configured overlay requires a pane declaration and can return an existing slot's ID.
    /// A Git plugin's ID can arrive while it is still loading.
    ///
    /// An ordinary open prints a "runs headless" line before the ID if the plugin is already
    /// known to be headless. A queued manifest build can return only the ID before compilation
    /// finishes. No headless notice follows. Check yinz plugins list --running --json for the
    /// eventual pane and latest_error fields.
    LaunchOrFocusPlugin {
        #[clap(short, long, value_parser)]
        floating: bool,
        #[clap(short, long, value_parser)]
        in_place: bool,
        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,
        #[clap(short, long, value_parser)]
        move_to_focused_tab: bool,
        url: String,
        #[clap(short, long, value_parser)]
        configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,
        #[clap(short, long, value_parser, help = SKIP_PLUGIN_CACHE_HELP)]
        skip_plugin_cache: bool,
        /// Target a specific tab by ID
        #[clap(long, value_parser, conflicts_with("in_place"))]
        tab_id: Option<TabId>,
    },
    /// Launch a plugin
    ///
    /// On success, the last line is the Plugin ID (format: plugin_<id>).
    /// A configured overlay requires a pane declaration and can return an existing slot's ID.
    /// A Git plugin's ID can arrive while it is still loading.
    ///
    /// An ordinary open prints a "runs headless" line before the ID if the plugin is already
    /// known to be headless. A queued manifest build can return only the ID before compilation
    /// finishes. No headless notice follows. Check yinz plugins list --running --json for the
    /// eventual pane and latest_error fields.
    LaunchPlugin {
        #[clap(short, long, value_parser)]
        floating: bool,
        #[clap(short, long, value_parser)]
        in_place: bool,
        /// Close the replaced pane instead of suspending it (only effective with --in-place)
        #[clap(long, requires("in_place"))]
        close_replaced_pane: bool,
        url: String,
        #[clap(short, long, value_parser)]
        configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,
        #[clap(short, long, value_parser, help = SKIP_PLUGIN_CACHE_HELP)]
        skip_plugin_cache: bool,
        #[clap(
            long,
            help = "if set, will open the plugin pane without changing the focus of any client"
        )]
        no_focus: bool,
        /// Target a specific tab by ID
        #[clap(long, value_parser, conflicts_with("in_place"))]
        tab_id: Option<TabId>,
    },
    RenameSession {
        name: String,
    },
    /// Apply a KDL config fragment to the running session (options, keybinds, hooks, plugins).
    /// Give it as --kdl, --file, or on stdin. Explicit native terminal initial_columns and initial_rows
    /// require --write or a host configuration edit, even when the values already match.
    /// Changing effective native terminal cell_width,
    /// line_height, baseline_offset, underline_offset, underline_thickness,
    /// cursor_trail, cursor_unfocused_hollow, smooth_scrolling, scroll_animation_duration,
    /// scroll_momentum, scroll_momentum_friction, bookmark_swipe, bookmark_swipe_duration,
    /// button_depth, button_pressed_depth,
    /// button_edge, button_font, title_font (and their
    /// _weight, _italic and _size), ligatures/font_ligatures, font_features, padding
    /// (padding, padding_top, padding_right, padding_bottom, padding_left), padding_balance,
    /// padding_color, notch_mode, notch_width, notch_height, tall_tabs, minimum_contrast, opacity,
    /// opacity_mode, blur, background_image or remote_background_images requires --write or
    /// editing the saved configuration/drop-in for file reload. An unsupported unsaved change
    /// refuses the entire fragment, including sibling settings. Omissions and equivalent values
    /// remain valid runtime requests. Underline values are compared with the session's effective
    /// saved files. Invalid fragments and write failures are errors. Native windows apply a
    /// saved change when their file reload succeeds and the edited layer wins.
    Reconfigure {
        /// The fragment itself, eg. 'keybinds { normal { bind "Ctrl y" { NewPane; } } }'
        #[clap(long, value_parser, conflicts_with = "file")]
        kdl: Option<String>,
        /// A file holding the fragment
        #[clap(long, value_parser)]
        file: Option<PathBuf>,
        /// Persist the change. Required for explicit native initial_columns and initial_rows and
        /// effective native cell_width, line_height,
        /// baseline_offset, underline_offset, underline_thickness, cursor_trail,
        /// cursor_unfocused_hollow, smooth_scrolling, scroll_animation_duration,
        /// scroll_momentum, scroll_momentum_friction, bookmark_swipe, bookmark_swipe_duration,
        /// button_depth, button_pressed_depth,
        /// button_edge, button_font, title_font (and their
        /// _weight, _italic and _size), ligatures/font_ligatures, font_features, padding (padding,
        /// padding_top, padding_right, padding_bottom, padding_left), padding_balance,
        /// padding_color, notch_mode, notch_width, notch_height, tall_tabs, minimum_contrast,
        /// opacity, opacity_mode, blur, background_image or remote_background_images changes.
        /// Writes the session's managed drop-in. Settings and keybindings saved there before stay,
        /// except those that the fragment names. A saved binding of a mode also stays when a
        /// shared block names its key.
        /// A keybinds or mode block with clear-defaults=true replaces the saved one whole.
        /// Native windows apply the live change when file reload succeeds and the edited layer
        /// wins. Startup dimensions apply to new windows.
        #[clap(long)]
        write: bool,
    },
    /// Bind a hook point (agent_exit, agent_start, agent_waiting, pane_exit, session_start,
    /// context_menu) to a plugin, or unbind it with an empty url.
    /// The plugin is a url as the config spells it: file:my-hook/plugin.kdl, yinz:agent-exit.
    SetHook {
        /// The hook point, eg. agent_exit
        #[clap(value_parser)]
        point: String,
        /// The plugin url; empty, or left out, unbinds the point
        #[clap(value_parser, default_value = "")]
        url: String,
        /// Persist the binding as well as applying it
        #[clap(long)]
        write: bool,
    },
    /// Show a notification that dismisses itself after a timeout. Its corner and timeout come from
    /// the `notification_position` and `notification_timeout` config options.
    Notify {
        /// The message to show
        text: String,
        /// Focus this terminal pane when the notification is activated (terminal_7 or 7).
        /// Defaults to the calling pane.
        #[clap(long, value_parser = parse_terminal_pane_number)]
        #[serde(default)]
        pane_id: Option<u32>,
    },
    /// Send data to one or more plugins, launch them if they are not running.
    #[clap(override_usage(
r#"
yinz action pipe [OPTIONS] [--] <PAYLOAD>

* Send data to a specific plugin:

yinz action pipe --plugin file:/path/to/my/plugin.kdl --name my_pipe_name -- my_arbitrary_data

* To all running plugins (that are listening):

yinz action pipe --name my_pipe_name -- my_arbitrary_data

* Pipe data into this command's STDIN and get output from the plugin on this command's STDOUT

tail -f /tmp/my-live-logfile | yinz action pipe --name logs --plugin file:/path/to/my-plugin/plugin.kdl | wc -l
"#))]
    Pipe {
        /// Focus a newly auto-launched plugin pane, revealing floating panes when applicable.
        /// Does not focus an existing or already-loading destination.
        #[clap(long, requires("plugin"))]
        #[serde(default)]
        focus_plugin: bool,
        /// The name of the pipe
        #[clap(short, long, value_parser, display_order(1))]
        name: Option<String>,
        /// The data to send down this pipe (if blank, will listen to STDIN)
        payload: Option<String>,

        #[clap(short, long, value_parser, display_order(2))]
        /// Comma-separated key=value arguments for the pipe
        args: Option<PluginUserConfiguration>,
        /// The plugin url (eg. file:/tmp/my-plugin/plugin.kdl) to direct this pipe to, if not specified,
        /// will be sent to running plugins. If specified and not running, the plugin will be
        /// launched floating by default if it declares a pane, without changing focus or
        /// revealing a hidden floating layer; otherwise it runs headless.
        #[clap(short, long, value_parser, display_order(3))]
        plugin: Option<String>,
        /// The plugin configuration (note: the same plugin with different configuration is
        /// considered a different plugin for the purposes of determining the pipe destination)
        #[clap(short('c'), long, value_parser, display_order(4))]
        plugin_configuration: Option<PluginUserConfiguration>,
        /// Plugin configuration as a JSON object of strings. Mutually exclusive with
        /// legacy configuration. Percent sequences are literal; only JSON escapes are decoded.
        /// If repeated, the last JSON object wins.
        #[clap(long, value_name = "JSON", value_parser = parse_configuration_json, conflicts_with = "plugin_configuration")]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        configuration_json: Option<PluginUserConfiguration>,
        /// Launch a new plugin even if one is already running
        #[clap(short('l'), long, display_order(5))]
        force_launch_plugin: bool,
        #[clap(short('s'), long, display_order(6), help = SKIP_PLUGIN_CACHE_HELP)]
        skip_plugin_cache: bool,
        /// If launching a plugin that declares a pane, should it be floating or not, defaults
        /// to floating
        #[clap(short('f'), long, value_parser, display_order(7))]
        floating_plugin: Option<bool>,
        /// If launching a plugin, launch it in-place (on top of the current pane)
        #[clap(
            short('i'),
            long,
            value_parser,
            conflicts_with("floating_plugin"),
            display_order(8)
        )]
        in_place_plugin: Option<bool>,
        /// If launching a plugin, specify its working directory
        #[clap(short('w'), long, value_parser, display_order(9))]
        plugin_cwd: Option<PathBuf>,
        /// If launching a plugin, specify its pane title
        #[clap(short('t'), long, value_parser, display_order(10))]
        plugin_title: Option<String>,
    },
    ListClients,
    /// List all panes in the current session
    ///
    /// Returns: Formatted list of panes (table or JSON) to stdout
    ListPanes {
        /// Include tab information (name, position, ID)
        #[clap(short, long, value_parser)]
        tab: bool,

        /// Include running command information
        #[clap(short, long, value_parser)]
        command: bool,

        /// Include pane state (focused, floating, exited, etc.)
        #[clap(short, long, value_parser)]
        state: bool,

        /// Include geometry (position, size)
        #[clap(short, long, value_parser)]
        geometry: bool,

        /// Include all available fields
        #[clap(short, long, value_parser)]
        all: bool,

        /// Output as JSON
        #[clap(short, long, value_parser)]
        json: bool,
    },
    /// List all tabs with their information
    ///
    /// Returns: Tab information in table or JSON format
    ListTabs {
        /// Include state information (active, fullscreen, sync, floating visibility)
        #[clap(short, long, value_parser)]
        state: bool,

        /// Include dimension information (viewport, display area)
        #[clap(short, long, value_parser)]
        dimensions: bool,

        /// Include pane counts
        #[clap(short, long, value_parser)]
        panes: bool,

        /// Include layout information (swap layout name and dirty state)
        #[clap(short, long, value_parser)]
        layout: bool,

        /// Include all available fields
        #[clap(short, long, value_parser)]
        all: bool,

        /// Output as JSON
        #[clap(short, long, value_parser)]
        json: bool,
    },
    /// Get information about the currently active tab
    ///
    /// Returns: Tab name and ID by default, or full info in JSON
    CurrentTabInfo {
        /// Output as JSON with full TabInfo
        #[clap(short, long, value_parser)]
        json: bool,
    },
    TogglePanePinned {
        /// Target a specific pane by ID (eg. terminal_1, plugin_2, or 3)
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
    },
    /// Stack pane ids
    /// Ids are a space separated list of pane ids.
    /// They should either be in the form of `terminal_<int>` (eg. terminal_1), `plugin_<int>` (eg.
    /// plugin_1) or bare integers in which case they'll be considered terminals (eg. 1 is
    /// the equivalent of terminal_1)
    ///
    /// Example: yinz action stack-panes -- terminal_1 plugin_2 3
    StackPanes {
        #[clap(last(true), required(true))]
        pane_ids: Vec<String>,
    },
    ChangeFloatingPaneCoordinates {
        /// The pane_id of the floating pane, eg.  terminal_1, plugin_2 or 3 (equivalent to
        /// terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: String,
        /// The x coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long)]
        x: Option<String>,
        /// The y coordinates if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(short, long)]
        y: Option<String>,
        /// The width if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long)]
        width: Option<String>,
        /// The height if the pane is floating as a bare integer (eg. 1) or percent (eg. 10%)
        #[clap(long)]
        height: Option<String>,
        /// Whether to pin a floating pane so that it is always on top
        #[clap(long)]
        pinned: Option<bool>,
        /// change this pane to be with/without a border (warning: will make it impossible to move with the
        /// mouse if without a border)
        #[clap(short, long, value_parser)]
        borderless: Option<bool>,
    },
    TogglePaneBorderless {
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: String,
    },
    SetPaneBorderless {
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3)
        #[clap(short, long, value_parser)]
        pane_id: String,
        /// Whether the pane should be borderless (flag present) or bordered (flag absent)
        #[clap(short, long, value_parser)]
        borderless: bool,
    },
    /// Detach from the current session
    Detach,
    /// Switch the theme to dark (uses configured `theme_dark`).
    SetDarkTheme,
    /// Switch the theme to light (uses configured `theme_light`).
    SetLightTheme,
    /// Toggle between dark and light themes (used configured `theme_dark` and `theme_light`)
    ToggleTheme,
    /// Open the session list in the command palette
    OpenSessions,
    /// Run a macro of the configuration. The command palette asks for arguments left out here
    RunMacro {
        /// Name of the macro
        name: String,
        /// Value of an argument. Can be repeated
        #[clap(long = "arg", value_name = "NAME=VALUE", value_parser = parse_macro_arg)]
        args: Vec<(String, String)>,
    },
    /// Switch to a different session
    SwitchSession {
        /// Name of the session to switch to
        name: String,
        /// Optional tab position to focus
        #[clap(long)]
        tab_position: Option<TabNumber>,
        /// Optional pane ID to focus (eg. "terminal_1" for terminal pane with id 1, or "plugin_2" for plugin pane with id 2)
        #[clap(long)]
        pane_id: Option<String>,
        /// Layout to apply when switching to the session (relative paths start at layout-dir).
        /// Without one, a new session gets the default layout
        #[clap(short, long, value_parser, conflicts_with = "layout_string")]
        layout: Option<PathBuf>,
        /// Raw KDL layout string to use directly
        #[clap(long, value_parser, conflicts_with = "layout")]
        layout_string: Option<String>,
        /// Default folder to look for layouts
        #[clap(long, value_parser, requires("layout"))]
        layout_dir: Option<PathBuf>,
        /// Change the working directory when switching
        #[clap(short, long, value_parser)]
        cwd: Option<PathBuf>,
    },
    /// Report what the agent running in a pane is doing. The session carries it on the pane
    /// (PaneInfo.agent), so `yinz events`, plugins and the agents list all see it. Coding-agent
    /// hooks call this with --hook-json and the hook's JSON on stdin.
    AgentReport {
        /// The pane the agent runs in, eg. terminal_1 or 3. Defaults to the current pane resolved through $YINZ_PANE_REF.
        #[clap(long, value_parser)]
        pane_id: Option<String>,
        /// What the agent is: claude, codex, ... Defaults to claude.
        #[clap(long, value_parser)]
        kind: Option<String>,
        /// busy, waiting, idle or exited. Required unless --hook-json or --clear is given.
        #[clap(long, value_parser, conflicts_with_all = ["hook_json", "clear"])]
        state: Option<String>,
        /// A few words on what it is doing, shown beside the state.
        #[clap(long, value_parser)]
        detail: Option<String>,
        /// The folder the agent is working in, when it is not the pane's.
        #[clap(long, value_parser)]
        cwd: Option<PathBuf>,
        /// Read a Claude Code, Codex or Muse hook event (JSON) from stdin and report what it means. An event
        /// that says nothing about the agent's state reports nothing.
        #[clap(long, conflicts_with = "clear")]
        hook_json: bool,
        /// The pane no longer runs an agent.
        #[clap(long)]
        clear: bool,
        /// The id of the run record you are keeping for this agent, so a warp to another
        /// session can find it again. Agents that report a session id of their own need
        /// nothing here; a script keeping its own history does. Omitting it leaves whatever
        /// the pane already carries alone.
        #[clap(long, value_parser, conflicts_with = "clear")]
        run_id: Option<String>,
    },
    /// Set the default foreground/background color of a pane
    SetPaneColor {
        /// The pane_id of the pane, eg. terminal_1, plugin_2 or 3 (equivalent to terminal_3).
        /// Defaults to the current pane resolved through $YINZ_PANE_REF.
        #[clap(short, long, value_parser)]
        pane_id: Option<String>,
        /// Foreground color (e.g. "#00e000", "rgb:00/e0/00")
        #[clap(long, value_parser)]
        fg: Option<String>,
        /// Background color (e.g. "#001a3a", "rgb:00/1a/3a")
        #[clap(long, value_parser)]
        bg: Option<String>,
        /// Reset pane colors to terminal defaults
        #[clap(long, value_parser, conflicts_with_all(&["fg", "bg"]))]
        reset: bool,
    },
}

#[cfg(test)]
#[path = "unit/args_tests.rs"]
pub(crate) mod tests;

/// Native terminal options. The default command continues to use the current terminal.
#[derive(Debug, Parser, Clone, Default, Serialize, Deserialize)]
pub struct TerminalArgs {
    /// Session name, local or on the --remote host. With neither a name nor --index, attach to the
    /// only running session, choose among several, or create one if none exist. Bare terminal
    /// also offers sessions on remembered SSH hosts.
    pub session_name: Option<String>,
    /// Override session configuration for this local invocation.
    #[clap(subcommand)]
    #[serde(default)]
    pub options: Option<Box<SessionCommand>>,
    /// Zero-based index of a responding local session, oldest socket modification time first
    #[clap(long, value_name = "N", conflicts_with_all = ["session_name", "create"])]
    pub index: Option<usize>,
    /// Create the named session if it does not exist (on the --remote host with --remote).
    #[clap(short, long)]
    pub create: bool,
    /// Run held startup commands when restoring an explicitly named local checkpoint.
    #[clap(long, conflicts_with = "index")]
    #[serde(default)]
    pub force_run_commands: bool,
    /// Start a new local session in this directory (not with --remote).
    #[clap(long)]
    pub working_directory: Option<std::path::PathBuf>,
    /// Open windowed, maximized, fullscreen, or using the remembered size.
    #[clap(long, value_parser = parse_native_startup_mode)]
    pub startup_mode: Option<yinz_types::input::native_terminal::StartupMode>,
    #[clap(long, hide = true)]
    pub headless: bool,
    #[clap(long, hide = true)]
    pub record: Option<std::path::PathBuf>,
    #[clap(long, hide = true, value_parser = clap::value_parser!(u16).range(1..=4096))]
    pub rows: Option<u16>,
    #[clap(long, hide = true, value_parser = clap::value_parser!(u16).range(1..=4096))]
    pub cols: Option<u16>,
    #[clap(long, hide = true)]
    pub duration_secs: Option<u64>,
}

impl TerminalArgs {
    fn misplaced_option_hint(&self, flag: &str, remote: bool) -> Option<String> {
        let hint = match flag {
            "--session" | "-s" if remote => "use the session name after `terminal --remote HOST` and configure the session on the remote host",
            "--session" | "-s" if self.session_options() == Some(&CliOptions::default()) => {
                if self.session_name.is_some() {
                    "move the session selector and its value before `terminal` and remove both the positional session name and the empty `options` command"
                } else {
                    "to select that session, move --session and its value before `terminal` and remove the lone `options` session name from your original command"
                }
            },
            "--session" | "-s" => "move --session and its value before `terminal` in your original command. Use it as the only destination selector",
            "--layout" | "-l" if remote => "configure the session layout on the remote host",
            "--layout" | "-l" => "move --layout and its value before `terminal` in your original command",
            "--startup-mode" => "move --startup-mode and its value before `options` in your original command",
            "--create" | "-c" if remote => "to create a remote session, use `yinz terminal --remote HOST --create NAME` and configure the session on the remote host",
            "--create" | "-c" if self.index.is_some() => return Some(format!(
                "first remove the trailing {flag}, keeping your session options. Retry to attach by index. To create a named session, also replace --index and its value with --create NAME before retrying"
            )),
            "--create" | "-c" => return Some(format!("put --create before options, as in `{TERMINAL_CREATE_EXAMPLE}`")),
            _ => return None,
        };
        Some(hint.to_owned())
    }

    pub fn session_options(&self) -> Option<&CliOptions> {
        let SessionCommand::Options(options) = self.options.as_deref()?;
        Some(options)
    }

    pub fn opening_size(&self) -> yinz_types::pane_size::Size {
        yinz_types::pane_size::Size {
            rows: usize::from(self.rows.unwrap_or(40)),
            cols: usize::from(self.cols.unwrap_or(120)),
        }
    }
}

fn parse_named_startup(
    value: &str,
) -> Result<yinz_runtime::session_checkpoint::NamedStartup, String> {
    serde_json::from_str(value).map_err(|error| error.to_string())
}

fn parse_native_startup_mode(
    value: &str,
) -> Result<yinz_types::input::native_terminal::StartupMode, String> {
    value
        .parse()
        .map_err(|_| "expected windowed, maximized, fullscreen, or remember".to_owned())
}
