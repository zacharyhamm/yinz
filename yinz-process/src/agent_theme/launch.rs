use super::*;
use nix::unistd::{getpid, getppid};
use tokio::sync::{mpsc, oneshot};

struct JobChange {
    paused: bool,
    sent: std::sync::mpsc::Sender<()>,
}

/// Only the small ownership marker must precede the child. Probes and supervisor
/// reports run off the launch path, in the final execution environment.
pub struct LaunchGuard(Option<Run>);

struct Run {
    pending: AgentThemeEvent,
    job_changes: Option<mpsc::UnboundedSender<JobChange>>,
    dedicated: bool,
    cancel: oneshot::Sender<()>,
    finished: std::sync::mpsc::Receiver<Option<AgentThemeEvent>>,
}

impl LaunchGuard {
    pub fn start(provider: &str, executable: &Path, arguments: &[String], sockets: &Path) -> Self {
        Self::begin(provider, executable, arguments, sockets, None)
    }

    pub fn bridged_codex(
        executable: &Path,
        arguments: &[String],
        sockets: &Path,
        backend: CodexConfigReader,
    ) -> Self {
        Self::begin("codex", executable, arguments, sockets, Some(backend))
    }

    fn begin(
        provider: &str,
        executable: &Path,
        arguments: &[String],
        sockets: &Path,
        backend: Option<CodexConfigReader>,
    ) -> Self {
        if !matches!(provider, "claude" | "codex")
            || !std::io::stdout().is_terminal()
            || !["YINZ_PANE_REF", "YINZ_REMOTE_PANE_TOKEN", "YINZ_PANE_ID"]
                .iter()
                .any(|key| std::env::var_os(key).is_some())
        {
            return Self(None);
        }
        let result = (|| -> Result<Run> {
            let context = LaunchContext::current(executable, arguments)?;
            let socket = supervisor_socket(sockets);
            let sid = nix::unistd::getsid(None)
                .context("read the session leader")?
                .as_raw();
            let host_pid = std::env::var("YINZ_AGENT_THEME_HOST_PID")
                .ok()
                .and_then(|pid| pid.parse::<i32>().ok());
            let current_host = host_pid == Some(sid);
            // login_tty makes a dedicated command its own session leader.
            // With job control, the supervisor is its parent and session leader.
            let dedicated = sid == getpid().as_raw() || (current_host && sid == getppid().as_raw());
            let local = (socket.is_none() || !current_host)
                && !matches!(context.target, ExecutionTarget::Remote);
            let id = uuid::Uuid::new_v4();
            let pending = AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: if local {
                    format!("local:{id}")
                } else {
                    id.to_string()
                },
                snapshot: Some(AgentThemeSnapshot::pending(provider)),
            };
            emit("yinz-agent-theme", &pending)?;
            let end = AgentThemeEvent {
                snapshot: None,
                ..pending.clone()
            };
            let (job_changes, changes) = mpsc::unbounded_channel();
            let job_changes = socket.as_ref().map(|_| job_changes);
            let sockets = sockets.to_owned();
            let start = pending.clone();
            let (cancel, cancelled) = oneshot::channel();
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("agent-theme".into())
                .spawn(move || {
                    let reply = run(
                        start,
                        &sockets,
                        socket.as_deref(),
                        changes,
                        context,
                        backend,
                        cancelled,
                    )
                    .context("resolve managed agent palette")
                    .map_err(|error| log::warn!("{error:#}"))
                    .ok()
                    .flatten();
                    // A supervisor without a listener uses the private file
                    // alone. Only unsupervised PTYs permit an exit OSC.
                    let _ = done.send(reply.filter(|_| host_pid.is_none()));
                })
                .inspect_err(|_| emit("yinz-agent-theme", &end).non_fatal())
                .context("start agent palette worker")?;
            Ok(Run {
                pending,
                dedicated,
                job_changes,
                finished,
                cancel,
            })
        })();
        Self(
            result
                .map_err(|error| log::warn!("agent theme unavailable: {error:#}"))
                .ok(),
        )
    }

    pub(super) fn mark_job_control(&self, paused: bool) {
        if let Some(run) = &self.0
            && !run.dedicated
        {
            if run.job_changes.is_some()
                && run.pending.launch_id.starts_with("local:")
                && legacy_command_pane()
            {
                return;
            }
            // Order reports with start and resolution before the launcher
            // itself stops. This waits only for a bounded write, never a reply.
            if let Some(changes) = &run.job_changes {
                let (sent, received) = std::sync::mpsc::channel();
                if changes.send(JobChange { paused, sent }).is_ok() {
                    let _ = received.recv_timeout(Duration::from_millis(250));
                }
            }
            let tag = if paused {
                "yinz-agent-theme-pause"
            } else {
                "yinz-agent-theme"
            };
            emit(tag, &run.pending).non_fatal();
        }
    }

    pub fn spawn(self, command: &mut Command) -> Result<AgentChild> {
        if self.0.is_some() {
            command.env(MANAGED_PARENT, std::process::id().to_string());
        }
        let mut child = AgentChild::spawn(command)?;
        // Keep terminal writes ordered even when the caller uses a temporary guard.
        // AgentChild restores the foreground before dropping its fields.
        child.theme = Some(self);
        Ok(child)
    }
}

// A v2 supervisor from before theme replies exported no host pid. Check
// its invocation only on job control, never on the UI launch path. A login
// shell may also be both parent and session leader.
fn legacy_command_pane() -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let parent = getppid();
    if nix::unistd::getsid(None) != Ok(parent) {
        return false;
    }
    let pid = Pid::from_u32(parent.as_raw() as u32);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        false,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    system
        .process(pid)
        .and_then(|process| process.cmd().get(1))
        .is_some_and(|arg| arg == crate::pty_host::PTY_HOST_FLAG)
}

// Older local supervisors cannot forward a reply. The same launch-scoped
// file serves in-process PTYs. Publish atomically in the private runtime
// directory, with no path supplied by the terminal or application.
pub(super) fn local_path(sockets: &Path, id: &str) -> Option<PathBuf> {
    let uuid = uuid::Uuid::parse_str(id.strip_prefix("local:")?).ok()?;
    Some(crate::pty_host::protocol::socket_dir(sockets).join(format!("theme-{uuid}")))
}

fn publish(path: PathBuf, event: &AgentThemeEvent) -> Result<tempfile::TempPath> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = path.parent().context("theme runtime directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .context("prepare theme runtime directory")?;
    let bytes = serde_json::to_vec(event).context("encode local palette")?;
    anyhow::ensure!(bytes.len() <= MAX_SNAPSHOT_BYTES, "oversized local palette");
    let mut file = tempfile::NamedTempFile::new_in(dir).context("stage local palette")?;
    file.write_all(&bytes).context("write local palette")?;
    file.persist_noclobber(&path)
        .context("publish local palette")?;
    Ok(tempfile::TempPath::from_path(path))
}

fn run(
    mut event: AgentThemeEvent,
    sockets: &Path,
    socket: Option<&Path>,
    mut changes: mpsc::UnboundedReceiver<JobChange>,
    context: LaunchContext,
    backend: Option<CodexConfigReader>,
    mut cancelled: oneshot::Receiver<()>,
) -> Result<Option<AgentThemeEvent>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start agent theme runtime")?;
    runtime.block_on(async {
        let start = event.clone();
        let provider = &start.snapshot.as_ref().context("missing pending palette")?.provider;
        let mut publication = None;
        let work = async {
            if let Some(socket) = socket {
                retain(&start, socket, false).await.context("start retained palette").non_fatal();
            }
            let lookup = resolve_async(provider, &context, backend);
            tokio::pin!(lookup);
            let mut resolved = false;
            loop {
                tokio::select! {
                    Some(change) = changes.recv() => {
                        if let Some(socket) = socket {
                            retain(&start, socket, change.paused).await.context("retain job state").non_fatal();
                        }
                        let _ = change.sent.send(());
                    }
                    result = &mut lookup, if !resolved => {
                        resolved = true;
                        let Some(snapshot) = result else { continue };
                        if !matches!(snapshot.availability, Availability::Available)
                            || !snapshot.collisions.is_empty()
                        {
                            log::warn!("agent theme {provider}: {:?}; collisions: {:?}", snapshot.availability, snapshot.collisions);
                        }
                        event.snapshot = Some(snapshot);
                        if let Some(path) = local_path(sockets, &event.launch_id) {
                            publication = publish(path, &event).map_err(|error| log::warn!("{error:#}")).ok();
                        }
                        if let Some(socket) = socket {
                            retain(&event, socket, false).await.context("resolve retained palette").non_fatal();
                        }
                    }
                    else => std::future::pending::<()>().await,
                }
            }
        };
        tokio::select! {
            biased;
            _ = &mut cancelled => {},
            _ = work => {},
        }
        if let Some(socket) = socket {
            event.snapshot = None;
            retain(&event, socket, false).await.context("end retained agent palette")?;
            Ok(None)
        } else {
            Ok(event.snapshot.as_ref().is_some_and(|s| !s.is_detection_pending()).then_some(event))
        }
    })
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if let Some(run) = self.0.take() {
            let _ = run.cancel.send(());
            // A worker cannot safely splice an OSC into the provider's writes.
            // Keep the exit fallback for older unsupervised readers.
            // A cancelled worker does at most one socket write, which `retain`
            // bounds at 100 ms. Only a starved host, which may not schedule the
            // worker for a while, comes near this limit.
            match run.finished.recv_timeout(Duration::from_secs(1)) {
                Ok(Some(reply)) => emit("yinz-agent-theme-resolved", &reply).non_fatal(),
                Ok(None) => {},
                Err(error) => log::warn!("agent palette cleanup: {error}"),
            }
            let mut end = run.pending;
            end.snapshot = None;
            emit("yinz-agent-theme", &end)
                .context("end agent theme launch")
                .non_fatal();
        }
    }
}

fn emit(tag: &str, event: &AgentThemeEvent) -> Result<()> {
    use base64::Engine;
    let bytes = serde_json::to_vec(event).context("encode agent theme event")?;
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        bail!("agent theme event exceeds metadata limit");
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let frame = format!("\x1b]777;{tag};{encoded}\x1b\\");
    let mut output = std::io::stdout().lock();
    output
        .write_all(frame.as_bytes())
        .context("attach agent theme event to pane")?;
    output.flush().context("flush agent theme event")
}
