use super::*;
use std::time::Instant;
use yinz_ipc::session_ownership::SessionOwnership;
use yinz_runtime::logging::startup_stage;
use yinz_runtime::session_checkpoint::NamedStartup;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::internal_ids::{SessionName, TabNumber};
use yinz_types::pane_size::Size;

pub(super) struct ServerLoop {
    paths: Arc<RuntimePaths>,
    observer: Option<RestoredAgentObserver>,
    named: Option<NamedStartup>,
    os_input: Box<dyn ServerOsApi>,
    session_identity: envs::SessionState,
    startup_session_name: SessionName,
    ownership: Arc<SessionOwnership>,
    session_checkpoint: Arc<background_jobs::SessionCheckpointWriter>,
    recovery_run: Option<String>,
    ended_run_note: Option<thread::JoinHandle<()>>,

    shutdown: Shutdown,
    to_server: SenderWithContext<ServerInstruction>,
    server_receiver: channels::Receiver<(ServerInstruction, ErrorContext)>,
    // Keep the priority queue connected even when no panic hook is installed.
    _to_panic: SenderWithContext<ServerInstruction>,
    panic_receiver: channels::Receiver<(ServerInstruction, ErrorContext)>,
    provisional_receiver: channels::Receiver<()>,
    provisional: update::native_attachment::Attachments,
    draining: HashMap<ClientId, u64>,

    session_state: Arc<RwLock<SessionState>>,
    session_data: Arc<RwLock<Option<SessionMetaData>>>,
    starting_session: Option<SessionMetaData>,
    first_client_deadline: Instant,
    first_opening_client: Option<(ClientId, Size)>,
    startup_traces_waiting_for_first_render: HashMap<ClientId, Instant>,

    // Setting a reason stops dispatch and records why the session ended in the log.
    exit_reason: Option<&'static str>,
    kill_session: bool,
    kill_completion_clients: Vec<ClientId>,
    kill_progress_clients: Vec<ClientId>,
}

impl ServerLoop {
    pub(super) fn start(
        paths: Arc<RuntimePaths>,
        observer: Option<RestoredAgentObserver>,
        mut os_input: Box<dyn ServerOsApi>,
        socket_path: PathBuf,
        install_panic_hook: bool,
        named: Option<NamedStartup>,
        #[cfg(test)] test_server: Option<channels::Sender<TestServerView>>,
    ) -> Result<Option<Self>> {
        let session_identity = envs::SessionState::new(
            socket_path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
                .into(),
        );
        os_input.set_session_state(session_identity.clone());
        // Here rather than in `start_server`, so every way in - daemonized or not - says it once,
        // and a debug install, whose own code runs unoptimized, is one grep away when a session
        // feels wrong.
        log::info!(
            "Starting Yinz server {} ({} build)",
            yinz_runtime::consts::VERSION,
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        );
        log::info!(
            "startup trace: server ppid={} socket={socket_path:?}",
            nix::unistd::getppid()
        );

        let Some(ownership) = startup_stage("server.session_ownership", || {
            SessionOwnership::acquire_for_startup(&socket_path)
        })
        .context("acquire server session ownership")?
        else {
            return Ok(None);
        };
        let ownership = Arc::new(ownership);
        let session_checkpoint = Arc::new(background_jobs::SessionCheckpointWriter::new(
            paths.session_info_dir().to_path_buf(),
        ));
        let startup_session_name = session_identity.current();
        let listener = startup_stage("server.bind_socket", || {
            ownership.bind_for_startup(named.is_some())
        })
        .context("start session listener")?;
        // Keep the socket from being aged out of XDG_RUNTIME_DIR.
        yinz_runtime::shared::set_permissions(&socket_path, 0o1700)
            .context("set session socket permissions")
            .non_fatal();

        let shutdown = Shutdown::default();
        let (to_server, server_receiver): ChannelWithContext<ServerInstruction> =
            channels::bounded(50);
        #[cfg(test)]
        let inbox = to_server.clone();
        let to_server = shutdown.sender(to_server);
        // A panic hook may still hold a session lock. Its report must not wait for the main loop.
        let (to_panic, panic_receiver): ChannelWithContext<ServerInstruction> =
            channels::unbounded();
        let to_panic = shutdown.sender(to_panic);
        let session_data: Arc<RwLock<Option<SessionMetaData>>> = Arc::new(RwLock::new(None));
        let (provisional_wake, provisional_receiver) = channels::bounded(1);
        let provisional = update::native_attachment::Attachments::new(provisional_wake.clone());
        let session_state = Arc::new(RwLock::new(SessionState {
            attachments: session_identity.clone(),
            provisional_wake: Some(provisional_wake),
            ..SessionState::new()
        }));

        if install_panic_hook {
            install_server_panic_hook(to_panic.clone(), paths.log_file().to_path_buf());
        }

        thread::Builder::new()
            .name("server_listener".to_string())
            .spawn({
                let os_input = os_input.clone();
                let session_data = session_data.clone();
                let session_state = session_state.clone();
                let to_server = to_server.clone();
                move || listen(listener, os_input, session_data, session_state, to_server)
            })
            .context("start server listener thread")?;

        #[cfg(test)]
        if let Some(test_server) = test_server {
            let _ = test_server.try_send(TestServerView {
                server: to_server.clone(),
                inbox,
                native_observer: provisional.observe.clone(),
                owners: session_identity.clone(),
                session: session_data.clone(),
            });
        }

        // Until a first client has initialised the session, the wait is bounded by
        // this one deadline. The client that spawned this server gives up on it
        // after `CONNECT_TO_SERVER_TIMEOUT` (30s) and exits with no way to kill
        // what it started; a server left like that would sit forever with a bound
        // socket and no session state. A fixed deadline rather than a per-message
        // timeout, so that probes from `yinz ls` — which arrive here too, and
        // are answered without a session — cannot keep an orphan alive by turning
        // up every so often. Once there is a session the loop waits without a
        // deadline as before: a detached session is meant to outlive its clients.
        let first_client_deadline = Instant::now() + FIRST_CLIENT_TIMEOUT;
        log::info!(
            "startup trace: server listening socket={socket_path:?}; waiting for first client"
        );
        Ok(Some(Self {
            paths,
            observer,
            named,
            os_input,
            session_identity,
            startup_session_name,
            ownership,
            session_checkpoint,
            recovery_run: None,
            ended_run_note: None,
            shutdown,
            to_server,
            server_receiver,
            _to_panic: to_panic,
            panic_receiver,
            provisional_receiver,
            provisional,
            draining: HashMap::new(),
            session_state,
            session_data,
            starting_session: None,
            first_client_deadline,
            first_opening_client: None,
            startup_traces_waiting_for_first_render: HashMap::new(),
            exit_reason: None,
            kill_session: false,
            kill_completion_clients: Vec::new(),
            kill_progress_clients: Vec::new(),
        }))
    }

    pub(super) fn run(&mut self) -> Result<()> {
        while self.exit_reason.is_none() {
            flush_pending_mouse_updates(
                &mut self.os_input,
                &self.session_state,
                &self.session_data,
            )
            .context("flush pending client updates")?;
            if self
                .provisional
                .deadline()
                .is_some_and(|deadline| deadline <= Instant::now())
            {
                self.provisional.maintain(
                    &self.ownership,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                )?;
            }
            let mut pending = channels::Select::new_biased();
            let panic_index = pending.recv(&self.panic_receiver);
            let provisional_index = pending.recv(&self.provisional_receiver);
            pending.recv(&self.server_receiver);
            let drain_deadline =
                native_drain_deadline(&mut self.draining, &*self.os_input, Instant::now())
                    .into_iter()
                    .chain(self.provisional.deadline())
                    .min();
            let selected = if self
                .session_data
                .read()
                .to_anyhow()
                .context("access server session state")?
                .is_none()
            {
                match pending.select_deadline(self.first_client_deadline) {
                    Ok(selected) => selected,
                    Err(_) => {
                        self.exit_reason = Some("no client attached within the startup timeout");
                        break;
                    },
                }
            } else if let Some(deadline) = drain_deadline {
                match pending.select_deadline(deadline) {
                    Ok(selected) => selected,
                    Err(_) => continue,
                }
            } else {
                pending.select()
            };
            if selected.index() == provisional_index {
                let _ = selected.recv(&self.provisional_receiver);
                self.provisional.maintain(
                    &self.ownership,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                )?;
                continue;
            }
            let recv = if selected.index() == panic_index {
                selected.recv(&self.panic_receiver)
            } else {
                selected.recv(&self.server_receiver)
            };
            let (instruction, err_ctx) = recv.context("receive server instruction")?;
            if let Some(instruction) = self.admit(instruction, err_ctx)? {
                self.dispatch(instruction)?;
            }
        }
        Ok(())
    }

    fn admit(
        &mut self,
        instruction: ServerInstruction,
        mut err_ctx: ErrorContext,
    ) -> Result<Option<ServerInstruction>> {
        let instruction = match instruction {
            // A ticketed FirstClientConnected stays itself so promotion refuses it.
            ServerInstruction::FirstClientConnected(assets, client_id)
                if assets.native_promotion.is_none()
                    && self
                        .session_data
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .is_some() =>
            {
                ServerInstruction::AttachClient(assets, None, None, client_id)
            },
            instruction => instruction,
        };
        yinz_runtime::errors::add_call(&mut err_ctx, ContextType::IPCServer((&instruction).into()));
        if let ServerInstruction::FirstClientConnected(_, client)
        | ServerInstruction::AttachClient(_, _, _, client)
        | ServerInstruction::AttachWatcherClient(client, _)
        | ServerInstruction::SwitchSession(_, client, _)
        | ServerInstruction::DisconnectConfirmedClients(client, ..)
        | ServerInstruction::DisconnectAllClientsExcept(client)
        | ServerInstruction::OpeningLayoutFailed {
            client_id: client, ..
        } = &instruction
            && !self.session_identity.owns_attachment(*client)
        {
            return Ok(None);
        }
        match &instruction {
            ServerInstruction::AttachClient(_, _, _, client_id) => log::info!(
                "attach trace: server main loop received AttachClient client_id={client_id}"
            ),
            ServerInstruction::ConnStatus(client_id) => log::info!(
                "attach trace: server main loop received ConnStatus client_id={client_id}"
            ),
            _ => {},
        }
        if let ServerInstruction::AttachClient(_, _, _, client)
        | ServerInstruction::AttachWatcherClient(client, _) = &instruction
            && with_session(&self.session_data, |session| {
                session
                    .senders
                    .session_update_quiesced
                    .load(Ordering::Acquire)
            })?
            .unwrap_or(false)
        {
            let client = *client;
            self.os_input
                .send_to_client(
                    client,
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Error(
                            "Session update is transferring terminals; retry attachment after it finishes".into(),
                        ),
                    },
                )
                .context("refuse attachment during session handoff")
                .non_fatal();
            remove_client!(client, self.os_input, self.session_state, self.session_data);
            return Ok(None);
        }
        if let ServerInstruction::FirstClientConnected(assets, client)
        | ServerInstruction::AttachClient(assets, _, _, client) = &instruction
            && update::unadmitted_native_resume(assets)
        {
            let client = *client;
            self.os_input
                .send_to_client(
                    client,
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Error(
                            "native resume has no authorized destination attachment".into(),
                        ),
                    },
                )
                .context("refuse native resume before attachment dispatch")
                .non_fatal();
            remove_client!(client, self.os_input, self.session_state, self.session_data);
            return Ok(None);
        }
        // A promotion ticket is honored only on an AttachClient that the provisional
        // attempt it acknowledges still authorizes. Restored native state is reachable
        // only through such a ticket once this destination issued a claim for it.
        if let ServerInstruction::FirstClientConnected(assets, client)
        | ServerInstruction::AttachClient(assets, _, _, client) = &instruction
        {
            let mut readiness = None;
            let refusal = match (&instruction, &assets.native_promotion) {
                (ServerInstruction::AttachClient(..), Some(ticket)) => {
                    match self.provisional.promote(
                        ticket,
                        assets.update_resume.as_ref(),
                        &self.ownership,
                        &mut self.os_input,
                        &self.session_state,
                        &self.session_data,
                    ) {
                        Ok(promoted) => {
                            readiness = Some(promoted);
                            None
                        },
                        Err(error) => Some(error),
                    }
                },
                (_, Some(_)) => Some(anyhow!("a promotion ticket requires AttachClient")),
                (_, None) => assets
                    .update_resume
                    .as_ref()
                    .filter(|original| self.provisional.native_original(original))
                    .map(|_| anyhow!("restored native client state requires a promotion ticket")),
            };
            if let Some(error) = refusal {
                let client = *client;
                log::warn!("refusing native promotion for client {client}: {error:#}");
                self.os_input
                    .send_to_client(
                        client,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Error(
                                update::native_attachment::REFUSAL.into(),
                            ),
                        },
                    )
                    .context("refuse native promotion before attachment dispatch")
                    .non_fatal();
                remove_client!(client, self.os_input, self.session_state, self.session_data);
                return Ok(None);
            }
            if let Some(readiness) = readiness {
                self.session_state
                    .write()
                    .to_anyhow()
                    .context("record promoted native readiness")?
                    .native_readiness
                    .insert(*client, readiness);
            }
        }
        // Advertise on the attachment itself: ConnStatus probes use a separate,
        // short-lived socket and cannot negotiate a later connection's capabilities.
        if let ServerInstruction::AttachClient(_, _, _, client_id)
        | ServerInstruction::AttachWatcherClient(client_id, _) = &instruction
        {
            advertise_attachment(
                &*self.os_input,
                *client_id,
                matches!(instruction, ServerInstruction::AttachWatcherClient(..)),
            );
        }
        Ok(Some(instruction))
    }

    fn dispatch(&mut self, instruction: ServerInstruction) -> Result<()> {
        match instruction {
            ServerInstruction::FirstClientConnected(cli_assets, client_id) => {
                self.first_client_connected(cli_assets, client_id)?
            },
            ServerInstruction::AttachClient(
                cli_assets,
                tab_number_to_focus,
                pane_id_to_focus,
                client_id,
            ) => {
                self.attach_client(cli_assets, tab_number_to_focus, pane_id_to_focus, client_id)?
            },
            ServerInstruction::AttachWatcherClient(client_id, terminal_size) => {
                self.attach_watcher_client(client_id, terminal_size)?
            },
            ServerInstruction::UnblockInputThread => {
                // Pane closes and plugin reloads release interactive input only. A CLI
                // must wait for its own route/completion, otherwise it exits before its
                // reply and that reply can reach a newly allocated client with the same id.
                let client_ids = self
                    .session_state
                    .read()
                    .to_anyhow()
                    .context("access server session state")?
                    .interactive_client_ids();
                for client_id in client_ids {
                    send_to_client!(
                        client_id,
                        self.os_input,
                        ServerToClientMsg::UnblockInputThread,
                        self.session_state,
                        self.session_data
                    );
                }
            },
            ServerInstruction::UnblockCliPipeInput(pipe_name) => send_to_cli_pipe(
                pipe_name,
                |pipe_name| ServerToClientMsg::UnblockCliPipeInput { pipe_name },
                &mut self.os_input,
                &self.session_state,
                &self.session_data,
            )?,
            ServerInstruction::CliPipeOutput(pipe_name, output) => send_to_cli_pipe(
                pipe_name,
                |pipe_name| cli_pipe_reply(pipe_name, output),
                &mut self.os_input,
                &self.session_state,
                &self.session_data,
            )?,
            ServerInstruction::CliPipeError(pipe_name, error) => send_to_cli_pipe(
                pipe_name,
                |_| ServerToClientMsg::LogError { lines: vec![error] },
                &mut self.os_input,
                &self.session_state,
                &self.session_data,
            )?,
            ServerInstruction::EventUpdateToClient(client_id, event_type, event_json) => {
                send_to_client!(
                    client_id,
                    self.os_input,
                    ServerToClientMsg::EventUpdate {
                        event_type: event_type.clone(),
                        event_json: event_json.clone(),
                    },
                    self.session_state,
                    self.session_data
                );
            },
            ServerInstruction::ClientExit(client_id, _)
            | ServerInstruction::SignalQuit(client_id)
            | ServerInstruction::ClientAttachFailed(client_id) => {
                self.client_exit(client_id, instruction)?
            },
            ServerInstruction::NativeUpdate(request) => self.native_update(request)?,
            ServerInstruction::RemoveClient(client_id) => self.remove_client(client_id)?,
            ServerInstruction::KillSession
            | ServerInstruction::KillSessionWithCompletion { .. } => {
                self.kill_session(instruction)?
            },
            ServerInstruction::GetDisconnectTargets(client_id, response) => {
                self.get_disconnect_targets(client_id, response)?
            },
            ServerInstruction::DisconnectAllClientsExcept(client_id)
            | ServerInstruction::DisconnectConfirmedClients(client_id, ..) => {
                self.disconnect_clients(client_id, instruction)?
            },
            ServerInstruction::DetachSession(client_ids, completion_tx) => {
                self.detach_session(client_ids, completion_tx)?
            },
            output @ (ServerInstruction::ClipboardUpdate(_)
            | ServerInstruction::DesktopNotification(_)
            | ServerInstruction::OpenUrl(..)
            | ServerInstruction::SetPixelMotion(..)
            | ServerInstruction::RepaintComplete(_)
            | ServerInstruction::Render(Some(_))) => {
                publish_screen_output(
                    output,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                    &mut self.startup_traces_waiting_for_first_render,
                )?;
            },
            ServerInstruction::NativeRenderRequest(client_id, request) => {
                if self
                    .session_state
                    .read()
                    .to_anyhow()?
                    .is_interactive(&client_id)
                {
                    with_session_mut(&self.session_data, |session| {
                        session.observe_native_request(client_id, &request);
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::NativeRenderRequest(
                                client_id, request,
                            ))
                    })?
                    .transpose()?;
                } else {
                    send_to_client!(
                        client_id,
                        self.os_input,
                        ServerToClientMsg::NativeRenderResult(
                            yinz_types::render_negotiation::Decision::Rejected(
                                "native rendering requires an interactive attachment".into()
                            )
                        ),
                        self.session_state,
                        self.session_data
                    );
                }
            },
            ServerInstruction::NativeRenderResult(client_id, decision) => {
                // The screen's answer can arrive after the client has gone.
                if self
                    .session_state
                    .read()
                    .to_anyhow()?
                    .is_interactive(&client_id)
                    && let Some(session) = self.session_data.write().to_anyhow()?.as_mut()
                {
                    session.observe_native_decision(client_id, &decision);
                }
                send_to_client!(
                    client_id,
                    self.os_input,
                    ServerToClientMsg::NativeRenderResult(decision),
                    self.session_state,
                    self.session_data
                );
            },
            ServerInstruction::NativeFrameAck(client_id, seq) => {
                if route_native_ack(client_id, seq, &*self.os_input, &self.session_data)? {
                    // A promoted native window reports readiness by acknowledging
                    // its first rendered frame, as an ANSI successor replies Resumed.
                    let mut state = self
                        .session_state
                        .write()
                        .to_anyhow()
                        .context("record resumed native client")?;
                    if let Some(resumed) = state.pending_native_resumed.remove(&client_id)
                        && state.is_interactive(&client_id)
                    {
                        state.observe_resumed(client_id, resumed);
                    }
                }
            },
            ServerInstruction::StructuredRenderSupport {
                client_id,
                supported,
            } => {
                if !self
                    .session_state
                    .read()
                    .to_anyhow()?
                    .is_interactive(&client_id)
                {
                    return Ok(());
                }
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::SetStructuredRenderSupport {
                            client_id,
                            supported,
                        })
                        .context("set native render capability")
                        .non_fatal();
                })?;
            },
            ServerInstruction::NativeWriterSealed(client) => {
                observe_native_refusal(
                    client,
                    &*self.os_input,
                    &self.session_state,
                    &self.session_data,
                    &mut self.draining,
                )?;
            },
            ServerInstruction::RenderFrames(frames) => {
                for (client, frame) in frames {
                    if let Err(error) = self
                        .os_input
                        .send_to_client(client, ServerToClientMsg::RenderFrame { frame })
                    {
                        if matches!(
                            error.downcast_ref::<YinzError>(),
                            Some(YinzError::NativeOutputSealed { .. })
                        ) {
                            observe_native_refusal(
                                client,
                                &*self.os_input,
                                &self.session_state,
                                &self.session_data,
                                &mut self.draining,
                            )?;
                        } else {
                            log::warn!(
                                "native frame delivery to client {client} failed: {error:#}"
                            );
                            remove_client!(
                                client,
                                self.os_input,
                                self.session_state,
                                self.session_data
                            );
                        }
                    }
                }
            },
            ServerInstruction::Render(None)
            | ServerInstruction::SessionMovedAway
            | ServerInstruction::OpeningLayoutFailed { .. } => self.end_session(instruction)?,
            ServerInstruction::Error(backtrace) => self.server_error(&backtrace),
            ServerInstruction::ConnStatus(client_id) => {
                // A liveness probe from `assert_socket` in `sessions.rs`. It is
                // answered from this loop on purpose: the probe has a receive
                // deadline, so a loop that is parked — joining threads, stuck
                // on a lock — does not answer in time and reads as unresponsive.
                // That is the property callers rely on: a server that answers
                // here can also take an `AttachClient` next.
                let started_at = Instant::now();
                log::info!(
                    "attach trace: server main client_id={client_id} ConnStatus reply queue begin"
                );
                let result = self.os_input.send_to_client(
                    client_id,
                    ServerToClientMsg::Connected {
                        native_render_revision: None,
                        warp_companions: true,
                        warp_held_terminals: true,
                        warp_agent_tracking: true,
                        warp_pane_metadata: true,
                        warp_terminal_state: yinz_types::data::WARP_TERMINAL_STATE_VERSION,
                        signal_quit: true,
                        window_visibility: true,
                        update_protocol: yinz_types::session_update::PROTOCOL_VERSION,
                        server_version: yinz_runtime::consts::VERSION.to_owned(),
                        server_host: yinz_runtime::host_identity::host_display_name(),
                    },
                );
                log::info!(
                    "attach trace: server main client_id={client_id} ConnStatus reply queued after {:?} ({})",
                    started_at.elapsed(),
                    if result.is_ok() { "ok" } else { "error" }
                );
                // The router queues RemoveClient after ConnStatus and owns the removal.
            },
            ServerInstruction::Log(lines_to_log, client_id, completion_tx) => {
                // A timed-out route has already answered its request; a late reply would
                // follow that answer.
                if completion_tx
                    .as_ref()
                    .is_some_and(NotificationEnd::is_cancelled)
                {
                    return Ok(());
                }
                send_to_client!(
                    client_id,
                    self.os_input,
                    ServerToClientMsg::Log {
                        lines: lines_to_log
                    },
                    self.session_state,
                    self.session_data
                );
            },
            ServerInstruction::LogError(lines_to_log, client_id, completion_tx) => {
                // A timed-out route has already answered its request; a late reply would
                // follow that answer.
                if completion_tx
                    .as_ref()
                    .is_some_and(NotificationEnd::is_cancelled)
                {
                    return Ok(());
                }
                send_to_client!(
                    client_id,
                    self.os_input,
                    ServerToClientMsg::LogError {
                        lines: lines_to_log
                    },
                    self.session_state,
                    self.session_data
                );
            },
            ServerInstruction::SessionRequest {
                client,
                request,
                reply,
            } => {
                route_session_request(
                    client,
                    request,
                    reply,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                );
            },
            ServerInstruction::UpdateClientReady {
                client,
                operation,
                source_client,
            } => {
                if self.session_state.read().is_ok_and(|state| {
                    state.is_interactive(&client)
                        && state
                            .update_client_assets
                            .get(&client)
                            .is_some_and(update::update_participant)
                }) {
                    send_to_client!(
                        client,
                        self.os_input,
                        ServerToClientMsg::UpdateRequest(yinz_types::update_client::Request {
                            token: operation.clone(),
                            request: yinz_types::update_client::ClientRequest::Ready {
                                operation,
                                source_client
                            },
                        }),
                        self.session_state,
                        self.session_data
                    );
                }
            },
            ServerInstruction::SessionUpdateStatus(client) => {
                let text = update::active_status(client, &self.session_state, &self.session_data)
                    .unwrap_or_else(|error| format!("Yinz update: {error:#}"));
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                        .non_fatal()
                })?;
            },
            ServerInstruction::StartSessionUpdate(client) => {
                let request = yinz_types::session_update::Request {
                    token: uuid::Uuid::new_v4().to_string(),
                    operation: uuid::Uuid::new_v4().to_string(),
                    command: yinz_types::session_update::Command::Start,
                };
                let result =
                    update::handle(request, client, &self.session_state, &self.session_data);
                let text = match result.result {
                    Ok(status) => format!(
                        "Yinz update: {}",
                        status["phase"].as_str().unwrap_or("starting")
                    ),
                    Err(error) => format!("Yinz update: {error}"),
                };
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                        .non_fatal()
                })?;
            },
            ServerInstruction::StartPrereleaseSessionUpdate(client) => {
                let request = yinz_types::session_update::Request {
                    token: uuid::Uuid::new_v4().to_string(),
                    operation: uuid::Uuid::new_v4().to_string(),
                    command: yinz_types::session_update::Command::StartPrerelease,
                };
                let result =
                    update::handle(request, client, &self.session_state, &self.session_data);
                let text = match result.result {
                    Ok(status) => format!(
                        "Yinz update: {}",
                        status["phase"].as_str().unwrap_or("starting")
                    ),
                    Err(error) => format!("Yinz update: {error}"),
                };
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                        .non_fatal()
                })?;
            },
            ServerInstruction::StartSourceSessionUpdate(client) => {
                let request = yinz_types::session_update::Request {
                    token: uuid::Uuid::new_v4().to_string(),
                    operation: uuid::Uuid::new_v4().to_string(),
                    command: yinz_types::session_update::Command::StartSource,
                };
                let result =
                    update::handle(request, client, &self.session_state, &self.session_data);
                let text = match result.result {
                    Ok(status) => format!(
                        "Yinz update: {}",
                        status["phase"].as_str().unwrap_or("starting")
                    ),
                    Err(error) => format!("Yinz update: {error}"),
                };
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::Notify(text, None, None, None))
                        .non_fatal()
                })?;
            },
            ServerInstruction::UpdateRequest {
                client,
                request,
                reply,
            } => {
                update::route_client_request(
                    client,
                    request,
                    reply,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                );
            },
            ServerInstruction::UpdateReply(client, reply) => {
                let mut state = self
                    .session_state
                    .write()
                    .to_anyhow()
                    .context("route client update reply")?;
                if let Ok(yinz_types::update_client::ClientReply::Resumed {
                    operation,
                    source_client,
                }) = &reply.result
                    && state.is_interactive(&client)
                    && state.update_client_assets.get(&client).is_some_and(|a| {
                        update::update_participant(a)
                            && a.update_resume
                                .as_ref()
                                .is_some_and(|(expected, original)| {
                                    expected == operation && original == source_client
                                })
                    })
                {
                    state.observe_resumed(client, (operation.clone(), *source_client));
                }
                state.update_requests.answer(client, reply);
            },
            ServerInstruction::NativeTransition { client, request } => {
                let transition = request.transition;
                let result = self
                    .provisional
                    .decide(client, &request, &self.session_state);
                if let Err(refusal) = result {
                    log::info!("refusing native {transition:?} for client {client}: {refusal}");
                }
                send_to_client!(
                    client,
                    self.os_input,
                    ServerToClientMsg::NativeTransitionDecision(
                        yinz_types::update_client::NativeTransitionDecision { transition, result }
                    ),
                    self.session_state,
                    self.session_data
                );
            },
            ServerInstruction::SessionReply(client, reply) => {
                self.session_state
                    .write()
                    .to_anyhow()
                    .context("complete session request")?
                    .complete_session_request(client, reply);
            },
            ServerInstruction::SwitchSession(connect_to_session, client_id, mut completion_tx) => {
                let retained = handoff_session_switch(
                    client_id,
                    connect_to_session,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                )?;
                if let Some(completion) = &mut completion_tx {
                    completion.switch_source_retained = retained;
                }
            },
            ServerInstruction::AssociatePipeWithClient { pipe_id, client_id } => {
                self.session_state
                    .write()
                    .to_anyhow()
                    .context("access server session state")?
                    .associate_pipe_with_client(pipe_id, client_id);
            },
            ServerInstruction::ChangeMode(client_id, input_mode, completion) => {
                change_client_mode(
                    client_id,
                    input_mode,
                    completion,
                    &self.session_state,
                    &self.session_data,
                )
                .non_fatal();
            },
            ServerInstruction::SetCommandPaletteOpen(client_id, open) => {
                dispatch_command_palette(
                    client_id,
                    open,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                )?;
            },
            ServerInstruction::ResolveLockedEscape(client_id, token) => {
                let mut guard = self
                    .session_data
                    .write()
                    .to_anyhow()
                    .context("locking escape state")?;
                if let Some(session) = guard.as_mut() {
                    session.resolve_locked_escape(client_id, token).non_fatal();
                }
            },
            ServerInstruction::AppKeysHandled(client_id, number) => {
                with_session(&self.session_data, |session| {
                    session.senders.send_to_screen(ScreenInstruction::AppKeys(
                        client_id,
                        yinz_bus::screen::AppKeysStep::Handled(number),
                    ))
                })?
                .transpose()
                .context("answer the window of an app")?;
            },
            ServerInstruction::ChangeModeForAllClients(input_mode) => {
                with_session_mut(&self.session_data, |session| {
                    session.change_mode_for_all_clients(input_mode)
                })?;
            },
            ServerInstruction::GetConfigurationRevision(reply) => {
                let result =
                    with_session(&self.session_data, SessionMetaData::configuration_revision)?
                        .unwrap_or_else(|| Err("Session is unavailable".into()));
                let _ = reply.send(result);
            },
            ServerInstruction::ConfigurationEditor { edit, theme, reply } => {
                edit_configuration(
                    edit,
                    theme.as_deref(),
                    reply,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                )?;
            },
            ServerInstruction::SavePaletteTheme {
                cancelled,
                client,
                request,
                name,
                permanent,
            } => {
                with_session_mut(&self.session_data, |session| {
                    let result =
                        session.apply_palette_theme(client, request, &name, permanent, &cancelled);
                    if let Err(error) = result {
                        session
                            .senders
                            .send_to_screen(ScreenInstruction::PaletteThemeSaved {
                                client,
                                request,
                                result: Err(error),
                            })
                            .context("replying to theme edit")
                            .non_fatal();
                    }
                })?;
            },
            ServerInstruction::Reconfigure {
                client_id,
                config,
                write_config_to_disk,
            } => {
                match reconfigure_client(
                    client_id,
                    config,
                    write_config_to_disk,
                    &self.session_state,
                    &self.session_data,
                ) {
                    Ok(true) => notify_config_file_updated(
                        &mut self.os_input,
                        &self.session_state,
                        &self.session_data,
                    )?,
                    Ok(false) => {},
                    Err(error) => Err::<(), _>(error).non_fatal(),
                }
            },
            ServerInstruction::ReconfigureAllClients {
                config,
                write_config_to_disk,
                completion,
            } => {
                if reconfigure_all_clients(
                    config,
                    write_config_to_disk,
                    completion,
                    &self.session_state,
                    &self.session_data,
                ) {
                    notify_config_file_updated(
                        &mut self.os_input,
                        &self.session_state,
                        &self.session_data,
                    )?;
                }
            },
            ServerInstruction::ConfigWrittenToDisk { change, reply } => {
                let delivery = configuration::handle_disk_change(&self.session_data, change)?;
                let _ = reply.send(delivery);
                if delivery == yinz_config::config::DiskConfigDelivery::Accepted {
                    notify_config_file_updated(
                        &mut self.os_input,
                        &self.session_state,
                        &self.session_data,
                    )?;
                }
            },
            ServerInstruction::ResetManifestKeybinds(plugin_id) => {
                with_session_mut(&self.session_data, |session| {
                    session.reset_manifest_keybinds(plugin_id);
                })?;
            },
            ServerInstruction::RebindKeys {
                client_id,
                keys_to_rebind,
                keys_to_unbind,
                write_config_to_disk,
                plugin_id,
            } => {
                if let Some(plugin_id) = plugin_id {
                    let mut keybinds = Keybinds::default();
                    for (mode, key, actions) in keys_to_rebind {
                        keybinds.0.entry(mode).or_default().insert(key, actions);
                    }
                    with_session_mut(&self.session_data, |session| {
                        let changes = session
                            .session_configuration
                            .register_plugin_default_keybinds(plugin_id, keybinds);
                        session.propagate_configuration_changes(changes, false);
                    })?;
                    return Ok(());
                }
                rebind_client_keys(
                    client_id,
                    keys_to_rebind,
                    keys_to_unbind,
                    write_config_to_disk,
                    &self.session_state,
                    &self.session_data,
                )
                .non_fatal();
            },
            ServerInstruction::RebindKeysGuarded {
                client_id,
                rebind,
                reply,
            } => {
                // Without an answer the plugin reports the outcome as unknown.
                match rebind_client_keys_guarded(
                    client_id,
                    *rebind,
                    &self.session_state,
                    &self.session_data,
                ) {
                    Ok(outcome) => {
                        let _ = reply.send(outcome);
                    },
                    Err(error) => Err::<(), _>(error)
                        .context("rebinding keys against expected bindings")
                        .non_fatal(),
                }
            },
            ServerInstruction::SetInputLayer {
                generation,
                client_id,
                layer,
                reply,
            } => {
                input_layers::set_input_layer(
                    generation,
                    client_id,
                    layer,
                    reply,
                    &self.session_state,
                    &self.session_data,
                );
            },
            ServerInstruction::TerminalPixelDimensions {
                client_id,
                pixel_dimensions,
            } => {
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::TerminalPixelDimensions(
                            client_id,
                            pixel_dimensions,
                        ))
                        .context("recording the client's pixel geometry")
                        .non_fatal();
                })?;
            },
            ServerInstruction::KittyGraphicsSupport {
                client_id,
                supported,
            } => {
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::SetKittyGraphicsSupport {
                            client_id,
                            supported,
                        })
                        .context("recording the client's kitty graphics support")
                        .non_fatal();
                })?;
            },
            ServerInstruction::WindowVisibility { client_id, visible } => {
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::WindowVisibility(client_id, visible))
                        .context("recording whether the client's window is visible")
                        .non_fatal();
                })?;
            },
            ServerInstruction::KittyKeyboardSupport {
                client_id,
                supported,
            } => {
                if self
                    .session_state
                    .read()
                    .to_anyhow()?
                    .is_interactive(&client_id)
                    && let Some(session) = self.session_data.write().to_anyhow()?.as_mut()
                {
                    session.report_keyboard_support(client_id, supported);
                }
            },
            ServerInstruction::SynchronizedOutputSupport {
                client_id,
                supported,
            } => {
                // Unwrapped like its neighbours would be unsafe here: this one can arrive while
                // the session is being torn down, having come from a client socket rather than
                // from inside the server.
                if let Some(session) = self
                    .session_data
                    .read()
                    .to_anyhow()
                    .context("access server session state")?
                    .as_ref()
                {
                    let _ = session.senders.send_to_screen(
                        ScreenInstruction::SetSynchronizedOutputSupport {
                            client_id,
                            supported,
                        },
                    );
                }
            },
            ServerInstruction::ClearMouseHelpText(client_id) => {
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::ClearMouseHelpText(client_id))
                        .context("clearing the mouse help text")
                        .non_fatal()
                })?;
            },
            ServerInstruction::ClearCommandOutputFlash(pane_id) => {
                with_session(&self.session_data, |session| {
                    session
                        .senders
                        .send_to_screen(ScreenInstruction::ClearCommandOutputFlash(pane_id))
                        .context("clearing a command output flash")
                        .non_fatal()
                })?;
            },
            ServerInstruction::ForwardQueryToHost(token, query_bytes, resolve_async) => {
                // The last-active interactive client's terminal is the best proxy for
                // what the user is looking at; otherwise use the lowest interactive ID.
                let target_client_id = {
                    let mut session = self
                        .session_state
                        .write()
                        .to_anyhow()
                        .context("access server session state")?;
                    let picked = session.pick_forward_target();
                    if let Some(cid) = picked {
                        session.mark_forward_in_flight(token, cid);
                    }
                    picked
                };
                if let Some(client_id) = target_client_id {
                    send_to_client!(
                        client_id,
                        self.os_input,
                        ServerToClientMsg::ForwardQueryToHost {
                            token,
                            query_bytes,
                            resolve_async
                        },
                        self.session_state,
                        self.session_data
                    );
                } else {
                    // No interactive client to ask — synthesize an empty reply
                    // so `Screen`'s in-flight slot releases. Without
                    // this, a detached session (apps still running)
                    // accumulates forwards in `forward_queue` with
                    // no way for them to drain until someone
                    // reattaches.
                    log::warn!(
                        "No interactive client to forward host query (token={}); returning empty reply",
                    token
                );
                    if let Some(session) = self
                        .session_data
                        .read()
                        .to_anyhow()
                        .context("access server session state")?
                        .as_ref()
                    {
                        let _ = session.senders.send_to_screen(
                            ScreenInstruction::ForwardedReplyFromHost {
                                token,
                                reply_bytes: Vec::new(),
                            },
                        );
                    }
                }
            },
            ServerInstruction::KeyPassthroughChanged(
                client_id,
                _old_pane_id,
                new_pane_id,
                should_route,
                entered_from_direction,
                notify_guest,
            ) => {
                change_key_passthrough(
                    client_id,
                    new_pane_id,
                    should_route,
                    entered_from_direction,
                    notify_guest,
                    &self.session_state,
                    &self.session_data,
                )
                .non_fatal();
            },
            ServerInstruction::EmitNestedSessionFrameToClient(client_id, payload_bytes) => {
                send_to_client!(
                    client_id,
                    self.os_input,
                    ServerToClientMsg::EmitNestedSessionFrame { payload_bytes },
                    self.session_state,
                    self.session_data
                );
            },
        }
        Ok(())
    }

    fn first_client_connected(
        &mut self,
        mut cli_assets: CliAssets,
        client_id: ClientId,
    ) -> Result<()> {
        if let Some(operation) = &cli_assets.update_target {
            uuid::Uuid::parse_str(operation).context("invalid update target operation")?;
            let source = cli_assets
                .update_source_session
                .as_ref()
                .context("update target is missing its logical session")?;
            anyhow::ensure!(
                !source.as_str().is_empty() && !source.as_str().contains('/'),
                "invalid logical update session"
            );
            self.session_identity.set(source.clone());
        }
        update::settle_incarnation(&self.session_identity, &mut cli_assets);
        if let Ok(mut state) = self.session_state.write() {
            state.update_startup_assets = Some(cli_assets.clone());
            state
                .update_client_assets
                .insert(client_id, cli_assets.clone());
        }
        let startup_started = Instant::now();
        self.startup_traces_waiting_for_first_render
            .insert(client_id, startup_started);
        log::info!("startup trace: server received FirstClientConnected client_id={client_id}");
        let host_terminal_env = cli_assets.host_terminal_env.clone();
        let timezone = cli_assets.timezone.clone();
        let (over_ssh, over_quic) = opening_client_connection(&cli_assets);
        let supports_session_requests = cli_assets.supports_session_requests;
        let supports_open_url = cli_assets.supports_open_url;
        let supports_pixel_motion = cli_assets.supports_pixel_motion;
        // A replacement server is opened with its source's saved startup assets,
        // which say how the source was created, not who is opening this server.
        let creates_detached = cli_assets.creates_detached && cli_assets.update_target.is_none();
        let (config, layout, allow_bootstrap) =
            match startup_stage("server.config_and_layout", || {
                if let Some(selection) = &self.named {
                    return yinz_config::cli_assets::load_named_startup(&cli_assets, selection)
                        .with_context(|| {
                            format!(
                                "Correct the selected input and retry session {:?}. {}",
                                selection.name,
                                yinz_runtime::session_checkpoint::named_retry(&selection.name)
                            )
                        });
                }
                create_first_run_config_dir(&cli_assets, self.paths.config());
                if cli_assets.update_target.is_some() {
                    let config = update::restore_configuration(&cli_assets, self.paths.config())?;
                    let layout = update::replacement_layout(&cli_assets)?;
                    return Ok((config, layout, true));
                }
                yinz_config::cli_assets::load_config_and_layout(&cli_assets, self.paths.config())
                    .map(|(config, layout)| (config, layout, true))
            }) {
                Ok(config_and_layout) => config_and_layout,
                Err(error) => {
                    let failure = if cli_assets.checked_native_layout {
                        "failed to load native session configuration and layout"
                    } else {
                        "failed to load session checkpoint"
                    };
                    let _ = self.os_input.send_to_client(
                        client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Error(format!("{failure}: {error:#}")),
                        },
                    );
                    Err::<(), _>(error).context(failure).non_fatal();
                    remove_client!(
                        client_id,
                        self.os_input,
                        self.session_state,
                        self.session_data
                    );
                    self.exit_reason = Some(failure);
                    return Ok(());
                },
            };
        // Creating the bootstrap config means it did not exist and its directory is
        // writable: this is a first start, and only then does the wizard launch.
        let should_launch_setup_wizard = startup_stage("server.write_initial_config", || {
            if self.named.is_some()
                && allow_bootstrap
                && let Some(directory) = cli_assets
                    .config_file_path
                    .as_deref()
                    .and_then(std::path::Path::parent)
            {
                std::fs::create_dir_all(directory)
                    .context("create selected bootstrap config directory")
                    .non_fatal();
            }
            allow_bootstrap && write_first_run_config(&cli_assets)
        });

        let runtime_config_options = match &cli_assets.configuration_options {
            Some(configuration_options) => config.options.merge(configuration_options.clone()),
            None => config.options.clone(),
        };

        let client_attributes = ClientAttributes {
            size: cli_assets.terminal_window_size,
            style: Style {
                application: Default::default(),
                plugin_terminal: None,
                agent_theme_mapping: runtime_config_options
                    .agent_theme_mapping
                    .unwrap_or_default(),
                terminal: config.terminal_theme_config(runtime_config_options.theme.as_ref()),
                colors: config
                    .theme_config(runtime_config_options.theme.as_ref())
                    .unwrap_or_else(|| default_palette().into()),
                rounded_corners: config.ui.pane_frames.rounded_corners,
                hide_session_name: config.ui.pane_frames.hide_session_name,
            },
        };

        info!("FirstClientConnected: client={client_id} initializing session");
        startup_stage("server.init_session", || {
            init_session(
                self.paths.clone(),
                self.observer.clone(),
                &mut self.starting_session,
                self.os_input.clone(),
                self.to_server.clone(),
                self.shutdown.clone(),
                self.ownership.clone(),
                self.session_identity.clone(),
                self.session_checkpoint.clone(),
                client_attributes.clone(),
                runtime_config_options.clone(),
                layout.clone(),
                cli_assets.clone(),
                config.clone(),
                self.named
                    .as_ref()
                    .and_then(|selection| selection.config.site_dir()),
                client_id,
            )
        })
        .context("initialize session workers")
        .inspect_err(|error| {
            self.os_input
                .send_to_client(
                    client_id,
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Error(format!("{error:#}")),
                    },
                )
                .context("report refusal to the opening client")
                .non_fatal();
        })?;
        let dirs = session_config_dirs(
            &cli_assets,
            self.named.as_ref().map(|selection| &selection.config),
            self.paths.config(),
        );
        let session = self
            .starting_session
            .as_mut()
            .context("session workers were initialized")?;
        info!("FirstClientConnected: client={client_id} session initialized after {:?}, spawning tabs", startup_started.elapsed());
        let mut runtime_configuration = config.clone();
        runtime_configuration.options = runtime_config_options.clone();
        configuration::log_layout_problems(&config, dirs.layout_dir().as_deref());
        let seed = session.session_configuration.initialize_config(
            config.clone(),
            dirs.clone(),
            cli_assets.config_file_path.as_deref(),
        );
        if let Some(path) = cli_assets.config_file_path.clone() {
            startup_stage("server.watch_config", || {
                global_async_runtime::get_tokio_runtime().spawn(report_changes_in_config_file(
                    path,
                    dirs,
                    seed,
                    self.to_server.clone(),
                ));
            });
        }
        session
            .session_configuration
            .set_client_runtime_configuration(client_id, runtime_configuration.clone());
        // The screen resolved its application baseline from this same config.
        session
            .session_configuration
            .initialize_application_theme(runtime_configuration);
        let default_input_mode = runtime_config_options.default_mode.unwrap_or_default();
        session
            .current_input_modes
            .insert(client_id, default_input_mode);
        // An update target opens no initial tabs: the update restores them. The screen
        // clears the second flag once the first is clear, so it is set last.
        let opens_tabs = cli_assets.update_target.is_none();
        let senders = &session.senders;
        senders
            .initial_tabs_pending
            .store(opens_tabs, Ordering::Release);
        senders
            .initial_layout_pending
            .store(opens_tabs, Ordering::Release);
        publish_session(
            &mut self.starting_session,
            &self.session_state,
            &self.session_data,
            client_id,
            client_attributes.size,
            supports_session_requests,
        )?;
        let force = self.named.as_ref().is_some_and(|selection| selection.force);
        {
            let mut state = self
                .session_state
                .write()
                .to_anyhow()
                .context("record what the first client opens")?;
            state.set_open_url_support(client_id, supports_open_url);
            state.set_pixel_motion_support(client_id, supports_pixel_motion);
            // Before the tabs are opened, so before any of them can ask.
            state.opening_asks_to_run = opening_asks_to_run(&layout, force);
        }
        let recovery_session = if self.named.is_some() {
            self.session_identity.current()
        } else {
            self.startup_session_name.clone()
        };
        self.recovery_run = yinz_runtime::session_recovery::begin(
            &self.paths.session_info_folder(&recovery_session),
        )
        .to_log()
        .ok();
        // Detached creation waits for this acknowledgement before reporting success.
        advertise_attachment(&*self.os_input, client_id, false);
        with_session(&self.session_data, |session| {
            session
                .senders
                .send_to_screen(ScreenInstruction::SetClientConnection {
                    client_id,
                    over_ssh,
                    over_quic,
                })
                .context("recording the first client's connection")
                .non_fatal();
        })?;

        let cwd = session_start_cwd(cli_assets.cwd.as_deref(), &runtime_config_options);
        let default_shell = thread_bus::default_shell_action(&runtime_config_options);

        if let Some(operation) = &cli_assets.update_target {
            uuid::Uuid::parse_str(operation).context("invalid update target operation")?;
        } else {
            self.first_opening_client = Some((client_id, cli_assets.terminal_window_size));
            let focused = layout.focused_tab_index().unwrap_or(TabPosition::new(0));
            let tabs = native_startup_tabs(&layout, force, should_launch_setup_wizard);
            with_session(&self.session_data, |session| {
                session
                    .senders
                    .send_to_screen(ScreenInstruction::OpenInitialTabs {
                        origin: yinz_bus::screen::InitialTabOrigin::Startup,
                        cwd,
                        default_shell,
                        tabs,
                        swap_tiled: layout.swap_tiled_layouts,
                        swap_floating: layout.swap_floating_layouts,
                        focused,
                        client_id,
                    })
                    .context("opening the first client's tabs")
                    .non_fatal()
            })?;
        }
        with_session(&self.session_data, |session| {
            session
                .senders
                .send_to_plugin(if creates_detached {
                    PluginInstruction::StartDetached(client_id)
                } else {
                    PluginInstruction::AddClient(client_id)
                })
                .context("adding the first client to the plugins")
                .non_fatal();
            session
                .senders
                .send_to_screen(ScreenInstruction::SetClientTimezone(client_id, timezone))
                .context("recording the first client timezone")
                .non_fatal();
            session
                .senders
                .send_to_screen(ScreenInstruction::SetClientHostTerminalEnv(
                    client_id,
                    host_terminal_env,
                ))
                .context("recording the first client's host terminal")
                .non_fatal();
        })?;
        log::info!("startup trace: server first client dispatch complete client_id={client_id} elapsed_us={}; waiting for first render", startup_started.elapsed().as_micros());
        Ok(())
    }

    fn attach_client(
        &mut self,
        cli_assets: CliAssets,
        tab_number_to_focus: Option<TabNumber>,
        pane_id_to_focus: Option<PaneId>,
        client_id: ClientId,
    ) -> Result<()> {
        let attach_started_at = Instant::now();
        self.startup_traces_waiting_for_first_render
            .insert(client_id, attach_started_at);
        log::info!(
            "attach trace: server main client_id={client_id} waiting for session_data write lock"
        );
        let mut rlock = self
            .session_data
            .write()
            .to_anyhow()
            .context("access server session state")?;
        log::info!(
            "attach trace: server main client_id={client_id} acquired session_data write lock after {:?}",
            attach_started_at.elapsed()
        );
        let Some(session) = rlock.as_mut() else {
            // The listener can answer before the creator's opening reaches
            // this loop. Leave it available for the pending initializer.
            drop(rlock);
            let _ = self.os_input.send_to_client(
                client_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Error(format!(
                        "Session {:?} is still starting. {}",
                        self.session_identity.current().as_str(),
                        yinz_runtime::session_checkpoint::named_retry(
                            self.session_identity.current().as_str()
                        )
                    )),
                },
            );
            remove_client!(
                client_id,
                self.os_input,
                self.session_state,
                self.session_data
            );
            self.startup_traces_waiting_for_first_render
                .remove(&client_id);
            return Ok(());
        };
        let restored_update = cli_assets.update_resume.as_ref().and_then(|identity| {
            self.session_state
                .write()
                .ok()?
                .take_update_restore(identity, cli_assets.native_promotion.is_some())
        });
        let config = restored_update
            .as_ref()
            .map(|(config, _)| config.clone())
            .unwrap_or_else(|| session.session_configuration.saved_config.clone());
        let host_terminal_env = cli_assets.host_terminal_env.clone();
        let timezone = cli_assets.timezone.clone();
        if let Ok(mut state) = self.session_state.write() {
            state
                .update_client_assets
                .insert(client_id, cli_assets.clone());
        }
        let supports_session_requests = cli_assets.supports_session_requests;
        let supports_open_url = cli_assets.supports_open_url;
        let supports_pixel_motion = cli_assets.supports_pixel_motion;
        let runtime_config_options = if restored_update.is_some() {
            config.options.clone()
        } else {
            match cli_assets.configuration_options {
                Some(configuration_options) => config.options.merge(configuration_options),
                None => config.options.clone(),
            }
        };

        let client_attributes = ClientAttributes {
            size: cli_assets.terminal_window_size,
            style: Style {
                application: Default::default(),
                plugin_terminal: None,
                agent_theme_mapping: runtime_config_options
                    .agent_theme_mapping
                    .unwrap_or_default(),
                terminal: config.terminal_theme_config(runtime_config_options.theme.as_ref()),
                colors: config
                    .theme_config(runtime_config_options.theme.as_ref())
                    .unwrap_or_else(|| default_palette().into()),
                rounded_corners: config.ui.pane_frames.rounded_corners,
                hide_session_name: config.ui.pane_frames.hide_session_name,
            },
        };

        let mut runtime_configuration = config.clone();
        runtime_configuration.options = runtime_config_options.clone();
        session
            .session_configuration
            .set_client_runtime_configuration(client_id, runtime_configuration);

        let effective = session
            .session_configuration
            .get_client_configuration(&client_id);
        let default_mode = effective.options.default_mode.unwrap_or_default();
        let effective_keybinds = session
            .session_configuration
            .with_plugin_defaults(effective.clone())
            .keybinds;
        let restored_mode = restored_update
            .as_ref()
            .map(|(_, mode)| *mode)
            .unwrap_or(default_mode);
        session.current_input_modes.insert(client_id, restored_mode);
        // Before the client counts as attached: from then on a CLI action can act for it
        // and load a plugin for it, which must find its attachment token.
        session
            .senders
            .send_to_plugin(PluginInstruction::ReserveClient(
                client_id,
                effective_keybinds.clone(),
                default_mode,
            ))
            .context("reserving the attaching client in the plugins")
            .non_fatal();
        {
            let mut state = self
                .session_state
                .write()
                .to_anyhow()
                .context("access server session state")?;
            state.attach_interactive(client_id, supports_session_requests);
            state.set_open_url_support(client_id, supports_open_url);
            state.set_pixel_motion_support(client_id, supports_pixel_motion);
            state.recognize_resumed(client_id);
        }

        log::info!(
            "attach trace: server main client_id={client_id} waiting for session_state write lock"
        );
        log::info!(
            "attach trace: server main client_id={client_id} session state updated after {:?}",
            attach_started_at.elapsed()
        );

        log::info!(
            "attach trace: server main client_id={client_id} enqueue SetClientHostTerminalEnv"
        );
        session
            .senders
            .send_to_screen(ScreenInstruction::SetClientTimezone(client_id, timezone))
            .context("recording the attaching client timezone")
            .non_fatal();
        session
            .senders
            .send_to_screen(ScreenInstruction::SetClientConnection {
                client_id,
                over_ssh: cli_assets.over_ssh,
                over_quic: cli_assets.over_quic,
            })
            .context("recording the attaching client's connection")
            .non_fatal();
        session
            .senders
            .send_to_screen(ScreenInstruction::SetClientHostTerminalEnv(
                client_id,
                host_terminal_env,
            ))
            .context("recording the attaching client's host terminal")
            .non_fatal();
        log::info!("attach trace: server main client_id={client_id} enqueue AddClient");
        session
            .senders
            .send_to_screen(ScreenInstruction::AddClient(
                client_id,
                client_attributes.size,
                tab_number_to_focus,
                pane_id_to_focus,
                Some(screen::InitialClientMode {
                    mode: restored_mode,
                    base_mode: default_mode,
                    keybinds: effective_keybinds,
                }),
            ))
            .context("adding the attaching client to the screen")
            .non_fatal();
        session.propagate_configuration_changes(vec![(client_id, effective)], false);
        if let Some((operation, source_client)) = &cli_assets.update_resume
            && restored_update.is_some()
        {
            let restored = yinz_bus::migration::restore_client(
                &session.senders,
                operation,
                *source_client,
                client_id,
                Duration::from_secs(30),
            )
            .context("restore update client state before readiness");
            if restored.is_ok() && cli_assets.native_promotion.is_some() {
                self.session_state
                    .write()
                    .to_anyhow()
                    .context("record promoted native client")?
                    .pending_native_resumed
                    .insert(client_id, (operation.clone(), *source_client));
            }
            restored.non_fatal();
        }
        log::info!(
            "attach trace: server main client_id={client_id} attach dispatch complete after {:?}",
            attach_started_at.elapsed()
        );
        Ok(())
    }

    fn attach_watcher_client(&mut self, client_id: ClientId, terminal_size: Size) -> Result<()> {
        if self
            .session_data
            .read()
            .to_anyhow()
            .context("access server session state")?
            .is_none()
        {
            // As for `AttachClient`: no first client ever initialised this session, so
            // there is nothing to watch. Tell the client rather than unwrap and take
            // the whole server down.
            let _ = self.os_input.send_to_client(
                client_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Error(
                        "the session was never initialised, nothing to watch".to_owned(),
                    ),
                },
            );
            remove_client!(
                client_id,
                self.os_input,
                self.session_state,
                self.session_data
            );
            return Ok(());
        }
        // the client_id was inserted into clients upon ipc tunnel initialization
        // now that it identified itself as a watcher, we need to convert it

        // Convert to watcher in SessionState (needed for input filtering in route.rs)
        self.session_state
            .write()
            .to_anyhow()
            .context("access server session state")?
            .convert_client_to_watcher(client_id);

        // Also notify Screen to add this as a watcher client (for rendering) with the terminal size
        with_session(&self.session_data, |session| {
            session
                .senders
                .send_to_screen(ScreenInstruction::AddWatcherClient(
                    client_id,
                    terminal_size,
                ))
                .context("adding a watcher client to the screen")
                .non_fatal()
        })?;
        Ok(())
    }

    fn client_exit(&mut self, client_id: ClientId, instruction: ServerInstruction) -> Result<()> {
        let intentional = matches!(instruction, ServerInstruction::ClientExit(..));
        let departure = if matches!(instruction, ServerInstruction::ClientAttachFailed(..)) {
            Departure::AttachFailed
        } else {
            Departure::Quit
        };
        let completion_tx = match instruction {
            ServerInstruction::ClientExit(_, completion) => completion,
            _ => None,
        };
        self.startup_traces_waiting_for_first_render
            .remove(&client_id);
        let ends_session = retire_departing_client(
            client_id,
            departure,
            &mut self.os_input,
            &self.session_state,
            &self.session_data,
        )?;
        // Cleanup is queued before the action completes.
        drop(completion_tx);
        // Only a quitting client can end the session; see `retire_departing_client`.
        if ends_session {
            // Refuse new connections now; join workers after leaving the server
            // loop, once its bounded receiver has been disconnected.
            if intentional && let Some(run) = &self.recovery_run {
                self.ended_run_note = acknowledge_ended_run(
                    &self.session_checkpoint,
                    self.session_identity.current(),
                    run,
                );
            }
            self.ownership.shutdown().non_fatal();
            let client_ids_to_cleanup: Vec<ClientId> = self
                .session_state
                .read()
                .to_anyhow()
                .context("access server session state")?
                .clients
                .iter()
                .copied()
                .collect();
            // Only CLI, pipe and subscription connections remain.
            for client_id in client_ids_to_cleanup {
                remove_client!(
                    client_id,
                    self.os_input,
                    self.session_state,
                    self.session_data
                );
            }

            let watcher_client_ids: Vec<ClientId> = self
                .session_state
                .read()
                .to_anyhow()
                .context("access server session state")?
                .watcher_client_ids();
            for watcher_id in watcher_client_ids {
                let _ = self.os_input.send_to_client(
                    watcher_id,
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Normal,
                    },
                );
            }

            self.exit_reason = Some("the last interactive client exited");
        }
        Ok(())
    }

    fn native_update(&mut self, request: yinz_bus::native_update::Request) -> Result<()> {
        self.provisional.handle(
            request,
            &self.ownership,
            &*self.os_input,
            &self.session_state,
            &self.session_data,
        )?;
        self.provisional.maintain(
            &self.ownership,
            &mut self.os_input,
            &self.session_state,
            &self.session_data,
        )?;
        Ok(())
    }

    fn remove_client(&mut self, client_id: ClientId) -> Result<()> {
        self.startup_traces_waiting_for_first_render
            .remove(&client_id);
        // Check if this is a watcher
        let is_watcher = self
            .session_state
            .read()
            .to_anyhow()
            .context("access server session state")?
            .is_watcher(&client_id);
        if is_watcher {
            remove_watcher_client(
                client_id,
                &mut self.os_input,
                &self.session_state,
                &self.session_data,
            )?;
        } else {
            // Handle regular client removal
            remove_client!(
                client_id,
                self.os_input,
                self.session_state,
                self.session_data
            );
        }
        Ok(())
    }

    fn kill_session(&mut self, instruction: ServerInstruction) -> Result<()> {
        if let Some(run) = &self.recovery_run {
            self.ended_run_note = acknowledge_ended_run(
                &self.session_checkpoint,
                self.session_identity.current(),
                run,
            );
        }
        log::info!("shutdown: KillSession received");
        // Before any client goes, as in `retire_departing_client`.
        with_session_mut(&self.session_data, SessionMetaData::queue_final_save).non_fatal();
        for (client_id, report_progress) in
            confirmed_kill_requests(instruction, &self.server_receiver)
        {
            self.kill_completion_clients.push(client_id);
            if report_progress {
                self.kill_progress_clients.push(client_id);
                self.os_input
                    .send_to_client(client_id, ServerToClientMsg::KillSessionProgress)
                    .non_fatal();
            }
        }
        // Keep clients registered until exit; disconnect cleanup would cancel plugin unload.
        let client_ids = self
            .session_state
            .read()
            .to_anyhow()
            .context("access server session state")?
            .client_ids();
        for client_id in client_ids {
            if self.kill_completion_clients.contains(&client_id) {
                continue;
            }
            let _ = self.os_input.send_to_client(
                client_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::SessionEnded,
                },
            );
            let _ = self.os_input.remove_client(client_id);
        }
        self.kill_session = true;
        self.exit_reason = Some("KillSession");
        Ok(())
    }

    fn get_disconnect_targets(
        &mut self,
        client_id: ClientId,
        response: channels::Sender<Vec<ClientId>>,
    ) -> Result<()> {
        let _ = response.send(
            self.session_state
                .read()
                .to_anyhow()
                .context("access server session state")?
                .disconnect_targets(client_id),
        );
        Ok(())
    }

    fn disconnect_clients(
        &mut self,
        client_id: ClientId,
        instruction: ServerInstruction,
    ) -> Result<()> {
        let client_ids = self
            .session_state
            .read()
            .to_anyhow()
            .context("access server session state")?
            .disconnect_targets(client_id);
        if let ServerInstruction::DisconnectConfirmedClients(_, expected, reply) = instruction {
            // The public wire carries numbers only. They are never reused within a run.
            let matches = client_ids
                .iter()
                .map(|id| id.get())
                .eq(expected.iter().map(|id| id.get()));
            if reply.send(client_ids.clone()).is_err() || !matches || client_ids.is_empty() {
                return Ok(());
            }
        }
        if self.session_identity.owns_attachment(client_id) {
            update::native_attachment::Attachments::abort_peers(&self.session_state)?;
        }
        for client_id in client_ids {
            let _ = self.os_input.send_to_client(
                client_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::KickedByHost,
                },
            );
            remove_client!(
                client_id,
                self.os_input,
                self.session_state,
                self.session_data
            );
        }
        Ok(())
    }

    fn detach_session(
        &mut self,
        client_ids: Vec<ClientId>,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        for client_id in &client_ids {
            if !self.session_identity.owns_attachment(*client_id) {
                continue;
            }
            let _ = self.os_input.send_to_client(
                *client_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Normal,
                },
            );
            let is_watcher = self
                .session_state
                .read()
                .to_anyhow()
                .context("inspect detached client kind")?
                .is_watcher(client_id);
            if is_watcher {
                remove_watcher_client(
                    *client_id,
                    &mut self.os_input,
                    &self.session_state,
                    &self.session_data,
                )?;
            } else {
                remove_client!(
                    *client_id,
                    self.os_input,
                    self.session_state,
                    self.session_data
                );
            }
        }
        drop(completion_tx); // cleanup is queued before the action completes
        Ok(())
    }

    fn end_session(&mut self, instruction: ServerInstruction) -> Result<()> {
        let moved_away = matches!(instruction, ServerInstruction::SessionMovedAway);
        let opening_failure = match instruction {
            ServerInstruction::OpeningLayoutFailed { client_id, cause } => self
                .first_opening_client
                .filter(|(id, _)| *id == client_id)
                .map(|(_, grid)| {
                    (
                        client_id,
                        format!(
                            "Initial layout failed at {} columns by {} rows: {cause}",
                            grid.cols, grid.rows
                        ),
                    )
                }),
            _ => None,
        };
        let mut client_ids = self
            .session_state
            .read()
            .to_anyhow()
            .context("access server session state")?
            .client_ids();
        // If the last pane was that of a blocking command, the command's router still
        // has to report how it ended. Its client stops at the first `Exit`, so let
        // that one go first, but do not keep any window open for it.
        let is_unanswered = |client_id: &ClientId| {
            self.session_state
                .read()
                .is_ok_and(|state| state.blocking_commands.contains(client_id))
        };
        client_ids.sort_by_cached_key(is_unanswered);
        let deadline = Instant::now() + BLOCKING_COMMAND_ANSWER_TIMEOUT;
        // Keep IDs reserved for shutdown so plugin unload can finish.
        for client_id in client_ids {
            while is_unanswered(&client_id) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            let exit_reason = match &opening_failure {
                Some((opening_client, message)) if *opening_client == client_id => {
                    ExitReason::Error(message.clone())
                },
                // Its panes go on in the session that took them.
                _ if moved_away => ExitReason::Normal,
                _ => ExitReason::SessionEnded,
            };
            let _ = self
                .os_input
                .send_to_client(client_id, ServerToClientMsg::Exit { exit_reason });
            let _ = self.os_input.remove_client(client_id);
        }

        // Also disconnect all watchers
        let watcher_ids: Vec<ClientId> = self
            .session_state
            .read()
            .to_anyhow()
            .context("access server session state")?
            .watchers
            .iter()
            .copied()
            .collect();
        for watcher_id in watcher_ids {
            let _ = self.os_input.send_to_client(
                watcher_id,
                ServerToClientMsg::Exit {
                    exit_reason: ExitReason::Normal,
                },
            );
            let _ = self.os_input.remove_client(watcher_id);
        }
        if moved_away {
            self.ended_run_note = discard_moved_session(
                &self.session_checkpoint,
                self.ownership.clone(),
                self.session_identity.current(),
                self.recovery_run.take(),
            );
            self.exit_reason = Some("the last pane moved to another session");
        } else {
            if let Some(run) = &self.recovery_run {
                self.ended_run_note = acknowledge_ended_run(
                    &self.session_checkpoint,
                    self.session_identity.current(),
                    run,
                );
            }
            self.exit_reason = Some("the last pane closed");
        }
        Ok(())
    }

    fn server_error(&mut self, backtrace: &str) {
        notify_shutdown_error(&mut self.os_input, &self.session_state, backtrace);
        self.exit_reason = Some("a fatal error in the server");
    }

    pub(super) fn shutdown(mut self, outcome: Result<()>) {
        if let Err(error) = outcome {
            self.exit_reason = Some("failed to initialize or access server session state");
            notify_shutdown_error(
                &mut self.os_input,
                &self.session_state,
                &format!("{error:#}"),
            );
            Err::<(), _>(error)
                .context("server shutting down")
                .non_fatal();
        }

        let shutdown_started = Instant::now();
        let mut progress = || {
            for client_id in &self.kill_progress_clients {
                self.os_input
                    .send_to_client(*client_id, ServerToClientMsg::KillSessionProgress)
                    .non_fatal();
            }
        };
        if let Ok(mut state) = self.session_state.write() {
            state.update_requests.shutdown();
            for (_, PendingSessionRequest { sender, .. }) in state.session_requests.drain() {
                let _ = sender.send(Err("Session is shutting down".into()));
            }
        }
        let exit_reason = self
            .exit_reason
            .unwrap_or("server instruction channel closed");
        log::info!("Server exiting: {exit_reason}");
        update::native_attachment::Attachments::abort_peers(&self.session_state).non_fatal();
        self.shutdown.begin();
        // No one drains this bounded channel now. Disconnect it before joining workers that
        // may still send to the server, so a full queue cannot hold up their shutdown.
        for client in self.draining.keys() {
            self.os_input.abort_native_drain(*client, None);
        }
        drop(self.server_receiver);
        drop(self.panic_receiver);

        self.ownership.shutdown().non_fatal();
        progress();

        let mut session_metadata = take_session_for_shutdown(&self.session_data);
        log::info!(
            "shutdown: session data taken at {:?}",
            shutdown_started.elapsed()
        );
        if let Some(session) = &mut session_metadata {
            session.finish_final_save(FINAL_SAVE_TIMEOUT, &mut progress);
            if let Some(note) = self.ended_run_note {
                session.finish_ended_run_note(note, FINAL_SAVE_TIMEOUT, &mut progress);
            }
        }

        // Drop cached session data before exit. This joins the pty thread, which
        // drops `Pty` and closes every pane — which is what terminates each pane's
        // supervisor, via `clear_terminal_id`.
        //
        // Taken out under the lock above and dropped outside it: those joins must not run with the
        // write lock held, or route threads still blocked on `session_data.read()` stay
        // blocked for the whole shutdown instead of seeing the socket close.
        let tracking = if !self.kill_completion_clients.is_empty() {
            self.os_input.begin_confirmed_pty_host_shutdown()
        } else {
            Ok(())
        };
        progress();
        drop(self.starting_session);
        drop(session_metadata);
        progress();
        log::info!(
            "shutdown: workers dropped at {:?}",
            shutdown_started.elapsed()
        );

        // Belt and braces. A supervisor that outlived the sweep above would be a
        // leaked user process holding a live shell, invisible until `pty-host list`.
        self.os_input.shutdown_pty_hosts();
        progress();
        log::info!(
            "shutdown: PTY hosts stopped at {:?}",
            shutdown_started.elapsed()
        );
        // A kill by name also reaches what an earlier incarnation of this session
        // left detached when it died without shutting down. Only on a kill: a detach
        // or a last-client exit is not the user saying those panes are done.
        let owned_teardown = tracking.and_then(|_| self.os_input.confirm_pty_host_shutdown());
        progress();
        log::info!(
            "shutdown: PTY host shutdown confirmed at {:?}",
            shutdown_started.elapsed()
        );
        let cleanup = if self.kill_session {
            self.os_input.terminate_orphaned_pty_hosts(
                self.session_identity.current().as_str(),
                &mut progress,
            )
        } else {
            Ok(())
        };

        log::info!(
            "shutdown: orphan cleanup returned at {:?}",
            shutdown_started.elapsed()
        );
        let teardown = owned_teardown.and(cleanup);
        if self.kill_completion_clients.is_empty() {
            teardown.non_fatal();
        } else {
            let error = teardown
                .err()
                .map(|e| format!("shutdown incomplete: {e:#}"));
            for client_id in self.kill_completion_clients {
                self.os_input
                    .send_to_client(
                        client_id,
                        ServerToClientMsg::KillSessionComplete {
                            error: error.clone(),
                        },
                    )
                    .non_fatal();
            }
        }

        // Session-ending handlers send clients an `Exit` first, but sending only
        // queues it — the writer threads are detached, so without this wait the
        // process can exit before the bytes are written and a client that was told
        // why the session ended sees a bare hangup instead.
        self.os_input
            .flush_client_writers(CLIENT_WRITER_FLUSH_TIMEOUT);
        log::info!(
            "shutdown: client writers flushed at {:?}",
            shutdown_started.elapsed()
        );
    }
}

fn listen(
    listener: interprocess::local_socket::Listener,
    os_input: Box<dyn ServerOsApi>,
    session_data: Arc<RwLock<Option<SessionMetaData>>>,
    session_state: Arc<RwLock<SessionState>>,
    to_server: SenderWithContext<ServerInstruction>,
) {
    use interprocess::local_socket::prelude::*;

    let live_connections = Arc::new(AtomicUsize::new(0));
    let mut reported_exhausted_ids = false;
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let mut os_input = os_input.clone();
                let accepted_at = Instant::now();
                // Claim a slot before anything is allocated for this
                // connection. Over the cap the stream is dropped
                // unserved, which the peer sees as an immediate EOF —
                // the same thing it would see from a server that had
                // gone away, and far better than being accepted into a
                // process that is already past saving.
                let in_flight = live_connections.fetch_add(1, Ordering::SeqCst) + 1;
                let slot = ConnectionSlot(live_connections.clone());
                if in_flight > MAX_CONCURRENT_CLIENT_CONNECTIONS {
                    if in_flight == MAX_CONCURRENT_CLIENT_CONNECTIONS + 1 {
                        // Once per crossing, not once per refusal: a
                        // peer hammering the socket must not also
                        // flood the log.
                        log::error!(
                            "refusing client connections: {MAX_CONCURRENT_CLIENT_CONNECTIONS} already open. \
                             Something is opening connections without closing them."
                        );
                    }
                    drop(slot);
                    drop(stream);
                    continue;
                }
                let Some((client_id, generation)) = (match session_state.write() {
                    Ok(mut state) => state.new_attachment(),
                    Err(error) => {
                        let message =
                            format!("stop listener after poisoned session state: {error}");
                        drop(error);
                        to_server
                            .send(ServerInstruction::Error(message))
                            .context("report listener shutdown")
                            .non_fatal();
                        break;
                    },
                }) else {
                    if !std::mem::replace(&mut reported_exhausted_ids, true) {
                        log::error!(
                            "refusing client connections: this session has used every client id"
                        );
                    }
                    drop(slot);
                    drop(stream);
                    continue;
                };
                log::info!(
                    "attach trace: server listener allocated client_id={client_id} after {:?}; registering IPC client",
                    accepted_at.elapsed()
                );

                let receiver = match os_input.new_client(client_id, stream).and_then(|receiver| {
                    receiver.bind_server_attachment(generation)?;
                    Ok(receiver)
                }) {
                    Ok(receiver) => receiver,
                    Err(err) => {
                        // The same outcome as the refusal above, and
                        // for the same reason: this used to `unwrap`,
                        // which took the listener thread down with it
                        // and left the session running but
                        // unreachable. Registering the client dups
                        // its socket, so `EMFILE` reaches here too.
                        Err::<(), _>(err)
                            .with_context(|| format!("failed to register client {client_id}"))
                            .non_fatal();
                        // Forget the connection. Nothing has been
                        // dispatched to a client this new, so there are
                        // no in-flight forwards to flush, and no sender
                        // was registered for `os_input.remove_client`
                        // to remove.
                        session_state
                            .write()
                            .to_anyhow()
                            .map(|mut state| state.remove_client(client_id))
                            .context("remove failed connection")
                            .non_fatal();
                        drop(slot);
                        continue;
                    },
                };
                log::info!(
                    "attach trace: server listener registered IPC client_id={client_id} after {:?}; spawning router",
                    accepted_at.elapsed()
                );

                let wake_server = to_server.clone();
                os_input.set_native_refusal_wake(
                    client_id,
                    Arc::new(move || {
                        wake_server
                            .send(ServerInstruction::NativeWriterSealed(client_id))
                            .context("report native writer refusal")
                            .non_fatal();
                    }),
                );
                let router_session_data = session_data.clone();
                let router_session_state = session_state.clone();
                let router_os_input = os_input.clone();
                let to_server = to_server.clone();
                let router = thread::Builder::new()
                    .name("server_router".to_string())
                    .spawn(move || {
                        // Held for the life of the router, released
                        // however it ends.
                        let _slot = slot;
                        route_thread_main(
                            router_session_data,
                            router_session_state,
                            router_os_input,
                            to_server,
                            receiver,
                            client_id,
                            FIRST_CLIENT_MESSAGE_TIMEOUT,
                        )
                        .fatal()
                    });
                if let Err(error) = router {
                    router_spawn_failed(
                        error,
                        client_id,
                        &mut os_input,
                        &session_state,
                        &session_data,
                    );
                    continue;
                }
                log::info!(
                    "attach trace: server listener router spawned client_id={client_id} after {:?}",
                    accepted_at.elapsed()
                );
            },
            Err(err) => {
                // Not fatal. This used to panic, which killed the
                // listener thread outright and left the session
                // running but unreachable, with nothing in the log
                // to say why. The realistic cause is `EMFILE` from
                // connections piling up, which is transient once
                // the cap above starts refusing them.
                log::error!("failed to accept a client connection: {err:?}");
                thread::sleep(ACCEPT_ERROR_BACKOFF);
            },
        }
    }
}
