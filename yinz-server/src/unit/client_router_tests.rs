use super::*;
use crate::background_jobs::BackgroundJob;
use crate::capturing_os::CapturingOs;
use crate::pty::PtyInstruction;
use crate::pty_writer::PtyWriteInstruction;
use std::collections::HashMap;
use yinz_runtime::channels::{self, Receiver};
use yinz_types::diagnostics::ErrorContext;
use yinz_types::internal_ids::{ProcessId, TerminalId};
use yinz_types::pane_size::Size;

#[test]
fn subscriptions_received_during_initialization_are_retained_once() {
    for event_types in [
        vec!["PaneUpdate".into()],
        vec!["agent_lifecycle".into(), "PaneUpdate".into()],
    ] {
        let instruction = ClientToServerMsg::SubscribeToEvents {
            event_types,
            options: Default::default(),
        };
        let os = CapturingOs::default();
        let mut retry = VecDeque::new();
        subscribe_to_events(None, &os, CLIENT_1, instruction, Some(&mut retry)).unwrap();
        assert_eq!(
            retry.len(),
            1,
            "the complete subscription must wait for initialization"
        );
        let (session, threads) = paused_session();
        subscribe_to_events(
            Some(&session.senders),
            &os,
            CLIENT_1,
            retry.pop_front().unwrap(),
            Some(&mut retry),
        )
        .unwrap();
        assert!(retry.is_empty());
        assert!(matches!(
            threads.plugin_receiver.try_recv().unwrap().0,
            PluginInstruction::SubscribeCliClientToEvents {
                client_id: CLIENT_1,
                ..
            }
        ));
        assert!(threads.plugin_receiver.is_empty());
    }
}

#[test]
fn reports_are_accepted_while_consumers_are_paused_and_rejected_for_closed_queues() {
    use {
        yinz_runtime::channels::Shutdown, yinz_types::agent::report::AgentReport,
        yinz_types::agent::report::AgentReportState,
    };
    let shutdown = Shutdown::default();
    let (tx, rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_context()),
        to_screen: Some(shutdown.sender(tx)),
        ..Default::default()
    };
    let cloned_senders = senders.clone();
    let report = AgentReport {
        report_id: "00000000-0000-4000-8000-000000000001".into(),
        pane_id: yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        state: AgentReportState::Clear,
        event: None,
        trace: false,
        process_id: yinz_types::internal_ids::ProcessId::new(42),
        kind: "claude".into(),
    };
    let (release, gate) = std::sync::mpsc::channel();
    let (accepted, acknowledgement) = std::sync::mpsc::channel();
    let consumer = std::thread::spawn(move || {
        gate.recv().unwrap();
        rx.recv().unwrap().0
    });
    accept_agent_report(Some(&senders), report.clone(), |reply| {
        accepted.send(reply).unwrap();
        Ok(())
    })
    .unwrap();
    assert_eq!(
        acknowledgement
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
        ServerToClientMsg::AgentReportAccepted {
            report_id: report.report_id.clone()
        }
    );
    release.send(()).unwrap();
    assert!(
        matches!(consumer.join().unwrap(), ScreenInstruction::AgentReport(received, _) if received == report)
    );
    for shutting_down in [false, true] {
        if shutting_down {
            shutdown.begin();
        }
        for sender in [None, Some(&senders), Some(&cloned_senders)] {
            accept_agent_report(sender, report.clone(), |reply| {
                assert!(matches!(reply, ServerToClientMsg::LogError { .. }));
                Ok(())
            })
            .unwrap();
        }
    }
}

#[test]
fn a_sealed_source_asks_the_reporter_to_retry_without_queueing() {
    use yinz_types::agent::report::{AgentReport, AgentReportState};
    let (tx, rx) = yinz_runtime::channels::unbounded();
    let senders = ThreadSenders {
        context: Some(crate::test_context()),
        to_screen: Some(yinz_runtime::channels::SenderWithContext::new(tx)),
        ..Default::default()
    };
    let report = AgentReport {
        report_id: "00000000-0000-4000-8000-000000000002".into(),
        pane_id: yinz_types::data::PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(1)),
        state: AgentReportState::Clear,
        event: None,
        trace: false,
        process_id: yinz_types::internal_ids::ProcessId::new(42),
        kind: "claude".into(),
    };
    for sealed in [true, false] {
        *senders.agent_reports_sealed.lock().unwrap() = sealed;
        let mut replies = Vec::new();
        accept_agent_report(Some(&senders), report.clone(), |reply| {
            replies.push(reply);
            Ok(())
        })
        .unwrap();
        let report_id = report.report_id.clone();
        if sealed {
            assert_eq!(
                replies,
                vec![ServerToClientMsg::AgentReportRetry { report_id }]
            );
            assert!(rx.try_recv().is_err(), "a sealed report must not be queued");
        } else {
            assert_eq!(
                replies,
                vec![ServerToClientMsg::AgentReportAccepted { report_id }]
            );
            assert!(matches!(
                rx.try_recv().unwrap().0,
                ScreenInstruction::AgentReport(received, _) if received == report
            ));
        }
    }
}

fn modifiers(of: &[KeyModifier]) -> BTreeSet<KeyModifier> {
    of.iter().cloned().collect()
}

/// The bug this guards: every `Ctrl` chord in a burst of editing broadcast its own
/// `ModifiersHeld` to every plugin, restating a fact none of them had stopped believing.
#[test]
fn an_unchanged_inferred_modifier_set_is_restated_only_once_an_interval() {
    let start = Instant::now();
    let mut last = None;
    let ctrl = modifiers(&[KeyModifier::Ctrl]);
    assert!(
        should_report_inferred_modifiers(&mut last, &ctrl, start),
        "the first chord has nothing to be redundant with"
    );
    assert!(
        !should_report_inferred_modifiers(&mut last, &ctrl, start + Duration::from_millis(900)),
        "the same set inside the interval says nothing new"
    );
    assert!(
        should_report_inferred_modifiers(&mut last, &ctrl, start + Duration::from_secs(1)),
        "once the interval is up the hold has to be restated or a consumer times it out"
    );
}

#[test]
fn a_changed_inferred_modifier_set_is_reported_at_once() {
    let start = Instant::now();
    let mut last = None;
    assert!(should_report_inferred_modifiers(
        &mut last,
        &modifiers(&[KeyModifier::Ctrl]),
        start
    ));
    assert!(
        should_report_inferred_modifiers(
            &mut last,
            &modifiers(&[KeyModifier::Alt]),
            start + Duration::from_millis(10)
        ),
        "a different set is news no matter how soon it arrives"
    );
    assert!(
        should_report_inferred_modifiers(
            &mut last,
            &modifiers(&[KeyModifier::Alt, KeyModifier::Ctrl]),
            start + Duration::from_millis(20)
        ),
        "so is the same modifier joined by another"
    );
}

/// A suppressed chord must not push the deadline out, or a fast enough typist would keep the
/// hold from ever being restated and a consumer would time it out mid-hold.
#[test]
fn suppressing_a_chord_does_not_slide_the_interval() {
    let start = Instant::now();
    let mut last = None;
    let alt = modifiers(&[KeyModifier::Alt]);
    assert!(should_report_inferred_modifiers(&mut last, &alt, start));
    for elapsed_ms in [400, 800] {
        assert!(!should_report_inferred_modifiers(
            &mut last,
            &alt,
            start + Duration::from_millis(elapsed_ms)
        ));
    }
    assert!(should_report_inferred_modifiers(
        &mut last,
        &alt,
        start + Duration::from_millis(1200)
    ));
}

const CLIENT_1: ClientId = ClientId::new(1);
const CLIENT_99: ClientId = ClientId::new(99);

/// The receiving ends of a session's threads. Nothing consumes any of them, so the screen,
/// the plugins and the server are all paused: whatever a route thread does must not wait on
/// one of them.
struct PausedThreads {
    to_server: SenderWithContext<ServerInstruction>,
    screen_receiver: Receiver<(ScreenInstruction, ErrorContext)>,
    plugin_receiver: Receiver<(PluginInstruction, ErrorContext)>,
    server_receiver: Receiver<(ServerInstruction, ErrorContext)>,
    pty_receiver: Receiver<(PtyInstruction, ErrorContext)>,
    _pty_writer_receiver: Receiver<(PtyWriteInstruction, ErrorContext)>,
    _background_jobs_receiver: Receiver<(BackgroundJob, ErrorContext)>,
}

/// A session under the default configuration whose threads are all paused.
fn paused_session() -> (SessionMetaData, PausedThreads) {
    let shutdown = channels::Shutdown::default();
    let (to_server, server_receiver) = channels::bounded(50);
    let to_server = shutdown.sender(to_server);
    let (to_screen, screen_receiver) = channels::unbounded();
    let (to_plugin, plugin_receiver) = channels::unbounded();
    let (to_pty, pty_receiver) = channels::unbounded();
    let (to_pty_writer, pty_writer_receiver) = channels::unbounded();
    let (to_background_jobs, background_jobs_receiver) = channels::unbounded();
    let session = SessionMetaData {
        final_save: Default::default(),
        shutdown,
        senders: ThreadSenders {
            launches: Default::default(),
            to_screen: Some(SenderWithContext::new(to_screen)),
            to_pty: Some(SenderWithContext::new(to_pty)),
            to_plugin: Some(SenderWithContext::new(to_plugin)),
            to_pty_writer: Some(SenderWithContext::new(to_pty_writer)),
            to_background_jobs: Some(SenderWithContext::new(to_background_jobs)),
            to_server: Some(to_server.clone()),
            session: Default::default(),
            session_checkpoint: Default::default(),
            session_ownership: None,
            session_update_quiesced: Default::default(),
            initial_tabs_pending: Default::default(),
            initial_layout_pending: Default::default(),
            agent_reports_sealed: Default::default(),
            render_pacing: Default::default(),
            context: Some(crate::test_context()),
        }
        .or_sink(),
        data_access: std::sync::Arc::new(yinz_storage::data_access::DataAccess::sqlite(
            std::path::Path::new("/unused"),
        )),
        default_shell: None,
        current_input_modes: HashMap::new(),
        session_configuration: Default::default(),
        effective_layout: Default::default(),
        key_passthrough_clients: HashMap::new(),
        locked_escapes: HashMap::new(),
        input_layers: Default::default(),
        command_palette_restore_modes: HashMap::new(),
        pending_mouse_updates: Vec::new(),
        keyboards: HashMap::new(),
        screen_thread: None,
        pty_thread: None,
        plugin_thread: None,
        web_server: None,
        pty_writer_thread: None,
        background_jobs_thread: None,
        config_file_path: None,
        config_dir: None,
    };
    let threads = PausedThreads {
        to_server,
        screen_receiver,
        plugin_receiver,
        server_receiver,
        pty_receiver,
        _pty_writer_receiver: pty_writer_receiver,
        _background_jobs_receiver: background_jobs_receiver,
    };
    (session, threads)
}

#[test]
fn closed_router_queues_are_logged_without_skipping_client_cleanup() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_ipc::ipc::IpcSenderWithContext;

    thread_local! {
        static LOGS: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
    }
    struct Logger;
    impl log::Log for Logger {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() == log::Level::Error
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) {
                LOGS.with(|logs| {
                    if let Some(logs) = logs.borrow_mut().as_mut() {
                        logs.push(record.args().to_string());
                    }
                });
            }
        }
        fn flush(&self) {}
    }
    log::set_logger(&Logger).unwrap();
    log::set_max_level(log::LevelFilter::Error);

    for (shutting_down, poisoned) in [(false, false), (true, false), (false, true)] {
        let (mut session, threads) = paused_session();
        let (screen, screen_receiver) = channels::unbounded();
        let (plugin, plugin_receiver) = channels::unbounded();
        session.senders.to_screen = Some(session.shutdown.sender(screen));
        session.senders.to_plugin = Some(session.shutdown.sender(plugin));
        drop((screen_receiver, plugin_receiver));
        if shutting_down {
            session.shutdown.begin();
        }
        let session = Arc::new(RwLock::new(Some(session)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("closed-queues.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let client =
            LocalSocketStream::connect(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
        if poisoned {
            let poisoned_session = session.clone();
            assert!(thread::spawn(move || {
                let _guard = poisoned_session.write().unwrap();
                panic!("poison session metadata before client disconnect");
            })
            .join()
            .is_err());
            drop(sender);
        } else {
            if !shutting_down {
                // A routed action can fail after the screen exits. The next
                // messages and the final disconnect must still be processed.
                sender
                    .send_client_msg(cli_action(Action::WriteChars { chars: "x".into() }))
                    .unwrap();
            }
            for message in [
                ClientToServerMsg::HostTerminalFocusChanged { focused: true },
                ClientToServerMsg::ModifiersHeld {
                    modifiers: BTreeSet::new(),
                },
                ClientToServerMsg::ClientExited,
            ] {
                sender.send_client_msg(message).unwrap();
            }
        }
        LOGS.with(|logs| *logs.borrow_mut() = Some(Vec::new()));
        let result = route_thread_main(
            session.clone(),
            Arc::new(RwLock::new(SessionState::new())),
            Box::new(CapturingOs::default()),
            threads.to_server.clone(),
            IpcReceiverWithContext::new(listener.accept().unwrap()),
            CLIENT_1,
            Duration::from_secs(5),
        );
        let logs = LOGS.with(|logs| logs.borrow_mut().take().unwrap());
        result.unwrap();
        if poisoned {
            assert!(logs
                .iter()
                .any(|line| line.contains("cancelling disconnected escape")));
        } else if shutting_down {
            assert!(
                logs.is_empty(),
                "expected shutdown sends were logged: {logs:?}"
            );
        } else {
            for target in ["screen", "plugin"] {
                assert!(
                    logs.iter().any(|line| {
                        line.contains("failed to handle instruction for client 1")
                            && line.contains(&format!("failed to send message to {target}"))
                    }),
                    "missing {target} send error: {logs:?}"
                );
            }
        }
        assert!(matches!(
            threads.server_receiver.try_recv().unwrap().0,
            ServerInstruction::RemoveClient(CLIENT_1)
        ));
        assert!(threads.server_receiver.is_empty());
    }
}

#[test]
fn legacy_lf_identity_follows_live_mode_and_keybindings() {
    let (mut session, _threads) = paused_session();
    let ctrl_j = KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier();
    let enter = KeyWithModifier::new(BareKey::Enter);
    let mut config = yinz_config::config::Config::default();
    config.options.default_mode = Some(InputMode::Normal);
    config
        .keybinds
        .get_input_mode_mut(&InputMode::Pane)
        .insert(ctrl_j.clone(), vec![Action::NoOp]);
    session
        .session_configuration
        .set_client_runtime_configuration(CLIENT_1, config.clone());
    assert_eq!(legacy_lf_key(&session, CLIENT_1), enter);
    session
        .change_input_mode(CLIENT_1, InputMode::Pane, None)
        .unwrap();
    assert_eq!(legacy_lf_key(&session, CLIENT_1), ctrl_j);
    session
        .key_passthrough_clients
        .insert(CLIENT_1, PaneId::Terminal(TerminalId::new(9)));
    assert_eq!(legacy_lf_key(&session, CLIENT_1), ctrl_j);
    config
        .keybinds
        .get_input_mode_mut(&InputMode::Pane)
        .insert(ctrl_j.clone(), vec![]);
    session
        .session_configuration
        .set_client_runtime_configuration(CLIENT_1, config);
    assert_eq!(legacy_lf_key(&session, CLIENT_1), enter);
}

#[test]
fn interactive_paste_follows_live_mode_without_changing_cli_or_targeted_paste() {
    let (mut session, _threads) = paused_session();
    let mut config = yinz_config::config::Config::default();
    config.options.default_mode = Some(InputMode::Normal);
    session
        .session_configuration
        .set_saved_configuration(config);
    let paste = Action::Paste {
        chars: "pasted text\nλ".into(),
        pane_id: None,
    };
    let input = "pasted text\nλ".as_bytes().to_vec();
    let writes = [b"\x1b[200~".to_vec(), input.clone(), b"\x1b[201~".to_vec()]
        .into_iter()
        .map(|bytes| Action::Write {
            key_with_modifier: None,
            bytes,
            is_kitty_keyboard_protocol: false,
        })
        .collect::<Vec<_>>();
    // The initial/default mode stays Normal while the same client changes mode at runtime.
    assert_eq!(
        resolve_client_paste(paste.clone(), false, &session, CLIENT_1),
        writes
    );
    for (mode, expected) in [
        (
            InputMode::EnterSearch,
            vec![Action::SearchInput {
                input: input.clone(),
            }],
        ),
        (
            InputMode::RenamePane,
            vec![Action::PaneNameInput {
                input: input.clone(),
            }],
        ),
        (
            InputMode::RenameTab,
            vec![Action::TabNameInput {
                input: input.clone(),
            }],
        ),
        (InputMode::Pane, vec![]),
        (InputMode::Locked, writes.clone()),
        (InputMode::Normal, writes.clone()),
    ] {
        session.change_input_mode(CLIENT_1, mode, None).unwrap();
        assert_eq!(
            resolve_client_paste(paste.clone(), false, &session, CLIENT_1),
            expected,
            "interactive paste in {mode:?}",
        );
        assert_eq!(
            resolve_client_paste(paste.clone(), true, &session, CLIENT_1),
            vec![paste.clone()],
            "CLI paste must not depend on {mode:?}",
        );
        let targeted = Action::Paste {
            chars: "targeted".into(),
            pane_id: Some(PaneId::Terminal(TerminalId::new(9))),
        };
        assert_eq!(
            resolve_client_paste(targeted.clone(), false, &session, CLIENT_1),
            vec![targeted],
        );
    }
    session
        .change_input_mode(CLIENT_1, InputMode::EnterSearch, None)
        .unwrap();
    session
        .key_passthrough_clients
        .insert(CLIENT_1, PaneId::Terminal(TerminalId::new(9)));
    assert_eq!(
        resolve_client_paste(paste, false, &session, CLIENT_1),
        writes
    );
}

#[test]
fn report_router_acknowledges_with_screen_and_plugins_paused_and_no_active_client() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_ipc::ipc::IpcSenderWithContext;
    use {yinz_types::agent::report::AgentReport, yinz_types::agent::report::AgentReportState};
    let (session, threads) = paused_session();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.sock");
    let listener = ListenerOptions::new()
        .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
        .create_sync()
        .unwrap();
    let client =
        LocalSocketStream::connect(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .unwrap();
    let server = listener.accept().unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
    let report = AgentReport {
        report_id: "00000000-0000-4000-8000-000000000001".into(),
        pane_id: yinz_types::data::PaneId::Terminal(TerminalId::new(2)),
        state: AgentReportState::Clear,
        event: None,
        trace: false,
        process_id: ProcessId::new(42),
        kind: "claude".into(),
    };
    sender
        .send_client_msg(ClientToServerMsg::AgentReport(report.clone()))
        .unwrap();
    let session = Arc::new(RwLock::new(Some(session)));
    // Keep the session owner alive while the router exits. Dropping SessionMetaData sends
    // thread Exit instructions, which are unrelated to reporting.
    let router_session = session.clone();
    let os = CapturingOs::default();
    let router_os = os.clone();
    let to_server = threads.to_server.clone();
    let (finished, done) = std::sync::mpsc::channel();
    let router = std::thread::spawn(move || {
        let result = route_thread_main(
            router_session,
            Arc::new(RwLock::new(SessionState::new())),
            Box::new(router_os),
            to_server,
            IpcReceiverWithContext::new(server),
            CLIENT_99,
            Duration::from_secs(1),
        );
        finished.send(result).unwrap();
    });
    // Neither consumer is running. The router must finish without their participation.
    done.recv_timeout(Duration::from_secs(1)).unwrap().unwrap();
    router.join().unwrap();
    assert_eq!(
        os.server_to_client_messages.lock().get(&CLIENT_99).unwrap(),
        &vec![ServerToClientMsg::AgentReportAccepted {
            report_id: report.report_id.clone()
        }]
    );
    assert!(matches!(threads.screen_receiver.try_recv().unwrap().0,
        ScreenInstruction::AgentReport(queued, _) if queued == report));
    assert!(threads.plugin_receiver.is_empty());
    let removals = threads
        .server_receiver
        .try_iter()
        .filter(|(message, _)| matches!(message, ServerInstruction::RemoveClient(CLIENT_99)))
        .count();
    assert_eq!(removals, 1, "the route removes its client once");
}

#[test]
fn agent_control_routes_explicit_targets_replies_and_removes_the_client_once() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_ipc::ipc::IpcSenderWithContext;
    use yinz_types::agent::control::{
        AgentOutcome, AgentRequest, AgentResponse, ProviderUsageStatus,
    };
    use yinz_types::agent::AgentSpawnSpec;

    for ready in [true, false] {
        let (session, threads) = paused_session();
        let session = Arc::new(RwLock::new(Some(session)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-control.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let client =
            LocalSocketStream::connect(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .unwrap();
        let server = listener.accept().unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
        let prompt = AgentRequest::Prompt {
            preserve_draft: false,
            submission_id: None,
            pane_id: PaneId::Terminal(TerminalId::new(2)),
            expected_session_id: Some("conversation-7".into()),
            prompt: "Review this diff.\nExplain the result.".into(),
            wait: true,
            timeout_ms: 60_000,
            accept_steered: false,
        };
        let clear = AgentRequest::ClearDraft {
            pane_id: PaneId::Terminal(TerminalId::new(2)),
            expected_session_id: "conversation-7".into(),
            input_revision: 42,
            confirm_discard: true,
            interrupted: false,
            timeout_ms: 30_000,
        };
        for request in [
            prompt.clone(),
            clear.clone(),
            AgentRequest::Spawn {
                placement: Default::default(),

                spec: AgentSpawnSpec {
                    kind: Some("zsh".into()),
                    ..Default::default()
                },
                cwd: Some(dir.path().to_path_buf()),
                project: None,
                remote_host: None,
            },
            AgentRequest::Usage {
                provider: "unsupported-fixture".into(),
            },
        ] {
            sender
                .send_client_msg(ClientToServerMsg::AgentControl(request))
                .unwrap();
        }
        sender
            .send_client_msg(ClientToServerMsg::ClientExited)
            .unwrap();
        let router_session = if ready {
            session.clone()
        } else {
            Arc::new(RwLock::new(None))
        };
        let os = CapturingOs::default();
        let router_os = os.clone();
        let to_server = threads.to_server.clone();
        let (finished, done) = std::sync::mpsc::channel();
        let router = std::thread::spawn(move || {
            let result = route_thread_main(
                router_session,
                Arc::new(RwLock::new(SessionState::new())),
                Box::new(router_os),
                to_server,
                IpcReceiverWithContext::new(server),
                CLIENT_99,
                Duration::from_secs(1),
            );
            finished.send(result).unwrap();
        });
        // A prompt is handed to Screen without waiting on it. The connection can close
        // while consumers are paused, and the router must preserve its target and identity.
        done.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        router.join().unwrap();
        if ready {
            assert!(matches!(threads.screen_receiver.try_recv().unwrap().0,
                ScreenInstruction::AgentControl(queued, CLIENT_99) if queued == prompt));
            assert!(matches!(threads.screen_receiver.try_recv().unwrap().0,
                ScreenInstruction::AgentControl(queued, CLIENT_99) if queued == clear));
        }
        assert!(threads.screen_receiver.is_empty());
        let mut replies = os
            .server_to_client_messages
            .lock()
            .get(&CLIENT_99)
            .unwrap()
            .clone();
        assert_eq!(replies.pop(), Some(ServerToClientMsg::UnblockInputThread));
        let Some(ServerToClientMsg::AgentControl(usage_response)) = replies.pop() else {
            panic!("expected provider usage response");
        };
        if ready {
            assert_eq!(usage_response.outcome, AgentOutcome::Ok);
            let usage = usage_response.usage.unwrap();
            assert_eq!(usage.provider, "unsupported-fixture");
            assert_eq!(usage.status, ProviderUsageStatus::Unsupported);
            assert!(usage.windows.is_empty());
        } else {
            assert_eq!(
                usage_response,
                AgentResponse::new(AgentOutcome::StatusUnavailable)
            );
        }
        let mut expected = Vec::new();
        if !ready {
            expected.push(ServerToClientMsg::AgentControl(AgentResponse::new(
                AgentOutcome::StatusUnavailable,
            )));
        }
        expected.push(ServerToClientMsg::UnblockInputThread);
        if !ready {
            expected.push(ServerToClientMsg::AgentControl(AgentResponse::new(
                AgentOutcome::StatusUnavailable,
            )));
        }
        expected.push(ServerToClientMsg::UnblockInputThread);
        let mut rejected = AgentResponse::new(if ready {
            AgentOutcome::Rejected
        } else {
            AgentOutcome::StatusUnavailable
        });
        if ready {
            rejected.message = Some(format!("agent spawn requires a recognized agent command. Use --kind with a recognized kind: {}. Alternatively, use --file PATH (or --file - for stdin) with a JSON object containing a recognized executable in command and optional args.", yinz_types::agent::KINDS.join(", ")));
        }
        expected.push(ServerToClientMsg::AgentControl(rejected));
        expected.push(ServerToClientMsg::UnblockInputThread);
        assert_eq!(replies, expected);
        assert!(threads.plugin_receiver.is_empty());
        assert_eq!(
            threads
                .server_receiver
                .try_iter()
                .filter(|(message, _)| matches!(
                    message,
                    ServerInstruction::RemoveClient(CLIENT_99)
                ))
                .count(),
            1
        );
    }
}

#[test]
fn kitty_probe_routing_preserves_client_lifecycle_order() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_ipc::ipc::{IpcSenderWithContext, PixelDimensions};
    use yinz_types::pane_size::{Size, SizeInPixels};

    for first_message in [
        ClientToServerMsg::FirstClientConnected {
            cli_assets: Default::default(),
        },
        ClientToServerMsg::AttachClient {
            cli_assets: Default::default(),
            tab_number_to_focus: None,
            pane_to_focus: None,
        },
    ] {
        let (session, threads) = paused_session();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kitty.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let client =
            LocalSocketStream::connect(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .unwrap();
        let server = listener.accept().unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
        let reported_pixels = PixelDimensions {
            text_area_size: Some(SizeInPixels {
                width: 800,
                height: 480,
            }),
            text_area_grid_size: Some(Size { cols: 80, rows: 24 }),
            character_cell_size: None,
        };
        for message in [
            first_message,
            ClientToServerMsg::TerminalPixelDimensions {
                pixel_dimensions: reported_pixels,
            },
            ClientToServerMsg::KittyGraphicsSupport { supported: false },
            ClientToServerMsg::KittyGraphicsSupport { supported: true },
            ClientToServerMsg::KittyKeyboardSupport { supported: true },
            ClientToServerMsg::WindowVisibility { visible: false },
            ClientToServerMsg::ClientExited,
        ] {
            sender.send_client_msg(message).unwrap();
        }
        let session = Arc::new(RwLock::new(Some(session)));
        // Leave both consumers paused: the router must queue registration, answers and
        // removal together, even when the server has not begun handling the first message.
        route_thread_main(
            session.clone(),
            Arc::new(RwLock::new(SessionState::new())),
            Box::new(CapturingOs::default()),
            threads.to_server.clone(),
            IpcReceiverWithContext::new(server),
            CLIENT_1,
            Duration::from_secs(1),
        )
        .unwrap();
        let instructions: Vec<_> = threads
            .server_receiver
            .try_iter()
            .map(|(instruction, _)| instruction)
            .collect();
        assert!(
            matches!(
                instructions.as_slice(),
                [
                    ServerInstruction::FirstClientConnected(_, CLIENT_1)
                        | ServerInstruction::AttachClient(_, _, _, CLIENT_1),
                    ServerInstruction::TerminalPixelDimensions {
                        client_id: CLIENT_1,
                        ..
                    },
                    ServerInstruction::KittyGraphicsSupport {
                        client_id: CLIENT_1,
                        supported: false
                    },
                    ServerInstruction::KittyGraphicsSupport {
                        client_id: CLIENT_1,
                        supported: true
                    },
                    ServerInstruction::KittyKeyboardSupport {
                        client_id: CLIENT_1,
                        supported: true
                    },
                    ServerInstruction::WindowVisibility {
                        client_id: CLIENT_1,
                        visible: false
                    },
                    ServerInstruction::RemoveClient(CLIENT_1),
                ]
            ),
            "{instructions:?}"
        );
        assert!(
            matches!(instructions.get(1), Some(ServerInstruction::TerminalPixelDimensions {
            pixel_dimensions, ..
        }) if *pixel_dimensions == reported_pixels)
        );
        assert!(
            threads.screen_receiver.is_empty(),
            "the probe bypassed client registration"
        );
    }
}

#[test]
fn startup_retries_without_client_traffic_and_preserves_fifo_after_timeout() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_ipc::ipc::IpcSenderWithContext;

    for timeout_first in [false, true] {
        let (session, threads) = paused_session();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("startup.sock");
        let listener = ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let client =
            LocalSocketStream::connect(path.as_path().to_fs_name::<GenericFilePath>().unwrap())
                .unwrap();
        let server = listener.accept().unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
        let os = CapturingOs::default();
        let router_os = os.clone();
        let to_server = threads.to_server.clone();
        let router = thread::spawn(move || {
            let router_session =
                publish_on_session_wait(session, if timeout_first { 2 } else { 1 });
            route_thread_main(
                router_session.clone(),
                Arc::new(RwLock::new(SessionState::new())),
                Box::new(router_os),
                to_server,
                IpcReceiverWithContext::new(server),
                CLIENT_1,
                Duration::from_secs(5),
            )
            .unwrap();
            router_session
        });
        sender
            .send_client_msg(ClientToServerMsg::BackgroundColor {
                color: "rgb:aa/bb/cc".into(),
            })
            .unwrap();
        let mut send_support = || {
            for supported in [true, false] {
                sender
                    .send_client_msg(ClientToServerMsg::SixelSupport { supported })
                    .unwrap();
            }
        };
        if timeout_first {
            os.server_to_client_messages.wait_until(
                "the readiness timeout to unblock the client",
                Duration::from_secs(15),
                |messages| {
                    messages
                        .get(&CLIENT_1)
                        .filter(|messages| {
                            messages.contains(&ServerToClientMsg::UnblockInputThread)
                        })
                        .map(|_| ())
                },
            );
            assert!(threads.screen_receiver.is_empty());
            // After a timeout, more traffic restarts the wait. The queued
            // background must still reach the screen first.
            send_support();
        }
        // Without a timeout, publishing the session alone must wake the router.
        assert!(matches!(
            threads.screen_receiver.recv_timeout(Duration::from_secs(5)).unwrap().0,
            ScreenInstruction::TerminalBackgroundColor(CLIENT_1, color) if color == "rgb:aa/bb/cc"
        ));
        if !timeout_first {
            send_support();
        }
        for expected in [true, false] {
            assert!(
                matches!(threads.screen_receiver.recv_timeout(Duration::from_secs(5)).unwrap().0,
                ScreenInstruction::SetSixelSupport { client_id: CLIENT_1, supported } if supported == expected)
            );
        }
        sender
            .send_client_msg(ClientToServerMsg::ClientExited)
            .unwrap();
        // Keep the session alive while checking the final queue. Dropping
        // session metadata also sends a shutdown instruction to the screen.
        let _session = router.join().unwrap();
        assert!(threads.screen_receiver.is_empty());
        assert_eq!(
            threads
                .server_receiver
                .try_iter()
                .filter(|(message, _)| matches!(message, ServerInstruction::RemoveClient(CLIENT_1)))
                .count(),
            1
        );
    }
}

/// A terminal that a window manager resizes while the session is being created must end up laid
/// out at the new size: the router holds the resize until publication, by which time the screen
/// already has the size from the client's first message.
#[test]
fn a_resize_during_session_startup_follows_the_first_clients_size() {
    let first = Size { rows: 24, cols: 80 };
    let resized = Size {
        rows: 50,
        cols: 160,
    };
    let (session, threads) = paused_session();
    let published = Arc::new(RwLock::new(None));
    let state = Arc::new(RwLock::new(SessionState::new()));
    ON_SESSION_WAIT.with(|hook| {
        let (published, state) = (published.clone(), state.clone());
        *hook.borrow_mut() = Some(Box::new(move || {
            crate::publish_session(
                &mut Some(session),
                &state,
                &published,
                CLIENT_1,
                first,
                false,
            )
            .unwrap();
        }));
    });
    route_messages(
        &published,
        &state,
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![ClientToServerMsg::TerminalResize { new_size: resized }],
    );
    let sizes: Vec<_> = threads
        .screen_receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::RecomputeTabSize(CLIENT_1, size) => Some(size),
            _ => None,
        })
        .collect();
    assert_eq!(sizes, [first, resized]);
}

#[test]
fn watcher_signal_quit_exits_normally_without_terminating_the_session() {
    assert_watcher_exit(ClientToServerMsg::SignalQuit);
}

#[test]
fn watcher_quit_and_detach_actions_leave_the_session_running() {
    for action in [Action::Quit, Action::Detach] {
        assert_watcher_exit(ClientToServerMsg::Action {
            action,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        });
    }
}

fn assert_watcher_exit(message: ClientToServerMsg) {
    use interprocess::local_socket::traits::Listener;
    use yinz_ipc::ipc::IpcSenderWithContext;

    let (session, threads) = paused_session();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("watcher.sock");
    let listener = yinz_ipc::consts::ipc_bind(&path).unwrap();
    let client = yinz_ipc::consts::ipc_connect(&path).unwrap();
    let server = listener.accept().unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
    sender
        .send_client_msg(ClientToServerMsg::SixelSupport { supported: true })
        .unwrap();
    sender
        .send_client_msg(ClientToServerMsg::WindowVisibility { visible: false })
        .unwrap();
    sender.send_client_msg(message).unwrap();
    // An ignored exit request must fail the assertions without hanging the test.
    sender
        .send_client_msg(ClientToServerMsg::ClientExited)
        .unwrap();
    drop(sender);
    let mut state = SessionState::new();
    let watcher = state.new_client().unwrap();
    state.convert_client_to_watcher(watcher);
    let interactive = state.new_client().unwrap();
    state.interactive_clients.insert(interactive);
    let state = Arc::new(RwLock::new(state));
    let os = CapturingOs::default();
    let session = Arc::new(RwLock::new(Some(session)));
    route_thread_main(
        session.clone(),
        state.clone(),
        Box::new(os.clone()),
        threads.to_server.clone(),
        IpcReceiverWithContext::new(server),
        watcher,
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(
        os.server_to_client_messages.get().get(&watcher),
        Some(&vec![
            // One for each of the two reports.
            ServerToClientMsg::UnblockInputThread,
            ServerToClientMsg::UnblockInputThread,
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal
            },
        ])
    );
    let instructions: Vec<_> = threads
        .server_receiver
        .try_iter()
        .map(|(instruction, _)| instruction)
        .collect();
    assert!(
        matches!(instructions.as_slice(), [
            ServerInstruction::WindowVisibility { client_id, visible: false },
            ServerInstruction::RemoveClient(id),
        ] if *client_id == watcher && *id == watcher),
        "{instructions:?}"
    );
    let screen: Vec<_> = threads
        .screen_receiver
        .try_iter()
        .map(|(message, _)| message)
        .collect();
    assert!(
        matches!(screen.as_slice(), [
        ScreenInstruction::SetSixelSupport { client_id, supported: true },
        ScreenInstruction::RemoveWatcherClient(removed),
    ] if *client_id == watcher && *removed == watcher),
        "{screen:?}"
    );
    assert!(state
        .read()
        .unwrap()
        .interactive_client_ids()
        .contains(&interactive));
}

const EMPTY_ACTION: &[u8] = &[0x4a, 2, 0x0a, 0];
const RETIRED_ARRANGE: &[u8] = &[0x4a, 5, 0x0a, 3, 0xa2, 0x0a, 0];
const ROUTER_TEST_TIMEOUT: Duration = Duration::from_secs(10);

fn retired_action_router(
    watch: bool,
    first_message_timeout: Duration,
) -> (
    interprocess::local_socket::Stream,
    CapturingOs,
    PausedThreads,
    ClientId,
    ClientId,
    thread::JoinHandle<Result<()>>,
) {
    use interprocess::local_socket::traits::Listener;

    let (session, threads) = paused_session();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("retired.sock");
    let listener = yinz_ipc::consts::ipc_bind(&path).unwrap();
    let client = yinz_ipc::consts::ipc_connect(&path).unwrap();
    let server = listener.accept().unwrap();
    let mut state = SessionState::new();
    let origin = state.new_client().unwrap();
    if watch {
        state.convert_client_to_watcher(origin);
    } else {
        state.interactive_clients.insert(origin);
    }
    let target = state.new_client().unwrap();
    state.interactive_clients.insert(target);
    let os = CapturingOs::default();
    let router_os = os.clone();
    let to_server = threads.to_server.clone();
    let router = thread::spawn(move || {
        route_thread_main(
            Arc::new(RwLock::new(Some(session))),
            Arc::new(RwLock::new(state)),
            Box::new(router_os),
            to_server,
            IpcReceiverWithContext::new(server),
            origin,
            first_message_timeout,
        )
    });
    (client, os, threads, origin, target, router)
}

fn send_raw_action(stream: &mut impl std::io::Write, bytes: &[u8]) {
    stream
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .unwrap();
    stream.write_all(bytes).unwrap();
    stream.flush().unwrap();
}

fn wait_for_router_remove(threads: &PausedThreads, origin: ClientId) {
    assert!(matches!(
        threads.server_receiver.recv_timeout(ROUTER_TEST_TIMEOUT).unwrap().0,
        ServerInstruction::RemoveClient(id) if id == origin
    ));
}

#[test]
fn retired_arrange_ipc_action_gets_explicit_error() {
    use interprocess::TryClone;
    use yinz_ipc::ipc::IpcSenderWithContext;

    let (mut client, os, threads, origin, target, router) =
        retired_action_router(false, ROUTER_TEST_TIMEOUT);
    // Original ActionMsg includes a different live client ID in its metadata.
    let mut retired_with_target = vec![0x4a, 0, 0x0a, 3, 0xa2, 0x0a, 0, 0x18];
    retired_with_target.push(u8::try_from(target.get()).unwrap());
    assert!(target.get() < 128);
    retired_with_target[1] = (retired_with_target.len() - 2) as u8;

    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client.try_clone().unwrap());
    for (iteration, bytes) in [&retired_with_target[..], RETIRED_ARRANGE]
        .into_iter()
        .enumerate()
    {
        send_raw_action(&mut client, bytes);
        let expected_offset = iteration * 3;
        os.server_to_client_messages.wait_until(
            "retired action rejection",
            ROUTER_TEST_TIMEOUT,
            |messages| {
                let output = messages.get(&origin)?;
                let [ServerToClientMsg::LogError { lines }, ServerToClientMsg::UnblockInputThread] =
                    output.get(expected_offset..expected_offset + 2)?
                else {
                    return None;
                };
                assert!(
                    lines[0].contains("Arrange panes by project") && lines[0].contains("version")
                );
                assert!(!messages.contains_key(&target));
                Some(())
            },
        );
        assert!(threads.screen_receiver.is_empty());
        assert!(threads.plugin_receiver.is_empty());
        assert!(threads.server_receiver.is_empty());

        sender
            .send_client_msg(ClientToServerMsg::SixelSupport { supported: true })
            .unwrap();
        assert!(matches!(
            threads.screen_receiver.recv_timeout(ROUTER_TEST_TIMEOUT).unwrap().0,
            ScreenInstruction::SetSixelSupport { client_id, supported: true } if client_id == origin
        ));
        os.server_to_client_messages.wait_until(
            "supported request unblock",
            ROUTER_TEST_TIMEOUT,
            |messages| {
                (messages.get(&origin)?.get(expected_offset + 2)
                    == Some(&ServerToClientMsg::UnblockInputThread))
                .then_some(())
            },
        );
    }
    drop(sender);
    drop(client);
    wait_for_router_remove(&threads, origin);
    router.join().unwrap().unwrap();
    assert!(threads.server_receiver.is_empty());

    let (mut client, os, threads, watcher, target, router) =
        retired_action_router(true, ROUTER_TEST_TIMEOUT);
    send_raw_action(&mut client, RETIRED_ARRANGE);
    os.server_to_client_messages.wait_until(
        "watcher input unblock",
        ROUTER_TEST_TIMEOUT,
        |messages| {
            let output = messages.get(&watcher)?;
            assert_eq!(output, &[ServerToClientMsg::UnblockInputThread]);
            assert!(!messages.contains_key(&target));
            Some(())
        },
    );
    assert!(threads.screen_receiver.is_empty());
    assert!(threads.plugin_receiver.is_empty());
    drop(client);
    wait_for_router_remove(&threads, watcher);
    router.join().unwrap().unwrap();
}

#[test]
fn empty_and_retired_ipc_actions_preserve_first_read_timeout() {
    for bytes in [EMPTY_ACTION, RETIRED_ARRANGE] {
        let first_read_timeout = Duration::from_millis(250);
        let started = std::time::Instant::now();
        let (mut client, os, threads, origin, _, router) =
            retired_action_router(false, first_read_timeout);
        send_raw_action(&mut client, bytes);
        wait_for_router_remove(&threads, origin);
        assert!(started.elapsed() >= first_read_timeout);
        router.join().unwrap().unwrap();

        let messages = os.server_to_client_messages.get();
        if bytes == EMPTY_ACTION {
            assert!(!messages.contains_key(&origin));
        } else {
            assert!(matches!(
                messages[&origin].as_slice(),
                [
                    ServerToClientMsg::LogError { .. },
                    ServerToClientMsg::UnblockInputThread
                ]
            ));
        }
        // Keep the peer open through cleanup so EOF cannot satisfy the timeout test.
        drop(client);
    }
}

#[test]
fn empty_and_retired_ipc_actions_count_toward_malformed_budget() {
    use interprocess::TryClone;
    use yinz_ipc::ipc::IpcSenderWithContext;

    let (mut client, os, threads, origin, _, router) =
        retired_action_router(false, ROUTER_TEST_TIMEOUT);
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client.try_clone().unwrap());
    sender
        .send_client_msg(ClientToServerMsg::SixelSupport { supported: true })
        .unwrap();
    assert!(matches!(
        threads
            .screen_receiver
            .recv_timeout(ROUTER_TEST_TIMEOUT)
            .unwrap()
            .0,
        ScreenInstruction::SetSixelSupport { .. }
    ));
    for _ in 0..MAX_CONSECUTIVE_MALFORMED_MESSAGES - 2 {
        send_raw_action(&mut client, EMPTY_ACTION);
    }
    send_raw_action(&mut client, RETIRED_ARRANGE);
    send_raw_action(&mut client, EMPTY_ACTION);
    wait_for_router_remove(&threads, origin);
    router.join().unwrap().unwrap();
    assert!(threads.server_receiver.is_empty());
    assert!(
        matches!(os.server_to_client_messages.get()[&origin].as_slice(), [
        ServerToClientMsg::UnblockInputThread,
        ServerToClientMsg::LogError { .. },
        ServerToClientMsg::UnblockInputThread,
        ServerToClientMsg::Exit { exit_reason: ExitReason::Error(error) },
    ] if error.contains("desynchronised"))
    );
}

/// Run both socket routers and writers through a forced numeric collision. Retain the
/// real render states so an accepted ACK has an observable filesystem consequence.
#[test]
fn attachment_generation_refusal_and_replacement_have_independent_frame_one() {
    use interprocess::{local_socket::traits::Listener, TryClone};
    use yinz_bus::os_input_output::ClientTransport;
    use yinz_ipc::ipc::IpcSenderWithContext;
    use yinz_runtime::native_media::{MediaBudget, MediaRoot, MediaUsage};
    use yinz_terminal::output::{NativeRenderState, Staging, TransferImage};
    use yinz_types::{
        render_negotiation::{Decision, Offer, Request},
        structured_render::FrameBuilder,
    };

    fn next_native(
        rx: &mut IpcReceiverWithContext<ServerToClientMsg>,
    ) -> Option<ServerToClientMsg> {
        let deadline = Instant::now() + ROUTER_TEST_TIMEOUT;
        loop {
            match rx.recv_native_server_msg(Some(deadline)).msg()?.0 {
                ServerToClientMsg::UnblockInputThread => continue,
                msg => return Some(msg),
            }
        }
    }

    for acknowledge_source in [false, true] {
        let (session, threads) = paused_session();
        let state = Arc::new(RwLock::new(SessionState {
            attachments: session.senders.session.clone(),
            ..SessionState::new()
        }));
        let data = Arc::new(RwLock::new(Some(session)));
        let os = yinz_server_os::get_server_os_input().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("attachment.sock");
        let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
        let next = || {
            threads
                .server_receiver
                .recv_timeout(ROUTER_TEST_TIMEOUT)
                .unwrap()
                .0
        };
        let attach = || {
            let id = {
                let mut state = state.write().unwrap();
                state.next_client_id = Some(1);
                let id = state.new_client().unwrap();
                state.attach_interactive(id, true);
                id
            };
            let mut backend = os.clone();
            let raw = yinz_ipc::consts::ipc_connect(&socket).unwrap();
            let mut sender =
                IpcSenderWithContext::<ClientToServerMsg>::new(raw.try_clone().unwrap());
            let mut reader = sender.get_receiver::<ServerToClientMsg>().unwrap();
            reader.set_recv_timeout(Some(ROUTER_TEST_TIMEOUT)).unwrap();
            let receiver = backend.new_client(id, listener.accept().unwrap()).unwrap();
            receiver
                .bind_server_attachment(id.generation().unwrap())
                .unwrap();
            let router = thread::spawn({
                let state = state.clone();
                let data = data.clone();
                let bus = threads.to_server.clone();
                move || {
                    route_thread_main(
                        data,
                        state,
                        Box::new(backend),
                        bus,
                        receiver,
                        id,
                        ROUTER_TEST_TIMEOUT,
                    )
                }
            });
            os.send_to_client(
                id,
                ServerToClientMsg::Connected {
                    native_render_revision: Some(1),
                    warp_companions: false,
                    warp_held_terminals: false,
                    warp_agent_tracking: false,
                    warp_pane_metadata: false,
                    warp_terminal_state: 0,
                    signal_quit: false,
                    window_visibility: false,
                    update_protocol: 0,
                    server_version: String::new(),
                    server_host: String::new(),
                },
            )
            .unwrap();
            assert!(matches!(
                next_native(&mut reader),
                Some(ServerToClientMsg::Connected { .. })
            ));
            let mut offer = Offer::reader(None);
            offer.features |= yinz_types::render_negotiation::PANE_GRIDS;
            sender
                .send_client_msg(ClientToServerMsg::NativeRenderRequest(Request::Offer(
                    offer,
                )))
                .unwrap();
            let ServerInstruction::NativeRenderRequest(owner, Request::Offer(offer)) = next()
            else {
                panic!("expected Offer")
            };
            assert_eq!(owner, id);
            let agreement = offer.select(None).unwrap();
            os.send_to_client(
                id,
                ServerToClientMsg::NativeRenderResult(Decision::Selected(agreement.clone())),
            )
            .unwrap();
            assert!(matches!(
                next_native(&mut reader),
                Some(ServerToClientMsg::NativeRenderResult(Decision::Selected(_)))
            ));
            // Each attachment owns its budget, so only its own ACKs can return it.
            let mut render = NativeRenderState::negotiated(
                agreement,
                Some(MediaRoot::open(dir.path()).unwrap()),
                Some(MediaBudget::viewer()),
            );
            render.seq = 1;
            let image = TransferImage {
                key: (1, None),
                raster_revision: 0,
                width: 256,
                height: 256,
            };
            let Staging::Shared(path) = render.stage_image(image, &vec![3; 256 * 1024]) else {
                panic!("expected a staged image")
            };
            let mut frame = FrameBuilder::new(1, 1, 1);
            frame.set_full_repaint(true);
            os.send_to_client(
                id,
                ServerToClientMsg::RenderFrame {
                    frame: frame.finish(),
                },
            )
            .unwrap();
            let received = next_native(&mut reader);
            assert!(
                matches!(received, Some(ServerToClientMsg::RenderFrame { .. })),
                "frame one: {received:?}"
            );
            (id, sender, reader, raw, router, render, path)
        };
        let (old, mut old_sender, mut old_reader, _raw, old_router, mut old_render, old_path) =
            attach();
        os.send_to_client(
            old,
            ServerToClientMsg::RenderFrame {
                frame: Vec::with_capacity(64 * 1024 * 1024 + 1),
            },
        )
        .unwrap_err();
        assert!(matches!(
            next_native(&mut old_reader),
            Some(ServerToClientMsg::Exit { .. })
        ));
        assert!(matches!(
            old_reader.recv_native_server_msg(None),
            IpcRecv::Eof
        ));
        let mut drains = HashMap::new();
        crate::observe_native_refusal(old, &os, &state, &data, &mut drains).unwrap();
        let ScreenInstruction::SealNativePrefix(owner, high) =
            threads.screen_receiver.try_recv().unwrap().0
        else {
            panic!("missing seal")
        };
        assert_eq!((owner, high), (old, 1));
        old_render.retain_prefix(high);
        let mut retired = HashMap::from([(old, old_render)]);
        let (new, mut sender, mut reader, mut wire, router, render, new_path) = attach();
        let mut active = HashMap::from([(new, render)]);
        let held = MediaUsage {
            entries: 1,
            bytes: 256 * 1024,
        };
        let usage = |states: &HashMap<_, NativeRenderState>, id| states[&id].media_usage();
        assert_eq!(usage(&active, new), held);
        assert_eq!(usage(&retired, old), held);
        assert_eq!(old.get(), new.get());
        assert_ne!(old, new);
        let m = yinz_types::structured_render::PaneMouse {
            epoch: 1,
            revision: 0,
            token: 2,
            dx: 1,
            dy: 1,
            event: yinz_types::mouse::MouseEvent::new(),
        };
        sender
            .send_client_msg(ClientToServerMsg::PaneMouse(m))
            .unwrap();
        assert!(
            matches!(threads.screen_receiver.recv_timeout(ROUTER_TEST_TIMEOUT).unwrap().0,ScreenInstruction::PaneMouse(id,event) if id==new&&event==m)
        );
        let before = os.native_drain(old).unwrap();
        let ack = |expected, seq| {
            assert!(
                matches!(next(), ServerInstruction::NativeFrameAck(client, number) if client == expected && number == seq)
            );
            crate::route_native_ack(expected, seq, &os, &data).unwrap();
        };
        // Encoded RenderFrameAck(1), followed by A's full top-level generation on B.
        let mut replay = vec![0xda, 2, 2, 8, 1, 0xf2, 2, 16];
        replay.extend_from_slice(&old.generation().unwrap().0);
        send_raw_action(&mut wire, &replay);
        sender
            .send_client_msg(ClientToServerMsg::RenderFrameAck { seq: 2 })
            .unwrap();
        ack(new, 2);
        old_sender
            .send_client_msg(ClientToServerMsg::RenderFrameAck { seq: 2 })
            .unwrap();
        ack(old, 2);
        assert!(threads.screen_receiver.try_recv().is_err());
        assert!(!threads
            .plugin_receiver
            .try_iter()
            .any(|(msg, _)| matches!(msg, PluginInstruction::UserInput { .. })));
        assert_eq!(os.native_drain(old), Some(before));
        assert!(old_path.exists() && new_path.exists());
        assert_eq!(usage(&active, new), held);
        if acknowledge_source {
            old_sender
                .send_client_msg(ClientToServerMsg::RenderFrameAck { seq: 1 })
                .unwrap();
            ack(old, 1);
            let ScreenInstruction::RenderFrameAck { client_id, seq } =
                threads.screen_receiver.try_recv().unwrap().0
            else {
                panic!("missing A ACK")
            };
            assert!(NativeRenderState::acknowledge_recipient(
                &mut active,
                &mut retired,
                client_id,
                seq
            )
            .is_empty());
            assert!(!old_path.exists() && new_path.exists());
            assert_eq!(usage(&retired, old), MediaUsage::default());
            assert_eq!(usage(&active, new), held);
            old_sender
                .send_client_msg(ClientToServerMsg::ClientExited)
                .unwrap();
        } else {
            crate::native_drain_deadline(&mut drains, &os, before.1 + Duration::from_secs(31));
        }
        wait_for_router_remove(&threads, old);
        old_router.join().unwrap().unwrap();
        os.clone().remove_client(old).unwrap();
        state.write().unwrap().remove_client(old);
        retired.remove(&old);
        assert!(!old_path.exists() && new_path.exists());
        assert_eq!(usage(&active, new), held);
        assert!(os.abort_native_drain(old, Some(before.1)));
        sender
            .send_client_msg(ClientToServerMsg::RenderFrameAck { seq: 1 })
            .unwrap();
        ack(new, 1);
        let ScreenInstruction::RenderFrameAck { client_id, seq } =
            threads.screen_receiver.try_recv().unwrap().0
        else {
            panic!("missing B ACK")
        };
        NativeRenderState::acknowledge_recipient(&mut active, &mut retired, client_id, seq);
        assert!(!new_path.exists());
        assert_eq!(usage(&active, new), MediaUsage::default());
        os.send_to_client(
            new,
            ServerToClientMsg::RenderFrame {
                frame: FrameBuilder::new(1, 1, 2).finish(),
            },
        )
        .unwrap();
        assert!(matches!(
            next_native(&mut reader),
            Some(ServerToClientMsg::RenderFrame { .. })
        ));
        sender
            .send_client_msg(ClientToServerMsg::ClientExited)
            .unwrap();
        wait_for_router_remove(&threads, new);
        router.join().unwrap().unwrap();
    }
}

#[test]
fn compact_tooltip_addressed_actions_never_inherit_configured_key_authority() {
    use yinz_ipc::ipc::IpcSenderWithContext;
    for (cli, addressed, name) in [
        (false, true, "toggle_tooltip"),
        (true, true, "toggle_tooltip"),
        (true, false, "toggle_tooltip"),
        (false, true, "ordinary"),
    ] {
        let (client, _, threads, origin, target, router) =
            retired_action_router(false, ROUTER_TEST_TIMEOUT);
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
        sender
            .send_client_msg(ClientToServerMsg::Action {
                action: Action::KeybindPipe {
                    name: Some(name.into()),
                    payload: Some(target.to_string()),
                    args: None,
                    plugin: Some("compact-bar".into()),
                    plugin_id: None,
                    configuration: None,
                    launch_new: false,
                    skip_cache: false,
                    floating: None,
                    in_place: None,
                    cwd: None,
                    pane_title: None,
                },
                client_id: addressed.then_some(target),
                is_cli_client: cli,
                terminal_id: None,
            })
            .unwrap();
        loop {
            if let PluginInstruction::KeybindPipe {
                key_origin,
                cli_client_id,
                notification_end,
                name: received,
                ..
            } = threads
                .plugin_receiver
                .recv_timeout(ROUTER_TEST_TIMEOUT)
                .unwrap()
                .0
            {
                assert_eq!(key_origin, None);
                assert_eq!(received, name);
                assert_eq!(cli_client_id, if addressed { target } else { origin });
                drop(notification_end);
                break;
            }
        }
        drop(sender);
        wait_for_router_remove(&threads, origin);
        router.join().unwrap().unwrap();
    }
}

#[test]
fn legacy_scheme_git_alias_and_legacy_scheme_layout_alias_only_reply_to_sender() {
    use yinz_ipc::ipc::IpcSenderWithContext;
    let (client, os, threads, origin, target, router) =
        retired_action_router(false, ROUTER_TEST_TIMEOUT);
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
    for (i, git) in [true, false].into_iter().enumerate() {
        use yinz_types::input::{
            actions::Action,
            git_plugin::{GitPlugin, GitRevision},
            layout::{
                PluginAlias, Run, RunPlugin, RunPluginLocation, RunPluginOrAlias, TiledPaneLayout,
            },
        };
        let location = if git {
            RunPluginLocation::Git(GitPlugin {
                repo: "https://example.invalid/retired.git".into(),
                entrypoint: "main.scm".into(),
                revision: Some(GitRevision::Branch("main".into())),
            })
        } else {
            RunPluginLocation::File("old.scm".into())
        };
        let plugin = RunPluginOrAlias::Alias(PluginAlias {
            name: "hello".into(),
            configuration: None,
            initial_cwd: None,
            run_plugin: Some(RunPlugin {
                location,
                ..Default::default()
            }),
        });
        let action = if git {
            Action::LaunchOrFocusPlugin {
                plugin,
                should_float: false,
                move_to_focused_tab: false,
                should_open_in_place: false,
                close_replaced_pane: false,
                skip_cache: false,
                tab_id: None,
            }
        } else {
            Action::NewTab {
                layout_source: None,
                unresolved_layout_dir: None,
                tiled_layout: Some(TiledPaneLayout {
                    run: Some(Run::Plugin(plugin)),
                    ..Default::default()
                }),
                floating_layouts: vec![],
                swap_tiled_layouts: None,
                swap_floating_layouts: None,
                tab_name: None,
                should_change_focus_to_new_tab: true,
                cwd: None,
                initial_panes: None,
                first_pane_unblock_condition: None,
            }
        };
        sender
            .send_client_msg(ClientToServerMsg::Action {
                action,
                terminal_id: None,
                client_id: Some(target),
                is_cli_client: true,
            })
            .unwrap();
        os.server_to_client_messages.wait_until(
            "retired plugin refusal",
            ROUTER_TEST_TIMEOUT,
            |messages| {
                let output = messages.get(&origin)?;
                let [ServerToClientMsg::LogError { lines }, ServerToClientMsg::UnblockInputThread] =
                    output.get(2 * i..2 * i + 2)?
                else {
                    return None;
                };
                assert!(lines.join(" ").contains("plugin.kdl"));
                assert!(!messages.contains_key(&target));
                Some(())
            },
        );
        assert!(
            threads.screen_receiver.is_empty()
                && threads.plugin_receiver.is_empty()
                && threads.server_receiver.is_empty()
        );
    }
    drop(sender);
    wait_for_router_remove(&threads, origin);
    router.join().unwrap().unwrap();
}

/// A window's text size choice, pane mouse events and tooltip samples reach the screen
/// only from an attachment that agreed to pane grids.
#[test]
fn compact_pane_text_size_is_routed_in_order_under_an_agreement() {
    use interprocess::{local_socket::traits::Listener, TryClone};
    use yinz_bus::os_input_output::ClientTransport;
    use yinz_ipc::ipc::IpcSenderWithContext;
    use yinz_types::render_negotiation::{Decision, Offer, Request, PANE_GRIDS};
    use yinz_types::structured_render::{PaneMouse, PaneTextSize};

    for grids in [false, true] {
        let (session, threads) = paused_session();
        let state = Arc::new(RwLock::new(SessionState {
            attachments: session.senders.session.clone(),
            ..SessionState::new()
        }));
        let data = Arc::new(RwLock::new(Some(session)));
        let os = yinz_server_os::get_server_os_input().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("attachment.sock");
        let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
        let id = {
            let mut state = state.write().unwrap();
            let id = state.new_client().unwrap();
            state.attach_interactive(id, true);
            id
        };
        let mut backend = os.clone();
        let raw = yinz_ipc::consts::ipc_connect(&socket).unwrap();
        let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(raw.try_clone().unwrap());
        let mut reader = sender.get_receiver::<ServerToClientMsg>().unwrap();
        let mut receive = || {
            let deadline = Instant::now() + ROUTER_TEST_TIMEOUT;
            loop {
                match reader
                    .recv_native_server_msg(Some(deadline))
                    .msg()
                    .unwrap()
                    .0
                {
                    ServerToClientMsg::UnblockInputThread => continue,
                    message => return message,
                }
            }
        };
        let receiver = backend.new_client(id, listener.accept().unwrap()).unwrap();
        receiver
            .bind_server_attachment(id.generation().unwrap())
            .unwrap();
        let router = thread::spawn({
            let (state, data) = (state.clone(), data.clone());
            let bus = threads.to_server.clone();
            move || {
                let os = Box::new(backend);
                route_thread_main(data, state, os, bus, receiver, id, ROUTER_TEST_TIMEOUT)
            }
        });
        os.send_to_client(
            id,
            ServerToClientMsg::Connected {
                native_render_revision: Some(1),
                warp_companions: false,
                warp_held_terminals: false,
                warp_agent_tracking: false,
                warp_pane_metadata: false,
                warp_terminal_state: 0,
                signal_quit: false,
                window_visibility: false,
                update_protocol: 0,
                server_version: String::new(),
                server_host: String::new(),
            },
        )
        .unwrap();
        assert!(matches!(receive(), ServerToClientMsg::Connected { .. }));
        let mut offer = Offer::reader(None);
        if grids {
            offer.features |= PANE_GRIDS;
        }
        let stats = yinz_types::tab_bar::QuicStats {
            rtt_us: 32_000,
            min_rtt_us: 28_000,
            sent_packets: 180,
            lost_packets: 2,
        };
        // Too early to mean anything.
        for message in [
            ClientToServerMsg::PaneTextSize(PaneTextSize::Normal),
            ClientToServerMsg::QuicStats(stats),
            ClientToServerMsg::NativeRenderRequest(Request::Offer(offer)),
        ] {
            sender.send_client_msg(message).unwrap();
        }
        let request = threads.server_receiver.recv_timeout(ROUTER_TEST_TIMEOUT);
        let ServerInstruction::NativeRenderRequest(_, Request::Offer(offer)) = request.unwrap().0
        else {
            panic!("expected the offer")
        };
        let agreement = offer.select(None).unwrap();
        os.send_to_client(
            id,
            ServerToClientMsg::NativeRenderResult(Decision::Selected(agreement)),
        )
        .unwrap();
        assert!(matches!(
            receive(),
            ServerToClientMsg::NativeRenderResult(_)
        ));
        let mouse = PaneMouse {
            epoch: 1,
            revision: 0,
            token: 2,
            dx: 1,
            dy: 1,
            event: yinz_types::mouse::MouseEvent::new(),
        };
        for message in [
            ClientToServerMsg::PaneTextSize(PaneTextSize::Compact),
            ClientToServerMsg::PaneMouse(mouse),
            ClientToServerMsg::QuicStats(stats),
            ClientToServerMsg::PointerLeft,
            ClientToServerMsg::PaneTextSize(PaneTextSize::Reset),
            ClientToServerMsg::ClientExited,
        ] {
            sender.send_client_msg(message).unwrap();
        }
        wait_for_router_remove(&threads, id);
        router.join().unwrap().unwrap();
        let mut pointer_left = 0;
        let mut samples = vec![];
        let routed: Vec<_> = threads
            .screen_receiver
            .try_iter()
            .filter_map(|(message, _)| match message {
                // It does not depend on the panes' own grids.
                ScreenInstruction::PointerLeft(client) => {
                    assert_eq!(client, id);
                    pointer_left += 1;
                    None
                },
                ScreenInstruction::PaneTextSize(client, choice) => {
                    assert_eq!(client, id);
                    Some(Ok(choice))
                },
                ScreenInstruction::PaneMouse(client, event) => {
                    assert_eq!(client, id);
                    Some(Err(event))
                },
                ScreenInstruction::QuicStats(client, sample) => {
                    assert_eq!(client, id);
                    samples.push(sample);
                    None
                },
                _ => None,
            })
            .collect();
        assert_eq!(pointer_left, 1);
        assert_eq!(samples, grids.then_some(stats).as_slice());
        if grids {
            let choice = |choice| Ok(choice);
            assert_eq!(
                routed,
                [
                    choice(PaneTextSize::Compact),
                    Err(mouse),
                    choice(PaneTextSize::Reset)
                ]
            );
        } else {
            assert!(routed.is_empty(), "{routed:?}");
        }
    }
}

thread_local! {
    static ON_SESSION_WAIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs what a test left in `ON_SESSION_WAIT`, on the router thread that has just found the
/// session unpublished and is about to wait for it.
pub(super) fn session_wait_started() {
    let hook = ON_SESSION_WAIT.with(|hook| hook.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

fn router_socket() -> (
    interprocess::local_socket::Stream,
    IpcReceiverWithContext<ClientToServerMsg>,
) {
    use interprocess::local_socket::traits::Listener;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("router.sock");
    let listener = yinz_ipc::consts::ipc_bind(&path).unwrap();
    let client = yinz_ipc::consts::ipc_connect(&path).unwrap();
    let receiver = IpcReceiverWithContext::new(listener.accept().unwrap());
    (client, receiver)
}

/// Routes `messages` from one client on this thread, until the client leaves.
fn route_messages(
    session: &Arc<RwLock<Option<SessionMetaData>>>,
    state: &Arc<RwLock<SessionState>>,
    os: &CapturingOs,
    to_server: &SenderWithContext<ServerInstruction>,
    client_id: ClientId,
    messages: Vec<ClientToServerMsg>,
) {
    use yinz_ipc::ipc::IpcSenderWithContext;

    let (client, receiver) = router_socket();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(client);
    for message in messages
        .into_iter()
        .chain([ClientToServerMsg::ClientExited])
    {
        sender.send_client_msg(message).unwrap();
    }
    route_thread_main(
        session.clone(),
        state.clone(),
        Box::new(os.clone()),
        to_server.clone(),
        receiver,
        client_id,
        Duration::from_secs(5),
    )
    .unwrap();
}

fn early_plugin_request() -> ClientToServerMsg {
    ClientToServerMsg::PluginRequest {
        request_id: "plugin".into(),
        request: yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::List,
            target: None,
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    }
}

/// Stands for the screen thread: reports `interceptors` to the next request for them.
fn answer_key_interceptors(
    screen: &Receiver<(ScreenInstruction, ErrorContext)>,
    interceptors: BTreeMap<ClientId, PluginId>,
) {
    loop {
        if let ScreenInstruction::ListKeyInterceptors { reply } =
            screen.recv_timeout(ROUTER_TEST_TIMEOUT).unwrap().0
        {
            reply.send(interceptors).unwrap();
            return;
        }
    }
}

fn early_data_request() -> ClientToServerMsg {
    ClientToServerMsg::DataRequest {
        request_id: "data".into(),
        request: yinz_types::cli::DataRequest::Apply {
            namespace: "yinz.test".into(),
            mutations: vec![],
        },
    }
}

fn sent_to(os: &CapturingOs, client_id: ClientId) -> Vec<ServerToClientMsg> {
    os.server_to_client_messages
        .lock()
        .get(&client_id)
        .cloned()
        .unwrap_or_default()
}

// The router has returned and is the only producer in these tests.
fn assert_only_removal(receiver: &Receiver<(ServerInstruction, ErrorContext)>, client: ClientId) {
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        ServerInstruction::RemoveClient(id) if id == client
    ));
    assert!(receiver.is_empty());
}

#[test]
fn a_failed_reply_disconnects_only_its_client() {
    let (session, threads) = paused_session();
    let session = Arc::new(RwLock::new(Some(session)));
    let state = Arc::new(RwLock::new(SessionState::new()));
    let os = CapturingOs {
        fail_client: Some(CLIENT_1),
        ..Default::default()
    };
    let route = |client, messages| {
        route_messages(&session, &state, &os, &threads.to_server, client, messages);
        assert_only_removal(&threads.server_receiver, client);
    };
    route(
        CLIENT_1,
        vec![
            ClientToServerMsg::QuerySessionRun,
            ClientToServerMsg::SignalQuit,
        ],
    );
    route(CLIENT_99, vec![ClientToServerMsg::QuerySessionRun]);
    assert!(matches!(
        sent_to(&os, CLIENT_99).as_slice(),
        [
            ServerToClientMsg::SessionRun(_),
            ServerToClientMsg::UnblockInputThread
        ]
    ));
}

#[test]
fn output_sealed_during_a_reply_still_allows_the_drain_ack() {
    let os = CapturingOs::default();
    let refused = os.refused.clone();
    let shutdown = channels::Shutdown::default();
    let (server, receiver) = channels::unbounded();
    let to_server = shutdown.sender(server);
    // Seal after the drain check, then end the startup wait so the router replies.
    on_session_wait(1, move || {
        *refused.lock() = Some((CLIENT_1, 1, Instant::now()));
        shutdown.begin();
    });
    route_messages(
        &Arc::new(RwLock::new(None)),
        &Arc::new(RwLock::new(SessionState::new())),
        &os,
        &to_server,
        CLIENT_1,
        vec![
            early_plugin_request(),
            ClientToServerMsg::RenderFrameAck { seq: 1 },
        ],
    );
    assert!(os.refused.lock().is_some());
    assert!(sent_to(&os, CLIENT_1).is_empty());
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        ServerInstruction::NativeFrameAck(CLIENT_1, 1)
    ));
    assert_only_removal(&receiver, CLIENT_1);
}

#[test]
fn a_closed_server_queue_ends_the_route_without_an_error_exit() {
    for shutting_down in [false, true] {
        let (session, threads) = paused_session();
        if shutting_down {
            session.shutdown.begin();
        }
        drop(threads.server_receiver);
        let os = CapturingOs::default();
        route_messages(
            &Arc::new(RwLock::new(Some(session))),
            &Arc::new(RwLock::new(SessionState::new())),
            &os,
            &threads.to_server,
            CLIENT_1,
            vec![
                ClientToServerMsg::SignalQuit,
                ClientToServerMsg::QuerySessionRun,
            ],
        );
        let replies = sent_to(&os, CLIENT_1);
        assert!(
            replies.is_empty(),
            "shutting_down={shutting_down}: {replies:?}"
        );
    }
}

#[test]
fn losing_the_screen_propagates_after_client_cleanup() {
    use yinz_ipc::ipc::IpcSenderWithContext;

    let (session, threads) = paused_session();
    drop(threads.screen_receiver);
    let (client, receiver) = router_socket();
    IpcSenderWithContext::<ClientToServerMsg>::new(client)
        .send_client_msg(ClientToServerMsg::RequestRepaint)
        .unwrap();
    let os = CapturingOs::default();
    let error = route_thread_main(
        Arc::new(RwLock::new(Some(session))),
        Arc::new(RwLock::new(SessionState::new())),
        Box::new(os.clone()),
        threads.to_server,
        receiver,
        CLIENT_1,
        ROUTER_TEST_TIMEOUT,
    )
    .unwrap_err();
    assert!(WorkerGone::caused(&error));
    assert!(sent_to(&os, CLIENT_1).is_empty());
    assert_only_removal(&threads.server_receiver, CLIENT_1);
}

#[test]
fn a_failure_before_dispatch_sends_an_error_exit_and_removes_the_client() {
    let (session, threads) = paused_session();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let poisoned = state.clone();
    assert!(thread::spawn(move || {
        let _guard = poisoned.write().unwrap();
        panic!("poison the watcher lookup");
    })
    .join()
    .is_err());
    let (mut client, receiver) = router_socket();
    send_raw_action(&mut client, RETIRED_ARRANGE);
    drop(client);
    let os = CapturingOs::default();
    route_thread_main(
        Arc::new(RwLock::new(Some(session))),
        state,
        Box::new(os.clone()),
        threads.to_server,
        receiver,
        CLIENT_1,
        ROUTER_TEST_TIMEOUT,
    )
    .unwrap();
    assert!(matches!(
        sent_to(&os, CLIENT_1).as_slice(),
        [ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error(_)
        }]
    ));
    assert_only_removal(&threads.server_receiver, CLIENT_1);
}

#[test]
fn requests_received_during_startup_run_once_after_the_session_is_published() {
    const OTHER: ClientId = ClientId::new(2);
    for (request, reply) in [
        (
            early_plugin_request(),
            ServerToClientMsg::PluginResponse {
                request_id: "plugin".into(),
                result: Ok(yinz_types::cli::PluginResponse {
                    key_interceptors: Some(Default::default()),
                    ..Default::default()
                }),
            },
        ),
        (
            early_data_request(),
            ServerToClientMsg::DataResponse {
                request_id: "data".into(),
                result: Ok("answered".into()),
            },
        ),
    ] {
        let (session, threads) = paused_session();
        let to_server = threads.to_server.clone();
        let session_data = Arc::new(RwLock::new(None));
        let state = Arc::new(RwLock::new(SessionState::new()));
        let os = CapturingOs::default();
        let plugins = threads.plugin_receiver.clone();
        let screen = threads.screen_receiver.clone();
        let worker = thread::spawn(move || match plugins.recv().unwrap().0 {
            PluginInstruction::PluginRequest { reply, .. } => {
                reply
                    .send(Ok(yinz_types::cli::PluginResponse::default()))
                    .unwrap();
                answer_key_interceptors(&screen, Default::default());
            },
            PluginInstruction::DataRequest { reply, .. } => {
                reply.send(Ok("answered".into())).unwrap()
            },
            other => panic!("unexpected plugin instruction {other:?}"),
        });
        // Startup stays open until the router has seen it, and ends only here.
        ON_SESSION_WAIT.with(|hook| {
            let (session_data, state, os, to_server) = (
                session_data.clone(),
                state.clone(),
                os.clone(),
                to_server.clone(),
            );
            *hook.borrow_mut() = Some(Box::new(move || {
                assert_eq!(sent_to(&os, CLIENT_1), []);
                // Another connection is served while this one waits.
                route_messages(
                    &session_data,
                    &state,
                    &os,
                    &to_server,
                    OTHER,
                    vec![ClientToServerMsg::QuerySessionRun],
                );
                assert!(matches!(
                    sent_to(&os, OTHER).as_slice(),
                    [
                        ServerToClientMsg::SessionRun(_),
                        ServerToClientMsg::UnblockInputThread
                    ]
                ));
                // The waiting router holds neither lock that startup publishes under.
                let mut data = session_data.try_write().unwrap();
                assert!(state.try_write().is_ok());
                *data = Some(session);
            }));
        });
        route_messages(
            &session_data,
            &state,
            &os,
            &to_server,
            CLIENT_1,
            vec![request],
        );
        assert_eq!(
            sent_to(&os, CLIENT_1),
            [reply, ServerToClientMsg::UnblockInputThread]
        );
        worker.join().unwrap();
        assert!(threads.plugin_receiver.is_empty(), "the request ran twice");
    }
}

#[test]
fn a_request_waiting_for_startup_is_refused_when_the_server_shuts_down() {
    for (request, refusal) in [
        (
            early_plugin_request(),
            ServerToClientMsg::PluginResponse {
                request_id: "plugin".into(),
                result: Err("Session is not ready for plugin requests".into()),
            },
        ),
        (
            early_data_request(),
            ServerToClientMsg::DataResponse {
                request_id: "data".into(),
                result: Err("Session is not ready for data requests".into()),
            },
        ),
    ] {
        let shutdown = yinz_runtime::channels::Shutdown::default();
        let (to_server, _server_receiver) = channels::unbounded();
        let to_server = shutdown.sender(to_server);
        let os = CapturingOs::default();
        ON_SESSION_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(move || shutdown.begin())));
        let started = Instant::now();
        route_messages(
            &Arc::new(RwLock::new(None)),
            &Arc::new(RwLock::new(SessionState::new())),
            &os,
            &to_server,
            CLIENT_1,
            vec![request],
        );
        assert!(
            started.elapsed() < SESSION_READY_WAIT,
            "shutdown did not end the wait"
        );
        assert!(
            ON_SESSION_WAIT.with(|hook| hook.borrow().is_none()),
            "the request was refused without waiting"
        );
        assert_eq!(
            sent_to(&os, CLIENT_1),
            [refusal, ServerToClientMsg::UnblockInputThread]
        );
    }
}

#[test]
fn a_request_that_waited_for_startup_still_respects_a_session_update() {
    for request in [early_plugin_request(), early_data_request()] {
        let (session, threads) = paused_session();
        session
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        let session_data = Arc::new(RwLock::new(None));
        let os = CapturingOs::default();
        ON_SESSION_WAIT.with(|hook| {
            let session_data = session_data.clone();
            *hook.borrow_mut() = Some(Box::new(move || {
                *session_data.write().unwrap() = Some(session);
            }));
        });
        route_messages(
            &session_data,
            &Arc::new(RwLock::new(SessionState::new())),
            &os,
            &threads.to_server,
            CLIENT_1,
            vec![request],
        );
        let sent = sent_to(&os, CLIENT_1);
        assert!(
            match sent.first() {
                Some(ServerToClientMsg::LogError { lines }) =>
                    lines[0].contains("retry after it finishes"),
                Some(ServerToClientMsg::DataResponse {
                    result: Err(error), ..
                }) => error.contains("retry after it finishes"),
                _ => false,
            },
            "{sent:?}"
        );
        assert!(threads.plugin_receiver.is_empty());
    }
}

/// A session as startup publishes it: its initial tabs are not open yet.
fn session_opening_tabs() -> (
    SessionMetaData,
    PausedThreads,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let (session, threads) = paused_session();
    let pending = session.senders.initial_tabs_pending.clone();
    pending.store(true, std::sync::atomic::Ordering::Release);
    (session, threads, pending)
}

#[test]
fn publishing_a_session_does_not_end_a_wait_for_its_initial_tabs() {
    use std::sync::atomic::Ordering;
    let (session, _threads, pending) = session_opening_tabs();
    let session_data = Arc::new(RwLock::new(None));
    let session = std::cell::RefCell::new(Some(session));
    let polls = std::cell::Cell::new(0);
    // Called after each poll that found the session not ready.
    let startup = || {
        polls.set(polls.get() + 1);
        match polls.get() {
            1 => *session_data.write().unwrap() = session.borrow_mut().take(),
            2 => pending.store(false, Ordering::Release),
            _ => panic!("the open tabs did not end the wait"),
        }
        false
    };
    assert!(wait_for_session_unless(
        &session_data,
        |senders| !senders.initial_tabs_pending.load(Ordering::Acquire),
        startup,
    ));
    assert_eq!(polls.get(), 2);
}

#[test]
fn a_plugin_request_runs_after_the_initial_tabs_of_a_published_session() {
    use yinz_types::cli::PluginResponse;
    let (session, threads, pending) = session_opening_tabs();
    let to_plugin = session.senders.to_plugin.clone().unwrap();
    let plugins = threads.plugin_receiver.clone();
    let screen = threads.screen_receiver.clone();
    let worker = thread::spawn(move || {
        // Stands for the `NewTab` that registers the layout's plugins.
        let first = plugins.recv().unwrap().0;
        assert!(
            matches!(first, PluginInstruction::UpdateReadiness),
            "the request overtook the initial tabs: {first:?}"
        );
        let PluginInstruction::PluginRequest { reply, .. } = plugins.recv().unwrap().0 else {
            panic!("expected the plugin request");
        };
        reply.send(Ok(PluginResponse::default())).unwrap();
        answer_key_interceptors(&screen, Default::default());
    });
    ON_SESSION_WAIT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            to_plugin.send(PluginInstruction::UpdateReadiness).unwrap();
            pending.store(false, std::sync::atomic::Ordering::Release);
        }));
    });
    let os = CapturingOs::default();
    route_messages(
        &Arc::new(RwLock::new(Some(session))),
        &Arc::new(RwLock::new(SessionState::new())),
        &os,
        &threads.to_server,
        CLIENT_1,
        vec![early_plugin_request()],
    );
    worker.join().unwrap();
    assert_eq!(
        sent_to(&os, CLIENT_1),
        [
            ServerToClientMsg::PluginResponse {
                request_id: "plugin".into(),
                result: Ok(PluginResponse {
                    key_interceptors: Some(Default::default()),
                    ..Default::default()
                }),
            },
            ServerToClientMsg::UnblockInputThread
        ]
    );
}

#[test]
fn a_plugin_request_is_refused_when_the_initial_tabs_never_open() {
    let (session, threads, _pending) = session_opening_tabs();
    let shutdown = yinz_runtime::channels::Shutdown::default();
    let (to_server, _server_receiver) = channels::unbounded();
    let to_server = shutdown.sender(to_server);
    ON_SESSION_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(move || shutdown.begin())));
    let os = CapturingOs::default();
    route_messages(
        &Arc::new(RwLock::new(Some(session))),
        &Arc::new(RwLock::new(SessionState::new())),
        &os,
        &to_server,
        CLIENT_1,
        vec![early_plugin_request()],
    );
    assert_eq!(
        sent_to(&os, CLIENT_1),
        [
            ServerToClientMsg::PluginResponse {
                request_id: "plugin".into(),
                result: Err("Session is not ready for plugin requests".into()),
            },
            ServerToClientMsg::UnblockInputThread
        ]
    );
    // The departing client may still be reported to the plugins.
    assert!(!threads
        .plugin_receiver
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::PluginRequest { .. })));
}

#[test]
fn a_data_request_does_not_wait_for_the_initial_tabs() {
    let (session, threads, _pending) = session_opening_tabs();
    let plugins = threads.plugin_receiver.clone();
    let worker = thread::spawn(move || {
        let PluginInstruction::DataRequest { reply, .. } = plugins.recv().unwrap().0 else {
            panic!("expected the data request");
        };
        reply.send(Ok("answered".into())).unwrap();
    });
    ON_SESSION_WAIT
        .with(|hook| *hook.borrow_mut() = Some(Box::new(|| panic!("the data request waited"))));
    let os = CapturingOs::default();
    route_messages(
        &Arc::new(RwLock::new(Some(session))),
        &Arc::new(RwLock::new(SessionState::new())),
        &os,
        &threads.to_server,
        CLIENT_1,
        vec![early_data_request()],
    );
    worker.join().unwrap();
    assert_eq!(
        sent_to(&os, CLIENT_1).first(),
        Some(&ServerToClientMsg::DataResponse {
            request_id: "data".into(),
            result: Ok("answered".into()),
        })
    );
}

/// Routes one plugin request whose plugin thread answers `answer`. `interceptors` is what the
/// screen reports, or `None` for a screen that takes the instruction and never replies.
/// Also returns whether the screen was asked.
fn routed_plugin_request(
    operation: yinz_types::cli::PluginOperation,
    answer: std::result::Result<yinz_types::cli::PluginResponse, String>,
    interceptors: Option<BTreeMap<ClientId, PluginId>>,
) -> (
    std::result::Result<yinz_types::cli::PluginResponse, String>,
    bool,
) {
    let (session, threads) = paused_session();
    let plugins = threads.plugin_receiver.clone();
    let screen = threads.screen_receiver.clone();
    let worker = thread::spawn(move || {
        let PluginInstruction::PluginRequest { reply, .. } = plugins.recv().unwrap().0 else {
            panic!("expected the plugin request");
        };
        reply.send(answer).unwrap();
        if let Some(interceptors) = interceptors {
            answer_key_interceptors(&screen, interceptors);
        }
    });
    let mut message = early_plugin_request();
    let ClientToServerMsg::PluginRequest { request, .. } = &mut message else {
        unreachable!()
    };
    request.operation = operation;
    let os = CapturingOs::default();
    route_messages(
        &Arc::new(RwLock::new(Some(session))),
        &Arc::new(RwLock::new(SessionState::new())),
        &os,
        &threads.to_server,
        CLIENT_1,
        vec![message],
    );
    worker.join().unwrap();
    let asked = threads.screen_receiver.try_iter().any(|(instruction, _)| {
        matches!(instruction, ScreenInstruction::ListKeyInterceptors { .. })
    });
    let mut sent = sent_to(&os, CLIENT_1);
    assert_eq!(sent.len(), 2, "{sent:?}");
    let ServerToClientMsg::PluginResponse { result, .. } = sent.remove(0) else {
        panic!("expected the plugin response, got {sent:?}");
    };
    (result, asked)
}

fn plugin_thread_list() -> yinz_types::cli::PluginResponse {
    yinz_types::cli::PluginResponse {
        hooks: Some(BTreeMap::from([("agent_exit".into(), "policy".into())])),
        ..Default::default()
    }
}

#[test]
fn running_list_is_complete_without_key_interceptors_when_the_screen_is_silent() {
    let started = Instant::now();
    let (result, asked) = routed_plugin_request(
        yinz_types::cli::PluginOperation::List,
        Ok(plugin_thread_list()),
        None,
    );
    assert!(asked);
    assert_eq!(result, Ok(plugin_thread_list()));
    assert!(
        started.elapsed() < PLUGIN_LIST_REPLY_BUDGET,
        "the silent screen held up the list"
    );
}

#[test]
fn running_list_reports_the_screens_key_interceptors() {
    let interceptors = BTreeMap::from([
        (ClientId::new(1), PluginId::new(7)),
        (ClientId::new(2), PluginId::new(9)),
    ]);
    let (result, _) = routed_plugin_request(
        yinz_types::cli::PluginOperation::List,
        Ok(plugin_thread_list()),
        Some(interceptors.clone()),
    );
    assert_eq!(
        result,
        Ok(yinz_types::cli::PluginResponse {
            key_interceptors: Some(interceptors),
            ..plugin_thread_list()
        })
    );
}

#[test]
fn running_list_alone_asks_the_screen_and_only_after_success() {
    use yinz_types::cli::PluginOperation;
    for (operation, answer) in [
        (PluginOperation::Inspect, Ok(Default::default())),
        (PluginOperation::List, Err("refused".to_owned())),
    ] {
        let (result, asked) = routed_plugin_request(operation, answer.clone(), None);
        assert_eq!(result, answer);
        assert!(!asked, "{operation:?} asked the screen");
    }
}

#[test]
fn running_list_screen_wait_stays_inside_the_reply_budget() {
    let seconds = Duration::from_secs;
    for (elapsed, wait) in [
        (seconds(0), seconds(3)),
        (seconds(22), seconds(3)),
        (seconds(24), seconds(1)),
        (seconds(25), Duration::ZERO),
        // A 9-second startup wait, then a plugin thread that took 19 seconds.
        (seconds(9 + 19), Duration::ZERO),
    ] {
        assert_eq!(key_interceptors_wait(elapsed), wait, "after {elapsed:?}");
    }
}

struct PluginKeysSession {
    session: Arc<RwLock<Option<SessionMetaData>>>,
    state: Arc<RwLock<SessionState>>,
    threads: PausedThreads,
    clients: Vec<ClientId>,
}

/// A session whose plugin 7 binds `Alt d` by default, with `count` attached clients. Each has
/// bound `Alt r` for itself, unsaved, to an action that names it.
fn plugin_keys_session(count: u32) -> PluginKeysSession {
    let (mut session, threads) = paused_session();
    let configuration = &mut session.session_configuration;
    let mut defaults = yinz_types::input::keybinds::Keybinds::default();
    defaults
        .0
        .entry(InputMode::Normal)
        .or_default()
        .insert("Alt d".parse().unwrap(), vec![Action::Detach]);
    configuration.register_plugin_default_keybinds(PluginId::new(7), defaults);
    let mut state = SessionState::new();
    let clients: Vec<_> = (0..count).map(|_| state.new_client().unwrap()).collect();
    for client in &clients {
        state.interactive_clients.insert(*client);
        configuration.set_client_runtime_configuration(*client, Default::default());
        configuration.rebind_keys(
            client,
            vec![(
                InputMode::Normal,
                "Alt r".parse().unwrap(),
                vec![plugin_keys_mark(*client)],
            )],
            vec![],
        );
    }
    PluginKeysSession {
        session: Arc::new(RwLock::new(Some(session))),
        state: Arc::new(RwLock::new(state)),
        threads,
        clients,
    }
}

fn plugin_keys_mark(client: ClientId) -> Action {
    Action::RenameSession {
        name: format!("client-{client}").into(),
    }
}

/// Routes one Keys request from a CLI connection. It must reach neither the plugin thread nor
/// the screen's interceptors.
fn plugin_keys_reply(
    fixture: &PluginKeysSession,
    key: Option<&str>,
) -> std::result::Result<yinz_types::cli::KeyBindings, String> {
    let PluginKeysSession {
        session,
        state,
        threads,
        ..
    } = fixture;
    let cli = state.write().unwrap().new_client().unwrap();
    let mut message = early_plugin_request();
    let ClientToServerMsg::PluginRequest { request, .. } = &mut message else {
        unreachable!()
    };
    request.operation = yinz_types::cli::PluginOperation::Keys;
    request.target = key.map(str::to_owned);
    let os = CapturingOs::default();
    route_messages(session, state, &os, &threads.to_server, cli, vec![message]);
    assert!(!threads
        .plugin_receiver
        .try_iter()
        .any(|(sent, _)| matches!(sent, PluginInstruction::PluginRequest { .. })));
    assert!(!threads
        .screen_receiver
        .try_iter()
        .any(|(sent, _)| matches!(sent, ScreenInstruction::ListKeyInterceptors { .. })));
    let mut sent = sent_to(&os, cli);
    let ServerToClientMsg::PluginResponse { result, .. } = sent.remove(0) else {
        panic!("expected the plugin response, got {sent:?}");
    };
    result.map(|response| {
        let bindings = response.key_bindings.clone().unwrap();
        assert_eq!(
            response,
            yinz_types::cli::PluginResponse {
                key_bindings: response.key_bindings.clone(),
                ..Default::default()
            }
        );
        bindings
    })
}

/// The report with only `Alt d` and `Alt r` bound: `client`, and whose `Alt r` it shows.
fn plugin_keys_bindings(
    client: Option<ClientId>,
    rebound_by: Option<ClientId>,
) -> yinz_types::cli::KeyBindings {
    let binding = |key: &str, action: Action, plugin| yinz_types::cli::KeyBinding {
        mode: "normal".into(),
        key: key.into(),
        actions: vec![serde_json::to_value(action).unwrap()],
        plugin,
    };
    let mut keys = vec![binding("Alt d", Action::Detach, Some(PluginId::new(7)))];
    keys.extend(rebound_by.map(|client| binding("Alt r", plugin_keys_mark(client), None)));
    yinz_types::cli::KeyBindings { client, keys }
}

#[test]
fn plugin_keys_follow_the_last_active_client() {
    let fixture = plugin_keys_session(2);
    let reply = |key| plugin_keys_reply(&fixture, key);
    // Nobody has pressed a key yet: the lowest ID.
    assert_eq!(
        reply(None),
        Ok(plugin_keys_bindings(
            Some(fixture.clients[0]),
            Some(fixture.clients[0])
        ))
    );
    for client in [fixture.clients[1], fixture.clients[0]] {
        fixture
            .state
            .write()
            .unwrap()
            .set_last_active_client(client);
        let expected = plugin_keys_bindings(Some(client), Some(client));
        assert_eq!(reply(None), Ok(expected.clone()));
        let filtered = reply(Some("Alt r")).unwrap();
        assert_eq!(filtered.client, Some(client));
        assert_eq!(filtered.keys, expected.keys[1..]);
    }
    assert_eq!(reply(Some("Ctrl y")).unwrap().keys, []);
}

#[test]
fn plugin_keys_without_a_client_include_plugin_defaults() {
    let fixture = plugin_keys_session(0);
    assert_eq!(
        plugin_keys_reply(&fixture, None),
        Ok(plugin_keys_bindings(None, None))
    );
}

/// Detaching removes the client's configuration first and the client itself later. This is the
/// state between the two.
#[test]
fn plugin_keys_never_name_a_client_whose_configuration_has_gone() {
    for count in [1, 2] {
        let fixture = plugin_keys_session(count);
        let departing = fixture.clients[0];
        fixture
            .state
            .write()
            .unwrap()
            .set_last_active_client(departing);
        fixture
            .session
            .write()
            .unwrap()
            .as_mut()
            .unwrap()
            .forget_client(departing);
        assert!(fixture
            .state
            .read()
            .unwrap()
            .interactive_clients
            .contains(&departing));
        let expected = match fixture.clients.get(1) {
            Some(next) => plugin_keys_bindings(Some(*next), Some(*next)),
            None => plugin_keys_bindings(None, Some(departing)),
        };
        assert_eq!(plugin_keys_reply(&fixture, None), Ok(expected));
    }
}

#[test]
fn plugin_keys_refuse_an_invalid_key() {
    let fixture = plugin_keys_session(1);
    for key in ["Ctrl-y", "", "Hyper y"] {
        let error = plugin_keys_reply(&fixture, Some(key)).unwrap_err();
        assert!(error.starts_with("invalid key "), "{error}");
    }
}

/// An instruction's name, and the count it reports.
type Seen = (&'static str, Option<(ClientId, u64)>);

/// Stands for the screen thread: finishes each instruction at once, so that no input waits for
/// its completion, and keeps its name and any count of handled input.
struct ScreenLog(thread::JoinHandle<Vec<Seen>>);

impl ScreenLog {
    fn start(screen: Receiver<(ScreenInstruction, ErrorContext)>) -> Self {
        ScreenLog(thread::spawn(move || {
            let mut seen = vec![];
            loop {
                let instruction = screen.recv_timeout(SESSION_READY_WAIT * 3).unwrap().0;
                let handled = match &instruction {
                    ScreenInstruction::Exit => return seen,
                    ScreenInstruction::InputHandled { client_id, count } => {
                        Some((*client_id, *count))
                    },
                    _ => None,
                };
                seen.push(((&instruction).into(), handled));
            }
        }))
    }

    fn finish(self, session: &Arc<RwLock<Option<SessionMetaData>>>) -> Vec<Seen> {
        let senders = session.read().unwrap().as_ref().unwrap().senders.clone();
        senders.send_to_screen(ScreenInstruction::Exit).unwrap();
        self.0.join().unwrap()
    }
}

fn typed(key: &str, raw_bytes: &[u8]) -> ClientToServerMsg {
    ClientToServerMsg::Key {
        key: key.parse().unwrap(),
        raw_bytes: raw_bytes.to_vec(),
        is_kitty_keyboard_protocol: false,
    }
}

/// Gives the first client the shipped keybindings, in `mode`.
fn default_keys(session: &mut SessionMetaData, mode: InputMode) {
    let config = yinz_config::config::Config::from_default_assets().unwrap();
    session
        .session_configuration
        .set_client_runtime_configuration(CLIENT_1, config);
    session.current_input_modes.insert(CLIENT_1, mode);
}

/// Routes the connections that `prepare` returns, one after the other. Returns the names of what
/// reached the screen and the counts among them.
fn route_inputs(
    prepare: impl FnOnce(
        &mut SessionMetaData,
        &mut SessionState,
    ) -> Vec<(ClientId, Vec<ClientToServerMsg>)>,
) -> (Vec<&'static str>, Vec<(ClientId, u64)>, CapturingOs) {
    let (mut session, threads) = paused_session();
    let mut state = SessionState::new();
    let connections = prepare(&mut session, &mut state);
    let session = Arc::new(RwLock::new(Some(session)));
    let state = Arc::new(RwLock::new(state));
    let log = ScreenLog::start(threads.screen_receiver);
    let os = CapturingOs::default();
    for (client, messages) in connections {
        route_messages(&session, &state, &os, &threads.to_server, client, messages);
    }
    let seen = log.finish(&session);
    let names = seen.iter().map(|(name, _)| *name).collect();
    let counts = seen.iter().filter_map(|(_, handled)| *handled).collect();
    (names, counts, os)
}

#[test]
fn handled_input_is_counted_after_everything_it_sent_the_screen() {
    let messages = vec![
        ClientToServerMsg::Text("a".into()),
        ClientToServerMsg::RenderFrameAck { seq: 1 },
        typed("b", b"b"),
        ClientToServerMsg::TerminalResize {
            new_size: yinz_types::pane_size::Size { rows: 10, cols: 10 },
        },
        // A bound key is offered to the menus first.
        typed("Ctrl p", b"\x10"),
        ClientToServerMsg::Action {
            action: Action::ToggleCommandPalette,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        },
        ClientToServerMsg::Paste("c".into()),
    ];
    let (names, counts, _) = route_inputs(|session, _| {
        default_keys(session, InputMode::Normal);
        vec![(CLIENT_1, messages)]
    });
    assert_eq!(counts, [1, 2, 3, 4].map(|count| (CLIENT_1, count)));
    let input = [
        "TextFromClient",
        "WriteCharacter",
        "ContextMenuHandleKeyIfOpen",
        "CloseContextMenu",
        "PasteFromClient",
        "InputHandled",
    ];
    let order: Vec<_> = names.iter().filter(|name| input.contains(name)).collect();
    assert_eq!(
        order,
        [
            &"TextFromClient",
            &"InputHandled",
            &"WriteCharacter",
            &"InputHandled",
            &"ContextMenuHandleKeyIfOpen",
            &"CloseContextMenu",
            &"InputHandled",
            &"PasteFromClient",
            &"InputHandled",
        ],
        "{names:?}"
    );
}

/// A request of an app's window keeps its place behind the input before it, and is no input.
#[test]
fn requests_about_the_keys_of_an_app_reach_the_screen_in_order() {
    use yinz_types::structured_render::AppKeysRequest;
    let messages = vec![
        typed("a", b"a"),
        ClientToServerMsg::AppKeys {
            number: 1,
            request: AppKeysRequest::Settle,
        },
        ClientToServerMsg::Text("b".into()),
        typed("Ctrl g", b"\x07"),
        ClientToServerMsg::AppKeys {
            number: 2,
            request: AppKeysRequest::Interrupt,
        },
    ];
    let (names, counts, _) = route_inputs(|session, _| {
        default_keys(session, InputMode::Locked);
        vec![(CLIENT_1, messages)]
    });
    assert_eq!(counts, [1, 2, 3].map(|count| (CLIENT_1, count)));
    let steps = ["WriteCharacter", "TextFromClient", "ChangeMode", "AppKeys"];
    let order: Vec<_> = names.iter().filter(|name| steps.contains(name)).collect();
    let expected = [
        "WriteCharacter",
        "AppKeys",
        "TextFromClient",
        "ChangeMode",
        "AppKeys",
    ];
    assert_eq!(order, expected.iter().collect::<Vec<_>>(), "{names:?}");
}

#[test]
fn handled_input_counts_what_the_server_consumes_or_refuses() {
    // The locked-mode prefix stores Ctrl+g and turns the next g into an action.
    let (names, counts, _) = route_inputs(|session, _| {
        default_keys(session, InputMode::Locked);
        vec![(CLIENT_1, vec![typed("Ctrl g", b"\x07"), typed("g", b"g")])]
    });
    assert_eq!(counts, [(CLIENT_1, 1), (CLIENT_1, 2)]);
    let stored = names.iter().take_while(|name| **name != "InputHandled");
    assert_eq!(stored.collect::<Vec<_>>(), [&"ResetAgentEscape"]);

    let inputs = || {
        vec![
            typed("a", b"a"),
            ClientToServerMsg::Text("b".into()),
            ClientToServerMsg::Paste("c".into()),
        ]
    };
    let (names, counts, os) = route_inputs(|session, _| {
        session
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        vec![(CLIENT_1, inputs())]
    });
    assert_eq!(counts, [1, 2, 3].map(|count| (CLIENT_1, count)));
    assert!(!names.contains(&"TextFromClient"), "{names:?}");
    let refusals = sent_to(&os, CLIENT_1);
    let refusals = refusals
        .iter()
        .filter(|sent| matches!(sent, ServerToClientMsg::LogError { .. }));
    assert_eq!(refusals.count(), 3);

    let mut watcher = None;
    let (names, counts, _) = route_inputs(|_, state| {
        let client = *watcher.insert(state.new_client().unwrap());
        state.convert_client_to_watcher(client);
        // A watcher leaves with this; it has no other way to end the route.
        let messages = inputs().into_iter().chain([ClientToServerMsg::SignalQuit]);
        vec![(client, messages.collect())]
    });
    assert_eq!(counts, [1, 2, 3].map(|count| (watcher.unwrap(), count)));
    assert_eq!(
        names,
        [
            "InputHandled",
            "InputHandled",
            "InputHandled",
            "RemoveWatcherClient"
        ]
    );
}

/// The client only logs a refusal, so the session itself must say why typing does nothing.
#[test]
fn typing_refused_during_a_session_update_is_explained_once() {
    let (names, _, _) = route_inputs(|session, _| {
        session
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        let inputs = vec![
            typed("a", b"a"),
            ClientToServerMsg::Text("b".into()),
            ClientToServerMsg::Paste("c".into()),
        ];
        vec![(CLIENT_1, inputs)]
    });
    let notices = names.iter().filter(|name| **name == "Notify").count();
    assert_eq!(notices, 1, "{names:?}");

    // A program's request carries its own answer, and nobody typed it.
    let (names, _, _) = route_inputs(|session, _| {
        session
            .senders
            .session_update_quiesced
            .store(true, std::sync::atomic::Ordering::Release);
        vec![(CLIENT_1, vec![early_plugin_request()])]
    });
    assert!(!names.contains(&"Notify"), "{names:?}");
}

#[test]
fn handled_input_is_counted_for_each_connection() {
    const OTHER: ClientId = ClientId::new(2);
    let text = || ClientToServerMsg::Text("a".into());
    let (_, counts, _) =
        route_inputs(|_, _| vec![(CLIENT_1, vec![text(), text()]), (OTHER, vec![text()])]);
    assert_eq!(counts, [(CLIENT_1, 1), (CLIENT_1, 2), (OTHER, 1)]);
}

/// An input behind a message that waits for startup is parked with it, and counted when it is
/// handled rather than once for each attempt.
#[test]
fn handled_input_parked_behind_a_retry_is_counted_once() {
    let (session, threads) = paused_session();
    let published = Arc::new(RwLock::new(None));
    let log = ScreenLog::start(threads.screen_receiver);
    // The first wait times out, so the key arrives while its predecessor is still parked. The
    // second one publishes the session.
    ON_SESSION_WAIT.with(|hook| {
        let published = published.clone();
        *hook.borrow_mut() = Some(Box::new(move || {
            ON_SESSION_WAIT.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    *published.write().unwrap() = Some(session);
                }));
            });
        }));
    });
    route_messages(
        &published,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![
            ClientToServerMsg::SixelSupport { supported: true },
            typed("a", b"a"),
            typed("b", b"b"),
        ],
    );
    let seen = log.finish(&published);
    let counts: Vec<_> = seen.iter().filter_map(|(_, handled)| *handled).collect();
    assert_eq!(counts, [(CLIENT_1, 1), (CLIENT_1, 2)]);
    assert_eq!(seen[0].0, "SetSixelSupport");
}

fn on_session_wait(nth: usize, action: impl FnOnce() + 'static) {
    ON_SESSION_WAIT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            if nth > 1 {
                on_session_wait(nth - 1, action);
            } else {
                action();
            }
        }));
    });
}

/// Publish on the router thread once it has actually queued the startup message.
fn publish_on_session_wait(
    session: SessionMetaData,
    nth: usize,
) -> Arc<RwLock<Option<SessionMetaData>>> {
    let published = Arc::new(RwLock::new(None));
    let target = published.clone();
    on_session_wait(nth, move || *target.write().unwrap() = Some(session));
    published
}

/// The user can type before the session exists, because the client reads the terminal from the
/// moment it starts. Those keys belong to the first shell, as they would in a plain terminal.
#[test]
fn input_typed_during_session_startup_reaches_the_screen_once_and_in_order() {
    let (mut session, threads) = paused_session();
    default_keys(&mut session, InputMode::Normal);
    let to_screen = session.senders.clone();
    let log = ScreenLog::start(threads.screen_receiver);
    let published = publish_on_session_wait(session, 1);
    route_messages(
        &published,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![
            typed("a", b"a"),
            ClientToServerMsg::Text("b".into()),
            ClientToServerMsg::Paste("c".into()),
        ],
    );
    to_screen.send_to_screen(ScreenInstruction::Exit).unwrap();
    let seen = log.0.join().unwrap();
    let input: Vec<_> = seen
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| ["WriteCharacter", "TextFromClient", "PasteFromClient"].contains(name))
        .collect();
    assert_eq!(
        input,
        ["WriteCharacter", "TextFromClient", "PasteFromClient"],
        "input typed before the session was published was lost or reordered"
    );
    let counts: Vec<_> = seen.iter().filter_map(|(_, handled)| *handled).collect();
    assert_eq!(counts, [1, 2, 3].map(|count| (CLIENT_1, count)));
}

/// A session as startup publishes it: what is typed has no pane to go to yet.
fn session_laying_out_tabs() -> (
    SessionMetaData,
    PausedThreads,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let (mut session, threads) = paused_session();
    default_keys(&mut session, InputMode::Normal);
    let pending = session.senders.initial_layout_pending.clone();
    pending.store(true, std::sync::atomic::Ordering::Release);
    (session, threads, pending)
}

/// Lays the initial tabs out when the router starts to wait for them for the `nth` time.
fn lay_out_tabs_at_wait(nth: usize, pending: Arc<std::sync::atomic::AtomicBool>) {
    on_session_wait(nth, move || {
        pending.store(false, std::sync::atomic::Ordering::Release)
    });
}

/// The session is published before its first pane exists, and the screen has nowhere to put what
/// is typed until then.
#[test]
fn input_typed_before_the_initial_tabs_are_laid_out_waits_for_them() {
    let (session, threads, pending) = session_laying_out_tabs();
    let to_screen = session.senders.clone();
    let log = ScreenLog::start(threads.screen_receiver);
    ON_SESSION_WAIT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            // Stands for the layout landing: whatever was sent earlier had no pane.
            to_screen.send_to_screen(ScreenInstruction::Render).unwrap();
            pending.store(false, std::sync::atomic::Ordering::Release);
        }));
    });
    let session = Arc::new(RwLock::new(Some(session)));
    route_messages(
        &session,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![typed("a", b"a"), ClientToServerMsg::Text("b".into())],
    );
    let seen = log.finish(&session);
    let order: Vec<_> = seen
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| ["Render", "WriteCharacter", "TextFromClient"].contains(name))
        .collect();
    assert_eq!(order, ["Render", "WriteCharacter", "TextFromClient"]);
}

/// A session whose opening fails shuts down. Its client must not hold that up.
#[test]
fn input_waiting_for_the_initial_tabs_is_dropped_when_the_server_shuts_down() {
    let (session, threads, _pending) = session_laying_out_tabs();
    let log = ScreenLog::start(threads.screen_receiver);
    let shutdown = yinz_runtime::channels::Shutdown::default();
    let (to_server, _server_receiver) = channels::unbounded();
    let to_server = shutdown.sender(to_server);
    ON_SESSION_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(move || shutdown.begin())));
    let session = Arc::new(RwLock::new(Some(session)));
    let started = Instant::now();
    route_messages(
        &session,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &to_server,
        CLIENT_1,
        vec![typed("a", b"a"), typed("b", b"b")],
    );
    assert!(started.elapsed() < SESSION_READY_WAIT);
    let names: Vec<_> = log.finish(&session).iter().map(|(name, _)| *name).collect();
    assert!(
        !names.contains(&"WriteCharacter") && !names.contains(&"Notify"),
        "{names:?}"
    );
}

/// If no tab opens, the client is told once that its input is gone, and each key does not wait
/// again. A tab that opens late takes what is typed from then on.
#[test]
fn input_that_outwaits_startup_is_discarded_with_one_notice() {
    let (session, threads, pending) = session_laying_out_tabs();
    let log = ScreenLog::start(threads.screen_receiver);
    // The first key waits in full. The second one finds no time left, and the third one a tab.
    lay_out_tabs_at_wait(3, pending);
    let session = Arc::new(RwLock::new(Some(session)));
    let started = Instant::now();
    route_messages(
        &session,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![typed("a", b"a"), typed("b", b"b"), typed("c", b"c")],
    );
    let waited = started.elapsed();
    assert!(
        (SESSION_READY_WAIT..SESSION_READY_WAIT * 2).contains(&waited),
        "one wait for all of the input, not one for each key: {waited:?}"
    );
    let seen = log.finish(&session);
    let order: Vec<_> = seen
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| ["Notify", "WriteCharacter", "InputHandled"].contains(name))
        .collect();
    assert_eq!(
        order,
        [
            "Notify",
            "InputHandled",
            "InputHandled",
            "WriteCharacter",
            "InputHandled"
        ]
    );
    let counts: Vec<_> = seen.iter().filter_map(|(_, handled)| *handled).collect();
    assert_eq!(counts, [1, 2, 3].map(|count| (CLIENT_1, count)));
}

/// A saved command asks before it runs, and Enter or Space is a yes. What the user typed before
/// the question was on the screen is no answer to it. Once the pane is there, a key is one.
#[test]
fn input_typed_before_a_command_asks_to_run_is_discarded_with_one_notice() {
    let (session, threads, pending) = session_laying_out_tabs();
    let log = ScreenLog::start(threads.screen_receiver);
    let mut state = SessionState::new();
    state.opening_asks_to_run = true;
    // The third key finds the tab laid out.
    lay_out_tabs_at_wait(3, pending);
    let session = Arc::new(RwLock::new(Some(session)));
    let started = Instant::now();
    route_messages(
        &session,
        &Arc::new(RwLock::new(state)),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![
            typed("Space", b" "),
            typed("Enter", b"\r"),
            typed("Enter", b"\r"),
        ],
    );
    assert!(started.elapsed() < SESSION_READY_WAIT);
    let order: Vec<_> = log
        .finish(&session)
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| ["Notify", "WriteCharacter", "InputHandled"].contains(name))
        .collect();
    assert_eq!(
        order,
        [
            "Notify",
            "InputHandled",
            "InputHandled",
            "WriteCharacter",
            "InputHandled"
        ]
    );
}

/// A pane or plugin that hangs can keep the first tab from opening. The user can still leave.
#[test]
fn the_keys_that_detach_do_not_wait_for_the_initial_tabs() {
    for (mode, key, raw_bytes, expected) in [
        (InputMode::Normal, "Ctrl o", b"\x0f", "ChangeMode"),
        (InputMode::Session, "d", b"d", "DetachSession"),
    ] {
        ON_SESSION_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(|| panic!("a key waited"))));
        let (mut session, threads, _pending) = session_laying_out_tabs();
        default_keys(&mut session, mode);
        let log = ScreenLog::start(threads.screen_receiver);
        let session = Arc::new(RwLock::new(Some(session)));
        route_messages(
            &session,
            &Arc::new(RwLock::new(SessionState::new())),
            &CapturingOs::default(),
            &threads.to_server,
            CLIENT_1,
            vec![typed(key, raw_bytes)],
        );
        ON_SESSION_WAIT.with(|hook| hook.borrow_mut().take());
        log.finish(&session);
        let to_server: Vec<&'static str> =
            std::iter::from_fn(|| threads.server_receiver.try_recv().ok())
                .map(|(instruction, _)| (&instruction).into())
                .collect();
        assert!(to_server.contains(&expected), "{key}: {to_server:?}");
    }
}

/// A watcher types into no pane, so its keys, which let it leave, wait for none.
#[test]
fn a_watchers_input_does_not_wait_for_the_initial_tabs() {
    ON_SESSION_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(|| panic!("a watcher waited"))));
    let mut watcher = None;
    let (names, counts, _) = route_inputs(|session, state| {
        session
            .senders
            .initial_layout_pending
            .store(true, std::sync::atomic::Ordering::Release);
        let client = *watcher.insert(state.new_client().unwrap());
        state.convert_client_to_watcher(client);
        vec![(client, vec![typed("a", b"a"), typed("Ctrl c", b"\x03")])]
    });
    // The second key ends the connection, so it is not counted.
    assert_eq!(counts, [(watcher.unwrap(), 1)]);
    assert_eq!(names, ["InputHandled", "RemoveWatcherClient"]);
}

fn cli_action(action: Action) -> ClientToServerMsg {
    ClientToServerMsg::Action {
        action,
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    }
}

#[test]
fn cli_writes_edits_and_closes_run_once_for_the_last_active_window() {
    use yinz_bus::screen_target::{PaneTarget, TabTarget};

    #[derive(Debug, PartialEq, Eq)]
    enum Effect {
        Write(ClientId, Vec<u8>),
        Edit(PaneTarget),
        ClosePane(PaneTarget),
        CloseTab(TabTarget),
    }
    let mut state = SessionState::new();
    let first = state.new_client().unwrap();
    let active = state.new_client().unwrap();
    let cli = state.new_client().unwrap();
    state.interactive_clients.extend([first, active]);
    state.set_last_active_client(active);

    let (session, threads) = paused_session();
    let receiver = threads.screen_receiver.clone();
    let screen = thread::spawn(move || {
        let mut seen = vec![];
        loop {
            match receiver.recv_timeout(SESSION_READY_WAIT * 3).unwrap().0 {
                ScreenInstruction::WriteCharacter(_, bytes, _, window, _) => {
                    seen.push(Effect::Write(window, bytes));
                },
                ScreenInstruction::EditScrollback { target, .. } => seen.push(Effect::Edit(target)),
                ScreenInstruction::CloseFocus { target, .. } => {
                    seen.push(Effect::ClosePane(target))
                },
                ScreenInstruction::CloseTab { tab, .. } => seen.push(Effect::CloseTab(tab)),
                ScreenInstruction::Exit => return seen,
                _ => {},
            }
        }
    });
    let published = Arc::new(RwLock::new(Some(session)));
    route_messages(
        &published,
        &Arc::new(RwLock::new(state)),
        &CapturingOs::default(),
        &threads.to_server,
        cli,
        vec![
            cli_action(Action::Write {
                key_with_modifier: None,
                bytes: vec![0, 255],
                is_kitty_keyboard_protocol: false,
            }),
            cli_action(Action::WriteChars {
                chars: "書".into()
            }),
            cli_action(Action::EditScrollback { ansi: false }),
            cli_action(Action::CloseFocus),
            cli_action(Action::CloseTab),
        ],
    );
    // The router finished sending. Exit follows all its writes on the same queue.
    drop(published);
    let target = PaneTarget::Focused(active);
    assert_eq!(
        screen.join().unwrap(),
        [
            Effect::Write(active, vec![0, 255]),
            Effect::Write(active, "書".as_bytes().to_vec()),
            Effect::Edit(target),
            Effect::ClosePane(target),
            Effect::CloseTab(TabTarget::Focused(active)),
        ]
    );
}

/// What a remote bootstrap asks a session to learn whether it is ready.
fn readiness_probe() -> Action {
    Action::ListPanes {
        show_tab: false,
        show_command: false,
        show_state: false,
        show_geometry: false,
        show_all: false,
        output_json: false,
        omit_commands: false,
    }
}

fn blocking_new_tab() -> Action {
    Action::NewTab {
        layout_source: None,
        unresolved_layout_dir: None,
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: None,
        should_change_focus_to_new_tab: true,
        cwd: None,
        initial_panes: None,
        first_pane_unblock_condition: Some(yinz_types::data::UnblockCondition::OnAnyExit),
    }
}

/// A CLI action sent during startup runs once, after the initial tabs. Bootstraps of 0.1.2 and
/// 0.1.3 repeat their probe while they get no answer, and give up at an error.
#[test]
fn a_cli_action_received_during_startup_runs_once_after_the_initial_tabs() {
    const CLI: ClientId = ClientId::new(2);
    for (action, instruction, answers) in [
        (readiness_probe(), "ListPanes", true),
        (Action::ToggleTab, "ToggleTab", false),
    ] {
        let (session, threads, pending) = session_opening_tabs();
        let to_screen = session.senders.clone();
        let screen = threads.screen_receiver.clone();
        let screen = thread::spawn(move || {
            let mut seen = vec![];
            loop {
                let received = screen.recv_timeout(SESSION_READY_WAIT * 3).unwrap().0;
                let name: &'static str = (&received).into();
                match received {
                    ScreenInstruction::Exit => return seen,
                    ScreenInstruction::ListPanes {
                        response_channel, ..
                    } => response_channel.send(vec![]).unwrap(),
                    _ => {},
                }
                seen.push(name);
            }
        });
        let published = Arc::new(RwLock::new(None));
        let os = CapturingOs::default();
        ON_SESSION_WAIT.with(|hook| {
            let (published, os) = (published.clone(), os.clone());
            let to_screen = to_screen.clone();
            *hook.borrow_mut() = Some(Box::new(move || {
                *published.write().unwrap() = Some(session);
                // Published, but its tabs are not open: the router has to keep waiting. Its wait
                // reads the flag after this returns, so clear it from another thread.
                thread::spawn(move || {
                    assert_eq!(sent_to(&os, CLI), []);
                    // Stands for the initial tabs.
                    to_screen
                        .send_to_screen(ScreenInstruction::RequestStateUpdateForPlugins)
                        .unwrap();
                    pending.store(false, std::sync::atomic::Ordering::Release);
                });
            }));
        });
        route_messages(
            &published,
            &Arc::new(RwLock::new(SessionState::new())),
            &os,
            &threads.to_server,
            CLI,
            vec![cli_action(action)],
        );
        to_screen.send_to_screen(ScreenInstruction::Exit).unwrap();
        let seen: Vec<_> = screen
            .join()
            .unwrap()
            .into_iter()
            .filter(|name| ["RequestStateUpdateForPlugins", instruction].contains(name))
            .collect();
        assert_eq!(seen, ["RequestStateUpdateForPlugins", instruction]);
        let sent = sent_to(&os, CLI);
        let unblock = ServerToClientMsg::UnblockInputThread;
        if answers {
            assert!(
                matches!(sent.as_slice(), [ServerToClientMsg::Log { .. }, last] if *last == unblock),
                "{sent:?}"
            );
        } else {
            assert_eq!(sent, [unblock], "{instruction}");
        }
    }
}

/// The unblock alone reads as success, and does not end the wait of a blocking command.
#[test]
fn a_cli_action_is_refused_when_no_session_is_published() {
    const CLI: ClientId = ClientId::new(2);
    let adopt_tab = || Action::AdoptTab {
        payload: Default::default(),
    };
    let adopt_pane = || Action::AdoptPane {
        payload: Default::default(),
        placement: Default::default(),
    };
    for (action, waits) in [
        (blocking_new_tab(), true),
        (readiness_probe(), true),
        (Action::ToggleTab, true),
        // The session that sent the pane takes it back when its own wait is over.
        (adopt_tab(), false),
        (adopt_pane(), false),
    ] {
        let name = action.to_string();
        let shutdown = yinz_runtime::channels::Shutdown::default();
        let (to_server, _server_receiver) = channels::unbounded();
        let to_server = shutdown.sender(to_server);
        ON_SESSION_WAIT.with(|hook| *hook.borrow_mut() = Some(Box::new(move || shutdown.begin())));
        let os = CapturingOs::default();
        route_messages(
            &Arc::new(RwLock::new(None)),
            &Arc::new(RwLock::new(SessionState::new())),
            &os,
            &to_server,
            CLI,
            vec![cli_action(action)],
        );
        let waited = ON_SESSION_WAIT
            .with(|hook| hook.borrow_mut().take())
            .is_none();
        assert_eq!(waited, waits, "{name}");
        let sent = sent_to(&os, CLI);
        assert!(
            matches!(
                sent.as_slice(),
                [ServerToClientMsg::LogError { lines }, ServerToClientMsg::UnblockInputThread]
                    if lines[0].contains("the action was not run")
            ),
            "{name}: {sent:?}"
        );
    }
}

/// What a window sends before the session exists is dropped without a word, as before.
#[test]
fn an_interactive_action_does_not_wait_for_startup() {
    ON_SESSION_WAIT
        .with(|hook| *hook.borrow_mut() = Some(Box::new(|| panic!("the action waited"))));
    let (_session, threads) = paused_session();
    let os = CapturingOs::default();
    route_messages(
        &Arc::new(RwLock::new(None)),
        &Arc::new(RwLock::new(SessionState::new())),
        &os,
        &threads.to_server,
        CLIENT_1,
        vec![ClientToServerMsg::Action {
            action: Action::ToggleTab,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        }],
    );
    ON_SESSION_WAIT.with(|hook| hook.borrow_mut().take());
    assert_eq!(
        sent_to(&os, CLIENT_1),
        [ServerToClientMsg::UnblockInputThread]
    );
}

/// Whoever types or pastes in a window does not wait for the program to read it. A CLI command
/// does, because it reports whether the program got its input.
#[test]
fn only_input_from_a_window_completes_once_it_is_queued() {
    use yinz_types::internal_ids::TerminalId;
    let pane_id = Some(PaneId::Terminal(TerminalId::new(1)));
    let action = |action, is_cli_client| ClientToServerMsg::Action {
        action,
        terminal_id: None,
        client_id: None,
        is_cli_client,
    };
    let write = || Action::WriteChars { chars: "a".into() };
    let paste = |pane_id| Action::Paste {
        chars: "a".into(),
        pane_id,
    };
    for (what, message, expected) in [
        ("text", ClientToServerMsg::Text("a".into()), true),
        ("paste", ClientToServerMsg::Paste("a".into()), true),
        ("key", typed("a", b"a"), true),
        ("window write", action(write(), false), true),
        ("window paste", action(paste(None), false), true),
        (
            "window paste to a pane",
            action(paste(pane_id), false),
            true,
        ),
        ("CLI write", action(write(), true), false),
        ("CLI paste", action(paste(None), true), false),
        ("CLI paste to a pane", action(paste(pane_id), true), false),
    ] {
        let (mut session, threads) = paused_session();
        default_keys(&mut session, InputMode::Normal);
        let to_screen = session.senders.clone();
        let screen = threads.screen_receiver.clone();
        let screen = thread::spawn(move || {
            let mut completions = vec![];
            loop {
                match screen.recv_timeout(ROUTER_TEST_TIMEOUT).unwrap().0 {
                    ScreenInstruction::Exit => return completions,
                    ScreenInstruction::WriteCharacter(_, _, _, _, completion)
                    | ScreenInstruction::TextFromClient(_, _, completion)
                    | ScreenInstruction::PasteFromClient(_, _, completion)
                    | ScreenInstruction::Paste(_, _, _, completion) => {
                        completions.push(completion.unwrap().completes_when_queued());
                    },
                    _ => {},
                }
            }
        });
        route_messages(
            &Arc::new(RwLock::new(Some(session))),
            &Arc::new(RwLock::new(SessionState::new())),
            &CapturingOs::default(),
            &threads.to_server,
            CLIENT_1,
            vec![message],
        );
        to_screen.send_to_screen(ScreenInstruction::Exit).unwrap();
        let completions = screen.join().unwrap();
        assert!(!completions.is_empty(), "{what}");
        assert!(
            completions.iter().all(|queued| *queued == expected),
            "{what}: {completions:?}"
        );
    }
}

#[test]
fn failed_pane_binding_notifies_once_and_skips_only_its_remaining_non_mode_actions() {
    use yinz_config::config::Config;

    let (mut session, threads) = paused_session();
    let config = Config::from_kdl(
        r#"keybinds { normal { bind "Alt d" { NewPane "Right"; WriteChars "pwd"; SwitchToMode "Normal"; }; }; }"#,
        Some(Config::from_default_assets().unwrap()),
    )
    .unwrap();
    session
        .session_configuration
        .set_client_runtime_configuration(CLIENT_1, config);
    session
        .current_input_modes
        .insert(CLIENT_1, InputMode::Normal);
    let senders = session.senders.clone();
    let screen = thread::spawn(move || {
        let (mut notices, mut writes) = (vec![], vec![]);
        loop {
            match threads
                .screen_receiver
                .recv_timeout(ROUTER_TEST_TIMEOUT)
                .unwrap()
                .0
            {
                ScreenInstruction::Notify(text, ..) => notices.push(text),
                ScreenInstruction::WriteCharacter(_, bytes, ..) => writes.push(bytes),
                ScreenInstruction::Exit => return (notices, writes),
                _ => {},
            }
        }
    });
    let pty = thread::spawn(move || {
        for failure in [Some("no terminal IDs"), Some("split failed"), None] {
            let request = threads
                .pty_receiver
                .recv_timeout(ROUTER_TEST_TIMEOUT)
                .unwrap()
                .0;
            let PtyInstruction::SpawnTerminal(_, _, _, _, _, Some(mut completion), _) = request
            else {
                panic!("expected a pane request");
            };
            if let Some(reason) = failure {
                completion.set_exit_status(1);
                completion.set_error_message(reason.into());
            } else {
                completion.set_affected_pane_id(PaneId::Terminal(TerminalId::new(1)));
            }
        }
    });
    let server = threads.server_receiver.clone();
    let modes = thread::spawn(move || {
        // Both chained bindings must still finish their mode change.
        for _ in 0..2 {
            assert!(matches!(
                server.recv_timeout(ROUTER_TEST_TIMEOUT).unwrap().0,
                ServerInstruction::ChangeMode(CLIENT_1, InputMode::Normal, _)
            ));
        }
    });
    let session = Arc::new(RwLock::new(Some(session)));
    route_messages(
        &session,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![
            typed("Alt n", b"\x1bn"),
            typed("Alt d", b"\x1bd"),
            typed("a", b"a"),
            typed("Alt d", b"\x1bd"),
        ],
    );
    senders.send_to_screen(ScreenInstruction::Exit).unwrap();
    pty.join().unwrap();
    modes.join().unwrap();
    let (notices, writes) = screen.join().unwrap();
    assert_eq!(writes, [b"a".to_vec(), b"pwd".to_vec()]);
    assert_eq!(notices, ["no terminal IDs", "split failed"]);
}

/// When `dev.kdl` is there.
#[derive(Clone, Copy, PartialEq)]
enum Dev {
    Always,
    Never,
    /// Since the binding was read.
    Later,
    MultiTabDefault,
}

/// Press Alt d, bound to `actions`, in a session with `dev.kdl` or not. Returns the notices, the
/// names of the screen and server instructions, and the actions plugins heard of.
fn press_layout_binding(actions: &str, dev: Dev) -> (Vec<String>, Vec<&'static str>, Vec<Action>) {
    let dir = tempfile::tempdir().unwrap();
    let write = || std::fs::write(dir.path().join("dev.kdl"), "layout { pane; }").unwrap();
    if dev == Dev::Always {
        write();
    }
    let default_layout = if dev == Dev::MultiTabDefault {
        std::fs::write(dir.path().join("dev.kdl"), "layout { tab; tab; }").unwrap();
        r#"default_layout "dev";"#
    } else {
        ""
    };
    let mut config = yinz_config::config::Config::from_kdl_in(
        &format!(r#"{default_layout} keybinds {{ pane {{ bind "Alt d" {{ {actions}; }}; }}; }}"#),
        None,
        Some(dir.path()),
    )
    .unwrap();
    // The next layer changes the directory after reading the binding.
    config.options.layout_dir = Some(dir.path().join("other"));
    if dev == Dev::Later {
        write();
    }
    let (mut session, threads) = paused_session();
    session
        .session_configuration
        .set_client_runtime_configuration(CLIENT_1, config);
    session
        .current_input_modes
        .insert(CLIENT_1, InputMode::Pane);
    let session = Arc::new(RwLock::new(Some(session)));
    let screen = threads.screen_receiver;
    let log = thread::spawn(move || {
        let (mut notices, mut names) = (vec![], vec![]);
        loop {
            let instruction = screen.recv_timeout(SESSION_READY_WAIT * 3).unwrap().0;
            names.push((&instruction).into());
            match instruction {
                ScreenInstruction::Exit => return (notices, names),
                ScreenInstruction::Notify(text, ..) => notices.push(text),
                _ => {},
            }
        }
    });
    route_messages(
        &session,
        &Arc::new(RwLock::new(SessionState::new())),
        &CapturingOs::default(),
        &threads.to_server,
        CLIENT_1,
        vec![typed("Alt d", b"\x1bd")],
    );
    let senders = session.read().unwrap().as_ref().unwrap().senders.clone();
    senders.send_to_screen(ScreenInstruction::Exit).unwrap();
    let (notices, mut names) = log.join().unwrap();
    names.extend(
        threads
            .server_receiver
            .try_iter()
            .map(|(i, _)| -> &'static str { (&i).into() }),
    );
    let heard = threads
        .plugin_receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::UserInput { action, .. } => Some(action),
            _ => None,
        })
        .collect();
    (notices, names, heard)
}

#[test]
fn an_empty_override_skips_follow_up_writes_but_changes_mode() {
    for action in ["OverrideLayout {}", "OverrideLayout"] {
        let binding = format!(r#"{action}; WriteChars "x"; SwitchToMode "Normal""#);
        let (_, names, heard) = press_layout_binding(&binding, Dev::MultiTabDefault);
        assert!(names.contains(&"OverrideLayout"), "{names:?}");
        assert!(!names.contains(&"WriteCharacter"), "{names:?}");
        assert!(names.contains(&"ChangeMode"), "{names:?}");
        assert!(
            matches!(
                heard.as_slice(),
                [
                    Action::OverrideLayout { tabs, unresolved_layout: None, .. },
                    Action::SwitchToMode { input_mode: InputMode::Normal },
                ] if tabs.is_empty()
            ),
            "{heard:?}"
        );
    }
}

#[test]
fn a_key_whose_layout_is_missing_opens_nothing_and_changes_only_the_mode() {
    let chars = |text: &str| Action::WriteChars { chars: text.into() };
    let normal = Action::SwitchToMode {
        input_mode: InputMode::Normal,
    };
    for action in ["NewTab", "OverrideLayout"] {
        let binding = format!(
            r#"WriteChars "before"; {action} {{ layout "dev"; }}; WriteChars "x"; SwitchToMode "Normal""#
        );
        let (notices, names, heard) = press_layout_binding(&binding, Dev::Never);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].starts_with("The layout \"dev\" could not be loaded. /"),
            "{notices:?}"
        );
        assert!(
            notices[0].ends_with("/dev.kdl: The layout was not found"),
            "{notices:?}"
        );
        let count = |name: &str| names.iter().filter(|seen| **seen == name).count();
        assert_eq!(count("WriteCharacter"), 1, "{names:?}");
        assert_eq!(count("NewTab") + count("OverrideLayout"), 0, "{names:?}");
        assert_eq!(count("ChangeMode"), 1, "{names:?}");
        assert_eq!(heard.len(), 3, "{heard:?}");
        assert_eq!(heard[0], chars("before"));
        assert_eq!(
            heard[1].unresolved_layout(),
            Some(std::path::Path::new("dev"))
        );
        assert_eq!(heard[2], normal);

        let (notices, names, heard) = press_layout_binding(&binding, Dev::Later);
        assert_eq!(notices.len(), 1, "{notices:?}");
        for part in ["loads now", "Set the binding again", "restart the session"] {
            assert!(notices[0].contains(part), "{notices:?}");
        }
        assert!(!names.contains(&"NewTab") && !names.contains(&"OverrideLayout"));
        assert_eq!(heard.len(), 3, "{heard:?}");

        let (notices, names, heard) = press_layout_binding(&binding, Dev::Always);
        assert_eq!(notices, Vec::<String>::new());
        let count = |name: &str| names.iter().filter(|seen| **seen == name).count();
        assert_eq!(count("WriteCharacter"), 2, "{names:?}");
        assert_eq!(count("NewTab") + count("OverrideLayout"), 1, "{names:?}");
        assert_eq!(count("ChangeMode"), 1, "{names:?}");
        assert_eq!(heard.len(), 4, "{heard:?}");
    }
}

#[test]
fn a_mouse_offset_reaches_the_screen_ahead_of_its_ordinary_event() {
    use yinz_types::mouse::MouseEvent;
    use yinz_types::pointer::{PixelMotion, PointerOffset};
    let event = MouseEvent::new_left_press_event(yinz_types::position::Position::new(3, 4));
    let offset = PointerOffset::new((5, 6), (8, 16)).unwrap();
    let motion = PixelMotion::Cell { event, offset };
    let action = ClientToServerMsg::Action {
        action: Action::MouseEvent { event },
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    };
    // Everything the screen and the plugins get, except the offset.
    let route = |message: ClientToServerMsg| {
        let (session, threads) = paused_session();
        let session = Arc::new(RwLock::new(Some(session)));
        let state = Arc::new(RwLock::new(SessionState::new()));
        let os = CapturingOs::default();
        route_messages(
            &session,
            &state,
            &os,
            &threads.to_server,
            CLIENT_1,
            vec![message],
        );
        let mut offsets = vec![];
        let mut rest = vec![];
        for (instruction, _) in threads.screen_receiver.try_iter() {
            match instruction {
                ScreenInstruction::PointerOffset(CLIENT_1, event, offset) => {
                    assert!(rest.is_empty(), "the offset goes first");
                    offsets.push((event, offset));
                },
                ScreenInstruction::PixelMotion(CLIENT_1, received) => {
                    assert_eq!(received, motion);
                    rest.push("PixelMotion");
                },
                other => rest.push(<&'static str>::from(&other)),
            }
        }
        (offsets, rest, threads.plugin_receiver.try_iter().count())
    };
    let (none, screen, plugins) = route(action);
    assert!(none.is_empty());
    assert!(!screen.is_empty() && plugins > 0);
    assert_eq!(
        route(ClientToServerMsg::Mouse { event, offset }),
        (vec![(event, offset)], screen.clone(), plugins)
    );
    let (offsets, screen, plugins) = route(ClientToServerMsg::PixelMotion(motion));
    assert_eq!((offsets, plugins), (vec![], 0));
    assert!(screen.contains(&"PixelMotion"), "{screen:?}");
    assert!(!screen.contains(&"MouseEvent"), "{screen:?}");
}
