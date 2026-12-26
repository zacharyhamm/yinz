use super::*;
use tokio::sync::oneshot;

/// Only the small ownership marker must precede the child. Probes and supervisor
/// acknowledgements run off the launch path, in the final execution environment.
pub struct LaunchGuard(Option<Run>);

struct Run {
    end: AgentThemeEvent,
    sockets: PathBuf,
    cancel: oneshot::Sender<()>,
    worker: std::thread::JoinHandle<()>,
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
            emit(&pending)?;
            let end = AgentThemeEvent {
                snapshot: None,
                ..pending.clone()
            };
            let provider = provider.to_owned();
            let path = sockets.to_owned();
            let (cancel, cancelled) = oneshot::channel();
            let worker = std::thread::Builder::new()
                .name("agent-theme".into())
                .spawn(move || {
                    run(pending, &path, &provider, context, backend, cancelled)
                        .context("resolve managed agent palette")
                        .non_fatal();
                })
                .inspect_err(|_| emit(&end).non_fatal())
                .context("start agent palette worker")?;
            Ok(Run {
                end,
                sockets: sockets.to_owned(),
                worker,
                cancel,
            })
        })();
        Self(
            result
                .map_err(|error| log::warn!("agent theme unavailable: {error:#}"))
                .ok(),
        )
    }

    pub fn spawn(&self, command: &mut Command) -> Result<AgentChild> {
        if self.0.is_some() {
            command.env(MANAGED_PARENT, std::process::id().to_string());
        }
        AgentChild::spawn(command)
    }
}

fn run(
    mut event: AgentThemeEvent,
    sockets: &Path,
    provider: &str,
    context: LaunchContext,
    backend: Option<CodexConfigReader>,
    cancelled: oneshot::Receiver<()>,
) -> Result<()> {
    let supervised = retain(&event, sockets).is_ok();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start agent theme runtime")?;
    let snapshot = runtime.block_on(async {
        tokio::select! {
            biased;
            _ = cancelled => None,
            snapshot = resolve_async(provider, &context, backend) => snapshot,
        }
    });
    let Some(snapshot) = snapshot else {
        return Ok(());
    };
    if !matches!(snapshot.availability, Availability::Available) || !snapshot.collisions.is_empty()
    {
        log::warn!(
            "agent theme {provider}: {:?}; collisions: {:?}",
            snapshot.availability,
            snapshot.collisions
        );
    }
    event.snapshot = Some(snapshot);
    // Keep the large payload out of the UI byte stream when the supervisor
    // supports resolution. Older supervisors close unknown named requests.
    if supervised && retain(&event, sockets).is_ok() {
        Ok(())
    } else {
        // Unsupervised PTYs have only the original in-band transport. The
        // launcher is in the background while the child owns the terminal.
        let mask = nix::sys::signal::SigSet::from(nix::sys::signal::Signal::SIGTTOU);
        mask.thread_block()
            .context("allow background theme report")?;
        emit(&event)
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if let Some(run) = self.0.take() {
            let _ = run.cancel.send(());
            if run.worker.join().is_err() {
                log::warn!("agent palette worker panicked");
            }
            emit(&run.end).context("end agent theme launch").non_fatal();
            retain(&run.end, &run.sockets)
                .context("end retained agent palette")
                .non_fatal();
        }
    }
}

fn emit(event: &AgentThemeEvent) -> Result<()> {
    use base64::Engine;
    let bytes = serde_json::to_vec(event).context("encode agent theme event")?;
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        bail!("agent theme event exceeds metadata limit");
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    let frame = format!("\x1b]777;yinz-agent-theme;{encoded}\x1b\\");
    let mut output = std::io::stdout().lock();
    output
        .write_all(frame.as_bytes())
        .context("attach agent theme event to pane")?;
    output.flush().context("flush agent theme event")
}
