use crate::emulation::terminal::TerminalState;
use anyhow::ensure;
use interprocess::local_socket::Stream;
use std::fs::File;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use yinz_cli::args::{CliArgs, TerminalArgs};
use yinz_client::os_input_output::{
    connect_with_deadline, CONNECT_TO_SERVER_RETRY_INTERVAL, CONNECT_TO_SERVER_TIMEOUT,
};
use yinz_config::config::ConfigError;
use yinz_ipc::ipc::{
    ClientToServerMsg, ExitReason, IpcReceiverWithContext, IpcSenderWithContext, ServerToClientMsg,
};
use yinz_runtime::errors::prelude::*;
use yinz_runtime::native_media::{self, MediaRoot, Probe};
use yinz_runtime::session_checkpoint::{named_retry, shell_argument};
use yinz_types::data::LayoutInfo;
use yinz_types::envs::EnvironmentVariables;
use yinz_types::internal_ids::SessionName;
use yinz_types::pane_size::Size;
use yinz_types::render_negotiation as caps;

pub type Sender = Arc<Mutex<IpcSenderWithContext<ClientToServerMsg>>>;
pub struct Connection {
    pub sender: Sender,
    pub receiver: IpcReceiverWithContext<ServerToClientMsg>,
    pub name: String,
    pub endpoint: Endpoint,
    /// The bound every write keeps after the opening, chosen by the opener: only a window
    /// that recovers a lost forward bounds its writes, so a stalled tunnel becomes a loss.
    pub write_timeout: Option<Duration>,
    pub(crate) indexed: bool,
    pub(crate) named_startup: bool,
}

/// How a forwarded attachment's writes and opening are bounded.
#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// The bound writes keep once the attachment is open; `None` leaves them unbounded.
    pub write_timeout: Option<Duration>,
    /// A staged attachment opens by this deadline and awaits window adoption.
    pub staged_until: Option<Instant>,
}

/// A message in a bounded exchange must fit both its write budget and the exchange deadline.
pub(crate) fn write_deadline(deadline: Instant, timeout: Option<Duration>) -> Instant {
    timeout.map_or(deadline, |bound| deadline.min(Instant::now() + bound))
}

pub fn send(sender: &Sender, message: ClientToServerMsg, deadline: Option<Instant>) -> Result<()> {
    let mut sender = sender
        .lock()
        .map_err(|_| anyhow!("native IPC sender lock poisoned"))?;
    match deadline {
        Some(deadline) => sender.send_client_msg_until(message, deadline),
        None => sender.send_client_msg(message),
    }
    .map_err(mark_send_failure)
}

/// Restore the attachment's ordinary write policy before releasing the lock.
pub(super) fn send_reply(
    sender: &Sender,
    message: ClientToServerMsg,
    timeout: Option<Duration>,
) -> Result<()> {
    let mut sender = sender
        .lock()
        .map_err(|_| anyhow!("native IPC sender lock poisoned"))?;
    let deadline = write_deadline(Instant::now() + Duration::from_secs(1), timeout);
    let result = sender.send_client_msg_until(message, deadline);
    sender
        .set_send_timeout(timeout)
        .context("restore attachment write policy")
        .map_err(mark_send_failure)?;
    result.map_err(mark_send_failure)
}

/// A send that failed because the connection is gone; displays as the unmarked send context.
#[derive(Debug)]
pub struct SendFailed;

impl std::fmt::Display for SendFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("send native client message")
    }
}

impl std::error::Error for SendFailed {}

#[derive(Debug)]
struct OfferWrite;

impl std::fmt::Display for OfferWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("offer native rendering")
    }
}

/// Mark a send failure as a lost connection only when it is an I/O failure, the condition under
/// which the IPC sender closes. Encoding and frame-size refusals happen before any byte is
/// written and leave the connection usable, so they keep the plain context.
pub(crate) fn mark_send_failure(error: anyhow::Error) -> anyhow::Error {
    if error.is::<std::io::Error>() {
        error.context(SendFailed)
    } else {
        error.context("send native client message")
    }
}
/// Whether an opening takes part in in-place update (#257). Only the interactive opening of an
/// update-enabled CLI window participates: a local one, or a remote window's over the SSH
/// forward its own process owns (#260). Embedded forwards, provisional, headless, recording
/// and duration-limited openings decline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Participation {
    #[default]
    Declined,
    Participant,
}

impl Participation {
    pub(crate) fn of(handshake: &Handshake) -> Self {
        if matches!(handshake, Handshake::CaptureOpening { .. }) {
            Self::Participant
        } else {
            Self::Declined
        }
    }

    pub(crate) fn participant(self) -> bool {
        self == Self::Participant
    }
}

pub fn connect(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    opts: &CliArgs,
    size: Size,
) -> Result<Connection> {
    connect_to(paths, args, opts, size, None, None, Participation::Declined)
}
pub(crate) fn connect_to(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    original_opts: &CliArgs,
    size: Size,
    target: Option<&yinz_types::data::SessionConnection>,
    deadline: Option<Instant>,
    participation: Participation,
) -> Result<Connection> {
    use yinz_session::sessions::{get_responding_sessions_in_index_order, get_sessions};
    let indexed = startup_index(args, target).is_some();
    ensure!(
        !indexed || original_opts.session.is_none(),
        "yinz terminal --index cannot be used with --session"
    );
    if target.is_none()
        && let Some(name) = local_startup_name(paths, args, original_opts)?
    {
        let status = probe_named(paths, name, deadline)?;
        return connect_named(
            paths,
            args,
            original_opts,
            size,
            name,
            deadline,
            status,
            participation,
        );
    }
    let sessions = if indexed {
        get_responding_sessions_in_index_order(paths)
    } else {
        get_sessions(paths)
    }
    .map_err(|kind| {
        anyhow!(
            "{}",
            yinz_cli::sessions::session_listing_error_message(paths, kind)
        )
    })?;
    connect_listed(
        paths,
        args,
        original_opts,
        size,
        target,
        deadline,
        participation,
        &sessions,
    )
}

// An unnamed picker passes only the selected live session, or an empty slice for a new one.
// This avoids reselecting by index or restoring a checkpoint if the selection disappears.
#[expect(
    clippy::too_many_arguments,
    reason = "connection inputs and the resolved session listing"
)]
pub(crate) fn connect_listed(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    original_opts: &CliArgs,
    size: Size,
    target: Option<&yinz_types::data::SessionConnection>,
    deadline: Option<Instant>,
    participation: Participation,
    sessions: &[(SessionName, Duration)],
) -> Result<Connection> {
    let indexed = startup_index(args, target).is_some();
    let PreparedConnection {
        name,
        new,
        env,
        opening,
        ..
    } = prepare_selected(
        paths,
        args,
        original_opts,
        size,
        target,
        sessions,
        None,
        participation,
    )?;
    let attach = || {
        ensure!(
            deadline.is_none_or(|deadline| Instant::now() < deadline),
            "timed out preparing session {name:?}"
        );
        let path = paths.socket_dir().join(&name);
        let stream = if new {
            std::fs::create_dir_all(paths.socket_dir())
                .context("create session socket directory")?;
            yinz_client::spawn_server_with_termios(
                &path,
                original_opts.debug,
                &name.clone().into(),
                &env,
                Some(&None),
            )
            .map_err(|error| anyhow!("{}", yinz_client::spawn_server_failure_message(&error)))?;
            // The double-fork launcher can exit before the daemon binds its socket.
            connect_with_deadline(
                &path,
                deadline.map_or(CONNECT_TO_SERVER_TIMEOUT, |deadline| {
                    deadline.saturating_duration_since(Instant::now())
                }),
                CONNECT_TO_SERVER_RETRY_INTERVAL,
            )
            .map_err(|error| spawned_server_connect_error(&name, &path, &error, paths.log_file()))?
        } else {
            yinz_ipc::consts::ipc_connect(&path)
                .map_err(|error| connect_error(&name, &path, &error))?
        };
        open(
            stream,
            name.clone(),
            Endpoint::Local,
            opening,
            deadline,
            None,
        )
    };
    if indexed {
        let mut connection = attach().map_err(|error| indexed_attachment_error(&name, error))?;
        connection.indexed = true;
        Ok(connection)
    } else {
        attach()
    }
}

/// Attach to the running local session that `target` names, at the tab and pane it asks for, and to
/// nothing else: one that has ended is an error, and no server is started and no checkpoint restored
/// in its place.
pub(crate) fn attach_running(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    opts: &CliArgs,
    size: Size,
    target: &yinz_types::data::SessionConnection,
    deadline: Instant,
    participation: Participation,
) -> Result<Connection> {
    ensure!(
        target.name.is_some(),
        "attaching to a running session needs its name"
    );
    let PreparedConnection { name, opening, .. } = prepare_selected(
        paths,
        args,
        opts,
        size,
        Some(target),
        &[],
        Some(false),
        participation,
    )?;
    let path = paths.socket_dir().join(&name);
    let stream = yinz_ipc::consts::ipc_connect(&path)
        .map_err(|error| connect_error(&name, &path, &error))?;
    open(stream, name, Endpoint::Local, opening, Some(deadline), None)
}

pub(crate) fn local_startup_name<'a>(
    paths: &yinz_runtime::RuntimePaths,
    args: &'a TerminalArgs,
    opts: &'a CliArgs,
) -> Result<Option<&'a str>> {
    let explicit = args.session_name.as_deref().or(opts.session.as_deref());
    ensure!(
        !args.force_run_commands || (explicit.is_some() && args.index.is_none()),
        "--force-run-commands requires an explicitly named local checkpoint"
    );
    if let Some(name) = explicit.filter(|_| args.index.is_none()) {
        yinz_session::sessions::validate_session_name(name).map_err(anyhow::Error::msg)?;
        yinz_cli::args::validate_session_socket(name, paths).map_err(anyhow::Error::msg)?;
        return Ok(Some(name));
    }
    Ok(None)
}

fn refused_endpoint(name: &str, path: &Path) -> anyhow::Error {
    anyhow!(
        "Session {name:?} refused the connection at {path:?}. Check the original endpoint. {}",
        named_retry(name)
    )
}

#[derive(Clone, Copy, PartialEq)]
enum NamedEndpoint {
    Live,
    Missing,
    Refused,
}

fn probe_named(
    paths: &yinz_runtime::RuntimePaths,
    name: &str,
    deadline: Option<Instant>,
) -> Result<NamedEndpoint> {
    use yinz_ipc::probe::SessionProbe;
    let path = paths.socket_dir().join(name);
    match yinz_session::sessions::named_socket_status(paths, &name.into(), deadline) {
        Ok(SessionProbe::Alive) => Ok(NamedEndpoint::Live),
        Ok(SessionProbe::Absent) => Ok(NamedEndpoint::Missing),
        Ok(SessionProbe::Unresponsive) => bail!(
            "Session {name:?} at {path:?} is not responding yet. {}",
            named_retry(name)
        ),
        Ok(SessionProbe::Denied) | Err(std::io::ErrorKind::PermissionDenied) => {
            bail!("{}", yinz_cli::sessions::denied_session_message(name))
        },
        Err(std::io::ErrorKind::ConnectionRefused) if cfg!(target_os = "linux") => {
            Ok(NamedEndpoint::Refused)
        },
        Err(std::io::ErrorKind::ConnectionRefused) => Err(refused_endpoint(name, &path)),
        Err(std::io::ErrorKind::AlreadyExists) => bail!(
            "Session {name:?} has a non-socket entry at {path:?}. Check the original endpoint."
        ),
        Err(kind) => bail!(
            "could not inspect session {name:?} at {path:?}: {}",
            std::io::Error::from(kind)
        ),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the named opening's resolved inputs, passed through once"
)]
fn connect_named(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    opts: &CliArgs,
    size: Size,
    name: &str,
    deadline: Option<Instant>,
    mut status: NamedEndpoint,
    participation: Participation,
) -> Result<Connection> {
    let path = paths.socket_dir().join(name);
    let mut guard = None;
    let mut limit = deadline;
    if status != NamedEndpoint::Live {
        // A typo should not leave a permanent creation-lock inode. Inspect before locking,
        // then repeat the full decision under the lock for every possible creator.
        if !args.create
            && yinz_runtime::session_checkpoint::SessionCheckpoint::read_named(
                &paths.session_info_folder(&name.into()),
            )
            .and_then(|guard| guard.existing_layout_path())
            .with_context(|| format!("inspect checkpoint for {name:?}. {}", named_retry(name)))?
            .is_none()
        {
            if status == NamedEndpoint::Refused {
                let refusal = refused_endpoint(name, &path);
                bail!("{refusal} If this session has exited and you intend to start fresh, use `yinz terminal --create -- {}`.",shell_argument(name));
            }
            let sessions = yinz_session::sessions::get_sessions(paths).map_err(|kind| {
                anyhow!(
                    "{}",
                    yinz_cli::sessions::session_listing_error_message(paths, kind)
                )
            })?;
            bail!(
                "{}",
                missing_named(name, args.force_run_commands, &sessions, args)
            );
        }
        std::fs::create_dir_all(paths.socket_dir()).context("create session socket directory")?;
        guard = Some(
            yinz_ipc::session_ownership::lock_creation(&path, Instant::now()).with_context(
                || {
                    format!(
                        "Session {name:?} at {path:?} may be starting. {}",
                        named_retry(name)
                    )
                },
            )?,
        );
        let end = Instant::now() + CONNECT_TO_SERVER_TIMEOUT;
        limit = Some(deadline.map_or(end, |d| d.min(end)));
        status = probe_named(paths, name, limit)?;
    }
    let new = status != NamedEndpoint::Live;
    let prepared = prepare_selected(paths, args, opts, size, None, &[], Some(new), participation)?;
    let stream = if new {
        let end = limit.context("missing native startup deadline")?;
        ensure!(
            Instant::now() < end,
            "Timed out preparing session {name:?} at {path:?}. {}",
            named_retry(name)
        );
        let selection = prepared
            .launch
            .context("missing named native launch selection")?;
        yinz_client::spawn_named_server(
            &path,
            opts.debug,
            &selection,
            &prepared.env,
            end,
            &mut guard,
        )
        .with_context(|| {
            format!(
                "could not start session {name:?} at {path:?}. {}",
                named_retry(name)
            )
        })?;
        connect_with_deadline(
            &path,
            end.saturating_duration_since(Instant::now()),
            CONNECT_TO_SERVER_RETRY_INTERVAL,
        )
        .map_err(|error| spawned_server_connect_error(name, &path, &error, paths.log_file()))
        .with_context(|| {
            format!(
                "Opening session {name:?} at {path:?}. {}",
                named_retry(name)
            )
        })?
    } else {
        yinz_ipc::consts::ipc_connect(&path).map_err(|error| match error.kind() {
            std::io::ErrorKind::ConnectionRefused => refused_endpoint(name, &path),
            _ => connect_error(name, &path, &error),
        })?
    };
    let mut connection = open(
        stream,
        name.into(),
        Endpoint::Local,
        prepared.opening,
        limit,
        None,
    )?;
    connection.named_startup = true;
    Ok(connection)
}

fn selected_checkpoint(
    paths: &yinz_runtime::RuntimePaths,
    name: &str,
    config: yinz_config::config::Config,
) -> Result<Option<PathBuf>> {
    let directory = std::path::absolute(paths.session_info_folder(&name.into()))
        .context("resolve session checkpoint path")?;
    directory
        .to_str()
        .context("use a UTF-8 representable cache/checkpoint path")?;
    yinz_config::cli_assets::checked_checkpoint_path(&directory, config).with_context(|| {
        format!(
            "load native session checkpoint at {directory:?}. Check the saved files. {}",
            named_retry(name)
        )
    })
}

fn missing_named(
    name: &str,
    force: bool,
    sessions: &[(SessionName, Duration)],
    args: &TerminalArgs,
) -> String {
    let missing = missing_session_message(name, sessions, args);
    if force {
        format!(
            "--force-run-commands requires a saved checkpoint for {name:?}. Remove that flag to start fresh. {missing}"
        )
    } else {
        missing
    }
}

pub(crate) fn indexed_attachment_error(name: &str, error: anyhow::Error) -> anyhow::Error {
    error.context(IndexedAttachmentContext { name: name.into() })
}

#[derive(Debug)]
pub(crate) struct IndexedAttachmentContext {
    name: String,
}

impl std::fmt::Display for IndexedAttachmentContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Indexed attachment to session {:?} failed. Refresh the session order with `yinz list-sessions`",
            self.name
        )
    }
}

/// Why the client could not reach a session's socket, naming the session and what to retry.
pub(crate) fn connect_error(name: &str, path: &Path, error: &std::io::Error) -> anyhow::Error {
    let busy = if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) {
        format!("; {BUSY_SERVER}")
    } else {
        String::new()
    };
    anyhow!(
        "could not connect to session {name:?} at {}: {error}{busy}",
        path.display()
    )
}

/// Why a server this client just spawned never accepted the connection.
///
/// The connect loop ends on its deadline whatever the last attempt's error was: usually
/// `NotFound` (the server never bound its socket) or `ConnectionRefused` (it bound, then
/// died). Either way the user waited the whole deadline, so the message says so and points
/// at the log, where the server records why it did not start.
pub(crate) fn spawned_server_connect_error(
    name: &str,
    path: &Path,
    error: &yinz_client::os_input_output::ConnectToServerError,
    log_file: &Path,
) -> anyhow::Error {
    anyhow!(
        "session {name:?} did not start: its new server did not accept connections at {} \
         within {:.0?} (last error: {}); it may have failed to start or be overloaded; check \
         the log at {}, then retry, or check `yinz list-sessions`",
        path.display(),
        error.waited(),
        error.last_error(),
        log_file.display()
    )
}

const BUSY_SERVER: &str = "its server may be busy or wedged; retry, or check `yinz list-sessions`";

#[derive(Default, Clone, Debug)]
pub enum Endpoint {
    #[default]
    Local,
    Forwarded(Option<String>),
}

impl Endpoint {
    pub(crate) fn machine(&self) -> yinz_types::session_destination::Destination {
        use yinz_types::session_destination::Destination;
        match self {
            Self::Local => Destination::Local,
            Self::Forwarded(host) => host
                .as_deref()
                .and_then(yinz_client::session_discovery::source_alias)
                .unwrap_or(Destination::CurrentServer),
        }
    }

    pub fn attachment_end(&self, name: &str, reason: &ExitReason) -> String {
        match reason {
            ExitReason::Normal | ExitReason::SessionEnded => "Attachment ended".into(),
            ExitReason::Disconnect => format!(
                "Attachment lost its connection to {name:?} (reattach with {})",
                self.ansi_attach(name)
            ),
            _ => format!("Attachment ended ({reason})"),
        }
    }

    pub fn ansi_attach(&self, name: &str) -> String {
        let name = shell_argument(name);
        match self {
            Self::Local => format!("`yinz attach -- {name}`"),
            Self::Forwarded(Some(host)) => format!("`yinz attach --remote={} -- {name}`", shell_argument(host)),
            Self::Forwarded(None) => format!("`yinz attach --remote HOST -- {name}`, replacing HOST with the host used to establish the forward"),
        }
    }

    /// The native window command that reopens `name` on a forward's host, if the host is known.
    /// `--` keeps a session name that starts with '-' positional; ssh refuses such hosts.
    pub fn native_attach(&self, name: &str, opts: &CliArgs) -> Option<String> {
        match self {
            Self::Forwarded(Some(host)) => Some(native_remote_attach(host, name, opts)),
            Self::Local | Self::Forwarded(None) => None,
        }
    }

    fn guidance(&self, name: &str) -> String {
        let server = match self {
            Self::Local => "server",
            Self::Forwarded(_) => "remote server",
        };
        format!("update the {server} or use {}", self.ansi_attach(name))
    }
}

pub(crate) fn native_remote_attach(host: &str, name: &str, opts: &CliArgs) -> String {
    let mut command = String::from("yinz");
    for (flag, path) in [
        ("--config", &opts.config),
        ("--config-dir", &opts.config_dir),
    ] {
        if let Some(path) = path {
            // The user may reopen the window from another working directory.
            let absolute = std::path::absolute(path);
            let path = absolute.as_deref().unwrap_or(path);
            command.push_str(&format!(" {flag}={}", shell_path(path)));
        }
    }
    format!(
        "{command} terminal --remote {} -- {}",
        shell_argument(host),
        shell_argument(name)
    )
}

fn shell_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut argument = String::new();
    for chunk in path.as_os_str().as_bytes().utf8_chunks() {
        argument.push_str(&shell_argument(chunk.valid()));
        // Shell arguments can contain filename bytes that a window cannot display.
        for byte in chunk.invalid() {
            argument.push_str(&format!("\"$(printf '\\{byte:03o}')\""));
        }
    }
    argument
}

/// Whether a run with `args` is an interactive window rather than a capture: neither headless, nor
/// recorded, nor limited in duration. Only an interactive window advertises session requests. A
/// palette waits seconds for a client that advertises them and, as a headless capture, never
/// answers.
pub(crate) fn interactive(args: &TerminalArgs) -> bool {
    !args.headless && args.record.is_none() && args.duration_secs.is_none()
}

/// Open an attachment over a forward. A participant opening is a remote CLI window's (#260):
/// it advertises the native participant revision and source updates, and marks itself remote,
/// so its restart record carries the forward's host. It never advertises the terminal client's
/// in-place update, which replaces a terminal-attached process. `over_quic` says whether the
/// forward is a QUIC tunnel, if that is known.
#[expect(
    clippy::too_many_arguments,
    reason = "the forwarded opening's inputs, passed through once"
)]
pub(crate) fn forwarded(
    stream: Stream,
    host: Option<String>,
    over_quic: Option<bool>,
    name: String,
    args: &TerminalArgs,
    focus: &yinz_types::data::SessionConnection,
    size: Size,
    limits: Limits,
    participation: Participation,
) -> Result<Connection> {
    // Only a forward to a known host, which this process prepared, can be resumed.
    let participant = participation.participant() && host.is_some() && !args.headless;
    let opening = ClientToServerMsg::AttachClient {
        cli_assets: yinz_types::input::cli_assets::CliAssets {
            terminal_window_size: size,
            host_terminal_env: yinz_runtime::host_terminal_env::host_terminal_env_with_overrides(
                &Default::default(),
            ),
            timezone: yinz_runtime::client_time::capture_timezone(),
            retains_source_on_switch: !args.headless,
            defer_cli_switch: args.headless || limits.staged_until.is_some(),
            supports_open_url: true,
            supports_pixel_motion: true,
            supports_session_requests: interactive(args),
            supports_session_management: interactive(args),
            supports_bookmark_manager: interactive(args),
            supports_remote_session_listing: interactive(args),
            supports_reserved_local_bookmark: interactive(args),
            native_participant: participant
                .then_some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
            supports_source_update: participant,
            native_remote: participant,
            // Every forward is an SSH one, whether or not this window can be resumed.
            over_ssh: Some(true),
            over_quic,
            ..Default::default()
        },
        pane_to_focus: focus.pane_id,
        tab_number_to_focus: focus.tab_position,
    };
    open(
        stream,
        name,
        Endpoint::Forwarded(host),
        opening,
        limits.staged_until,
        limits.write_timeout,
    )
}

fn open(
    stream: Stream,
    name: String,
    endpoint: Endpoint,
    opening: ClientToServerMsg,
    deadline: Option<Instant>,
    write_timeout: Option<Duration>,
) -> Result<Connection> {
    let mut sender = IpcSenderWithContext::new(stream);
    let receiver = sender
        .get_receiver()
        .context("clone native session receiver")?;
    sender
        .send_client_msg_until(
            opening,
            write_deadline(
                deadline.unwrap_or_else(|| Instant::now() + OPENING_TIMEOUT),
                write_timeout,
            ),
        )
        .with_context(|| {
            format!("could not open the native attachment to session {name:?}; {BUSY_SERVER}")
        })?;
    sender
        .set_send_timeout(write_timeout)
        .context("restore native IPC timeout")?;
    Ok(Connection {
        sender: Arc::new(Mutex::new(sender)),
        receiver,
        name,
        endpoint,
        write_timeout,
        indexed: false,
        named_startup: false,
    })
}

/// The ordinary attachment that promotes a reopened window's provisional one. It carries
/// the promotion ticket and no claim, so the destination routes it as ordinary. A remote
/// successor promotes through its forward (`Forwarded`), with writes bounded by
/// `write_timeout` as every attachment that recovers a lost forward bounds them (#260).
pub(crate) fn promotion(
    stream: Stream,
    name: String,
    cli_assets: yinz_types::input::cli_assets::CliAssets,
    endpoint: Endpoint,
    write_timeout: Option<Duration>,
) -> Result<Connection> {
    ensure!(
        cli_assets.native_promotion.is_some()
            && cli_assets.native_resume.is_none()
            && cli_assets.native_update.is_none(),
        "a promotion opening carries only its ticket"
    );
    open(
        stream,
        name,
        endpoint,
        ClientToServerMsg::AttachClient {
            cli_assets,
            tab_number_to_focus: None,
            pane_to_focus: None,
        },
        None,
        write_timeout,
    )
}

/// How long a client waits for a session to open its native attachment.
pub(crate) const OPENING_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) enum Handshake {
    /// A headless reader.
    #[default]
    Opening,
    /// Recording and timed windows keep the headless frame vocabulary but handle mouse input.
    GridlessOpening,
    /// `input_acks` requests counts and reports for predictive echo.
    /// Remote navigation also requests counts independently of that setting.
    GraphicalOpening {
        input_acks: bool,
    },
    CaptureOpening {
        input_acks: bool,
    },
    Offered(caps::Offer, Option<Probe>),
    Selected(caps::Agreement, Option<Arc<MediaRoot>>),
}

impl Handshake {
    pub(crate) fn render_frame(&self, frame: Vec<u8>) -> Result<Vec<u8>> {
        let enabled = matches!(self, Self::Selected(agreement, _) if agreement.features & caps::QUIC_ZSTD != 0);
        yinz_runtime::render_compression::decode(frame, enabled)
            .context("decode native render payload")
    }

    /// Whether nothing was offered yet, and if so whether the offer asks for the counts.
    fn opening(&self) -> Option<bool> {
        match self {
            Self::Opening | Self::GridlessOpening => Some(false),
            Self::GraphicalOpening { input_acks } | Self::CaptureOpening { input_acks } => {
                Some(*input_acks)
            },
            Self::Offered(..) | Self::Selected(..) => None,
        }
    }

    pub fn timeout(&self, endpoint: &Endpoint, name: &str) -> anyhow::Error {
        match self {
            Self::Opening
            | Self::GridlessOpening
            | Self::GraphicalOpening { .. }
            | Self::CaptureOpening { .. } => anyhow!(
                "session {name:?} did not answer its native attachment within {}s; its server may \
                 be busy or wedged, or too old to advertise native negotiation; retry, or {}",
                OPENING_TIMEOUT.as_secs(),
                endpoint.guidance(name)
            ),
            Self::Offered(..) => anyhow!("session {name:?} did not answer its native render offer"),
            Self::Selected(..) => anyhow!("session {name:?} did not send its first native repaint"),
        }
    }

    /// A server that answered without advertising native negotiation.
    pub fn incompatible(endpoint: &Endpoint, name: &str) -> anyhow::Error {
        refused(anyhow!(
            "session {name:?} did not advertise native negotiation for safe image transport; {}",
            endpoint.guidance(name)
        ))
    }

    /// Advance the negotiation on `message`, true when it was a negotiation message. Writes
    /// return to `write_timeout`, the connection's own bound, after the bounded offer.
    pub fn control(
        &mut self,
        message: &ServerToClientMsg,
        endpoint: &Endpoint,
        name: &str,
        sender: &Sender,
        deadline: Instant,
        write_timeout: Option<Duration>,
    ) -> Result<bool> {
        match message {
            ServerToClientMsg::Connected {
                native_render_revision,
                ..
            } => {
                let Some(input_acks) = self.opening() else {
                    return Err(refused(anyhow!("duplicate Connected from {name:?}")));
                };
                let Some(revision) = native_render_revision else {
                    return Err(Self::incompatible(endpoint, name));
                };
                if *revision != caps::REVISION {
                    return Err(refused(anyhow!("session {name:?} advertised native negotiation revision {revision}, supported {}; {}", caps::REVISION, endpoint.guidance(name))));
                }
                let probe = matches!(endpoint, Endpoint::Local)
                    .then(|| Probe::create(&native_media::directory()).ok())
                    .flatten();
                let mut offer = caps::Offer::reader(probe.as_ref().map(|p| p.offer.clone()));
                if matches!(endpoint, Endpoint::Local)
                    && matches!(self, Self::GraphicalOpening { .. } | Self::CaptureOpening { .. })
                {
                    offer.features |= caps::PANE_ASSOCIATIONS;
                }
                // Apps of this computer are in the panes of remote sessions too. Only Linux has
                // them.
                if cfg!(target_os = "linux")
                    && matches!(self, Self::GraphicalOpening { .. } | Self::CaptureOpening { .. })
                {
                    offer.features |= caps::PANE_HEADERS
                        | caps::APP_PANES
                        | caps::LOCKED_MODE
                        | caps::APP_KEYS;
                }
                let mut tx = sender
                    .lock()
                    .map_err(|_| anyhow!("native IPC sender lock poisoned"))?;
                if matches!(endpoint, Endpoint::Forwarded(_)) && tx.quic_viewer() {
                    offer.features |= caps::QUIC_ZSTD;
                }
                if !matches!(self, Self::Opening) {
                    offer.features |= caps::CTRL_WHEEL_TEXT_SIZE;
                }
                if matches!(self, Self::GraphicalOpening { .. } | Self::CaptureOpening { .. })
                    && tx.tagged_viewer()
                {
                    offer.features |= caps::PANE_GRIDS
                        | caps::COMPACT_TAB_BAR
                        | caps::PANE_TEXT_SCALES
                        | caps::PANE_TITLES
                        | caps::TALL_TABS;
                }
                if matches!(endpoint, Endpoint::Forwarded(_)) && offer.features & caps::PANE_GRIDS != 0 {
                    offer.features |= caps::NAVIGATION | caps::INPUT_ACKS;
                }
                if input_acks {
                    offer.features |= caps::INPUT_ACKS | caps::ECHO_REPORTS;
                }
                tx.send_client_msg_until(
                    ClientToServerMsg::NativeRenderRequest(caps::Request::Offer(offer.clone())),
                    write_deadline(deadline, write_timeout),
                )
                .context(OfferWrite)?;
                tx.set_send_timeout(write_timeout)
                    .context("restore native IPC timeout")?;
                *self = Self::Offered(offer, probe);
            },
            ServerToClientMsg::NativeRenderResult(caps::Decision::Withdrawn(high))
                if matches!(self, Self::Selected(..)) =>
            {
                return Err(refused(anyhow!("session {name:?} withdrew native rendering after frame {high}; reattach for a new native repaint")))
            },
            ServerToClientMsg::NativeRenderResult(decision) => {
                let Self::Offered(offer, probe) = self else {
                    return Err(refused(anyhow!("unexpected native render result from {name:?}")));
                };
                match decision {
                    caps::Decision::Selected(agreement) => {
                        if !offer.accepts(agreement, probe.as_ref().map(|p| p.expected.as_slice())) {
                            return Err(refused(anyhow!("session {name:?} selected unoffered native capabilities or an invalid media proof")));
                        }
                        // The server answers the offer once for each connection.
                        if offer.features & caps::ECHO_REPORTS != 0 && agreement.features & caps::INPUT_ACKS == 0 {
                            log::warn!(
                                "session {name:?} does not report handled input, so typed text is \
                                 not predicted until the session runs a newer Yinz"
                            );
                        }
                        let root = probe
                            .take()
                            .filter(|_| agreement.media & caps::SHARED != 0)
                            .map(|p| Arc::new(p.root));
                        *self = Self::Selected(agreement.clone(), root);
                    },
                    caps::Decision::Rejected(reason) => {
                        return Err(refused(anyhow!(
                            "session {name:?} rejected native rendering: {reason}"
                        )))
                    },
                    caps::Decision::Withdrawn(_) => {
                        return Err(refused(anyhow!(
                            "session {name:?} withdrew native rendering"
                        )))
                    },
                }
            },
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn begin_frames(&self, state: &mut TerminalState) -> Result<()> {
        let Self::Selected(agreement, root) = self else {
            return Err(refused(anyhow!("native frame arrived before selection")));
        };
        state.negotiate(agreement.clone(), root.clone());
        Ok(())
    }
}

/// A native negotiation the server refused or could not hold to: a compatibility failure,
/// which reconnecting cannot fix. The text is unchanged.
fn refused(diagnostic: anyhow::Error) -> anyhow::Error {
    yinz_client::remote_failure::BootstrapError {
        category: yinz_client::remote_failure::BootstrapCategory::Compatibility,
        diagnostic,
    }
    .into()
}

pub(crate) struct PreparedConnection {
    name: String,
    new: bool,
    launch: Option<yinz_runtime::session_checkpoint::NamedStartup>,
    env: EnvironmentVariables,
    pub(crate) opening: ClientToServerMsg,
}

// Resolve and validate the handshake before spawning a server for a new or resurrected session.
#[cfg(test)]
pub(crate) fn prepare_connection(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    original_opts: &CliArgs,
    size: Size,
    target: Option<&yinz_types::data::SessionConnection>,
    sessions: &[(SessionName, Duration)],
) -> Result<PreparedConnection> {
    prepare_selected(
        paths,
        args,
        original_opts,
        size,
        target,
        sessions,
        None,
        Participation::Declined,
    )
}

/// [`prepare_connection`] for an opening that may take part in in-place update.
#[cfg(test)]
pub(crate) fn prepare_participant_connection(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    original_opts: &CliArgs,
    size: Size,
    target: Option<&yinz_types::data::SessionConnection>,
    sessions: &[(SessionName, Duration)],
    participation: Participation,
) -> Result<PreparedConnection> {
    prepare_selected(
        paths,
        args,
        original_opts,
        size,
        target,
        sessions,
        None,
        participation,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the opening's resolved inputs, passed through once"
)]
fn prepare_selected(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    original_opts: &CliArgs,
    size: Size,
    target: Option<&yinz_types::data::SessionConnection>,
    sessions: &[(SessionName, Duration)],
    observed_new: Option<bool>,
    participation: Participation,
) -> Result<PreparedConnection> {
    let mut opts = original_opts.clone();
    if let Some(target) = target {
        opts.layout = None;
        opts.layout_string = None;
        if let Some(layout) = &target.layout {
            match layout {
                yinz_types::data::LayoutInfo::File(path, _)
                | yinz_types::data::LayoutInfo::BuiltIn(path) => opts.layout = Some(path.into()),
                yinz_types::data::LayoutInfo::Stringified(text) => {
                    opts.layout_string = Some(text.clone())
                },
            }
        }
    }
    let opts = &opts;
    let name = select_session_name(args, opts, sessions, target)?;
    let named = target.map_or(
        args.session_name.is_some() || opts.session.is_some(),
        |target| target.name.is_some(),
    );
    let indexed = startup_index(args, target).is_some();
    let initial_named = named && target.is_none() && !indexed;
    let force = args.force_run_commands && target.is_none();
    ensure!(
        !force || initial_named,
        "--force-run-commands requires an explicitly named local checkpoint"
    );
    let new = match observed_new {
        Some(value) => value,
        None => {
            !indexed
                && !sessions.iter().any(|(session, _)| session.as_str() == name)
                && !(named && exists_without_answering(paths, &name)?)
        },
    };
    ensure!(!force || new, "Session {name:?} is already responding. Attach without --force-run-commands when ready. {}", named_retry(&name));
    let ((config, layout, options, config_without_layout, _), choice) = if initial_named {
        yinz_cli::setup::Setup::named_connection_config(opts, paths)
            .map(|(config, choice)| (config, Some(choice)))
    } else {
        yinz_cli::setup::Setup::native_connection_config(opts, paths).map(|config| (config, None))
    }
    .map_err(|error| {
        let detail = error.diagnostic_message();
        if matches!(error, ConfigError::IoPath(..)) {
            anyhow!("{detail}. Restore a readable regular file at the reported path and retry.")
        } else {
            anyhow!("{detail}")
        }
    })
    .context("load native client configuration")?;
    let checkpoint = if new && initial_named {
        selected_checkpoint(paths, &name, config_without_layout)?
    } else if new && named {
        let session = SessionName::new(&name);
        yinz_session::sessions::resurrection_layout(paths, &session)
            .map_err(anyhow::Error::msg)
            .context("load native session checkpoint")?
            .map(|_| paths.session_layout_cache_file(&session))
    } else {
        None
    };
    ensure!(
        !new || checkpoint.is_some() || !initial_named || (args.create && !force),
        "{}",
        missing_named(&name, force, sessions, args)
    );
    let resurrection = checkpoint
        .as_ref()
        .map(|_| -> Result<_> {
            let logical =
                std::path::absolute(paths.session_layout_cache_file(&SessionName::new(&name)))
                    .context("resolve checkpoint layout path")?;
            Ok((
                LayoutInfo::File(
                    logical
                        .to_str()
                        .context("use a UTF-8 representable cache/checkpoint path")?
                        .to_owned(),
                    Default::default(),
                ),
                force,
            ))
        })
        .transpose()?;
    // A switch uses the launch directory only as a fallback when it creates the destination.
    let cwd = target.and_then(|target| target.cwd.clone());
    let cwd = if cwd.is_none() && !indexed && (target.is_none() || new) {
        args.working_directory
            .as_ref()
            .map(|path| std::fs::canonicalize(path).context("resolve native working directory"))
            .transpose()?
    } else {
        cwd
    };
    let mut opening = yinz_client::native_first_message(
        paths,
        opts,
        &options,
        &config.env,
        layout,
        resurrection,
        choice.as_ref(),
        size,
        new,
        !args.headless,
        participation.participant() && !args.headless,
        cwd,
    );
    if let ClientToServerMsg::FirstClientConnected { cli_assets }
    | ClientToServerMsg::AttachClient { cli_assets, .. } = &mut opening
    {
        cli_assets.supports_session_requests = interactive(args);
        cli_assets.supports_session_management = interactive(args);
        cli_assets.supports_bookmark_manager = interactive(args);
        cli_assets.supports_remote_session_listing = interactive(args);
        cli_assets.supports_reserved_local_bookmark = interactive(args);
        cli_assets.defer_cli_switch |= target.is_some();
    }
    if let (
        Some(target),
        ClientToServerMsg::AttachClient {
            tab_number_to_focus,
            pane_to_focus,
            ..
        },
    ) = (target, &mut opening)
    {
        *tab_number_to_focus = target.tab_position;
        *pane_to_focus = target.pane_id;
    }
    let launch = if new && let Some(config) = choice {
        if checkpoint.is_some() {
            log::info!(
                "Restoring session {name:?} with {}",
                if force {
                    "immediate startup commands"
                } else {
                    "saved command holds"
                }
            );
        }
        Some(yinz_runtime::session_checkpoint::NamedStartup {
            name: name.clone(),
            session_info_dir: std::path::absolute(paths.session_info_dir())
                .context("resolve checkpoint namespace")?,
            config,
            checkpoint,
            force,
        })
    } else {
        None
    };
    Ok(PreparedConnection {
        launch,
        name,
        new,
        // This window is the panes' terminal, whatever terminal it was launched from.
        env: yinz_runtime::pane_term::with_pane_term(paths, &config.env),
        opening,
    })
}

/// Whether a named session that did not answer discovery still has a live socket.
///
/// A wedged or unreachable server holds its name: report it instead of calling the session
/// missing, and never spawn a second server onto its socket, even with `--create`.
fn exists_without_answering(paths: &yinz_runtime::RuntimePaths, name: &str) -> Result<bool> {
    use yinz_ipc::probe::SessionProbe;
    match yinz_session::sessions::session_status(paths, &SessionName::new(name)) {
        Ok(SessionProbe::Absent) => Ok(false),
        // It answered this time: attach to it rather than create over it.
        Ok(SessionProbe::Alive) => Ok(true),
        Ok(SessionProbe::Unresponsive) => {
            bail!("{}", yinz_cli::sessions::unresponsive_session_message(name))
        },
        Ok(SessionProbe::Denied) => {
            bail!("{}", yinz_cli::sessions::denied_session_message(name))
        },
        Err(kind) => bail!(
            "could not inspect session {name:?} in {}: {}",
            paths.socket_dir().display(),
            std::io::Error::from(kind)
        ),
    }
}

fn running_sessions(sessions: &[(SessionName, Duration)]) -> String {
    let mut names: Vec<_> = sessions.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    names.join(", ")
}

pub(crate) fn missing_session_message(
    name: &str,
    sessions: &[(SessionName, Duration)],
    args: &TerminalArgs,
) -> String {
    let mut message = format!("Session {name:?} does not exist.");
    if args.session_options().is_some() {
        if !args.create {
            message.push_str(" To create it with your options, add --create immediately after `terminal` in your original command.");
        }
    } else {
        let argument = shell_argument(name);
        let argument = if name.starts_with('-') {
            format!("-- {argument}")
        } else {
            argument
        };
        message.push_str(&format!(
            " Create it with `yinz terminal --create {argument}`."
        ));
    }
    if !sessions.is_empty() {
        message.push_str(&format!(
            " Running sessions: {}.",
            running_sessions(sessions)
        ));
    }
    message
}

fn ambiguous_session_message(sessions: &[(SessionName, Duration)], args: &TerminalArgs) -> String {
    let retry = if args.session_options().is_some() {
        "Add --session=NAME before `terminal` in your original command to keep your options."
    } else {
        "Choose one with `yinz terminal <session>`."
    };
    format!(
        "Several local sessions are running: {}. {retry}",
        running_sessions(sessions)
    )
}

fn startup_index(
    args: &TerminalArgs,
    target: Option<&yinz_types::data::SessionConnection>,
) -> Option<usize> {
    target.is_none().then_some(args.index).flatten()
}

fn select_session_name(
    args: &TerminalArgs,
    opts: &CliArgs,
    sessions: &[(yinz_types::internal_ids::SessionName, Duration)],
    target: Option<&yinz_types::data::SessionConnection>,
) -> Result<String> {
    if let Some(index) = startup_index(args, target) {
        return sessions
            .get(index)
            .map(|(name, _)| name.to_string())
            .with_context(|| {
                format!(
                    "No local session at index {index}. Responding sessions: {}. Check `yinz list-sessions`.",
                    sessions.len()
                )
            });
    }
    let explicit = match target {
        Some(target) => target.name.as_ref().map(|name| name.as_str()),
        None => args.session_name.as_deref().or(opts.session.as_deref()),
    };
    if let Some(name) = explicit {
        yinz_session::sessions::validate_session_name(name).map_err(|error| anyhow!("{error}"))?;
        return Ok(name.to_owned());
    }
    // An unnamed reconnect requests a new session, regardless of startup arguments
    // or how many sessions are already running.
    if target.is_none() {
        match sessions {
            [(name, _)] => return Ok(name.to_string()),
            [] => {},
            _ => anyhow::bail!("{}", ambiguous_session_message(sessions, args)),
        }
    }
    loop {
        let name = yinz_session::sessions::generate_random_name();
        if !sessions.iter().any(|(session, _)| session.as_str() == name) {
            return Ok(name);
        }
    }
}

pub enum Recorder {
    Disabled,
    Pending(PathBuf),
    Writing(File),
}
impl Recorder {
    pub fn new(path: Option<&Path>) -> Self {
        path.map_or(Self::Disabled, |path| Self::Pending(path.to_owned()))
    }

    pub fn check_destination(path: &Path) -> Result<()> {
        use nix::unistd::{access, AccessFlags};
        use std::os::unix::fs::FileTypeExt;

        // Do not create or truncate a recording until a repaint has been applied.
        // Follow a dangling link too: File::create would create its target.
        let mut target = path.to_owned();
        loop {
            match std::fs::metadata(&target) {
                Ok(metadata) => {
                    ensure!(!metadata.is_dir(), "recording destination is a directory");
                    ensure!(
                        !metadata.file_type().is_socket(),
                        "recording destination is a socket"
                    );
                    return access(&target, AccessFlags::W_OK).context("check write access");
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error).context("inspect recording destination"),
            }
            let leaf = target
                .as_os_str()
                .as_encoded_bytes()
                .rsplit(|&b| b == b'/')
                .next();
            ensure!(
                !matches!(leaf, None | Some(b"" | b"." | b"..")),
                "expected a recording file name"
            );
            match target.read_link() {
                Ok(link) => {
                    target.set_file_name(link);
                    continue;
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error).context("resolve recording destination"),
            }
            let parent = target
                .parent()
                .context("locate recording directory")?
                .join(".");
            return access(&parent, AccessFlags::W_OK | AccessFlags::X_OK)
                .with_context(|| format!("check recording directory {}", parent.display()));
        }
    }

    pub fn finish(&self, reason: &str) -> Result<()> {
        if matches!(self, Self::Pending(_)) {
            return Err(self.before_first_repaint(reason));
        }
        Ok(())
    }

    pub(crate) fn before_first_repaint(&self, reason: &str) -> anyhow::Error {
        if let Self::Pending(path) = self {
            anyhow!(
                "{reason} before the first repaint. No frames were written to {}",
                path.display()
            )
        } else {
            anyhow!("{reason} before the first repaint")
        }
    }

    pub fn frame(&mut self, bytes: &[u8]) -> Result<()> {
        if let Self::Pending(path) = self {
            // The path can be a FIFO even if it was a regular file at preflight.
            let opened = File::options()
                .write(true)
                .create(true)
                .truncate(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path.as_path());
            let file = match opened {
                Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                    return Err(error).with_context(|| format!(
                        "cannot open {} for recording; start the named pipe reader before recording",
                        path.display()
                    ));
                },
                result => result
                    .with_context(|| format!("create native frame recording {}", path.display()))?,
            };
            // Only the open is a readiness check. Once a reader is connected,
            // keep write_all's blocking semantics for frames larger than the pipe.
            nix::fcntl::fcntl(
                &file,
                nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::empty()),
            )
            .context("restore blocking recording writes")?;
            *self = Self::Writing(file);
        }
        if let Self::Writing(file) = self {
            let len = u32::try_from(bytes.len()).context("native frame too large to record")?;
            file.write_all(&len.to_le_bytes())
                .context("write native frame length")?;
            file.write_all(bytes).context("write native frame")?;
        }
        Ok(())
    }
}

pub(crate) fn exit_error(message: String) -> anyhow::Error {
    if message.starts_with("Initial layout failed at ") {
        anyhow!("{message}\nRetry with --rows or --cols to give the initial layout more room.")
    } else {
        anyhow!("{message}")
    }
}

/// Why a window cannot use a session that sent `reason` before the window showed it: for a switch,
/// for the commit of a prepared one, and for the reconnect after a failed update. Only an error says
/// what failed. The other reasons address a client that was attached, and the session may still run,
/// as after a detach, so the message is neutral and the log tells them apart. Call it once for each
/// exit.
pub(crate) fn switch_exit_error(reason: ExitReason) -> anyhow::Error {
    match reason {
        ExitReason::Error(message) => exit_error(message),
        reason => {
            log::warn!("the session closed a connection that the window opened: {reason:?}");
            anyhow!("the session closed the connection before the window could use it")
        },
    }
}

pub fn headless(connection: Connection, args: &TerminalArgs) -> Result<()> {
    headless_since(connection, args, Instant::now())
}

/// Capture as [`headless`] does, with `--duration-secs` counted from `started`, which a remote
/// run takes before connecting.
pub fn headless_since(
    mut connection: Connection,
    args: &TerminalArgs,
    started: Instant,
) -> Result<()> {
    let mut skipped_after = None;
    let result = capture_headless(&mut connection, args, started, &mut skipped_after);
    // Keep stderr I/O outside the bounded wait for the server's exit.
    if let (Some(path), Some(seq)) = (&args.record, skipped_after) {
        writeln!(
            std::io::stderr(),
            "warning: recording {} ends at frame {seq}. Later frames were skipped because Yinz could not acknowledge that frame.",
            path.display()
        )
        .context("report incomplete headless recording")
        .non_fatal();
    }
    if connection.indexed {
        result.map_err(|error| indexed_attachment_error(&connection.name, error))
    } else {
        result
    }
}

/// A rejected opening can race the client's first write. Keep its read half alive
/// until the server explains the rejection or the original deadline expires.
#[derive(Default)]
pub(crate) struct OpeningWrites {
    named: bool,
    failure: std::cell::RefCell<Option<anyhow::Error>>,
}

impl OpeningWrites {
    pub fn named(named: bool) -> Self {
        Self {
            named,
            ..Default::default()
        }
    }

    pub fn is_named(&self) -> bool {
        self.named
    }

    pub fn pending(&self) -> bool {
        self.failure.borrow().is_some()
    }

    pub fn retain(&self, error: anyhow::Error, name: &str) -> Result<()> {
        let transport =
            error.is::<SendFailed>() || (error.is::<OfferWrite>() && error.is::<std::io::Error>());
        if !self.named || !transport {
            return Err(error);
        }
        self.failure.borrow_mut().get_or_insert_with(|| {
            error.context(format!(
                "Session {name:?} stopped accepting startup messages. {}",
                named_retry(name)
            ))
        });
        Ok(())
    }

    pub fn take(&self) -> Option<anyhow::Error> {
        self.failure.borrow_mut().take()
    }

    pub fn terminal(&self, message: &ServerToClientMsg) -> Result<()> {
        if let ServerToClientMsg::Exit { exit_reason } = message {
            let failure = self.take();
            if let ExitReason::Error(reason) = exit_reason {
                return Err(exit_error(reason.clone()));
            }
            if let Some(error) = failure {
                return Err(error);
            }
        }
        Ok(())
    }
}

/// Allow the server writer to drain its queued Exit after it stops reading the client's writes.
pub(crate) const CLOSED_WRITE_EXIT_GRACE: Duration = Duration::from_secs(1);

fn capture_headless(
    connection: &mut Connection,
    args: &TerminalArgs,
    started: Instant,
    skipped_after: &mut Option<u64>,
) -> Result<()> {
    let size = args.opening_size();
    let mut state = TerminalState::new(size.rows, size.cols);
    let mut recorder = Recorder::new(args.record.as_deref());
    let mut finish = args
        .duration_secs
        .map(|seconds| started + Duration::from_secs(seconds));
    let mut last_frame = None;
    let mut failed_ack = None;
    let mut writes = OpeningWrites::named(connection.named_startup);
    let mut handshake = Handshake::default();
    let opening_deadline = started + OPENING_TIMEOUT;
    loop {
        let deadline = if last_frame.is_some() {
            finish.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600))
        } else {
            finish.map_or(opening_deadline, |end| end.min(opening_deadline))
        };
        if Instant::now() >= deadline {
            if let Some(error) = failed_ack.or_else(|| writes.take()) {
                return Err(error);
            }
            if last_frame.is_none() {
                if finish == Some(deadline) {
                    return Err(recorder.before_first_repaint("Capture duration elapsed"));
                }
                return Err(handshake.timeout(&connection.endpoint, &connection.name));
            }
            break;
        }
        use yinz_ipc::ipc::IpcRecv;
        let message = match connection.receiver.recv_native_server_msg(Some(deadline)) {
            IpcRecv::Msg(message, _) => message,
            IpcRecv::Idle => continue,
            IpcRecv::Malformed => bail!(
                "invalid IPC message from native session {:?}",
                connection.name
            ),
            IpcRecv::Eof => {
                return Err(failed_ack.or_else(|| writes.take()).unwrap_or_else(|| {
                    anyhow!(
                        "native session {:?} closed the IPC stream before Exit",
                        connection.name
                    )
                }))
            },
        };
        {
            if writes.pending() {
                writes.terminal(&message)?;
                continue;
            }
            match handshake.control(
                &message,
                &connection.endpoint,
                &connection.name,
                &connection.sender,
                deadline,
                connection.write_timeout,
            ) {
                Ok(true) => continue,
                Ok(false) => {},
                Err(error) => {
                    writes.retain(error, &connection.name)?;
                    continue;
                },
            }
            match message {
                ServerToClientMsg::RenderFrame { frame } if failed_ack.is_none() => {
                    if last_frame.is_none() {
                        writes = Default::default();
                        handshake.begin_frames(&mut state)?;
                    }
                    let frame = handshake.render_frame(frame)?;
                    let applied = state
                        .apply_frame(&frame)
                        .context("apply headless native frame")?;
                    recorder.frame(&frame)?;
                    last_frame = Some(applied.seq);
                    connection.indexed = false;
                    if let Err(error) = send(
                        &connection.sender,
                        ClientToServerMsg::RenderFrameAck { seq: applied.seq },
                        connection.write_timeout.map(|bound| Instant::now() + bound),
                    ) {
                        if !error.is::<SendFailed>() {
                            return Err(error);
                        }
                        // KillSession closes the server's read half before its writer
                        // finishes. Keep reading this attachment, but never write again.
                        failed_ack = Some(error);
                        let until = Instant::now() + CLOSED_WRITE_EXIT_GRACE;
                        finish = Some(finish.map_or(until, |end| end.min(until)));
                    }
                },
                ServerToClientMsg::RenderFrame { .. } => {
                    // The unacknowledged frame was saved. Only later frames are lost.
                    *skipped_after = last_frame;
                },
                ServerToClientMsg::Exit {
                    exit_reason: yinz_ipc::ipc::ExitReason::Error(message),
                } => return Err(exit_error(message)),
                ServerToClientMsg::SwitchSession { connect_to_session } => {
                    let destination = connect_to_session.name.as_ref().map_or_else(
                        || "a new session".to_owned(),
                        |name| format!("{:?}", name.as_str()),
                    );
                    let boundary = last_frame.map_or_else(
                        || "before the first repaint".to_owned(),
                        |seq| format!("after frame {seq}"),
                    );
                    bail!("session {:?} requested a switch to {destination}; headless capture ended {boundary} on the source", connection.name);
                },
                ServerToClientMsg::Exit { exit_reason } if last_frame.is_none() => {
                    let reason = connection
                        .endpoint
                        .attachment_end(&connection.name, &exit_reason);
                    return Err(recorder.before_first_repaint(&reason));
                },
                ServerToClientMsg::Exit { .. } if failed_ack.is_some() => return Ok(()),
                ServerToClientMsg::Exit { .. } => break,
                ServerToClientMsg::ConfigFileUpdated if args.record.is_some() => {
                    log::info!("native recording received ConfigFileUpdated");
                },
                ServerToClientMsg::LogError { lines } => {
                    for line in lines {
                        log::error!("{line}");
                    }
                },
                _ => {},
            }
        }
    }
    send(
        &connection.sender,
        ClientToServerMsg::ClientExited,
        connection.write_timeout.map(|bound| Instant::now() + bound),
    )
    .non_fatal();
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub rows: usize,
    pub cols: usize,
    pub cell_width: usize,
    pub cell_height: usize,
}

#[cfg(test)]
#[path = "unit/session_tests.rs"]
mod tests;
