//! Session lifecycle, persistence, and cross-session pane transfers.

use super::layouts::ensure_layout_info_permissions;
use super::pane_creation::translate_plugin_path;
use crate::live_destination;
use crate::plugin_map::PluginEnv;
use crate::{PaneId, PluginInstruction};
use anyhow::ensure;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::oneshot;
use yinz_bus::command_palette::Instruction;
use yinz_bus::global_async_runtime::get_tokio_runtime;
use yinz_bus::route::{ActionCompletionResult, NotificationEnd};
use yinz_bus::screen::ScreenInstruction;
use yinz_bus::ServerInstruction;
use yinz_ipc::consts::ipc_connect;
use yinz_ipc::ipc::{ClientToServerMsg, IpcSenderWithContext};
use yinz_plugin_protocol::TypedReply;
use yinz_routing::{wait_for_action_completion, wait_for_session_save, PLUGIN_SAVE_TIMEOUT};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::{ConnectToSession, OrphanedPane, SessionConnection, WarpPlacement};
use yinz_types::input::actions::Action;
use yinz_types::internal_ids::{SessionName, SupervisorId, TabId, TabNumber, TerminalId};

pub(super) fn detach(env: &PluginEnv) {
    let action = Action::Detach;
    let error_msg = || "Failed to detach".to_string();
    apply_action!(action, error_msg, env);
}

pub(crate) fn resolve_host_directory(env: &PluginEnv, path: &str) -> Result<PathBuf> {
    let path = yinz_runtime::shared::expand_path(path).map_err(anyhow::Error::msg)?;
    let path = if path.is_relative() {
        env.plugin_cwd.join(path)
    } else {
        path
    };
    ensure!(
        path.is_dir(),
        "Directory does not exist or is not accessible"
    );
    Ok(path)
}

pub(super) fn switch_session(env: &PluginEnv, request: ConnectToSession) -> Result<()> {
    let ConnectToSession {
        name: session_name,
        mut tab_position,
        pane_id,
        layout,
        cwd,
        tab_incarnation,
    } = request;
    let err_context = || "Failed to switch session".to_string();
    if let Some(layout) = layout.as_ref() {
        ensure_layout_info_permissions(env, layout)?;
    }

    let (completion_tx, completion_rx) = oneshot::channel();

    if session_name
        .as_ref()
        .map(|s| s.as_str().contains('/'))
        .unwrap_or(false)
    {
        log::error!("Session names cannot contain \'/\'");
    } else {
        let client_id = env.client_id;
        if let Some(tab_incarnation) = &tab_incarnation {
            let session = session_name
                .as_ref()
                .context("A tab or pane destination requires a session name")?;
            let choice = live_destination::Choice {
                session,
                tab_incarnation,
                pane: pane_id,
            };
            let position = if *session == env.server_session.current() {
                live_destination::confirm_here(&env.senders, &choice)
            } else {
                live_destination::confirm_in_peer(env.paths.socket_dir(), &choice)
            };
            tab_position = Some(position?);
            // The user can stop waiting and go back to work before the session answers.
            ensure!(
                env.palette_request
                    .as_ref()
                    .is_none_or(|active| active.load(Ordering::Acquire)),
                "The session switch was cancelled"
            );
        }
        let tab_position = tab_position
            .map(TabNumber::try_from)
            .transpose()
            .map_err(anyhow::Error::msg)?;
        let cwd = if matches!(&env.plugin_config.location, yinz_types::input::layout::RunPluginLocation::Yinz(tag) if tag.to_string() == "session-palette")
        {
            // The session palette edits host directories, including the host's /tmp.
            cwd.map(|path| resolve_host_directory(env, &path.to_string_lossy()))
                .transpose()?
        } else {
            cwd.map(|c| translate_plugin_path(env, c))
                .or_else(|| Some(env.plugin_cwd.clone()))
        };
        let connect_to_session = SessionConnection {
            name: session_name,
            tab_position,
            pane_id,
            layout,
            cwd,
        };
        env.senders
            .send_to_server(ServerInstruction::SwitchSession(
                connect_to_session,
                client_id,
                Some(NotificationEnd::new(completion_tx)),
            ))
            .with_context(err_context)?;
        let wait_forever = false;
        let _ = wait_for_action_completion(completion_rx, "switch_session", wait_forever);
    }
    Ok(())
}

pub(super) fn delete_dead_session(
    paths: &yinz_runtime::RuntimePaths,
    session_name: &SessionName,
) -> Result<()> {
    yinz_session::sessions::delete_session(paths, session_name, false)
        .with_context(|| format!("Failed to delete dead session: {:?}", session_name))
}

pub(super) fn delete_all_dead_sessions(paths: &yinz_runtime::RuntimePaths) -> Result<()> {
    for session in dead_sessions(paths.socket_dir(), paths.session_info_dir())? {
        delete_dead_session(paths, &session)?;
    }
    Ok(())
}

/// Saved sessions in `cache_dir` without a live socket in `sock_dir`. A missing directory is an
/// empty inventory. Any other failure to read one leaves the inventory unknown and is the error:
/// an empty list would let a bulk delete remove nothing (or a live session's state, had the
/// socket scan failed) and still report success.
fn dead_sessions(sock_dir: &Path, cache_dir: &Path) -> Result<Vec<SessionName>> {
    use yinz_ipc::consts::{is_ipc_socket, is_session_socket_name};
    let read_inventory = |dir: &Path| match std::fs::read_dir(dir) {
        Ok(files) => Ok(Some(files)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to read {}", dir.display())),
    };
    let mut live_sessions = vec![];
    if let Some(files) = read_inventory(sock_dir)? {
        files.for_each(|file| {
            if let Ok(file) = file
                && let Ok(file_name) = file.file_name().into_string()
                && is_ipc_socket(&file.file_type().unwrap())
                && is_session_socket_name(&file_name)
            {
                live_sessions.push(SessionName::new(file_name));
            }
        });
    }
    let Some(files_in_session_info_folder) = read_inventory(cache_dir)? else {
        return Ok(vec![]);
    };
    Ok(files_in_session_info_folder
        .filter_map(|f| f.ok().map(|f| f.path()))
        .filter(|f| f.is_dir())
        .filter_map(|folder_name| {
            let session_name = SessionName::new(folder_name.file_name()?.to_str()?);
            if live_sessions.contains(&session_name) {
                // this is not a dead session...
                return None;
            }
            Some(session_name)
        })
        .collect())
}

pub(super) fn quit_yinz(env: &PluginEnv) {
    let error_msg = || format!("failed to quit yinz in plugin {}", env.name());
    let action = Action::Quit;
    apply_action!(action, error_msg, env);
}

pub(super) fn rename_session(env: &PluginEnv, new_session_name: SessionName) {
    let error_msg = || format!("failed to rename session in plugin {}", env.name());
    if new_session_name.as_str().contains('/') {
        log::error!("Session names cannot contain \'/\'");
    } else {
        let action = Action::RenameSession {
            name: new_session_name,
        };
        apply_action!(action, error_msg, env);
    }
}

pub(super) fn disconnect_other_clients(env: &PluginEnv) {
    let _ = env
        .senders
        .send_to_server(ServerInstruction::DisconnectAllClientsExcept(env.client_id))
        .context("failed to send disconnect other clients instruction");
}

pub(super) fn kill_sessions(env: &PluginEnv, session_names: Vec<SessionName>) {
    for session_name in session_names {
        let path = &env.paths.socket_dir().join(&session_name);
        match ipc_connect(path) {
            Ok(stream) => {
                let _ = IpcSenderWithContext::<ClientToServerMsg>::new(stream)
                    .send_client_msg(ClientToServerMsg::KillSession);
            },
            Err(e) => {
                log::error!("Failed to kill session {}: {:?}", session_name, e);
            },
        };
    }
}

// Wedge timeout: only guards against a peer that neither shuts down nor
// crashes. Normal kill latency is tens of milliseconds (peer's route loop
// reads the message, server sends Exit back), so 500 ms is several times the
// expected worst case while still feeling instant to the user. Applied as a
// single budget over the whole batch -- per-session kills are issued
// concurrently so killing many sessions does not multiply the wait.
const KILL_WEDGE_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) fn session_run(env: &PluginEnv, name: SessionName) -> Result<TypedReply> {
    yinz_session::sessions::validate_session_name(name.as_str()).map_err(anyhow::Error::msg)?;
    let path = env.paths.socket_dir().join(name);
    let run = get_tokio_runtime()
        .block_on(async {
            tokio::time::timeout(KILL_WEDGE_TIMEOUT, yinz_ipc::ipc::session_run(&path, None)).await
        })
        .context("Timed out identifying session")?
        .context("Cannot verify session identity for kill")?;
    Ok(TypedReply::String(run))
}

pub(super) fn kill_sessions_and_reply(
    env: &mut PluginEnv,
    session_names: Vec<(SessionName, Option<String>)>,
) -> Result<TypedReply> {
    use tokio::task::JoinSet;
    for (name, _) in &session_names {
        yinz_session::sessions::validate_session_name(name.as_str()).map_err(anyhow::Error::msg)?;
    }
    let runtime = get_tokio_runtime();
    let result: Result<(), String> = runtime.block_on(async {
        let mut set: JoinSet<(SessionName, std::io::Result<()>)> = JoinSet::new();
        for (name, run) in session_names {
            let path = env.paths.socket_dir().join(&name);
            set.spawn(async move {
                let res = match run {
                    Some(run) => yinz_ipc::ipc::session_run(&path, Some(&run))
                        .await
                        .map(drop),
                    None => yinz_ipc::ipc::async_send_kill_and_await(&path).await,
                };
                (name, res)
            });
        }
        let drain = async {
            let mut first_err: Option<String> = None;
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok((_name, Ok(()))) => {},
                    Ok((name, Err(e))) => {
                        if first_err.is_none() {
                            first_err = Some(format!("Failed to kill session {}: {}", name, e));
                        }
                    },
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(format!("Internal error in kill task: {}", e));
                        }
                    },
                }
            }
            match first_err {
                Some(e) => Err(e),
                None => Ok(()),
            }
        };
        match tokio::time::timeout(KILL_WEDGE_TIMEOUT, drain).await {
            Ok(res) => res,
            Err(_) => {
                Err("Timed out waiting for one or more sessions to acknowledge kill".to_string())
            },
        }
    });
    result.map_err(crate::response::guest_error)?;
    Ok(TypedReply::Boolean(true))
}

// ---------------------------------------------------------------------------
// Warping panes between sessions
// ---------------------------------------------------------------------------
//
// These block the calling plugin's thread for as long as the warp takes, which
// can be seconds — a supervisor is released here, attached over a socket there,
// and the pane's scrollback travels with it. That is a real cost (the pinned
// executor co-pins plugins once it is at capacity, so a long block can stall a
// neighbour), and it is paid deliberately: the alternative is handing a plugin
// an acknowledgement and no way to learn whether its pane arrived.
//
// What keeps it cheap in practice is that `crate::warp` checks the far session
// is reachable before anything is released, so the overwhelmingly common failure
// — a session name that does not exist — costs a `connect(2)`.

pub(super) fn warp_pane_to_session(
    env: &mut PluginEnv,
    pane_id: PaneId,
    to_session: SessionName,
    placement: WarpPlacement,
) -> Result<TypedReply> {
    let (result, _hold) = yinz_bus::warp::warp_pane_to_session(
        &env.senders,
        env.client_id,
        // Always explicit, never "whichever pane is focused": a plugin is acting
        // on a snapshot it took earlier, and for a shared plugin instance
        // `env.client_id` is whichever client's event is being handled.
        Some(pane_id),
        &env.server_session.current(),
        &to_session,
        placement,
        yinz_bus::warp::PLUGIN_WARP_TIMEOUT,
    );
    Ok(TypedReply::String(
        result.map_err(crate::response::guest_error)?,
    ))
}

pub(super) fn warp_pane_from_session(
    env: &mut PluginEnv,
    pane_id: PaneId,
    from_session: SessionName,
    placement: WarpPlacement,
) -> Result<TypedReply> {
    let result = yinz_bus::warp::warp_pane_from_session(
        env.paths.socket_dir(),
        &env.server_session.current(),
        &from_session,
        pane_id,
        placement,
        yinz_bus::warp::WARP_PULL_TIMEOUT,
    );
    Ok(TypedReply::String(
        result.map_err(crate::response::guest_error)?,
    ))
}

pub(super) fn warp_tab_to_session(
    env: &mut PluginEnv,
    tab_id: TabId,
    to_session: SessionName,
) -> Result<TypedReply> {
    let (result, _hold) = yinz_bus::warp::warp_tab_to_session(
        &env.senders,
        env.client_id,
        // Explicit for the same reason the pane version is: a plugin acts on a
        // snapshot, and `env.client_id` is whichever client's event is in hand.
        Some(tab_id),
        &env.server_session.current(),
        &to_session,
        yinz_bus::warp::PLUGIN_WARP_TIMEOUT,
    );
    Ok(TypedReply::String(
        result.map_err(crate::response::guest_error)?,
    ))
}

pub(super) fn warp_tab_from_session(
    env: &mut PluginEnv,
    tab_id: TabId,
    from_session: SessionName,
) -> Result<TypedReply> {
    let result = yinz_bus::warp::warp_tab_from_session(
        env.paths.socket_dir(),
        &env.server_session.current(),
        &from_session,
        tab_id,
        yinz_bus::warp::WARP_PULL_TIMEOUT,
    );
    Ok(TypedReply::String(
        result.map_err(crate::response::guest_error)?,
    ))
}

#[cfg(unix)]
pub(super) fn adopt_orphaned_pane(
    env: &mut PluginEnv,
    host_id: SupervisorId,
    placement: WarpPlacement,
) -> Result<TypedReply> {
    let result = crate::pty_host::cli::adopt_payload(env.paths.socket_dir(), host_id.as_str())
        .map_err(|e| format!("{e:#}"))
        .and_then(|payload| {
            yinz_bus::warp::adopt_pane_here(
                &env.senders,
                env.client_id,
                Box::new(payload),
                placement,
                None,
                yinz_bus::warp::PLUGIN_WARP_TIMEOUT,
            )
        });
    Ok(TypedReply::String(
        result.map_err(crate::response::guest_error)?,
    ))
}

#[cfg(not(unix))]
pub(super) fn adopt_orphaned_pane(
    env: &PluginEnv,
    _host_id: SupervisorId,
    _placement: WarpPlacement,
) -> Result<TypedReply> {
    Err(anyhow!(NO_DETACHABLE_PANES))
}

#[cfg(unix)]
pub(super) fn list_orphaned_panes(env: &mut PluginEnv) -> Result<TypedReply> {
    match crate::pty_host::cli::statuses(env.paths.socket_dir()) {
        Ok(statuses) => Ok(TypedReply::OrphanedPanes(
            statuses
                .iter()
                // An attached supervisor is just a normal pane in some session,
                // already reachable through `warp_pane_from_session`. Offering it
                // here too would give a caller two ways to do one thing.
                .filter(|status| !status.attached)
                .map(|status| OrphanedPane {
                    host_id: status.host_id.clone(),
                    session_name: status.session_name.clone(),
                    command: status.command.clone(),
                    cwd: status
                        .cwd
                        .as_ref()
                        .map(|path| path.display().to_string().into()),
                    child_pid: status.child_pid,
                    started_at_unix: status.started_at_unix,
                    exit_status: status.child_exit_status,
                    buffered_bytes: status.buffered_bytes as u64,
                })
                .collect::<Vec<_>>(),
        )),
        Err(e) => Err(e),
    }
}

#[cfg(not(unix))]
pub(super) fn list_orphaned_panes(env: &PluginEnv) -> Result<TypedReply> {
    // Deliberately an error and not an empty list: an empty list says "there is
    // nothing to recover", which is a different claim and a false one.
    Err(anyhow!(NO_DETACHABLE_PANES))
}

#[cfg(not(unix))]
const NO_DETACHABLE_PANES: &str = "detachable panes are not supported on this platform";

pub(super) fn delete_dead_session_and_reply(
    env: &mut PluginEnv,
    session_name: SessionName,
) -> Result<TypedReply> {
    delete_dead_session(&env.paths, &session_name)?;
    Ok(TypedReply::Boolean(true))
}

pub(super) fn delete_all_dead_sessions_and_reply(env: &mut PluginEnv) -> Result<TypedReply> {
    // Same budget as kill-all so the UX of "y to confirm" is consistent: the
    // host-side fs work for many dead sessions is bounded in wall time.
    let runtime = get_tokio_runtime();
    let result: Result<(), String> = runtime.block_on(async {
        let paths = env.paths.clone();
        #[cfg(test)]
        let barrier = super::DELETE_BARRIER.take();
        let fs_task = tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            if let Some(barrier) = &barrier {
                barrier.entered.send(()).unwrap();
                barrier
                    .release
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
            let result = delete_all_dead_sessions(&paths);
            #[cfg(test)]
            if let Some(barrier) = barrier {
                barrier.finished.send(()).unwrap();
            }
            result
        });
        match tokio::time::timeout(KILL_WEDGE_TIMEOUT, fs_task).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => Err(format!("Failed to delete dead sessions: {}", e)),
            Ok(Err(e)) => Err(format!("Internal error in delete-all task: {}", e)),
            Err(_) => Err("Timed out deleting dead sessions".to_string()),
        }
    });
    result.map_err(crate::response::guest_error)?;
    Ok(TypedReply::Boolean(true))
}

// note this removes the requesting plugin
pub(super) fn dump_session_layout(
    env: &mut PluginEnv,
    tab_index: Option<TabId>,
) -> Result<TypedReply> {
    use crate::DumpSessionLayoutResponse;
    let trace = yinz_bus::plugins::LayoutQueryTrace::default();
    trace.mark("screen queued");

    // Create oneshot channel for response
    let (response_sender, response_receiver) = crossbeam::channel::bounded(1);

    // Send request to screen thread
    let send_result = env
        .senders
        .send_to_screen(ScreenInstruction::DumpLayoutToPlugin {
            plugin_id: env.plugin_id,
            tab_index,
            response_channel: response_sender,
            trace: trace.clone(),
        });

    send_result.map_err(|e| anyhow!("Failed to send dump layout request: {e}"))?;
    let response: DumpSessionLayoutResponse = response_receiver
        .recv_timeout(Duration::from_secs(1))
        .map_err(|e| {
            log::error!(
                "layout query timeout: pid={} plugin={} generation={:?} {trace:?}",
                std::process::id(),
                env.plugin_id,
                env.generation
            );
            anyhow!("Timeout waiting for session layout: {e}")
        })?;
    Ok(TypedReply::DumpSessionLayout(
        yinz_plugin_protocol::DumpSessionLayout {
            layout: response
                .layout_result
                .map_err(crate::response::guest_error)?,
            metadata: response.metadata,
        },
    ))
}

/// `true` only once the checkpoint is published. A storage failure is the error; a save that was
/// not acknowledged in time has an unknown outcome and is reported as such, never as saved.
pub(super) fn save_session(env: &mut PluginEnv) -> Result<TypedReply> {
    save_session_within(env, PLUGIN_SAVE_TIMEOUT)
}

fn save_session_within(env: &PluginEnv, timeout: Duration) -> Result<TypedReply> {
    let (completion_tx, mut completion_rx) = oneshot::channel();
    let mut completion = NotificationEnd::new(completion_tx);
    completion.require_confirmation(yinz_routing::SAVE_ENDED_EARLY.into());

    let send_result = env.senders.send_to_screen(ScreenInstruction::SaveSession(
        env.client_id,
        Some(completion),
    ));

    send_result.map_err(|e| anyhow!("Failed to send save request: {e}"))?;
    let result = wait_for_session_save(
        &mut completion_rx,
        "save_session",
        timeout,
        &env.senders.session_checkpoint,
    );
    if let Some(error) = result.error_message {
        if !result.confirmed {
            report_late_save(env, completion_rx, error.clone());
        }
        return Err(anyhow!(error));
    }
    Ok(TypedReply::Boolean(true))
}

/// A slow disk can finish the save after the wait for it. Tell the user so, and take back the
/// `error` that the palette shows by then.
fn report_late_save(
    env: &PluginEnv,
    outcome: oneshot::Receiver<ActionCompletionResult>,
    error: String,
) {
    let Some(request) = env.palette_request.clone() else {
        return;
    };
    let senders = env.senders.clone();
    let (client, plugin) = (env.client_id, env.plugin_id);
    get_tokio_runtime().spawn(async move {
        match outcome.await {
            Ok(result) if result.error_message.is_none() => {},
            _ => return,
        }
        // The screen ends the request when it handles the plugin's reply. An instruction sent
        // before that would find no error to take back.
        let replied = async {
            while request.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(30), replied)
            .await
            .is_err()
        {
            log::warn!("The palette did not handle the reply to a late session save");
        }
        for instruction in [
            ScreenInstruction::CommandPalette(Instruction::ErrorResolved {
                client,
                request,
                error,
            }),
            ScreenInstruction::Notify(
                "Earlier session save completed".into(),
                Some(PaneId::Plugin(plugin)),
                None,
                None,
            ),
        ] {
            senders
                .send_to_screen(instruction)
                .context("reporting a late session save")
                .non_fatal();
        }
    });
}

pub(super) fn current_session_last_saved_time(env: &mut PluginEnv) -> Result<TypedReply> {
    let (response_tx, response_rx) = crossbeam::channel::bounded(1);
    let send_result = env
        .senders
        .send_to_plugin(PluginInstruction::GetLastSessionSaveTime {
            response_channel: response_tx,
        });

    let saved_timestamp_millis = if send_result.is_ok() {
        response_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .ok()
            .flatten()
    } else {
        None
    };

    let timestamp_millis = saved_timestamp_millis.map(|saved_time| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        now.saturating_sub(saved_time)
    });

    Ok(TypedReply::NullableUnsigned(timestamp_millis))
}

/// What this plugin wants said, and decided, when the session is about to end.
///
/// Keyed by plugin id rather than by pane id: it is the plugin that has something outstanding,
/// and a plugin that moves pane - agent does, between tabs - has not changed its mind about the
/// quit on the way.
pub(super) fn set_quit_notice(env: &PluginEnv, notice: Option<String>, guard: bool) {
    let _ = env.senders.send_to_screen(ScreenInstruction::SetQuitNotice(
        env.plugin_id,
        notice,
        guard,
    ));
}

/// Guards a terminal pane against closing, or withdraws that guard when there is no `reason`.
///
/// A worker runs under its own generation. It acts for its parent, so that both hold one guard
/// on a pane and disposing the parent drops it.
pub(super) fn set_pane_close_guard(env: &PluginEnv, pane_id: TerminalId, reason: Option<String>) {
    let generation = match &env.workers {
        Some(workers) => Some(workers.parent_generation),
        None => env.generation,
    };
    let Some(generation) = generation else {
        return;
    };
    let _ = env
        .senders
        .send_to_screen(ScreenInstruction::SetPaneCloseGuard {
            plugin_id: env.plugin_id,
            generation,
            pane_id,
            reason,
        });
}

pub(super) fn get_disconnect_targets(
    env: &mut PluginEnv,
    expected: Option<Vec<yinz_types::data::ClientId>>,
) -> Result<TypedReply> {
    let (sender, receiver) = crossbeam::channel::bounded(1);
    let result = env
        .senders
        .send_to_server(match expected {
            Some(ids) => ServerInstruction::DisconnectConfirmedClients(env.client_id, ids, sender),
            None => ServerInstruction::GetDisconnectTargets(env.client_id, sender),
        })
        .context("send disconnect-target query")
        .and_then(|()| {
            receiver
                .recv_timeout(std::time::Duration::from_millis(100))
                .context("receive disconnect targets")
        });
    Ok(TypedReply::Clients(result?))
}

pub(crate) fn session_list_snapshot(
    env: &PluginEnv,
) -> Result<yinz_types::data::SessionListSnapshot> {
    scan_session_list(&env.paths, &env.senders)
}

pub(super) fn scan_session_list(
    paths: &yinz_runtime::RuntimePaths,
    senders: &yinz_bus::thread_bus::ThreadSenders,
) -> Result<yinz_types::data::SessionListSnapshot> {
    use yinz_bus::background_jobs::{scan_session_list_default_dirs, session_scan_state};
    use yinz_types::data::SessionListSnapshot;

    match session_scan_state() {
        Some(state) => {
            let (session_name, mut current, plugin_list) = {
                let name = state.current_session_name.lock().unwrap().clone();
                let info = state.current_session_info.lock().unwrap().clone();
                let plugins = state.current_session_plugin_list.lock().unwrap().clone();
                (name, info, plugins)
            };

            let (mut live_sessions_map, mut resurrectable_sessions_map) =
                scan_session_list_default_dirs(
                    paths,
                    &session_name,
                    &current.available_layouts,
                    &plugin_list,
                );

            // Disk metadata can lag and omits pane targets. The host's current snapshot
            // is authoritative for local panes, even before the first serialization.
            if !current.name.is_empty() {
                current.name = session_name.clone();
                current.is_current_session = true;
                current.populate_plugin_list(plugin_list.into_iter().collect());
                resurrectable_sessions_map.remove(&session_name);
                live_sessions_map.insert(session_name, current);
            }

            let _ = senders.send_to_screen(ScreenInstruction::UpdateSessionInfos(
                live_sessions_map.clone(),
                resurrectable_sessions_map.clone(),
            ));

            let snapshot = SessionListSnapshot {
                live_sessions: live_sessions_map.into_values().collect(),
                resurrectable_sessions: resurrectable_sessions_map.into_iter().collect(),
            };
            Ok(snapshot)
        },
        None => Err(anyhow!("Session-scan state not initialized")),
    }
}

pub(super) fn get_session_list(env: &mut PluginEnv) -> Result<TypedReply> {
    session_list_reply(session_list_snapshot(env)?, env.builtin_sdk)
}

/// Plugin snapshots expose whole-second ages and 32-bit tab positions and IDs.
fn session_list_reply(
    mut snapshot: yinz_types::data::SessionListSnapshot,
    builtin_sdk: bool,
) -> Result<TypedReply> {
    snapshot.live_sessions.retain_mut(|session| {
        session.creation_time = Duration::from_secs(session.creation_time.as_secs());
        session.connected_clients = session.connected_clients as u32 as usize;
        session.tabs.iter_mut().all(super::queries::project_tab)
            && session
                .panes
                .panes
                .values_mut()
                .flatten()
                .all(|pane| super::queries::project_pane(pane, builtin_sdk))
            && session
                .tab_history
                .values()
                .flatten()
                .all(|id| u32::try_from(id.get()).is_ok())
            && session
                .panes
                .panes
                .keys()
                .all(|position| u32::try_from(position.get()).is_ok())
    });
    for (_, age) in &mut snapshot.resurrectable_sessions {
        *age = Duration::from_secs(age.as_secs());
    }
    Ok(TypedReply::SessionList(snapshot))
}

#[cfg(test)]
#[path = "unit/session_list_and_save.rs"]
mod session_list_and_save_tests;
