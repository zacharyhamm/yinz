//! `yinz remote-relay`: gives one QUIC client access to one session on this host.
//!
//! SSH runs the command. It checks compatibility, finds the session, and starts itself again as a
//! detached relay process, which binds a UDP port and generates a one-time certificate. The command
//! then prints the port and the certificate's fingerprint as one JSON line.
//!
//! Until the client confirms that it reached the relay, the command and its SSH connection hold it:
//! the line `keep` on stdin lets go of the relay, which then outlives the connection. End of input
//! without it means that the client gave up, and the command ends the relay. A relay that has been
//! let go ends by itself; see [`yinz_tunnel::serve`]. SIGTERM, SIGINT and SIGHUP make it close the
//! connection first, so that the client reconnects at once instead of after its idle timeout.
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, UdpSocket},
    ops::RangeInclusive,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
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
/// The line on stdin with which a client keeps the relay.
const KEEP: &str = "keep\n";
/// How long to hold a relay whose client says nothing, as when SSH is cut without a close. A relay
/// ends itself after 30 s without a client, so one that still runs by then has one.
const HOLD_LIMIT: Duration = Duration::from_secs(35);
/// How often to look whether the held relay has ended.
const HOLD_POLL: Duration = Duration::from_millis(50);

/// The command line, which the launcher passes on to the relay unchanged.
pub(crate) struct Request<'a> {
    pub client_version: &'a str,
    pub contract_version: usize,
    pub bootstrap_version: usize,
    pub client_fingerprint: &'a str,
    pub keep_alive_ms: u16,
    pub session_name: &'a str,
}

/// What a started relay did first.
#[derive(Debug, PartialEq, Eq)]
enum Startup {
    Ready(RelayEndpoint),
    /// It ended, with this on stderr.
    Failed(String),
}

/// How holding a relay ended.
#[derive(Debug, PartialEq, Eq)]
enum Held {
    /// The relay goes on without the launcher.
    Kept,
    /// The client gave up, so the relay is gone.
    Abandoned,
    /// The relay ended first.
    Ended(ExitStatus),
}

/// Start a relay, print its endpoint and hold it until the client keeps or abandons it.
pub(crate) fn launch(paths: &RuntimePaths, request: &Request) -> Result<()> {
    resolve(paths, request)?;
    let answer = read_answer(std::io::stdin())?;
    let mut relay = spawn_detached(request)?;
    match startup(&mut relay, READY_TIMEOUT)? {
        Startup::Ready(endpoint) => {
            match hold(
                &mut relay,
                &endpoint,
                &mut std::io::stdout(),
                &answer,
                HOLD_LIMIT,
            )? {
                Held::Kept => Ok(()),
                Held::Abandoned => {
                    // Usually nobody reads this any more, and `eprintln!` would panic then.
                    let _ = writeln!(
                        std::io::stderr(),
                        "Error: the client ended its input without keeping the relay"
                    );
                    crate::remote_commands::exit(1)
                },
                Held::Ended(status) => {
                    bail!("the relay ended before its client kept it ({status})")
                },
            }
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
    yinz_runtime::logging::configure_logger(paths).context("start remote logging")?;
    std::env::set_current_dir("/").context("leave the working directory")?;
    let address = std::env::var("SSH_CONNECTION")
        .ok()
        .and_then(|connection| server_address(&connection));
    let udp = bind(address, PORTS)?;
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
    // The signals are taken before a client can know of the relay.
    let (listener, stop) = {
        let _context = runtime.enter();
        (
            yinz_tunnel::listen(udp, identity, client, request.keep_alive_ms)?,
            crate::remote_tunnel::termination()?,
        )
    };
    report_ready(&endpoint)?;
    log::info!(
        "Relay for session {:?} listens on {bound} for client {client}",
        request.session_name
    );
    let connect = move || yinz_ipc::consts::ipc_connect_unix(&socket);
    let exit = runtime.block_on(yinz_tunnel::serve(listener, connect, stop));
    log::info!("Relay for session {:?} ends: {exit}", request.session_name);
    Ok(())
}

/// A client takes this failure to mean that the host has no free port, and attaches over SSH.
fn bind(address: Option<IpAddr>, ports: RangeInclusive<u16>) -> Result<UdpSocket> {
    yinz_tunnel::bind(address, ports).map_err(|diagnostic| {
        BootstrapError {
            category: BootstrapCategory::RelayPort,
            diagnostic,
        }
        .into()
    })
}

/// Read the client's answer on a thread of its own: true to keep the relay, false for any other line
/// or the end of input.
fn read_answer(input: impl Read + Send + 'static) -> Result<mpsc::Receiver<bool>> {
    let (send, answer) = mpsc::channel();
    std::thread::Builder::new()
        .name("relay-stdin".into())
        .spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(input.take(KEEP.len() as u64)).read_line(&mut line);
            // It fails if the launcher has stopped waiting.
            let _ = send.send(read.is_ok() && line == KEEP);
        })
        .context("start the relay's stdin reader")?;
    Ok(answer)
}

/// Report the endpoint, then wait for the client's answer, for the relay to end or for `limit`. The
/// relay runs on only if this returns [`Held::Kept`].
fn hold(
    relay: &mut Child,
    endpoint: &RelayEndpoint,
    output: &mut impl Write,
    answer: &mpsc::Receiver<bool>,
    limit: Duration,
) -> Result<Held> {
    let held = (|| {
        let line = serde_json::to_string(endpoint).context("encode the relay endpoint")?;
        // A client that no longer reads has given up. `println!` would panic and leave the relay.
        if writeln!(output, "{line}")
            .and_then(|()| output.flush())
            .is_err()
        {
            return Ok(Held::Abandoned);
        }
        let deadline = Instant::now() + limit;
        loop {
            match answer.recv_timeout(HOLD_POLL) {
                Ok(true) => return Ok(Held::Kept),
                Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Ok(Held::Abandoned)
                },
                Err(mpsc::RecvTimeoutError::Timeout) => {},
            }
            if let Some(status) = relay.try_wait().context("wait for the relay")? {
                return Ok(Held::Ended(status));
            }
            if Instant::now() >= deadline {
                return Ok(Held::Kept);
            }
        }
    })();
    if !matches!(held, Ok(Held::Kept)) {
        end(relay);
    }
    held
}

/// Kill and reap the relay. Harmless if it has already ended.
fn end(relay: &mut Child) {
    let _ = relay.kill();
    let _ = relay.wait();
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
        .args(["--keep-alive-ms", &request.keep_alive_ms.to_string()])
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
fn startup(relay: &mut Child, timeout: Duration) -> Result<Startup> {
    let startup = first_report(relay, timeout);
    if startup.is_err() {
        end(relay);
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
    // Before the line, because the launcher may exit soon after it has read that.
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
