//! The client's main event loop.
//!
//! Every instruction the client acts on — whether it came from the server via
//! the router thread, or from the input thread — arrives on one channel and
//! is dispatched here. The loop owns the terminal: it is the only place that
//! paints output, and the only place that decides the client is done.

use crate::os_input_output::ClientOsApi;
use crate::render_budget::RenderBudget;
use crate::router::SlowWarnings;
use crate::stdin_ansi_parser::{ForwardKind, StdinAnsiParser, SyncOutput};
use crate::terminal_escapes::{
    stalled_output_abandoned, write_synchronised, ClientTeardown, ENABLE_VISIBILITY_REPORTS,
    QUERY_VISIBILITY,
};
use crate::{
    command_is_executing::CommandIsExecuting, input_handler::InputControlSender,
    nested_reannounce::NestedReannounce, stdin_ansi_parser, ClientInstruction, InputInstruction,
};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use yinz_runtime::channels::SenderWithContext;
use yinz_runtime::errors::prelude::*;
use yinz_types::diagnostics::ContextType;
use {
    yinz_ipc::ipc::ClientToServerMsg, yinz_ipc::ipc::ExitReason, yinz_ipc::nested_session,
    yinz_types::data::SessionConnection,
};

/// Why the loop stopped, and what the caller should do next.
pub struct ClientOutcome {
    /// The message to show as the client hands the terminal back.
    pub exit_msg: String,
    /// The process status to use after orderly cleanup.
    pub exit_status: i32,
    /// Set when the client should reconnect to a different session rather
    /// than exiting.
    pub reconnect_to_session: Option<SessionConnection>,
    pub(crate) restart: Option<crate::update::Restart>,
    pub(crate) prepared_connection: Option<crate::session_switch::PreparedConnection>,
}

/// What the terminal said about its own window, and whether this connection's server can be told.
#[derive(Default)]
pub(crate) struct WindowVisibility {
    accepted: bool,
    /// `None` until the terminal reports. The server takes such a client as visible.
    visible: Option<bool>,
}

pub(crate) struct ClientLoop<'a, 'config> {
    pub signal_quit_supported: Arc<std::sync::atomic::AtomicBool>,
    pub window_visibility: WindowVisibility,
    pub recovery: &'a mut Option<crate::remote_recovery::Recovery>,
    pub send_client_instructions: Option<&'a SenderWithContext<ClientInstruction>>,
    pub sessions: &'a mut crate::session_switch::Sessions<'config>,
    pub remote_host: Option<&'a str>,
    pub os_input: &'a dyn ClientOsApi,
    pub command_is_executing: &'a mut CommandIsExecuting,
    pub stdin_ansi_parser: &'a Arc<Mutex<StdinAnsiParser>>,
    /// Never waits for the input thread, which itself waits on this loop's bounded queue.
    pub send_input_control: &'a InputControlSender,
    /// Re-announces this client to its Yinz host, and knows whether one has
    /// ever answered — which is how the client learns it is nested at all.
    pub nested_reannounce: &'a NestedReannounce,
    /// How to hand the terminal back for fatal instructions that exit immediately.
    /// Terminal write failures return through `ClientOutcome` for orderly cleanup.
    pub teardown: ClientTeardown,
    /// The host's synchronised-output support, which the server can change
    /// at runtime once it learns what the terminal advertised.
    pub synchronised_output: Option<SyncOutput>,
    /// Released as each frame reaches the terminal, so the router reads the next.
    pub render_budget: &'a Arc<RenderBudget>,
    pub startup_started: Instant,
    pub splash: Option<crate::splash::Splash>,
    pub screensaver: Option<crate::screensaver::Screensaver>,
}

impl ClientLoop<'_, '_> {
    /// Run until the server tells us to exit or to switch sessions.
    pub fn run(
        mut self,
        receive_client_instructions: &yinz_runtime::channels::Receiver<(
            ClientInstruction,
            yinz_types::diagnostics::ErrorContext,
        )>,
    ) -> ClientOutcome {
        let mut outcome = ClientOutcome {
            exit_msg: String::new(),
            exit_status: 0,
            reconnect_to_session: None,
            prepared_connection: None,
            restart: None,
        };
        let started_at = Instant::now();
        let mut waiting_for_first_render = true;
        let mut slow_warnings = SlowWarnings::default();
        let mut deferred = VecDeque::new();

        self.announce_synchronised_output();

        loop {
            if receive_client_instructions.is_empty()
                && deferred.is_empty()
                && self.poll_recovery(&mut outcome)
            {
                break;
            }
            let now = Instant::now();
            if let Some(splash) = &mut self.splash {
                match splash.tick(self.os_input, self.synchronised_output, now) {
                    Ok(true) => {},
                    Ok(false) => self.splash = None,
                    Err(error)
                        if stalled_output_abandoned()
                            && error
                                .downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut) =>
                    {
                        // Quitting can abandon a stalled splash write just as it
                        // abandons a session frame. Drain the server's exit reason.
                        self.splash = None;
                    },
                    Err(error) => {
                        self.os_input
                            .send_to_server(ClientToServerMsg::ClientExited);
                        outcome.exit_msg =
                            format!("Could not write to the terminal: {}", error.root_cause());
                        outcome.exit_status = 1;
                        break;
                    },
                }
            }
            let eligible = !waiting_for_first_render
                && self.splash.is_none()
                && self.recovery.as_ref().is_none_or(|recovery| {
                    recovery.control.phase() == crate::remote_recovery::Phase::Connected
                });
            let idle_deadline = (|| -> Result<Option<Instant>> {
                if let Some(saver) = &mut self.screensaver {
                    if saver.tick(self.os_input, self.synchronised_output, now, eligible)? {
                        self.os_input
                            .send_to_server(ClientToServerMsg::RequestRepaint);
                    }
                    if eligible {
                        return saver.wake_at(now);
                    }
                }
                Ok(None)
            })();
            let idle_deadline = match idle_deadline {
                Ok(deadline) => deadline,
                Err(error) => {
                    self.os_input
                        .send_to_server(ClientToServerMsg::ClientExited);
                    outcome.exit_msg =
                        format!("Could not write to the terminal: {}", error.root_cause());
                    outcome.exit_status = 1;
                    break;
                },
            };
            let waiting_for_splash = self.splash.as_ref().map(|splash| splash.wake_at());
            let deadline = waiting_for_splash
                .into_iter()
                .chain(idle_deadline)
                .chain(
                    self.recovery
                        .as_ref()
                        .map(|_| now + crate::remote_recovery::READ_POLL),
                )
                .min();
            let next = if waiting_for_splash.is_none() && !deferred.is_empty() {
                deferred.pop_front().expect("deferred queue is nonempty")
            } else if let Some(deadline) = deadline {
                match receive_client_instructions.recv_deadline(deadline) {
                    Ok(instruction) => instruction,
                    Err(yinz_runtime::channels::RecvTimeoutError::Timeout) => continue,
                    Err(e) => panic!("failed to receive app instruction on channel: {e}"),
                }
            } else {
                receive_client_instructions
                    .recv()
                    .expect("failed to receive app instruction on channel")
            };
            let (next, origin) = match next {
                (ClientInstruction::FromServer(generation, instruction), context) => {
                    if self
                        .recovery
                        .as_ref()
                        .is_some_and(|recovery| !recovery.control.accepts(generation))
                    {
                        if let ClientInstruction::Render(output) = *instruction {
                            self.render_budget.release(output.len()).non_fatal();
                        }
                        continue;
                    }
                    ((*instruction, context), Some(generation))
                },
                next => (next, None),
            };
            if self
                .screensaver
                .as_ref()
                .is_some_and(|saver| saver.active())
                && let ClientInstruction::Render(output) = &next.0
            {
                self.render_budget.release(output.len()).non_fatal();
                continue;
            }
            if waiting_for_splash.is_some() && matches!(next.0, ClientInstruction::Render(_)) {
                // Frames may be incremental; keep every frame and its budget reservation.
                let (instruction, context) = next;
                let instruction = match origin {
                    Some(origin) => ClientInstruction::FromServer(origin, Box::new(instruction)),
                    None => instruction,
                };
                deferred.push_back((instruction, context));
                continue;
            }
            let (client_instruction, mut err_ctx) = next;

            yinz_runtime::errors::add_call(
                &mut err_ctx,
                ContextType::Client(client_instruction.label()),
            );

            let first_render_bytes = if waiting_for_first_render {
                match &client_instruction {
                    ClientInstruction::Render(output) => Some(output.len()),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(bytes) = first_render_bytes {
                log::info!(
                    "startup trace: client pid={} client loop received first Render bytes={bytes} after {:?}; terminal write begin",
                    std::process::id(),
                    started_at.elapsed()
                );
            }
            let should_exit =
                self.handle(client_instruction, origin, &mut outcome, &mut slow_warnings);
            if first_render_bytes.is_some() {
                let result = if outcome.exit_status != 0 {
                    "error"
                } else if stalled_output_abandoned() {
                    "abandoned"
                } else {
                    "ok"
                };
                log::info!(
                    "startup trace: client pid={} first Render terminal write finished outcome={result} client_startup_us={} loop_elapsed_us={}",
                    std::process::id(),
                    self.startup_started.elapsed().as_micros(),
                    started_at.elapsed().as_micros()
                );
                if result == "ok"
                    && let Some(host) = self.remote_host
                {
                    yinz_runtime::remote_hosts::remember(self.sessions.paths().cache_dir(), host)
                        .non_fatal();
                }
                if let Some(saver) = &mut self.screensaver {
                    saver
                        .tick(
                            self.os_input,
                            self.synchronised_output,
                            Instant::now(),
                            false,
                        )
                        .non_fatal();
                }
                waiting_for_first_render = false;
            }
            if should_exit {
                break;
            }
        }

        for (instruction, _) in deferred {
            let instruction = match instruction {
                ClientInstruction::FromServer(_, inner) => *inner,
                instruction => instruction,
            };
            if let ClientInstruction::Render(output) = instruction {
                self.render_budget.release(output.len()).non_fatal();
            }
        }

        if waiting_for_first_render {
            log::warn!("startup trace: client exited before first render exit_status={} client_startup_us={}", outcome.exit_status, self.startup_started.elapsed().as_micros());
        }

        if let Some((suppressed, max_suppressed)) = slow_warnings.finish() {
            log::warn!("output pressure: client pid={} stage=terminal_write_flush final suppressed={suppressed} max_suppressed_ms={}", std::process::id(), max_suppressed.as_millis());
        }

        if let Some(recovery) = self.recovery {
            recovery.shutdown();
        }
        self.nested_reannounce.stop();

        outcome
    }

    fn poll_recovery(&mut self, outcome: &mut ClientOutcome) -> bool {
        let Some(recovery) = self.recovery else {
            return false;
        };
        if recovery.control.phase() == crate::remote_recovery::Phase::Reconnecting {
            if let Some(saver) = &mut self.screensaver {
                saver.set_server_identity("", "");
            }
            self.sessions.cancel();
            let mut parser = self.stdin_ansi_parser.lock().unwrap();
            parser.take_active(ForwardKind::Barrier);
            parser.take_active(ForwardKind::Clipboard);
        }
        let result = (|| -> Result<()> {
            if let Some(mut prepared) = recovery.poll(
                self.os_input,
                self.sessions.paths(),
                self.sessions.name(),
                Instant::now(),
            )? {
                self.signal_quit_supported
                    .store(false, std::sync::atomic::Ordering::Release);
                // The replacement may be an older server. It hears the state once it accepts it.
                self.window_visibility.accepted = false;
                recovery.install(self.os_input, &mut prepared)?;
                // The router owns a shared budget clone, supplied by the startup path.
                let router = crate::router::spawn_with_initial(
                    self.os_input.box_clone(),
                    self.send_client_instructions
                        .context("recovery instruction sender is missing")?
                        .clone(),
                    self.render_budget.clone(),
                    std::mem::take(&mut prepared.buffered),
                );
                recovery.routers.push(router);
            }
            recovery.paint_status(self.os_input, self.sessions.name(), Instant::now())
        })();
        if let Err(error) = result {
            outcome.exit_msg = format!("Remote attachment failed: {error:#}");
            outcome.exit_status = if recovery.interrupted() {
                crate::INTERRUPTED_EXIT_STATUS
            } else {
                1
            };
            return true;
        }
        false
    }

    /// Tell the server whether this client's host presents each frame atomically.
    ///
    /// The loop needs the flavour, to wrap each frame in the right markers; the server needs only
    /// the yes/no, so that it can stop hiding the cursor while a frame paints. Both are said from
    /// here, because a second thread announcing the same decision could be ordered against this
    /// one and leave the server holding the opposite of what the client is doing.
    fn announce_synchronised_output(&self) {
        self.os_input
            .send_to_server(ClientToServerMsg::SynchronizedOutputSupport {
                supported: self.synchronised_output.is_some(),
            });
    }

    fn announce_window_visibility(&self) {
        if self.window_visibility.accepted
            && let Some(visible) = self.window_visibility.visible
        {
            self.os_input
                .send_to_server(ClientToServerMsg::WindowVisibility { visible });
        }
    }

    /// Act on one instruction. Returns whether the loop should stop.
    fn handle(
        &mut self,
        instruction: ClientInstruction,
        origin: Option<u64>,
        outcome: &mut ClientOutcome,
        slow_warnings: &mut SlowWarnings,
    ) -> bool {
        match instruction {
            ClientInstruction::UserActivity => {},
            ClientInstruction::TerminalQueriesReady(origin) => {
                if self
                    .recovery
                    .as_ref()
                    .is_none_or(|r| r.control.can_write() && Some(r.control.stamp().0) == origin)
                {
                    self.flush_terminal_queries(origin);
                }
            },
            ClientInstruction::RepaintComplete => {
                if let Some(saver) = &mut self.screensaver {
                    saver.repaint_complete();
                }
            },
            ClientInstruction::ServerReaderDrained(generation) => {
                if let Some(recovery) = self.recovery {
                    recovery.control.reader_drained(generation);
                }
            },
            ClientInstruction::FromServer(_, _) => {
                unreachable!("server generation is checked before dispatch")
            },
            ClientInstruction::ClipboardDrainTimedOut => {
                // Closing this socket wakes the reader for orderly teardown.
                // The server removes the attachment on EOF and keeps the session.
                self.os_input.disconnect_session_connection();
                outcome.exit_status = 1;
                outcome.exit_msg = "Detached because the terminal's clipboard reply could not be safely separated from keyboard input. Reattach from a fresh terminal.".into();
                return true;
            },
            ClientInstruction::Exit(reason) => {
                self.os_input
                    .send_to_server(ClientToServerMsg::ClientExited);
                if let ExitReason::Error(_) = reason {
                    self.fail(reason.to_string());
                }
                outcome.exit_msg = reason.message(Some(self.sessions.name()));
                return true;
            },
            ClientInstruction::UpdateRequest(request) => {
                let token = request.token.clone();
                let (result, restart) = self.sessions.update(request);
                self.os_input.send_to_server(ClientToServerMsg::UpdateReply(
                    yinz_types::update_client::Reply {
                        token,
                        result: result.map_err(|error| format!("{error:#}")),
                    },
                ));
                if let Some(restart) = restart {
                    outcome.restart = Some(restart);
                    self.os_input
                        .send_to_server(ClientToServerMsg::ClientExited);
                    // Interrupt the router's pending read before joining it during teardown.
                    self.os_input.disconnect_session_connection();
                    return true;
                }
            },
            ClientInstruction::SessionRequest(request) => {
                use yinz_types::session_destination::Reply;
                let (result, prepared) = self.sessions.dispatch(request.request, self.os_input);
                if !request.token.is_empty() {
                    self.os_input
                        .send_to_server(ClientToServerMsg::SessionReply(Reply {
                            token: request.token,
                            result: result.map_err(|error| format!("{error:#}")),
                        }));
                }
                if let Some(prepared) = prepared {
                    outcome.prepared_connection = Some(prepared);
                    self.os_input
                        .send_to_server(ClientToServerMsg::ClientExited);
                    return true;
                }
            },
            ClientInstruction::SwitchSession(connect_to_session) => {
                outcome.reconnect_to_session = Some(connect_to_session);
                self.os_input
                    .send_to_server(ClientToServerMsg::ClientExited);
                return true;
            },
            ClientInstruction::Error(backtrace) => self.fail(backtrace),
            ClientInstruction::OpenUrl(url) => {
                crate::links::open(&url)
                    .map_err(|error| anyhow!("{error}"))
                    .context("open a URL from the context menu")
                    .non_fatal();
            },
            ClientInstruction::DesktopNotification(content)
            | ClientInstruction::ClipboardUpdate(content) => {
                let mut stdout = self.os_input.get_stdout_writer();
                stdout
                    .write_all(content.as_bytes())
                    .and_then(|()| stdout.flush())
                    .context("write terminal side effect to host terminal")
                    .non_fatal();
            },
            ClientInstruction::Render(output) => {
                let render_bytes = output.len();
                let started = Instant::now();
                let mut stdout = self.os_input.get_stdout_writer();
                let written =
                    write_synchronised(&mut *stdout, self.synchronised_output, output.as_bytes());
                self.render_budget.release(render_bytes).non_fatal();
                if matches!(&written, Err(e) if e.kind() == std::io::ErrorKind::TimedOut)
                    && stalled_output_abandoned()
                {
                    // Quitting cancelled this frame. Keep draining instructions so the
                    // server's exit reason, rather than output backpressure, decides the status.
                    return false;
                }
                if let Err(e) = written
                    .context("failed to write a frame to the terminal")
                    .to_log()
                {
                    self.os_input
                        .send_to_server(ClientToServerMsg::ClientExited);
                    outcome.exit_msg =
                        format!("Could not write to the terminal: {}", e.root_cause());
                    outcome.exit_status = 1;
                    return true;
                }
                self.sessions.update_rendered(self.os_input);
                if let Some(recovery) = self.recovery {
                    recovery.first_render(self.os_input, self.sessions.name(), Instant::now());
                }
                let elapsed = started.elapsed();
                if let Some((suppressed, max_suppressed)) =
                    slow_warnings.record(Instant::now(), elapsed)
                {
                    log::warn!("output pressure: client pid={} stage=terminal_write_flush render_bytes={render_bytes} elapsed_ms={} suppressed={suppressed} max_suppressed_ms={}", std::process::id(), elapsed.as_millis(), max_suppressed.as_millis());
                }
            },
            ClientInstruction::UnblockInputThread => {
                self.command_is_executing.unblock_input_thread();
            },
            ClientInstruction::Log(lines_to_log) => {
                for line in lines_to_log {
                    log::info!("{line}");
                }
            },
            ClientInstruction::LogError(lines_to_log) => {
                for line in lines_to_log {
                    log::error!("{line}");
                }
            },
            ClientInstruction::SetSynchronizedOutput(enabled) => {
                let support_changed = enabled.is_some() != self.synchronised_output.is_some();
                self.synchronised_output = enabled;
                if support_changed {
                    self.announce_synchronised_output();
                }
            },
            ClientInstruction::SetVisibilityReports(supported) => {
                // Written here, so that nothing turns the reports on again after teardown began.
                if supported {
                    let mut stdout = self.os_input.get_stdout_writer();
                    stdout
                        .write_all(ENABLE_VISIBILITY_REPORTS.as_bytes())
                        .and_then(|()| stdout.write_all(QUERY_VISIBILITY.as_bytes()))
                        .and_then(|()| stdout.flush())
                        .context("ask the host terminal for visibility reports")
                        .non_fatal();
                }
            },
            ClientInstruction::SetWindowVisibility(visible) => {
                if self.window_visibility.visible.replace(visible) != Some(visible) {
                    self.announce_window_visibility();
                }
            },
            ClientInstruction::QueryTerminalSize => {
                self.os_input
                    .send_to_server(ClientToServerMsg::TerminalResize {
                        new_size: self.os_input.get_terminal_size(),
                    });
            },
            ClientInstruction::ForwardQueryToHost {
                token,
                query_bytes,
                resolve_async,
            } => self.forward_query_to_host(origin, token, query_bytes, resolve_async),
            ClientInstruction::EmitNestedSessionFrame(payload_bytes) => {
                // Only a client whose host has answered is nested; anywhere
                // else the frame would land in a terminal that ignores it.
                if self.nested_reannounce.host_contacted() {
                    let frame = nested_session::encode_frame_from_payload(&payload_bytes);
                    let mut out = self.os_input.get_stdout_writer();
                    let _ = out.write_all(&frame);
                    let _ = out.flush();
                }
            },
            // Handled entirely on the server side, or carried only for the
            // error context they add to the trace.
            ClientInstruction::SetMouseMode(enabled) => {
                self.send_input_control
                    .send(InputInstruction::SetMouseMode(enabled).with_server_generation(origin))
                    .context("updating mouse mode")
                    .non_fatal();
            },
            ClientInstruction::SetPixelMotion(enabled) => {
                self.send_input_control
                    .send(InputInstruction::SetPixelMotion(enabled).with_server_generation(origin))
                    .context("updating pixel motion")
                    .non_fatal();
            },
            ClientInstruction::RenamedSession(name) => {
                self.sessions.rename(name.into_string());
            },
            ClientInstruction::Connected {
                signal_quit,
                window_visibility,
                update_protocol,
                server_version,
                server_host,
            } => {
                if let Some(saver) = &mut self.screensaver {
                    saver.set_server_identity(&server_version, &server_host);
                }
                self.sessions.set_update_protocol(update_protocol);
                self.signal_quit_supported
                    .store(signal_quit, std::sync::atomic::Ordering::Release);
                self.window_visibility.accepted = window_visibility;
                self.announce_window_visibility();
            },
            ClientInstruction::UnblockCliPipeInput(..)
            | ClientInstruction::CliPipeOutput(..)
            | ClientInstruction::ConfigFileUpdated => {},
        }
        false
    }

    /// Restore the terminal, report `message`, and exit non-zero.
    fn fail(&mut self, message: String) -> ! {
        if let Some(recovery) = self.recovery {
            recovery.shutdown();
        }
        self.sessions.shutdown();
        self.teardown.tear_down(self.os_input, message, 1)
    }

    /// Forward a query to the host terminal and arrange for its reply to
    /// find its way back to the server.
    fn forward_query_to_host(
        &self,
        origin: Option<u64>,
        token: u32,
        query_bytes: Vec<u8>,
        resolve_async: bool,
    ) {
        let kind = if resolve_async {
            ForwardKind::Clipboard
        } else {
            ForwardKind::Barrier
        };

        // 1. Open a forwarding window on the parser so replies that arrive
        //    before the closing signal are captured. A slot may still be
        //    open: the server's backstop timeout can give up on the previous
        //    token and dispatch this one before this client's per-slot timer
        //    got to run. Hand that slot over instead of clobbering it.
        {
            let mut parser = self.stdin_ansi_parser.lock().unwrap();
            parser.begin_forward_generation(origin);
            let stale_forward = parser.take_active(kind);
            if let Some((stale_token, stale_reply_bytes)) = stale_forward {
                log::warn!(
                    "{} slot for token {} was still open when token {} was dispatched \
                     ({} accumulated bytes); closing it out",
                    kind.label(),
                    stale_token,
                    token,
                    stale_reply_bytes.len(),
                );
                // Fails only once the input thread has exited, when nobody awaits the reply.
                let _ = self.send_input_control.send(
                    InputInstruction::ForwardedReplyFromHostComplete {
                        token: stale_token,
                        reply_bytes: stale_reply_bytes,
                    }
                    .with_server_generation(origin),
                );
            }
            parser.open(kind, token);
            parser.queue_terminal_query(kind, query_bytes);
        }

        // 2. Arm a per-forward deadline on the dedicated runtime. When it
        //    fires, the task closes the slot (if it is still open for this
        //    token) and relays `ForwardedReplyFromHostComplete` so the
        //    server releases `forward_in_flight` and dispatches the next
        //    queued forward.
        let runtime = stdin_ansi_parser::forward_timeout_runtime();
        // The control sender never waits, so a full input queue cannot stall the timeout
        // runtime's other deadlines.
        let sender_for_timer = self.send_input_control.clone();
        stdin_ansi_parser::schedule_timeout(
            runtime.handle(),
            self.stdin_ansi_parser.clone(),
            kind,
            token,
            kind.timeout(),
            move |token, reply_bytes| {
                let _ = sender_for_timer.send(
                    InputInstruction::ForwardedReplyFromHostComplete { token, reply_bytes }
                        .with_server_generation(origin),
                );
            },
        );
        self.flush_terminal_queries(origin);
    }

    fn flush_terminal_queries(&self, origin: Option<u64>) {
        // Account for the write in physical stdout order, including the startup probe.
        let mut writer = self.os_input.get_stdout_writer();
        let ready = {
            let mut parser = self.stdin_ansi_parser.lock().unwrap();
            if parser.forward_generation != origin {
                return;
            }
            parser.ready_terminal_queries()
        };
        for query in ready {
            let _ = writer.write_all(&query).and_then(|()| writer.flush());
        }
    }
}

#[cfg(feature = "attachment-test-support")]
#[path = "unit/publication_destination.rs"]
pub(crate) mod publication_fixture;
