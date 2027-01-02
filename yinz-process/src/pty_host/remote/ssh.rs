//! Getting a socket to a broker on another machine.
//!
//! Two ssh invocations per host and option set, with different jobs:
//!
//!   1. **Bootstrap** — `ssh <host> yinz --pty-broker ensure` runs to
//!      completion and prints where the broker is listening. The remote decides
//!      that path, never this side: the socket dir resolves differently on
//!      Linux and macOS (`$XDG_RUNTIME_DIR` vs the `~/.yinz/run` fallback), and the
//!      `sun_path` limit differs too (108 vs 104), so a locally-computed guess
//!      would be wrong in exactly the cases that are hardest to diagnose.
//!   2. **Forward** — one long-lived `ssh -T -L <local>:<remote> <host> 'exec cat'` per target
//!      that *owns* the forward, with every matching pane connecting through it.
//!
//! Why a dedicated master rather than per-pane `ssh -L`: a forward belongs to
//! the connection that created it and dies with it, so with `ControlPersist` a
//! per-pane forward would vanish the moment that pane's ssh exited, taking
//! other panes' traffic with it.
//!
//! `StreamLocal` forwarding needs OpenSSH at both ends — it is the
//! `direct-streamlocal@openssh.com` channel type, which Dropbear and most
//! embedded sshd's do not implement.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use yinz_types::internal_ids::TerminalId;

use serde::Deserialize;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::shared::ensure_secure_dir;
use yinz_types::input::command::RunCommand;

pub use crate::ssh::SshOptions;
use crate::ssh::{
    bootstrap_output, check_cancelled, ssh_option_value, validate_ssh_host, HostForward,
    BOOTSTRAP_TIMEOUT,
};
#[cfg(test)]
use crate::ssh::{SshOutputCapture, SSH_OUTPUT_CAPACITY};

use super::conn::{Reconnected, Reconnector, RemoteConn, ResumeRefusedError};
use super::env;
use super::protocol::{
    self, BrokerToServerMsg, Frame, HolderCheck, RemotePaneEntry, ResumeRefusal, ServerToBrokerMsg,
    REMOTE_PROTOCOL_VERSION,
};
use crate::pty_host::protocol::{
    check_socket_path_length, SpawnFailureKind, WireWinsize, SSH_CONTROL_PATH_RENAME_MARGIN,
};

/// How long to keep retrying a resume the broker refuses because someone else is
/// still attached. Deliberately the same as the supervisor's
/// `ATTACH_RETRY_WINDOW`: it is the same situation, and the thing being waited
/// for — a peer noticing its connection is over — is on the same timescale.
const RESUME_RETRY_WINDOW: Duration = Duration::from_millis(1000);

/// How long one reply in the resume handshake may take to arrive.
///
/// Two round trips over a forward that is already up, so seconds is generous —
/// and a bound is the point rather than the number. Before there was one, a
/// forward whose ssh was alive locally but dead on the wire held the first
/// resume attempt until TCP itself gave up, and the fallback that rebuilds the
/// forward was never reached. See `resume_over`.
const RESUME_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const RESUME_RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// What `yinz --pty-broker ensure` prints on the remote.
#[derive(Debug, Clone, Deserialize)]
pub struct BrokerEndpoint {
    pub socket: String,
    pub protocol_version: u32,
    pub yinz_version: String,
}

/// Control and forward sockets under `sockets`, this machine's local socket dir.
pub(super) fn local_socket_dir(sockets: &Path) -> PathBuf {
    sockets.join("r")
}

/// Make sure the directory both the control socket and the forwarded socket live
/// in exists.
///
/// Called before *any* ssh, not just the one that binds the forward. The
/// `ControlMaster` in `ssh_common_args` binds its socket here too, and the first
/// ssh of a session is the bootstrap — which would otherwise die with
/// "unix_listener: cannot bind to path ...: No such file or directory" on any
/// machine that has not opened a remote pane before.
fn ensure_local_socket_dir(sockets: &Path) -> Result<PathBuf> {
    let dir = local_socket_dir(sockets);
    // Owner only: a control socket is an authenticated connection to another
    // machine, and anything that can reach it can use it.
    ensure_secure_dir(&dir)?;
    Ok(dir)
}

/// One local socket per host and option set *per server*; every pane on that
/// target multiplexes through it as a separate connection, and therefore a
/// separate ssh channel.
///
/// Keyed by the server as well as the host because the socket dir is per
/// user, not per session. On a host-only key two yinz sessions belonging to
/// the same person land on the same path, and then: the second `start_forward`
/// unlinks and rebinds the socket the first is using, so the first silently
/// starts routing its panes through the second's ssh; the liveness probe in
/// `RemoteHosts::connect` connects happily to that foreign socket and reports all is
/// well; and whichever session closes first deletes the other's socket on its
/// way out.
///
/// Folded into the digest rather than appended to it, to keep the path well
/// inside `sockaddr_un` — 104 bytes on macOS.
fn local_socket_path(sockets: &Path, instance: &str, host: &str, options: &SshOptions) -> PathBuf {
    // A host may be an alias, a user@host, or contain characters a path cannot
    // hold, so key by a digest rather than the name itself.
    let digest = socket_key(&format!("{host}\0{options:?}\0{instance}"));
    local_socket_dir(sockets).join(format!("{digest}.sock"))
}

fn socket_key(input: &str) -> String {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use sha2::{Digest, Sha256};
    // A collision can reuse an authenticated connection to the wrong host.
    // 96 bits fit in 16 path characters, leaving room for the socket directory
    // and OpenSSH's extra control-socket suffix. Do not fall back to shorter keys.
    URL_SAFE_NO_PAD.encode(&Sha256::digest(input.as_bytes())[..12])
}

/// The ControlMaster socket, keyed by host and authentication options.
///
/// Unlike the forward this is shared across servers: `ControlMaster=auto`
/// lets several processes reuse one authenticated connection to the same target.
fn control_path(sockets: &Path, host: &str, options: &SshOptions) -> PathBuf {
    local_socket_dir(sockets).join(format!(
        "{}.ctl",
        socket_key(&format!("{host}\0{options:?}"))
    ))
}

/// How long a socket nobody answers on has to have been there before it is
/// treated as abandoned.
///
/// `start_forward` polls for up to `FORWARD_READY_TIMEOUT` waiting for its ssh
/// to bind, so a socket younger than this may belong to a server that is still
/// starting up rather than to one that died.
const STALE_SOCKET_AGE: Duration = Duration::from_secs(60);

/// Remove forward sockets left behind by servers that are gone.
///
/// Per-server socket names cost the one bit of tidying the shared name gave for
/// free: a crashed server's socket used to be reclaimed by the next server that
/// wanted the same path. Nothing reclaims it now, so this does.
///
/// A live forward always accepts locally, even when the broker behind it is
/// unreachable, so failing to connect really does mean the ssh that bound it is
/// gone.
fn sweep_stale_sockets(dir: &Path, ours: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == ours || path.extension().and_then(|e| e.to_str()) != Some("sock") {
            continue;
        }
        if !entry
            .file_type()
            .map(|file_type| yinz_ipc::consts::is_ipc_socket(&file_type))
            .unwrap_or(false)
        {
            continue;
        }
        let old_enough = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|m| {
                m.elapsed()
                    .map(|age| age > STALE_SOCKET_AGE)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !old_enough {
            continue;
        }
        if crate::pty_host::client::socket_is_dead(&path) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Every host this session has panes on.
pub struct RemoteHosts {
    /// Held only to find a slot, never while ssh runs: a host that cannot be reached must not
    /// delay the panes of another one, or the end of the session.
    forwards: Mutex<HashMap<SshTarget, Arc<ForwardSlot>>>,
    /// Set by [`Self::shutdown`]. Cancels every ssh still starting and refuses new ones.
    stopped: AtomicBool,
    /// What makes this server's forward sockets its own. See
    /// `local_socket_path`.
    instance: String,
    /// This machine's local socket dir, which holds the control and forward sockets.
    sockets: PathBuf,
}

/// The forward to one target. Locked while it is probed and built, so panes that need the same
/// target at once share one ssh.
///
/// The `Arc` never leaves the slot: dropping a forward removes its socket, which must not happen
/// after a replacement has bound the same path.
type ForwardSlot = Mutex<Option<Arc<HostForward>>>;

/// A connection to a broker, and the forward that carries it.
struct Link {
    socket: UnixStream,
    forward: Weak<HostForward>,
    /// The forward was already up, so it may have gone stale behind our back.
    reused: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SshTarget {
    host: String,
    options: SshOptions,
}

impl SshTarget {
    fn new(host: &str, options: SshOptions) -> Self {
        Self {
            host: host.to_owned(),
            options,
        }
    }
}

struct SshReconnector {
    hosts: Arc<RemoteHosts>,
    target: SshTarget,
    /// See `ServerToBrokerMsg::Resume::owner`.
    owner: String,
}

impl SshReconnector {
    /// For a new attachment of a pane, whose previous owner, if any, has let go of it.
    fn new(hosts: Arc<RemoteHosts>, target: SshTarget) -> Self {
        Self {
            hosts,
            target,
            owner: uuid::Uuid::new_v4().simple().to_string(),
        }
    }
}

impl RemoteHosts {
    /// Hosts whose sockets live under `sockets`, the local socket dir.
    ///
    /// The instance id is random rather than derived: a constant one would give every server
    /// the same id, which is the collision it exists to prevent, and nothing would fail loudly
    /// enough to notice.
    pub fn new(sockets: PathBuf) -> Self {
        Self {
            forwards: Mutex::new(HashMap::new()),
            stopped: AtomicBool::new(false),
            instance: uuid::Uuid::new_v4().simple().to_string()[..12].to_string(),
            sockets,
        }
    }

    /// Where this server's forward to `host` listens.
    pub fn forward_socket_path(&self, host: &str) -> PathBuf {
        local_socket_path(&self.sockets, &self.instance, host, &SshOptions::default())
    }

    /// Open a pane on `host`, returning its connection and the reader's socket.
    ///
    /// The handshake and spawn both complete here, so a pane never reaches the
    /// screen in a state where the far side has not confirmed its child is
    /// running.
    ///
    /// See [`Self::over_forward`] for what happens to a cached forward that fails.
    pub fn open_pane(
        self: &Arc<Self>,
        host: &str,
        cmd: &RunCommand,
        initial_size: Option<WireWinsize>,
        terminal_id: TerminalId,
    ) -> Result<(Arc<RemoteConn>, UnixStream)> {
        self.open_pane_with_ssh_options(host, cmd, initial_size, terminal_id, SshOptions::default())
    }

    pub fn open_pane_with_ssh_options(
        self: &Arc<Self>,
        host: &str,
        cmd: &RunCommand,
        initial_size: Option<WireWinsize>,
        terminal_id: TerminalId,
        ssh_options: SshOptions,
    ) -> Result<(Arc<RemoteConn>, UnixStream)> {
        // Sampled here, per pane, rather than once when the host table was built:
        // sampling it once would freeze this side's terminal and locale for the
        // life of the session, which is the far side's bug seen from this end.
        self.open_pane_with_target_and_env(
            SshTarget::new(host, ssh_options),
            cmd,
            initial_size,
            terminal_id,
            env::carry_from_local(),
        )
    }

    /// `open_pane` with the carried environment supplied rather than sampled, so
    /// a test can say what this side's terminal is without mutating the process
    /// environment out from under every other test in the binary.
    pub fn open_pane_with_env(
        self: &Arc<Self>,
        host: &str,
        cmd: &RunCommand,
        initial_size: Option<WireWinsize>,
        terminal_id: TerminalId,
        env: Vec<(String, String)>,
    ) -> Result<(Arc<RemoteConn>, UnixStream)> {
        self.open_pane_with_target_and_env(
            SshTarget::new(host, SshOptions::default()),
            cmd,
            initial_size,
            terminal_id,
            env,
        )
    }

    fn open_pane_with_target_and_env(
        self: &Arc<Self>,
        target: SshTarget,
        cmd: &RunCommand,
        initial_size: Option<WireWinsize>,
        terminal_id: TerminalId,
        env: Vec<(String, String)>,
    ) -> Result<(Arc<RemoteConn>, UnixStream)> {
        self.over_forward(&target, is_a_real_answer, |socket| {
            self.open_pane_over(socket, &target, cmd, initial_size, terminal_id, &env)
        })
    }

    fn open_pane_over(
        self: &Arc<Self>,
        socket: UnixStream,
        target: &SshTarget,
        cmd: &RunCommand,
        initial_size: Option<WireWinsize>,
        terminal_id: TerminalId,
        env: &[(String, String)],
    ) -> Result<(Arc<RemoteConn>, UnixStream)> {
        let reader_socket = socket
            .try_clone()
            .context("failed to clone a remote pane's socket")?;

        let reconnector = SshReconnector::new(self.clone(), target.clone());
        let (pane_token, windows_input) = handshake_and_spawn(
            &socket,
            &target.host,
            cmd,
            initial_size,
            terminal_id,
            env,
            &reconnector.owner,
        )?;

        let conn = RemoteConn::new(
            socket,
            target.host.clone(),
            pane_token,
            cmd.clone(),
            Some(Arc::new(reconnector) as Arc<dyn Reconnector>),
        )?
        .with_initial_size(initial_size);
        conn.set_input_window(windows_input);
        let conn = Arc::new(conn);
        Ok((conn, reader_socket))
    }

    /// Talk to `target`'s broker, through the forward this session already has if there is one.
    ///
    /// A cached forward that fails buys one retry through a rebuilt one. The probe in
    /// [`Self::connect`] can only ask whether the *local* end accepts, and it always does while
    /// the ssh lives — a broker that died behind it looks healthy from here right up until the
    /// handshake fails. Rebuilding re-runs `bootstrap`, which starts a broker again.
    ///
    /// Only a cached one: rebuilding a forward that this call built would not fix it, and against
    /// a host that cannot be reached it would cost a second ssh timeout. The same goes for an
    /// error that `is_answer` says came from the broker, which would only repeat it. Every other
    /// pane on the host reads through the same forward, and is disconnected when it is rebuilt.
    fn over_forward<T>(
        &self,
        target: &SshTarget,
        is_answer: impl Fn(&anyhow::Error) -> bool,
        talk: impl Fn(UnixStream) -> Result<T>,
    ) -> Result<T> {
        let link = self.connect(target)?;
        let first = match talk(link.socket) {
            Err(e) if link.reused && !is_answer(&e) => e,
            result => return result,
        };
        log::warn!(
            "retrying a pane on {} through a fresh forward ({first:#})",
            target.host
        );
        self.forget_forward(target, &link.forward);
        self.connect(target)
            .and_then(|link| talk(link.socket))
            .map_err(|e| {
                if is_answer(&e) {
                    e
                } else {
                    e.context("the forward this host already had did not work either")
                }
            })
    }

    /// The slot of `target`, unless the session is shutting down.
    fn slot(&self, target: &SshTarget) -> Result<Arc<ForwardSlot>> {
        let mut forwards = self
            .forwards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        check_cancelled(Some(&self.stopped))?;
        Ok(forwards.entry(target.clone()).or_default().clone())
    }

    /// Drop the forward to `target` that failed, so the next connect rebuilds it. Another pane may
    /// have replaced it already, and that one stays.
    fn forget_forward(&self, target: &SshTarget, failed: &Weak<HostForward>) {
        let Ok(slot) = self.slot(target) else {
            return;
        };
        let mut current = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if current
            .as_ref()
            .is_some_and(|forward| Arc::as_ptr(forward) == failed.as_ptr())
        {
            *current = None;
        }
    }

    /// Connect to `target`'s broker, building the forward if it has none that accepts.
    fn connect(&self, target: &SshTarget) -> Result<Link> {
        let slot = self.slot(target)?;
        // A panic leaves the slot empty or with a whole forward, so a poisoned one is usable.
        let mut current = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // The session may have shut down while another pane was building the forward.
        check_cancelled(Some(&self.stopped))?;
        if let Some(forward) = current.as_ref()
            && let Ok(socket) = UnixStream::connect(&forward.local_socket)
        {
            return Ok(Link {
                socket,
                forward: Arc::downgrade(forward),
                reused: true,
            });
        }
        // A master whose ssh has died leaves a socket that accepts nothing. Dropped before the new
        // one starts, because both bind the same path.
        *current = None;
        let forward = current.insert(Arc::new(start_forward(
            &self.sockets,
            &self.instance,
            &target.host,
            &target.options,
            &self.stopped,
        )?));
        let socket = UnixStream::connect(&forward.local_socket).with_context(|| {
            format!(
                "failed to reach the yinz broker on {} through {}",
                target.host,
                forward.local_socket.display()
            )
        })?;
        Ok(Link {
            socket,
            forward: Arc::downgrade(forward),
            reused: false,
        })
    }

    /// Ask for a complete list, starting a broker to recover surviving panes if needed.
    pub fn list_panes(self: &Arc<Self>, host: &str) -> Result<Vec<RemotePaneEntry>> {
        let (entries, incomplete) = self.pane_listing(host)?;
        if incomplete {
            return Err(crate::pty_host::cli::incomplete_listing(host));
        }
        Ok(entries)
    }

    /// A known pane can still be adopted while another supervisor is unavailable.
    pub(in crate::pty_host) fn pane_listing(
        &self,
        host: &str,
    ) -> Result<(Vec<RemotePaneEntry>, bool)> {
        let socket = self
            .connect(&SshTarget::new(host, SshOptions::default()))?
            .socket;
        let mut write_half = socket
            .try_clone()
            .context("failed to clone a broker socket")?;
        let mut read_half = socket
            .try_clone()
            .context("failed to clone a broker socket")?;

        say_hello(&mut write_half, &mut read_half, host)?;
        protocol::write_control(&mut write_half, &ServerToBrokerMsg::ListPanes)?;
        match read_broker_msg(&mut read_half)? {
            BrokerToServerMsg::PaneList {
                entries,
                incomplete,
            } => Ok((entries, incomplete)),
            other => Err(anyhow!("expected a pane list from {host}, got {other:?}")),
        }
    }

    /// Ask a host's broker whether the session attached to a pane is still there, which frees the
    /// pane if it is not. Takes as long as the broker waits for an answer.
    pub fn check_holder(&self, host: &str, pane_token: &str) -> Result<HolderCheck> {
        let socket = self
            .connect(&SshTarget::new(host, SshOptions::default()))?
            .socket;
        check_holder_over(socket, host, pane_token)
    }

    /// The connection of a pane that this session is about to adopt from `host`, for its first
    /// resume and for every reconnect after that.
    pub fn adopting_reconnector(self: &Arc<Self>, host: &str) -> Arc<dyn Reconnector> {
        Arc::new(SshReconnector::new(
            self.clone(),
            SshTarget::new(host, SshOptions::default()),
        ))
    }

    /// Drop every forward, on the way out.
    ///
    /// Does not wait for an ssh that is still connecting, which can take most of a minute. It is
    /// cancelled, and its slot is no longer in the table, so whatever it still builds goes away
    /// with the attempt.
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        self.forwards
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// One attempt at picking a pane back up. See `Reconnector::reconnect`.
    ///
    /// The forward this host already has is tried first, and only rebuilt if
    /// that fails. Rebuilding unconditionally — which this used to do, on the
    /// grounds that a pane's connection usually dies because its forward did —
    /// is wrong for the case that is not a reconnect at all: adopting a warped
    /// pane resumes through a forward that is perfectly healthy, and often busy
    /// carrying other panes on the same host. Throwing it away bought a full
    /// ssh handshake, unmultiplexed by design, in the middle of a warp whose
    /// budget is counted in seconds.
    ///
    /// Nothing is lost by trying: [`Self::connect`] rebuilds a cached forward that
    /// no longer accepts connections, and one that is up but whose broker is not
    /// still reaches the rebuild in [`Self::over_forward`], which restarts it.
    ///
    /// A refusal is the broker's answer. It is returned as it came, because
    /// `reconnect_target` decides from it whether waiting is worth it.
    fn try_resume_target(
        &self,
        target: &SshTarget,
        pane_token: &str,
        received: u64,
        owner: &str,
    ) -> Result<Reconnected> {
        self.over_forward(
            target,
            |e| e.downcast_ref::<ResumeRefusedError>().is_some(),
            |socket| resume_over(socket, &target.host, pane_token, received, owner),
        )
    }

    fn reconnect_target(
        &self,
        target: &SshTarget,
        pane_token: &str,
        received: u64,
        owner: &str,
    ) -> Result<Reconnected> {
        let deadline = Instant::now() + RESUME_RETRY_WINDOW;
        loop {
            match self.try_resume_target(target, pane_token, received, owner) {
                Ok(resumed) => return Ok(resumed),
                Err(e) => {
                    let worth_waiting_for = matches!(
                        e.downcast_ref::<ResumeRefusedError>(),
                        Some(ResumeRefusedError {
                            kind: ResumeRefusal::AlreadyAttached,
                            ..
                        })
                    );
                    if !worth_waiting_for || Instant::now() >= deadline {
                        return Err(e);
                    }
                    std::thread::sleep(RESUME_RETRY_INTERVAL);
                },
            }
        }
    }
}

impl Reconnector for SshReconnector {
    /// Pick a pane back up, retrying briefly if the broker still thinks someone
    /// else has it.
    ///
    /// The retry is the same one `pty_host_client::attach` does for a local
    /// supervisor, for the same reason. After a warp with no `Release` — a server
    /// that vanished mid-handoff — the old connection still holds the pane until
    /// its read returns, which takes a scheduling quantum once it is closed.
    ///
    /// `Release` makes this unnecessary in the ordinary warp, which is the
    /// point of having it: the pane is provably free before the token is handed
    /// over. This is what stops the *un*ordinary one from losing a pane outright.
    ///
    /// After an outage nothing has to be waited for: the broker replaces the old
    /// connection of the same owner, which it may never hear the end of. An older
    /// broker refuses until it does.
    fn reconnect(&self, _host: &str, pane_token: &str, received: u64) -> Result<Reconnected> {
        self.hosts
            .reconnect_target(&self.target, pane_token, received, &self.owner)
    }
}

/// Ask the remote where its broker listens, starting one if needed.
/// Ensure a broker on `host`, with ssh's control socket under `sockets`, the local socket dir.
pub fn bootstrap(host: &str, sockets: &Path) -> Result<BrokerEndpoint> {
    bootstrap_with_options(sockets, host, &SshOptions::default(), None)
}

fn bootstrap_with_options(
    sockets: &Path,
    host: &str,
    options: &SshOptions,
    cancelled: Option<&AtomicBool>,
) -> Result<BrokerEndpoint> {
    validate_ssh_host(host)?;
    ensure_local_socket_dir(sockets)?;
    // ssh's ControlPath is bound as a unix socket too, and overflowing
    // `sun_path` there fails deep inside ssh with a message about multiplexing
    // rather than about the length.
    check_socket_path_length(
        &control_path(sockets, host, options),
        SSH_CONTROL_PATH_RENAME_MARGIN,
    )?;
    let mut command = Command::new("ssh");
    command
        .args(ssh_common_args(sockets, host, options))
        // End of options: see `validate_ssh_host`.
        .arg("--")
        .arg(host)
        .arg("yinz")
        .arg("--pty-broker")
        .arg("ensure");
    let output = bootstrap_output(&mut command, BOOTSTRAP_TIMEOUT, cancelled)
        .with_context(|| format!("failed to run ssh to bootstrap a broker on {host}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !output.status.success() {
        return Err(anyhow!(
            "could not start a yinz broker on {host}: {}",
            if stderr.is_empty() {
                "ssh failed with no message".to_owned()
            } else {
                stderr
            }
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|l| l.trim_start().starts_with('{'))
        .ok_or_else(|| {
            anyhow!(
                "{host} did not report a broker endpoint. Is yinz on its PATH? \
                 (ssh said: {stderr})"
            )
        })?;
    let endpoint: BrokerEndpoint = serde_json::from_str(line)
        .with_context(|| format!("could not parse the broker endpoint from {host}: {line}"))?;

    if endpoint.protocol_version != REMOTE_PROTOCOL_VERSION {
        // Name both sides; a version gap is the most likely failure here and the
        // least likely to be guessed from a connection error.
        return Err(anyhow!(
            "remote pane protocol mismatch with {host}: it speaks v{} (yinz {}), this \
             yinz speaks v{REMOTE_PROTOCOL_VERSION} (yinz {}). Install matching yinz \
             versions on both machines.",
            endpoint.protocol_version,
            endpoint.yinz_version,
            yinz_runtime::consts::VERSION,
        ));
    }
    Ok(endpoint)
}

/// Options for the short-lived invocations: bootstrap, and nothing else.
///
/// Multiplexed, because bootstrapping happens once per host per session and
/// again on every reconnect, and a persistent master turns each repeat into a
/// channel on an existing connection rather than a fresh handshake.
fn ssh_common_args(sockets: &Path, host: &str, options: &SshOptions) -> Vec<String> {
    let mut args = vec![
        "-o".to_owned(),
        "BatchMode=yes".to_owned(),
        "-o".to_owned(),
        "ControlMaster=auto".to_owned(),
        "-o".to_owned(),
        format!(
            "ControlPath={}",
            ssh_option_value(&control_path(sockets, host, options))
        ),
        "-o".to_owned(),
        "ControlPersist=60".to_owned(),
    ];
    args.extend(options.args());
    args
}

fn start_forward(
    sockets: &Path,
    instance: &str,
    host: &str,
    options: &SshOptions,
    stopped: &AtomicBool,
) -> Result<HostForward> {
    // `bootstrap` validates the host before anything is spawned.
    let endpoint = bootstrap_with_options(sockets, host, options, Some(stopped))?;

    let dir = ensure_local_socket_dir(sockets)?
        .canonicalize()
        .context("failed to resolve the local SSH socket directory")?;
    let local_socket = dir.join(
        local_socket_path(sockets, instance, host, options)
            .file_name()
            .context("local SSH socket path has no filename")?,
    );
    check_socket_path_length(&local_socket, 0)?;
    sweep_stale_sockets(&dir, &local_socket);
    // ssh refuses to bind over an existing file, and a stale one from a crashed
    // session is the common case. The failure it produces otherwise names only
    // the bind, not the reason.
    let _ = std::fs::remove_file(&local_socket);

    HostForward::start(
        host,
        options,
        &local_socket,
        &endpoint.socket,
        Some(stopped),
    )
}

/// The broker could not start the pane's command, and said why.
///
/// An error type of its own, like [`ResumeRefusedError`], so that [`is_a_real_answer`] can tell it
/// from a link that failed.
#[derive(Debug)]
struct SpawnRefusedError {
    message: String,
}

impl std::fmt::Display for SpawnRefusedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for SpawnRefusedError {}

/// Say hello, ask for the pane, and wait for the far side to confirm it started. Returns the pane's
/// token, and whether the broker reports written input.
fn handshake_and_spawn(
    socket: &UnixStream,
    host: &str,
    cmd: &RunCommand,
    initial_size: Option<WireWinsize>,
    terminal_id: TerminalId,
    env: &[(String, String)],
    owner: &str,
) -> Result<(String, bool)> {
    let mut write_half = socket
        .try_clone()
        .context("failed to clone a remote pane's socket")?;
    let mut read_half = socket
        .try_clone()
        .context("failed to clone a remote pane's socket")?;

    let broker = say_hello(&mut write_half, &mut read_half, host)?;

    protocol::write_control(
        &mut write_half,
        &ServerToBrokerMsg::Spawn {
            cmd: cmd.clone(),
            initial_size,
            env: env.to_vec(),
            terminal_id: terminal_id.get(),
            owner: Some(owner.to_owned()),
        },
    )?;
    match read_broker_msg(&mut read_half)? {
        BrokerToServerMsg::Spawned { pane_token } => Ok((pane_token, broker.windows_input)),
        BrokerToServerMsg::SpawnFailed { kind, message } => match kind {
            // Rebuilt on this side so a remote pane behaves exactly as a local
            // one — a mistyped command is a mistyped command either way. The id
            // is a placeholder the far machine could not know; `spawn_terminal`
            // rewrites it with the one it reserved before asking.
            SpawnFailureKind::CommandNotFound => Err(YinzError::CommandNotFound {
                terminal_id: yinz_types::internal_ids::TerminalId::new(0),
                command: cmd.command.to_string_lossy().to_string(),
            }
            .into()),
            SpawnFailureKind::Other => Err(SpawnRefusedError {
                message: format!("{host} could not start the pane: {message}"),
            }
            .into()),
        },
        other => Err(anyhow!(
            "expected a spawn result from {host}, got {other:?}"
        )),
    }
}

/// What a broker said that it can do beyond its protocol version.
struct BrokerFeatures {
    /// It knows `CheckHolder`.
    checks_holders: bool,
    /// It reports `InputWritten`.
    windows_input: bool,
}

/// The version handshake, shared by opening a pane and picking one back up.
fn say_hello(
    write_half: &mut UnixStream,
    read_half: &mut UnixStream,
    host: &str,
) -> Result<BrokerFeatures> {
    protocol::write_control(
        write_half,
        &ServerToBrokerMsg::Hello {
            protocol_version: REMOTE_PROTOCOL_VERSION,
            yinz_version: yinz_runtime::consts::VERSION.to_owned(),
            windows_input: true,
            questions: true,
            permissions: true,
        },
    )?;
    match read_broker_msg(read_half)? {
        BrokerToServerMsg::HelloAck {
            protocol_version,
            checks_holders,
            windows_input,
            ..
        } if protocol_version == REMOTE_PROTOCOL_VERSION => Ok(BrokerFeatures {
            checks_holders,
            windows_input,
        }),
        BrokerToServerMsg::HelloAck {
            protocol_version,
            yinz_version,
            ..
        } => Err(anyhow!(
            "remote pane protocol mismatch with {host}: it speaks v{protocol_version} \
             (yinz {yinz_version}), this yinz speaks v{REMOTE_PROTOCOL_VERSION}"
        )),
        other => Err(anyhow!("expected a hello ack from {host}, got {other:?}")),
    }
}

/// Resume a pane over a fresh connection to its broker.
fn resume_over(
    socket: UnixStream,
    host: &str,
    pane_token: &str,
    received: u64,
    owner: &str,
) -> Result<Reconnected> {
    // Bounded, because `connect` does not prove anything past the forward's
    // local end. An ssh whose TCP session has silently died — the laptop
    // slept, a NAT mapping expired — keeps accepting here, and the first
    // thing to notice is this handshake, reading a reply that is never
    // coming. Unbounded, that read lasts as long as the kernel's own
    // retransmit patience, which is measured in minutes; on the adopting
    // side of a warp it is the pty thread doing the waiting. The timeout is
    // lifted again once the pane is resumed: the reader that takes the
    // socket over drives it non-blocking, and a release later sets bounds
    // of its own.
    socket
        .set_read_timeout(Some(RESUME_REPLY_TIMEOUT))
        .context("failed to bound a remote pane's resume handshake")?;
    let read_socket = socket
        .try_clone()
        .context("failed to clone a reconnected pane's socket")?;
    let resumed = handshake_and_resume(&socket, host, pane_token, received, owner)?;
    socket
        .set_read_timeout(None)
        .context("failed to unbound a resumed pane's socket")?;
    Ok(Reconnected {
        write_socket: socket,
        read_socket,
        dropped: resumed.dropped,
        at_least: resumed.at_least,
        windows_input: resumed.windows_input,
    })
}

struct Resumed {
    dropped: u64,
    at_least: bool,
    windows_input: bool,
}

/// Pick a pane back up on a fresh connection.
fn handshake_and_resume(
    socket: &UnixStream,
    host: &str,
    pane_token: &str,
    received: u64,
    owner: &str,
) -> Result<Resumed> {
    let mut write_half = socket
        .try_clone()
        .context("failed to clone a remote pane's socket")?;
    let mut read_half = socket
        .try_clone()
        .context("failed to clone a remote pane's socket")?;

    let broker = say_hello(&mut write_half, &mut read_half, host)?;
    protocol::write_control(
        &mut write_half,
        &ServerToBrokerMsg::Resume {
            pane_token: pane_token.to_owned(),
            received,
            owner: Some(owner.to_owned()),
        },
    )?;
    match read_broker_msg(&mut read_half)? {
        BrokerToServerMsg::Resumed { dropped, at_least } => Ok(Resumed {
            dropped,
            at_least,
            windows_input: broker.windows_input,
        }),
        BrokerToServerMsg::ResumeRefused { kind, reason } => Err(ResumeRefusedError {
            kind,
            message: format!("{host} would not give this pane back: {reason}"),
        }
        .into()),
        other => Err(anyhow!(
            "expected a resume result from {host}, got {other:?}"
        )),
    }
}

fn check_holder_over(socket: UnixStream, host: &str, pane_token: &str) -> Result<HolderCheck> {
    socket
        .set_read_timeout(Some(Duration::from_secs(30)))
        .context("failed to bound a question to a broker")?;
    let mut write_half = socket
        .try_clone()
        .context("failed to clone a broker socket")?;
    let mut read_half = socket;
    if !say_hello(&mut write_half, &mut read_half, host)?.checks_holders {
        return Ok(HolderCheck::CannotAsk);
    }
    read_half
        .set_read_timeout(Some(super::broker::HOLDER_CHECK_TIMEOUT))
        .context("failed to bound the answer about who holds a pane")?;
    protocol::write_control(
        &mut write_half,
        &ServerToBrokerMsg::CheckHolder {
            pane_token: pane_token.to_owned(),
        },
    )?;
    match read_broker_msg(&mut read_half)? {
        BrokerToServerMsg::HolderChecked { holder } => Ok(holder),
        other => Err(anyhow!(
            "expected {host} to say who holds a pane, got {other:?}"
        )),
    }
}

/// Whether the far side answered a spawn rather than went missing.
///
/// Both errors were built from a `SpawnFailed` the broker sent, so a healthy
/// broker is on the other end and a command that cannot start is its answer.
/// Rebuilding the forward under it would spend an ssh to be told the same thing,
/// and disconnect every other pane that uses the forward.
fn is_a_real_answer(err: &anyhow::Error) -> bool {
    err.is::<YinzError>() || err.is::<SpawnRefusedError>()
}

fn read_broker_msg(reader: &mut UnixStream) -> Result<BrokerToServerMsg> {
    match protocol::read_frame(reader)? {
        Some(frame @ Frame::Control(_)) => frame.decode_control(),
        Some(other) => Err(anyhow!("expected a control frame, got {other:?}")),
        None => Err(anyhow!("the broker closed the connection")),
    }
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_ssh_tests.rs"]
mod pty_host_remote_ssh_tests;

#[cfg(test)]
#[path = "../../unit/pty_host_remote_forward_tests.rs"]
mod pty_host_remote_forward_tests;
