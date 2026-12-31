//! Owned OpenSSH command and Unix-socket forwarding lifecycle.
use crate::pty_host::protocol::check_socket_path_length;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use yinz_runtime::errors::prelude::*;
use yinz_types::tab_bar::QuicStats;

const FORWARD_READY_TIMEOUT: Duration = Duration::from_secs(15);
const FORWARD_POLL_INTERVAL: Duration = Duration::from_millis(50);
pub const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const SSH_OUTPUT_CAPACITY: usize = 64 * 1024;
/// How long a tunnel's helper may take to close its connection and exit once its stdin has ended.
/// It gives up on a dead path after 1 s.
pub const TUNNEL_CLOSE_LIMIT: Duration = Duration::from_millis(1500);
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// The line with which a client lets go of what a [`HeldSsh`] holds.
const KEEP: &[u8] = b"keep\n";

// Inventory is one JSON document, including saved and unavailable sessions that
// callers may later filter. Bound its wire representation per SSH process.
const INVENTORY_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub struct ResponseTooLarge;

impl std::fmt::Display for ResponseTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "SSH response exceeds the {} MiB limit",
            INVENTORY_RESPONSE_LIMIT / (1024 * 1024)
        )
    }
}

impl std::error::Error for ResponseTooLarge {}

/// A live child process serving a local Unix socket that reaches one host. Dropping it ends
/// and reaps the child, as its [`Teardown`] says, and removes the socket.
pub struct HostForward {
    pub(crate) host: String,
    pub(crate) local_socket: PathBuf,
    /// The child serving `local_socket`: OpenSSH, or the helper of a tunnel.
    pub(crate) ssh: Child,
    pub(crate) stderr: Option<SshOutputCapture>,
    pub(crate) teardown: Teardown,
    /// What the helper of a tunnel last reported. `None` for OpenSSH.
    pub(crate) tunnel: Option<Arc<Mutex<TunnelReport>>>,
}

/// Opt in on the local child only. Older parents expect a bare `contact-restored`.
pub const TUNNEL_REPORT_TIME: &str = "YINZ_TUNNEL_REPORT_TIME";
/// Older parents and standalone helpers only exchange contact transitions.
pub const TUNNEL_REPORT_STATS: &str = "YINZ_TUNNEL_REPORT_STATS";

/// One snapshot, so a poll can detect a restoration even if it missed the preceding check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TunnelReport {
    pub status: TunnelStatus,
    /// Both clocks at the helper's contact check, absent for initial readiness
    /// and reports from older helpers.
    pub restored_at: Option<(SystemTime, Instant)>,
    /// Latest sample since readiness or restoration. A loss invalidates it.
    pub stats: Option<QuicStats>,
}

impl TunnelReport {
    /// Include the check's wall time and a monotonic reading before writing to
    /// the pipe. The reader can be suspended with the entire line still queued.
    pub fn restoration_line(wall: SystemTime) -> String {
        match (wall.duration_since(SystemTime::UNIX_EPOCH), uptime()) {
            (Ok(wall), Some(awake)) => {
                format!("contact-restored {} {}", wall.as_nanos(), awake.as_nanos())
            },
            _ => "contact-restored".into(),
        }
    }

    fn from_line(host: &str, line: &str) -> Option<Self> {
        let mut restored_at = None;
        let status = match line {
            "checking-contact" => TunnelStatus::CheckingContact,
            "contact-lost" => {
                log::warn!("the tunnel to {host} lost contact");
                TunnelStatus::ContactLost
            },
            "contact-restored" => TunnelStatus::InContact,
            _ => {
                let stamp = line.strip_prefix("contact-restored ")?;
                restored_at = Some(Self::restoration_time(stamp)?);
                TunnelStatus::InContact
            },
        };
        if status == TunnelStatus::InContact {
            log::info!("the tunnel to {host} has contact again");
        }
        Some(Self {
            status,
            restored_at,
            stats: None,
        })
    }

    fn restoration_time(stamp: &str) -> Option<(SystemTime, Instant)> {
        let (wall, awake) = stamp.split_once(' ')?;
        let wall = SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(wall.parse().ok()?))?;
        // Instant has no portable epoch. Translate the shared clock into
        // an Instant here, subtracting only awake time spent in the pipe.
        let age = uptime()?.checked_sub(Duration::from_nanos(awake.parse().ok()?))?;
        Some((wall, Instant::now().checked_sub(age)?))
    }
}

/// The host clock underlying Instant, shared by both processes and excluding sleep.
fn uptime() -> Option<Duration> {
    use nix::time::ClockId;
    #[cfg(target_os = "macos")]
    let clock = ClockId::from_raw(libc::CLOCK_UPTIME_RAW);
    #[cfg(not(target_os = "macos"))]
    let clock = ClockId::CLOCK_MONOTONIC;
    clock.now().ok().map(Duration::from)
}

/// The state of a tunnel, as its helper reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelStatus {
    /// The remote end answers.
    InContact,
    /// The relay may have expired during sleep. Await a fresh datagram.
    CheckingContact,
    /// Nothing arrives from the remote end. The tunnel stays open and may recover.
    ContactLost,
    /// The helper has closed its stdout, which it does only by exiting.
    Ended,
}

/// How a forward's child ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Teardown {
    /// At once. The kernel closes what OpenSSH had open, and its peer notices.
    Kill,
    /// By the end of its stdin, and killed only if that takes longer than [`TUNNEL_CLOSE_LIMIT`].
    /// Nothing tells a QUIC peer that a killed process is gone.
    CloseStdin,
}

/// Whether a forward asks SSH to compress what it carries.
///
/// This is not part of [`SshOptions`]: remote pane sockets and control paths are keyed by
/// those, and remote panes do not compress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// Terminal frames compress well, and a slow link otherwise takes over a second for one
    /// repaint. OpenSSH connects uncompressed if the server refuses.
    On,
    Off,
}

/// Drain SSH output according to the calling command's capture policy.
// shortcut: one polling thread per capture; share readiness polling if host counts grow large.
pub struct SshOutputCapture {
    stop: Arc<AtomicBool>,
    overflow: Arc<AtomicBool>,
    reader: Option<std::thread::JoinHandle<Vec<u8>>>,
}

enum CapturePolicy {
    Tail,
    Complete,
    Inventory,
}

impl SshOutputCapture {
    pub fn new(pipe: impl Read + AsFd + Send + 'static) -> Result<Self> {
        Self::with_policy(pipe, CapturePolicy::Tail)
    }

    fn with_policy(
        mut pipe: impl Read + AsFd + Send + 'static,
        policy: CapturePolicy,
    ) -> Result<Self> {
        set_nonblocking(&mut pipe, true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let overflow = Arc::new(AtomicBool::new(false));
        let exceeded = overflow.clone();
        let reader = std::thread::Builder::new()
            .name("ssh-output".into())
            .spawn(move || {
                let mut output = std::collections::VecDeque::with_capacity(SSH_OUTPUT_CAPACITY);
                let mut chunk = [0; 8192];
                let mut final_drain: usize = 1024 * 1024;
                loop {
                    let stopping = stopping.load(Ordering::Acquire);
                    match pipe.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => {
                            if matches!(policy, CapturePolicy::Inventory)
                                && read > INVENTORY_RESPONSE_LIMIT - output.len()
                            {
                                exceeded.store(true, Ordering::Release);
                                break;
                            }
                            output.extend(&chunk[..read]);
                            if matches!(policy, CapturePolicy::Tail) {
                                output.drain(..output.len().saturating_sub(SSH_OUTPUT_CAPACITY));
                            }
                            // Drain up to 1 MiB queued after exit; descendants still
                            // writing output cannot keep teardown alive forever.
                            if stopping {
                                final_drain = final_drain.saturating_sub(read);
                                if final_drain == 0 {
                                    break;
                                }
                            }
                        },
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            if stopping {
                                break;
                            }
                            let mut ready = [nix::poll::PollFd::new(
                                pipe.as_fd(),
                                nix::poll::PollFlags::POLLIN,
                            )];
                            match nix::poll::poll(&mut ready, 50u16) {
                                Err(error) if error != nix::errno::Errno::EINTR => {
                                    Err::<(), _>(error)
                                        .context("failed to poll SSH output")
                                        .non_fatal();
                                    break;
                                },
                                _ => {},
                            }
                        },
                        Err(error) => {
                            Err::<(), _>(error)
                                .context("failed to read SSH output")
                                .non_fatal();
                            break;
                        },
                    }
                }
                output.into_iter().collect()
            })
            .context("failed to start the SSH output reader")?;
        Ok(Self {
            stop,
            reader: Some(reader),
            overflow,
        })
    }

    pub fn finish(&mut self) -> Result<Vec<u8>> {
        self.stop.store(true, Ordering::Release);
        let Some(reader) = self.reader.take() else {
            return Ok(Vec::new());
        };
        let bytes = reader
            .join()
            .map_err(|_| anyhow!("the SSH output reader panicked"))?;
        self.check_size()?;
        Ok(bytes)
    }

    fn check_size(&self) -> Result<()> {
        if self.overflow.load(Ordering::Acquire) {
            return Err(ResponseTooLarge.into());
        }
        Ok(())
    }
}

impl Drop for SshOutputCapture {
    fn drop(&mut self) {
        self.finish().non_fatal();
    }
}

impl Drop for HostForward {
    fn drop(&mut self) {
        if self.teardown == Teardown::CloseStdin {
            drop(self.ssh.stdin.take());
            let deadline = Instant::now() + TUNNEL_CLOSE_LIMIT;
            while matches!(self.ssh.try_wait(), Ok(None)) && Instant::now() < deadline {
                std::thread::sleep(EXIT_POLL_INTERVAL);
            }
        }
        // Without effect on a child that has been reaped.
        let _ = self.ssh.kill();
        let _ = self.ssh.wait();
        let _ = std::fs::remove_file(&self.local_socket);
    }
}

pub(crate) use yinz_process_api::ssh_option_value;
pub use yinz_process_api::SshOptions;
pub use yinz_runtime::remote_hosts::validate_ssh_host;

pub fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<()> {
    anyhow::ensure!(
        !cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)),
        "Interrupted while starting up"
    );
    Ok(())
}

pub fn bootstrap_output(
    command: &mut Command,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<Output> {
    command_output(command, timeout, cancelled, CapturePolicy::Tail)
}

/// Read a structured response in full, retaining only the final 64 KiB of stderr.
pub fn response_output(
    command: &mut Command,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<Output> {
    command_output(command, timeout, cancelled, CapturePolicy::Complete)
}

/// Read a session inventory up to 4 MiB, retaining only the final 64 KiB of stderr.
pub fn inventory_output(
    command: &mut Command,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
) -> Result<Output> {
    command_output(command, timeout, cancelled, CapturePolicy::Inventory)
}

fn command_output(
    command: &mut Command,
    timeout: Duration,
    cancelled: Option<&AtomicBool>,
    stdout_policy: CapturePolicy,
) -> Result<Output> {
    check_cancelled(cancelled)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn the bootstrap ssh")?;
    let mut cause = "bootstrap failure";
    let result = (|| {
        let mut stdout = SshOutputCapture::with_policy(
            child
                .stdout
                .take()
                .context("bootstrap stdout was unavailable")?,
            stdout_policy,
        )?;
        let mut stderr = SshOutputCapture::new(
            child
                .stderr
                .take()
                .context("bootstrap stderr was unavailable")?,
        )?;
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Err(error) = check_cancelled(cancelled) {
                cause = "cancellation";
                return Err(error);
            }
            stdout.check_size()?;
            match child.try_wait() {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("failed waiting for the bootstrap ssh"),
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(FORWARD_POLL_INTERVAL),
                Ok(None) => {
                    cause = "deadline";
                    return Err(anyhow!(
                        "timed out waiting for the bootstrap ssh after {timeout:?}"
                    ));
                },
            }
        };
        Ok(Output {
            status,
            stdout: stdout
                .finish()
                .context("failed to collect bootstrap stdout")?,
            stderr: stderr
                .finish()
                .context("failed to collect bootstrap stderr")?,
        })
    })();
    if result.is_err() {
        // Includes capture setup failures: no spawned child can escape an error path.
        let pid = child.id();
        log::info!("bootstrap ssh pid={pid} cleanup cause={cause}");
        child
            .kill()
            .context("terminate failed bootstrap ssh")
            .non_fatal();
        loop {
            match child.wait() {
                Ok(status) => {
                    log::info!("bootstrap ssh pid={pid} reaped cause={cause} status={status}");
                    break;
                },
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.raw_os_error() == Some(libc::ECHILD) => {
                    return result.context(format!(
                        "bootstrap ssh pid={pid} unexpectedly has no waitable child: {error}"
                    ));
                },
                Err(error) => {
                    log::error!("waiting for bootstrap ssh pid={pid}: {error}");
                    std::thread::sleep(FORWARD_POLL_INTERVAL);
                },
            }
        }
    }
    result
}

/// Multiplexing transfers the forward to a longer-lived master; disable it so
/// dropping the dedicated SSH process also closes the forward.
pub fn ssh_forward_args(options: &SshOptions) -> Vec<String> {
    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ControlMaster=no".to_owned(),
        "-o".to_owned(),
        "ControlPath=none".to_owned(),
        "-o".to_owned(),
        "ControlPersist=no".to_owned(),
        "-o".to_owned(),
        "ForkAfterAuthentication=no".to_owned(),
        "-o".to_owned(),
        // The bootstrap master may already own forwards from the user's SSH config.
        "ExitOnForwardFailure=no".to_owned(),
        "-o".to_owned(),
        "ServerAliveInterval=15".to_owned(),
        "-o".to_owned(),
        "ServerAliveCountMax=3".to_owned(),
    ];
    args.extend(options.args());
    args
}

impl HostForward {
    pub fn socket(&self) -> &Path {
        &self.local_socket
    }

    /// The last report of a tunnel's helper, or `None` if OpenSSH serves this forward.
    pub fn tunnel_status(&self) -> Option<TunnelStatus> {
        self.tunnel_report().map(|report| report.status)
    }

    pub fn tunnel_report(&self) -> Option<TunnelReport> {
        self.tunnel
            .as_ref()
            .map(|report| *report.lock().unwrap_or_else(|error| error.into_inner()))
    }

    pub fn diagnostics(&mut self) -> Result<String> {
        let output = self
            .stderr
            .as_mut()
            .map(SshOutputCapture::finish)
            .transpose()?
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    }

    /// The [`Self::diagnostics`] of a child that has reported a failure and is about to end by
    /// itself, including what it writes as it does.
    pub fn final_diagnostics(&mut self) -> Result<String> {
        wait_exit(&mut self.ssh, None, Instant::now() + TUNNEL_CLOSE_LIMIT)?;
        self.diagnostics()
    }

    pub fn start(
        host: &str,
        options: &SshOptions,
        local_socket: &Path,
        remote_socket: &str,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Self> {
        Self::start_until(
            host,
            options,
            local_socket,
            remote_socket,
            cancelled,
            Instant::now() + FORWARD_READY_TIMEOUT,
            &Default::default(),
            Compression::Off,
        )
    }

    /// The caller's deadline also bounds forwarding setup.
    pub fn start_until(
        host: &str,
        options: &SshOptions,
        local_socket: &Path,
        remote_socket: &str,
        cancelled: Option<&AtomicBool>,
        deadline: Instant,
        env: &yinz_types::envs::EnvironmentVariables,
        compression: Compression,
    ) -> Result<Self> {
        let deadline = deadline.min(Instant::now() + FORWARD_READY_TIMEOUT);
        check_cancelled(cancelled)?;
        anyhow::ensure!(Instant::now() < deadline, "SSH forwarding deadline expired");
        Self::spawn(host, options, local_socket, remote_socket, env, compression)?.wait_until(
            deadline,
            cancelled,
            |_| {},
        )
    }

    fn spawn(
        host: &str,
        options: &SshOptions,
        local_socket: &Path,
        remote_socket: &str,
        env: &yinz_types::envs::EnvironmentVariables,
        compression: Compression,
    ) -> Result<Self> {
        validate_ssh_host(host)?;
        let mut ssh = Command::new("ssh");
        ssh.envs(env.inner())
            .args(ssh_forward_args(options))
            .args(["-o", "StdinNull=no"])
            .args(match compression {
                Compression::On => &["-o", "Compression=yes"][..],
                Compression::Off => &[],
            })
            .arg("-T")
            .arg("-L")
            .arg(format!(
                "{}:{}",
                forward_path(local_socket)?,
                forward_path(Path::new(remote_socket))?
            ))
            // End of options: see `validate_ssh_host`.
            .arg("--")
            .arg(host)
            // A command makes sshd enable TCP_NODELAY; forwarding alone delays small updates.
            .arg("exec cat");
        Self::spawn_child(host, ssh, local_socket)
    }

    /// Own `command` as the child that serves `local_socket`, which must not exist yet.
    ///
    /// This returns before the child has bound the socket, so the caller waits for readiness.
    /// Teardown kills only this direct child: it must serve the socket itself, not from a
    /// descendant. Its stdin stays open until then and its stderr feeds [`Self::diagnostics`].
    pub fn spawn_child(host: &str, command: Command, local_socket: &Path) -> Result<Self> {
        Self::spawn_owned(host, command, local_socket, Stdio::null(), Teardown::Kill)
    }

    /// Own `command` as the helper of a tunnel that serves `local_socket`, and wait for the first
    /// line it reports.
    ///
    /// The helper gets `identity` as the first line of its stdin, which then stays open until
    /// teardown. The identity holds a private key, so no error repeats it. Later lines are logged
    /// and update [`Self::tunnel_status`].
    /// A helper that reports nothing by `deadline` or ends first is returned as well, so that the
    /// caller can read its [`Self::diagnostics`]; only cancellation and local failures are errors.
    pub fn start_tunnel(
        host: &str,
        mut command: Command,
        local_socket: &Path,
        identity: &str,
        cancelled: Option<&AtomicBool>,
        deadline: Instant,
    ) -> Result<(Self, FirstLine)> {
        check_cancelled(cancelled)?;
        command
            .env(TUNNEL_REPORT_TIME, "1")
            .env(TUNNEL_REPORT_STATS, "1");
        let mut tunnel = Self::spawn_owned(
            host,
            command,
            local_socket,
            Stdio::piped(),
            Teardown::CloseStdin,
        )?;
        let stdin = tunnel
            .ssh
            .stdin
            .as_mut()
            .context("the tunnel's stdin was unavailable")?;
        ignore_closed(
            stdin
                .write_all(identity.as_bytes())
                .and_then(|()| stdin.write_all(b"\n")),
        )
        .context("pass the tunnel its identity")?;
        let mut stdout = tunnel
            .ssh
            .stdout
            .take()
            .context("the tunnel's stdout was unavailable")?;
        let first = FirstLine::read(&mut stdout, cancelled, deadline)
            .context("read the tunnel's first status")?;
        let reads_on = matches!(first, FirstLine::Line(_));
        let status = if reads_on {
            TunnelStatus::InContact
        } else {
            // Nothing reads what it may still report, and the caller gives it up.
            TunnelStatus::Ended
        };
        let report = Arc::new(Mutex::new(TunnelReport {
            status,
            restored_at: None,
            stats: None,
        }));
        tunnel.tunnel = Some(report.clone());
        if reads_on {
            follow_tunnel_status(host.to_owned(), stdout, report)?;
        }
        Ok((tunnel, first))
    }

    fn spawn_owned(
        host: &str,
        mut command: Command,
        local_socket: &Path,
        stdout: Stdio,
        teardown: Teardown,
    ) -> Result<Self> {
        check_socket_path_length(local_socket, 0)?;
        match std::fs::symlink_metadata(local_socket) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error).context("inspect SSH forwarding socket"),
            Ok(_) => bail!(
                "refusing to replace existing forwarding socket {}",
                local_socket.display()
            ),
        }
        let child = command
            // Child owns this open pipe until teardown, keeping the remote command alive.
            .stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| {
                let program = Path::new(command.get_program());
                let program = program.file_name().unwrap_or(program.as_os_str());
                format!(
                    "failed to start the {} forward to {host}",
                    program.to_string_lossy()
                )
            })?;

        // Own the child before anything else can fail, so an error still reaps it.
        let mut forward = HostForward {
            host: host.to_owned(),
            local_socket: local_socket.to_owned(),
            ssh: child,
            stderr: None,
            teardown,
            tunnel: None,
        };
        let stderr = forward
            .ssh
            .stderr
            .take()
            .context("SSH stderr was unavailable")?;
        forward.stderr = Some(SshOutputCapture::new(stderr)?);
        Ok(forward)
    }

    fn wait_until(
        mut self,
        deadline: Instant,
        cancelled: Option<&AtomicBool>,
        mut observe_probe: impl FnMut(&std::io::Result<()>),
    ) -> Result<Self> {
        // Wait for the forward to actually carry a connection. `ssh` returning
        // immediately does not mean the socket is bound yet.
        let timeout = || {
            anyhow!(
                "timed out waiting for the ssh forward to {} to come up. Does its sshd allow \
                 unix-socket forwarding? (OpenSSH only; Dropbear and most embedded sshd's do \
                 not implement it)",
                self.host,
            )
        };
        loop {
            check_cancelled(cancelled)?;
            if Instant::now() < deadline {
                let probe = yinz_ipc::consts::ipc_probe(&self.local_socket);
                observe_probe(&probe);
                check_cancelled(cancelled)?;
                if probe.is_ok() && Instant::now() < deadline {
                    return Ok(self);
                }
            }
            // Once expiry is observed, give a child that already exited one final status poll.
            let expired = Instant::now() >= deadline;
            if let Ok(Some(status)) = self.ssh.try_wait() {
                let stderr = self
                    .stderr
                    .as_mut()
                    .map(SshOutputCapture::finish)
                    .transpose()?
                    .unwrap_or_default();
                let stderr = String::from_utf8_lossy(&stderr);
                return Err(anyhow!("{}", stderr.trim())).with_context(|| {
                    format!("the ssh forward to {} exited ({status})", self.host)
                });
            }
            if expired {
                return Err(timeout());
            }
            std::thread::sleep(
                FORWARD_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

/// Log contact changes and keep the latest status and measurements in `current`. This must
/// never wait for anything else, because a full pipe would block the helper's only thread.
fn follow_tunnel_status(
    host: String,
    mut stdout: ChildStdout,
    current: Arc<Mutex<TunnelReport>>,
) -> Result<()> {
    set_nonblocking(&mut stdout, false)?;
    std::thread::Builder::new()
        .name("tunnel-status".into())
        .spawn(move || {
            let set = |report| {
                *current.lock().unwrap_or_else(|error| error.into_inner()) = report;
            };
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(sample) = line.strip_prefix("stats ") {
                    // A sample is not a contact transition. In particular, keep the helper's
                    // restoration stamp even if the window hasn't polled it yet.
                    if let Ok(stats) = serde_json::from_str(sample) {
                        let mut report = current.lock().unwrap_or_else(|error| error.into_inner());
                        if report.status == TunnelStatus::InContact {
                            report.stats = Some(stats);
                        }
                    }
                } else if let Some(report) = TunnelReport::from_line(&host, &line) {
                    set(report);
                } else {
                    log::info!("the tunnel to {host} reported {line:?}");
                }
            }
            set(TunnelReport {
                status: TunnelStatus::Ended,
                restored_at: None,
                stats: None,
            });
        })
        .context("start the tunnel's status reader")?;
    Ok(())
}

/// What a child wrote to its stdout first.
#[derive(Debug, PartialEq, Eq)]
pub enum FirstLine {
    /// Without its line ending.
    Line(String),
    /// The output ended without a complete line; this is what there was.
    Ended(String),
    /// Neither happened by the deadline.
    Expired,
}

impl FirstLine {
    /// Several times what any child here writes in a line.
    const LIMIT: usize = 8192;

    /// Leaves everything after the line unread, and `pipe` nonblocking.
    fn read(
        pipe: &mut (impl Read + AsFd),
        cancelled: Option<&AtomicBool>,
        deadline: Instant,
    ) -> Result<Self> {
        set_nonblocking(pipe, true)?;
        let text = |line: &[u8]| String::from_utf8_lossy(line).into_owned();
        let mut line = Vec::new();
        loop {
            check_cancelled(cancelled)?;
            // One byte at a time, so that nothing behind the line is lost.
            let mut byte = [0];
            match pipe.read(&mut byte) {
                Ok(0) => return Ok(Self::Ended(text(&line))),
                Ok(_) if byte == *b"\n" => return Ok(Self::Line(text(&line))),
                Ok(_) => {
                    anyhow::ensure!(line.len() < Self::LIMIT, "the first line is too long");
                    line.extend(byte);
                },
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(Self::Expired);
                    }
                    let mut ready = [nix::poll::PollFd::new(
                        pipe.as_fd(),
                        nix::poll::PollFlags::POLLIN,
                    )];
                    // At least 1 ms, so that the last wait does not spin.
                    let wait = left.min(FORWARD_POLL_INTERVAL).as_millis().max(1) as u16;
                    match nix::poll::poll(&mut ready, wait) {
                        Ok(_) | Err(nix::errno::Errno::EINTR) => {},
                        Err(error) => return Err(error).context("wait for the first line"),
                    }
                },
                Err(error) => return Err(error).context("read the first line"),
            }
        }
    }
}

fn set_nonblocking(pipe: &mut impl AsFd, nonblocking: bool) -> Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    let flags = fcntl(pipe.as_fd(), FcntlArg::F_GETFL).context("failed to read pipe flags")?;
    let mut flags = OFlag::from_bits_truncate(flags);
    flags.set(OFlag::O_NONBLOCK, nonblocking);
    fcntl(pipe.as_fd(), FcntlArg::F_SETFL(flags)).context("failed to set pipe flags")?;
    Ok(())
}

/// A child that has already ended reads nothing. What it reported says why.
fn ignore_closed(written: std::io::Result<()>) -> std::io::Result<()> {
    match written {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        written => written,
    }
}

/// A live `ssh` whose remote command started something on this client's behalf, reported it in one
/// line, and holds it until the client says to keep it. Dropping this kills and reaps ssh. The
/// remote command then reads the end of its input, and has to undo what it started.
pub struct HeldSsh {
    ssh: Child,
    stdin: Option<ChildStdin>,
    /// Open, so that a late remote write does not end ssh with an error.
    _stdout: ChildStdout,
    stderr: SshOutputCapture,
}

/// How the start of a [`HeldSsh`] ended.
pub enum HeldStart {
    /// The remote command holds what this line describes.
    Holding(HeldSsh, String),
    /// ssh ended without a complete line.
    Exited(Output),
}

impl HeldSsh {
    /// Run `command` until it writes a line or ends. It must pass `-o StdinNull=no`, or a user's
    /// `StdinNull yes` would end the remote command's input at once.
    pub fn start(
        mut command: Command,
        cancelled: Option<&AtomicBool>,
        deadline: Instant,
    ) -> Result<HeldStart> {
        /// Reaps the child on every early return.
        struct Owned(Option<Child>);
        impl Drop for Owned {
            fn drop(&mut self) {
                if let Some(mut child) = self.0.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
        check_cancelled(cancelled)?;
        let mut owned = Owned(Some(
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("failed to spawn the held ssh")?,
        ));
        let child = owned.0.as_mut().context("the held ssh is gone")?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().context("ssh stdout was unavailable")?;
        let stderr = child.stderr.take().context("ssh stderr was unavailable")?;
        let mut stderr = SshOutputCapture::new(stderr)?;
        let expired = || anyhow!("timed out waiting for the remote command to answer over SSH");
        match FirstLine::read(&mut stdout, cancelled, deadline)? {
            FirstLine::Line(line) => Ok(HeldStart::Holding(
                Self {
                    ssh: owned.0.take().context("the held ssh is gone")?,
                    stdin,
                    _stdout: stdout,
                    stderr,
                },
                line,
            )),
            FirstLine::Ended(output) => {
                let status = wait_exit(child, cancelled, deadline)?.ok_or_else(expired)?;
                Ok(HeldStart::Exited(Output {
                    status,
                    stdout: output.into_bytes(),
                    stderr: stderr.finish().context("failed to collect ssh stderr")?,
                }))
            },
            FirstLine::Expired => Err(expired()),
        }
    }

    /// Tell the remote command to let go of what it holds and to end.
    pub fn keep(&mut self) -> Result<()> {
        let Some(mut stdin) = self.stdin.take() else {
            return Ok(());
        };
        // A remote command from before this contract has already ended successfully.
        ignore_closed(stdin.write_all(KEEP)).context("keep what the remote command holds")
    }

    /// Wait for a kept command to end. Anything but success is an error with what ssh reported.
    pub fn finish(mut self, cancelled: Option<&AtomicBool>, deadline: Instant) -> Result<()> {
        let status = wait_exit(&mut self.ssh, cancelled, deadline)?
            .context("timed out waiting for the held SSH command to end")?;
        if status.success() {
            return Ok(());
        }
        let stderr = self
            .stderr
            .finish()
            .context("failed to collect ssh stderr")?;
        Err(anyhow!("{}", String::from_utf8_lossy(&stderr).trim()))
            .with_context(|| format!("the held SSH command failed ({status})"))
    }
}

impl Drop for HeldSsh {
    fn drop(&mut self) {
        // Without effect on a child that has been reaped.
        let _ = self.ssh.kill();
        let _ = self.ssh.wait();
    }
}

/// None if `child` still runs at the deadline.
fn wait_exit(
    child: &mut Child,
    cancelled: Option<&AtomicBool>,
    deadline: Instant,
) -> Result<Option<ExitStatus>> {
    loop {
        check_cancelled(cancelled)?;
        match child.try_wait() {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {},
            Err(error) => return Err(error).context("wait for ssh"),
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) if Instant::now() >= deadline => return Ok(None),
            Ok(None) => std::thread::sleep(EXIT_POLL_INTERVAL),
        }
    }
}

fn forward_path(path: &Path) -> Result<String> {
    let path = path.to_str().context("SSH socket path is not UTF-8")?;
    anyhow::ensure!(
        path.starts_with('/') && !path.chars().any(char::is_control),
        "SSH socket path must be absolute and contain no control characters"
    );
    // Escape percent tokens and braces before OpenSSH expands %... and ${...}.
    // Its forwarding parser removes backslash escapes.
    Ok(path
        .replace('%', "%%")
        .replace('\\', "\\\\")
        .replace(':', "\\:")
        .replace('{', "\\{"))
}

/// OpenSSH joins argv with spaces before invoking the remote shell.
pub fn shell_argument(value: &str) -> Result<String> {
    anyhow::ensure!(!value.contains('\0'), "remote argument contains NUL");
    Ok(format!("'{}'", value.replace('\'', "'\\''")))
}

#[cfg(test)]
#[path = "unit/ssh_tests.rs"]
mod tests;
