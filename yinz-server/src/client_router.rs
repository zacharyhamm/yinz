use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::{Arc, RwLock};
use tokio::sync::oneshot;

use crate::thread_bus::{ThreadSenders, WorkerGone};
use crate::{
    os_input_output::ServerOsApi,
    panes::PaneId,
    plugins::PluginInstruction,
    screen::{ScreenInstruction, FOCUSED_DIALOG_WANTS_KEY},
    with_session, with_session_mut, ServerInstruction, SessionMetaData, SessionState,
};
use std::thread;
use std::time::{Duration, Instant};
use yinz_runtime::{
    channels::{SendError, SenderWithContext},
    errors::prelude::*,
};
use yinz_types::diagnostics::ErrorContext;
use yinz_types::keys::{BareKey, KeyModifier, KeyWithModifier};
use {
    yinz_ipc::ipc::ClientToServerMsg,
    yinz_ipc::ipc::ExitReason,
    yinz_ipc::ipc::IpcReceiverWithContext,
    yinz_ipc::ipc::IpcRecv,
    yinz_ipc::ipc::ServerToClientMsg,
    yinz_types::cli::{PluginOperation, PluginResponse},
    yinz_types::data::{Event, InputMode},
    yinz_types::input::actions::Action,
};

use crate::route::{
    actions_dismiss_context_menu, actions_leave_clipboard_message, explain_unresolved_layout,
    route_action, wait_for_action_completion, ActionCaller, NotificationEnd,
};
use crate::{ClientId, PluginId};

/// How many unreadable messages in a row we tolerate from one client before
/// concluding the stream has desynchronised. Malformed frames only — a hangup
/// is terminal and handled separately, so it never reaches this counter.
const MAX_CONSECUTIVE_MALFORMED_MESSAGES: usize = 1000;

/// Between malformed frames, so a stream that produces them without ever
/// blocking cannot spin a core on the way to giving up.
const MALFORMED_MESSAGE_BACKOFF: Duration = Duration::from_millis(1);

const SESSION_READY_WAIT: Duration = Duration::from_secs(10);
/// The longest a plugin list waits for the screen to report the key interceptors.
const KEY_INTERCEPTORS_WAIT: Duration = Duration::from_secs(3);
/// The screen wait never delays a plugin list past this long after its request arrived. The CLI
/// gives up 30 seconds after sending the request.
const PLUGIN_LIST_REPLY_BUDGET: Duration = Duration::from_secs(25);
const SESSION_READY_POLL_INTERVAL: Duration = Duration::from_millis(5);

fn wait_for_session_to_be_ready(session_data: &Arc<RwLock<Option<SessionMetaData>>>) -> bool {
    wait_for_session_unless(session_data, |_| true, || false)
}

/// [`wait_for_session_until`] with [`SESSION_READY_WAIT`] from now as the deadline.
fn wait_for_session_unless(
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    ready: impl Fn(&ThreadSenders) -> bool,
    stopped: impl Fn() -> bool,
) -> bool {
    wait_for_session_until(
        Instant::now() + SESSION_READY_WAIT,
        session_data,
        ready,
        stopped,
    )
}

/// Waits until the session is published and `ready`, `stopped` returns true or `deadline` passes.
/// Holds no lock between polls, so startup can publish and other routers can work meanwhile.
fn wait_for_session_until(
    deadline: Instant,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
    ready: impl Fn(&ThreadSenders) -> bool,
    stopped: impl Fn() -> bool,
) -> bool {
    #[cfg(test)]
    tests::session_wait_started();
    loop {
        let ready = session_data
            .read()
            .map(|session_data| {
                session_data
                    .as_ref()
                    .is_some_and(|session| ready(&session.senders))
            })
            .unwrap_or(false);
        if ready {
            return true;
        }
        if stopped() || Instant::now() >= deadline {
            return false;
        }
        thread::sleep(SESSION_READY_POLL_INTERVAL);
    }
}

/// Whether `input` is a key that is bound to nothing but a change of the input mode or leaving
/// the session. Such a key needs no pane.
fn needs_no_pane(
    input: &ClientToServerMsg,
    client_id: ClientId,
    session_data: &RwLock<Option<SessionMetaData>>,
) -> bool {
    let ClientToServerMsg::Key { key, .. } = input else {
        return false;
    };
    session_data.read().is_ok_and(|session| {
        session
            .as_ref()
            .and_then(|session| session.get_client_keybinds_and_mode(&client_id))
            .and_then(|(keybinds, mode, _)| keybinds.get_actions_for_key_in_mode(mode, key))
            .is_some_and(|actions| {
                !actions.is_empty()
                    && actions.iter().all(|action| {
                        matches!(action, Action::SwitchToMode { .. } | Action::Detach)
                    })
            })
    })
}

/// How long a plugin list may still wait for the screen, `elapsed` after its request arrived.
fn key_interceptors_wait(elapsed: Duration) -> Duration {
    PLUGIN_LIST_REPLY_BUDGET
        .saturating_sub(elapsed)
        .min(KEY_INTERCEPTORS_WAIT)
}

/// The plugin that receives each client's unbound keys, or `None` if the screen does not answer
/// in time. The list is still complete without it.
fn key_interceptors(
    senders: &ThreadSenders,
    received: Instant,
) -> Option<BTreeMap<ClientId, PluginId>> {
    let wait = key_interceptors_wait(received.elapsed());
    if wait.is_zero() {
        log::warn!("Listing plugins without key interceptors: no time left to ask the screen");
        return None;
    }
    let (reply, receiver) = std::sync::mpsc::channel();
    senders
        .send_to_screen(ScreenInstruction::ListKeyInterceptors { reply })
        .context("ask the screen for key interceptors")
        .and_then(|()| {
            receiver
                .recv_timeout(wait)
                .context("wait for the screen's key interceptors")
        })
        .to_log()
        .ok()
}

/// The effective keybindings of the last active client, or of the session when none is attached.
/// `key` keeps only that key.
fn plugin_keys(
    session_data: &RwLock<Option<SessionMetaData>>,
    session_state: &RwLock<SessionState>,
    key: Option<&str>,
) -> std::result::Result<PluginResponse, String> {
    let key = key
        .map(|key| {
            key.parse::<KeyWithModifier>()
                .map_err(|error| format!("invalid key {key:?}: {error}"))
        })
        .transpose()?;
    // Lock order: `session_data`, then `session_state`, as attaching does. Never the other way.
    // Holding the first across both reads keeps the chosen client's configuration in place.
    let session = session_data
        .read()
        .map_err(|_| "Session data is unavailable".to_owned())?;
    let configuration = &session
        .as_ref()
        .ok_or("Session is not ready for plugin requests")?
        .session_configuration;
    // Detaching removes a client's configuration before the client itself, so pick only among
    // clients that still have one.
    let client = session_state
        .read()
        .map_err(|_| "Session state is unavailable".to_owned())?
        .pick_interactive_client(|client| configuration.has_client(client));
    Ok(PluginResponse {
        key_bindings: Some(configuration.key_bindings(client, key.as_ref())),
        ..Default::default()
    })
}

macro_rules! send_to_screen_or_retry_queue {
    ($senders:expr_2021, $message:expr_2021, $instruction: expr_2021, $retry_queue:expr_2021) => {{
        match $senders.as_ref() {
            Some(senders) => senders.send_to_screen($message),
            None => {
                log::warn!("Server not ready, trying to place instruction in retry queue...");
                if let Some(retry_queue) = $retry_queue.as_mut() {
                    retry_queue.push_back($instruction);
                }
                Ok(())
            },
        }
    }};
}

fn subscribe_to_events(
    senders: Option<&ThreadSenders>,
    os_input: &dyn ServerOsApi,
    client_id: ClientId,
    instruction: ClientToServerMsg,
    retry_queue: Option<&mut VecDeque<ClientToServerMsg>>,
) -> Result<()> {
    let ClientToServerMsg::SubscribeToEvents {
        ref event_types,
        ref options,
    } = instruction
    else {
        unreachable!("event subscription handler");
    };
    let lifecycle = event_types.iter().any(|t| t == "agent_lifecycle");
    if !lifecycle && options != &yinz_ipc::ipc::EventSubscription::default() {
        os_input
            .send_to_client(
                client_id,
                ServerToClientMsg::LogError {
                    lines: vec!["lifecycle filters require --event-type agent_lifecycle".into()],
                },
            )
            .context("reject event filters")?;
        return Ok(());
    }
    let Some(senders) = senders else {
        if let Some(retry_queue) = retry_queue {
            retry_queue.push_back(instruction);
        }
        return Ok(());
    };
    let event_types: Vec<_> = event_types
        .iter()
        .filter(|t| *t != "agent_lifecycle")
        .cloned()
        .collect();
    if lifecycle {
        senders
            .send_to_screen(ScreenInstruction::SubscribeAgentEvents(
                client_id,
                options.clone(),
            ))
            .context("subscribe to agent events")?;
    }
    if lifecycle && event_types.is_empty() {
        return Ok(());
    }
    senders
        .send_to_plugin(PluginInstruction::SubscribeCliClientToEvents {
            client_id,
            event_types,
        })
        .context("subscribe to CLI events")?;
    Ok(())
}

/// Whether the screen queue took a report, or a released source sealed its reports for the
/// replacement and the reporter must send it there instead.
#[derive(Debug, PartialEq, Eq)]
enum Enqueued {
    Queued,
    Sealed,
}

fn enqueue_agent_report(
    senders: Option<&ThreadSenders>,
    report: yinz_types::agent::report::AgentReport,
    accepted_at: std::time::Instant,
) -> Result<Enqueued> {
    yinz_agent_runtime::report::validate_report(&report)?;
    let senders = senders.context("no session for report")?;
    // Hold the seal across the enqueue, so a report accepted here precedes the screen's
    // seal marker. The screen queue is unbounded, so the send cannot block.
    let sealed = senders
        .agent_reports_sealed
        .lock()
        .map_err(|_| anyhow!("agent report seal poisoned"))?;
    if *sealed {
        return Ok(Enqueued::Sealed);
    }
    // AgentReport is a required delivery: the client is acknowledged only after the enqueue
    // succeeds, even during shutdown.
    senders
        .send_to_screen(ScreenInstruction::AgentReport(report, accepted_at))
        .context("screen report queue closed")?;
    Ok(Enqueued::Queued)
}

fn accept_agent_report(
    senders: Option<&ThreadSenders>,
    report: yinz_types::agent::report::AgentReport,
    reply: impl FnOnce(ServerToClientMsg) -> Result<()>,
) -> Result<()> {
    let accepted_at = std::time::Instant::now();
    let session_name = senders
        .map(|senders| senders.session.current())
        .unwrap_or_default();
    let log = senders
        .and_then(|senders| senders.context().ok())
        .map(|context| context.paths.agent_environment().report_log());
    let trace = yinz_agent_runtime::report::report_diagnostics(&report, &session_name, log);
    if trace.enabled {
        trace.record("acceptance", Duration::ZERO, "enter");
    }
    let report_id = report.report_id.clone();
    let result = enqueue_agent_report(senders, report, accepted_at);
    let message = match &result {
        Ok(Enqueued::Queued) => ServerToClientMsg::AgentReportAccepted { report_id },
        Ok(Enqueued::Sealed) => ServerToClientMsg::AgentReportRetry { report_id },
        Err(_) => ServerToClientMsg::LogError {
            lines: vec!["report queue unavailable".into()],
        },
    };
    let reply_result = reply(message).context("reply to agent report");
    trace.record(
        "acceptance",
        accepted_at.elapsed(),
        match (&result, &reply_result) {
            (Ok(Enqueued::Queued), Ok(())) => "ok",
            (Ok(Enqueued::Sealed), Ok(())) => "sealed",
            _ => "error",
        },
    );
    reply_result
}

/// How long the same chord-inferred modifier set is allowed to stand before it is restated.
///
/// Refresh inferred holds often enough to beat the status bar's shortest timeout
/// (`ALT_HINT_WINDOW_MS`, 3s) without queuing a plugin update on every keystroke.
const INFERRED_MODIFIERS_REPEAT_INTERVAL: Duration = Duration::from_secs(1);

/// Whether this chord's modifiers are worth telling the plugins about, recording the report in
/// `last` when they are.
///
/// A change is always news. An unchanged set is news again only once the interval has run out -
/// and a suppressed chord deliberately does not move the recorded instant, so the interval is
/// measured from the last report actually sent rather than sliding forward with every keystroke.
fn should_report_inferred_modifiers(
    last: &mut Option<(BTreeSet<KeyModifier>, Instant)>,
    modifiers: &BTreeSet<KeyModifier>,
    now: Instant,
) -> bool {
    let is_news = match last {
        Some((previous, sent_at)) => {
            previous != modifiers
                || now.duration_since(*sent_at) >= INFERRED_MODIFIERS_REPEAT_INTERVAL
        },
        None => true,
    };
    if is_news {
        *last = Some((modifiers.clone(), now));
    }
    is_news
}

fn legacy_lf_key(session: &SessionMetaData, client_id: ClientId) -> KeyWithModifier {
    let ctrl_j = KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier();
    let mode = session
        .current_input_modes
        .get(&client_id)
        .copied()
        .unwrap_or_else(|| {
            session
                .session_configuration
                .get_client_default_input_mode(&client_id)
        });
    let bound = session
        .session_configuration
        .get_client_keybinds(&client_id)
        .get_actions_for_key_in_mode(&mode, &ctrl_j)
        .is_some_and(|actions| !actions.is_empty());
    if bound {
        ctrl_j
    } else {
        KeyWithModifier::new(BareKey::Enter)
    }
}

/// The key of a lone write.
fn written_key(actions: &[Action]) -> Option<KeyWithModifier> {
    match actions {
        [Action::Write {
            key_with_modifier, ..
        }] => key_with_modifier.clone(),
        _ => None,
    }
}

fn resolve_client_paste(
    action: Action,
    is_cli_client: bool,
    session: &SessionMetaData,
    client_id: ClientId,
) -> Vec<Action> {
    let Action::Paste {
        chars,
        pane_id: None,
    } = action
    else {
        return vec![action];
    };
    if is_cli_client {
        return vec![Action::Paste {
            chars,
            pane_id: None,
        }];
    }
    let mode = if session.key_passthrough_clients.contains_key(&client_id) {
        InputMode::Normal
    } else {
        session
            .current_input_modes
            .get(&client_id)
            .copied()
            .unwrap_or_else(|| {
                session
                    .session_configuration
                    .get_client_default_input_mode(&client_id)
            })
    };
    let input = chars.into_bytes();
    match mode {
        InputMode::Normal | InputMode::Locked => {
            // Keep the markers separate: panes drop them when bracketed paste is disabled,
            // and plugin panes use them to collect one paste event. Write also preserves
            // synchronized input and the client-input completion barrier.
            [b"\x1b[200~".to_vec(), input, b"\x1b[201~".to_vec()]
                .into_iter()
                .map(|bytes| Action::Write {
                    key_with_modifier: None,
                    bytes,
                    is_kitty_keyboard_protocol: false,
                })
                .collect()
        },
        InputMode::EnterSearch => vec![Action::SearchInput { input }],
        InputMode::RenameTab => vec![Action::TabNameInput { input }],
        InputMode::RenamePane => vec![Action::PaneNameInput { input }],
        _ => vec![],
    }
}

fn provisional_opening(
    instruction: &ClientToServerMsg,
) -> Option<Option<yinz_types::update_client::NativeGrant>> {
    use yinz_types::update_client::NativeGrant;
    match instruction {
        ClientToServerMsg::FirstClientConnected { cli_assets }
        | ClientToServerMsg::AttachClient { cli_assets, .. }
            if crate::update::unadmitted_native_resume(cli_assets) =>
        {
            Some((|| {
                let (operation, source_client) = cli_assets.update_resume.as_ref()?;
                Some(NativeGrant {
                    revision: cli_assets.native_update?,
                    operation: operation.clone(),
                    source_client: *source_client,
                    claim: cli_assets.native_resume.clone()?,
                })
            })())
        },
        ClientToServerMsg::NativeUpdateControl(_) | ClientToServerMsg::RefusedNativeUpdate => {
            Some(None)
        },
        _ => None,
    }
}

fn route_provisional(
    owner: ClientId,
    grant: Option<yinz_types::update_client::NativeGrant>,
    state: &RwLock<SessionState>,
    mut os: Box<dyn ServerOsApi>,
    server: &SenderWithContext<ServerInstruction>,
    receiver: &mut IpcReceiverWithContext<ClientToServerMsg>,
) -> Result<()> {
    use yinz_bus::native_update::Request;

    let (transport, wake) = {
        let mut state = state
            .write()
            .to_anyhow()
            .context("classify provisional transport")?;
        if !state.attachments.owns_attachment(owner) {
            return Ok(());
        }
        let result = os.classify_provisional(owner);
        // Even an unavailable writer must not take the ordinary detach path.
        state.clients.remove(&owner);
        match result {
            Ok(transport) => {
                state.provisional.insert(owner, transport.clone());
                (transport, state.provisional_wake.clone())
            },
            Err(error) => {
                state.attachments.retire_attachment(owner);
                drop(state);
                os.remove_client(owner)
                    .context("close unavailable provisional writer")
                    .non_fatal();
                Err::<(), _>(error)
                    .context("initialize provisional writer")
                    .non_fatal();
                return Ok(());
            },
        }
    };
    let result = (|| -> Result<()> {
        receiver
            .set_recv_timeout(None)
            .context("clear provisional opening timeout")?;
        let has_claim = grant.is_some();
        server
            .send_required(ServerInstruction::NativeUpdate(Request::Open {
                owner,
                grant,
            }))
            .context("request provisional admission")?;
        loop {
            match receiver.recv_attachment_request(None) {
                Ok(IpcRecv::Msg(ClientToServerMsg::NativeUpdateControl(request), _))
                    if has_claim =>
                {
                    server
                        .send_required(ServerInstruction::NativeUpdate(Request::Control {
                            owner,
                            request,
                        }))
                        .context("route provisional control")?;
                },
                Ok(IpcRecv::Eof) | Err(_) => break,
                Ok(IpcRecv::Msg(message, _))
                    if has_claim && provisional_opening(&message).is_some() =>
                {
                    break
                },
                // Nothing else on this socket reaches the ordinary instruction dispatcher.
                _ => {},
            }
        }
        Ok(())
    })();
    transport.abort();
    if let Some(wake) = wake {
        let _ = wake.try_send(());
    }
    result.non_fatal();
    Ok(())
}

/// Tell the screen how many of a connection's inputs are done with. Before the session is
/// published there is nobody to tell, and the next input's count covers this one.
fn report_handled_input(
    session_data: &RwLock<Option<SessionMetaData>>,
    client_id: ClientId,
    count: u64,
) -> Result<()> {
    let session = session_data
        .read()
        .to_anyhow()
        .context("read session for handled input")?;
    let Some(session) = session.as_ref() else {
        return Ok(());
    };
    session
        .senders
        .send_to_screen(ScreenInstruction::InputHandled { client_id, count })
        .context("report handled input")
}

pub(crate) fn route_thread_main(
    session_data: Arc<RwLock<Option<SessionMetaData>>>,
    session_state: Arc<RwLock<SessionState>>,
    os_input: Box<dyn ServerOsApi>,
    to_server: SenderWithContext<ServerInstruction>,
    mut receiver: IpcReceiverWithContext<ClientToServerMsg>,
    client_id: ClientId,
    first_message_timeout: Duration,
) -> Result<()> {
    let mut retry_queue = VecDeque::new();
    // The last chord-inferred modifier set reported to the plugins for this connection, and when.
    // Per connection rather than per message, which is what lets the rate limit hold across a
    // burst of chords - see `should_report_inferred_modifiers`.
    let mut last_inferred_modifiers: Option<(BTreeSet<KeyModifier>, Instant)> = None;
    let err_context = || format!("failed to handle instruction for client {client_id}");
    let output_sealed = |error: &anyError| {
        matches!(
            error.downcast_ref::<YinzError>(),
            Some(YinzError::NativeOutputSealed { .. })
        )
    };
    let mut seen_cli_pipes = HashSet::new();
    let mut consecutive_malformed_messages_received = 0;
    let mut handled_inputs: u64 = 0;
    // Until the peer has said something the read is bounded, so that a
    // connection which is never going to speak does not hold its thread and
    // its connection slot for the life of the server. See
    // `FIRST_CLIENT_MESSAGE_TIMEOUT` for why only the first read is bounded.
    let mut received_first_message = false;
    // Whether this client was told that a session update discards its input.
    let mut reported_update_pause = false;
    // When this client's input stops waiting for the initial tabs. One deadline for all of it: if
    // no tab ever opens, each key must not wait anew.
    let mut type_ahead_deadline: Option<Instant> = None;
    // Whether input was discarded because no tab was there to take it, and whether the user was
    // told.
    let mut discarded_type_ahead = false;
    let mut reported_type_ahead_loss = false;
    receiver
        .set_recv_timeout(Some(first_message_timeout))
        .with_context(|| format!("failed to bound the first read from client {client_id}"))
        .non_fatal();
    let opening_deadline = Instant::now() + first_message_timeout;
    let failure = 'route_loop: loop {
        let received = match receiver
            .recv_attachment_request((!received_first_message).then_some(opening_deadline))
        {
            Ok(received) => received,
            Err(_) => {
                os_input
                    .send_to_client(
                        client_id,
                        ServerToClientMsg::Exit {
                            exit_reason: ExitReason::Error(
                                "Invalid attachment generation on native render offer".into(),
                            ),
                        },
                    )
                    .with_context(err_context)
                    .non_fatal();
                break 'route_loop None;
            },
        };
        match received {
            received @ (IpcRecv::Malformed
            | IpcRecv::Msg(
                ClientToServerMsg::RetiredPlugin(_)
                | ClientToServerMsg::RetiredArrangePanesByProject,
                _,
            )) => {
                consecutive_malformed_messages_received += 1;
                if consecutive_malformed_messages_received == 1 {
                    log::error!("Received an unreadable message from client {client_id}.");
                }
                if consecutive_malformed_messages_received >= MAX_CONSECUTIVE_MALFORMED_MESSAGES {
                    log::error!("Client sent over {MAX_CONSECUTIVE_MALFORMED_MESSAGES} consecutive unreadable messages, the connection has desynchronised - logging client out");
                    os_input
                        .send_to_client(
                            client_id,
                            ServerToClientMsg::Exit {
                                exit_reason: ExitReason::Error(
                                    "The connection to this client desynchronised.".to_string(),
                                ),
                            },
                        )
                        .with_context(err_context)
                        .non_fatal();
                    break 'route_loop None;
                }
                thread::sleep(MALFORMED_MESSAGE_BACKOFF);
                if matches!(received, IpcRecv::Malformed) {
                    continue 'route_loop;
                }
                let is_watcher = match session_state
                    .read()
                    .to_anyhow()
                    .context("access routed session state")
                {
                    Ok(state) => state.is_watcher(&client_id),
                    Err(error) => break 'route_loop Some(error),
                };
                if !is_watcher {
                    os_input.send_to_client(client_id, ServerToClientMsg::LogError {
                        lines: vec![match received {
                            IpcRecv::Msg(ClientToServerMsg::RetiredPlugin(reason), _) => reason,
                            _ => "Arrange panes by project was removed. Use a yinz client that matches the server version.".into(),
                        }],
                    }).with_context(err_context).non_fatal();
                }
            },
            IpcRecv::Msg(instruction, err_ctx) => {
                if let Some(grant) = provisional_opening(&instruction) {
                    if !received_first_message {
                        return route_provisional(
                            client_id,
                            grant,
                            &session_state,
                            os_input,
                            &to_server,
                            &mut receiver,
                        );
                    }
                    // An already-classified socket retains its ordinary cleanup responsibility.
                    break 'route_loop None;
                }
                consecutive_malformed_messages_received = 0;
                yinz_runtime::errors::update_thread_ctx(&err_ctx);
                if !received_first_message {
                    received_first_message = true;
                    receiver
                        .set_recv_timeout(None)
                        .with_context(|| {
                            format!("failed to lift the read deadline for client {client_id}")
                        })
                        .non_fatal();
                }

                let mut handle_instruction = |instruction: ClientToServerMsg,
                                              mut retry_queue: Option<
                    &mut VecDeque<ClientToServerMsg>,
                >|
                 -> Result<bool> {
                    let received = Instant::now();
                    if os_input.native_drain(client_id).is_some() {
                        match instruction {
                            ClientToServerMsg::RenderFrameAck { seq } => to_server
                                .send_required(ServerInstruction::NativeFrameAck(client_id, seq))
                                .with_context(err_context)?,
                            ClientToServerMsg::ClientExited | ClientToServerMsg::SignalQuit => {
                                return Ok(true)
                            },
                            _ => {},
                        }
                        return Ok(false);
                    }
                    let published_senders = || {
                        session_data
                            .read()
                            .to_anyhow()
                            .with_context(err_context)
                            .to_log()
                            .ok()
                            .and_then(|r| r.as_ref().map(|r| r.senders.clone()))
                    };
                    let mut senders = published_senders();
                    // A client reads the terminal from the moment it starts, so its user can type
                    // before there is a pane to type into. Hold that input here, as the tty of a
                    // plain shell would: every client has its own route, so what follows on this
                    // connection keeps its order, and nothing that startup does before the tabs are
                    // laid out needs a client's answer. Everything below then sees the session,
                    // and this attachment, as they are once the wait is over. Input that could
                    // confirm a command nobody has seen yet is discarded instead. The keys that
                    // detach do not wait, so that a session whose tabs never open can be left.
                    let takes_input = |senders: &ThreadSenders| {
                        !senders
                            .initial_layout_pending
                            .load(std::sync::atomic::Ordering::Acquire)
                    };
                    let mut discard_input = false;
                    if instruction.is_counted_input()
                        && !senders.as_ref().is_some_and(takes_input)
                        && !needs_no_pane(&instruction, client_id, &session_data)
                        && !session_state
                            .read()
                            .to_anyhow()
                            .context("access routed session state")?
                            .is_watcher(&client_id)
                    {
                        let deadline = *type_ahead_deadline
                            .get_or_insert_with(|| Instant::now() + SESSION_READY_WAIT);
                        discard_input =
                            !wait_for_session_until(deadline, &session_data, takes_input, || {
                                to_server.is_shutting_down()
                                    || session_state
                                        .read()
                                        .is_ok_and(|state| state.opening_asks_to_run)
                            });
                        senders = published_senders();
                    }
                    if !session_state
                        .read()
                        .to_anyhow()
                        .context("check routed attachment")?
                        .attachments
                        .owns_attachment(client_id)
                    {
                        return Ok(true);
                    }
                    let mut should_break = false;
                    if discard_input && !discarded_type_ahead && !to_server.is_shutting_down() {
                        discarded_type_ahead = true;
                        log::warn!("discarding what client {client_id} types until a tab opens");
                    }
                    // The screen keeps the notice until it has a client to show it to. A session
                    // that is not published yet has no screen, so then this waits as well.
                    if discarded_type_ahead
                        && !reported_type_ahead_loss
                        && let Some(senders) = &senders
                    {
                        reported_type_ahead_loss = true;
                        senders
                            .send_to_screen(ScreenInstruction::Notify(
                                "What you typed before the first tab opened was discarded.".into(),
                                None,
                                None,
                                None,
                            ))
                            .context("explain input discarded during startup")
                            .non_fatal();
                    }
                    if discard_input {
                        return Ok(false);
                    }

                    if let ClientToServerMsg::AgentReport(report) = instruction {
                        accept_agent_report(senders.as_ref(), report, |reply| {
                            os_input.send_to_client(client_id, reply)
                        })
                        .non_fatal();
                        // The route-loop cleanup removes this connection exactly once.
                        return Ok(true);
                    }

                    // Check if this is a watcher client and ignore input messages
                    let is_watcher = session_state
                        .read()
                        .to_anyhow()
                        .context("access routed session state")?
                        .is_watcher(&client_id);
                    if is_watcher {
                        if let ClientToServerMsg::NativeRenderRequest(request) = instruction {
                            to_server
                                .send_required(ServerInstruction::NativeRenderRequest(
                                    client_id, request,
                                ))
                                .with_context(err_context)?;
                            return Ok(false);
                        }
                        let should_exit = match &instruction {
                            ClientToServerMsg::SignalQuit => true,
                            ClientToServerMsg::Key { key, .. } => {
                                (key.bare_key == BareKey::Char('q')
                                    && key.key_modifiers.contains(&KeyModifier::Ctrl))
                                    || key.bare_key == BareKey::Esc
                                    || (key.bare_key == BareKey::Char('c')
                                        && key.key_modifiers.contains(&KeyModifier::Ctrl))
                            },
                            ClientToServerMsg::Action { action, .. } => {
                                matches!(action, Action::Quit | Action::Detach)
                            },
                            _ => false,
                        };
                        if should_exit {
                            os_input
                                .send_to_client(
                                    client_id,
                                    ServerToClientMsg::Exit {
                                        exit_reason: ExitReason::Normal,
                                    },
                                )
                                .with_context(err_context)
                                .non_fatal();
                            senders
                                .as_ref()
                                .map(|s| {
                                    s.send_to_screen(ScreenInstruction::RemoveWatcherClient(
                                        client_id,
                                    ))
                                })
                                .transpose()
                                .with_context(err_context)
                                .non_fatal();
                            return Ok(true);
                        }
                        match &instruction {
                            ClientToServerMsg::SixelSupport { supported } => {
                                send_to_screen_or_retry_queue!(
                                    senders,
                                    ScreenInstruction::SetSixelSupport {
                                        client_id,
                                        supported: *supported
                                    },
                                    instruction.clone(),
                                    retry_queue
                                )
                                .with_context(err_context)?;
                            },
                            ClientToServerMsg::WindowVisibility { visible } => {
                                to_server
                                    .send_required(ServerInstruction::WindowVisibility {
                                        client_id,
                                        visible: *visible,
                                    })
                                    .with_context(err_context)?;
                            },
                            ClientToServerMsg::RequestRepaint => {
                                send_to_screen_or_retry_queue!(
                                    senders,
                                    ScreenInstruction::RequestRepaint(client_id),
                                    instruction.clone(),
                                    retry_queue
                                )
                                .with_context(err_context)?;
                            },
                            ClientToServerMsg::TerminalResize { new_size } => {
                                // For watchers: send size to Screen for rendering adjustments, but
                                // this does not affect the screen size
                                send_to_screen_or_retry_queue!(
                                    senders,
                                    ScreenInstruction::WatcherTerminalResize(client_id, *new_size),
                                    instruction.clone(),
                                    retry_queue
                                )
                                .with_context(err_context)?;
                            },
                            _ => {
                                // Ignore all input from watcher clients
                            },
                        }
                        // don't do anything else for watchers
                        return Ok(false);
                    }

                    // Workers run before the session is published, so a client can see the
                    // session working and send one of these requests too early. The initial tabs
                    // open after publication, and until then the plugin thread would answer as if
                    // the layout had no plugins. Startup never waits for a router, so waiting here
                    // cannot hold it up. Teardown also unpublishes the session, and then there is
                    // nothing to wait for. Reports and agent control are not included: hooks must
                    // not be delayed, and agent control requests carry deadlines and report
                    // unavailability as an outcome.
                    //
                    // A CLI action waits as well, and for the initial tabs, so that a new tab does
                    // not come before those of the layout. It is refused only if no session is
                    // published by then: a remote bootstrap, also of 0.1.2 and 0.1.3, asks for the
                    // panes until it gets an answer, but gives up at an error. An adoption does not
                    // wait. The session that sent the pane takes it back when its own wait is over,
                    // and a late adoption could then claim it too.
                    let waits_for_startup = match &instruction {
                        ClientToServerMsg::PluginRequest { .. }
                        | ClientToServerMsg::DataRequest { .. } => true,
                        ClientToServerMsg::Action {
                            action,
                            is_cli_client,
                            ..
                        } => {
                            *is_cli_client
                                && !matches!(
                                    action,
                                    Action::AdoptPane { .. } | Action::AdoptTab { .. }
                                )
                        },
                        _ => false,
                    };
                    let senders = if waits_for_startup {
                        let needs_tabs =
                            !matches!(&instruction, ClientToServerMsg::DataRequest { .. });
                        let ready = |senders: &ThreadSenders| {
                            !needs_tabs
                                || !senders
                                    .initial_tabs_pending
                                    .load(std::sync::atomic::Ordering::Acquire)
                        };
                        if senders.as_ref().is_some_and(ready) {
                            senders
                        } else if wait_for_session_unless(&session_data, ready, || {
                            to_server.is_shutting_down()
                        }) {
                            published_senders()
                        } else {
                            None
                        }
                    } else {
                        senders
                    };

                    if matches!(
                        &instruction,
                        ClientToServerMsg::Key { .. } | ClientToServerMsg::Text(_)
                    ) {
                        session_state
                            .write()
                            .to_anyhow()
                            .context("tracking active client")?
                            .set_last_active_client(client_id);
                    }
                    if let ClientToServerMsg::Key { key, .. } = &instruction
                        && (key.bare_key != yinz_types::keys::BareKey::Esc
                            || !key.has_no_modifiers())
                        && let Some(senders) = &senders
                    {
                        senders
                            .send_to_screen(ScreenInstruction::ResetAgentEscape(client_id))
                            .non_fatal();
                    }
                    let Some(instruction) = crate::locked_escape::prepare_input(
                        instruction,
                        &session_data,
                        &to_server,
                        client_id,
                    )?
                    else {
                        return Ok(false);
                    };
                    // The offset goes ahead to the screen, and the event takes the route of one
                    // without an offset.
                    let instruction = match instruction {
                        ClientToServerMsg::Mouse { event, offset } => {
                            if let Some(senders) = &senders {
                                senders
                                    .send_to_screen(ScreenInstruction::PointerOffset(
                                        client_id, event, offset,
                                    ))
                                    .context("route pointer offset")
                                    .non_fatal();
                            }
                            ClientToServerMsg::Action {
                                action: Action::MouseEvent { event },
                                terminal_id: None,
                                client_id: None,
                                is_cli_client: false,
                            }
                        },
                        instruction => instruction,
                    };
                    if senders.as_ref().is_some_and(|senders| {
                        senders
                            .session_update_quiesced
                            .load(std::sync::atomic::Ordering::Acquire)
                    }) && matches!(
                        &instruction,
                        ClientToServerMsg::Key { .. }
                            | ClientToServerMsg::Paste(_)
                            | ClientToServerMsg::Text(_)
                            | ClientToServerMsg::AgentControl(_)
                            | ClientToServerMsg::PluginRequest { .. }
                    ) {
                        os_input.send_to_client(client_id,ServerToClientMsg::LogError {lines:vec!["Session update is transferring terminals; retry after it finishes".into()]}).context("refuse input during session handoff")?;
                        // The client only logs that, so tell whoever is typing once.
                        if matches!(
                            &instruction,
                            ClientToServerMsg::Key { .. }
                                | ClientToServerMsg::Paste(_)
                                | ClientToServerMsg::Text(_)
                        ) && !std::mem::replace(&mut reported_update_pause, true)
                            && let Some(senders) = &senders
                        {
                            senders
                                .send_to_screen(ScreenInstruction::Notify(
                                    "Yinz is updating this session. What you type is discarded until it finishes.".into(),
                                    None,
                                    None,
                                    None,
                                ))
                                .context("explain input refused by a session update")
                                .non_fatal();
                        }
                        return Ok(false);
                    }
                    if matches!(
                        &instruction,
                        ClientToServerMsg::Key { .. }
                            | ClientToServerMsg::Paste(_)
                            | ClientToServerMsg::Text(_)
                    ) {
                        // Accepted input ends the pause; a later one is worth a new notice.
                        reported_update_pause = false;
                    }
                    match instruction {
                        ClientToServerMsg::NativeUpdateControl(_) | ClientToServerMsg::RefusedNativeUpdate => {
                            return Ok(true);
                        },
                        ClientToServerMsg::UpdateReply(reply) => {
                            to_server.send_required(ServerInstruction::UpdateReply(client_id, reply)).context("route client update reply")?;
                        },
                        ClientToServerMsg::NativeTransition(request) => {
                            to_server.send_required(ServerInstruction::NativeTransition { client: client_id, request }).context("route native transition request")?;
                        },
                        ClientToServerMsg::SessionUpdate(request) => {
                            if senders.is_none() && !matches!(request.command, yinz_types::session_update::Command::Identity) { wait_for_session_to_be_ready(&session_data); }
                            let reply = crate::update::handle(request, client_id, &session_state, &session_data);
                            os_input.send_to_client(client_id, ServerToClientMsg::SessionUpdateReply(reply)).context("answer update coordinator")?;
                        },
                        ClientToServerMsg::SessionReply(reply) => {
                            to_server.send_required(ServerInstruction::SessionReply(client_id, reply)).context("route client session reply")?;
                        },
                        ClientToServerMsg::AgentControl(request) => {
                            use yinz_types::agent::control::{AgentOutcome, AgentResponse};
                            if matches!(&request, yinz_types::agent::control::AgentRequest::Launch { .. } | yinz_types::agent::control::AgentRequest::LaunchStatus { .. } | yinz_types::agent::control::AgentRequest::Spawn { .. } | yinz_types::agent::control::AgentRequest::SpawnNewProject { .. } | yinz_types::agent::control::AgentRequest::CreateProject { .. } | yinz_types::agent::control::AgentRequest::List { project: Some(_) } | yinz_types::agent::control::AgentRequest::Usage { .. }) {
                            let assets = session_data.read().to_anyhow().context("read session for agent control")?.as_ref().map(|session| {
                                (session.senders.clone(), session.data_access.clone())
                            });
                            let response = if let Some((senders, data_access)) = assets {
                                let active_client = session_state.read().to_anyhow().context("read active client for agent control")?.get_last_active_client().unwrap_or(client_id);
                                yinz_plugin_host::control_agent(request, active_client, &senders, &data_access)
                            } else {
                                AgentResponse::new(AgentOutcome::StatusUnavailable)
                            };
                            os_input.send_to_client(client_id, ServerToClientMsg::AgentControl(response)).context("reply to agent control")?;
                            } else if let Some(senders) = &senders {
                                senders.send_to_screen(ScreenInstruction::AgentControl(request, client_id)).context("route agent control to screen")?;
                            } else {
                                os_input.send_to_client(client_id, ServerToClientMsg::AgentControl(AgentResponse::new(AgentOutcome::StatusUnavailable))).context("reply to unavailable agent control")?;
                            }
                        },
                        ClientToServerMsg::PluginRequest { request_id, request } => {
                            let result = if senders.is_some() && request.operation == PluginOperation::Keys {
                                plugin_keys(&session_data, &session_state, request.target.as_deref())
                            } else if let Some(senders) = &senders {
                                let list = request.operation == PluginOperation::List;
                                let (reply, receiver) = std::sync::mpsc::channel();
                                senders.send_to_plugin(PluginInstruction::PluginRequest { request, client_id, reply }).context("route CLI plugin request")?;
                                let mut result = receiver.recv_timeout(std::time::Duration::from_secs(30))
                                    .unwrap_or_else(|_| Err("Plugin request outcome unknown; read before retrying a mutation".into()));
                                if list && let Ok(response) = &mut result {
                                    response.key_interceptors = key_interceptors(senders, received);
                                }
                                result
                            } else {
                                Err("Session is not ready for plugin requests".into())
                            };
                            os_input.send_to_client(client_id, ServerToClientMsg::PluginResponse { request_id, result }).context("reply to CLI plugin request")?;
                        },
                        ClientToServerMsg::DataRequest { request_id, request } => {
                            let quiesced = senders.as_ref().is_some_and(|senders| senders.session_update_quiesced.load(std::sync::atomic::Ordering::Acquire));
                            let result = if quiesced && matches!(&request, yinz_types::cli::DataRequest::Apply {..}) {
                                Err("Session update has paused persisted writes; retry after it finishes".into())
                            } else if let Some(senders) = &senders {
                                let (reply, receiver) = std::sync::mpsc::channel();
                                senders.send_to_plugin(PluginInstruction::DataRequest { request, reply }).context("route CLI data request")?;
                                receiver.recv_timeout(std::time::Duration::from_secs(30))
                                    .unwrap_or_else(|_| Err("Data request outcome unknown; read before retrying a mutation".into()))
                            } else {
                                Err("Session is not ready for data requests".into())
                            };
                            os_input.send_to_client(client_id, ServerToClientMsg::DataResponse { request_id, result }).context("reply to CLI data request")?;
                        },
                        ClientToServerMsg::AgentReport(_) => unreachable!("handled before action dispatch"),
                        ClientToServerMsg::Text(text) => {
                            if let Some(senders) = &senders {
                                senders.send_to_screen(ScreenInstruction::ResetAgentEscape(client_id))
                                    .with_context(err_context)?;
                                senders.send_to_plugin(PluginInstruction::UserInput {
                                    client_id,
                                    action: Action::WriteChars { chars: text.clone() },
                                    terminal_id: None,
                                    cli_client_id: None,
                                }).with_context(err_context)?;
                                senders.send_to_plugin(PluginInstruction::Update(vec![(
                                    None, Some(client_id), Event::InputReceived,
                                )])).with_context(err_context)?;
                                let (completion_tx, completion_rx) = oneshot::channel();
                                senders.send_to_screen(ScreenInstruction::TextFromClient(
                                    text, client_id, Some(NotificationEnd::new_client_input(completion_tx)),
                                )).with_context(err_context)?;
                                wait_for_action_completion(completion_rx, "TextFromClient", false);
                            }
                        },
                        ClientToServerMsg::Paste(text) => {
                            if let Some(senders) = &senders {
                                senders.send_to_screen(ScreenInstruction::ResetAgentEscape(client_id))
                                    .with_context(err_context)?;
                                senders.send_to_plugin(PluginInstruction::UserInput {
                                    client_id,
                                    action: Action::Paste { chars: text.clone(), pane_id: None },
                                    terminal_id: None,
                                    cli_client_id: None,
                                }).with_context(err_context)?;
                                senders.send_to_plugin(PluginInstruction::Update(vec![(
                                    None, Some(client_id), Event::InputReceived,
                                )])).with_context(err_context)?;
                                let (completion_tx, completion_rx) = oneshot::channel();
                                senders.send_to_screen(ScreenInstruction::PasteFromClient(
                                    text, client_id, Some(NotificationEnd::new_client_input(completion_tx)),
                                )).with_context(err_context)?;
                                wait_for_action_completion(completion_rx, "PasteFromClient", false);
                            }
                        },
                        ClientToServerMsg::Key {
                            key,
                            raw_bytes,
                            is_kitty_keyboard_protocol,
                        } => {
                            // Legacy LF is Enter unless Ctrl-J is bound in the current mode.
                            // Resolve its identity before menus, modifiers and passthrough see it.
                            let key = if raw_bytes == [10] && !is_kitty_keyboard_protocol {
                                session_data.read().to_anyhow().context("access routed session state")?.as_ref()
                                    .map(|session| legacy_lf_key(session, client_id))
                                    .unwrap_or(key)
                            } else {
                                key
                            };
                            // Keep the original key for overlays when bindings replace it.
                            let key_for_overlay_check = key.clone();

                            // A chord is the only evidence of a held modifier most terminals
                            // ever give us: `Alt+n` says Alt was down when it was pressed, and
                            // nothing will say when it came back up. `is_live: false` is that
                            // caveat, and it is why the receiving plugin has to time the hold
                            // out itself. The precise signal, where the terminal reports the
                            // modifier key itself, arrives as its own message with `true`.
                            //
                            // Rate limited, because a broadcast is not free: it crosses the bus
                            // and takes a lock per plugin instance before anything is filtered,
                            // and an unchanged set restated on every keystroke buys a consumer
                            // nothing. See `should_report_inferred_modifiers`.
                            if !key.key_modifiers.is_empty()
                                && should_report_inferred_modifiers(
                                    &mut last_inferred_modifiers,
                                    &key.key_modifiers,
                                    Instant::now(),
                                )
                            {
                                senders.as_ref().map(|senders| {
                                    senders.send_to_plugin(PluginInstruction::Update(vec![(
                                        None,
                                        Some(client_id),
                                        Event::ModifiersHeld {
                                            modifiers: key.key_modifiers.clone(),
                                            is_live: false,
                                        },
                                    )]))
                                }).transpose().with_context(err_context).non_fatal();
                            }

                            // The read guard ends as a temporary in this expression so
                            // `route_action` runs without holding `session_data.read()` —
                            // see the doc comment on `route_action` for why this matters.
                            let dispatch_inputs =
                                session_data.read().to_anyhow().context("access routed session state")?.as_ref().and_then(|s| {
                                    let in_passthrough =
                                        s.key_passthrough_clients.contains_key(&client_id);
                                    if in_passthrough {
                                        return Some((
                                            s.senders.clone(),
                                            s.default_shell.clone(),
                                            vec![Action::Write {
                                                key_with_modifier: Some(key),
                                                bytes: raw_bytes,
                                                is_kitty_keyboard_protocol,
                                            }],
                                            None,
                                            s.input_layers.bypassed(client_id).held,
                                        ));
                                    }
                                    let (kb, im, dim) =
                                        s.get_client_keybinds_and_mode(&client_id)?;
                                    let layers =
                                        s.resolve_layer_key(client_id, kb, im, &key, &raw_bytes);
                                    let default_actions = kb
                                        .get_actions_for_key_in_mode_or_default_action(
                                            im,
                                            &key,
                                            raw_bytes,
                                            dim,
                                            is_kitty_keyboard_protocol,
                                        );
                                    let (actions, without_layers) = match layers.actions {
                                        Some(actions) => (actions, Some(default_actions)),
                                        None => (default_actions, None),
                                    };
                                    Some((
                                        s.senders.clone(),
                                        s.default_shell.clone(),
                                        actions,
                                        without_layers,
                                        layers.held,
                                    ))
                                });
                            if let Some((
                                senders,
                                default_shell,
                                mut actions,
                                without_layers,
                                mut held_keys,
                            )) = dispatch_inputs
                            {
                                // Only a single write retaining the original key can go straight
                                // to WriteCharacter. Other bindings may replace the key or run
                                // more actions after an overlay consumes it, so ask first.
                                let mut overlay_handled_key = false;
                                let from_layer = without_layers.is_some();
                                if from_layer || !matches!(actions.as_slice(), [Action::Write {
                                    key_with_modifier: Some(write_key), ..
                                }] if write_key == &key_for_overlay_check) {
                                    let reset_agent_escape = || {
                                        senders.send_to_screen(ScreenInstruction::ResetAgentEscape(client_id)).non_fatal();
                                    };
                                    // A layer's key may yet be written to a dialog's pane, whose
                                    // agent then needs to see a repeated Esc.
                                    if !from_layer {
                                        reset_agent_escape();
                                    }
                                    let (completion_tx, completion_rx) = oneshot::channel();
                                    let sent = senders.send_to_screen(
                                        ScreenInstruction::ContextMenuHandleKeyIfOpen {
                                            key: Some(key_for_overlay_check),
                                            // A plugin intercepting keys comes before the layers,
                                            // and gets the key that would be written without them.
                                            intercept_as: without_layers.as_deref().and_then(written_key),
                                            toggle_command_palette: actions.contains(&Action::ToggleCommandPalette),
                                            open_agents: actions.contains(&Action::OpenAgents),
                                            open_sessions: actions.contains(&Action::OpenSessions),
                                            client_id,
                                            completion: Some(NotificationEnd::new(completion_tx)),
                                        },
                                    );
                                    let mut answer = None;
                                    if sent.is_ok() {
                                        answer = wait_for_action_completion(
                                            completion_rx,
                                            "ContextMenuHandleKeyIfOpen",
                                            false,
                                        )
                                        .stdout_message;
                                        overlay_handled_key = answer.as_deref() == Some("true");
                                    }
                                    sent.with_context(err_context).non_fatal();
                                    match without_layers {
                                        // A focused dialog or picker comes before the layers too.
                                        Some(default_actions)
                                            if answer.as_deref()
                                                == Some(FOCUSED_DIALOG_WANTS_KEY) =>
                                        {
                                            actions = default_actions;
                                            // It is handled without layers, so it ends a sequence.
                                            held_keys = held_keys.map(|_| vec![]);
                                        },
                                        Some(_) => reset_agent_escape(),
                                        None => {},
                                    }
                                    if !overlay_handled_key && actions_dismiss_context_menu(&actions) {
                                        senders.send_to_screen(
                                            ScreenInstruction::CloseContextMenu(client_id),
                                        ).with_context(err_context).non_fatal();
                                    }
                                }
                                if !overlay_handled_key {
                                    // Before the actions run, since they can change the layers or
                                    // the mode. The lock ends with this statement.
                                    if let Some(keys) = held_keys {
                                        with_session_mut(&session_data, |session| {
                                            session.hold_layer_keys(client_id, keys)
                                        })
                                        .context("holding the keys of a sequence")?;
                                    }
                                    let leaves_clipboard_message =
                                        actions_leave_clipboard_message(&actions);
                                    // Never send the rest of a failed binding to the old pane.
                                    let mut only_mode_changes = false;
                                    for action in actions {
                                        if only_mode_changes
                                            && !matches!(action, Action::SwitchToMode { .. })
                                        {
                                            continue;
                                        }
                                        // Still route an empty override so Screen can report the refusal.
                                        if let Action::OverrideLayout { tabs, .. } = &action
                                            && tabs.is_empty()
                                        {
                                            only_mode_changes = true;
                                        }
                                        let opens_terminal = matches!(action,
                                            Action::NewPane { .. }
                                            | Action::NewStackedPane { .. }
                                            | Action::NewTiledPane { .. }
                                            | Action::NewFloatingPane { .. }
                                            | Action::NewInPlacePane { .. }
                                        );
                                        let unresolved_layout = action.unresolved_layout().map(|layout| {
                                            (layout.to_owned(), action.unresolved_layout_dir().map(std::path::Path::to_path_buf))
                                        });
                                        // Send user input to plugin thread for logging
                                        senders.send_to_plugin(PluginInstruction::UserInput {
                                                client_id,
                                                action: action.clone(),
                                                terminal_id: None,
                                                cli_client_id: None,
                                            }).with_context(err_context).non_fatal();

                                        let key_origin = if matches!(action, Action::KeybindPipe { .. }) {
                                            session_state.read().to_anyhow().context("check key origin")?
                                                .is_interactive(&client_id).then_some(client_id)
                                        } else {
                                            None
                                        };
                                        match yinz_routing::route_action_with_key_origin(
                                            action,
                                            client_id,
                                            None,
                                            None,
                                            senders.clone(),
                                            default_shell.clone(),
                                            Some(&mut seen_cli_pipes),
                                            Some(os_input.clone()),
                                            leaves_clipboard_message,
                                            ActionCaller::Interactive,
                                            key_origin,
                                        ) {
                                            Ok((route_action_should_break, completion)) => {
                                                if route_action_should_break {
                                                    should_break = true;
                                                }
                                                if let Some((layout, original_dir)) = unresolved_layout {
                                                    only_mode_changes = true;
                                                    if let Some(error) =
                                                        completion.and_then(|c| c.error_message)
                                                    {
                                                        // The file is read without the lock.
                                                        let layout_dir =
                                                            with_session(&session_data, |session| {
                                                                session
                                                                    .session_configuration
                                                                    .client_layout_dir(&client_id)
                                                            })
                                                            .context("finding the layouts of a key binding")
                                                            .to_log()
                                                            .ok()
                                                            .flatten()
                                                            .flatten();
                                                        let reason = explain_unresolved_layout(
                                                            error,
                                                            &layout,
                                                            original_dir.as_deref().or(layout_dir.as_deref()),
                                                        );
                                                        senders.send_to_screen(ScreenInstruction::Notify(
                                                            reason, None, None, None,
                                                        )).with_context(err_context).non_fatal();
                                                    }
                                                } else if opens_terminal
                                                    && let Some(result) = completion
                                                    && result.confirmed
                                                    && result.affected_pane_id.is_none()
                                                    && let Some(reason) = result.error_message
                                                {
                                                    only_mode_changes = true;
                                                    senders.send_to_screen(ScreenInstruction::Notify(
                                                        reason, None, None, None,
                                                    )).with_context(err_context).non_fatal();
                                                }
                                            },
                                            Err(e) => {
                                                log::error!("{}", e);
                                            },
                                        }
                                    }
                                }
                            }
                        },
                        ClientToServerMsg::Action {
                            action,
                            terminal_id: maybe_pane_id,
                            client_id: maybe_client_id,
                            is_cli_client,
                        } => {
                            let cli_client_id = client_id;
                            let client_id = if is_cli_client {
                                // A CLI connection has no focus, mode or tab of its own: actions
                                // such as move focus, switch mode or quit act for one interactive client.
                                let target = {
                                    let state = session_state.read().to_anyhow().context("access routed session state")?;
                                    if maybe_client_id.is_none() && matches!(action, Action::SwitchSession { .. } | Action::OpenSessions | Action::RunMacro { .. }) {
                                        state.cli_switch_target()
                                    } else {
                                        Some(state.cli_action_target(client_id, maybe_client_id))
                                    }
                                };
                                let Some(target) = target else {
                                    os_input.send_to_client(cli_client_id, ServerToClientMsg::LogError {
                                        lines: vec!["No window is showing this session. Return to its bookmark or attach to it, then retry the command.".into()],
                                    }).context("report missing window for CLI session action")?;
                                    return Ok(false);
                                };
                                target
                            } else {
                                match maybe_client_id {
                                    None => client_id,
                                    Some(address) => {
                                        let state = session_state.read().to_anyhow().context("resolve addressed client")?;
                                        let Some(target) = state.attachments.resolve_client(address) else { return Ok(false) };
                                        target
                                    },
                                }
                            };

                            // A CLI copy is one action rather than a key's batch, so its own
                            // `InputReceived` would precede the copy rather than clear it - but
                            // the rule is about the request that copies, not about how it arrived.
                            let action_leaves_clipboard_message = action.leaves_clipboard_message();

                            // The read guard ends as a temporary in this expression so
                            // `route_action` runs without holding `session_data.read()` —
                            // see the doc comment on `route_action` for why this matters.
                            let session_data_assets =
                                session_data.read().to_anyhow().context("access routed session state")?.as_ref().map(|s| {
                                    (
                                        s.senders.clone(),
                                        s.default_shell.clone(),
                                        resolve_client_paste(action, is_cli_client, s, client_id),
                                    )
                                });
                            if let Some((senders, default_shell, actions)) =
                                session_data_assets
                            {
                                for action in actions {
                                    senders.send_to_plugin(PluginInstruction::UserInput {
                                        client_id,
                                        action: action.clone(),
                                        terminal_id: maybe_pane_id,
                                        cli_client_id: is_cli_client.then_some(cli_client_id),
                                    }).with_context(err_context).non_fatal();
                                    // The session does not end before this has sent the answer.
                                    let is_blocking_command = action.waits_for_command();
                                    if is_blocking_command {
                                        session_state
                                            .write()
                                            .to_anyhow()
                                            .context("record a blocking command")?
                                            .blocking_commands
                                            .insert(cli_client_id);
                                    }
                                    match route_action(
                                        action,
                                        client_id,
                                        Some(cli_client_id),
                                        maybe_pane_id.map(PaneId::Terminal),
                                        senders.clone(),
                                        default_shell.clone(),
                                        Some(&mut seen_cli_pipes),
                                        Some(os_input.clone()),
                                        action_leaves_clipboard_message,
                                        // An interactive client's request is input: what it
                                        // sends next waits for the action.
                                        if is_cli_client {
                                            ActionCaller::Cli
                                        } else {
                                            ActionCaller::Interactive
                                        },
                                    ) {
                                        Ok(route_action_should_break) => {
                                            if route_action_should_break.0 {
                                                should_break = true;
                                            }
                                        },
                                        Err(e) => {
                                            log::error!("{}", e);
                                        },
                                    }
                                    if is_blocking_command {
                                        session_state
                                            .write()
                                            .to_anyhow()
                                            .context("record the end of a blocking command")?
                                            .blocking_commands
                                            .remove(&cli_client_id);
                                    }
                                }
                            } else if is_cli_client {
                                // The unblock alone would read as success, and a blocking command
                                // would wait on after it.
                                os_input.send_to_client(cli_client_id, ServerToClientMsg::LogError {
                                    lines: vec!["The session is still starting or is ending, so the action was not run".into()],
                                }).context("refuse a CLI action without a session")?;
                            }
                        },
                        ClientToServerMsg::RequestRepaint => {
                            send_to_screen_or_retry_queue!(senders.clone(), ScreenInstruction::RequestRepaint(client_id), instruction, retry_queue).with_context(err_context)?;
                        },
                        ClientToServerMsg::TerminalResize { new_size } => {
                            // Check if this is a watcher or regular client
                            if is_watcher {
                                // For watchers: send size to Screen for tracking, don't affect screen size
                                send_to_screen_or_retry_queue!(
                                    senders.clone(),
                                    ScreenInstruction::WatcherTerminalResize(client_id, new_size),
                                    instruction,
                                    retry_queue
                                )
                                .with_context(err_context)?;
                            } else {
                                // Per-tab sizing: Screen owns the client sizes. It records a
                                // resize that arrives before AddClient, but the layout only
                                // counts connected clients, so no session-level gating is
                                // needed. Before the session is published there is no screen
                                // to record it, so it waits in the retry queue.
                                send_to_screen_or_retry_queue!(
                                    senders.clone(),
                                    ScreenInstruction::RecomputeTabSize(client_id, new_size),
                                    instruction,
                                    retry_queue
                                )
                                .with_context(err_context)
                                .non_fatal();
                            }
                        },
                        ClientToServerMsg::TerminalPixelDimensions { pixel_dimensions } => {
                            to_server
                                .send_required(ServerInstruction::TerminalPixelDimensions {
                                    client_id,
                                    pixel_dimensions,
                                })
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::KittyGraphicsSupport { supported } => {
                            // A fast probe must not overtake FirstClientConnected/AttachClient.
                            to_server
                                .send_required(ServerInstruction::KittyGraphicsSupport {
                                    client_id,
                                    supported,
                                })
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::WindowVisibility { visible } => {
                            to_server
                                .send_required(ServerInstruction::WindowVisibility {
                                    client_id,
                                    visible,
                                })
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::KittyKeyboardSupport { supported } => {
                            to_server
                                .send_required(ServerInstruction::KittyKeyboardSupport {
                                    client_id,
                                    supported,
                                })
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::SynchronizedOutputSupport { supported } => {
                            // Through the server's main loop rather than straight to Screen, so
                            // that it keeps its place in the queue relative to this client's own
                            // `AttachClient` and `RemoveClient` - see the instruction's own note.
                            to_server
                                .send_required(ServerInstruction::SynchronizedOutputSupport {
                                    client_id,
                                    supported,
                                })
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::NativeRenderRequest(ref request) => {
                            to_server.send_required(ServerInstruction::NativeRenderRequest(client_id, request.clone())).with_context(err_context)?;
                        },
                        ClientToServerMsg::StructuredRenderSupport { supported } => {
                            to_server.send_required(ServerInstruction::StructuredRenderSupport { client_id, supported }).with_context(err_context)?;
                        },
                        ClientToServerMsg::RenderFrameAck { seq } => {
                            to_server.send_required(ServerInstruction::NativeFrameAck(client_id, seq)).with_context(err_context)?;
                        },
                        ClientToServerMsg::SixelSupport { supported } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::SetSixelSupport {
                                    client_id,
                                    supported
                                },
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::PaneMetrics(value) => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::PaneMetrics(client_id, value),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::PaneMouse(value) => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::PaneMouse(client_id, value),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::Mouse { .. } => {
                            unreachable!("mouse offset already separated")
                        },
                        ClientToServerMsg::PixelMotion(motion) => {
                            // Only the newest place matters, so it is not worth a retry.
                            if let Some(senders) = &senders {
                                senders
                                    .send_to_screen(ScreenInstruction::PixelMotion(
                                        client_id, motion,
                                    ))
                                    .with_context(err_context)?;
                            }
                        },
                        ClientToServerMsg::PaneTextSize(choice) => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::PaneTextSize(client_id, choice),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::TopRowCutout { columns } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::TopRowCutout(client_id, columns),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::PointerLeft => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::PointerLeft(client_id),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::AppPane(request) => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::AppPane(client_id, request.clone()),
                                ClientToServerMsg::AppPane(request),
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::AppKeys { number, request } => {
                            let step = crate::locked_escape::app_keys_step(
                                number,
                                request,
                                &session_data,
                                client_id,
                            )
                            .with_context(err_context)?;
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::AppKeys(client_id, step),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::PredictiveEcho { active } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::PredictiveEcho(client_id, active),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::QuicStats(stats) => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::QuicStats(client_id, stats),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::BackgroundColor {
                            color: ref background_color_instruction,
                        } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::TerminalBackgroundColor(
                                    client_id,
                                    background_color_instruction.clone()
                                ),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::ForegroundColor {
                            color: ref foreground_color_instruction,
                        } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::TerminalForegroundColor(
                                    client_id,
                                    foreground_color_instruction.clone()
                                ),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::ColorRegisters {
                            ref color_registers,
                        } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::TerminalColorRegisters(
                                    client_id,
                                    color_registers
                                        .iter()
                                        .map(|c| (c.index, c.color.clone()))
                                        .collect()
                                ),
                                instruction,
                                retry_queue
                            )
                            .with_context(err_context)?;
                        },
                        ClientToServerMsg::FirstClientConnected { cli_assets } => {
                            let new_client_instruction = ServerInstruction::FirstClientConnected(
                                cli_assets,
                                client_id,
                            );
                            to_server
                                .send_required(new_client_instruction)
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::AttachClient {
                            cli_assets,
                            tab_number_to_focus,
                            pane_to_focus: pane_id_to_focus,
                        } => {
                            let attach_client_instruction = ServerInstruction::AttachClient(
                                cli_assets,
                                tab_number_to_focus,
                                pane_id_to_focus,
                                client_id,
                            );
                            to_server
                                .send_required(attach_client_instruction)
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::AttachWatcherClient { terminal_size } => {
                            let attach_watcher_instruction =
                                ServerInstruction::AttachWatcherClient(client_id, terminal_size);
                            to_server
                                .send_required(attach_watcher_instruction)
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::SignalQuit => {
                            to_server.send_required(ServerInstruction::SignalQuit(client_id)).with_context(err_context)?;
                        },
                        ClientToServerMsg::RetiredPlugin(_) | ClientToServerMsg::RetiredArrangePanesByProject => {
                            unreachable!("retired requests bypass action dispatch");
                        },
                        ClientToServerMsg::ClientExited => return Ok(true),
                        ClientToServerMsg::KillSessionWithCompletion { report_progress } => {
                            to_server.send_required(ServerInstruction::KillSessionWithCompletion { client_id, report_progress })
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::KillSession => {
                            to_server
                                .send_required(ServerInstruction::KillSession)
                                .with_context(err_context)?;
                        },
                        ClientToServerMsg::QuerySessionRun => {
                            let run = session_state.read().to_anyhow().context("read session run")?.run;
                            os_input.send_to_client(client_id, ServerToClientMsg::SessionRun(run.to_string())).context("reply with session run")?;
                        },
                        ClientToServerMsg::ConnStatus => {
                            // A liveness probe. Deliberately answered by the main
                            // loop and not here: the probe carries a receive
                            // deadline (`PROBE_TIMEOUT` in `sessions.rs`), so a
                            // main loop that has stopped turning shows up as
                            // unresponsive. Answering from this thread would only
                            // prove that the accept path works, and a wedged
                            // server would pass as alive.
                            let started_at = std::time::Instant::now();
                            log::info!(
                                "attach trace: server router client_id={client_id} received ConnStatus; main-loop enqueue begin"
                            );
                            let result = to_server.send(ServerInstruction::ConnStatus(client_id));
                            log::info!(
                                "attach trace: server router client_id={client_id} ConnStatus enqueue finished after {:?} ({})",
                                started_at.elapsed(),
                                if result.is_ok() { "ok" } else { "error" }
                            );
                            result.with_context(err_context).non_fatal();
                            should_break = true;
                        },
                        ClientToServerMsg::DetachSession { client_ids } => {
                            let state = session_state.read().to_anyhow().context("resolve detach targets")?;
                            let client_ids = client_ids.into_iter().filter_map(|id| state.attachments.resolve_client(id)).collect();
                            drop(state);
                            to_server.send(ServerInstruction::DetachSession(client_ids, None)).with_context(err_context).non_fatal();
                            should_break = true;
                        },
                        ClientToServerMsg::DesktopNotificationResponse { ref raw_bytes } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::DesktopNotificationResponse(
                                    raw_bytes.clone(),
                                    client_id,
                                ),
                                instruction,
                                retry_queue
                            ).with_context(err_context).non_fatal();
                        },
                        ClientToServerMsg::ForwardedReplyFromHost {
                            token,
                            ref reply_bytes,
                        } => {
                            // The client that owns this forward
                            // answered — drop the in-flight entry
                            // first so a later disconnect of that
                            // client can't synthesize a spurious
                            // empty reply for the same token.
                            if senders.is_none() {
                                if let Some(queue) = retry_queue.as_mut() {
                                    queue.push_back(instruction);
                                }
                                return Ok(false);
                            }
                            if !session_state.write().to_anyhow().context("claim forwarded query reply")?
                                .clear_forward_in_flight(token, client_id) {
                                return Ok(false);
                            }
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::ForwardedReplyFromHost {
                                    token,
                                    reply_bytes: reply_bytes.clone(),
                                },
                                instruction,
                                retry_queue
                            ).with_context(err_context).non_fatal();
                        },
                        ClientToServerMsg::HostTerminalThemeChanged { mode } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::HostTerminalThemeChanged(client_id, mode),
                                instruction,
                                retry_queue
                            ).with_context(err_context).non_fatal();
                        },
                        ClientToServerMsg::SubscribeToPaneRenders {
                            ref pane_ids,
                            ref scrollback,
                            ansi,
                        } => {
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::SubscribeToPaneRenders {
                                    client_id,
                                    pane_ids: pane_ids.clone(),
                                    scrollback: *scrollback,
                                    ansi,
                                },
                                instruction,
                                retry_queue
                            ).with_context(err_context).non_fatal();
                        },
                        ClientToServerMsg::SubscribeToEvents { .. } => {
                            subscribe_to_events(senders.as_ref(), os_input.as_ref(), client_id, instruction, retry_queue.as_deref_mut())?;
                        },
                        ClientToServerMsg::NestedSessionFrameFromHost { ref payload_bytes } => {
                            match yinz_ipc::nested_session::decode_payload(payload_bytes) {
                                Some(message @ yinz_ipc::nested_session::NestedSessionMessage::AnnounceAck { .. }) => {
                                    send_to_screen_or_retry_queue!(
                                        senders,
                                        ScreenInstruction::NestedSessionMessageFromHost { client_id, message },
                                        instruction,
                                        retry_queue
                                    ).with_context(err_context).non_fatal();
                                },
                                Some(message @ yinz_ipc::nested_session::NestedSessionMessage::FocusGained { .. }) => {
                                    send_to_screen_or_retry_queue!(
                                        senders,
                                        ScreenInstruction::NestedSessionMessageFromHost { client_id, message },
                                        instruction,
                                        retry_queue
                                    ).with_context(err_context).non_fatal();
                                },
                                Some(message @ yinz_ipc::nested_session::NestedSessionMessage::FocusLost) => {
                                    send_to_screen_or_retry_queue!(
                                        senders,
                                        ScreenInstruction::NestedSessionMessageFromHost { client_id, message },
                                        instruction,
                                        retry_queue
                                    ).with_context(err_context).non_fatal();
                                },
                                Some(message @ yinz_ipc::nested_session::NestedSessionMessage::ShortcutUpdate { .. }) => {
                                    send_to_screen_or_retry_queue!(
                                        senders,
                                        ScreenInstruction::NestedSessionMessageFromHost { client_id, message },
                                        instruction,
                                        retry_queue
                                    ).with_context(err_context).non_fatal();
                                },
                                Some(message @ yinz_ipc::nested_session::NestedSessionMessage::FullscreenState { .. }) => {
                                    send_to_screen_or_retry_queue!(
                                        senders,
                                        ScreenInstruction::NestedSessionMessageFromHost { client_id, message },
                                        instruction,
                                        retry_queue
                                    ).with_context(err_context).non_fatal();
                                },
                                Some(message @ yinz_ipc::nested_session::NestedSessionMessage::AncestryUpdate { .. }) => {
                                    send_to_screen_or_retry_queue!(
                                        senders,
                                        ScreenInstruction::NestedSessionMessageFromHost { client_id, message },
                                        instruction,
                                        retry_queue
                                    ).with_context(err_context).non_fatal();
                                },
                                Some(message) => {
                                    log::debug!(
                                        "dropping unsupported nested session frame relayed from host: {:?}",
                                        message
                                    );
                                },
                                None => {
                                    log::debug!("dropping undecodable nested session frame relayed from host");
                                },
                            }
                        },
                        ClientToServerMsg::RequestSessionList => {
                            if let Some(senders) = senders.as_ref()
                                && let Some(scan_state) =
                                    crate::background_jobs::session_scan_state()
                                {
                                    let session_name = scan_state.current_session_name.lock()
                                        .map_err(|_| anyhow!("session name lock poisoned"))?
                                        .clone();
                                    let available_layouts = scan_state.current_session_info.lock()
                                        .map_err(|_| anyhow!("session info lock poisoned"))?
                                        .available_layouts.clone();
                                    let plugin_list = scan_state.current_session_plugin_list.lock()
                                        .map_err(|_| anyhow!("session plugin list lock poisoned"))?
                                        .clone();
                                    let (live_sessions_map, resurrectable_sessions_map) =
                                        crate::background_jobs::scan_session_list_default_dirs(
                                            &senders.context()?.paths,
                                            &session_name,
                                            &available_layouts,
                                            &plugin_list,
                                        );
                                    senders.send_to_screen(
                                        ScreenInstruction::UpdateSessionInfos(
                                            live_sessions_map,
                                            resurrectable_sessions_map,
                                        ),
                                    ).with_context(err_context).non_fatal();
                                }
                        },
                        ClientToServerMsg::ModifiersHeld { modifiers } => {
                            // Straight to the plugins, with no `ScreenInstruction` hop: unlike
                            // the focus and theme signals this changes nothing about any pane,
                            // and the screen thread has no use for it.
                            senders.as_ref().map(|senders| {
                                senders.send_to_plugin(PluginInstruction::Update(vec![(
                                    None,
                                    Some(client_id),
                                    Event::ModifiersHeld {
                                        modifiers,
                                        is_live: true,
                                    },
                                )]))
                            }).transpose().with_context(err_context).non_fatal();
                        },
                        ClientToServerMsg::HostTerminalShown { .. } => {
                            // The focus report during confirmation precedes the final reader check.
                            let mut state = session_state.write().to_anyhow().context("record native window adoption")?;
                            state.set_parked(client_id, false);
                            if let Some(assets) = state.update_client_assets.get_mut(&client_id) {
                                assets.defer_cli_switch = false;
                            }
                            drop(state);
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::HostTerminalParked(client_id, false),
                                instruction,
                                retry_queue
                            ).with_context(err_context).non_fatal();
                        },
                        ClientToServerMsg::HostTerminalFocusChanged { .. } | ClientToServerMsg::HostTerminalParked => {
                            let focused = matches!(instruction, ClientToServerMsg::HostTerminalFocusChanged { focused: true });
                            if matches!(instruction, ClientToServerMsg::HostTerminalParked) {
                                session_state.write().to_anyhow().context("track parked terminal")?
                                    .set_parked(client_id, true);
                                // Without senders, the retry of this whole message below sends it.
                                if let Some(senders) = senders.as_ref() {
                                    senders
                                        .send_to_screen(ScreenInstruction::HostTerminalParked(client_id, true))
                                        .with_context(err_context)
                                        .non_fatal();
                                }
                            }
                            send_to_screen_or_retry_queue!(
                                senders,
                                ScreenInstruction::HostTerminalFocusChanged(client_id, focused),
                                instruction,
                                retry_queue
                            ).with_context(err_context).non_fatal();
                        },
                    }
                    Ok(should_break)
                };
                // the parked instructions and the one just received form a single
                // FIFO sequence: the server can become ready in the middle of the
                // retry pass below, and handing it the fresh instruction while
                // older ones are still parked would deliver them out of order (a
                // stale nested AnnounceAck landing after the AncestryUpdate that
                // supersedes it, for instance). Once one instruction has to be
                // parked, every instruction behind it is parked too.
                let mut retried_count = retry_queue.len();
                let mut pending_instructions = std::mem::take(&mut retry_queue);
                pending_instructions.push_back(instruction);
                loop {
                    let mut deferred_instructions = VecDeque::new();
                    for (index, pending_instruction) in pending_instructions.into_iter().enumerate()
                    {
                        if !deferred_instructions.is_empty() {
                            deferred_instructions.push_back(pending_instruction);
                            continue;
                        }
                        if index < retried_count {
                            log::warn!("Server ready, retrying sending instruction.");
                            thread::sleep(Duration::from_millis(5));
                        }
                        let is_counted_input = pending_instruction.is_counted_input();
                        match handle_instruction(
                            pending_instruction,
                            Some(&mut deferred_instructions),
                        ) {
                            Ok(true) => break 'route_loop None,
                            Ok(false) => {},
                            // Output can seal after the drain check. Keep reading frame ACKs.
                            Err(error) if output_sealed(&error) => {},
                            Err(error) => break 'route_loop Some(error),
                        }
                        // Counted here because `handle_instruction` returns early for input it
                        // refuses or consumes. It never parks an input, so each counts once.
                        if is_counted_input {
                            handled_inputs += 1;
                            report_handled_input(&session_data, client_id, handled_inputs)
                                .with_context(err_context)
                                .non_fatal();
                        }
                    }
                    if deferred_instructions.is_empty()
                        || !wait_for_session_to_be_ready(&session_data)
                    {
                        // shortcut: after timeout, retry on client traffic; use a wakeup if startup can exceed 10s.
                        retry_queue = deferred_instructions;
                        break;
                    }
                    retried_count = deferred_instructions.len();
                    pending_instructions = deferred_instructions;
                }
            },
            IpcRecv::Eof => {
                // The client is gone. This returns instantly and will keep
                // doing so, so there is nothing to retry and nobody left to
                // write an Exit to — leave, and let the cleanup below take the
                // client out of the session.
                log::info!("client {client_id} closed its connection");
                break 'route_loop None;
            },
            IpcRecv::Idle => {
                if !received_first_message {
                    log::warn!(
                        "client {client_id} connected but sent nothing within \
                         {first_message_timeout:?}; dropping the connection"
                    );
                    break 'route_loop None;
                }
                continue 'route_loop;
            },
        }

        // signal to the client that the action has finished processing and it can either exit (if
        // it's a cli client) or allow the user to perform another action (if it's an actively
        // connected user)
        if let Err(error) =
            os_input.send_to_client(client_id, ServerToClientMsg::UnblockInputThread)
            && !output_sealed(&error)
        {
            Err::<(), _>(error).with_context(err_context).non_fatal();
        }
    };
    let result = match failure {
        None => Ok(()),
        Some(error) if WorkerGone::caused(&error) => Err(error),
        // Required sends expose a closed main loop even during shutdown.
        Some(error) if error.is::<SendError<(ServerInstruction, ErrorContext)>>() => Ok(()),
        Some(error) => {
            Err::<(), _>(error)
                .with_context(|| format!("disconnecting client {client_id}"))
                .non_fatal();
            os_input
                .send_to_client(
                    client_id,
                    ServerToClientMsg::Exit {
                        exit_reason: ExitReason::Error("Failed to process client request.".into()),
                    },
                )
                .with_context(err_context)
                .non_fatal();
            Ok(())
        },
    };
    // One removal per route, queued after everything the route sent.
    session_data
        .write()
        .to_anyhow()
        .map(|mut session| {
            if let Some(session) = session.as_mut() {
                session.locked_escapes.remove(&client_id);
            }
        })
        .context("cancelling disconnected escape")
        .non_fatal();
    to_server
        .send(ServerInstruction::RemoveClient(client_id))
        .with_context(err_context)
        .non_fatal();
    result
}

#[cfg(test)]
#[path = "unit/client_router_tests.rs"]
mod tests;
