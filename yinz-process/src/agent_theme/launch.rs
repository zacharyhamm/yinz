use super::*;
use tokio::sync::oneshot;

/// Only the small ownership marker must precede the child. Probes and supervisor
/// reports run off the launch path, in the final execution environment.
pub struct LaunchGuard(Option<Run>);

struct Run {
    pending: AgentThemeEvent,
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
            let pending = AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: uuid::Uuid::new_v4().to_string(),
                snapshot: Some(AgentThemeSnapshot::pending(provider)),
            };
            emit("yinz-agent-theme", &pending)?;
            let end = AgentThemeEvent {
                snapshot: None,
                ..pending.clone()
            };
            let provider = provider.to_owned();
            let socket = supervisor_socket(sockets);
            let start = pending.clone();
            let (cancel, cancelled) = oneshot::channel();
            let (done, finished) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("agent-theme".into())
                .spawn(move || {
                    let reply = run(
                        start,
                        socket.as_deref(),
                        &provider,
                        context,
                        backend,
                        cancelled,
                    )
                    .context("resolve managed agent palette")
                    .map_err(|error| log::warn!("{error:#}"))
                    .ok()
                    .flatten();
                    let _ = done.send(reply);
                })
                .inspect_err(|_| emit("yinz-agent-theme", &end).non_fatal())
                .context("start agent palette worker")?;
            Ok(Run {
                pending,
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
        if let Some(run) = &self.0 {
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

fn run(
    mut event: AgentThemeEvent,
    socket: Option<&Path>,
    provider: &str,
    context: LaunchContext,
    backend: Option<CodexConfigReader>,
    mut cancelled: oneshot::Receiver<()>,
) -> Result<Option<AgentThemeEvent>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start agent theme runtime")?;
    runtime.block_on(async {
        let lookup = async {
            if let Some(socket) = socket {
                retain(&event, socket)
                    .await
                    .context("start retained palette")
                    .non_fatal();
            }
            if let Some(snapshot) = resolve_async(provider, &context, backend).await {
                if !matches!(snapshot.availability, Availability::Available)
                    || !snapshot.collisions.is_empty()
                {
                    log::warn!(
                        "agent theme {provider}: {:?}; collisions: {:?}",
                        snapshot.availability,
                        snapshot.collisions
                    );
                }
                event.snapshot = Some(snapshot);
                if let Some(socket) = socket {
                    retain(&event, socket)
                        .await
                        .context("resolve retained palette")
                        .non_fatal();
                }
            }
        };
        tokio::select! {
            biased;
            _ = &mut cancelled => {},
            _ = lookup => {
                if socket.is_none() {
                    return Ok(Some(event));
                }
                let _ = cancelled.await;
            }
        }
        if let Some(socket) = socket {
            event.snapshot = None;
            retain(&event, socket)
                .await
                .context("end retained agent palette")?;
        }
        Ok(None)
    })
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if let Some(run) = self.0.take() {
            let _ = run.cancel.send(());
            // A worker cannot safely splice an OSC into the provider's writes.
            // Only publish a finished unsupervised result after child teardown.
            match run.finished.recv_timeout(Duration::from_millis(150)) {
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
