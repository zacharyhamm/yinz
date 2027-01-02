#![forbid(unsafe_code)]

pub mod os_input_output;

#[path = "os_input_output_unix.rs"]
mod os_input_output_unix;

#[cfg(target_os = "windows")]
compile_error!("Yinz does not support Windows");

pub mod cli_client;
mod client_loop;
pub mod links;
pub mod session_target;
pub mod update;
pub use client_loop::ClientOutcome;
pub use startup_signals::INTERRUPTED_EXIT_STATUS;
mod command_is_executing;
mod host_transport;
mod input_handler;
mod nested_reannounce;
mod quit_deadline;
mod render_budget;
mod router;
pub mod screensaver;
pub mod splash;
mod startup;
mod startup_signals;
mod stdin_ansi_parser;
mod stdin_handler;
mod terminal_escapes;

use log::info;
use std::collections::BTreeSet;
use std::env::current_exe;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::logging::startup_stage;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TabNumber;

use crate::terminal_escapes::{
    announce_nested, claim_terminal, say_bye, write_seqs, ClientTeardown, CLEAR_SCREEN,
    DISABLE_VISIBILITY_REPORTS, ENABLE_BRACKETED_PASTE, ENABLE_FOCUS_REPORTING,
};

use crate::startup_signals::StartupSignalGuard;
use crate::stdin_ansi_parser::{AnsiStdinInstruction, StdinAnsiParser, SyncOutput};
use crate::{
    command_is_executing::CommandIsExecuting, input_handler::input_loop,
    os_input_output::ClientOsApi, stdin_handler::stdin_loop,
};
use yinz_cli::args::CliArgs;
use yinz_key_codec::vendored::termwiz::input::InputEvent;
use yinz_runtime::channels;
use yinz_runtime::channels::ChannelWithContext;
use yinz_runtime::channels::Shutdown;
use yinz_runtime::envs;
use yinz_runtime::errors::ErrorInstruction;
use yinz_types::envs::EnvironmentVariables;
use yinz_types::keys::{KeyModifier, KeyWithModifier};
use {
    yinz_config::config::Config, yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ExitReason,
    yinz_ipc::ipc::ServerToClientMsg, yinz_runtime::RuntimePaths, yinz_types::data::ClientId,
    yinz_types::data::LayoutInfo, yinz_types::data::SessionConnection,
    yinz_types::input::options::Options,
};

/// Instructions related to the client-side application
///
/// `IntoStaticStr` yields the variant name that [`ClientInstruction::label`] reports in panic and
/// error contexts.
#[derive(Debug, Clone, strum_macros::IntoStaticStr)]
pub(crate) enum ClientInstruction {
    Error(String),
    FromServer(u64, Box<ClientInstruction>),
    ServerReaderDrained(u64),
    TerminalQueriesReady(Option<u64>),
    ClipboardDrainTimedOut,
    Render(String),
    ClipboardUpdate(String),
    DesktopNotification(String),
    OpenUrl(String),
    UnblockInputThread,
    Exit(ExitReason),
    Connected {
        signal_quit: bool,
        window_visibility: bool,
        update_protocol: u32,
        server_version: String,
        server_host: String,
    },
    Log(Vec<String>),
    LogError(Vec<String>),
    SwitchSession(SessionConnection),
    SessionRequest(yinz_types::session_destination::Request),
    UpdateRequest(yinz_types::update_client::Request),
    SetSynchronizedOutput(Option<SyncOutput>),
    /// Whether the terminal can report its own visibility.
    SetVisibilityReports(bool),
    /// What the terminal reported about its own window.
    SetWindowVisibility(bool),
    UnblockCliPipeInput(()), // String -> pipe name
    CliPipeOutput((), ()),   // String -> pipe name, String -> output
    QueryTerminalSize,
    RenamedSession(SessionName), // String -> new session name
    ConfigFileUpdated,
    UserActivity,
    RepaintComplete,
    SetMouseMode(bool),
    SetPixelMotion(yinz_types::pointer::WantedMotion),
    /// Server asked us to forward `query_bytes` to the host terminal and
    /// collect the reply bytes into the window identified by `token`.
    ForwardQueryToHost {
        token: u32,
        query_bytes: Vec<u8>,
        resolve_async: bool,
    },
    EmitNestedSessionFrame(Vec<u8>),
}

impl From<ServerToClientMsg> for ClientInstruction {
    fn from(instruction: ServerToClientMsg) -> Self {
        match instruction {
            ServerToClientMsg::Exit { exit_reason } => ClientInstruction::Exit(exit_reason),
            ServerToClientMsg::NativeUpdateGrant(_)
            | ServerToClientMsg::NativeTransitionDecision(_)
            | ServerToClientMsg::NativeUpdateBaseline { .. }
            | ServerToClientMsg::NativeUpdateProjectionRefused(_) => ClientInstruction::Error(
                "Unexpected provisional update message on an ANSI connection".into(),
            ),
            ServerToClientMsg::NativeRenderResult(_) | ServerToClientMsg::RenderFrame { .. } => {
                ClientInstruction::UnblockInputThread
            },
            ServerToClientMsg::Render { content } => ClientInstruction::Render(content),
            ServerToClientMsg::UnblockInputThread => ClientInstruction::UnblockInputThread,
            ServerToClientMsg::Connected {
                signal_quit,
                window_visibility,
                update_protocol,
                server_version,
                server_host,
                ..
            } => ClientInstruction::Connected {
                signal_quit,
                window_visibility,
                update_protocol,
                server_version,
                server_host,
            },
            ServerToClientMsg::Log { lines } => ClientInstruction::Log(lines),
            ServerToClientMsg::LogError { lines } => ClientInstruction::LogError(lines),
            ServerToClientMsg::WarpAdoptionFailed(failure) => {
                ClientInstruction::LogError(vec![failure.message])
            },
            ServerToClientMsg::UpdateRequest(request) => ClientInstruction::UpdateRequest(request),
            ServerToClientMsg::SessionUpdateReply(_) => ClientInstruction::UnblockInputThread,
            ServerToClientMsg::SessionRequest(request) => {
                ClientInstruction::SessionRequest(request)
            },
            ServerToClientMsg::SwitchSession { connect_to_session } => {
                ClientInstruction::SwitchSession(connect_to_session)
            },
            ServerToClientMsg::UnblockCliPipeInput { .. } => {
                ClientInstruction::UnblockCliPipeInput(())
            },
            ServerToClientMsg::CliPipeOutput { .. } => ClientInstruction::CliPipeOutput((), ()),
            ServerToClientMsg::QueryTerminalSize => ClientInstruction::QueryTerminalSize,
            ServerToClientMsg::RenamedSession { name } => ClientInstruction::RenamedSession(name),
            ServerToClientMsg::SetMouseMode { enabled } => ClientInstruction::SetMouseMode(enabled),
            ServerToClientMsg::SetPixelMotion(wanted) => ClientInstruction::SetPixelMotion(wanted),
            ServerToClientMsg::ClipboardUpdate { content } => {
                ClientInstruction::ClipboardUpdate(content)
            },
            ServerToClientMsg::OpenUrl { url } => ClientInstruction::OpenUrl(url),
            ServerToClientMsg::DesktopNotification { content } => {
                ClientInstruction::DesktopNotification(content)
            },
            ServerToClientMsg::RepaintComplete => ClientInstruction::RepaintComplete,
            ServerToClientMsg::ConfigFileUpdated => ClientInstruction::ConfigFileUpdated,
            ServerToClientMsg::ForwardQueryToHost {
                token,
                query_bytes,
                resolve_async,
            } => ClientInstruction::ForwardQueryToHost {
                token,
                query_bytes,
                resolve_async,
            },
            ServerToClientMsg::EmitNestedSessionFrame { payload_bytes } => {
                ClientInstruction::EmitNestedSessionFrame(payload_bytes)
            },
            // Subscribe-only messages — not handled by regular interactive clients
            ServerToClientMsg::PaneRenderUpdate { .. } => ClientInstruction::UnblockInputThread,
            ServerToClientMsg::SubscribedPaneClosed { .. } => ClientInstruction::UnblockInputThread,
            ServerToClientMsg::AgentControl(_)
            | ServerToClientMsg::DataResponse { .. }
            | ServerToClientMsg::PluginResponse { .. }
            | ServerToClientMsg::AgentReportAccepted { .. }
            | ServerToClientMsg::AgentReportRetry { .. }
            | ServerToClientMsg::KillSessionComplete { .. }
            | ServerToClientMsg::SessionRun(_)
            | ServerToClientMsg::KillSessionProgress => ClientInstruction::UnblockInputThread,
            ServerToClientMsg::EventUpdate { .. } => ClientInstruction::UnblockInputThread,
        }
    }
}

impl ClientInstruction {
    /// The variant name panic and error reports show for this instruction (`main_thread:
    /// Render`). A message tagged with its server reader's generation is labelled by the
    /// message it carries.
    pub(crate) fn label(&self) -> &'static str {
        match self {
            ClientInstruction::FromServer(_, instruction) => instruction.label(),
            other => other.into(),
        }
    }
}

impl ErrorInstruction for ClientInstruction {
    fn error(err: String) -> Self {
        ClientInstruction::Error(err)
    }
}

/// Hand the terminal back before the default panic handler prints.
///
/// The terminal is now claimed - raw mode, alternate screen, kitty keyboard - before the server is
/// spawned and the socket connected, so the stretch before the real panic hook (which needs the
/// client's channels) is long enough to be worth guarding. It restores all of it and then defers to
/// whatever hook was already installed, so the panic message and backtrace land on the screen the
/// user is left looking at rather than on an alternate screen that is never popped.
fn install_early_terminal_panic_guard(teardown: ClientTeardown) {
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(
            "startup trace: client panic location={:?}\n{}",
            info.location(),
            std::backtrace::Backtrace::force_capture()
        );
        teardown.restore_startup(None);
        previous_hook(info);
    }));
}

/// Why the server could not be started and how to fix it, without an `Error:` prefix: callers that
/// print a prefix of their own add it.
pub fn spawn_server_failure_message(e: &io::Error) -> String {
    format!(
        "failed to start the Yinz server process:\n\n\
         Reason: {}\n\n\
         This can happen if the Yinz binary cannot be executed, or if the server \
         could not create its session socket - for example due to a permission issue \
         in the socket directory.\n\
         To fix a socket directory issue, set a writable socket directory, eg.:\n  \
         YINZ_SOCKET_DIR=/tmp/yinz-$USER yinz",
        e
    )
}

/// Create a private socket directory, or explain how to select a safe location.
fn prepare_socket_dir(sock_dir: &Path) -> std::result::Result<(), String> {
    yinz_runtime::shared::ensure_secure_dir(sock_dir).map_err(|e| {
        format!(
            "Error: failed to secure the Yinz socket directory:\n  {}\n\n\
             Reason: {:#}\n\n\
             This usually means the directory (or one of its parents) is owned by \
             another user, is shared, or is not writable - for example if Yinz was previously \
             run with `sudo`, or if $XDG_RUNTIME_DIR points to a directory you do not \
             own.\nTo fix this, remove or correct the offending directory, or set a \
             writable socket directory, eg.:\n  YINZ_SOCKET_DIR=/tmp/yinz-$USER yinz",
            sock_dir.display(),
            e
        )
    })
}

/// The socket path for `session_name`, with the socket directory prepared first.
///
/// Exits with a startup diagnostic when the directory cannot be prepared or the path is too
/// long: through `teardown` when the terminal has been claimed, on stderr otherwise. Every
/// client that connects to a session by name goes through here, so a socket directory that
/// cannot be used produces the same message from `yinz action` as from `yinz attach`.
pub(crate) fn ipc_pipe_for_session(
    paths: &RuntimePaths,
    session_name: &SessionName,
    teardown: Option<ClientTeardown>,
) -> PathBuf {
    if let Err(message) = prepare_socket_dir(paths.socket_dir()) {
        ClientTeardown::exit_after_startup_error(teardown, message);
    }
    paths.socket_path(session_name).unwrap_or_else(|error| {
        ClientTeardown::exit_after_startup_error(
            teardown,
            format!("Error: invalid IPC socket path: {error:#}\nCheck the session name and YINZ_SOCKET_DIR."),
        )
    })
}

/// Turns output post-processing on for as long as it is held, and puts back what was there before.
///
/// The child spawned inside this window inherits our terminal, and can print setup errors to it
/// before it daemonizes; without `ONLCR` those staircase down the screen. Only the output side is
/// touched - dropping back to cooked mode here would let the host's replies to the queries we have
/// already written echo onto the alternate screen, which is the very thing raw mode is on for.
///
/// The previous bits are restored rather than cleared: a raw-mode client gets them cleared again,
/// and a caller that never left cooked mode, such as `yinz terminal` launched from a shell, keeps
/// its shell's output processing. Without a terminal it does nothing.
struct OutputProcessingRestored<Fd: std::os::fd::AsFd> {
    fd: Fd,
    previous: Option<nix::sys::termios::OutputFlags>,
}

impl OutputProcessingRestored<io::Stdin> {
    fn around_a_child() -> Self {
        Self::on(io::stdin())
    }
}

impl<Fd: std::os::fd::AsFd> OutputProcessingRestored<Fd> {
    fn on(fd: Fd) -> Self {
        let previous = crate::os_input_output_unix::output_processing(&fd)
            .inspect_err(|e| log::debug!("could not read OPOST on the controlling terminal: {e}"))
            .ok();
        if previous.is_some() {
            crate::os_input_output_unix::set_output_processing_on(
                &fd,
                nix::sys::termios::OutputFlags::OPOST | nix::sys::termios::OutputFlags::ONLCR,
            );
        }
        Self { fd, previous }
    }
}

impl<Fd: std::os::fd::AsFd> Drop for OutputProcessingRestored<Fd> {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            crate::os_input_output_unix::set_output_processing_on(&self.fd, previous);
        }
    }
}

/// Spawn the Yinz server process.
///
/// On Unix the server daemonizes (double-fork) inside start_server(), so
/// the intermediate child exits immediately and `cmd.status()` returns.
pub fn spawn_server(
    socket_path: &Path,
    debug: bool,
    session_name: &SessionName,
    env: &EnvironmentVariables,
) -> io::Result<()> {
    spawn_server_with_termios(socket_path, debug, session_name, env, None)
}

/// Spawn with a same-platform terminal snapshot; `Some(&None)` explicitly selects defaults.
pub fn spawn_server_with_termios(
    socket_path: &Path,
    debug: bool,
    session_name: &SessionName,
    env: &EnvironmentVariables,
    termios: Option<&Option<yinz_runtime::termios::WireTermios>>,
) -> io::Result<()> {
    let mut cmd = startup_stage("client.server_command", || {
        server_command(socket_path, debug, session_name, env, termios)
    })?;
    let status = {
        let _output_processing = OutputProcessingRestored::around_a_child();
        let mut child = startup_stage("client.server_spawn", || cmd.spawn())?;
        log::info!(
            "startup trace: server launcher_pid={} socket={socket_path:?}",
            child.id()
        );
        startup_stage("client.server_wait", || child.wait())?
    };
    log::info!("startup trace: server launcher status={status}");
    if status.success() {
        Ok(())
    } else {
        let msg = "Process returned non-zero exit code";
        let err_msg = match status.code() {
            Some(c) => format!("{}: {}", msg, c),
            None => msg.to_string(),
        };
        Err(io::Error::other(err_msg))
    }
}

/// Wait only for our direct launcher. The daemon owns its own socket and lifetime.
pub fn spawn_named_server(
    socket: &Path,
    debug: bool,
    selection: &yinz_runtime::session_checkpoint::NamedStartup,
    env: &EnvironmentVariables,
    deadline: std::time::Instant,
    guard: &mut Option<std::fs::File>,
) -> io::Result<()> {
    let mut command = server_command(
        socket,
        debug,
        &selection.name.clone().into(),
        env,
        Some(&None),
    )?;
    command
        .arg("--named-native-startup")
        .arg(serde_json::to_string(selection).map_err(io::Error::other)?);
    let _output_processing = OutputProcessingRestored::around_a_child();
    let child = command.spawn()?;
    log::info!(
        "startup trace: server launcher_pid={} socket={socket:?}",
        child.id()
    );
    wait_named_launcher(child, deadline, guard)
}

fn wait_named_launcher(
    mut child: std::process::Child,
    deadline: std::time::Instant,
    guard: &mut Option<std::fs::File>,
) -> io::Result<()> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(io::Error::other(format!(
                    "server launcher exited with {status}"
                )))
            },
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(
                deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .min(std::time::Duration::from_millis(10)),
            ),
            result => {
                drop(guard.take());
                let _ = child.kill();
                child.wait()?;
                result?;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for server launcher",
                ));
            },
        }
    }
}

fn server_command(
    socket_path: &Path,
    debug: bool,
    session_name: &SessionName,
    env: &EnvironmentVariables,
    termios: Option<&Option<yinz_runtime::termios::WireTermios>>,
) -> io::Result<Command> {
    let mut cmd = Command::new(current_exe()?);
    cmd.arg("--server").arg(socket_path);
    cmd.envs(env.inner())
        .envs(envs::child_session_env(session_name));
    if let Some(termios) = termios {
        cmd.arg("--server-termios")
            .arg(serde_json::to_string(termios).map_err(io::Error::other)?);
    }
    if debug {
        cmd.arg("--debug");
    }
    Ok(cmd)
}

#[derive(Debug, Clone)]
pub enum ClientInfo {
    Attach(SessionName, Options),
    Remote {
        host: String,
        name: SessionName,
        socket: PathBuf,
        cancelled: Arc<AtomicBool>,
    },
    New(SessionName, Option<LayoutInfo>, Option<PathBuf>), // PathBuf -> explicit cwd
    Resurrect(SessionName, PathBuf, bool, Option<PathBuf>), // (name, path_to_layout, force_run_commands, cwd)
    RemoteWatch(session_target::SessionTarget),
    Watch(SessionName, Options), // Watch mode (read-only)
}

impl ClientInfo {
    pub fn get_session_name(&self) -> &SessionName {
        match self {
            Self::Attach(name, _) => name,
            Self::Remote { name, .. } => name,
            Self::New(name, _layout_info, _layout_cwd) => name,
            Self::Resurrect(name, _, _, _) => name,
            Self::Watch(name, _) => name,
            Self::RemoteWatch(target) => &target.name,
        }
    }
    pub fn set_layout_info(&mut self, new_layout_info: LayoutInfo) {
        if let ClientInfo::New(_, layout_info, _) = self {
            *layout_info = Some(new_layout_info)
        }
    }
    pub fn set_cwd(&mut self, new_cwd: PathBuf) {
        match self {
            ClientInfo::New(_, _, cwd) => *cwd = Some(new_cwd),
            ClientInfo::Resurrect(_, _, _, cwd) => *cwd = Some(new_cwd),
            _ => {},
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum InputInstruction {
    FromGeneration((u64, bool), Box<InputInstruction>),
    SetMouseMode(bool),
    /// Whether the server wants pointer motion inside a cell.
    SetPixelMotion(yinz_types::pointer::WantedMotion),
    KeyEvent(InputEvent, Vec<u8>),
    KeyWithModifierEvent(KeyWithModifier, Vec<u8>, bool), // bool = is_kitty_keyboard_protocol
    AnsiStdinInstructions(Vec<AnsiStdinInstruction>),
    DesktopNotificationResponse(Vec<u8>),
    /// The continuous host-reply parser closed a forwarding window (barrier
    /// reply seen or timeout fired). Payload is the accumulated raw bytes
    /// to ship to the server.
    ForwardedReplyFromHostComplete {
        token: u32,
        reply_bytes: Vec<u8>,
    },
    NestedSessionFrameFromHost(Vec<u8>),
    /// The host terminal gained (`true`) or lost (`false`) keyboard focus.
    HostTerminalFocusChanged(bool),
    /// Which modifier keys the host says are physically down, sent when the set changes.
    ///
    /// Only ever non-empty on a terminal asked for `REPORT_ALL_KEYS_AS_ESCAPE_CODES`, which is
    /// the only way a modifier key on its own is ever reported at all.
    ModifiersHeldChanged(BTreeSet<KeyModifier>),
    Exit,
}
impl InputInstruction {
    fn with_server_generation(self, generation: Option<u64>) -> Self {
        match generation {
            Some(origin) => Self::FromGeneration((origin, true), Box::new(self)),
            None => self,
        }
    }
}

/// Retains an optional startup cancellation guard until client signal handling takes over.
#[allow(clippy::too_many_arguments)]
/// `paths` are this process's resolved paths: the socket dir, config search and log file.
pub fn start_client(
    paths: Arc<RuntimePaths>,
    os_input: Box<dyn ClientOsApi>,
    cli_args: CliArgs,
    config: Config,          // saved to disk (or default?)
    config_options: Options, // CLI options merged into (getting priority over) saved config options
    info: ClientInfo,
    tab_number_to_focus: Option<TabNumber>,
    pane_id_to_focus: Option<yinz_types::pane_id::PaneId>,
    is_a_reconnect: bool,
    start_detached_and_exit: bool,
    cancellation: Option<remote_sessions::StartupCancellation>,
) -> ClientOutcome {
    // Update resumes already carry the effective local configuration. Reloading
    // it here could fail after a disk edit, before we use the captured state.
    let local_config = if is_a_reconnect || cli_args.update_source_client.is_some() {
        Ok(session_switch::LocalConfig {
            config: config.clone(),
            options: config_options.clone(),
        })
    } else {
        session_switch::LocalConfig::load(&cli_args, &paths)
    };
    let local_config = match local_config {
        Ok(config) => config,
        Err(error) => {
            let exit_msg = format!("{error:#}");
            ClientTeardown::new(
                os_input.get_terminal_size().rows,
                config_options.support_kitty_keyboard_protocol != Some(false),
            )
            .restore(&*os_input, &exit_msg);
            return ClientOutcome {
                exit_msg,
                exit_status: 1,
                reconnect_to_session: None,
                prepared_connection: None,
                restart: None,
            };
        },
    };
    start_client_with_local_config(
        paths,
        os_input,
        cli_args,
        config,
        config_options,
        (local_config.config, local_config.options),
        info,
        tab_number_to_focus,
        pane_id_to_focus,
        is_a_reconnect,
        start_detached_and_exit,
        cancellation,
    )
}

/// Reuse setup's configuration without the launch layout for later session switches.
pub fn start_client_with_local_config(
    paths: Arc<RuntimePaths>,
    os_input: Box<dyn ClientOsApi>,
    mut cli_args: CliArgs,
    config: Config,
    config_options: Options,
    (local_config, local_options): (Config, Options),
    mut info: ClientInfo,
    mut tab: Option<TabNumber>,
    mut pane: Option<yinz_types::pane_id::PaneId>,
    mut reconnect: bool,
    start_detached_and_exit: bool,
    mut cancellation: Option<remote_sessions::StartupCancellation>,
) -> ClientOutcome {
    let mut local_config = session_switch::LocalConfig {
        config: local_config,
        options: local_options,
    };
    let mut prepared = None;
    let mut coordinated = false;
    let terminal_input = os_input.terminal_input();
    loop {
        let remote_host = match &info {
            ClientInfo::Remote { host, .. } => Some(host.clone()),
            _ => None,
        };
        let mut outcome = run_client(
            paths.clone(),
            os_input.clone(),
            cli_args.clone(),
            if coordinated {
                local_config.config.clone()
            } else {
                config.clone()
            },
            if coordinated {
                local_config.options.clone()
            } else {
                config_options.clone()
            },
            info,
            tab,
            pane,
            reconnect,
            start_detached_and_exit,
            prepared.take(),
            &terminal_input,
            coordinated,
            &mut local_config,
            cancellation.take(),
        );
        if let Some(restart) = outcome.restart.take() {
            remote_sessions::set_forward(None);
            match restart.exec() {
                Ok(()) => unreachable!("successful exec replaces the process"),
                Err(error) => {
                    log::error!(
                        "Client replacement failed; reconnecting the existing client: {error:#}"
                    );
                    eprintln!("Client replacement failed; reconnecting this client. Restart it manually when convenient: {error:#}");
                    outcome.exit_status = match update::run_resume_with_os(
                        paths.clone(),
                        restart.resume,
                        false,
                        os_input.clone(),
                    ) {
                        Ok(status) => status,
                        Err(error) => {
                            outcome.exit_msg = format!("{error:#}");
                            1
                        },
                    };
                    return outcome;
                },
            }
        }
        if let Some(connection) = outcome.prepared_connection.take() {
            cli_args.update_resume = None;
            cli_args.update_source_client = None;
            cli_args.forget_start_layout();
            info = match &connection.machine {
                yinz_types::session_destination::Destination::Remote(host) => ClientInfo::Remote {
                    host: host.clone(),
                    name: SessionName::new(&connection.name),
                    socket: PathBuf::new(),
                    cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                },
                _ => ClientInfo::Attach(
                    SessionName::new(&connection.name),
                    local_config.options.clone(),
                ),
            };
            prepared = Some(connection);
            coordinated = true;
            tab = None;
            pane = None;
            reconnect = true;
            continue;
        }
        // Startup callers retain their existing local create/layout behavior until a cross-machine handoff.
        if !coordinated || outcome.reconnect_to_session.is_none() {
            if coordinated {
                remote_sessions::set_forward(None);
            }
            return outcome;
        }
        let target = outcome
            .reconnect_to_session
            .take()
            .expect("reconnect target");
        tab = target.tab_position;
        pane = target.pane_id;
        cli_args.update_resume = None;
        cli_args.update_source_client = None;
        cli_args.forget_start_layout();
        reconnect = true;
        if remote_host.is_none() {
            local_config.reload(&cli_args, &paths);
        }
        match session_switch::legacy_reconnect(
            &paths,
            target,
            remote_host,
            &local_config.options,
            &*os_input,
            &local_config.config.env,
        ) {
            Ok((next, guard)) => {
                info = next;
                cancellation = guard;
            },
            Err(outcome) => return outcome,
        }
    }
}

fn run_client(
    paths: Arc<RuntimePaths>,
    mut os_input: Box<dyn ClientOsApi>,
    cli_args: CliArgs,
    config: Config,          // saved to disk (or default?)
    config_options: Options, // CLI options merged into (getting priority over) saved config options
    info: ClientInfo,
    tab_number_to_focus: Option<TabNumber>,
    pane_id_to_focus: Option<yinz_types::pane_id::PaneId>,
    is_a_reconnect: bool,
    start_detached_and_exit: bool,
    mut prepared: Option<session_switch::PreparedConnection>,
    terminal_input: &os_input_output::TerminalInput,
    coordinated: bool,
    local_config: &mut session_switch::LocalConfig,
    mut cancellation: Option<remote_sessions::StartupCancellation>,
) -> ClientOutcome {
    let is_remote = matches!(&info, ClientInfo::Remote { .. });
    let remote_host = match &info {
        ClientInfo::Remote { host, .. } => Some(host.clone()),
        _ => None,
    };
    let startup_started = std::time::Instant::now();
    let own_session_name = info.get_session_name().to_owned();
    let kind = match &info {
        ClientInfo::New(..) => "new",
        ClientInfo::Attach(..) | ClientInfo::Remote { .. } => "attach",
        ClientInfo::Resurrect(..) => "resurrect",
        ClientInfo::Watch(..) | ClientInfo::RemoteWatch(..) => "watch",
    };
    log::info!("startup trace: client session={own_session_name:?} kind={kind} detached={start_detached_and_exit} reconnect={is_a_reconnect}");
    if start_detached_and_exit {
        start_server_detached(&paths, os_input, cli_args, config, config_options, info);
        return ClientOutcome {
            exit_msg: String::new(),
            exit_status: 0,
            reconnect_to_session: None,
            prepared_connection: None,
            restart: None,
        };
    }
    crate::terminal_escapes::reset_output_abandonment();
    info!("Starting Yinz client!");

    let explicitly_disable_kitty_keyboard_protocol = config_options
        .support_kitty_keyboard_protocol
        .map(|e| !e)
        .unwrap_or(false);
    // Opt-in, and only meaningful with the protocol on at all: the flags that report a modifier
    // key on its own also stop the terminal sending composed text. See
    // `ENTER_KITTY_KEYBOARD_MODE_WITH_MODIFIERS`.
    let report_modifier_keys = config_options.report_modifier_keys.unwrap_or(false)
        && !explicitly_disable_kitty_keyboard_protocol;
    // An explicit setting is the user's call either way - among other things it is the escape
    // hatch for a mosh fork that does pass graphics through. Unset, the default is "yes, unless
    // we can see we are behind something that would only mangle it".
    let support_kitty_graphics_protocol = config_options
        .support_kitty_graphics_protocol
        .unwrap_or_else(|| !host_transport::host_swallows_kitty_graphics());
    let terminal_teardown = ClientTeardown::at_startup(!explicitly_disable_kitty_keyboard_protocol);
    // Both of these cover the same stretch: the terminal is claimed before the server is spawned
    // and the socket connected, while the real panic hook (which needs channels that do not exist
    // yet) and the real signal listener are still some way off. A panic or a Ctrl-C in between
    // would otherwise hand the shell back raw, on an alternate screen.
    let mut startup_signal_guard = None;
    if os_input.should_install_panic_hook() {
        install_early_terminal_panic_guard(terminal_teardown);
        startup_signal_guard = StartupSignalGuard::arm(terminal_teardown);
    }
    let interrupted = cancellation
        .as_ref()
        .is_some_and(remote_sessions::StartupCancellation::is_cancelled)
        || matches!(&info, ClientInfo::Remote { cancelled, .. } if cancelled.load(Ordering::Acquire));
    if interrupted {
        if let Some(guard) = startup_signal_guard.take() {
            guard.disarm();
        }
        if coordinated {
            terminal_teardown.restore(&*os_input, "Interrupted while starting up");
        }
        return ClientOutcome {
            exit_msg: "Interrupted while starting up".to_owned(),
            exit_status: INTERRUPTED_EXIT_STATUS,
            reconnect_to_session: None,
            prepared_connection: None,
            restart: None,
        };
    }
    if startup_signal_guard.is_some() {
        cancellation.take();
    }
    startup_stage("client.claim_terminal", || {
        claim_terminal(
            &mut *os_input,
            !explicitly_disable_kitty_keyboard_protocol,
            report_modifier_keys,
            is_a_reconnect,
        )
    });

    let full_screen_ws = startup_stage("client.terminal_size", || os_input.get_terminal_size());
    let splash = if is_a_reconnect {
        None
    } else {
        crate::splash::show(&*os_input, full_screen_ws, &config, &config_options).unwrap_or_else(
            |e| ClientTeardown::exit_after_startup_error(Some(terminal_teardown), e.to_string()),
        )
    };
    log::info!("startup trace: terminal rows={} cols={} kitty_keyboard={} kitty_graphics={support_kitty_graphics_protocol}", full_screen_ws.rows, full_screen_ws.cols, !explicitly_disable_kitty_keyboard_protocol);

    let startup = crate::startup::StartupContext::attached(
        &paths,
        &cli_args,
        &config_options,
        &config.env,
        full_screen_ws,
        terminal_teardown,
    );
    // A previous destination has stopped its supervisor. Release that gate before
    // sending the next attachment's first message or its prepared connection's resize.
    if let Err(error) = os_input.set_remote_recovery(None) {
        ClientTeardown::exit_after_startup_error(startup.teardown, error.to_string());
    }
    let mut initial_messages = std::collections::VecDeque::new();
    if let Some(mut connection) = prepared.take() {
        os_input.update_session_name(own_session_name.clone());
        let receiver = connection.receiver.take().expect("prepared receiver");
        if let Err(error) = os_input.install_session_connection(
            connection.sender.take().expect("prepared sender"),
            receiver,
        ) {
            ClientTeardown::exit_after_startup_error(startup.teardown, error.to_string());
        }
        remote_sessions::set_owned_forward(connection.forward.take());
        // The host may have resized while SSH and attachment were being prepared.
        os_input.send_to_server(ClientToServerMsg::TerminalResize {
            new_size: full_screen_ws,
        });
        initial_messages = std::mem::take(&mut connection.buffered);
    } else {
        let (first_msg, ipc_pipe) = startup_stage("client.first_message", || {
            startup.first_message(
                &mut os_input,
                info,
                crate::startup::AttachFocus {
                    tab_number: tab_number_to_focus,
                    pane: pane_id_to_focus,
                },
            )
        });

        if let Err(e) = startup_stage("client.connect", || os_input.connect_to_server(&ipc_pipe)) {
            // The terminal is already on the alternate screen with the kitty
            // keyboard protocol pushed; a bare `exit` here would leave the shell
            // there, with the message gone along with the screen it was printed on.
            ClientTeardown::exit_after_startup_error(startup.teardown, e.to_string());
        }
        startup_stage("client.send_first_message", || {
            os_input.send_to_server(first_msg)
        });
    }

    let mut command_is_executing = CommandIsExecuting::new();
    let recovery = remote_host.clone().map(|host| {
        remote_recovery::Recovery::new(host, command_is_executing.clone(), &config, &config_options)
            .with_update_resume(
                cli_args
                    .update_resume
                    .clone()
                    .zip(cli_args.update_source_client.map(ClientId::new)),
            )
    });
    if let Err(error) =
        os_input.set_remote_recovery(recovery.as_ref().map(|recovery| recovery.control.clone()))
    {
        ClientTeardown::exit_after_startup_error(startup.teardown, error.to_string());
    }

    // The socket is up and we are about to start reading the keyboard, so take the signal keys
    // too: from here on Ctrl-C is a keystroke to forward to a pane, not a way out of a stuck
    // startup. `claim_terminal` left them working for exactly that window.
    startup_stage("client.raw_mode", || os_input.set_raw_mode());
    startup_stage("client.enable_terminal_events", || {
        write_seqs(
            &*os_input,
            &[ENABLE_BRACKETED_PASTE, ENABLE_FOCUS_REPORTING],
        )
    });
    // Announce unconditionally: whether there is a Yinz host on the other
    // side of the terminal is learnt from it answering, not from the
    // environment (which a remote pane, for one, does not carry over). The
    // reannounce thread gives up after a few unanswered tries.
    startup_stage("client.announce_nested", || {
        announce_nested(&*os_input, &own_session_name)
    });
    let nested_reannounce = crate::nested_reannounce::NestedReannounce::spawn(
        os_input.clone(),
        own_session_name.clone(),
    );

    let (send_client_instructions, receive_client_instructions): ChannelWithContext<
        ClientInstruction,
    > = channels::bounded(50);
    // Begun just before the receiver is dropped, so late sends from the router and input
    // threads are not reported as errors.
    let client_shutdown = Shutdown::default();
    let send_client_instructions = client_shutdown.sender(send_client_instructions);

    let (send_input_instructions, receive_input_instructions): ChannelWithContext<
        InputInstruction,
    > = channels::bounded(50);
    let send_input_instructions = client_shutdown.sender(send_input_instructions);
    // The client loop's way back to the input thread; unbounded so the two never wait on each
    // other. See `InputControlSender`.
    let (send_input_control, receive_input_control) = crate::input_handler::input_control_channel();

    let teardown = ClientTeardown::new(
        full_screen_ws.rows,
        !explicitly_disable_kitty_keyboard_protocol,
    );

    if os_input.should_install_panic_hook() {
        std::panic::set_hook({
            use yinz_runtime::errors::handle_panic;
            let send_client_instructions = send_client_instructions.clone();
            let log_file = paths.log_file().to_path_buf();
            let os_input = os_input.clone();
            Box::new(move |info| {
                // A paused host terminal must not keep a panicking client from tearing down.
                crate::terminal_escapes::abandon_stalled_output();
                // `handle_panic` ends the process for the thread of this name, which runs the
                // client loop. From any other, the loop hears of it and restores the rest.
                let exiting = thread::current().name() == Some("main");
                crate::terminal_escapes::restore_for_panic(
                    os_input.as_ref(),
                    exiting.then_some(&teardown),
                    || handle_panic(info, Some(&send_client_instructions), &log_file),
                );
            })
        });
    }

    // Scoped to this attachment, shared only with its signal listener and event loop.
    let signal_quit_supported = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let on_force_close = config_options.on_force_close.unwrap_or_default();
    let mut stdin_os = os_input.clone();

    log::info!("startup trace: stage=client.workers event=begin");
    let workers_started = std::time::Instant::now();
    let signal_workers = (|| -> Result<_> {
        let stop_stdin = stdin_os
            .stdin_read_waker()
            .context("prepare stdin reader wakeup")?;
        let (pixel_size_queries, query_thread) =
            crate::terminal_escapes::PixelSizeQueries::spawn({
                let os_api = os_input.clone();
                move || os_api.get_stdout_writer()
            })?;
        // The size the server knows is locked from reading the terminal until the report is sent,
        // so an older reading on one thread cannot follow a newer one from the other.
        let known_size = std::sync::Mutex::new(full_screen_ws);
        let report_size = Arc::new({
            let os_api = os_input.clone();
            move |only_if_changed: bool| {
                let mut known_size = known_size.lock().unwrap_or_else(|error| error.into_inner());
                let new_size = os_api.get_terminal_size();
                if only_if_changed && new_size == *known_size {
                    return;
                }
                *known_size = new_size;
                os_api.send_to_server(ClientToServerMsg::TerminalResize { new_size });
                // Written elsewhere: this thread must not wait on the terminal.
                pixel_size_queries.request();
            }
        });
        let quit_deadline = Arc::new(quit_deadline::QuitDeadline::spawn({
            let os_input = os_input.clone();
            move || {
                teardown.tear_down(
                    &*os_input,
                    "Yinz did not close in time after a quit signal. The session may still be running."
                        .to_owned(),
                    INTERRUPTED_EXIT_STATUS,
                )
            }
        })?);
        let listener = os_input.start_signal_listener(
            Box::new({
                let report_size = report_size.clone();
                move || report_size(false)
            }),
            Box::new({
                let os_api = os_input.clone();
                let signal_quit_supported = signal_quit_supported.clone();
                let quit_deadline = quit_deadline.clone();
                move || {
                    // Before anything that can block.
                    if !quit_deadline.signal() {
                        return;
                    }
                    if os_api
                        .remote_recovery()
                        .is_some_and(|control| !control.request_quit())
                    {
                        return;
                    }
                    // A paused terminal must not keep the client from quitting.
                    crate::terminal_escapes::abandon_stalled_output();
                    if matches!(
                        on_force_close,
                        yinz_types::input::options::OnForceClose::Quit
                    ) && signal_quit_supported.load(Ordering::Acquire)
                    {
                        os_api.send_to_server(ClientToServerMsg::SignalQuit);
                        return;
                    }
                    os_api.send_to_server(ClientToServerMsg::Action {
                        action: on_force_close.into(),
                        terminal_id: None,
                        client_id: None,
                        is_cli_client: false,
                    });
                }
            }),
        );
        let listener = listener.and_then(|listener| {
            if cancellation
                .as_ref()
                .is_some_and(remote_sessions::StartupCancellation::is_cancelled)
            {
                listener.stop().non_fatal();
                bail!("Interrupted while starting up");
            }
            // No signal reports a resize from before the listener registered. The splash, the
            // server's start and the connection all happen after the first reading.
            report_size(true);
            Ok(listener)
        });
        // The query thread ends with the last sender of its requests, which this holds.
        drop(report_size);
        match listener {
            Ok(listener) => Ok((listener, query_thread, stop_stdin, quit_deadline)),
            Err(error) => {
                crate::terminal_escapes::abandon_stalled_output();
                query_thread
                    .join()
                    .map_err(|_| anyhow!("pixel-size query worker panicked"))
                    .and_then(|result| result)
                    .non_fatal();
                Err(error).context("failed to start the client signal listener")
            },
        }
    })();
    let (signal_listener, query_thread, stop_stdin, quit_deadline) = match signal_workers {
        Ok(workers) => workers,
        Err(error) => {
            crate::terminal_escapes::abandon_stalled_output();
            nested_reannounce.stop();
            os_input.send_to_server(ClientToServerMsg::ClientExited);
            let interrupted = cancellation
                .as_ref()
                .is_some_and(remote_sessions::StartupCancellation::is_cancelled);
            let exit_msg = if interrupted {
                "Interrupted while starting up".to_owned()
            } else {
                format!("Could not start client workers: {error:#}")
            };
            terminal_teardown.restore(&*os_input, &exit_msg);
            if let Some(guard) = startup_signal_guard.take() {
                guard.disarm();
            }
            return ClientOutcome {
                exit_msg,
                exit_status: if interrupted {
                    INTERRUPTED_EXIT_STATUS
                } else {
                    1
                },
                reconnect_to_session: None,
                prepared_connection: None,
                restart: None,
            };
        },
    };
    // Registration is complete before the startup guard hands quit signals over.
    cancellation.take();
    if let Some(guard) = startup_signal_guard.take() {
        guard.disarm();
    }
    let stdin_ansi_parser = terminal_input.attach();
    let stdin_thread = thread::Builder::new()
        .name("stdin_handler".to_string())
        .spawn({
            let send_input_instructions = send_input_instructions.clone();
            let stdin_ansi_parser = stdin_ansi_parser.clone();
            let client_sender = send_client_instructions.clone();
            move || {
                stdin_loop(
                    stdin_os,
                    send_input_instructions,
                    client_sender,
                    stdin_ansi_parser,
                    explicitly_disable_kitty_keyboard_protocol,
                    support_kitty_graphics_protocol,
                    report_modifier_keys,
                )
            }
        });

    // Apps running inside Yinz panes can issue a whitelisted set
    // of queries to the host terminal (bg/fg colour, palette
    // registers, window pixel dimensions). Each query opens a
    // "forward slot" on the client: we write the query + a
    // Primary-DA barrier to stdout, then collect any reply bytes
    // that arrive on stdin until the barrier reply closes the slot.
    // The pane that asked gets the captured bytes piped to its pty.
    //
    // If the host never answers, we must close the slot anyway so
    // the server can dispatch the next queued forward. A per-slot
    // timer task enforces that deadline: opening a forward spawns
    // an async sleep on `forward_timeout_runtime()`; on wake it
    // tries to close the slot for that specific token. If the
    // barrier (or a later forward) closed the slot first, the
    // timer's close call is a no-op — the token-guard makes
    // cancellation implicit. Spawn site: the
    // `ClientInstruction::ForwardQueryToHost` handler below.

    let screensaver = crate::screensaver::Screensaver::new(&config, &config_options);
    let activity = screensaver.as_ref().map(|s| s.activity.clone());
    let _input_thread = thread::Builder::new()
        .name("input_handler".to_string())
        .spawn({
            let send_client_instructions = send_client_instructions.clone();
            let command_is_executing = command_is_executing.clone();
            let os_input = os_input.clone();
            let nested_reannounce = nested_reannounce.clone();
            move || {
                input_loop(
                    os_input,
                    config_options,
                    command_is_executing,
                    send_client_instructions,
                    receive_input_instructions,
                    receive_input_control,
                    nested_reannounce,
                    activity,
                )
            }
        });

    let render_budget = std::sync::Arc::new(crate::render_budget::RenderBudget::new(
        crate::render_budget::RENDER_BUDGET_BYTES,
    ));
    let mut router_thread = Some(crate::router::spawn_with_initial(
        os_input.clone(),
        send_client_instructions.clone(),
        render_budget.clone(),
        initial_messages,
    ));

    // Alacritty answers no DECRPM probe for mode 2026, so its DCS-flavoured synchronised output
    // is recognised from TERM alone and never reaches the server the way a probe reply does. The
    // client loop tells the server what this comes to, and tells it again if a probe reply later
    // changes the answer - see `ClientLoop::announce_synchronised_output`.
    let synchronised_output = match config
        .env
        .inner()
        .get("TERM")
        .cloned()
        .or_else(|| os_input.env_variable("TERM"))
        .as_deref()
    {
        Some("alacritty") => Some(SyncOutput::Dcs),
        _ => None,
    };

    log::info!(
        "startup trace: stage=client.workers event=end elapsed_us={}; waiting for first render",
        workers_started.elapsed().as_micros()
    );
    let mut sessions = session_switch::Sessions::new(
        paths.clone(),
        remote_host.clone(),
        own_session_name.into_string(),
        &cli_args,
        local_config,
    );
    let mut recovery = recovery;
    if let Some(recovery) = &mut recovery {
        recovery
            .routers
            .push(router_thread.take().expect("initial router"));
    }
    let mut outcome = crate::client_loop::ClientLoop {
        signal_quit_supported,
        window_visibility: Default::default(),
        sessions: &mut sessions,
        recovery: &mut recovery,
        send_client_instructions: Some(&send_client_instructions),
        remote_host: remote_host.as_deref(),
        os_input: &*os_input,
        command_is_executing: &mut command_is_executing,
        stdin_ansi_parser: &stdin_ansi_parser,
        send_input_control: &send_input_control,
        nested_reannounce: &nested_reannounce,
        teardown,
        synchronised_output,
        render_budget: &render_budget,
        startup_started,
        splash,
        screensaver,
    }
    .run(&receive_client_instructions);
    // The router may be waiting for frames to drain that nobody will now write,
    // or for room in a channel nobody will now read. Dropping the receiver fails
    // its next send, so it stops instead of holding up the join below.
    render_budget.close().non_fatal();
    client_shutdown.begin();
    drop(receive_client_instructions);

    // A paused terminal must release the query worker before we join it.
    crate::terminal_escapes::abandon_stalled_output();
    // Wake the idle byte reader and let stdin finish decoding every chunk it already
    // consumed. Source timers and input receivers keep their original parser and channels.
    stop_stdin();
    let _ = send_input_control.send(InputInstruction::Exit);
    command_is_executing.unblock_input_thread();
    let stdin_stopped = stdin_thread
        .context("start stdin handler")
        .and_then(|thread| thread.join().map_err(|_| anyhow!("stdin handler panicked")));
    // An ambiguous clipboard reply that outlived its deadline may still be arriving.
    // Stdin has stopped, so discard the tail here, while the terminal is still raw.
    if stdin_ansi_parser
        .lock()
        .unwrap()
        .clipboard_drain_deadline()
        .is_some_and(|at| std::time::Instant::now() >= at)
    {
        os_input
            .discard_terminal_input(
                crate::stdin_ansi_parser::LATE_CLIPBOARD_QUIET,
                crate::stdin_ansi_parser::LATE_CLIPBOARD_DISCARD_LIMIT,
            )
            .context("discard the rest of a timed-out clipboard reply")
            .non_fatal();
    }
    let pixel_mouse_supported = stdin_ansi_parser.lock().unwrap().pixel_mouse_supported();
    terminal_input.release(&stdin_ansi_parser);
    let signals_stopped = signal_listener.stop();
    let queries_stopped = query_thread
        .join()
        .map_err(|_| anyhow!("pixel-size query worker panicked"))
        .and_then(|result| result);
    for result in [signals_stopped, queries_stopped, stdin_stopped] {
        if let Err(error) = result.context("failed to stop client workers").to_log() {
            outcome.exit_msg = format!("Could not stop client workers: {error:#}");
            outcome.exit_status = 1;
            outcome.reconnect_to_session = None;
            outcome.prepared_connection = None;
            outcome.restart = None;
        }
    }

    if let Some(recovery) = &mut recovery {
        recovery.shutdown();
        os_input.disconnect_session_connection();
        remote_sessions::set_forward(None);
        for router in recovery.routers.drain(..) {
            remote_recovery::join(router);
        }
    }
    if let Some(router) = router_thread {
        remote_recovery::join(router);
    }

    // Every wait on the server and the workers is over, so a quit signal no longer needs a limit.
    quit_deadline.finish();

    if nested_reannounce.host_contacted() {
        say_bye(&*os_input);
    }

    if outcome.restart.is_some()
        || (outcome.prepared_connection.is_none()
            && (outcome.reconnect_to_session.is_none() || (is_remote && !coordinated)))
    {
        info!("{}", outcome.exit_msg);
        teardown.restore(&*os_input, &outcome.exit_msg);
    } else {
        // The next attachment asks for pixel reports itself, once it knows the cell size.
        if pixel_mouse_supported {
            os_input.set_pixel_mouse(false).non_fatal();
        }
        let mut stdout = os_input.get_stdout_writer();
        // The next attachment asks again. Until it reads input, a report would be echoed.
        stdout
            .write_all(DISABLE_VISIBILITY_REPORTS.as_bytes())
            .context("failed to stop visibility reports before reconnecting")
            .non_fatal();
        stdout
            .write_all(CLEAR_SCREEN.as_bytes())
            .context("failed to clear the terminal before reconnecting")
            .non_fatal();
        stdout
            .flush()
            .context("failed to flush the terminal clear before reconnecting")
            .non_fatal();
    }

    drop(sessions);
    outcome
}

pub fn start_server_detached(
    paths: &RuntimePaths,
    mut os_input: Box<dyn ClientOsApi>,
    cli_args: CliArgs,
    config: Config,
    config_options: Options,
    info: ClientInfo,
) {
    // Only a session that does not exist yet can be started detached;
    // attaching needs a controlling terminal to attach to.
    if matches!(
        info,
        ClientInfo::Attach(..)
            | ClientInfo::Watch(..)
            | ClientInfo::RemoteWatch(..)
            | ClientInfo::Remote { .. }
    ) {
        eprintln!("Session already exists");
        std::process::exit(1);
    }

    let startup =
        crate::startup::StartupContext::detached(paths, &cli_args, &config_options, &config.env);
    let (mut first_msg, ipc_pipe) = startup_stage("client.first_message", || {
        startup.first_message(&mut os_input, info, Default::default())
    });
    if let ClientToServerMsg::FirstClientConnected { cli_assets } = &mut first_msg {
        cli_assets.creates_detached = true;
    }

    if let Err(error) = await_detached_start(
        &*os_input,
        &ipc_pipe,
        first_msg,
        os_input_output::CONNECT_TO_SERVER_TIMEOUT,
    ) {
        ClientTeardown::exit_after_startup_error(startup.teardown, format!("{error:#}"));
    }
}

fn await_detached_start(
    os_input: &dyn ClientOsApi,
    path: &Path,
    first_msg: ClientToServerMsg,
    acknowledgement_timeout: std::time::Duration,
) -> Result<()> {
    use yinz_ipc::ipc::IpcRecv;

    startup_stage("client.connect", || os_input.connect_to_server(path))
        .context("connect to the new session")?;
    startup_stage("client.send_first_message", || {
        os_input.send_to_server(first_msg)
    });
    let deadline = std::time::Instant::now() + acknowledgement_timeout;
    loop {
        match os_input.recv_from_server_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => return Ok(()),
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                bail!("{}", exit_reason.message(None));
            },
            IpcRecv::Eof => bail!("the server closed the connection during session startup"),
            _ if std::time::Instant::now() >= deadline => {
                bail!("timed out waiting for session startup. The session may still start. Check `yinz list-sessions` before retrying.")
            },
            _ => {},
        }
    }
}

#[cfg(any(test, feature = "attachment-test-support"))]
mod test_support;
#[cfg(test)]
mod unit;

pub mod store_client;

pub mod wait_client;

mod quic_tunnel;
pub mod remote_failure;
#[doc(hidden)]
pub mod remote_recovery;
pub mod remote_sessions;
pub mod session_discovery;
mod session_switch;
#[cfg(feature = "attachment-test-support")]
pub use client_loop::publication_fixture::exercise_test_destination;
#[cfg(feature = "attachment-test-support")]
pub use session_switch::with_test_session_requests;

pub use startup::native_first_message;
