//! Capability checks and correlated routing for the external session-update coordinator.
use super::*;
pub(crate) mod native_attachment;
use crate::thread_bus::ThreadSenders;
use std::{collections::HashMap, sync::mpsc, time::Instant};
use yinz_types::{
    session_migration::{MigrationPreparation, PreparationWork},
    session_update, update_client,
};

type Answer = mpsc::Sender<Result<update_client::ClientReply, String>>;

/// A graphical resume must pass native admission before applying ordinary attachment effects.
pub(crate) fn unadmitted_native_resume(assets: &yinz_types::input::cli_assets::CliAssets) -> bool {
    assets.native_resume.is_some()
        || (assets.native_update.is_some() && assets.update_resume.is_some())
}

/// Whether an attached client takes part in in-place update: an ANSI client that execs a
/// replacement, or a native graphical window that restarts through the native two-phase
/// restart (#257).
pub(crate) fn update_participant(assets: &yinz_types::input::cli_assets::CliAssets) -> bool {
    assets.supports_in_place_update || assets.native_participant.is_some()
}

fn identity() -> session_update::ServerIdentity {
    session_update::ServerIdentity {
        server_pid: std::process::id(),
        server_instance: yinz_bus::agent_launch::server_instance().to_owned(),
    }
}
#[derive(Clone, Debug, Default)]
pub(crate) struct PendingRequests {
    requests: HashMap<(ClientId, String), (Answer, Instant)>,
}

impl PendingRequests {
    pub fn disconnect(&mut self, client: ClientId) {
        self.requests.retain(|(owner, _), (sender, _)| {
            if *owner == client {
                let _ = sender.send(Err(update_client::DISCONNECTED_CLIENT.into()));
            }
            *owner != client
        });
    }

    pub fn shutdown(&mut self) {
        for (_, (sender, _)) in self.requests.drain() {
            let _ = sender.send(Err("Session is shutting down".into()));
        }
    }

    pub fn answer(&mut self, client: ClientId, reply: update_client::Reply) {
        if let Some((sender, _)) = self.requests.remove(&(client, reply.token)) {
            let _ = sender.send(reply.result);
        }
    }
}

pub(crate) fn route_client_request(
    client: ClientId,
    request: update_client::Request,
    reply: Answer,
    os_input: &mut Box<dyn ServerOsApi>,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) {
    let key = (client, request.token.clone());
    {
        let Ok(mut state) = state.write() else {
            let _ = reply.send(Err("Cannot inspect update client capabilities".into()));
            return;
        };
        if !state.is_interactive(&client) {
            let _ = reply.send(Err(update_client::DISCONNECTED_CLIENT.into()));
            return;
        }
        if !state
            .update_client_assets
            .get(&client)
            .is_some_and(update_participant)
        {
            let _ = reply.send(Err(update_client::UNSUPPORTED_CLIENT.into()));
            return;
        }
        let requests = &mut state.update_requests.requests;
        requests.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(30));
        if requests.contains_key(&key) {
            let _ = reply.send(Err(
                "An update request with this token is already pending".into()
            ));
            return;
        }
        requests.insert(key.clone(), (reply, Instant::now()));
        if let update_client::ClientRequest::Restart {
            operation,
            source_client,
            ..
        } = &request.request
        {
            state.restore_original_again(&(operation.clone(), *source_client));
        }
    }
    if let Err(error) = os_input.send_to_client(client, ServerToClientMsg::UpdateRequest(request)) {
        let failed = state
            .write()
            .ok()
            .and_then(|mut state| state.update_requests.requests.remove(&key));
        // A failed read-only request can trigger an immediate inventory recheck.
        remove_client_and_flush_forwards(client, os_input, state, data).non_fatal();
        if let Some((reply, _)) = failed {
            let _ = reply.send(Err(format!("deliver client update request: {error:#}")));
        }
        Err::<(), _>(error)
            .context("deliver client update request")
            .non_fatal();
    }
}

fn inventory(
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
    client: ClientId,
) -> Result<session_update::Inventory> {
    let (mut assets, executable, mut clients, effective_client) = {
        let state = state
            .read()
            .to_anyhow()
            .context("read update participant state")?;
        let assets = state
            .update_startup_assets
            .clone()
            .context("session has not initialized")?;
        let executable = state
            .update_executable
            .clone()
            .context("server executable cannot be resolved")?;
        let mut clients: Vec<_> = state
            .interactive_client_ids()
            .into_iter()
            .filter(|id| state.is_interactive(id))
            .map(|id| session_update::Client {
                native_update: state
                    .update_client_assets
                    .get(&id)
                    .is_some_and(|a| a.native_participant.is_some()),
                native_remote: state
                    .update_client_assets
                    .get(&id)
                    .is_some_and(|a| a.native_participant.is_some() && a.native_remote),
                id,
                supports_update: state
                    .update_client_assets
                    .get(&id)
                    .is_some_and(update_participant),
                supports_source_update: state
                    .update_client_assets
                    .get(&id)
                    .is_some_and(|a| a.supports_source_update),
                resumed: state.resumed_updates.get(&id).cloned(),
                configuration: String::new(),
                themes: None,
                mode: Default::default(),
            })
            .collect();
        clients.sort_by_key(|client| client.id);
        (
            assets,
            executable,
            clients,
            state.cli_action_target(client, None),
        )
    };
    let data = data
        .read()
        .to_anyhow()
        .context("read session update configuration")?;
    let session = data.as_ref().context("session has not initialized")?;
    assets.update_layout = Some(
        serde_json::to_string(&MigrationLayout::from(session.effective_layout.clone()))
            .context("encode effective session layout")?,
    );
    let layout_dir = session.session_configuration.layout_dir();
    for client in &mut clients {
        let configuration = session
            .session_configuration
            .get_client_configuration(&client.id);
        client.configuration = configuration
            .to_transfer_string(layout_dir.as_deref())
            .map_err(|error| anyhow!("{error}"))
            .context("encode client update configuration")?;
        client.themes = Some(yinz_config::cli_assets::file_themes_to_string(
            &configuration,
        ));
        client.mode = session
            .current_input_modes
            .get(&client.id)
            .copied()
            .unwrap_or_default();
    }
    let effective_configuration = session
        .session_configuration
        .get_client_configuration(&effective_client);
    Ok(session_update::Inventory {
        session: session.senders.session.current().to_string(),
        server_pid: std::process::id(),
        server_instance: identity().server_instance,
        executable,
        running_version: yinz_runtime::consts::VERSION.into(),
        running_binary_sha256: yinz_runtime::session_update::running_executable_digest().ok(),
        assets,
        clients,
        configuration: serde_json::Value::String(
            effective_configuration
                .to_transfer_string(layout_dir.as_deref())
                .map_err(|error| anyhow!("{error}"))
                .context("encode effective session configuration")?,
        ),
        themes: Some(yinz_config::cli_assets::file_themes_to_string(
            &effective_configuration,
        )),
    })
}

pub(crate) fn handle(
    request: session_update::Request,
    client: ClientId,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> session_update::Reply {
    let mut loading_plugins = Vec::new();
    let result = dispatch(&request, client, state, data, &mut loading_plugins)
        .map_err(|error| format!("{error:#}"));
    session_update::Reply {
        token: request.token,
        operation: request.operation,
        result,
        loading_plugins,
    }
}

/// The session's paths, from its runtime context.
fn session_paths(data: &Arc<RwLock<Option<SessionMetaData>>>) -> Result<Arc<RuntimePaths>> {
    with_session(data, |session| {
        session
            .senders
            .context()
            .map(|context| context.paths.clone())
    })?
    .context("session is unavailable")?
}

fn dispatch(
    request: &session_update::Request,
    client: ClientId,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
    loading_plugins: &mut Vec<String>,
) -> Result<serde_json::Value> {
    use session_update::Command;
    anyhow::ensure!(
        !request.token.is_empty() && request.token.len() <= 256,
        "invalid update request token"
    );
    anyhow::ensure!(
        uuid::Uuid::parse_str(&request.operation).is_ok(),
        "invalid update operation id"
    );
    if let Command::Identity = request.command {
        let mut value = serde_json::to_value(identity()).context("encode server incarnation")?;
        // The router supplies the ID of this socket, independent of the request payload.
        value["requesting_client"] = client.get().into();
        value["initialized"] = serde_json::Value::Bool(
            data.read()
                .to_anyhow()
                .context("read server initialization state")?
                .is_some(),
        );
        value["update_operation"] = serde_json::to_value(
            state
                .read()
                .to_anyhow()
                .context("read server update operation")?
                .update_startup_assets
                .as_ref()
                .and_then(|assets| assets.update_target.clone()),
        )
        .context("encode server update operation")?;
        // A replacement must queue reports taken from the source before it may restore
        // the lifecycle tracking that the source carried; an older server omits this.
        value["agent_report_handoff"] = serde_json::Value::Bool(true);
        return Ok(value);
    }
    if let Command::Inventory = request.command {
        return serde_json::to_value(inventory(state, data, client)?)
            .context("encode session inventory");
    }
    if matches!(
        request.command,
        Command::Start | Command::StartPrerelease | Command::StartSource
    ) {
        return start(request, client, state, data);
    }
    let senders = data
        .read()
        .to_anyhow()
        .context("read update session")?
        .as_ref()
        .context("session is unavailable")?
        .senders
        .clone();
    match &request.command {
        Command::RestoreClients { clients } => {
            let targets_this_update = |assets: &yinz_types::input::cli_assets::CliAssets| {
                assets.update_target.as_deref() == Some(request.operation.as_str())
            };
            // Sources that predate carried themes make decoding read theme files; keep it
            // outside the session-state write lock. Rereading needs only where themes live,
            // not the startup assets' serialized configuration and layout.
            let assets = state
                .read()
                .to_anyhow()
                .context("read update startup assets")?
                .update_startup_assets
                .as_ref()
                .filter(|assets| targets_this_update(assets))
                .map(|assets| yinz_types::input::cli_assets::CliAssets {
                    config_dir: assets.config_dir.clone(),
                    configuration_options: assets.configuration_options.clone(),
                    ..Default::default()
                })
                .context("client restoration belongs to a different update target")?;
            let paths = session_paths(data)?;
            let search = paths.config();
            let layout_dir =
                yinz_config::config::session_layout_dir(assets.config_dir.as_deref(), search);
            let mut saved = Vec::new();
            for client in clients {
                let mut config =
                    Config::from_kdl_in(&client.configuration, None, layout_dir.as_deref())
                        .map_err(|error| anyhow!("{error}"))
                        .context("decode restored client configuration")?;
                yinz_config::cli_assets::restore_themes(
                    &mut config,
                    client.themes.as_deref(),
                    &assets,
                    search,
                )
                .context("restore client themes")?;
                saved.push((client.id, config, client.mode));
            }
            let mut state = state
                .write()
                .to_anyhow()
                .context("record restored update clients")?;
            anyhow::ensure!(
                state
                    .update_startup_assets
                    .as_ref()
                    .is_some_and(targets_this_update),
                "client restoration belongs to a different update target"
            );
            for (client, configuration, mode) in saved {
                state
                    .pending_update_clients
                    .insert((request.operation.clone(), client), (configuration, mode));
            }
            Ok(serde_json::Value::Null)
        },
        Command::RenameSession { name } => {
            yinz_bus::migration::rename_session(
                &senders,
                &request.operation,
                name.clone().into(),
                client,
                Duration::from_secs(30),
                // Together with the last try, less than the 180 seconds that the coordinator
                // waits for this reply.
                Duration::from_secs(120),
            )?;
            Ok(serde_json::Value::Null)
        },
        Command::Notify { text } => {
            anyhow::ensure!(text.len() <= 8192, "update notification is too large");
            senders
                .send_to_screen(ScreenInstruction::Notify(text.clone(), None, None, None))
                .context("show update progress")?;
            Ok(serde_json::Value::Null)
        },
        Command::LegacyReconnect { client, target } => {
            let client = senders
                .session
                .resolve_client(*client)
                .context("update participant has disconnected")?;
            senders
                .send_to_server(ServerInstruction::SwitchSession(
                    target.clone(),
                    client,
                    None,
                ))
                .context("reconnect legacy client")?;
            Ok(serde_json::Value::Null)
        },
        Command::Client { client, request } => {
            let client = senders
                .session
                .resolve_client(*client)
                .context(update_client::DISCONNECTED_CLIENT)?;
            let (reply, receive) = mpsc::channel();
            senders
                .send_to_server(ServerInstruction::UpdateRequest {
                    client,
                    request: request.clone(),
                    reply,
                })
                .context("route participant request")?;
            let result = receive
                .recv_timeout(Duration::from_secs(30))
                .context(update_client::CLIENT_TIMED_OUT)?
                .map_err(anyhow::Error::msg)?;
            serde_json::to_value(result).context("encode participant reply")
        },
        Command::NativeGrant { client: original } => {
            // Runs on the requesting socket's router thread, never the server loop, which
            // issues the grant and answers through the channel.
            native_attachment::initialized(&request.operation, state, data)?;
            let (reply, issued) = channels::bounded(1);
            senders
                .send_to_server(ServerInstruction::NativeUpdate(
                    yinz_bus::native_update::Request::Issue {
                        operation: request.operation.clone(),
                        source: *original,
                        reply,
                    },
                ))
                .context("request a native destination grant")?;
            let grant = issued
                .recv_timeout(native_attachment::ISSUE_TIMEOUT + Duration::from_secs(2))
                .context("native grant request timed out")?
                .map_err(anyhow::Error::msg)
                .context("issue a native destination grant")?;
            serde_json::to_value(grant).context("encode native destination grant")
        },
        Command::DisconnectUpdateClient { client } => {
            let client = senders
                .session
                .resolve_client(*client)
                .context("update participant has disconnected")?;
            senders
                .send_to_server(ServerInstruction::DetachSession(vec![client], None))
                .context("disconnect client without update support")?;
            Ok(serde_json::Value::Null)
        },
        Command::PrepareUpdate => {
            remember_control_socket(&senders, state, data)
                .context("remember preparing update endpoint")?;
            let value = yinz_bus::migration::prepare_update(
                &senders,
                &request.operation,
                client,
                Duration::from_secs(60),
            )?;
            if let MigrationPreparation::Waiting(work) = &value
                && work.contains(&PreparationWork::PluginLoad)
            {
                // Only for people to read: the preparation goes on without them.
                match yinz_bus::migration::loading_plugins(&senders, Duration::from_secs(60)) {
                    Ok(plugins) => *loading_plugins = plugins,
                    Err(error) => {
                        log::warn!("cannot name the plugins an update waits for: {error:#}")
                    },
                }
            }
            serde_json::to_value(value).context("encode session preparation progress")
        },
        Command::PrepareMigration => {
            let value = yinz_bus::migration::prepare_session(
                &senders,
                &request.operation,
                client,
                Duration::from_secs(60),
            )?;
            serde_json::to_value(value).context("encode session migration inventory")
        },
        Command::ReleaseMigration {
            snapshot,
            forward_agent_reports,
            destination_pane_metadata,
            destination_app_panes,
        } => {
            remember_control_socket(&senders, state, data)
                .context("remember update control endpoint")?;
            let value = yinz_bus::migration::release_session(
                &senders,
                &request.operation,
                snapshot,
                client,
                *forward_agent_reports,
                *destination_pane_metadata,
                *destination_app_panes,
                Duration::from_secs(120),
            )?;
            // The complete terminal state stays in the private durable snapshot;
            // echoing it here would reintroduce the IPC frame limit we avoided.
            // `agent_reports` confirms that this source carries lifecycle tracking and
            // will hand over its agent reports; an older source omits it.
            Ok(
                serde_json::json!({"format":value.format,"operation":value.operation,"phase":value.phase,"inventory":value.inventory,"agent_reports":*forward_agent_reports}),
            )
        },
        Command::AdoptMigration { snapshot } => {
            let value = yinz_bus::migration::adopt_session(
                &senders,
                &request.operation,
                snapshot,
                client,
                Duration::from_secs(120),
            )?;
            serde_json::to_value(value).context("encode session adoption result")
        },
        Command::AbortMigration => {
            yinz_bus::migration::abort_session(
                &senders,
                &request.operation,
                Duration::from_secs(60),
            )?;
            Ok(serde_json::Value::Null)
        },
        Command::FinishMigration => {
            yinz_bus::migration::finish_session(
                &senders,
                &request.operation,
                Duration::from_secs(90),
            )?;
            Ok(serde_json::Value::Null)
        },
        Command::TakeAgentReports => {
            let reports = yinz_bus::migration::take_agent_reports(
                &senders,
                &request.operation,
                Duration::from_secs(30),
            )
            .context("take released agent reports")?;
            serde_json::to_value(reports).context("encode released agent reports")
        },
        Command::ReplayAgentReports { reports } => {
            yinz_bus::migration::replay_agent_reports(
                &senders,
                &request.operation,
                reports.clone(),
                Duration::from_secs(30),
            )
            .context("replay the source's agent reports")?;
            Ok(serde_json::Value::Null)
        },
        Command::Identity
        | Command::Inventory
        | Command::Start
        | Command::StartPrerelease
        | Command::StartSource => {
            unreachable!()
        },
        Command::Status => {
            let inventory = inventory(state, data, client)?;
            let data_dir = match inventory.assets.data_dir {
                Some(data_dir) => data_dir,
                None => session_paths(data)?.data_dir().to_path_buf(),
            };
            let directory = data_dir.join("updates").join(&request.operation);
            yinz_runtime::session_update::read_journal(&directory)
        },
    }
}

fn coordinator_lock(record: &std::path::Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(record.with_extension("lock"))
        .context("open update coordinator lock")
}

/// How long a request to update waits for the end of an update whose session died.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

/// An update whose session died before anything was staged would restrict the next one to its own
/// kind, and only a coordinator can prove that nothing of it is left. The caller holds the launch
/// lock, and decides by what is recorded afterwards.
///
/// `Err` says why such an update cannot end yet, usually because its build still runs. No request
/// can go on then: one of its kind would join an update that does nothing, and one of another would
/// be told to cancel what no command can.
fn settle_abandoned(
    executable: &std::path::Path,
    data_dir: &std::path::Path,
    socket: &std::path::Path,
) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let unsettled = || -> Result<Option<String>> {
        Ok(yinz_runtime::session_update::read_active(data_dir, socket)?
            // This server is alive to say that its own update is not abandoned.
            .filter(|active| {
                active["phase"] == "Discover"
                    && active["source"]["server_instance"] != identity().server_instance.as_str()
            })
            .and_then(|active| active["operation"].as_str().map(str::to_owned)))
    };
    let Some(operation) = unsettled()? else {
        return Ok(());
    };
    let record = yinz_runtime::session_update::record(data_dir, socket)?;
    let coordinated = || -> Result<bool> {
        match coordinator_lock(&record)?.try_lock() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(error)) => {
                Err(error).context("inspect update coordinator lock")
            },
        }
    };
    if coordinated()? {
        return Ok(());
    }
    let mut child = std::process::Command::new(executable)
        .arg(session_update::COORDINATOR_ARG)
        .arg(socket)
        .arg(data_dir)
        .arg(&operation)
        .arg(session_update::SETTLE_ARG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .context("settle an abandoned session update")?;
    let deadline = Instant::now() + SETTLE_TIMEOUT;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .context("inspect the end of an abandoned session update")?
        {
            break status;
        }
        // It tidies up after it has ended the update, which nobody needs to wait for.
        let ended = unsettled()?.as_ref() != Some(&operation);
        if (ended && !coordinated()?) || Instant::now() >= deadline {
            thread::Builder::new()
                .name("update-settle-wait".into())
                .spawn(move || {
                    child
                        .wait()
                        .context("reap a settled update coordinator")
                        .non_fatal();
                })
                .context("watch the end of an abandoned session update")?;
            anyhow::ensure!(
                ended,
                "still checking whether anything is left of update {operation}, whose session has \
                 died; try again in a moment"
            );
            return Ok(());
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    // Another coordinator can have taken the update over meanwhile.
    if status.success() || unsettled()?.as_ref() != Some(&operation) || coordinated()? {
        return Ok(());
    }
    // It has exited, and says little enough for the pipe to have held it.
    let mut reason = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        std::io::Read::read_to_string(&mut stderr, &mut reason)
            .context("read why an abandoned session update has not ended")?;
    }
    let reason = reason.trim();
    let reason = reason.strip_prefix("Error: ").unwrap_or(reason);
    if reason.is_empty() {
        return Err(anyhow!(
            "update {operation}, whose session has died, could not be ended: {status}"
        ));
    }
    Err(anyhow!("{reason}"))
}

fn start(
    request: &session_update::Request,
    client: ClientId,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<serde_json::Value> {
    use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
    let inventory = inventory(state, data, client)?;
    let data_dir = inventory
        .assets
        .data_dir
        .clone()
        .map(Ok)
        .unwrap_or_else(|| session_paths(data).map(|paths| paths.data_dir().to_path_buf()))?;
    let socket = control_socket(&inventory.session, &data_dir, state, data)?;
    yinz_runtime::shared::ensure_secure_dir(&data_dir.join("updates"))
        .context("secure session update directory")?;
    let record = yinz_runtime::session_update::record(&data_dir, &socket)?;
    let launch = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(record.with_extension("launch"))
        .context("open update launch lock")?;
    match launch.try_lock() {
        Ok(()) => {},
        Err(std::fs::TryLockError::WouldBlock) => {
            let active = yinz_runtime::session_update::read_active(&data_dir, &socket)?
                .filter(|active| !matches!(active["phase"].as_str(), Some("Complete" | "Failed")))
                .context("an update is starting; retry after its channel is recorded")?;
            check_start_mode(&active, request)?;
            return Ok(active);
        },
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(error).context("lock update coordinator startup")
        },
    }
    settle_abandoned(&inventory.executable, &data_dir, &socket)?;
    let active = yinz_runtime::session_update::read_active(&data_dir, &socket)?;
    let mut operation = request.operation.clone();
    let (source_build, channel) = requested_mode(&request.command);
    if let Some(active) = active {
        let phase = active["phase"]
            .as_str()
            .context("update journal has no phase")?;
        if !matches!(phase, "Complete" | "Failed") {
            check_start_mode(&active, request)?;
            operation = active["operation"]
                .as_str()
                .context("update journal has no operation")?
                .to_owned();
            let running = coordinator_lock(&record)?;
            match running.try_lock() {
                Ok(()) => {},
                Err(std::fs::TryLockError::WouldBlock) => return Ok(active),
                Err(std::fs::TryLockError::Error(error)) => {
                    return Err(error).context("inspect update coordinator lock")
                },
            }
        }
    }
    let mut launch_command = std::process::Command::new(&inventory.executable);
    launch_command
        .arg(session_update::COORDINATOR_ARG)
        .arg(&socket)
        .arg(&data_dir)
        .arg(&operation);
    if source_build {
        launch_command.arg("--source-build");
    } else if channel == session_update::ReleaseChannel::Prerelease {
        launch_command.arg("--prerelease");
    }
    let mut child = launch_command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .context("launch independent session update coordinator")?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let result = loop {
        if let Some(active) = yinz_runtime::session_update::read_active(&data_dir, &socket)?
            && active["operation"].as_str() == Some(operation.as_str())
        {
            break Ok(active);
        }
        if let Some(status) = child
            .try_wait()
            .context("inspect update coordinator startup")?
        {
            break Err(anyhow!(
                "update coordinator exited before creating its journal: {status}"
            ));
        }
        if Instant::now() >= deadline {
            break Err(anyhow!(
                "update coordinator has not published its journal yet; check session notifications"
            ));
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    if result.is_ok() {
        state
            .write()
            .to_anyhow()
            .context("remember started update endpoint")?
            .update_control_socket = Some(socket.clone());
    }
    let senders = with_session(data, |session| session.senders.clone())?;
    thread::Builder::new()
        .name("update-coordinator-wait".into())
        .spawn(move || {
            child.wait().context("reap update coordinator").non_fatal();
            if let Some(senders) = senders {
                reopen_abandoned_session(&senders, &socket, &data_dir, &operation)
                    .context("reopen the session after its update coordinator exited")
                    .non_fatal();
            }
        })
        .context("watch update coordinator")?;
    result
}

/// A coordinator reopens the session itself when its update fails. One that was killed or crashed
/// cannot, so take back a pause that no transfer followed. From the Transfer phase on, terminals
/// or installations may have changed, and only recovery can decide what to do with them.
fn reopen_abandoned_session(
    senders: &ThreadSenders,
    socket: &std::path::Path,
    data_dir: &std::path::Path,
    operation: &str,
) -> Result<()> {
    let journal =
        yinz_runtime::session_update::read_journal(&data_dir.join("updates").join(operation))?;
    if !matches!(journal["phase"].as_str(), Some("Prepare" | "Quiesce")) {
        return Ok(());
    }
    // Recovery finds the update under the name that the session had when it started.
    let name = socket
        .file_name()
        .context("update control endpoint has no name")?
        .to_string_lossy();
    yinz_bus::migration::abort_session(senders, operation, Duration::from_secs(60))?;
    senders
        .send_to_screen(ScreenInstruction::Notify(
            format!(
                "The Yinz update stopped unexpectedly before it changed this session. Run \
                 `yinz update --recover --session {name}` to discard what it staged."
            ),
            None,
            None,
            None,
        ))
        .context("report the abandoned update")
}

fn requested_mode(command: &session_update::Command) -> (bool, session_update::ReleaseChannel) {
    (
        matches!(command, session_update::Command::StartSource),
        if matches!(command, session_update::Command::StartPrerelease) {
            session_update::ReleaseChannel::Prerelease
        } else {
            session_update::ReleaseChannel::Stable
        },
    )
}

fn recorded_mode(active: &serde_json::Value) -> Result<(bool, session_update::ReleaseChannel)> {
    Ok((
        active["source_build"] == true,
        serde_json::from_value(
            active
                .get("channel")
                .cloned()
                .unwrap_or(serde_json::json!("Stable")),
        )
        .context("decode active update channel")?,
    ))
}

fn check_start_mode(active: &serde_json::Value, request: &session_update::Request) -> Result<()> {
    let (source_build, channel) = recorded_mode(active)?;
    let (requested_source, requested_channel) = requested_mode(&request.command);
    yinz_runtime::session_update::ensure_matching_mode(
        source_build,
        channel,
        requested_source,
        requested_channel,
    )
}

/// Keeps naming the endpoint that keys the update once the session is paused and renamed.
fn remember_control_socket(
    senders: &ThreadSenders,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    let data_dir = state
        .read()
        .to_anyhow()
        .context("read update data directory")?
        .update_startup_assets
        .as_ref()
        .and_then(|assets| assets.data_dir.clone());
    let data_dir = match data_dir {
        Some(data_dir) => data_dir,
        None => senders.context()?.paths.data_dir().to_path_buf(),
    };
    let socket = control_socket(senders.session.current().as_str(), &data_dir, state, data)?;
    state
        .write()
        .to_anyhow()
        .context("record update control endpoint")?
        .update_control_socket = Some(socket);
    Ok(())
}

/// The endpoint that keys this session's update journal. It is the session's own, except while
/// an update that this server knows about is unfinished: the session can be renamed while the
/// update is staged, and a retired source still serves its attached clients under a temporary
/// name. Neither may create a second operation or hide the journal.
fn control_socket(
    session: &str,
    data_dir: &std::path::Path,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<PathBuf> {
    let quiesced = data
        .read()
        .to_anyhow()
        .context("inspect update action gate")?
        .as_ref()
        .is_some_and(|session| {
            session
                .senders
                .session_update_quiesced
                .load(std::sync::atomic::Ordering::Acquire)
        });
    let recorded = state
        .read()
        .to_anyhow()
        .context("read update control endpoint")?
        .update_control_socket
        .clone();
    if let Some(socket) = recorded
        && (quiesced
            || yinz_runtime::session_update::read_active(data_dir, &socket)
                .ok()
                .flatten()
                .is_some_and(|active| {
                    !matches!(active["phase"].as_str(), Some("Complete" | "Failed"))
                }))
    {
        return Ok(socket);
    }
    // A replacement did not start the update that it finishes, so only the journal tells it
    // whether the session had another name then.
    yinz_runtime::session_update::recorded_socket(
        data_dir,
        &session_paths(data)?.socket_dir().join(session),
    )
}

fn source_build_status(active: &serde_json::Value, data_dir: &std::path::Path) -> Result<String> {
    if active["source_build"] != true {
        let channel: session_update::ReleaseChannel = serde_json::from_value(
            active
                .get("channel")
                .cloned()
                .unwrap_or(serde_json::json!("Stable")),
        )
        .context("decode update release channel")?;
        return Ok(format!(
            ". Channel: {}; version: {}",
            channel.label(),
            active["release"]["tag_name"].as_str().unwrap_or("pending")
        ));
    }
    let operation = active["operation"]
        .as_str()
        .context("update journal has no operation")?;
    uuid::Uuid::parse_str(operation).context("invalid source update operation")?;
    let path = data_dir
        .join("updates")
        .join(operation)
        .join("source/build.json");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(". Source: waiting to pin local main".into());
        },
        Err(error) => return Err(error).context("read source build status"),
    };
    let build: serde_json::Value =
        serde_json::from_slice(&bytes).context("decode source build status")?;
    let targets = build["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!(
        ". {} {}; targets: {}; build log: {}",
        if active["phase"] == "Discover" {
            "Building local main"
        } else {
            "Local main"
        },
        build["commit"].as_str().unwrap_or("unknown"),
        if targets.is_empty() {
            "pending"
        } else {
            &targets
        },
        build["log"].as_str().unwrap_or("unavailable")
    ))
}

pub(crate) fn active_status(
    client: ClientId,
    state: &Arc<RwLock<SessionState>>,
    data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<String> {
    let inventory = inventory(state, data, client)?;
    let data_dir = inventory
        .assets
        .data_dir
        .map(Ok)
        .unwrap_or_else(|| session_paths(data).map(|paths| paths.data_dir().to_path_buf()))?;
    let socket = control_socket(&inventory.session, &data_dir, state, data)?;
    let Some((_, active)) = yinz_runtime::session_update::latest_update(&data_dir, &socket)? else {
        return Ok("No Yinz update has been started for this session".into());
    };
    let operation = active["operation"]
        .as_str()
        .context("update journal has no operation")?;
    let attempted = active["restart_attempted"].as_array();
    let pending = active["restart_required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|id| attempted.is_some_and(|attempted| attempted.contains(id)))
        .filter_map(serde_json::Value::as_u64)
        .map(|id| id.to_string())
        .collect::<Vec<_>>();
    Ok(format!(
        "Yinz update {}: {}{}{}{}",
        operation,
        active["phase"].as_str().unwrap_or("unknown"),
        source_build_status(&active, &data_dir)?,
        active["errors"]
            .as_array()
            .and_then(|errors| errors.last())
            .and_then(serde_json::Value::as_str)
            .map(|error| format!(" — {error}"))
            .unwrap_or_default(),
        if pending.is_empty() {
            String::new()
        } else {
            format!(
                ". Original client IDs awaiting explicit retry: {}",
                pending.join(", ")
            )
        }
    ))
}

/// Decide which session this server runs, and name it in the assets that a later update carries.
///
/// A replacement, and a source recreated by a rollback, continue the session they take over.
/// Every other server runs a new session, whatever its client sent.
pub(crate) fn settle_incarnation(
    session: &yinz_runtime::envs::SessionState,
    assets: &mut CliAssets,
) {
    if assets.update_target.is_some() {
        let carried = assets.update_incarnation.take();
        session.adopt_incarnation(carried.unwrap_or_else(|| {
            // The source is older than incarnations, so its rows are under its name.
            yinz_types::data::SessionIncarnation {
                legacy_session: assets.update_source_session.clone(),
                ..session.incarnation()
            }
        }));
    }
    assets.update_incarnation = Some(session.incarnation());
}

#[cfg(test)]
#[path = "unit/update_identity.rs"]
mod identity_tests;

/// Restore the source session's effective configuration, including runtime runner overrides.
pub(crate) fn restore_configuration(
    cli_assets: &CliAssets,
    search: &yinz_runtime::ConfigSearch,
) -> Result<Config> {
    let text = cli_assets
        .update_configuration
        .as_ref()
        .context("replacement server is missing its effective configuration")?;
    // The source parsed this text against its session's layout dir;
    // layouts its actions name must resolve there again.
    let layout_dir =
        yinz_config::config::session_layout_dir(cli_assets.config_dir.as_deref(), search);
    let mut config = Config::from_kdl_in(text, None, layout_dir.as_deref())
        .map_err(|error| anyhow!("{error}"))
        .context("restore replacement configuration")?;
    yinz_config::cli_assets::restore_themes(
        &mut config,
        cli_assets.update_themes.as_deref(),
        cli_assets,
        search,
    )
    .context("restore replacement themes")?;
    Ok(config)
}

/// Restore templates from the source generation, independent of files that may have changed.
pub(crate) fn replacement_layout(
    assets: &yinz_types::input::cli_assets::CliAssets,
) -> Result<yinz_types::input::layout::Layout> {
    let saved: MigrationLayout = serde_json::from_str(
        assets
            .update_layout
            .as_deref()
            .context("replacement server is missing its effective layout")?,
    )
    .context("restore replacement layout")?;
    Ok(saved.restore())
}

#[cfg(test)]
#[path = "unit/update_layout.rs"]
mod layout_tests;

// JSON object keys cannot represent LayoutConstraint's data-bearing variants.
// Keep constrained swap layouts as entry sequences in this private migration format.
type MigrationSwap<T> = Vec<(
    Vec<(yinz_types::input::layout::LayoutConstraint, T)>,
    Option<String>,
)>;

#[derive(serde::Serialize, serde::Deserialize)]
struct MigrationLayout {
    layout: yinz_types::input::layout::Layout,
    tiled: MigrationSwap<yinz_types::input::layout::TiledPaneLayout>,
    floating: MigrationSwap<Vec<yinz_types::input::layout::FloatingPaneLayout>>,
}

impl From<yinz_types::input::layout::Layout> for MigrationLayout {
    fn from(mut layout: yinz_types::input::layout::Layout) -> Self {
        let tiled = std::mem::take(&mut layout.swap_tiled_layouts)
            .into_iter()
            .map(|(entries, name)| (entries.into_iter().collect(), name))
            .collect();
        let floating = std::mem::take(&mut layout.swap_floating_layouts)
            .into_iter()
            .map(|(entries, name)| (entries.into_iter().collect(), name))
            .collect();
        Self {
            layout,
            tiled,
            floating,
        }
    }
}

impl MigrationLayout {
    fn restore(mut self) -> yinz_types::input::layout::Layout {
        self.layout.swap_tiled_layouts = self
            .tiled
            .into_iter()
            .map(|(entries, name)| (entries.into_iter().collect(), name))
            .collect();
        self.layout.swap_floating_layouts = self
            .floating
            .into_iter()
            .map(|(entries, name)| (entries.into_iter().collect(), name))
            .collect();
        self.layout
    }
}

#[cfg(test)]
#[path = "unit/source_update_status.rs"]
mod source_update_status_tests;

#[cfg(test)]
#[path = "unit/update_restore_clients.rs"]
mod restore_clients_tests;

#[cfg(test)]
#[path = "unit/update_coordinator_exit.rs"]
mod coordinator_exit_tests;
