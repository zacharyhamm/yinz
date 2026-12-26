//! A native remote window's QUIC tunnel, in the place of `ssh -L`.
//!
//! The session has been bootstrapped by the time this runs, and it only attaches to that session. It
//! starts `yinz remote-relay` on the host over one held SSH connection and `yinz remote-tunnel` here,
//! and lets go of the relay once the session has answered through both. Until then, dropping what
//! this holds ends both processes, whatever went wrong.
//!
//! Three things let the caller attach over `ssh -L` instead: UDP does not connect, the host's Yinz
//! has no relay command, or the host has no free port. Everything else is an error, above all a
//! certificate that is not the expected one.
use crate::remote_failure::{reported_error, BootstrapCategory, BootstrapError};
use crate::remote_sessions::{
    bootstrap_failure, client_socket, probe_forward, remaining, ssh_command_with, ssh_failure,
    RelayEndpoint,
};
use std::{
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    path::Path,
    process::{Command, Output},
    sync::{atomic::AtomicBool, mpsc},
    time::{Duration, Instant},
};
use yinz_process::ssh::{self, FirstLine, HeldSsh, HeldStart, HostForward, SshOptions};
use yinz_runtime::{
    consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION},
    errors::prelude::*,
};
use yinz_tunnel::{Fingerprint, HelperStatus, Identity};
use yinz_types::envs::EnvironmentVariables;
use yinz_types::input::native_terminal::QuicKeepAlive;

/// `ssh -G` only reads configuration, but that can run commands.
const CONFIGURATION_LIMIT: Duration = Duration::from_secs(10);
const RESOLVE_LIMIT: Duration = Duration::from_secs(3);
const RELAY_LIMIT: Duration = Duration::from_secs(30);
/// The helper itself gives the relay 3 s. This is for one that is starved or stuck, which must not
/// use up the caller's deadline.
const HELPER_LIMIT: Duration = Duration::from_secs(10);
const CANCELLATION_POLL: Duration = Duration::from_millis(50);

/// What one attempt works with.
pub(crate) struct Tunnel<'a> {
    pub sockets: &'a Path,
    pub host: &'a str,
    /// The bootstrapped session.
    pub session: &'a str,
    /// The `yinz` executable that runs the local end.
    pub helper: &'a Path,
    /// None when the host cannot take the flag.
    pub keep_alive: Option<QuicKeepAlive>,
    pub env: &'a EnvironmentVariables,
    pub cancelled: &'a AtomicBool,
    pub deadline: Instant,
}

/// A stage's result, or why the session is to be reached over `ssh -L`.
enum Stage<T> {
    Done(T),
    Fallback(String),
}

/// Unwrap a stage, or return its fallback.
macro_rules! done {
    ($stage:expr) => {
        match $stage? {
            Stage::Done(value) => value,
            Stage::Fallback(reason) => return Ok(Stage::Fallback(reason)),
        }
    };
}

impl Tunnel<'_> {
    /// A probed forward to the session, or `None` if the caller has to use `ssh -L`. By then the
    /// reason is logged, and no relay and no helper of this attempt is left.
    pub(crate) fn open(&self) -> Result<Option<(HostForward, Duration)>> {
        match self.attempt()? {
            Stage::Done(forward) => Ok(Some((
                forward,
                yinz_tunnel::contact_lost_after(self.effective_keep_alive().millis()),
            ))),
            Stage::Fallback(reason) => {
                self.check()?;
                log::warn!(
                    "Attaching to {} through SSH forwarding instead of the QUIC tunnel: {reason}",
                    self.host
                );
                Ok(None)
            },
        }
    }

    fn effective_keep_alive(&self) -> QuicKeepAlive {
        self.keep_alive.unwrap_or(QuicKeepAlive::LEGACY)
    }

    fn attempt(&self) -> Result<Stage<HostForward>> {
        // First, so that a name that cannot be resolved here starts no relay.
        let address = done!(self.address());
        self.check()?;
        let identity = Identity::generate()?;
        let (mut relay, endpoint) = done!(self.start_relay(&identity.fingerprint()));
        self.check()?;
        let address = SocketAddr::new(address, endpoint.port);
        let mut forward = done!(self.start_helper(address, &endpoint.fingerprint, &identity));
        relay
            .keep()
            .with_context(|| format!("keep the QUIC relay on {}", self.host))?;
        // Before waiting for the launcher, whose answer takes a round trip of its own.
        probe_forward(
            &mut forward,
            self.session,
            self.host,
            "the QUIC tunnel",
            self.cancelled,
            self.deadline,
        )?;
        relay
            .finish(Some(self.cancelled), self.deadline)
            .with_context(|| format!("let go of the QUIC relay on {}", self.host))?;
        log::info!(
            "Attached to {} through a QUIC tunnel to {address}",
            self.host
        );
        Ok(Stage::Done(forward))
    }

    /// Fail if the caller no longer wants the attachment.
    fn check(&self) -> Result<()> {
        ssh::check_cancelled(Some(self.cancelled))?;
        remaining(self.deadline).map(drop)
    }

    fn within(&self, limit: Duration) -> Instant {
        self.deadline.min(Instant::now() + limit)
    }

    /// The address behind the host name that ssh itself would connect to, so that aliases work.
    fn address(&self) -> Result<Stage<IpAddr>> {
        let mut command = Command::new("ssh");
        command
            .envs(self.env.inner())
            .args(ssh::ssh_forward_args(&SshOptions::default()))
            .args(["-G", "--", self.host]);
        let limit = remaining(self.deadline)?.min(CONFIGURATION_LIMIT);
        let output = ssh::bootstrap_output(&mut command, limit, Some(self.cancelled));
        self.check()?;
        let output = match output {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                return Ok(Stage::Fallback(format!(
                    "`ssh -G` failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )))
            },
            Err(error) => return Ok(Stage::Fallback(format!("`ssh -G` failed: {error:#}"))),
        };
        let configuration = String::from_utf8_lossy(&output.stdout);
        let Some(destination) = Destination::parse(&configuration) else {
            return Ok(Stage::Fallback("`ssh -G` named no host".to_owned()));
        };
        self.resolve(destination)
    }

    /// The resolver cannot be interrupted, so it runs on a thread that is left behind if it hangs.
    fn resolve(&self, destination: Destination) -> Result<Stage<IpAddr>> {
        let name = destination.name.clone();
        let (send, resolved) = mpsc::channel();
        std::thread::Builder::new()
            .name("tunnel-resolver".into())
            .spawn(move || {
                // It fails if nobody waits any more.
                let _ = send.send(destination.resolve());
            })
            .context("start the resolver")?;
        let deadline = self.within(RESOLVE_LIMIT);
        let resolved = loop {
            self.check()?;
            match resolved.recv_timeout(CANCELLATION_POLL) {
                Ok(resolved) => break resolved,
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {},
                Err(_) => {
                    self.check()?;
                    return Ok(Stage::Fallback(format!(
                        "{name:?} was not resolved in time"
                    )));
                },
            }
        };
        Ok(match resolved {
            Ok(Some(address)) => Stage::Done(address),
            Ok(None) => {
                Stage::Fallback(format!("{name:?} has no address of the configured family"))
            },
            Err(error) => Stage::Fallback(format!("{name:?} cannot be resolved here: {error}")),
        })
    }

    /// Start the relay and hold it.
    fn start_relay(&self, client: &Fingerprint) -> Result<Stage<(HeldSsh, Relay)>> {
        let args = [
            "yinz",
            "remote-relay",
            "--client-version",
            VERSION,
            "--contract-version",
            &CLIENT_SERVER_CONTRACT_VERSION.to_string(),
            "--bootstrap-version",
            &REMOTE_BOOTSTRAP_VERSION.to_string(),
            "--client-fingerprint",
            &client.to_string(),
        ];
        let mut args = args.to_vec();
        let interval;
        if let Some(keep_alive) = self.keep_alive {
            interval = keep_alive.millis().to_string();
            args.extend(["--keep-alive-ms", &interval]);
        }
        args.extend(["--", self.session]);
        // Otherwise a user's `StdinNull yes` would abandon every relay.
        let command = ssh_command_with(&["-o", "StdinNull=no"], self.host, &args, self.env)?;
        let started = HeldSsh::start(command, Some(self.cancelled), self.within(RELAY_LIMIT))
            .with_context(|| format!("start the QUIC relay on {}", self.host))?;
        match started {
            HeldStart::Holding(relay, line) => Ok(Stage::Done((relay, self.parse_relay(&line)?))),
            HeldStart::Exited(output) => match no_relay(&output) {
                Some(reason) => Ok(Stage::Fallback(reason)),
                None if output.status.success() => {
                    // Without a complete line there is no endpoint, whatever this holds.
                    Err(self.invalid_relay(anyhow!(
                        "it reported {:?}",
                        String::from_utf8_lossy(&output.stdout)
                    )))
                },
                None => Err(bootstrap_failure(self.host, &output.stderr)
                    .unwrap_or_else(|| ssh_failure("relay start", self.host, &output))),
            },
        }
    }

    fn parse_relay(&self, line: &str) -> Result<Relay> {
        let relay = serde_json::from_str::<RelayEndpoint>(line)
            .context("the SSH command must print only Yinz's JSON response")
            .and_then(|endpoint| {
                anyhow::ensure!(endpoint.port != 0, "the relay reported no port");
                Ok(Relay {
                    port: endpoint.port,
                    fingerprint: endpoint.fingerprint.parse()?,
                })
            });
        relay.map_err(|error| self.invalid_relay(error))
    }

    fn invalid_relay(&self, error: anyhow::Error) -> anyhow::Error {
        BootstrapError {
            category: BootstrapCategory::Configuration,
            diagnostic: error.context(format!("invalid QUIC relay endpoint from {}", self.host)),
        }
        .into()
    }

    /// Start the local end and wait until the relay has accepted it.
    fn start_helper(
        &self,
        relay: SocketAddr,
        fingerprint: &Fingerprint,
        identity: &Identity,
    ) -> Result<Stage<HostForward>> {
        let socket = client_socket(self.sockets)?;
        let mut command = Command::new(self.helper);
        command
            .args(["remote-tunnel", "--relay", &relay.to_string()])
            .args(["--relay-fingerprint", &fingerprint.to_string()])
            .args([
                "--keep-alive-ms",
                &self.effective_keep_alive().millis().to_string(),
            ])
            .arg("--socket")
            .arg(&socket);
        let (mut helper, first) = HostForward::start_tunnel(
            self.host,
            command,
            &socket,
            &identity.to_secret_line(),
            Some(self.cancelled),
            self.within(HELPER_LIMIT),
        )
        .with_context(|| format!("start the QUIC tunnel to {}", self.host))?;
        let status = match &first {
            FirstLine::Line(status) => status.as_str(),
            FirstLine::Ended(_) => "",
            FirstLine::Expired => {
                self.check()?;
                return Ok(Stage::Fallback(format!(
                    "the tunnel to {relay} reported nothing within {HELPER_LIMIT:?}"
                )));
            },
        };
        if status == HelperStatus::Ready.as_str() {
            return Ok(Stage::Done(helper));
        }
        let diagnostic = helper.final_diagnostics()?;
        if status == HelperStatus::Unreachable.as_str() {
            return Ok(Stage::Fallback(format!(
                "UDP to {relay} did not connect: {diagnostic}"
            )));
        }
        let error = anyhow!("{diagnostic}");
        if status == HelperStatus::Refused.as_str() {
            // Permanent: something else may have answered in the relay's place.
            return Err(BootstrapError {
                category: BootstrapCategory::Permission,
                diagnostic: error.context(format!(
                    "the QUIC tunnel to {} at {relay} was refused",
                    self.host
                )),
            }
            .into());
        }
        Err(error).with_context(|| {
            format!(
                "the QUIC tunnel to {} failed to start ({status:?})",
                self.host
            )
        })
    }
}

/// A relay that listens on the host.
struct Relay {
    port: u16,
    fingerprint: Fingerprint,
}

/// Why the host has no relay for this session, if that is what its answer means.
/// [`bootstrap_failure`] would take the first case for an incompatible host.
fn no_relay(output: &Output) -> Option<String> {
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Clap's words and status for a subcommand that the host's Yinz does not have.
    if output.status.code() == Some(2)
        && stderr
            .lines()
            .any(|line| line.contains("unrecognized subcommand 'remote-relay'"))
    {
        return Some("the host's Yinz has no QUIC relay".to_owned());
    }
    match reported_error(&stderr) {
        Some((BootstrapCategory::RelayPort, error)) => {
            Some(format!("the host has no port for a QUIC relay: {error}"))
        },
        _ => None,
    }
}

/// Where ssh would connect, from the output of `ssh -G`.
#[derive(Debug, PartialEq, Eq)]
struct Destination {
    name: String,
    /// Whether only IPv6 (true) or only IPv4 (false) is allowed.
    ipv6: Option<bool>,
}

impl Destination {
    fn parse(configuration: &str) -> Option<Self> {
        let value = |key| {
            configuration
                .lines()
                .filter_map(|line| line.split_once(' '))
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.trim())
        };
        let name = value("hostname").filter(|name| !name.is_empty())?;
        Some(Self {
            name: name.to_owned(),
            ipv6: match value("addressfamily") {
                Some("inet") => Some(false),
                Some("inet6") => Some(true),
                _ => None,
            },
        })
    }

    /// The first address, in the resolver's order, which is also ssh's.
    fn resolve(&self) -> std::io::Result<Option<IpAddr>> {
        let addresses = (self.name.as_str(), 0).to_socket_addrs()?;
        Ok(addresses
            .map(|address| address.ip())
            .find(|address| self.ipv6.is_none_or(|ipv6| address.is_ipv6() == ipv6)))
    }
}

#[cfg(test)]
#[path = "unit/quic_tunnel.rs"]
mod tests;
