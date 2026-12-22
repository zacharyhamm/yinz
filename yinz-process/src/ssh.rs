//! Owned OpenSSH command and Unix-socket forwarding lifecycle.
use crate::pty_host::protocol::check_socket_path_length;
use std::io::Read;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use yinz_runtime::errors::prelude::*;

const FORWARD_READY_TIMEOUT: Duration = Duration::from_secs(15);
const FORWARD_POLL_INTERVAL: Duration = Duration::from_millis(50);
pub const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const SSH_OUTPUT_CAPACITY: usize = 64 * 1024;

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

/// A live child process serving a local Unix socket that reaches one host. Dropping it kills
/// and reaps the child and removes the socket.
pub struct HostForward {
    pub(crate) host: String,
    pub(crate) local_socket: PathBuf,
    /// The child serving `local_socket`. OpenSSH is the only one production starts.
    pub(crate) ssh: Child,
    pub(crate) stderr: Option<SshOutputCapture>,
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
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        let flags =
            fcntl(pipe.as_fd(), FcntlArg::F_GETFL).context("failed to read SSH output flags")?;
        fcntl(
            pipe.as_fd(),
            FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
        )
        .context("failed to make SSH output nonblocking")?;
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
        let _ = self.ssh.kill();
        let _ = self.ssh.wait();
        let _ = std::fs::remove_file(&self.local_socket);
    }
}

pub(crate) use yinz_process_api::ssh_option_value;
pub use yinz_process_api::SshOptions;

/// Reject options and shell syntax before passing a destination to OpenSSH.
pub fn validate_ssh_host(host: &str) -> Result<()> {
    if host.is_empty() {
        return Err(anyhow!("refusing to ssh: the remote host is empty"));
    }
    if host.starts_with('-') {
        return Err(anyhow!(
            "refusing remote host {host:?}: a host beginning with '-' would be \
             interpreted as an ssh option, not a destination"
        ));
    }
    if let Some(bad) = host.chars().find(|c| c.is_whitespace() || c.is_control()) {
        return Err(anyhow!(
            "refusing remote host {host:?}: it contains {bad:?}, which is not valid \
             in a remote host"
        ));
    }
    anyhow::ensure!(
        host.chars()
            .all(|c| c.is_alphanumeric() || "-._@:/[]%+".contains(c)),
        "refusing remote host {host:?}: shell metacharacters are not allowed in a destination"
    );
    Ok(())
}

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

    pub fn diagnostics(&mut self) -> Result<String> {
        let output = self
            .stderr
            .as_mut()
            .map(SshOutputCapture::finish)
            .transpose()?
            .unwrap_or_default();
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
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
    pub fn spawn_child(host: &str, mut command: Command, local_socket: &Path) -> Result<Self> {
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
            .stdout(Stdio::null())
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
