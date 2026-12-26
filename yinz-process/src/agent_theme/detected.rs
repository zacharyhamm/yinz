//! Non-blocking, execution-host palette discovery for foreground agents.
use super::{ExecutionTarget, LaunchContext};
use crate::process_start::start_token;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    hash::{Hash, Hasher},
    path::Path,
    sync::mpsc,
};
use sysinfo::{Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::theme::{DetectedAgentTheme, DETECTED_LAUNCH_PREFIX};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Identity {
    pid: u32,
    started: u64,
    argv: Vec<OsString>,
}

#[derive(Default)]
pub struct Detector {
    identity: Option<Identity>,
    state: Option<DetectedAgentTheme>,
    retained: Option<yinz_types::agent::theme::AgentThemeLaunch>,
    pending: Option<Pending>,
    local_request: Option<String>,
}

// Dropping the sender on replacement, foreground loss or teardown cancels
// the resolver, including any kill-on-drop provider child.
struct Pending {
    receiver: mpsc::Receiver<Option<yinz_types::agent::theme::AgentThemeSnapshot>>,
    _cancel: tokio::sync::oneshot::Sender<()>,
}

impl Identity {
    fn launch_prefix(&self) -> String {
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut hash);
        format!("{DETECTED_LAUNCH_PREFIX}{:016x}:", hash.finish())
    }
}

impl Detector {
    /// Only the grid that parsed the launch marker can request its local reply.
    pub fn request_local_theme(&mut self, event: &yinz_types::agent::theme::AgentThemeEvent) {
        if event.valid() && event.launch_id.starts_with("local:") {
            if event
                .snapshot
                .as_ref()
                .is_some_and(|s| s.is_detection_pending())
            {
                self.local_request = Some(event.launch_id.clone());
            } else if self.local_request.as_ref() == Some(&event.launch_id) {
                self.local_request = None;
            }
        }
    }

    pub fn take_local_theme(&mut self, sockets: &Path) -> Option<DetectedAgentTheme> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        use yinz_types::agent::theme::{AgentThemeEvent, MAX_SNAPSHOT_BYTES};
        let id = self.local_request.as_ref()?;
        let path = super::launch::local_path(sockets, id)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > MAX_SNAPSHOT_BYTES as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_SNAPSHOT_BYTES as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        let reply: AgentThemeEvent = serde_json::from_slice(&bytes).ok()?;
        if !reply.valid() || &reply.launch_id != id {
            return None;
        }
        let snapshot = reply.snapshot.filter(|s| !s.is_detection_pending())?;
        self.local_request = None;
        Some(DetectedAgentTheme {
            launch_id: reply.launch_id,
            provider: snapshot.provider.clone(),
            snapshot: Some(snapshot),
        })
    }

    /// Resume only when the retained palette identifies the same execution-host process.
    pub fn adopt(&mut self, launch: yinz_types::agent::theme::AgentThemeLaunch) {
        self.retained = Some(launch);
    }

    /// Between full command scans, only inspect a new foreground group or
    /// revalidate an identity with an outstanding resolution.
    pub fn needs_poll(&self, pid: u32) -> bool {
        self.pending.is_some() || self.identity.as_ref().map(|id| id.pid) != Some(pid)
    }

    /// Probe even idle panes: exit and foreground changes need no output to be observable.
    pub fn poll(
        &mut self,
        pid: Option<u32>,
        target: ExecutionTarget,
    ) -> Option<DetectedAgentTheme> {
        let mut system = System::new();
        if let Some(pid) = pid {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[sysinfo::Pid::from_u32(pid)]),
                false,
                ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
            );
        }
        // sysinfo's start time moves with each System's boot time; the token is exact.
        // A process whose token cannot be read is treated as absent, so it neither consumes
        // the retained palette nor starts a discovery that can never match its identity.
        let (process, identity) = pid
            .and_then(|pid| system.process(sysinfo::Pid::from_u32(pid)))
            .and_then(|p| {
                let identity = Identity {
                    pid: p.pid().as_u32(),
                    started: start_token(p)?,
                    argv: p.cmd().to_vec(),
                };
                Some((p, identity))
            })
            .unzip();
        if self.identity != identity {
            self.identity = identity;
            self.state = None;
            self.pending = None;
            if let Some(process) = process {
                let retained = self.retained.take().filter(|launch| {
                    self.identity.as_ref().is_some_and(|identity| {
                        launch.launch_id.starts_with(&identity.launch_prefix())
                    })
                });
                match retained {
                    Some(launch) if !launch.snapshot.is_detection_pending() => {
                        self.state = Some(DetectedAgentTheme {
                            launch_id: launch.launch_id,
                            provider: launch.snapshot.provider.clone(),
                            snapshot: Some(launch.snapshot),
                        });
                    },
                    retained => {
                        self.begin(process, target)
                            .context("detect agent palette")
                            .non_fatal();
                        if let (Some(state), Some(launch)) = (&mut self.state, retained) {
                            state.launch_id = launch.launch_id;
                        }
                    },
                }
            }
        } else if let Some(pending) = &self.pending {
            // Publish the pending interval first, even if the worker ran immediately.
            match pending.receiver.try_recv() {
                Ok(snapshot) => {
                    if let Some(state) = &mut self.state {
                        if snapshot.is_none() {
                            self.state = None;
                        } else {
                            state.snapshot = snapshot;
                        }
                    }
                    self.pending = None;
                },
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {},
            }
        }
        self.state.clone()
    }

    fn begin(&mut self, process: &Process, target: ExecutionTarget) -> Result<()> {
        let argv: Vec<String> = process
            .cmd()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let Some((program, args)) = argv.split_first() else {
            return Ok(());
        };
        let Some(provider) =
            yinz_types::agent::kind_from_program_and_args(Path::new(program), args)
                .filter(|kind| matches!(kind.as_str(), "claude" | "codex"))
        else {
            return Ok(());
        };
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
            // Do not map redirected output or resolve a different mount namespace
            // against this host's configuration paths.
            let root = std::fs::canonicalize(format!("/proc/{}/root", process.pid()))
                .context("inspect agent filesystem root")?;
            let agent_mounts = std::fs::metadata(format!("/proc/{}/ns/mnt", process.pid()))
                .context("inspect agent mount namespace")?;
            let own_mounts = std::fs::metadata("/proc/self/ns/mnt")
                .context("inspect resolver mount namespace")?;
            if root != Path::new("/")
                || (agent_mounts.dev(), agent_mounts.ino()) != (own_mounts.dev(), own_mounts.ino())
            {
                return Ok(());
            }
            let stdout_path = format!("/proc/{}/fd/1", process.pid());
            if !std::fs::metadata(&stdout_path)
                .context("inspect agent stdout")?
                .file_type()
                .is_char_device()
            {
                return Ok(());
            }
            let stdout = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
                .open(stdout_path)
                .context("inspect agent terminal")?;
            use std::io::IsTerminal;
            if !stdout.is_terminal() {
                return Ok(());
            }
        }
        let state = DetectedAgentTheme {
            launch_id: format!(
                "{}{}",
                self.identity
                    .as_ref()
                    .context("agent identity unavailable")?
                    .launch_prefix(),
                uuid::Uuid::new_v4()
            ),
            provider: provider.clone(),
            snapshot: None,
        };
        self.state = Some(state);
        let pid = process.pid();
        let identity = self.identity.clone();
        let (sender, receiver) = mpsc::channel();
        let (cancel, cancelled) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("detected-agent-theme".into())
            .spawn(move || {
                let result = (|| {
                    let mut system = System::new();
                    system.refresh_processes_specifics(
                        ProcessesToUpdate::Some(&[pid]),
                        false,
                        ProcessRefreshKind::nothing()
                            .with_cmd(UpdateKind::Always)
                            .with_exe(UpdateKind::Always)
                            .with_cwd(UpdateKind::Always)
                            .with_environ(UpdateKind::Always),
                    );
                    let p = system.process(pid).context("agent process disappeared")?;
                    if identity.as_ref()
                        != Some(&Identity {
                            pid: pid.as_u32(),
                            started: start_token(p).context("agent process disappeared")?,
                            argv: p.cmd().to_vec(),
                        })
                    {
                        bail!("agent process changed during palette discovery");
                    }
                    let environment: BTreeMap<OsString, OsString> = p
                        .environ()
                        .iter()
                        .filter_map(|entry| {
                            use std::os::unix::ffi::{OsStrExt, OsStringExt};
                            let bytes = entry.as_os_str().as_bytes();
                            let split = bytes.iter().position(|b| *b == b'=')?;
                            Some((
                                OsString::from_vec(bytes[..split].to_vec()),
                                OsString::from_vec(bytes[split + 1..].to_vec()),
                            ))
                        })
                        .collect();
                    // A managed launcher is already resolving the invocation with
                    // its original arguments (before the Codex bridge adds --remote).
                    if let Some(parent) = p.parent()
                        && environment
                            .get(std::ffi::OsStr::new(super::MANAGED_PARENT))
                            .is_some_and(|pid| {
                                pid == std::ffi::OsStr::new(&parent.as_u32().to_string())
                            })
                    {
                        return Ok(None);
                    }
                    if !environment.contains_key(std::ffi::OsStr::new("HOME")) {
                        bail!("agent environment is unavailable");
                    }
                    // Native providers use the actual executable. Interpreter launches use the
                    // recognized script, never the interpreter's unrelated --version output.
                    let (executable, arguments) =
                        if yinz_types::agent::kind_from_program_and_args(Path::new(&argv[0]), &[])
                            == Some(provider.clone())
                        {
                            (
                                p.exe().context("agent executable unavailable")?.to_owned(),
                                argv[1..].to_vec(),
                            )
                        } else {
                            let index = argv
                                .iter()
                                .position(|arg| {
                                    yinz_types::agent::kind_from_program_and_args(
                                        Path::new(arg),
                                        &[],
                                    ) == Some(provider.clone())
                                })
                                .context("agent script unavailable")?;
                            (
                                std::path::PathBuf::from(&argv[index]),
                                argv[index + 1..].to_vec(),
                            )
                        };
                    let cwd = p
                        .cwd()
                        .context("agent working directory unavailable")?
                        .to_owned();
                    let context = LaunchContext {
                        executable,
                        arguments,
                        environment,
                        cwd,
                        target,
                    };
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .context("start foreground theme resolver")?;
                    let snapshot = runtime.block_on(async {
                        tokio::select! {
                            biased;
                            _ = cancelled => None,
                            result = super::resolve_async(&provider, &context, None) => result,
                        }
                    });
                    if let Some(snapshot) = &snapshot {
                        if serde_json::to_vec(snapshot)
                            .context("encode detected palette")?
                            .len()
                            > yinz_types::agent::theme::MAX_SNAPSHOT_BYTES
                        {
                            bail!("detected palette exceeds metadata limit");
                        }
                        if !matches!(
                            snapshot.availability,
                            yinz_types::agent::theme::Availability::Available
                        ) || !snapshot.collisions.is_empty()
                        {
                            log::warn!(
                                "detected agent theme {provider}: {:?}; collisions: {:?}",
                                snapshot.availability,
                                snapshot.collisions
                            );
                        }
                    }
                    Ok(snapshot)
                })();
                match result {
                    Ok(snapshot) => {
                        let _ = sender.send(snapshot);
                    },
                    Err(error) => {
                        log::warn!("detected agent theme unavailable: {error:#}");
                        let _ = sender.send(Some(yinz_types::agent::theme::AgentThemeSnapshot {
                            version: yinz_types::agent::theme::SNAPSHOT_VERSION,
                            provider,
                            provider_version: String::new(),
                            theme: String::new(),
                            provenance: vec![],
                            definitions: vec![],
                            collisions: vec![],
                            availability: yinz_types::agent::theme::Availability::Unavailable(
                                format!("{error:#}"),
                            ),
                        }));
                    },
                }
            })
            .context("start detected agent theme resolver")?;
        self.pending = Some(Pending {
            receiver,
            _cancel: cancel,
        });
        Ok(())
    }
}

#[cfg(test)]
#[path = "unit/detected_tests.rs"]
mod tests;
