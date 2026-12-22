//! `yinz remote-relay`: gives one QUIC client access to one session on this host.
//!
//! SSH runs the command. It checks compatibility, finds the session, and starts itself again as a
//! detached relay process, which binds a UDP port and generates a one-time certificate. The command
//! then prints the port and the certificate's fingerprint as one JSON line and exits, and with it
//! the SSH connection. The relay ends by itself; see [`yinz_tunnel::serve`].
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::IpAddr,
    ops::RangeInclusive,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use yinz_client::remote_failure::{BootstrapCategory, BootstrapError};
use yinz_client::remote_sessions::{check_versions, validate_name, RelayEndpoint};
use yinz_ipc::probe::SessionProbe;
use yinz_runtime::{errors::prelude::*, RuntimePaths};
use yinz_session::sessions::session_status;
use yinz_tunnel::{Fingerprint, Identity};
use yinz_types::internal_ids::SessionName;

use crate::remote_session::{remote_socket_dir, unavailable_session};

/// The UDP ports a relay may use. docs/REMOTE_SESSIONS.md names them for firewall rules.
const PORTS: RangeInclusive<u16> = 60000..=61000;
/// How long the relay may take to report its port. It repeats the session probe first.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// The readiness line takes about 100 bytes.
const READY_LIMIT: u64 = 1024;

/// The command line, which the launcher passes on to the relay unchanged.
pub(crate) struct Request<'a> {
    pub client_version: &'a str,
    pub contract_version: usize,
    pub bootstrap_version: usize,
    pub client_fingerprint: &'a str,
    pub session_name: &'a str,
}

/// What a started relay did first.
#[derive(Debug, PartialEq, Eq)]
enum Startup {
    Ready(RelayEndpoint),
    /// It ended, with this on stderr.
    Failed(String),
}

/// Start a relay, print its endpoint and leave it running.
pub(crate) fn launch(paths: &RuntimePaths, request: &Request) -> Result<()> {
    resolve(paths, request)?;
    match startup(spawn_detached(request)?, READY_TIMEOUT)? {
        Startup::Ready(endpoint) => {
            println!(
                "{}",
                serde_json::to_string(&endpoint).context("encode the relay endpoint")?
            );
            Ok(())
        },
        Startup::Failed(report) => {
            // The relay has already reported the error with the category that clients look for.
            eprint!("{report}");
            crate::remote_commands::exit(1)
        },
    }
}

/// Be the relay: report the endpoint on stdout, then serve until the client is gone.
pub(crate) fn serve(paths: &RuntimePaths, request: &Request) -> Result<()> {
    // The launcher has checked all of this, but nothing stops anyone from starting a relay directly.
    let (socket, client) = resolve(paths, request)?;
    yinz_runtime::logging::configure_logger(paths);
    std::env::set_current_dir("/").context("leave the working directory")?;
    let address = std::env::var("SSH_CONNECTION")
        .ok()
        .and_then(|connection| server_address(&connection));
    let udp = yinz_tunnel::bind(address, PORTS)?;
    let bound = udp.local_addr().context("read the relay's address")?;
    let identity = Identity::generate()?;
    let endpoint = RelayEndpoint {
        port: bound.port(),
        fingerprint: identity.fingerprint().to_string(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the relay's runtime")?;
    let server = {
        let _context = runtime.enter();
        yinz_tunnel::server_on(udp, identity, client)?
    };
    report_ready(&endpoint)?;
    log::info!(
        "Relay for session {:?} listens on {bound} for client {client}",
        request.session_name
    );
    let exit = runtime.block_on(yinz_tunnel::serve(server, move || {
        yinz_ipc::consts::ipc_connect_unix(&socket)
    }));
    log::info!("Relay for session {:?} ends: {exit}", request.session_name);
    Ok(())
}

/// Check the request, and find the session's socket. Compatibility comes first, before anything on
/// this host is created or contacted. The client never supplies a path.
fn resolve(paths: &RuntimePaths, request: &Request) -> Result<(PathBuf, Fingerprint)> {
    check_versions(
        request.client_version,
        request.contract_version,
        request.bootstrap_version,
    )
    .map_err(|diagnostic| BootstrapError {
        category: BootstrapCategory::Compatibility,
        diagnostic,
    })?;
    validate_name(request.session_name)?;
    let client = request
        .client_fingerprint
        .parse()
        .context("invalid --client-fingerprint")?;
    // Also when the directory is gone, for example after a reboot: the session is then reported as
    // missing, and not as a file error that a client would retry.
    let directory = remote_socket_dir(paths)?;
    let name = SessionName::new(request.session_name);
    let status = session_status(paths, &name)
        .map_err(std::io::Error::from)
        .context("probe remote session")?;
    if status != SessionProbe::Alive {
        return Err(unavailable_session(&name, status).into());
    }
    Ok((directory.join(&name), client))
}

fn spawn_detached(request: &Request) -> Result<Child> {
    let mut command =
        Command::new(std::env::current_exe().context("could not resolve our own binary")?);
    command
        .args(["remote-relay", "--detached"])
        .args(["--client-version", request.client_version])
        .args(["--contract-version", &request.contract_version.to_string()])
        .args([
            "--bootstrap-version",
            &request.bootstrap_version.to_string(),
        ])
        .args(["--client-fingerprint", request.client_fingerprint])
        .args(["--", request.session_name])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: setsid is async-signal-safe and touches only the forked child.
    unsafe {
        // Its own session, so that it outlives the SSH connection that started it.
        command.pre_exec(|| {
            nix::unistd::setsid()
                .map(|_| ())
                .map_err(std::io::Error::from)
        });
    }
    command.spawn().context("start the relay process")
}

/// Wait for the relay to be ready or to end. One that does neither is not left behind.
fn startup(mut relay: Child, timeout: Duration) -> Result<Startup> {
    let startup = first_report(&mut relay, timeout);
    if startup.is_err() {
        // Harmless if it has already ended.
        let _ = relay.kill();
        let _ = relay.wait();
    }
    startup
}

fn first_report(relay: &mut Child, timeout: Duration) -> Result<Startup> {
    let stdout = relay.stdout.take().context("open the relay's output")?;
    let (send, line) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = BufReader::new(stdout.take(READY_LIMIT)).read_line(&mut line);
        // It fails if the launcher has stopped waiting.
        let _ = send.send(read.map(|_| line));
    });
    let line = line
        .recv_timeout(timeout)
        .with_context(|| format!("the relay was not ready within {timeout:?}"))?
        .context("read the relay's endpoint")?;
    if !line.is_empty() {
        return serde_json::from_str(&line)
            .map(Startup::Ready)
            .with_context(|| format!("invalid relay endpoint {line:?}"));
    }
    let status = relay.wait().context("wait for the failed relay")?;
    let mut report = String::new();
    relay
        .stderr
        .take()
        .context("open the relay's error output")?
        .read_to_string(&mut report)
        .context("read the relay's error")?;
    anyhow::ensure!(
        !report.trim().is_empty(),
        "the relay ended before it was ready ({status})"
    );
    Ok(Startup::Failed(report))
}

/// Tell the launcher that clients can connect, and let go of its pipes. Only the launcher's own
/// output keeps SSH open, but a pipe without a reader would fail any later write here.
fn report_ready(endpoint: &RelayEndpoint) -> Result<()> {
    let null = std::fs::File::options()
        .write(true)
        .open("/dev/null")
        .context("open /dev/null")?;
    let line = serde_json::to_string(endpoint).context("encode the relay endpoint")?;
    // Before the line, because the launcher may exit as soon as it has read that.
    nix::unistd::dup2_stderr(&null).context("detach the relay's stderr")?;
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .context("report the relay's endpoint")?;
    nix::unistd::dup2_stdout(&null).context("detach the relay's stdout")
}

/// The address on which the SSH connection arrived, from `SSH_CONNECTION`: the client's address and
/// port, then the server's. None means the wildcard address. That includes an address with an IPv6
/// zone, which is meaningful only together with its interface.
fn server_address(connection: &str) -> Option<IpAddr> {
    let fields: Vec<_> = connection.split_ascii_whitespace().collect();
    let [_, _, server, _] = fields[..] else {
        return None;
    };
    server
        .parse()
        .ok()
        .map(|address: IpAddr| address.to_canonical())
}

#[cfg(test)]
#[path = "unit/remote_relay.rs"]
mod tests;
