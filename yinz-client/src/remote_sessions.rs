//! SSH discovery and forwarding shared by startup and the attached session picker.
use crate::quic_tunnel::Tunnel;
use crate::remote_failure::{reported_error, BootstrapCategory, BootstrapError};
use interprocess::local_socket::prelude::*;
use serde::{Deserialize, Serialize};
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
use yinz_process::ssh::{self, Compression, HostForward, SshOptions};
pub use yinz_process::ssh::{TunnelReport, TunnelStatus, TUNNEL_CLOSE_LIMIT};
use yinz_runtime::{
    consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION},
    errors::prelude::*,
};
use yinz_session::sessions::validate_session_name;
pub use yinz_tunnel::relay_may_expire;
use yinz_types::envs::EnvironmentVariables;
use yinz_types::input::native_terminal::QuicKeepAlive;
use yinz_types::internal_ids::SessionName;
pub struct StartupCancellation {
    pub cancelled: Arc<AtomicBool>,
    handlers: Vec<signal_hook::SigId>,
}

impl StartupCancellation {
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn new() -> Result<Self> {
        let mut guard = Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            handlers: Vec::new(),
        };
        for signal in [SIGINT, SIGTERM, SIGQUIT, SIGHUP] {
            guard.handlers.push(
                signal_hook::flag::register(signal, guard.cancelled.clone())
                    .context("register remote startup cancellation")?,
            );
        }
        Ok(guard)
    }
}

impl Drop for StartupCancellation {
    fn drop(&mut self) {
        for handler in self.handlers.drain(..) {
            signal_hook::low_level::unregister(handler);
        }
    }
}

const ENDPOINT_LIMIT: usize = 8192;
#[derive(Debug, Serialize, Deserialize)]
pub struct Endpoint {
    pub session_name: String,
    pub socket: PathBuf,
    /// Legacy bootstrap identity, echoed for peers that require exact release names.
    pub yinz_version: String,
    /// Actual remote build; absent on peers predating protocol-based compatibility.
    #[serde(default)]
    pub build_version: Option<String>,
    pub contract_version: usize,
    /// Absent, and so 0, from remotes that predate bootstrap versioning.
    #[serde(default)]
    pub bootstrap_version: usize,
    /// Older hosts cannot parse the relay flag and always use 500 ms.
    #[serde(default)]
    pub supports_quic_keep_alive: bool,
}

/// The JSON reply of `yinz remote-relay`: where the relay for a session listens, on the host that
/// SSH reached, and how to recognize it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayEndpoint {
    /// UDP.
    pub port: u16,
    /// SHA-256 of the relay's certificate, as 64 hex digits.
    pub fingerprint: String,
}

fn versions(version: &str, contract: usize, bootstrap: usize) -> String {
    let bootstrap = match bootstrap {
        0 => "no remote bootstrap version".to_owned(),
        bootstrap => format!("remote bootstrap {bootstrap}"),
    };
    format!("Yinz {version}, client/server contract {contract}, {bootstrap}")
}

fn mismatch(peer: &str) -> anyhow::Error {
    anyhow!(
        "Yinz compatibility mismatch: this machine has {}; peer has {peer}. Use Yinz builds with matching client/server and SSH bootstrap contracts.",
        versions(VERSION, CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION)
    )
}

pub fn check_versions(version: &str, contract: usize, bootstrap: usize) -> Result<()> {
    if contract == CLIENT_SERVER_CONTRACT_VERSION && bootstrap == REMOTE_BOOTSTRAP_VERSION {
        return Ok(());
    }
    Err(mismatch(&versions(version, contract, bootstrap)))
}

/// A failed SSH bootstrap or discovery that [`bootstrap_failure`] does not recognize. OpenSSH's
/// own stderr (authentication, host key, a missing remote `yinz`) is kept with the suggested
/// action, so every remote command reports these failures the same way.
pub(crate) fn ssh_failure(what: &str, host: &str, output: &std::process::Output) -> anyhow::Error {
    anyhow!("{}", String::from_utf8_lossy(&output.stderr).trim()).context(format!(
        "SSH {what} on {host} failed ({}). Check key/agent authentication and that compatible Yinz is on the remote PATH",
        output.status
    ))
}

/// Explain a failed remote bootstrap or discovery from its stderr. A remote that rejects
/// `--bootstrap-version` or the subcommand predates [`REMOTE_BOOTSTRAP_VERSION`]; one that
/// rejects another flag is older but versioned; one that parsed it but disagrees says so.
/// A missing, already existing or unresponsive session is reported in the remote's own words.
pub fn bootstrap_failure(host: &str, stderr: &[u8]) -> Option<anyhow::Error> {
    let stderr = String::from_utf8_lossy(stderr);
    let mut lines = stderr.lines().map(str::trim);
    if let Some((
        category @ (BootstrapCategory::SessionMissing
        | BootstrapCategory::SessionExists
        | BootstrapCategory::Unresponsive),
        reported,
    )) = reported_error(&stderr)
    {
        return Some(
            BootstrapError {
                category,
                diagnostic: anyhow!("{host} reported: {reported}"),
            }
            .into(),
        );
    }
    if let Some(reported) = lines
        .clone()
        .find(|line| line.contains("Yinz compatibility mismatch"))
    {
        return Some(anyhow!(
            "{host} reported: {}",
            reported.trim_start_matches("Error: ")
        ));
    }
    let rejected = lines.find(|line| {
        line.contains("unexpected argument") || line.contains("unrecognized subcommand")
    })?;
    let unversioned = line_names_bootstrap_flag_or_subcommand(rejected);
    Some(mismatch(&format!(
        "an older Yinz on {host}{} (it reported: {})",
        if unversioned {
            " with no remote bootstrap version"
        } else {
            ""
        },
        rejected.trim_start_matches("error: ")
    )))
}

/// Whether clap's rejection is of `--bootstrap-version` itself or of the whole subcommand, the
/// only rejections that prove the remote predates bootstrap versioning.
fn line_names_bootstrap_flag_or_subcommand(line: &str) -> bool {
    line.contains("unrecognized subcommand") || line.contains("'--bootstrap-version'")
}

/// Checks that `host` is a destination ssh would accept as one, not as an option.
pub fn validate_host(host: &str) -> Result<()> {
    ssh::validate_ssh_host(host)
}

pub fn validate_name(name: &str) -> Result<()> {
    validate_session_name(name).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        !name.chars().any(char::is_control),
        "session name contains control characters"
    );
    Ok(())
}

/// `name` is the session asked for; without one, the remote named it.
pub fn parse_endpoint(bytes: &[u8], name: Option<&str>) -> Result<Endpoint> {
    anyhow::ensure!(
        bytes.len() <= ENDPOINT_LIMIT,
        "remote endpoint response exceeds {ENDPOINT_LIMIT} bytes"
    );
    let endpoint: Endpoint = serde_json::from_slice(bytes).context(
        "invalid remote endpoint response; the SSH command must print only Yinz's JSON response",
    )?;
    check_versions(
        endpoint
            .build_version
            .as_deref()
            .unwrap_or(&endpoint.yinz_version),
        endpoint.contract_version,
        endpoint.bootstrap_version,
    )?;
    match name {
        Some(name) => anyhow::ensure!(
            endpoint.session_name == name,
            "remote endpoint returned a different session name"
        ),
        None => validate_name(&endpoint.session_name)
            .context("remote endpoint returned an invalid session name")?,
    }
    let socket = endpoint
        .socket
        .to_str()
        .context("remote socket path is not UTF-8")?;
    anyhow::ensure!(
        endpoint.socket.is_absolute() && !socket.chars().any(char::is_control),
        "invalid remote socket path"
    );
    Ok(endpoint)
}

pub fn probe(socket: &Path) -> Result<()> {
    probe_until(
        socket,
        &AtomicBool::new(false),
        Instant::now() + Duration::from_secs(5),
    )
}

fn probe_until(socket: &Path, cancelled: &AtomicBool, deadline: Instant) -> Result<()> {
    let stream = yinz_ipc::consts::ipc_connect(socket).context("connect to session socket")?;
    stream
        .set_recv_timeout(Some(remaining(deadline)?))
        .context("bound session probe reply")?;
    stream
        .set_send_timeout(Some(remaining(deadline)?))
        .context("bound session probe request")?;
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut receiver = sender
        .get_receiver::<ServerToClientMsg>()
        .context("read session probe")?;
    sender
        .send_client_msg_until(ClientToServerMsg::ConnStatus, deadline)
        .context("send session probe")?;
    loop {
        ssh::check_cancelled(Some(cancelled))?;
        remaining(deadline)?;
        match receiver.recv_server_msg_until(deadline.min(Instant::now() + Duration::from_millis(100))) {
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => break,
            IpcRecv::Idle => {},
            _ => bail!("session did not answer through the socket; check SSH Unix-socket forwarding permissions and server responsiveness"),
        }
    }
    Ok(())
}

/// One budget for a first attachment's bootstrap, forwarding and probing.
pub const CONNECT_BUDGET: Duration = Duration::from_secs(85);

/// `sockets` is the local socket dir, under which the forward to the remote session listens;
/// every bootstrap here takes it.
pub fn connect(
    sockets: &Path,
    host: &str,
    name: &str,
    create: bool,
    cancelled: &AtomicBool,
    env: &EnvironmentVariables,
) -> Result<HostForward> {
    connect_until(
        sockets,
        host,
        name,
        create,
        cancelled,
        Instant::now() + CONNECT_BUDGET,
        env,
    )
}

/// Create a new session on `host`, named by the remote when `name` is absent, and return
/// its forward with the session's name.
pub fn connect_new(
    sockets: &Path,
    host: &str,
    name: Option<&str>,
    cancelled: &AtomicBool,
    env: &EnvironmentVariables,
) -> Result<(HostForward, String)> {
    bootstrap_until(
        sockets,
        host,
        Request::New(name),
        None,
        cancelled,
        Instant::now() + CONNECT_BUDGET,
        env,
    )
    .map(|opened| (opened.forward, opened.session))
}

/// One budget covers bootstrap, forwarding and probing during recovery.
pub(crate) fn connect_until(
    sockets: &Path,
    host: &str,
    name: &str,
    create: bool,
    cancelled: &AtomicBool,
    deadline: Instant,
    env: &EnvironmentVariables,
) -> Result<HostForward> {
    let request = if create {
        Request::Create(name)
    } else {
        Request::Attach(name)
    };
    bootstrap_until(sockets, host, request, None, cancelled, deadline, env)
        .map(|opened| opened.forward)
}

/// What the remote bootstrap is asked to do with the session.
#[derive(Clone, Copy)]
enum Request<'a> {
    Attach(&'a str),
    /// Attach, creating or resurrecting the session when it is absent.
    Create(&'a str),
    /// A session under an untaken name, which the remote picks when none is given.
    New(Option<&'a str>),
}

impl<'a> Request<'a> {
    fn flag(self) -> Option<&'static str> {
        match self {
            Request::Attach(_) => None,
            Request::Create(_) => Some("--create"),
            Request::New(_) => Some("--new"),
        }
    }

    fn name(self) -> Option<&'a str> {
        match self {
            Request::Attach(name) | Request::Create(name) => Some(name),
            Request::New(name) => name,
        }
    }
}

/// SSH running `args` on `host`, quoted for its shell and without a remote terminal.
pub fn ssh_command(
    host: &str,
    args: &[impl AsRef<str>],
    env: &EnvironmentVariables,
) -> Result<Command> {
    ssh_command_with(&[], host, args, env)
}

/// [`ssh_command`] with more ssh `options`.
pub(crate) fn ssh_command_with(
    options: &[&str],
    host: &str,
    args: &[impl AsRef<str>],
    env: &EnvironmentVariables,
) -> Result<Command> {
    ssh::validate_ssh_host(host).context("validate SSH host")?;
    let remote_command = args
        .iter()
        .map(|arg| ssh::shell_argument(arg.as_ref()))
        .collect::<Result<Vec<_>>>()
        .context("quote remote command")?
        .join(" ");
    let mut command = Command::new("ssh");
    command
        .envs(env.inner())
        .args(ssh::ssh_forward_args(&SshOptions::default()))
        .args(options)
        .args(["-T", "--", host, &remote_command]);
    Ok(command)
}

/// Older SSH bootstraps checked the release string before checking either wire
/// contract. Retry only their explicit compatibility refusal, using their build
/// identity in that legacy field. Both protocol numbers still have to match;
/// ordinary SSH or startup failures must never cause a second startup attempt.
fn compatible_bootstrap(
    host: &str,
    args: &[impl AsRef<str>],
    env: &EnvironmentVariables,
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Result<std::process::Output> {
    compatible_bootstrap_with_version(host, args, env, cancelled, deadline)
        .map(|(output, _)| output)
}

/// Negotiate using a read-only operation before streaming a command. Never retry
/// a mutating remote command: a lost response does not mean it failed to run.
pub fn negotiate_legacy_version(
    host: &str,
    env: &EnvironmentVariables,
    cancelled: &AtomicBool,
) -> Result<String> {
    let args = [
        "yinz",
        "remote-sessions",
        "--client-version",
        VERSION,
        "--contract-version",
        &CLIENT_SERVER_CONTRACT_VERSION.to_string(),
        "--bootstrap-version",
        &REMOTE_BOOTSTRAP_VERSION.to_string(),
    ];
    let (output, version) = compatible_bootstrap_with_version(
        host,
        &args,
        env,
        cancelled,
        Instant::now() + Duration::from_secs(25),
    )?;
    anyhow::ensure!(
        output.status.success(),
        "negotiate remote wire contracts: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    parse_sessions(host, &output.stdout).context("validate remote wire contracts")?;
    Ok(version)
}

fn compatible_bootstrap_with_version(
    host: &str,
    args: &[impl AsRef<str>],
    env: &EnvironmentVariables,
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Result<(std::process::Output, String)> {
    let mut args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
    let index = args
        .iter()
        .position(|arg| arg == "--client-version")
        .context("bootstrap has no legacy version argument")?
        + 1;
    let original = args
        .get(index)
        .context("bootstrap has no version value")?
        .clone();
    // A discovery reply is one JSON document. Keeping its tail can discard
    // the only running session along with the beginning of the document.
    let capture = if args.get(1).is_some_and(|arg| arg == "remote-sessions") {
        ssh::inventory_output
    } else {
        ssh::bootstrap_output
    };
    let output = capture(
        &mut ssh_command(host, &args, env)?,
        remaining(deadline)?,
        Some(cancelled),
    )
    .context("run versioned SSH bootstrap")?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success()
        || !stderr.contains("Yinz compatibility mismatch")
        || matches!(
            reported_error(&stderr),
            Some((BootstrapCategory::Unresponsive, _))
        )
    {
        return Ok((output, original));
    }
    let peer = ssh::bootstrap_output(
        &mut ssh_command(host, &["yinz", "--version"], env)?,
        remaining(deadline)?,
        Some(cancelled),
    )
    .context("read legacy bootstrap build identity")?;
    if !peer.status.success() {
        return Ok((output, original));
    }
    let peer_version = legacy_build_identity(&peer.stdout)?;
    let advertised = args
        .get_mut(index)
        .context("bootstrap has no legacy version value")?;
    if *advertised == peer_version {
        return Ok((output, original));
    }
    *advertised = peer_version.to_owned();
    let output = capture(
        &mut ssh_command(host, &args, env)?,
        remaining(deadline)?,
        Some(cancelled),
    )
    .context("retry legacy SSH bootstrap with unchanged wire contracts")?;
    Ok((output, peer_version.to_owned()))
}

fn legacy_build_identity(bytes: &[u8]) -> Result<&str> {
    anyhow::ensure!(bytes.len() <= 256, "oversized remote build identity");
    let version = std::str::from_utf8(bytes)
        .context("decode remote build identity")?
        .trim()
        .strip_prefix("yinz ")
        .context("unexpected remote build identity")?;
    anyhow::ensure!(
        !version.is_empty()
            && !version.chars().any(char::is_whitespace)
            && !version.chars().any(char::is_control),
        "invalid remote build identity"
    );
    Ok(version)
}

/// The local executable and requested interval for a native window's tunnel.
#[derive(Clone, Copy)]
pub struct QuicTunnel<'a> {
    pub helper: &'a Path,
    pub keep_alive: QuicKeepAlive,
}

struct Bootstrapped {
    forward: HostForward,
    session: String,
    /// The effective delay after accounting for older hosts. Absent on SSH.
    contact_lost_after: Option<Duration>,
}

/// Bootstrap the session once, then forward through QUIC if requested and available.
fn bootstrap_until(
    sockets: &Path,
    host: &str,
    request: Request,
    tunnel: Option<QuicTunnel<'_>>,
    cancelled: &AtomicBool,
    deadline: Instant,
    env: &EnvironmentVariables,
) -> Result<Bootstrapped> {
    ssh::validate_ssh_host(host)?;
    let name = request.name();
    if let Some(name) = name {
        validate_name(name)?;
    }
    let mut args = vec![
        "yinz".to_owned(),
        "remote-session".to_owned(),
        "--client-version".to_owned(),
        VERSION.to_owned(),
        "--contract-version".to_owned(),
        CLIENT_SERVER_CONTRACT_VERSION.to_string(),
        "--bootstrap-version".to_owned(),
        REMOTE_BOOTSTRAP_VERSION.to_string(),
    ];
    args.extend(request.flag().map(str::to_owned));
    if let Some(name) = name {
        args.extend(["--".to_owned(), name.to_owned()]);
    }
    let output = compatible_bootstrap(
        host,
        &args,
        env,
        cancelled,
        deadline.min(Instant::now() + Duration::from_secs(60)),
    )
    .with_context(|| format!("run remote session bootstrap on {host}"))?;
    if !output.status.success()
        && let Some(error) = bootstrap_failure(host, &output.stderr)
    {
        return Err(error);
    }
    if !output.status.success() {
        return Err(ssh_failure("bootstrap", host, &output));
    }
    let endpoint = parse_endpoint(&output.stdout, name)
        .map_err(|diagnostic| crate::remote_failure::BootstrapError {
            category: crate::remote_failure::BootstrapCategory::Configuration,
            diagnostic,
        })
        .with_context(|| format!("read endpoint from {host}"))?;
    ssh::check_cancelled(Some(cancelled))?;
    let tunnelled = match tunnel {
        Some(QuicTunnel { helper, keep_alive }) => Tunnel {
            keep_alive: endpoint.supports_quic_keep_alive.then_some(keep_alive),
            sockets,
            host,
            session: &endpoint.session_name,
            helper,
            env,
            cancelled,
            deadline,
        }
        .open()?,
        None => None,
    };
    let (forward, contact_lost_after) = match tunnelled {
        Some((forward, delay)) => (forward, Some(delay)),
        None => (
            ssh_forward(sockets, host, &endpoint, cancelled, deadline, env)?,
            None,
        ),
    };
    Ok(Bootstrapped {
        forward,
        session: endpoint.session_name,
        contact_lost_after,
    })
}

/// A probed `ssh -L` forward to a bootstrapped session.
fn ssh_forward(
    sockets: &Path,
    host: &str,
    endpoint: &Endpoint,
    cancelled: &AtomicBool,
    deadline: Instant,
    env: &EnvironmentVariables,
) -> Result<HostForward> {
    let name = &endpoint.session_name;
    let socket = client_socket(sockets)?;
    let mut forward = HostForward::start_until(
        host,
        &SshOptions::default(),
        &socket,
        endpoint
            .socket
            .to_str()
            .context("remote socket is not UTF-8")?,
        Some(cancelled),
        deadline,
        env,
        Compression::On,
    )
    // A session the remote just created and named is otherwise left behind unnamed.
    .with_context(|| format!("forward remote session {name:?} on {host}"))?;
    probe_forward(&mut forward, name, host, "SSH", cancelled, deadline)?;
    Ok(forward)
}

/// Check that the session answers through `forward`, whose child `via` names. A failure includes
/// what the child reported.
pub(crate) fn probe_forward(
    forward: &mut HostForward,
    name: &str,
    host: &str,
    via: &str,
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Result<()> {
    ssh::check_cancelled(Some(cancelled))?;
    let probed = probe_until(forward.socket(), cancelled, deadline);
    ssh::check_cancelled(Some(cancelled))?;
    if let Err(error) = probed {
        let stderr = forward.diagnostics()?;
        let error = if stderr.is_empty() {
            error
        } else {
            anyhow!(stderr).context(format!("{error:#}"))
        };
        return Err(error).with_context(|| {
            format!("remote session {name:?} on {host} is unreachable through {via}")
        });
    }
    Ok(())
}

pub(crate) fn remaining(deadline: Instant) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!remaining.is_zero(), "Remote attachment deadline expired");
    Ok(remaining)
}

pub fn client_socket(session_directory: &Path) -> Result<PathBuf> {
    let directory = session_directory
        .parent()
        .context("session socket directory has no parent")?
        .join("client");
    yinz_runtime::shared::ensure_secure_dir(&directory)?;
    let directory = directory
        .canonicalize()
        .context("resolve client tunnel directory")?;
    Ok(directory.join(format!(
        "{}.sock",
        &uuid::Uuid::new_v4().simple().to_string()[..24]
    )))
}

#[derive(Debug, Serialize, Deserialize)]
struct SessionList {
    /// Legacy bootstrap identity, echoed for peers that require exact release names.
    pub yinz_version: String,
    /// Actual remote build; absent on peers predating protocol-based compatibility.
    #[serde(default)]
    pub build_version: Option<String>,
    pub contract_version: usize,
    #[serde(default)]
    pub bootstrap_version: usize,
    sessions: Vec<(SessionName, Duration, yinz_cli::sessions::SessionListing)>,
}

/// How long a discovery without a caller deadline may take.
pub const DISCOVERY_BUDGET: Duration = Duration::from_secs(10);

pub fn discover(
    host: &str,
    cancelled: &AtomicBool,
    env: &EnvironmentVariables,
) -> Result<Vec<yinz_cli::session_picker::PickerRow>> {
    discover_until(host, cancelled, Instant::now() + DISCOVERY_BUDGET, env)
}

/// List the sessions on `host` within the caller's `deadline`. An expired deadline starts no SSH.
pub fn discover_until(
    host: &str,
    cancelled: &AtomicBool,
    deadline: Instant,
    env: &EnvironmentVariables,
) -> Result<Vec<yinz_cli::session_picker::PickerRow>> {
    let bytes = session_query(host, cancelled, deadline, env, None)?;
    parse_sessions(host, &bytes)
}

fn session_query(
    host: &str,
    cancelled: &AtomicBool,
    deadline: Instant,
    env: &EnvironmentVariables,
    names: Option<&str>,
) -> Result<Vec<u8>> {
    remaining(deadline).with_context(|| format!("discover sessions on {host}"))?;
    let contract = CLIENT_SERVER_CONTRACT_VERSION.to_string();
    let bootstrap = REMOTE_BOOTSTRAP_VERSION.to_string();
    let mut args = vec![
        "yinz",
        "remote-sessions",
        "--client-version",
        VERSION,
        "--contract-version",
        &contract,
        "--bootstrap-version",
        &bootstrap,
    ];
    if let Some(names) = names {
        args.extend(["--check-names", names]);
    }
    let output = compatible_bootstrap(host, &args, env, cancelled, deadline)
        .with_context(|| format!("discover sessions on {host}"))?;
    if !output.status.success()
        && let Some(error) = bootstrap_failure(host, &output.stderr)
    {
        return Err(error);
    }
    if !output.status.success() {
        return Err(ssh_failure("discovery", host, &output));
    }
    Ok(output.stdout)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    Running,
    Saved,
    Absent,
    Unknown,
}

/// An ordinary discovery reply, including an empty list, cannot prove absence.
#[derive(Debug, Serialize, Deserialize)]
pub struct SessionChecks {
    yinz_version: String,
    contract_version: usize,
    bootstrap_version: usize,
    pub checks: Vec<(String, Availability)>,
}

fn validate_names(names: &[String]) -> Result<()> {
    anyhow::ensure!(
        (1..=9).contains(&names.len()),
        "Expected one to nine session names"
    );
    for name in names {
        validate_name(name)?;
    }
    Ok(())
}

/// Use the same strict socket and checkpoint reads here and in the SSH bootstrap.
/// A refused connection, an unreadable checkpoint or a busy writer is inconclusive.
fn availability(paths: &yinz_runtime::RuntimePaths, name: &SessionName) -> Availability {
    use yinz_ipc::probe::SessionProbe;
    use yinz_runtime::session_checkpoint::SessionCheckpoint;
    match yinz_session::sessions::named_socket_status(paths, name, None) {
        Ok(SessionProbe::Alive) => Availability::Running,
        Ok(SessionProbe::Absent) => {
            match SessionCheckpoint::read_named(&paths.session_info_folder(name))
                .and_then(|checkpoint| checkpoint.existing_layout_path())
            {
                Ok(Some(_)) => Availability::Saved,
                Ok(None) => Availability::Absent,
                Err(_) => Availability::Unknown,
            }
        },
        _ => Availability::Unknown,
    }
}

pub fn check_local_names(
    paths: &yinz_runtime::RuntimePaths,
    names: &[String],
) -> Result<SessionChecks> {
    validate_names(names)?;
    Ok(SessionChecks {
        yinz_version: VERSION.into(),
        contract_version: CLIENT_SERVER_CONTRACT_VERSION,
        bootstrap_version: REMOTE_BOOTSTRAP_VERSION,
        checks: names
            .iter()
            .map(|name| (name.clone(), availability(paths, &SessionName::new(name))))
            .collect(),
    })
}

pub fn check_remote_names(
    host: &str,
    names: &[String],
    cancelled: &AtomicBool,
    env: &EnvironmentVariables,
) -> Result<SessionChecks> {
    validate_names(names)?;
    let encoded = serde_json::to_string(names).context("encode session names")?;
    let bytes = session_query(
        host,
        cancelled,
        Instant::now() + DISCOVERY_BUDGET,
        env,
        Some(&encoded),
    )?;
    ssh::check_cancelled(Some(cancelled))?;
    parse_checks(names, &bytes)
}

fn parse_checks(names: &[String], bytes: &[u8]) -> Result<SessionChecks> {
    let response: SessionChecks = serde_json::from_slice(bytes).context("decode session checks")?;
    check_versions(
        &response.yinz_version,
        response.contract_version,
        response.bootstrap_version,
    )?;
    anyhow::ensure!(
        response.checks.iter().map(|(name, _)| name).eq(names),
        "Remote session checks did not match the requested names"
    );
    Ok(response)
}

pub fn parse_sessions(
    host: &str,
    bytes: &[u8],
) -> Result<Vec<yinz_cli::session_picker::PickerRow>> {
    use yinz_cli::session_picker::{Destination, PickerRow};
    let response: SessionList = serde_json::from_slice(bytes).context("decode remote sessions")?;
    check_versions(
        response
            .build_version
            .as_deref()
            .unwrap_or(&response.yinz_version),
        response.contract_version,
        response.bootstrap_version,
    )?;
    response
        .sessions
        .into_iter()
        .filter(|(_, _, listing)| *listing != yinz_cli::sessions::SessionListing::Exited)
        .map(|(name, age, listing)| {
            validate_name(name.as_str())?;
            Ok(PickerRow {
                label: format!("{host} / {name}"),
                destination: Some(Destination::Remote {
                    host: host.to_owned(),
                    name,
                }),
                age,
                listing,
                current: false,
                status: None,
            })
        })
        .collect()
}

/// What discovery leaves to decide without asking anyone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovered {
    /// The host's only running session.
    Only(SessionName),
    /// The host has no sessions at all.
    Empty,
    /// None or several of the listed sessions are running; someone has to choose.
    Choose(Vec<yinz_cli::session_picker::PickerRow>),
}

/// The selection every caller shares: the only running session is chosen, and nothing else is.
pub fn select_discovered(rows: Vec<yinz_cli::session_picker::PickerRow>) -> Discovered {
    use yinz_cli::session_picker::Destination;
    if rows.is_empty() {
        return Discovered::Empty;
    }
    let mut candidates = rows
        .iter()
        .filter(|row| row.listing == yinz_cli::sessions::SessionListing::Running)
        .filter_map(|row| row.destination.as_ref());
    if let (Some(Destination::Remote { name, .. }), None) = (candidates.next(), candidates.next()) {
        return Discovered::Only(name.clone());
    }
    Discovered::Choose(rows)
}

/// Discovery found nothing to attach to, and no one can be asked whether to create a session.
pub fn no_sessions_error(host: &str) -> anyhow::Error {
    anyhow!("No active yinz sessions found on {host}. Start one with `yinz --remote {host}`.")
}

/// Discovery found no single session to attach to, and no one can be asked to choose.
pub fn session_choice_error(
    host: &str,
    rows: &[yinz_cli::session_picker::PickerRow],
) -> anyhow::Error {
    anyhow!(
        "Specify a session name with `yinz attach --remote {host} SESSION`, or use a terminal to choose. Sessions on {host}: {}",
        rows.iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

// Fatal terminal exits skip destructors, so keep weak references to every owned forward,
// whichever child process serves it.
type ForwardSlot = std::sync::Arc<std::sync::Mutex<Option<HostForward>>>;
static FORWARDS: std::sync::Mutex<Vec<std::sync::Weak<std::sync::Mutex<Option<HostForward>>>>> =
    std::sync::Mutex::new(Vec::new());
static CLIENT_FORWARD: std::sync::Mutex<Option<ClientForward>> = std::sync::Mutex::new(None);
pub(crate) struct ClientForward {
    _forward: ForwardSlot,
    socket: PathBuf,
}
impl ClientForward {
    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }
}
extern "C" fn cleanup_forwards() {
    let forwards: Vec<_> = FORWARDS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect();
    for forward in forwards {
        let owned = forward
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        // Killing the child process and joining its output reader must not hold ownership locks.
        drop(owned);
    }
}
#[expect(
    unsafe_code,
    reason = "std and nix have no hook that runs when `process::exit` ends the process"
)]
pub(crate) fn own_forward(forward: HostForward) -> ClientForward {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        // SAFETY: the callback is a function of this binary, which is never unloaded. It aborts
        // instead of unwinding into C, and uses only statics that are never destroyed.
        unsafe { nix::libc::atexit(cleanup_forwards) };
    });
    let socket = forward.socket().to_owned();
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(forward)));
    let mut forwards = FORWARDS.lock().unwrap_or_else(|error| error.into_inner());
    forwards.retain(|forward| forward.strong_count() > 0);
    forwards.push(std::sync::Arc::downgrade(&slot));
    ClientForward {
        _forward: slot,
        socket,
    }
}
pub(crate) fn set_owned_forward(forward: Option<ClientForward>) {
    let previous = std::mem::replace(
        &mut *CLIENT_FORWARD
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
        forward,
    );
    drop(previous);
}
pub fn set_forward(forward: Option<HostForward>) {
    set_owned_forward(forward.map(own_forward));
}

/// Collect the old forward's diagnostic before releasing its private socket and child process.
pub(crate) fn release_forward() -> String {
    let forward = CLIENT_FORWARD
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    forward
        .and_then(|forward| {
            let owned = forward
                ._forward
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            owned.and_then(|mut owned| owned.diagnostics().ok())
        })
        .unwrap_or_default()
}

/// The session a prepared remote attachment reaches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTarget {
    /// An existing session.
    Attach(String),
    /// A session, created or resurrected when it is absent.
    Create(String),
    /// A session under an untaken name, which the remote picks when none is given.
    New(Option<String>),
    /// The host's only running session; anything else is reported without creating one.
    Discover,
}

/// Bootstrap, forward and probe a remote session without a terminal: no prompts, no signal
/// handlers. `host` is an OpenSSH destination, such as an `ssh_config` alias, which ssh itself
/// resolves under the same options, configured environment and compatibility checks as every
/// other remote entry point. `deadline` bounds every stage, `cancelled` is checked between
/// and during them, and whatever an error interrupts is released before it returns. A session
/// the remote created for `Create` or `New` stays on the remote.
///
/// `tunnel` gives the helper executable and keep-alive interval. `None` means
/// SSH forwarding only. It is explicit because this process need not be `yinz`. With a tunnel, SSH
/// still bootstraps the session, and it forwards the same session, without a second bootstrap, if
/// UDP does not connect, or the host has no relay command or no free port. The log says why.
pub fn prepare_remote(
    sockets: &Path,
    host: &str,
    target: RemoteTarget,
    tunnel: Option<QuicTunnel<'_>>,
    env: &EnvironmentVariables,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<PreparedRemote> {
    ssh::check_cancelled(Some(cancelled))?;
    ssh::validate_ssh_host(host).context("validate SSH host")?;
    let name = match &target {
        RemoteTarget::Attach(name) | RemoteTarget::Create(name) | RemoteTarget::New(Some(name)) => {
            Some(name.as_str())
        },
        RemoteTarget::New(None) | RemoteTarget::Discover => None,
    };
    if let Some(name) = name {
        validate_name(name).context("validate remote session name")?;
    }
    remaining(deadline)?;
    let discovered;
    let request = match &target {
        RemoteTarget::Attach(name) => Request::Attach(name),
        RemoteTarget::Create(name) => Request::Create(name),
        RemoteTarget::New(name) => Request::New(name.as_deref()),
        RemoteTarget::Discover => {
            let rows = discover_until(
                host,
                cancelled,
                deadline.min(Instant::now() + DISCOVERY_BUDGET),
                env,
            )?;
            ssh::check_cancelled(Some(cancelled))?;
            discovered = match select_discovered(rows) {
                Discovered::Only(name) => name,
                Discovered::Empty => return Err(no_sessions_error(host)),
                Discovered::Choose(rows) => return Err(session_choice_error(host, &rows)),
            };
            Request::Attach(discovered.as_str())
        },
    };
    let Bootstrapped {
        forward,
        session,
        contact_lost_after,
    } = bootstrap_until(sockets, host, request, tunnel, cancelled, deadline, env)?;
    Ok(PreparedRemote::owning(
        host,
        SessionName::new(session),
        forward,
        contact_lost_after,
    ))
}

/// A remote session ready to attach to through a forward this value alone owns. Dropping it
/// ends and reaps the forward's child process and removes its local socket, leaving every
/// other attachment's forward, and the terminal client's own, untouched. A QUIC tunnel gets up to
/// 1.5 s to tell the remote relay; `ssh` is killed at once.
pub struct PreparedRemote {
    host: String,
    session: SessionName,
    forward: ClientForward,
    contact_lost_after: Option<Duration>,
}

impl std::fmt::Debug for PreparedRemote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedRemote")
            .field("host", &self.host)
            .field("session", &self.session)
            .field("socket", &self.socket())
            .finish()
    }
}

impl PreparedRemote {
    fn owning(
        host: &str,
        session: SessionName,
        forward: HostForward,
        contact_lost_after: Option<Duration>,
    ) -> Self {
        Self {
            host: host.to_owned(),
            session,
            forward: own_forward(forward),
            contact_lost_after,
        }
    }

    /// The SSH destination as the caller gave it.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn session(&self) -> &SessionName {
        &self.session
    }

    /// The forward's local socket, under the canonical client tunnel directory.
    pub fn socket(&self) -> &Path {
        self.forward.socket()
    }

    /// A new connection to the session through this forward.
    pub fn connect(&self) -> Result<interprocess::local_socket::Stream> {
        yinz_ipc::consts::ipc_connect(self.socket()).with_context(|| {
            format!(
                "connect to remote session {:?} on {} through its forward",
                self.session.as_str(),
                self.host
            )
        })
    }

    /// What the helper of a QUIC tunnel last reported. `None` means that `ssh -L` serves this
    /// forward, whichever transport was configured.
    pub fn tunnel_status(&self) -> Option<TunnelStatus> {
        self.tunnel_report().map(|report| report.status)
    }

    fn tunnel_report(&self) -> Option<TunnelReport> {
        self.forward
            ._forward
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .and_then(HostForward::tunnel_report)
    }

    /// The latest report and the awake silence it takes this particular helper to report a loss.
    pub fn tunnel_contact(&self) -> Option<(TunnelReport, Duration)> {
        Some((self.tunnel_report()?, self.contact_lost_after?))
    }

    /// Whether a QUIC tunnel serves this forward, and not `ssh -L`.
    pub fn over_quic(&self) -> bool {
        self.tunnel_status().is_some()
    }

    /// What the forward's child process has reported so far. Later reports are lost.
    pub fn diagnostics(&self) -> String {
        self.forward
            ._forward
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_mut()
            .and_then(|forward| forward.diagnostics().ok())
            .unwrap_or_default()
    }

    /// Release the forward, returning what its child process reported.
    pub fn release(self) -> String {
        let owned = self
            .forward
            ._forward
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        owned
            .and_then(|mut owned| owned.diagnostics().ok())
            .unwrap_or_default()
    }

    /// A prepared attachment over a forward that the `ssh` on `env`'s `PATH` serves at
    /// `local_socket`, owned exactly as [`prepare_remote`] owns one.
    #[cfg(any(test, feature = "attachment-test-support"))]
    pub fn forward_for_test(
        local_socket: &Path,
        host: &str,
        session: SessionName,
        env: &EnvironmentVariables,
        deadline: Instant,
    ) -> Result<Self> {
        let forward = HostForward::start_until(
            host,
            &SshOptions::default(),
            local_socket,
            "/remote/socket",
            None,
            deadline,
            env,
            Compression::On,
        )
        .context("start test forward")?;
        Ok(Self::owning(host, session, forward, None))
    }

    /// The same over a tunnel whose helper is `command`. It must report `ready` once it serves
    /// `local_socket`.
    #[cfg(any(test, feature = "attachment-test-support"))]
    pub fn tunnel_for_test(
        local_socket: &Path,
        host: &str,
        session: SessionName,
        command: std::process::Command,
        keep_alive: QuicKeepAlive,
        deadline: Instant,
    ) -> Result<Self> {
        let (mut tunnel, first) =
            HostForward::start_tunnel(host, command, local_socket, "test identity", None, deadline)
                .context("start test tunnel")?;
        anyhow::ensure!(
            first == ssh::FirstLine::Line("ready".into()),
            "the test tunnel reported {first:?}: {}",
            tunnel.diagnostics()?
        );
        Ok(Self::owning(
            host,
            session,
            tunnel,
            Some(yinz_tunnel::contact_lost_after(keep_alive.millis())),
        ))
    }
}

#[cfg(test)]
#[path = "unit/remote_prepare.rs"]
mod prepare_tests;

#[cfg(test)]
#[path = "unit/remote_forward_cleanup.rs"]
mod cleanup_tests;

#[cfg(test)]
#[path = "unit/forward_child.rs"]
mod forward_child_tests;

pub(crate) fn attachment_rejected(reason: yinz_ipc::ipc::ExitReason) -> anyhow::Error {
    crate::remote_failure::BootstrapError {
        category: crate::remote_failure::BootstrapCategory::AttachmentRejected,
        diagnostic: anyhow!("Destination rejected attachment: {reason}"),
    }
    .into()
}

/// Query or acknowledge remote recovery offers through the versioned SSH endpoint.
pub fn recovery_request(
    host: &str,
    cancelled: &AtomicBool,
    env: &EnvironmentVariables,
    dismiss: Option<&str>,
) -> Result<Vec<yinz_runtime::session_recovery::Candidate>> {
    let contract = CLIENT_SERVER_CONTRACT_VERSION.to_string();
    let bootstrap = REMOTE_BOOTSTRAP_VERSION.to_string();
    let mut args = vec![
        "yinz",
        "remote-sessions",
        "--client-version",
        VERSION,
        "--contract-version",
        &contract,
        "--bootstrap-version",
        &bootstrap,
        "--recovery",
    ];
    if let Some(dismiss) = dismiss {
        args.extend(["--dismiss-recovery", dismiss]);
    }
    let output = compatible_bootstrap(
        host,
        &args,
        env,
        cancelled,
        Instant::now() + Duration::from_secs(10),
    )
    .context("request remote recovery")?;
    anyhow::ensure!(
        output.status.success(),
        "Remote recovery failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    if dismiss.is_some() {
        return Ok(Vec::new());
    }
    let candidates: Vec<yinz_runtime::session_recovery::Candidate> =
        serde_json::from_slice(&output.stdout).context("decode remote recovery candidates")?;
    for candidate in &candidates {
        validate_name(&candidate.name)?;
    }
    Ok(candidates)
}

#[cfg(test)]
#[path = "unit/remote_compatibility.rs"]
mod compatibility_tests;
