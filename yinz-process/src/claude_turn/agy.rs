//! The standalone CLI has no language-server API. Its status command runs after
//! Stop handlers have had a chance to continue the turn.
use super::*;

#[derive(Deserialize)]
struct Status {
    agent_state: String,
    conversation_id: String,
    cwd: String,
    #[serde(default)]
    pending_input_count: u64,
    #[serde(default)]
    task_count: u64,
    #[serde(default)]
    tool_confirmation_pending: bool,
    #[serde(default)]
    subagents: Vec<Subagent>,
}

#[derive(Deserialize)]
struct Subagent {
    status: String,
}

impl Status {
    fn idle(&self) -> bool {
        self.agent_state == "idle"
            && self.pending_input_count == 0
            && self.task_count == 0
            && !self.tool_confirmation_pending
            && self
                .subagents
                .iter()
                .all(|agent| agent.status == "completed")
    }
}

pub fn status_route(
    sockets: &Path,
    pane_token: Option<String>,
    reference: Option<String>,
) -> Option<Route> {
    if let Some(pane_token) = pane_token.filter(|token| !token.is_empty()) {
        return Some(Route::Remote {
            socket: crate::pty_host::remote::broker::broker_socket_path(sockets),
            pane_token,
        });
    }
    reference
        .filter(|s| !s.is_empty())
        .map(|reference| Route::Pane {
            reference,
            pane: None,
        })
}

/// Read only the lifecycle fields. The rest of the status includes account data.
pub fn report_status(
    paths: &yinz_runtime::RuntimePaths,
    route: Route,
    hooks_ready: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    let status: Status = serde_json::from_reader(
        std::io::stdin().take(yinz_types::agent::NATIVE_HOOK_MAX_BYTES as u64),
    )
    .map_err(|_| anyhow!("invalid AGY status"))?;
    if !status.idle() && !status.tool_confirmation_pending {
        return Ok(());
    }
    let Some(id) = agent_ancestor("agy") else {
        return Ok(());
    };
    let marker = marker_path(paths.tmp_dir(), "agy", id);
    if let Some(hook) = update(&marker, status, hooks_ready)? {
        let sent = send(&route, "agy", &hook, &ObserverPaths::new(paths));
        if sent.is_err() && hook.hook_event_name() == "SessionStart" {
            let _lock = lock_marker(&marker)?;
            if !marker.try_exists().context("check AGY conversation")? {
                std::fs::remove_file(marker.with_extension("status"))
                    .context("release undelivered AGY startup")
                    .non_fatal();
            }
        }
        sent?;
    }
    Ok(())
}

pub(super) fn has_status_settings(args: &[std::ffi::OsString]) -> bool {
    args.windows(2).any(|pair| {
        pair[0] == "--settings"
            && pair[1].to_str()
                == Some(&yinz_agent_runtime::launch::agy_status_settings().to_string())
    })
}

// Both markers are replaced by rename, so reporters must lock a stable sibling.
pub(super) fn lock_marker(marker: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    yinz_runtime::shared::ensure_secure_dir(
        marker.parent().context("missing AGY status directory")?,
    )
    .context("secure AGY status directory")?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(marker.with_extension("lock"))
        .context("open AGY marker lock")?;
    lock.lock().context("lock AGY markers")?;
    Ok(lock)
}

pub(super) fn claim_status(marker: &Path) -> Result<bool> {
    match std::fs::File::create_new(marker.with_extension("status")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error).context("claim AGY status"),
    }
}

fn update(
    marker: &Path,
    status: Status,
    hooks_ready: impl FnOnce() -> Result<bool>,
) -> Result<Option<AgentHook>> {
    let _lock = lock_marker(marker)?;
    let file = marker.with_extension("status");
    let mut hook = if !marker.try_exists().context("check AGY conversation")? {
        if !status.idle() || !hooks_ready()? {
            return Ok(None);
        }
        // Editing the composer can refresh the status line while the guarded
        // prompt is being prepared. A second SessionStart cancels delivery.
        if !claim_status(marker)? {
            return Ok(None);
        }
        let mut hook = AgentHook::new("SessionStart");
        hook.envelope.source = HookField::Set("startup".into());
        hook.agy_mut().hooks_ready = HookField::Set(true);
        hook
    } else {
        let Some(identity) = current_prompt(marker, &status.conversation_id)? else {
            return Ok(None);
        };
        if !status.tool_confirmation_pending {
            if status.idle()
                && std::fs::read_to_string(&file).context("read AGY status")?
                    == format!("stopped {identity}")
            {
                write_marker(&file, "agy", &format!("idle {identity}"))?;
            }
            return Ok(None);
        }
        let mut hook = AgentHook::new("PermissionRequest");
        hook.notification_mut().permission_mode = HookField::Set("manual".into());
        hook
    };
    hook.envelope.session_id = Some(status.conversation_id);
    hook.envelope.cwd = HookField::Set(status.cwd);
    Ok(Some(hook))
}

fn current_prompt(marker: &Path, session: &str) -> Result<Option<String>> {
    let identity = std::fs::read_to_string(marker).context("read AGY conversation")?;
    let (current, prompt): (String, Option<String>) =
        serde_json::from_str(&identity).context("decode AGY conversation")?;
    Ok((!session.is_empty() && session == current && prompt.is_some()).then_some(identity))
}

pub(super) fn observe_hook(marker: &Path, hook: &AgentHook) -> Result<()> {
    let _lock = lock_marker(marker)?;
    let file = marker.with_extension("status");
    if file.is_file()
        && let Some(identity) = current_prompt(marker, hook.session_id())?
    {
        let state = match hook.hook_event_name() {
            "Stop" => "stopped",
            "StopFailure" | "Interrupt" => "failed",
            _ => "working",
        };
        write_marker(&file, "agy", &format!("{state} {identity}"))?;
    }
    Ok(())
}

pub(super) fn uses_status_line(observation: &Observation) -> bool {
    observation
        .conversation_file
        .as_ref()
        .is_some_and(|path| path.with_extension("status").is_file())
}

pub(super) fn idle(observation: &Observation, turn: &Turn) -> Result<bool> {
    let marker = observation
        .conversation_file
        .as_ref()
        .context("missing AGY conversation")?;
    let status =
        std::fs::read_to_string(marker.with_extension("status")).context("read AGY status")?;
    let identity = conversation_marker("agy", &observation.hook);
    if status == format!("failed {identity}") {
        return Err(anyhow!("AGY turn failed"));
    }
    Ok(turn.answer_boundary && status == format!("idle {identity}"))
}

#[cfg(test)]
#[path = "../unit/agy_status_tests.rs"]
mod tests;
