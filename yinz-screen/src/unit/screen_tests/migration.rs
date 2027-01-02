use super::*;
use yinz_bus::migration::{self, ScreenRequest};
use yinz_types::{
    internal_ids::{PluginId, SessionName, SupervisorId},
    session_migration::{MigrationPhase, ProcessIncarnation, TerminalOwner},
};

fn operation() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[test]
fn migration_preflight_keeps_all_tabs_and_client_focus_untouched() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(3));
    new_tab(&mut screen, 2, TabId::new(7));
    let before = screen.core.active_tab_ids.clone();
    let (inventory, _, terminals, held) = screen.migration_inventory(ClientId::new(1)).unwrap();
    assert_eq!(
        inventory
            .tabs
            .iter()
            .map(|tab| tab.tab_id)
            .collect::<Vec<_>>(),
        vec![TabId::new(3), TabId::new(7)]
    );
    assert_eq!(terminals, vec![TerminalId::new(1), TerminalId::new(2)]);
    assert!(held.is_empty());
    assert_eq!(screen.core.active_tab_ids, before);
    assert!(screen.transfer.migration.is_none());
    assert!(!screen
        .core
        .bus
        .senders
        .session_update_quiesced
        .load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn migration_preflight_refuses_read_only_watchers_without_mutating_the_session() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(3));
    screen.add_watcher_client(ClientId::new(2)).unwrap();
    let focus = screen.core.active_tab_ids.clone();
    let error = screen.migration_inventory(ClientId::new(1)).unwrap_err();
    assert!(format!("{error:#}").contains("disconnect read-only watchers"));
    assert_eq!(screen.core.active_tab_ids, focus);
    assert_eq!(screen.core.tabs.len(), 1);
    assert!(screen.transfer.migration.is_none());
    assert!(!screen
        .core
        .bus
        .senders
        .session_update_quiesced
        .load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn migration_suppresses_intermediate_plugin_manifests_until_commit() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(3));
    new_tab(&mut screen, 2, TabId::new(7));
    let (sender, receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    screen.core.cli_event_subscribers_present = true;
    screen
        .core
        .bus
        .senders
        .session_update_quiesced
        .store(true, std::sync::atomic::Ordering::Release);
    // The gate also covers the brief periods when migration's owned state has
    // been taken out of Screen to apply a layout or restore client focus.
    assert!(screen.transfer.migration.is_none());
    screen.generate_and_report_pane_state().unwrap();
    screen.generate_and_report_tab_state().unwrap();
    assert!(receiver.try_recv().is_err());
    screen
        .core
        .bus
        .senders
        .session_update_quiesced
        .store(false, std::sync::atomic::Ordering::Release);
    screen.generate_and_report_pane_state().unwrap();
    screen.generate_and_report_tab_state().unwrap();
    let updates: Vec<_> = receiver
        .try_iter()
        .flat_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(updates) => updates,
            _ => vec![],
        })
        .collect();
    assert!(updates.iter().any(|(_, _, event)| matches!(event, yinz_types::data::Event::PaneUpdate(panes) if panes.panes.len() == 2)));
    assert!(updates.iter().any(
        |(_, _, event)| matches!(event, yinz_types::data::Event::TabUpdate(tabs) if tabs.len() == 2)
    ));
}

#[test]
fn migration_accepts_incomplete_terminal_parser_before_release() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"live\x1b[31".to_vec())
        .unwrap();
    screen.migration_inventory(ClientId::new(1)).unwrap();
    assert_eq!(screen.core.tabs.len(), 1);
    assert!(screen.transfer.migration.is_none());
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"mcontinued".to_vec())
        .unwrap();
    screen.migration_inventory(ClientId::new(1)).unwrap();
}

#[test]
fn releasing_the_last_tab_retains_source_server_and_durable_recovery_state() {
    let (mut screen, _held, server) =
        create_new_screen_with_capture(Size { cols: 80, rows: 24 }, false, false, true, true);
    let terminal = PaneId::Terminal(TerminalId::new(1));
    let supervisor = |pid| {
        vec![(
            terminal,
            TerminalOwner::Supervisor {
                pid,
                incarnation: Some(ProcessIncarnation {
                    started: u64::from(pid) * 10,
                    boot: None,
                }),
            },
        )]
    };
    screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
        supervisors: HashMap::from([(TerminalId::new(1), ProcessId::new(41))]),
        ..Default::default()
    }));
    new_tab(&mut screen, 1, TabId::new(0));
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    let operation = operation();
    let (reply, received) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: ClientId::new(1),
        deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: false,
        destination_pane_metadata: false,
        destination_app_panes: false,
        reply,
    });
    assert!(screen.transfer.migration.is_some());
    // If the source dies now, this is all that says what ran.
    let first = migration::load_snapshot(&path, &operation).unwrap();
    assert_eq!(first.phase, MigrationPhase::Prepared);
    assert!(first.tabs.is_empty() && first.ownership.is_empty());
    assert_eq!(first.inventory.tabs[0].panes, [terminal]);
    assert_eq!(first.terminals, supervisor(41));
    let address = ReleasedPane::Local(ReleasedPtyHost {
        host_id: SupervisorId::new("test-supervisor"),
        host_pid: ProcessId::new(42),
        control_socket: Some(directory.path().join("supervisor.sock")),
    });
    // The final reader chunk can pause on a host query after preparation
    // reported Ready. Neither that query nor bytes behind it may be lost.
    let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.get_pane_with_id_mut(PaneId::Terminal(TerminalId::new(1)))
        .unwrap()
        .terminal_mut()
        .unwrap()
        .arm_forward_pause();
    tab.handle_pty_bytes(TerminalId::new(1), b"after-host-reply".to_vec())
        .unwrap();
    screen.session_migration(ScreenRequest::InputDrained {
        operation: operation.clone(),
        result: Ok(vec![(TerminalId::new(1), address.clone())]),
    });
    assert_eq!(
        migration::load_snapshot(&path, &operation).unwrap().phase,
        MigrationPhase::Prepared
    );
    assert!(received.try_recv().is_err());
    assert!(screen
        .defer_for_migration(ScreenInstruction::ResumePaneAfterForward {
            pane_id: PaneId::Terminal(TerminalId::new(1)),
            reply_bytes: vec![],
        })
        .is_some());
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .resume_pane_after_forward(TerminalId::new(1), vec![])
        .unwrap();
    let (writer_tx, writer_rx) = channels::unbounded();
    let (screen_tx, screen_rx) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer_tx));
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(screen_tx));
    screen.advance_migration_drain();
    let (barrier, _) = writer_rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let yinz_bus::pty_writer::PtyWriteInstruction::MigrationBarrier { reply, .. } = barrier else {
        panic!("missing final input barrier");
    };
    reply.send(Ok(())).unwrap();
    let (event, _) = screen_rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let ScreenInstruction::SessionMigration(request) = event else {
        panic!("missing drained input acknowledgement");
    };
    screen.session_migration(request);
    let releasing = migration::load_snapshot(&path, &operation).unwrap();
    assert_eq!(releasing.phase, MigrationPhase::Releasing);
    assert_eq!(releasing.terminals, supervisor(42), "the released address");
    screen.session_migration(ScreenRequest::Released {
        operation: operation.clone(),
        results: vec![(
            TerminalId::new(1),
            Ok(yinz_bus::warp::ReleasedPaneForWarp {
                pane: address,
                run_command: RunCommand::default(),
            }),
        )],
    });
    let snapshot = received
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.phase, MigrationPhase::Released);
    assert_eq!(snapshot.tabs.len(), 1);
    assert_eq!(snapshot.tabs[0].terminal_states.len(), 1);
    assert!(screen.core.tabs.is_empty());
    screen.settle_tabs().unwrap();
    assert!(screen.transfer.migration.is_some());
    while let Ok((instruction, _)) = server.try_recv() {
        assert!(!matches!(instruction, ServerInstruction::Render(None)));
    }
    assert!(matches!(
        screen.defer_for_migration(ScreenInstruction::Exit),
        Some(ScreenInstruction::Exit)
    ));
}

/// The pause asks for every address again and decides, so the first save only leaves out what it
/// does not know.
#[test]
fn the_first_save_records_held_terminals_and_leaves_out_a_refused_address() {
    let (live, refused, held) = (TerminalId::new(1), TerminalId::new(2), TerminalId::new(3));
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
        supervisors: HashMap::from([(live, ProcessId::new(41)), (held, ProcessId::new(43))]),
        ..Default::default()
    }));
    for (index, id) in [live, refused, held].into_iter().enumerate() {
        new_tab(&mut screen, id.get(), TabId::new(index));
    }
    screen.core.tabs.get_mut(&TabId::new(2)).unwrap().hold_pane(
        PaneId::Terminal(held),
        Some(0),
        false,
        RunCommand::default(),
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.json");
    let operation = operation();
    let (reply, received) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: ClientId::new(1),
        deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: false,
        destination_pane_metadata: false,
        destination_app_panes: false,
        reply,
    });
    assert!(received.try_recv().is_err(), "the release goes on");
    assert!(screen.transfer.migration.is_some());
    let mut terminals = migration::load_snapshot(&path, &operation)
        .unwrap()
        .terminals;
    terminals.sort_by_key(|(id, _)| *id);
    assert_eq!(
        terminals,
        [
            (
                PaneId::Terminal(live),
                TerminalOwner::Supervisor {
                    pid: 41,
                    incarnation: Some(ProcessIncarnation {
                        started: 410,
                        boot: None
                    }),
                }
            ),
            (PaneId::Terminal(held), TerminalOwner::Held),
        ]
    );
}

#[test]
fn cancelling_preparation_releases_the_action_gate_and_rejects_late_barriers() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));
    let directory = tempfile::tempdir().unwrap();
    let operation = operation();
    let (reply, _) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: directory.path().join("session.json"),
        client: ClientId::new(1),
        deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: false,
        destination_pane_metadata: false,
        destination_app_panes: false,
        reply,
    });
    let (reply, result) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Abort {
        operation: operation.clone(),
        reply,
    });
    result
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    assert!(screen.transfer.migration.is_none());
    assert!(!screen
        .core
        .bus
        .senders
        .session_update_quiesced
        .load(std::sync::atomic::Ordering::Acquire));
    screen.session_migration(ScreenRequest::PluginsPaused {
        operation,
        result: Ok(()),
    });
    assert!(screen.transfer.migration.is_none());
    assert_eq!(screen.core.tabs.len(), 1);
}

#[test]
fn migrated_client_restores_mode_focus_histories_and_marked_panes_after_commit() {
    use yinz_types::session_migration::SessionMigrationMap;
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(3));
    new_tab(&mut screen, 2, TabId::new(7));
    let source = ClientId::new(1);
    screen
        .core
        .tab_history
        .insert(source, vec![TabId::new(3), TabId::new(7)]);
    screen
        .core
        .pane_history
        .insert(source, vec![PaneId::Terminal(TerminalId::new(1))]);
    screen
        .change_mode(InputMode::Pane, Some(InputMode::Locked), source)
        .unwrap();
    screen
        .core
        .current_pane_group
        .borrow_mut()
        .restore_client_group(source, vec![PaneId::Terminal(TerminalId::new(1))]);
    let (inventory, _, _, _) = screen.migration_inventory(source).unwrap();
    let expected = inventory
        .clients
        .iter()
        .find(|client| client.client_id == source)
        .unwrap()
        .clone();
    let operation = operation();
    let mapping = SessionMigrationMap {
        tabs: vec![
            (TabId::new(3), TabId::new(3)),
            (TabId::new(7), TabId::new(7)),
        ],
        panes: vec![
            (
                PaneId::Terminal(TerminalId::new(1)),
                PaneId::Terminal(TerminalId::new(1)),
            ),
            (
                PaneId::Terminal(TerminalId::new(2)),
                PaneId::Terminal(TerminalId::new(2)),
            ),
        ],
    };
    screen.transfer.completed_migration = Some((operation.clone(), inventory, mapping));
    let destination = ClientId::new(2);
    screen.add_client(destination).unwrap();
    let (reply, result) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::RestoreClient {
        operation: operation.clone(),
        source,
        destination,
        reply,
    });
    result
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    assert_eq!(
        screen.core.active_tab_ids.get(&destination),
        expected.tab_id.as_ref()
    );
    assert_eq!(screen.get_active_pane_id(&destination), expected.pane_id);
    assert_eq!(screen.core.tab_history[&destination], expected.tab_history);
    assert_eq!(
        screen.core.pane_history[&destination],
        expected.pane_history
    );
    assert_eq!(screen.core.mode_info[&destination].mode, InputMode::Pane);
    assert_eq!(
        screen.core.mode_info[&destination].base_mode,
        Some(InputMode::Locked)
    );
    assert_eq!(
        screen.core.current_pane_group.borrow().clone_inner()[&destination],
        expected.marked_panes
    );
    screen.close_tab_by_id(expected.tab_id.unwrap()).unwrap();
    let surviving_focus = screen.core.active_tab_ids[&destination];
    let (reply, restored) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::RestoreClient {
        operation: operation.clone(),
        source,
        destination,
        reply,
    });
    restored.recv().unwrap().unwrap();
    assert_eq!(
        screen.core.active_tab_ids[&destination], surviving_focus,
        "late clients keep usable focus when their original tab has closed during repair"
    );
    let (reply, result) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::RestoreClient {
        operation: uuid::Uuid::new_v4().to_string(),
        source,
        destination,
        reply,
    });
    assert!(result
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .is_err());
}

#[test]
fn migrated_client_keeps_its_own_over_ssh_instead_of_the_sources() {
    use yinz_types::session_migration::SessionMigrationMap;
    let source = ClientId::new(1);
    let destination = ClientId::new(2);
    for own in [Some(true), Some(false), None] {
        for sources in [Some(true), Some(false), None] {
            if own == sources {
                continue;
            }
            let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
            screen.set_client_connection(source, sources, sources);
            new_tab(&mut screen, 1, TabId::new(3));
            screen
                .change_mode(InputMode::Pane, Some(InputMode::Locked), source)
                .unwrap();
            let (inventory, _, _, _) = screen.migration_inventory(source).unwrap();
            assert_eq!(inventory.clients[0].mode_info.over_ssh, sources);
            let operation = operation();
            let pane = PaneId::Terminal(TerminalId::new(1));
            let mapping = SessionMigrationMap {
                tabs: vec![(TabId::new(3), TabId::new(3))],
                panes: vec![(pane, pane)],
            };
            screen.transfer.completed_migration = Some((operation.clone(), inventory, mapping));
            screen.set_client_connection(destination, own, own);
            screen.add_client(destination).unwrap();
            let (reply, result) = crossbeam::channel::bounded(1);
            screen.session_migration(ScreenRequest::RestoreClient {
                operation,
                source,
                destination,
                reply,
            });
            result
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap()
                .unwrap();
            let restored = &screen.core.mode_info[&destination];
            assert_eq!(restored.mode, InputMode::Pane, "the mode is the source's");
            assert_eq!(restored.over_ssh, own, "the source had {sources:?}");
            // Only a client over SSH has these.
            let over_ssh = own.filter(|over_ssh| *over_ssh);
            assert_eq!(restored.over_quic, over_ssh);
            assert_eq!(restored.predictive_echo, over_ssh.map(|_| false));
        }
    }
}

#[test]
fn migration_bootstrap_disconnect_preserves_default_tab_for_later_attachments() {
    use yinz_types::session_migration::SessionMigrationMap;
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(3));
    new_tab(&mut screen, 2, TabId::new(7));
    let bootstrap = ClientId::new(1);
    assert_eq!(screen.core.active_tab_ids[&bootstrap], TabId::new(7));
    let (mut inventory, _, _, _) = screen.migration_inventory(bootstrap).unwrap();
    // The replacement coordinator reused the original user's numeric ID, but
    // belongs to a different server incarnation and must not inherit its focus.
    inventory.instance_id = uuid::Uuid::new_v4().to_string();
    inventory.global_last_active_tab = TabId::new(3);
    let mapping = SessionMigrationMap {
        tabs: vec![
            (TabId::new(3), TabId::new(3)),
            (TabId::new(7), TabId::new(7)),
        ],
        panes: vec![],
    };
    screen
        .restore_migration_focus(&inventory, &mapping)
        .unwrap();
    screen.remove_client(bootstrap).unwrap();
    assert_eq!(screen.core.global_last_active_tab_id, TabId::new(3));
    let attached = ClientId::new(2);
    screen.add_client(attached).unwrap();
    assert_eq!(screen.core.active_tab_ids[&attached], TabId::new(3));
}

#[test]
fn repeated_destination_abort_does_not_overwrite_later_source_recovery() {
    use yinz_types::session_migration::{SessionMigrationSnapshot, SESSION_MIGRATION_FORMAT};
    let mut source = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut source, 1, TabId::new(0));
    let (inventory, _, _, _) = source.migration_inventory(ClientId::new(1)).unwrap();
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = operation();
    let mut snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory,
        phase: MigrationPhase::Released,
        tabs: vec![],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![],
    };
    migration::save_snapshot(&path, &snapshot).unwrap();
    let (reply, _) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: ClientId::new(1),
        reply,
    });
    assert!(screen.transfer.migration.is_some());
    let (reply, result) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Aborted {
        operation: operation.clone(),
        result: Ok(()),
        reply,
    });
    result.recv().unwrap().unwrap();
    // Another owner has since advanced this shared journal. A retried Abort
    // acknowledges the old handback without reverting the new owner's receipt.
    snapshot.phase = MigrationPhase::Adopted;
    migration::save_snapshot(&path, &snapshot).unwrap();
    let expected = std::fs::read(&path).unwrap();
    let (reply, result) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Abort { operation, reply });
    result.recv().unwrap().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), expected);
}

#[test]
fn migration_serializes_overlapping_abort_requests_and_retries_failed_handback() {
    use yinz_bus::migration::PtyRequest;
    use yinz_types::session_migration::{SessionMigrationSnapshot, SESSION_MIGRATION_FORMAT};
    let mut source = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut source, 1, TabId::new(0));
    let (inventory, _, _, _) = source.migration_inventory(ClientId::new(1)).unwrap();
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = operation();
    let snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory,
        phase: MigrationPhase::Released,
        tabs: vec![],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![],
    };
    migration::save_snapshot(&path, &snapshot).unwrap();
    let (sender, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(sender));
    let (reply, _) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: ClientId::new(1),
        reply,
    });
    while pty.try_recv().is_ok() {}
    for outcome in [Err("injected ownership handback failure".into()), Ok(())] {
        let (reply, result) = crossbeam::channel::bounded(1);
        screen.session_migration(ScreenRequest::Abort {
            operation: operation.clone(),
            reply,
        });
        let (instruction, _) = pty
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        let PtyInstruction::SessionMigration(PtyRequest::Abort { reply, .. }) = instruction else {
            panic!("expected one ownership handback request");
        };
        let (duplicate, duplicate_result) = crossbeam::channel::bounded(1);
        screen.session_migration(ScreenRequest::Abort {
            operation: operation.clone(),
            reply: duplicate,
        });
        assert!(duplicate_result.recv().unwrap().is_err());
        assert!(
            pty.try_recv().is_err(),
            "a concurrent Abort must not enqueue a second handback callback"
        );
        let succeeds = outcome.is_ok();
        screen.session_migration(ScreenRequest::Aborted {
            operation: operation.clone(),
            result: outcome,
            reply,
        });
        assert_eq!(result.recv().unwrap().is_ok(), succeeds);
    }
    assert_eq!(
        migration::load_snapshot(&path, &operation).unwrap().phase,
        MigrationPhase::Released
    );
}

#[test]
fn migration_plugin_failure_keeps_terminals_interactive_and_finish_retryable() {
    use yinz_bus::migration::PtyRequest;
    use yinz_types::session_migration::{SessionMigrationSnapshot, SESSION_MIGRATION_FORMAT};
    let mut original = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut original, 1, TabId::new(0));
    let (inventory, _, _, _) = original.migration_inventory(ClientId::new(1)).unwrap();
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = operation();
    let snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory,
        phase: MigrationPhase::Released,
        tabs: vec![],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![],
    };
    migration::save_snapshot(&path, &snapshot).unwrap();
    let (sender, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(sender));
    let (sender, plugins): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let (sender, screen_events): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(sender));
    let (reply, adopted) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: ClientId::new(1),
        reply,
    });
    screen.session_migration(ScreenRequest::TabReplayed {
        operation: operation.clone(),
        tab: TabId::new(0),
    });
    adopted.recv().unwrap().unwrap();
    new_tab(&mut screen, 1, TabId::new(0));
    for succeeds in [false, true] {
        let (reply, finished) = crossbeam::channel::bounded(1);
        screen.session_migration(ScreenRequest::Finish {
            operation: operation.clone(),
            reply,
        });
        let resume = plugins
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::ResumeAfterUpdate { reply, .. } => Some(reply),
                _ => None,
            })
            .expect("Finish must request fresh plugin readiness");
        resume
            .send(if succeeds {
                Ok(())
            } else {
                Err("plugin needs permission".into())
            })
            .unwrap();
        let (ScreenInstruction::SessionMigration(result), _) = screen_events
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
        else {
            panic!("expected plugin readiness result");
        };
        screen.session_migration(result);
        assert_eq!(finished.recv().unwrap().is_ok(), succeeds);
        assert!(!screen.migration_blocks_normal_work());
        assert!(screen
            .defer_for_migration(ScreenInstruction::RequestRepaint(ClientId::new(1)))
            .is_some());
        if !succeeds {
            let (reply, restored) = crossbeam::channel::bounded(1);
            screen.session_migration(ScreenRequest::RestoreClient {
                operation: operation.clone(),
                source: ClientId::new(1),
                destination: ClientId::new(1),
                reply,
            });
            restored.recv().unwrap().unwrap();
            let (reply, aborted) = crossbeam::channel::bounded(1);
            screen.session_migration(ScreenRequest::Abort {
                operation: operation.clone(),
                reply,
            });
            assert!(
                aborted.recv().unwrap().is_err(),
                "fresh input makes ownership rollback unsafe"
            );
            let (reply, readopted) = crossbeam::channel::bounded(1);
            screen.session_migration(ScreenRequest::Adopt {
                operation: operation.clone(),
                snapshot: path.clone(),
                client: ClientId::new(1),
                reply,
            });
            assert!(
                readopted.recv().unwrap().is_err(),
                "fresh input must not be replaced by a stale snapshot"
            );
        }
    }
    assert!(screen.transfer.migration.is_none());
    assert!(screen.transfer.completed_migration.is_some());
    assert!(pty.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PtyInstruction::SessionMigration(PtyRequest::Resume)
    )));
}

#[test]
fn rollback_adoption_completion_releases_the_hold_during_update_preparation() {
    use yinz_types::session_migration::{MigrationPreparation, PreparationWork};
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));
    let (tx, events) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    screen.warp.in_flight_pane_warps = 1;
    let (placed, placement) = crossbeam::channel::bounded(1);
    // Rollback has placed the original pane, but its completion still owns the
    // transfer hold when update preparation begins.
    let finish = yinz_bus::warp::AdoptedPaneFinish {
        terminal_id: TerminalId::new(1),
        recovery: "yinz pty-host adopt rollback".into(),
        held: false,
        hold: Some(yinz_bus::warp::PaneWarpHold::new(
            screen.core.bus.senders.clone(),
        )),
        placed,
    };
    let operation = operation();
    let (reply, progress) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation: operation.clone(),
        client: ClientId::new(1),
        reply,
    });
    assert_eq!(
        progress.recv().unwrap().unwrap(),
        MigrationPreparation::Waiting(vec![PreparationWork::PaneTransfer])
    );
    let Some(ScreenInstruction::AdoptedPaneFinished(finish)) =
        screen.defer_for_migration(ScreenInstruction::AdoptedPaneFinished(finish))
    else {
        panic!("rollback completion must be admitted while preparation drains transfers");
    };
    screen.finish_adopted_pane(finish);
    placement.recv().unwrap().unwrap();
    let (event, _) = events
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let Some(ScreenInstruction::PaneWarpFinished { id, delivered }) =
        screen.defer_for_migration(event)
    else {
        panic!("expected warp completion");
    };
    screen.warp.finish_pane_warp(id, delivered);
    assert_eq!(screen.warp.in_flight_pane_warps, 0);
    let (tx, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    let (reply, _) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation,
        client: ClientId::new(1),
        reply,
    });
    assert!(pty.try_iter().any(|(event, _)| matches!(
        event,
        PtyInstruction::SessionMigration(yinz_bus::migration::PtyRequest::PrepareUpdate { .. })
    )));
}

#[test]
fn migration_preparation_finishes_inflight_editor_placement() {
    use yinz_bus::pty_writer::PtyWriteInstruction;
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let tab_id = TabId::new(0);
    new_tab(&mut screen, 1, tab_id);
    screen.warp.in_flight_pane_warps = 1;
    let (tx, rx) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation: operation(),
        client: ClientId::new(1),
        reply: tx,
    });
    rx.recv().unwrap().unwrap();
    let (writer_tx, writer_rx) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(writer_tx));
    let editor_id = TerminalId::new(2);
    let event = screen
        .defer_for_migration(ScreenInstruction::OpenInPlaceEditor(
            PaneId::Terminal(editor_id),
            ClientTabIndexOrPaneId::ClientId(ClientId::new(1)),
        ))
        .expect("already-dispatched editor placement must drain during preparation");
    let ScreenInstruction::OpenInPlaceEditor(pane_id, ClientTabIndexOrPaneId::ClientId(client)) =
        event
    else {
        panic!("unexpected editor placement event");
    };
    screen
        .core
        .tabs
        .get_mut(&tab_id)
        .unwrap()
        .replace_active_pane_with_editor_pane(pane_id, client)
        .unwrap();
    let event = screen
        .defer_for_migration(ScreenInstruction::ConfirmTerminalPlacement(editor_id, 7))
        .unwrap();
    let ScreenInstruction::ConfirmTerminalPlacement(terminal_id, generation) = event else {
        panic!("unexpected confirmation event");
    };
    let mut placements = HashMap::from([(terminal_id, generation)]);
    screen
        .confirm_terminal_placements(
            &mut placements,
            &super::super::pending_events::PendingEvents::default(),
        )
        .unwrap();
    assert!(placements.is_empty());
    assert!(writer_rx.try_iter().any(|(event, _)| matches!(event,
        PtyWriteInstruction::TerminalPlaced { terminal_id, generation: 7, placement: Some((size, placed_tab)) }
        if terminal_id == editor_id && placed_tab == tab_id && size.cols > 0 && size.rows > 0
    )));
    assert!(screen
        .defer_for_migration(ScreenInstruction::WriteCharacter(
            None,
            b"input".to_vec(),
            false,
            ClientId::new(1),
            None
        ))
        .is_none());
}

#[test]
fn migration_preparation_drains_completions_and_defers_new_structure() {
    use yinz_types::session_migration::{MigrationPreparation, PreparationWork};
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));
    let operation = operation();
    screen.warp.in_flight_pane_warps = 1;
    screen.core.animating_plugin_loads.insert(PluginId::new(5));
    let (tx, rx) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation: operation.clone(),
        client: ClientId::new(1),
        reply: tx,
    });
    assert_eq!(
        rx.recv().unwrap().unwrap(),
        MigrationPreparation::Waiting(vec![
            PreparationWork::PaneTransfer,
            PreparationWork::PluginLoad
        ])
    );
    assert!(screen
        .defer_for_migration(ScreenInstruction::StopPluginLoadingAnimation(
            PluginId::new(5)
        ))
        .is_some());
    assert!(screen
        .defer_for_migration(ScreenInstruction::PaneWarpFinished {
            id: 0,
            delivered: false
        })
        .is_some());
    assert!(screen
        .defer_for_migration(ScreenInstruction::ConfirmTerminalPlacement(
            TerminalId::new(1),
            1
        ))
        .is_some());
    assert!(screen
        .defer_for_migration(ScreenInstruction::RerunCommandPane(
            TerminalId::new(1),
            None
        ))
        .is_none());
    assert!(screen.next_migration_event().is_none());
    let input = || {
        ScreenInstruction::WriteCharacter(None, b"input".to_vec(), false, ClientId::new(1), None)
    };
    assert!(screen.defer_for_migration(input()).is_none());
    // Completing the existing work makes the next poll reach PTY preflight.
    screen.warp.in_flight_pane_warps = 0;
    screen.core.animating_plugin_loads.clear();
    let (tx, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    let (tx, rx) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation: operation.clone(),
        client: ClientId::new(1),
        reply: tx,
    });
    assert!(rx.try_recv().is_err());
    assert!(pty.try_iter().any(|(event, _)| matches!(
        event,
        PtyInstruction::SessionMigration(yinz_bus::migration::PtyRequest::PrepareUpdate { .. })
    )));
    let (tx, rx) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Abort {
        operation,
        reply: tx,
    });
    rx.recv().unwrap().unwrap();
    assert!(screen.transfer.preparing_migration.is_none());
    assert!(!screen
        .core
        .bus
        .senders
        .session_update_quiesced
        .load(std::sync::atomic::Ordering::Acquire));
    assert!(screen
        .defer_for_migration(ScreenInstruction::RerunCommandPane(
            TerminalId::new(1),
            None
        ))
        .is_some());
    assert!(screen.defer_for_migration(input()).is_some());
    assert!(matches!(
        screen.next_migration_event(),
        Some(ScreenInstruction::RerunCommandPane(..))
    ));
}

#[test]
fn migration_preparation_acknowledges_launch_completions_before_pty_handback() {
    use yinz_bus::migration::PtyRequest;
    use yinz_types::session_migration::{MigrationPreparation, PreparationWork};

    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let received = Watched::new(vec![]);
    let server = mock.server_receiver.take().unwrap();
    let server_thread = log_actions_in_thread!(received, ServerInstruction::KillSession, server);
    let screen_thread = mock.run(None, vec![]);
    let pty = mock.pty_receiver.take().unwrap();
    let operation = operation();
    let (reply, progress) = crossbeam::channel::bounded(1);
    mock.to_screen
        .send(ScreenInstruction::SessionMigration(
            ScreenRequest::PrepareUpdate {
                operation: operation.clone(),
                client: mock.main_client_id,
                reply,
            },
        ))
        .unwrap();
    let (inventory, handback) = loop {
        let (event, _) = pty
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if let PtyInstruction::SessionMigration(PtyRequest::PrepareUpdate {
            inventory,
            reply,
            ..
        }) = event
        {
            break (inventory, reply);
        }
    };
    // PTY cannot hand back an in-flight spawn until Screen answers its final
    // claim. Keep preflight outstanding while exercising the real dispatch loop.
    let terminal = TerminalId::new(99);
    let (claim_reply, claim) = std::sync::mpsc::channel();
    mock.to_screen
        .send(ScreenInstruction::ClaimAgentLaunch {
            terminal_id: terminal,
            command: RunCommand::default(),
            reply: claim_reply,
        })
        .unwrap();
    assert_eq!(
        claim
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap(),
        None,
        "admission must still reject a missing launch gate"
    );
    let (register_reply, register) = std::sync::mpsc::channel();
    let (commit_reply, commit) = std::sync::mpsc::channel();
    let (release_reply, release) = std::sync::mpsc::channel();
    for event in [
        ScreenInstruction::RegisterAgentLaunch {
            spawned: yinz_types::agent::SpawnedAgent {
                pane_id: PaneId::Terminal(terminal),
                ..Default::default()
            },
            reply: register_reply,
        },
        ScreenInstruction::CommitAgentLaunch {
            terminal_id: terminal,
            reply: commit_reply,
        },
        ScreenInstruction::ReleaseAgentLaunch {
            terminal_id: terminal,
            reply: release_reply,
        },
    ] {
        mock.to_screen.send(event).unwrap();
    }
    for reply in [register, commit, release] {
        assert!(!reply
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap());
    }
    handback
        .send(Ok(MigrationPreparation::Waiting(vec![
            PreparationWork::TerminalPlacement,
        ])))
        .unwrap();
    assert!(matches!(
        progress
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .unwrap(),
        MigrationPreparation::Waiting(_)
    ));
    let (reply, progress) = crossbeam::channel::bounded(1);
    mock.to_screen
        .send(ScreenInstruction::SessionMigration(
            ScreenRequest::PrepareUpdate {
                operation,
                client: mock.main_client_id,
                reply,
            },
        ))
        .unwrap();
    loop {
        let (event, _) = pty
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if let PtyInstruction::SessionMigration(PtyRequest::PrepareUpdate { reply, .. }) = event {
            reply
                .send(Ok(MigrationPreparation::Ready(inventory.clone())))
                .unwrap();
            break;
        }
    }
    assert_eq!(
        progress
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .unwrap(),
        MigrationPreparation::Ready(inventory)
    );
    mock.teardown(vec![screen_thread, server_thread]);
}

#[test]
fn migration_preparation_disconnects_watchers_via_server_cleanup() {
    use yinz_types::session_migration::{MigrationPreparation, PreparationWork};
    let (mut screen, _held, server) =
        create_new_screen_with_capture(Size { cols: 80, rows: 24 }, false, false, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    let watcher = ClientId::new(9);
    screen.add_watcher_client(watcher).unwrap();
    let (tx, rx) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation: operation(),
        client: ClientId::new(1),
        reply: tx,
    });
    assert_eq!(
        rx.recv().unwrap().unwrap(),
        MigrationPreparation::Waiting(vec![PreparationWork::WatcherDisconnect])
    );
    assert!(server
        .try_iter()
        .any(|(event, _)| matches!(event, ServerInstruction::DetachSession(ids, _) if ids == vec![watcher])));
    assert!(screen
        .defer_for_migration(ScreenInstruction::RemoveWatcherClient(watcher))
        .is_some());
    screen.remove_watcher_client(watcher);
    assert!(screen.core.watcher_clients.is_empty());
    assert_eq!(screen.core.tabs.len(), 1);
}

#[test]
fn migration_preparation_waits_for_an_inflight_layout_then_captures_its_terminal() {
    use yinz_types::session_migration::{MigrationPreparation, PreparationWork};
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let tab = TabId::new(0);
    let client = ClientId::new(1);
    screen
        .new_tab(tab, (vec![], vec![]), None, Some(client))
        .unwrap();
    let operation = operation();
    let (tx, rx) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation: operation.clone(),
        client,
        reply: tx,
    });
    assert!(
        matches!(rx.recv().unwrap().unwrap(), MigrationPreparation::Waiting(work) if work.contains(&PreparationWork::Layout))
    );
    screen
        .apply_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(TerminalId::new(1), None)],
            vec![],
            HashMap::new(),
            tab,
            true,
            client,
            None,
        )
        .unwrap();
    let (tx, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(tx));
    let (tx, _) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::PrepareUpdate {
        operation,
        client,
        reply: tx,
    });
    let terminals =
        pty.try_iter()
            .find_map(|(event, _)| match event {
                PtyInstruction::SessionMigration(
                    yinz_bus::migration::PtyRequest::PrepareUpdate { terminals, .. },
                ) => Some(terminals),
                _ => None,
            })
            .unwrap();
    assert_eq!(terminals, vec![TerminalId::new(1)]);
}

#[test]
fn migration_preflights_wait_or_refuse_each_outstanding_transfer() {
    use yinz_bus::migration::PtyRequest;
    use yinz_types::session_migration::{MigrationPreparation, PreparationWork};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Request {
        Update,
        Prepare,
        Release,
    }

    for request in [Request::Update, Request::Prepare, Request::Release] {
        for relationship in [false, true] {
            let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
            let client = ClientId::new(1);
            let tab = TabId::new(0);
            let landing = TabId::new(1);
            new_tab(&mut screen, 1, tab);
            new_tab(&mut screen, 2, landing);
            let (ack, live_receipt) = channels::bounded(1);
            if relationship {
                screen
                    .warp
                    .pending_warp_relationships
                    .insert(landing, Default::default());
            } else {
                screen.warp.pending_tab_adoptions.insert(landing, ack);
            }
            let group = screen.core.tab_group_ids[&tab];
            screen
                .warp
                .warped_tab_groups
                .insert(("source".into(), 0), group);
            let (to_pty, pty) = channels::unbounded();
            screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
            let (to_plugin, plugin) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("snapshot.json");
            let op = operation();
            let focus = screen.core.active_tab_ids.clone();
            for blocked in [true, false] {
                match request {
                    Request::Update => {
                        let (reply, rx) = channels::bounded(1);
                        screen.session_migration(ScreenRequest::PrepareUpdate {
                            operation: op.clone(),
                            client,
                            reply,
                        });
                        if blocked {
                            assert_eq!(
                                rx.try_recv().unwrap().unwrap(),
                                MigrationPreparation::Waiting(vec![PreparationWork::PaneTransfer])
                            );
                        } else {
                            assert!(pty.try_iter().any(|(e, _)| matches!(
                                e,
                                PtyInstruction::SessionMigration(PtyRequest::PrepareUpdate { .. })
                            )));
                        }
                    },
                    Request::Prepare => {
                        let (reply, rx) = channels::bounded(1);
                        screen.session_migration(ScreenRequest::Prepare {
                            operation: op.clone(),
                            client,
                            reply,
                        });
                        if blocked {
                            assert_eq!(
                                rx.try_recv().unwrap().unwrap_err(),
                                "a pane transfer is already active"
                            );
                        } else {
                            assert!(pty.try_iter().any(|(e, _)| matches!(
                                e,
                                PtyInstruction::SessionMigration(PtyRequest::Prepare { .. })
                            )));
                        }
                    },
                    Request::Release => {
                        let (reply, rx) = channels::bounded(1);
                        screen.session_migration(ScreenRequest::Release {
                            operation: op.clone(),
                            client,
                            deadline: std::time::Instant::now()
                                + yinz_test_support::default_timeout(),
                            snapshot: path.clone(),
                            forward_agent_reports: false,
                            destination_pane_metadata: false,
                            destination_app_panes: false,
                            reply,
                        });
                        if blocked {
                            assert_eq!(
                                rx.try_recv().unwrap().unwrap_err(),
                                "a pane transfer is already active"
                            );
                        } else {
                            assert_eq!(
                                migration::load_snapshot(&path, &op).unwrap().phase,
                                MigrationPhase::Prepared
                            );
                            assert!(plugin.try_iter().any(|(e, _)| matches!(
                                e,
                                PluginInstruction::QuiesceForUpdate { .. }
                            )));
                        }
                    },
                }
                if blocked {
                    assert!(!path.exists());
                    assert!(screen.transfer.migration.is_none());
                    assert_eq!(screen.core.active_tab_ids, focus);
                    assert_eq!(screen.core.tabs.len(), 2);
                    assert_eq!(
                        screen
                            .core
                            .bus
                            .senders
                            .session_update_quiesced
                            .load(std::sync::atomic::Ordering::Acquire),
                        request == Request::Update
                    );
                    assert!(pty.is_empty() && plugin.is_empty());
                    screen.close_tab_by_id(landing).unwrap();
                    if !relationship {
                        assert!(live_receipt.try_recv().unwrap().is_err());
                    }
                    assert!(!screen.warp.has_in_flight_work());
                    assert_eq!(screen.warp.warped_tab_groups.len(), 1);
                }
            }
        }
    }
}

#[test]
fn replacement_applies_agent_reports_deferred_until_finish() {
    // A plugin failure leaves the replacement repairing, with the deferred queue draining
    // through the migration filter rather than after it.
    for plugins_ready in [true, false] {
        replacement_applies_deferred_agent_reports(plugins_ready);
    }
}

fn replacement_applies_deferred_agent_reports(plugins_ready: bool) {
    use yinz_types::agent::report::{AgentReport, AgentReportState};
    use yinz_types::session_migration::{SessionMigrationSnapshot, SESSION_MIGRATION_FORMAT};
    let mut original = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut original, 1, TabId::new(0));
    let (inventory, _, _, _) = original.migration_inventory(ClientId::new(1)).unwrap();
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = operation();
    let snapshot = SessionMigrationSnapshot {
        terminals: vec![],
        format: SESSION_MIGRATION_FORMAT,
        operation: operation.clone(),
        inventory,
        phase: MigrationPhase::Released,
        tabs: vec![],
        mapping: Default::default(),
        errors: vec![],
        ownership: vec![],
    };
    migration::save_snapshot(&path, &snapshot).unwrap();
    let (sender, _pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(sender));
    let (sender, plugins): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let (sender, screen_events): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(sender));
    let (reply, adopted) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path,
        client: ClientId::new(1),
        reply,
    });
    screen.session_migration(ScreenRequest::TabReplayed {
        operation: operation.clone(),
        tab: TabId::new(0),
    });
    adopted
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    new_tab(&mut screen, 1, TabId::new(0));
    // A hook reaches the replacement once it owns the session name, before Finish.
    let pane = PaneId::Terminal(TerminalId::new(1));
    let report = |id: &str, pane_id| AgentReport {
        report_id: format!("00000000-0000-4000-8000-00000000000{id}"),
        pane_id,
        state: AgentReportState::Unchanged,
        event: None,
        trace: false,
        process_id: ProcessId::new(42),
        kind: "codex".into(),
    };
    assert!(screen
        .defer_for_migration(ScreenInstruction::AgentReport(
            report("3", pane),
            std::time::Instant::now()
        ))
        .is_none());
    assert!(screen
        .defer_for_migration(ScreenInstruction::SwitchTabNext(ClientId::new(1), None))
        .is_none());
    // The source acknowledged these before the replacement owned the session name, so they
    // replay ahead of the replacement's own report.
    let (reply, replayed) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::ReplayAgentReports {
        operation: operation.clone(),
        reports: vec![report("1", pane), report("2", pane)],
        reply,
    });
    replayed
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .unwrap();
    let (reply, finished) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Finish {
        operation: operation.clone(),
        reply,
    });
    // While plugins load, a newer hook for that pane must queue behind the deferred one,
    // or the older transition would replay over it. Other panes' hooks apply at once.
    assert!(screen
        .defer_for_migration(ScreenInstruction::AgentReport(
            report("4", pane),
            std::time::Instant::now()
        ))
        .is_none());
    let other = PaneId::Terminal(TerminalId::new(2));
    assert!(screen
        .defer_for_migration(ScreenInstruction::AgentReport(
            report("5", other),
            std::time::Instant::now()
        ))
        .is_some());
    plugins
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::ResumeAfterUpdate { reply, .. } => Some(reply),
            _ => None,
        })
        .expect("Finish must request plugin readiness")
        .send(if plugins_ready {
            Ok(())
        } else {
            Err("plugin failed to load".into())
        })
        .unwrap();
    let (ScreenInstruction::SessionMigration(result), _) = screen_events
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
    else {
        panic!("expected plugin readiness result");
    };
    screen.session_migration(result);
    let finish = finished
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    assert_eq!(finish.is_ok(), plugins_ready, "{finish:?}");
    // The event loop passes each replayed event back through the migration filter. While
    // repairing, a replayed report must apply in place rather than requeue behind the next.
    let mut retained = std::iter::from_fn(|| {
        let event = screen.next_migration_event()?;
        Some(
            screen
                .defer_replayed_for_migration(event)
                .expect("a replayed report applies in order"),
        )
    });
    for id in ["1", "2", "3", "4"] {
        assert!(matches!(
            retained.next(),
            Some(ScreenInstruction::AgentReport(report, _))
                if report.pane_id == pane && report.report_id.ends_with(id)
        ));
    }
    assert!(
        retained.next().is_none(),
        "other deferred structural events stay discarded"
    );
}

#[test]
fn attachment_generation_source_replay_restores_serialized_live_focus() {
    use yinz_types::{
        internal_ids::TabNumber, render_negotiation::AttachmentGeneration,
        session_migration::SessionMigrationMap,
    };
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(3));
    new_tab(&mut screen, 2, TabId::new(7));
    let a = ClientId::for_attachment(2, AttachmentGeneration([1; 16]));
    let b = ClientId::for_attachment(3, AttachmentGeneration([2; 16]));
    for (owner, number, mode) in [(a, 1, InputMode::Pane), (b, 2, InputMode::Locked)] {
        screen.add_client(owner).unwrap();
        screen.go_to_tab(TabNumber::new(number), owner).unwrap();
        screen.change_mode(mode, None, owner).unwrap();
    }
    let (inventory, _, _, _) = screen.migration_inventory(a).unwrap();
    let inventory = serde_json::from_slice(&serde_json::to_vec(&inventory).unwrap()).unwrap();
    let mapping = SessionMigrationMap {
        tabs: [3, 7].map(|id| (TabId::new(id), TabId::new(id))).to_vec(),
        panes: [1, 2]
            .map(|id| {
                let pane = PaneId::Terminal(TerminalId::new(id));
                (pane, pane)
            })
            .to_vec(),
    };
    for (owner, number) in [(a, 2), (b, 1)] {
        screen.go_to_tab(TabNumber::new(number), owner).unwrap();
        screen.change_mode(InputMode::Normal, None, owner).unwrap();
    }
    screen
        .restore_migration_focus(&inventory, &mapping)
        .unwrap();
    for owner in [a, b] {
        let saved = inventory
            .clients
            .iter()
            .find(|focus| focus.source_attachment() == owner)
            .unwrap();
        assert_eq!(
            screen.core.active_tab_ids.get(&owner),
            saved.tab_id.as_ref()
        );
        assert_eq!(screen.get_active_pane_id(&owner), saved.pane_id);
        assert_eq!(screen.core.mode_info[&owner].mode, saved.mode_info.mode);
        assert_eq!(screen.core.tab_history[&owner], saved.tab_history);
    }
}

#[test]
fn source_readoption_returns_attached_clients_to_their_tabs() {
    readopt_with_attached_clients(
        false,
        [
            (ClientId::new(2), 0, InputMode::Pane),
            (ClientId::new(3), 1, InputMode::Locked),
        ],
    );
}

/// A mirrored session shows every client the same tab. The update's own connection goes to the
/// default tab, which is another one here, and must not take the clients along.
#[test]
fn source_readoption_returns_mirrored_clients_to_their_shared_tab() {
    readopt_with_attached_clients(
        true,
        [
            (ClientId::new(2), 1, InputMode::Pane),
            (ClientId::new(3), 1, InputMode::Locked),
        ],
    );
}

/// A rollback gives the session its terminals back while its clients are still attached. They must
/// be in a tab again, or they receive no frames and their input reaches nothing.
///
/// `clients` have the index of their tab and their mode.
fn readopt_with_attached_clients(mirrored: bool, clients: [(ClientId, usize, InputMode); 2]) {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::pty::{AdoptedPane, AdoptedTabPanes};
    use yinz_types::internal_ids::TabNumber;
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    screen.core.session_is_mirrored = mirrored;
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
    let tabs = [
        (TabId::new(3), TerminalId::new(1)),
        (TabId::new(7), TerminalId::new(2)),
    ];
    for (tab, terminal) in tabs {
        new_tab(&mut screen, terminal.get(), tab);
    }
    screen.remove_client(ClientId::new(1)).unwrap();
    screen.core.global_last_active_tab_id = tabs[0].0;
    let coordinator = ClientId::new(9);
    let departed = ClientId::new(4);
    screen.add_client(departed).unwrap();
    for (client, tab, mode) in clients {
        screen.add_client(client).unwrap();
        screen
            .go_to_tab(TabNumber::new(tab as u32 + 1), client)
            .unwrap();
        screen.change_mode(mode, None, client).unwrap();
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("snapshot.json");
    let operation = operation();
    let (reply, released) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: coordinator,
        deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: false,
        destination_pane_metadata: false,
        destination_app_panes: false,
        reply,
    });
    let addresses = tabs.map(|(_, terminal)| {
        (
            terminal,
            ReleasedPane::Local(ReleasedPtyHost {
                host_id: SupervisorId::new(format!("fixture-{terminal}")),
                host_pid: ProcessId::new(42),
                control_socket: Some(directory.path().join(format!("{terminal}.sock"))),
            }),
        )
    });
    screen.session_migration(ScreenRequest::InputDrained {
        operation: operation.clone(),
        result: Ok(addresses.to_vec()),
    });
    screen.session_migration(ScreenRequest::Released {
        operation: operation.clone(),
        results: addresses
            .into_iter()
            .map(|(terminal, pane)| {
                (
                    terminal,
                    Ok(yinz_bus::warp::ReleasedPaneForWarp {
                        pane,
                        run_command: RunCommand::default(),
                    }),
                )
            })
            .collect(),
    });
    let snapshot = released.try_recv().unwrap().unwrap();
    assert!(screen.core.tabs.is_empty());
    screen.remove_client(departed).unwrap();
    let resized = clients[0].0;
    let resize =
        |client, cols, rows| ScreenInstruction::RecomputeTabSize(client, Size { cols, rows });
    for report in [
        resize(resized, 100, 30),
        ScreenInstruction::HostTerminalFocusChanged(resized, false),
        ScreenInstruction::RequestRepaint(resized),
        ScreenInstruction::HostTerminalParked(clients[1].0, true),
        ScreenInstruction::WindowVisibility(resized, false),
        ScreenInstruction::SwitchTabNext(resized, None),
    ] {
        assert!(screen.defer_for_migration(report).is_none());
    }
    let layouts: Vec<_> = snapshot
        .tabs
        .iter()
        .map(|tab| tab.payload.tiled_layout.clone())
        .collect();

    let (reply, adopted) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path.clone(),
        client: coordinator,
        reply: reply.clone(),
    });
    screen.session_migration(ScreenRequest::Adopted {
        snapshot: Box::new(snapshot),
        result: Ok(tabs
            .map(|(_, terminal_id)| AdoptedTabPanes {
                tiled: vec![AdoptedPane {
                    terminal_id,
                    cmd: RunCommand::default(),
                    buffered: vec![],
                    child_exit_status: None,
                }],
                floating: vec![],
            })
            .into()),
        client: coordinator,
        path,
        reply,
    });
    for ((tab, terminal), layout) in tabs.into_iter().zip(layouts) {
        screen
            .apply_layout(
                layout,
                vec![],
                vec![(terminal, None)],
                vec![],
                HashMap::new(),
                tab,
                true,
                coordinator,
                None,
            )
            .unwrap();
        screen.session_migration(ScreenRequest::TabReplayed {
            operation: operation.clone(),
            tab,
        });
    }
    adopted.try_recv().unwrap().unwrap();
    // A newer size waits for the older one, which would otherwise be applied over it.
    assert!(screen
        .defer_for_migration(resize(resized, 60, 20))
        .is_none());
    assert!(screen
        .defer_for_migration(resize(clients[1].0, 80, 24))
        .is_some());
    // Placing the tabs attached the update's own connection, which leaves when the update ends.
    screen.remove_client(coordinator).unwrap();

    for (client, tab, mode) in clients {
        let (tab, terminal) = tabs[tab];
        assert_eq!(
            screen.core.active_tab_ids.get(&client),
            Some(&tab),
            "client {client} was left without its tab"
        );
        assert!(screen.core.tabs[&tab].has_connected_client(&client));
        assert_eq!(
            screen.get_active_pane_id(&client),
            Some(PaneId::Terminal(terminal))
        );
        assert_eq!(screen.core.mode_info[&client].mode, mode);
    }
    assert!(
        !screen.core.connected_clients.borrow().contains(&departed),
        "a client that left during the update must not come back"
    );

    // The end of the update hands on what the clients reported of their terminals meanwhile and the
    // repaint that one waits for, and nothing else they asked for.
    let (reply, finished) = crossbeam::channel::bounded(1);
    screen.session_migration(ScreenRequest::Finish {
        operation: operation.clone(),
        reply,
    });
    screen.session_migration(ScreenRequest::PluginsResumed {
        operation,
        result: Ok(()),
    });
    finished.try_recv().unwrap().unwrap();
    let mut state = EventLoopState::default();
    let mut applied = vec![];
    while let Some(event) = screen.next_migration_event() {
        applied.push(<&'static str>::from(&event));
        assert!(process_instruction(&mut screen, &mut state, event)
            .unwrap()
            .is_continue());
    }
    assert_eq!(
        applied,
        [
            "RecomputeTabSize",
            "HostTerminalFocusChanged",
            "RequestRepaint",
            "HostTerminalParked",
            "WindowVisibility",
            "RecomputeTabSize"
        ]
    );
    assert_eq!(
        screen.size_of_tab_of_client(resized),
        Size { cols: 60, rows: 20 }
    );
    assert_eq!(screen.core.client_host_focused.get(&resized), Some(&false));
    assert!(screen.core.parked_clients.contains(&clients[1].0));
}

/// A supervisor that dies before its release makes the source queue an ordinary exit. The pane that
/// is given up for it ends once, when the handoff commits, and stays. A pane that was already held
/// does not end again, and neither does the pane of an app, which still runs. Both have no supervisor,
/// so the source gives up their terminals itself. Otherwise it could not take the session back.
#[test]
fn lost_terminal_is_held_once_and_not_closed_by_its_queued_exit() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::pty::{AdoptedPane, AdoptedTabPanes};
    use yinz_types::app_pane::{AppPane, AppPaneId};
    #[derive(Clone, Copy, PartialEq)]
    enum Was {
        Running,
        Held,
        App,
    }
    let id = PaneId::Terminal(TerminalId::new(1));
    let close = ScreenInstruction::ClosePane(id, None, None, Some(3));
    let hold = ScreenInstruction::HoldPane(id, Some(3), RunCommand::default());
    let cases = [
        (Was::Running, None, vec![("HoldPane", None)]),
        (Was::Running, Some(close), vec![("HoldPane", Some(3))]),
        (Was::Running, Some(hold), vec![("HoldPane", Some(3))]),
        (Was::Held, None, vec![]),
        (Was::App, None, vec![]),
    ];
    for (was, queued, expected) in cases {
        let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
        let (plugin_tx, _plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        let (screen_tx, screen_rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(screen_tx));
        let (pty_tx, pty_rx) = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let tab = TabId::new(3);
        new_tab(&mut screen, 1, tab);
        let pane = screen.core.tabs.get_mut(&tab).unwrap();
        let pane = pane.get_terminal_mut(id).unwrap();
        let app = AppPane::new(AppPaneId::new(7), "editor");
        match was {
            Was::Running => {},
            Was::Held => pane.hold(Some(0), false, RunCommand::default()),
            Was::App => pane.set_app(app.clone()),
        }
        let client = ClientId::new(1);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshot.json");
        let operation = operation();
        let (reply, released) = crossbeam::channel::bounded(1);
        screen.session_migration(ScreenRequest::Release {
            operation: operation.clone(),
            snapshot: path.clone(),
            client,
            deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
            forward_agent_reports: false,
            destination_pane_metadata: false,
            destination_app_panes: true,
            reply,
        });
        if let Some(event) = queued {
            assert!(screen.defer_for_migration(event).is_none());
        }
        let terminal = TerminalId::new(1);
        let held = yinz_types::data::HeldTerminal {
            launch_settings: Default::default(),
            command: RunCommand::default(),
            first_run: was == Was::App,
            exit_status: (was == Was::Held).then_some(0),
            app: (was == Was::App).then_some(app),
        };
        let address = if was != Was::Running {
            ReleasedPane::Held(held.clone())
        } else {
            ReleasedPane::Local(ReleasedPtyHost {
                host_id: SupervisorId::new("fixture"),
                host_pid: ProcessId::new(42),
                control_socket: Some(directory.path().join("1.sock")),
            })
        };
        screen.session_migration(ScreenRequest::InputDrained {
            operation: operation.clone(),
            result: Ok(vec![(terminal, address.clone())]),
        });
        screen.session_migration(ScreenRequest::Released {
            operation: operation.clone(),
            results: vec![(
                terminal,
                Ok(yinz_bus::warp::ReleasedPaneForWarp {
                    pane: address,
                    run_command: RunCommand::default(),
                }),
            )],
        });
        let mut snapshot = released.try_recv().unwrap().unwrap();
        let given_up = pty_rx
            .try_iter()
            .filter(|(event, _)| matches!(event, PtyInstruction::CloseDepartedPane(pane) if *pane == id))
            .count();
        assert_eq!(given_up, usize::from(was != Was::Running));
        let (reply, adopted) = crossbeam::channel::bounded(1);
        screen.session_migration(ScreenRequest::Adopt {
            operation: operation.clone(),
            snapshot: path.clone(),
            client,
            reply: reply.clone(),
        });
        let pane = &mut snapshot.tabs[0].payload.tiled_panes[0];
        pane.held = Some(held.clone());
        pane.host_id = Default::default();
        pane.control_socket = Default::default();
        let layout = snapshot.tabs[0].payload.tiled_layout.clone();
        screen.session_migration(ScreenRequest::Adopted {
            snapshot: Box::new(snapshot),
            result: Ok(vec![AdoptedTabPanes {
                tiled: vec![AdoptedPane {
                    terminal_id: terminal,
                    cmd: RunCommand::default(),
                    buffered: vec![],
                    child_exit_status: (!held.first_run).then_some(held.exit_status),
                }],
                floating: vec![],
            }]),
            client,
            path,
            reply,
        });
        screen
            .apply_layout(
                layout,
                vec![],
                vec![(terminal, None)],
                vec![],
                HashMap::new(),
                tab,
                true,
                client,
                None,
            )
            .unwrap();
        screen.session_migration(ScreenRequest::TabReplayed {
            operation: operation.clone(),
            tab,
        });
        adopted.try_recv().unwrap().unwrap();
        assert!(
            !screen_rx
                .try_iter()
                .any(|(event, _)| matches!(event, ScreenInstruction::HoldPane(..))),
            "the exit must wait for the commit"
        );
        let (reply, finished) = crossbeam::channel::bounded(1);
        screen.session_migration(ScreenRequest::Finish {
            operation: operation.clone(),
            reply,
        });
        screen.session_migration(ScreenRequest::PluginsResumed {
            operation,
            result: Ok(()),
        });
        finished.try_recv().unwrap().unwrap();
        let mut state = EventLoopState::default();
        let mut exits = vec![];
        while let Some(event) = screen.next_migration_event() {
            if let ScreenInstruction::HoldPane(_, status, _)
            | ScreenInstruction::ClosePane(_, _, _, status) = &event
            {
                exits.push((<&'static str>::from(&event), *status));
            }
            assert!(process_instruction(&mut screen, &mut state, event)
                .unwrap()
                .is_continue());
        }
        assert_eq!(exits, expected);
        let pane = screen
            .core
            .tabs
            .get_mut(&tab)
            .unwrap()
            .get_terminal_mut(id)
            .unwrap();
        assert_eq!(pane.is_held(), was != Was::App);
        assert_eq!(pane.app(), held.app.as_ref());
    }
}

#[test]
fn migration_mixed_slots_restore_by_source_id() {
    check_mixed_slot_placement(None);
}

#[test]
fn migration_mixed_slots_refuse_incomplete_restoration() {
    for damage in [StateDamage::Missing, StateDamage::Invalid] {
        check_mixed_slot_placement(Some(damage));
    }
}

#[test]
fn migration_disarms_provisional_text_when_replay_cannot_save() {
    check_mixed_slot_placement(Some(StateDamage::ReplaySave));
}

#[derive(Clone, Copy)]
enum StateDamage {
    Missing,
    Invalid,
    ReplaySave,
}

fn check_mixed_slot_placement(damage: Option<StateDamage>) {
    use yinz_bus::pty::{AdoptedPane, AdoptedTabPanes};
    let client = ClientId::new(1);
    let tab_id = TabId::new(0);
    let live = TerminalId::new(1);
    let held = TerminalId::new(2);
    let plugin = PluginId::new(7);
    let mut source = create_new_screen(
        Size {
            cols: 100,
            rows: 24,
        },
        false,
        false,
    );
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    source.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
    new_tab(&mut source, live.get(), tab_id);
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "file:/test/plugin",
        &None,
        None,
        None,
    )
    .unwrap();
    let command = RunCommand {
        command: "/test/held".into(),
        args: vec!["distinct".into()],
        ..Default::default()
    };
    let tab = source.core.tabs.get_mut(&tab_id).unwrap();
    tab.new_pane(
        PaneId::Plugin(plugin),
        None,
        Some(Run::Plugin(run.clone())),
        false,
        false,
        NewPanePlacement::Tiled {
            direction: None,
            borderless: None,
        },
        Some(client),
        None,
    )
    .unwrap();
    tab.new_pane(
        PaneId::Terminal(held),
        None,
        Some(Run::Command(command.clone())),
        false,
        false,
        NewPanePlacement::Floating(None),
        Some(client),
        None,
    )
    .unwrap();
    tab.hold_pane(PaneId::Terminal(held), Some(37), false, command.clone());
    tab.handle_pty_bytes(live, b"live state".to_vec()).unwrap();
    tab.handle_pty_bytes(held, b"held state".to_vec()).unwrap();
    let source_geom = tab
        .get_pane_with_id(PaneId::Terminal(live))
        .unwrap()
        .current_geom();
    let slots = [
        PaneId::Terminal(live),
        PaneId::Plugin(plugin),
        PaneId::Terminal(held),
    ];
    let (inventory, _, terminals, held_states) = source.migration_inventory(client).unwrap();
    assert_eq!(inventory.tabs[0].panes, slots);
    assert_eq!(terminals, [live, held]);
    assert_eq!(held_states.len(), 1);
    let held_state = &held_states[&held];
    assert_eq!(held_state.command, command);
    assert!(!held_state.first_run);
    assert_eq!(held_state.exit_status, Some(37));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot.json");
    let operation = operation();
    let (reply, released) = crossbeam::channel::bounded(1);
    source.session_migration(ScreenRequest::Release {
        operation: operation.clone(),
        snapshot: path.clone(),
        client,
        deadline: std::time::Instant::now() + yinz_test_support::default_timeout(),
        forward_agent_reports: false,
        destination_pane_metadata: false,
        destination_app_panes: false,
        reply,
    });
    let addresses = vec![
        (
            live,
            ReleasedPane::Local(ReleasedPtyHost {
                host_id: SupervisorId::new("fixture"),
                host_pid: ProcessId::new(42),
                control_socket: Some(dir.path().join("fixture.sock")),
            }),
        ),
        (held, ReleasedPane::Held(held_state.clone())),
    ];
    source.session_migration(ScreenRequest::InputDrained {
        operation: operation.clone(),
        result: Ok(addresses.clone()),
    });
    source.session_migration(ScreenRequest::Released {
        operation: operation.clone(),
        results: addresses
            .into_iter()
            .map(|(id, pane)| {
                (
                    id,
                    Ok(yinz_bus::warp::ReleasedPaneForWarp {
                        pane,
                        run_command: command.clone(),
                    }),
                )
            })
            .collect(),
    });
    let mut snapshot = released.try_recv().unwrap().unwrap();
    let saved = &mut snapshot.tabs[0];
    assert_eq!(saved.slots, slots);
    assert_eq!(
        saved
            .terminal_states
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<_>>(),
        [slots[0], slots[2]]
    );
    assert_eq!(saved.payload.tiled_panes.len(), 1);
    assert_eq!(saved.payload.floating_panes.len(), 1);
    assert_eq!(
        saved.payload.floating_panes[0].held.as_ref(),
        Some(held_state)
    );
    let tiled = saved.payload.tiled_layout.clone();
    let floating = saved.payload.floating_layout.clone();
    match damage {
        Some(StateDamage::Missing) => {
            saved.terminal_states.pop();
        },
        Some(StateDamage::Invalid) => saved.terminal_states[1].1 = serde_json::Value::Null,
        Some(StateDamage::ReplaySave) | None => {},
    }
    migration::save_snapshot(&path, &snapshot).unwrap();
    let mut destination = create_new_screen(
        Size {
            cols: 140,
            rows: 32,
        },
        false,
        false,
    );
    let (tx, _rx) = channels::unbounded();
    destination.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (reply, adopted) = crossbeam::channel::bounded(1);
    destination.session_migration(ScreenRequest::Adopt {
        operation: operation.clone(),
        snapshot: path.clone(),
        client,
        reply: reply.clone(),
    });
    let fail_replay_save = matches!(damage, Some(StateDamage::ReplaySave));
    if fail_replay_save {
        destination.transfer.native_capture = Some(provisional_test_budget());
    }
    let new_live = TerminalId::new(11);
    let new_held = TerminalId::new(12);
    let new_plugin = PluginId::new(17);
    let placed = |terminal_id| AdoptedPane {
        terminal_id,
        cmd: command.clone(),
        buffered: vec![],
        child_exit_status: None,
    };
    destination.session_migration(ScreenRequest::Adopted {
        snapshot: Box::new(snapshot),
        result: Ok(vec![AdoptedTabPanes {
            tiled: vec![placed(new_live)],
            floating: vec![placed(new_held)],
        }]),
        client,
        path: path.clone(),
        reply,
    });
    destination
        .apply_layout(
            tiled,
            floating,
            vec![(new_live, None)],
            vec![(new_held, None)],
            HashMap::from([(run, vec![new_plugin])]),
            tab_id,
            true,
            client,
            None,
        )
        .unwrap();
    let pane = PaneId::Terminal(new_live);
    if fail_replay_save {
        destination
            .handle_pty_bytes(
                new_live,
                b"\x1b[?2026h\x1b[HUNFINISHED".to_vec(),
                &mut Default::default(),
            )
            .unwrap();
        let tab = &destination.core.tabs[&tab_id];
        assert!(tab.get_pane_with_id(pane).unwrap().is_mid_frame());
        let mut remaining = yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT;
        assert!(
            tab.get_terminal(pane)
                .unwrap()
                .provisional_text(0..12, 3, &mut remaining)
                .is_some(),
            "slot placement must have armed capture before replay"
        );
        // The snapshot identity was valid through placement. Break only the
        // final Adopted save, after replay has already captured completed text.
        std::fs::write(&path, b"invalid snapshot identity").unwrap();
    }
    destination.session_migration(ScreenRequest::TabReplayed {
        operation: operation.clone(),
        tab: tab_id,
    });
    let result = adopted.try_recv().unwrap();
    if fail_replay_save {
        let error = result.unwrap_err();
        assert!(
            error.contains("read migration snapshot identity"),
            "{error}"
        );
        assert!(destination.transfer.native_capture.is_none());
        let mut remaining = yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT;
        let tab = &destination.core.tabs[&tab_id];
        assert!(tab.get_pane_with_id(pane).unwrap().is_mid_frame());
        assert!(
            tab.get_terminal(pane)
                .unwrap()
                .provisional_text(0..12, 3, &mut remaining)
                .is_none(),
            "failed adoption must release text on the already locked grid"
        );
    } else if damage.is_some() {
        let error = result.unwrap_err();
        assert!(error.contains("terminal_2"), "{error}");
        let recovery = migration::load_snapshot(&path, &operation).unwrap();
        assert_eq!(recovery.phase, MigrationPhase::Recovery);
        assert!(recovery.errors.contains(&error));
    } else {
        let targets = [
            PaneId::Terminal(new_live),
            PaneId::Plugin(new_plugin),
            PaneId::Terminal(new_held),
        ];
        assert_eq!(
            result.unwrap().panes,
            slots.into_iter().zip(targets).collect::<Vec<_>>()
        );
        let tab = &destination.core.tabs[&tab_id];
        for (id, marker) in [(targets[0], "live state"), (targets[2], "held state")] {
            let pane = tab.get_pane_with_id(id).unwrap();
            assert!(pane.dump_screen(false, Some(client)).contains(marker));
        }
        assert_ne!(
            tab.get_pane_with_id(targets[0])
                .unwrap()
                .current_geom()
                .cols,
            source_geom.cols
        );
    }
}

mod admission {
    //! What a migration lets through, pinned per variant to the lists the screen kept before
    //! each instruction's profile replaced them.
    use super::*;
    use crate::screen::migration::Stage::{self, *};
    use yinz_bus::loading_indication::LoadingIndication;
    use yinz_bus::pty::{AdoptedTabPanes, ReplacedPane};
    use yinz_types::data::{HeldTerminal, NewPanePlacement, WarpPlacement, WarpedAgentInput};
    use yinz_types::internal_ids::SessionName;
    use yinz_types::pane_tabs::PaneTabsId;

    const CLIENT: ClientId = ClientId::new(1);
    const PLUGIN: PluginId = PluginId::new(5);
    const TERMINAL: TerminalId = TerminalId::new(1);
    const PANE: PaneId = PaneId::Terminal(TERMINAL);
    const SIZE: Size = Size { rows: 24, cols: 80 };

    const EVERY_STAGE: &[Stage] = &[
        Pausing, Releasing, Released, Adopting, Adopted, Finishing, Repairing, Recovery, Recovering,
    ];
    /// Finishing and repairing let everything through, so that plugins can complete their
    /// startup work; no other stage lets these in.
    const FINISHING: &[Stage] = &[Finishing, Repairing];
    const ONCE_ADOPTED: &[Stage] = &[Adopted, Finishing, Repairing];
    const WHILE_ADOPTING: &[Stage] = &[Adopting, Finishing, Repairing];

    /// Each instruction, whether it runs while a migration prepares, and the handoff stages
    /// it runs in.
    fn instructions() -> Vec<(ScreenInstruction, bool, &'static [Stage])> {
        use ScreenInstruction as I;
        let reply = || std::sync::mpsc::channel().0;
        vec![
            // The handoff itself, output, rendering and queries.
            (
                I::SessionMigration(ScreenRequest::InputDrained {
                    operation: operation(),
                    result: Ok(vec![]),
                }),
                true,
                EVERY_STAGE,
            ),
            (I::Exit, true, EVERY_STAGE),
            (
                I::SaveEndingSession(yinz_bus::route::NotificationEnd::new(
                    tokio::sync::oneshot::channel().0,
                )),
                true,
                EVERY_STAGE,
            ),
            (I::PtyBytes(TERMINAL, vec![]), true, EVERY_STAGE),
            (I::Render, true, EVERY_STAGE),
            (I::RenderToClients, true, EVERY_STAGE),
            (I::RenderWriterReady, true, EVERY_STAGE),
            (
                I::RenderFrameAck {
                    client_id: CLIENT,
                    seq: 1,
                },
                true,
                EVERY_STAGE,
            ),
            (I::RemoveClient(CLIENT), true, EVERY_STAGE),
            (
                I::ForwardHostQuery {
                    pane_id: PANE,
                    query: HostQuery::TextAreaPixelSize,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ForwardedReplyFromHost {
                    token: 0,
                    reply_bytes: vec![],
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ResumePaneAfterForward {
                    pane_id: PANE,
                    reply_bytes: vec![],
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::Notify(String::new(), None, None, None),
                true,
                EVERY_STAGE,
            ),
            (
                I::DumpLayoutToPlugin {
                    plugin_id: PLUGIN,
                    tab_index: None,
                    response_channel: crossbeam::channel::unbounded().0,
                    trace: Default::default(),
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetCellPixelSize {
                    client_id: CLIENT,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetClientTimezone {
                    client_id: CLIENT,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ReportClientTimezones {
                    plugin_id: PLUGIN,
                    client_id: CLIENT,
                    instance: Default::default(),
                    generation: None,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetFocusedPaneInfo {
                    client_id: CLIENT,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetPaneInfo {
                    pane_id: PANE,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetTabInfo {
                    tab_id: TabId::new(0),
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetPaneScrollback {
                    pane_id: PANE,
                    client_id: CLIENT,
                    get_full_scrollback: false,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ListPanes {
                    show_all: false,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ListTabs {
                    client_id: CLIENT,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ListNotifications {
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::CompactToggle {
                    actor: CLIENT,
                    candidates: [(PLUGIN, 1)].into(),
                    notification_end: None,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::GetCurrentTabInfo {
                    client_id: CLIENT,
                    response_channel: crossbeam::channel::unbounded().0,
                },
                true,
                EVERY_STAGE,
            ),
            (
                I::ListClientsToPlugin(PLUGIN, CLIENT, None),
                true,
                EVERY_STAGE,
            ),
            (I::ReportCellPixelSize(PLUGIN, CLIENT), true, EVERY_STAGE),
            // A destination attachment sizing and repainting the adopted session.
            (
                I::AddClient(CLIENT, SIZE, None, None, None),
                true,
                ONCE_ADOPTED,
            ),
            (I::RecomputeTabSize(CLIENT, SIZE), false, ONCE_ADOPTED),
            (I::RequestRepaint(CLIENT), false, ONCE_ADOPTED),
            // Placement of panes and plugins.
            (
                I::ApplyLayout(Box::new(ApplyLayoutRequest {
                    layout: TiledPaneLayout::default(),
                    floating_panes_layout: vec![],
                    new_pane_pids: vec![],
                    new_floating_pane_pids: vec![],
                    adopted_terminals: vec![],
                    new_plugin_ids: HashMap::new(),
                    tab_id: TabId::new(0),
                    should_change_focus_to_new_tab: false,
                    client_id: CLIENT,
                    completion_tx: None,
                    blocking_terminal: None,
                })),
                true,
                WHILE_ADOPTING,
            ),
            (
                I::AddPlugin(Box::new(AddPluginRequest {
                    should_float: None,
                    should_be_in_place: false,
                    replaced: ReplacedPane::Close,
                    run_plugin_or_alias: RunPluginOrAlias::default(),
                    pane_title: None,
                    tab_id: None,
                    plugin_id: PLUGIN,
                    pane_id_to_replace: None,
                    cwd: None,
                    start_suppressed: false,
                    floating_pane_coordinates: None,
                    should_focus_plugin: None,
                    client_id: None,
                    completion_tx: None,
                    owned_tooltip: false,
                    stated_overlay_placement: None,
                })),
                true,
                WHILE_ADOPTING,
            ),
            (I::PluginBytes(vec![]), true, WHILE_ADOPTING),
            (I::SetSelectable(PANE, true), true, WHILE_ADOPTING),
            (
                I::SetMouseSelectionSupport(PANE, true),
                true,
                WHILE_ADOPTING,
            ),
            (
                I::ShowPluginCursor(PLUGIN, CLIENT, None),
                true,
                WHILE_ADOPTING,
            ),
            (I::SetPaneCaption(PANE, String::new()), true, WHILE_ADOPTING),
            (I::SetPaneAgent(PANE, None, None), true, WHILE_ADOPTING),
            (
                I::RestoreHeldPane(
                    PANE,
                    HeldTerminal {
                        launch_settings: Default::default(),
                        command: RunCommand::default(),
                        first_run: false,
                        exit_status: None,
                        app: None,
                    },
                ),
                true,
                WHILE_ADOPTING,
            ),
            (
                I::RestoreWarpedAgentInput(
                    PANE,
                    WarpedAgentInput {
                        kind: String::new(),
                        conversation: String::new(),
                        consumed: false,
                    },
                ),
                true,
                WHILE_ADOPTING,
            ),
            (I::RequestPaneRedraw(TERMINAL), true, WHILE_ADOPTING),
            (
                I::HoldPane(PANE, None, RunCommand::default()),
                true,
                WHILE_ADOPTING,
            ),
            (
                I::LayoutSpawnFailed(TabId::new(0), None),
                true,
                WHILE_ADOPTING,
            ),
            // Work in flight, finished while a migration prepares.
            (
                I::CommitAgentLaunch {
                    terminal_id: TERMINAL,
                    reply: reply(),
                },
                true,
                FINISHING,
            ),
            (
                I::ReleaseAgentLaunch {
                    terminal_id: TERMINAL,
                    reply: reply(),
                },
                true,
                FINISHING,
            ),
            (
                I::ClaimAgentLaunch {
                    terminal_id: TERMINAL,
                    command: RunCommand::default(),
                    reply: std::sync::mpsc::channel().0,
                },
                true,
                FINISHING,
            ),
            (
                I::RegisterAgentLaunch {
                    spawned: Default::default(),
                    reply: reply(),
                },
                true,
                FINISHING,
            ),
            (I::WarpReplayFinished(TERMINAL), true, FINISHING),
            (I::RemotePaneReady(TERMINAL), true, FINISHING),
            (
                I::NewPane(Box::new(NewPaneRequest {
                    pane_id: PANE,
                    initial_pane_title: None,
                    hold_for_command: None,
                    invoked_with: None,
                    new_pane_placement: NewPanePlacement::default(),
                    start_suppressed: false,
                    client_or_tab_index: ClientTabIndexOrPaneId::ClientId(CLIENT),
                    completion_tx: None,
                    set_blocking: false,
                })),
                true,
                FINISHING,
            ),
            (
                I::OpenInPlaceEditor(PANE, ClientTabIndexOrPaneId::ClientId(CLIENT)),
                true,
                FINISHING,
            ),
            (I::CloseSelf(PLUGIN, CLIENT), true, FINISHING),
            // A pane's own exit closes it; a close a client asked for waits.
            (I::ClosePane(PANE, None, None, Some(0)), true, FINISHING),
            (
                I::ClosePane(PANE, Some(CLIENT), None, None),
                false,
                FINISHING,
            ),
            (I::ConfirmTerminalPlacement(TERMINAL, 0), true, FINISHING),
            (
                I::OverrideLayoutComplete(Box::new(OverrideLayoutCompleteRequest {
                    tab_results: vec![],
                    failed_tabs: vec![],
                    tab_cleanup: Default::default(),
                    retain_existing_terminal_panes: false,
                    retain_existing_plugin_panes: false,
                    client_id: CLIENT,
                    completion_tx: None,
                })),
                true,
                FINISHING,
            ),
            (
                I::PluginPaneless {
                    plugin_id: PLUGIN,
                    run: Box::default(),
                    completion: None,
                },
                true,
                FINISHING,
            ),
            (
                I::PluginResolving {
                    plugin_id: PLUGIN,
                    run: Box::default(),
                    completion: None,
                },
                true,
                FINISHING,
            ),
            (I::PluginFailed(PLUGIN), true, FINISHING),
            (I::PluginBuildQueued(PLUGIN, CLIENT), true, FINISHING),
            (I::PluginRecovered(PLUGIN), true, FINISHING),
            (I::PluginLoadsEnded(vec![PLUGIN]), true, FINISHING),
            (I::PluginUnloaded(PLUGIN), true, FINISHING),
            (I::PluginSearchDirectories(vec![]), true, FINISHING),
            (I::ManifestIdentity(PLUGIN, PathBuf::new()), true, FINISHING),
            (
                I::UpdatePluginLocation(PLUGIN, RunPluginLocation::File(PathBuf::new())),
                true,
                FINISHING,
            ),
            (
                I::UpdatePluginLoadingStage(PLUGIN, LoadingIndication::default()),
                true,
                FINISHING,
            ),
            (
                I::StartPluginLoadingIndication(PLUGIN, LoadingIndication::default()),
                true,
                FINISHING,
            ),
            (
                I::StartClientPluginLoadingIndication(PLUGIN, CLIENT, LoadingIndication::default()),
                true,
                FINISHING,
            ),
            (I::StartPluginLoadingAnimation(PLUGIN), true, FINISHING),
            (I::StopPluginLoadingAnimation(PLUGIN), true, FINISHING),
            (I::RequestStateUpdateForPlugins, true, FINISHING),
            (
                I::PaneWarpFinished {
                    id: 0,
                    delivered: false,
                },
                true,
                FINISHING,
            ),
            (
                I::AdoptedPaneFinished(yinz_bus::warp::AdoptedPaneFinish {
                    terminal_id: TERMINAL,
                    recovery: String::new(),
                    held: false,
                    hold: None,
                    placed: crossbeam::channel::unbounded().0,
                }),
                true,
                FINISHING,
            ),
            (
                I::PaneReleasedForWarp {
                    terminal_id: TERMINAL,
                    to_session: SessionName::new("destination"),
                    placement: WarpPlacement::FocusedTab,
                    client_id: CLIENT,
                    released: Err(String::new()),
                },
                true,
                FINISHING,
            ),
            (
                I::AdoptedPaneReady {
                    hold: None,
                    placed: crossbeam::channel::unbounded().0,
                    terminal_id: TERMINAL,
                    payload: Box::default(),
                    placement: WarpPlacement::FocusedTab,
                    client_id: CLIENT,
                    cmd: RunCommand::default(),
                    buffered: vec![],
                    child_exit_status: None,
                },
                true,
                FINISHING,
            ),
            (
                I::TabReleasedForWarp {
                    tab_index: TabId::new(0),
                    released: vec![],
                },
                true,
                FINISHING,
            ),
            (
                I::AdoptedTabReady {
                    is_rollback: false,
                    response_channel: None,
                    hold: None,
                    placement: None,
                    payload: Box::default(),
                    adopted: Box::new(AdoptedTabPanes {
                        tiled: vec![],
                        floating: vec![],
                    }),
                    client_id: CLIENT,
                },
                true,
                FINISHING,
            ),
            (
                I::ReplacePane(Box::new(ReplacePaneRequest {
                    new_pane_id: PANE,
                    hold_for_command: None,
                    pane_title: None,
                    invoked_with: None,
                    replaced: ReplacedPane::Close,
                    client_id_tab_index_or_pane_id: ClientTabIndexOrPaneId::ClientId(CLIENT),
                    completion_tx: None,
                })),
                true,
                FINISHING,
            ),
            (
                I::OverlayTabCwd {
                    id: PaneTabsId(0),
                    cwd: None,
                    caller_cwd: None,
                    caller_terminal_pane_id: None,
                    caller_terminal_pane_ref: None,
                },
                true,
                FINISHING,
            ),
            (
                I::PaneTabLoaded {
                    id: PaneTabsId(0),
                    index: 0,
                    generation: 0,
                    result: Err(String::new()),
                    client_id: CLIENT,
                },
                true,
                FINISHING,
            ),
            (I::AddWatcherClient(CLIENT, SIZE), true, FINISHING),
            (I::RemoveWatcherClient(CLIENT), true, FINISHING),
            (I::AgentSpawned(Default::default()), true, FINISHING),
            (
                I::AgentWorktreeResolved {
                    cwd: PathBuf::new(),
                    generation: 0,
                    root: None,
                },
                true,
                FINISHING,
            ),
            (
                I::UpdateBackgroundPluginSubscriptions(PLUGIN, CLIENT, HashSet::new()),
                true,
                FINISHING,
            ),
            (I::NotificationPolicy(Some(PLUGIN), None), false, FINISHING),
            (
                I::NotificationPolicyUnavailable {
                    plugin_id: PLUGIN,
                    reason: String::new(),
                    disable: true,
                },
                false,
                FINISHING,
            ),
            // No list named it: it waits behind the whole migration.
            (
                I::WriteCharacter(None, vec![], false, CLIENT, None),
                false,
                FINISHING,
            ),
            // Behind the input it covers.
            (
                I::InputHandled {
                    client_id: CLIENT,
                    count: 1,
                },
                false,
                FINISHING,
            ),
        ]
    }

    /// Every report that sets or clears the record of a load, and what the screen would not
    /// hear again about a plugin that loaded.
    #[test]
    fn a_commit_applies_only_what_became_of_plugins() {
        let mut applied: Vec<&'static str> = instructions()
            .into_iter()
            .filter_map(|(mut instruction, ..)| {
                (instruction.profile().migration.at_commit == yinz_bus::screen::AtCommit::Apply)
                    .then(|| (&instruction).into())
            })
            .collect();
        applied.sort();
        assert_eq!(
            applied,
            [
                "AddPlugin",
                "ManifestIdentity",
                "NotificationPolicy",
                "NotificationPolicyUnavailable",
                "PaneTabLoaded",
                "PluginBuildQueued",
                "PluginFailed",
                "PluginLoadsEnded",
                "PluginPaneless",
                "PluginRecovered",
                "PluginResolving",
                "PluginSearchDirectories",
                "PluginUnloaded",
                "StartClientPluginLoadingIndication",
                "StartPluginLoadingAnimation",
                "StartPluginLoadingIndication",
                "StopPluginLoadingAnimation",
                "UpdateBackgroundPluginSubscriptions",
                "UpdatePluginLoadingStage",
                "UpdatePluginLocation",
            ]
        );
    }

    #[test]
    fn each_instruction_runs_at_the_points_of_a_migration_it_ran_at_before() {
        let mut screen = create_new_screen(SIZE, false, false);
        let points = std::iter::once(None).chain(EVERY_STAGE.iter().copied().map(Some));
        for point in points {
            for (instruction, preparing, stages) in instructions() {
                let label: &'static str = (&instruction).into();
                let expected = match point {
                    None => preparing,
                    Some(stage) => stages.contains(&stage),
                };
                screen.transfer.enter_migration_stage_for_test(point);
                let admitted = screen.defer_for_migration(instruction).is_some();
                assert_eq!(
                    admitted,
                    expected,
                    "{label} at {}",
                    point.map_or("preparation".to_owned(), |stage| format!("{stage:?}"))
                );
                assert_eq!(
                    screen.transfer.migration_deferred.len(),
                    usize::from(!admitted)
                );
            }
        }
    }
}

/// A server whose panes are moving, or have moved, to another one ends too. That other server
/// saves under the same name, so what is left here must not replace its layout.
#[test]
fn only_a_whole_session_is_saved_as_it_ends() {
    use crate::screen::migration::Stage;
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::route::NotificationEnd;

    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let (to_pty, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    screen.core.session_serialization = true;
    let mut state = EventLoopState::default();
    // Whether the pty thread is asked to save. Either way nobody is left waiting.
    let mut saves = |screen: &mut Screen| {
        let (sender, mut finished) = tokio::sync::oneshot::channel();
        assert!(process_instruction(
            screen,
            &mut state,
            ScreenInstruction::SaveEndingSession(NotificationEnd::new(sender)),
        )
        .unwrap()
        .is_continue());
        let saved = pty.try_iter().any(|(instruction, _)| {
            matches!(
                instruction,
                PtyInstruction::SaveSessionToDisk { ending: true, .. }
            )
        });
        assert!(finished.try_recv().is_ok(), "the save was left waiting");
        saved
    };

    assert!(!saves(&mut screen), "no tab has opened yet");
    new_tab(&mut screen, 1, TabId::new(0));
    assert!(saves(&mut screen));

    let senders = screen.core.bus.senders.clone();
    for incomplete in [
        &senders.initial_tabs_pending,
        &senders.session_update_quiesced,
    ] {
        incomplete.store(true, std::sync::atomic::Ordering::Release);
        assert!(!saves(&mut screen));
        incomplete.store(false, std::sync::atomic::Ordering::Release);
    }
    screen
        .transfer
        .enter_migration_stage_for_test(Some(Stage::Released));
    assert!(!saves(&mut screen));
    screen.transfer.enter_migration_stage_for_test(None);

    screen.core.session_serialization = false;
    assert!(!saves(&mut screen));
}

/// A source takes its name back over what its replacement saved there, and over nothing else.
#[test]
fn migration_source_removes_only_what_its_replacement_left_under_its_name() {
    use crate::screen::migration::GivenUpName;
    use yinz_runtime::{session_checkpoint::write_checkpoint, session_recovery};
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let operation = operation();
    let private = yinz_types::session_update::replacement_name(&operation).into();
    let private = paths.session_info_folder(&private);
    let name = SessionName::new("session");
    let folder = paths.session_info_folder(&name);
    let save_layout =
        || write_checkpoint(&folder, "metadata", &("layout".into(), Default::default())).unwrap();
    session_recovery::begin(&private).unwrap();
    let given_up = GivenUpName::new(name, &operation, &paths);
    let remains = || {
        given_up.remove_leftovers(&folder).unwrap();
        folder.exists()
    };

    assert!(!remains(), "there was no folder to begin with");
    // The replacement crashed before it could move its run.
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(".recovery-unfinished"), "").unwrap();
    assert!(!remains());
    // It crashed after it had moved its run and saved the session.
    session_recovery::relocate(&private, &folder).unwrap();
    save_layout();
    assert!(!remains());
    // Another session was started under the name since.
    session_recovery::begin(&folder).unwrap();
    assert!(remains());
    save_layout();
    assert!(remains());
    // Nothing says who saved this layout.
    std::fs::remove_file(folder.join("recovery-run")).unwrap();
    assert!(remains());
}
