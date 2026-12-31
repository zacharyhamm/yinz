//! A request the screen cannot carry out fails on its own completion. The thread, its session and
//! the requests behind it go on.
use super::paneless_plugins::{answer, completion, Answers, Completion, Harness, CLIENT};
use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use crate::PluginId;
use yinz_bus::route::{ActionCompletionResult, NotificationEnd};
use yinz_types::internal_ids::SessionName;

const FIRST: TabId = TabId::new(0);
const SECOND: TabId = TabId::new(1);
const MISSING: TabId = TabId::new(99);

/// A client whose attachment is live but which the screen has not registered: one whose first
/// layout is still loading, or a CLI connection.
const UNREGISTERED: ClientId = ClientId::new(10);

fn dispatch(harness: &mut Harness, instruction: ScreenInstruction) {
    let label: &'static str = (&instruction).into();
    let flow = process_instruction(
        &mut harness.screen,
        &mut EventLoopState::default(),
        instruction,
    )
    .unwrap_or_else(|error| panic!("{label} ended the screen thread: {error:#}"));
    assert!(flow.is_continue(), "{label}");
}

fn request(
    harness: &mut Harness,
    make: impl FnOnce(Option<NotificationEnd>) -> ScreenInstruction,
) -> ActionCompletionResult {
    let (completion, rx): (_, Completion) = completion();
    dispatch(harness, make(Some(completion)));
    answer(rx)
}

fn tabs_by_position(screen: &Screen) -> Vec<TabId> {
    let mut tabs: Vec<_> = screen.core.tabs.values().collect();
    tabs.sort_by_key(|tab| tab.position());
    tabs.into_iter().map(|tab| tab.id()).collect()
}

#[test]
fn floating_pane_visibility_distinguishes_missing_tabs_from_repeated_requests() {
    let mut harness = Harness::new();
    let show = |tab_id, completion| ScreenInstruction::ShowFloatingPanes {
        client_id: CLIENT,
        tab_id,
        completion,
    };
    let hide = |tab_id, completion| ScreenInstruction::HideFloatingPanes {
        client_id: CLIENT,
        tab_id,
        completion,
    };
    let visible = |tab_id, completion| ScreenInstruction::AreFloatingPanesVisible {
        client_id: CLIENT,
        tab_id,
        completion,
    };
    let missing = request(&mut harness, |c| visible(Some(MISSING), c));
    assert_eq!(missing.error_message.as_deref(), Some("Tab not found"));
    assert_eq!(missing.exit_status, None);
    for change in [show, hide] {
        let result = request(&mut harness, |c| change(Some(MISSING), c));
        assert_eq!(result.exit_status, Some(1));
        assert_eq!(result.error_message.as_deref(), Some("Tab not found"));
    }
    // There is no selectable floating pane yet.
    assert_eq!(
        request(&mut harness, |c| show(None, c)).exit_status,
        Some(1)
    );
    add_pane_to_tab(
        &mut harness.screen,
        FIRST,
        PaneId::Terminal(TerminalId::new(2)),
        true,
    );
    harness
        .screen
        .core
        .tabs
        .get_mut(&FIRST)
        .unwrap()
        .hide_floating_panes();
    for (change, expected) in [show, hide].into_iter().zip([true, false]) {
        assert_eq!(
            request(&mut harness, |c| change(None, c)).exit_status,
            Some(0)
        );
        assert_eq!(
            request(&mut harness, |c| change(Some(FIRST), c)).exit_status,
            Some(2)
        );
        let result = request(&mut harness, |c| visible(None, c));
        assert_eq!(result.stdout_message.as_deref(), expected.then_some("true"));
        assert_eq!(
            result.error_message.as_deref(),
            (!expected).then_some("false")
        );
    }
}

fn into_second_group(screen: &mut Screen, tab: TabId) {
    screen.restore_tab_group(
        tab,
        &TiledPaneLayout {
            tab_group: Some(yinz_types::tab_bar::TabGroupInfo {
                id: 1,
                name: "Other".into(),
            }),
            ..Default::default()
        },
    );
}

/// The requests that act on the tab or pane a client is looking at.
const FOCUSED_REQUESTS: [fn(ClientId, Option<NotificationEnd>) -> ScreenInstruction; 5] = [
    |client, done| ScreenInstruction::Copy(client, done),
    |client, done| ScreenInstruction::BreakPane(None, client, done),
    |client, done| ScreenInstruction::BreakPaneRight(client, done),
    |client, done| ScreenInstruction::BreakPaneLeft(client, done),
    |client, done| ScreenInstruction::ToggleTab(client, done),
];

#[test]
fn dump_screen_reports_failed_file_writes_to_the_caller() {
    let mut harness = Harness::new();
    harness.screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
        fail_file_writes: true,
        ..Default::default()
    }));
    new_tab(&mut harness.screen, 2, SECOND);
    for pane_id in [None, Some(PaneId::Terminal(TerminalId::new(2)))] {
        for ansi in [false, true] {
            let result = request(&mut harness, |completion_tx| {
                ScreenInstruction::DumpScreen(Box::new(yinz_bus::screen::DumpScreenRequest {
                    file: Some("dump.txt".to_owned()),
                    client_id: UNREGISTERED,
                    full: true,
                    pane_id,
                    completion_tx,
                    cli_client_id: None,
                    ansi,
                }))
            });
            assert_eq!(result.exit_status, Some(1), "{pane_id:?} {ansi}");
            let error = result.error_message.unwrap();
            assert!(
                error.contains("dump.txt") && error.contains("disk full"),
                "{error}"
            );
        }
    }
}

#[test]
fn moving_a_missing_tab_is_refused_whatever_the_groups() {
    for grouped in [true, false] {
        for direction in [Direction::Left, Direction::Right] {
            let mut harness = Harness::new();
            new_tab(&mut harness.screen, 2, SECOND);
            if grouped {
                into_second_group(&mut harness.screen, SECOND);
            }
            let before = tabs_by_position(&harness.screen);

            let result = request(&mut harness, |completion| ScreenInstruction::MoveTab {
                tab: TabTarget::Id(MISSING),
                direction,
                completion,
            });

            assert_eq!(result.exit_status, Some(1), "{grouped} {direction:?}");
            assert_eq!(
                result.error_message.as_deref(),
                Some("Tab with id 99 not found")
            );
            assert_eq!(tabs_by_position(&harness.screen), before);
        }
    }
}

#[test]
fn a_focused_request_from_a_client_without_a_tab_changes_nothing() {
    for make in FOCUSED_REQUESTS {
        let mut harness = Harness::new();
        new_tab(&mut harness.screen, 2, SECOND);
        harness.pty_instructions();

        let instruction = make(UNREGISTERED, None);
        let label: &'static str = (&instruction).into();
        dispatch(&mut harness, instruction);

        assert_eq!(
            tabs_by_position(&harness.screen),
            [FIRST, SECOND],
            "{label}"
        );
        assert_eq!(
            harness.screen.core.active_tab_ids.get(&CLIENT),
            Some(&SECOND),
            "{label} acted for another client"
        );
        for pane in [1, 2] {
            let pane = PaneId::Terminal(TerminalId::new(pane));
            assert!(
                harness.screen.tab_containing_pane(pane).is_some(),
                "{label}"
            );
        }
    }
}

#[test]
fn a_copy_or_breakout_for_a_client_without_a_tab_says_so() {
    for make in FOCUSED_REQUESTS.into_iter().take(4) {
        let mut harness = Harness::new();
        let label: &'static str = (&make(UNREGISTERED, None)).into();
        let result = request(&mut harness, |completion| make(UNREGISTERED, completion));
        assert_eq!(result.exit_status, Some(1), "{label}");
        assert!(
            result
                .error_message
                .as_deref()
                .is_some_and(|error| error.contains("active tab not found")),
            "{label}: {result:?}"
        );
    }
}

/// `QueryTabNames` cannot answer without the server's channel. A channel that was never there
/// stands here for any error a handler returns; one whose thread is gone is different.
#[test]
fn only_the_loss_of_a_thread_ends_the_screen() {
    let mut harness = Harness::new();
    harness.screen.core.bus.senders.to_server = None;
    let result = request(&mut harness, |completion| {
        ScreenInstruction::QueryTabNames(CLIENT, completion)
    });
    assert_eq!(result.exit_status, Some(1), "{result:?}");
    assert!(
        result
            .error_message
            .as_deref()
            .is_some_and(|error| error.contains("failed to get server sender")),
        "{result:?}"
    );
    let next = request(&mut harness, |completion| {
        ScreenInstruction::UndoRenameTab {
            tab: TabTarget::Id(FIRST),
            completion,
        }
    });
    assert_eq!((next.exit_status, next.error_message), (None, None));

    let (to_server, server): ChannelWithContext<ServerInstruction> = channels::unbounded();
    harness.screen.core.bus.senders.to_server = Some(SenderWithContext::new(to_server));
    drop(server);
    let (completion, rx) = completion();
    let ended = process_instruction(
        &mut harness.screen,
        &mut EventLoopState::default(),
        ScreenInstruction::QueryTabNames(CLIENT, Some(completion)),
    );
    assert!(ended.is_err());
    assert_eq!(answer(rx).exit_status, Some(1));

    let exited = process_instruction(
        &mut Harness::new().screen,
        &mut EventLoopState::default(),
        ScreenInstruction::Exit,
    );
    assert!(exited.unwrap().is_break());
}

/// An error the thread survives still fails an adoption, whose coordinator would otherwise wait.
#[test]
fn an_error_during_an_adoption_fails_it() {
    use crate::screen::migration::Stage;
    let mut harness = Harness::new();
    harness
        .screen
        .transfer
        .enter_migration_stage_for_test(Some(Stage::Adopting));
    harness.screen.core.bus.senders.to_server = None;
    request(&mut harness, |completion| {
        ScreenInstruction::QueryTabNames(CLIENT, completion)
    });
    assert_eq!(
        harness.screen.transfer.migration_stage_for_test(),
        Some(Stage::Recovery)
    );
}

/// Events that waited for a pane are taken off their queue together, so a failure of one must not
/// lose the rest.
#[test]
fn an_event_that_fails_when_replayed_does_not_lose_those_after_it() {
    use super::paneless_plugins::mount_compact_tooltip;

    let mut harness = Harness::new();
    mount_compact_tooltip(&mut harness, 0, 1);
    let plugin = PluginId::new(8);
    let pane = PaneId::Plugin(plugin);
    add_pane_to_tab(&mut harness.screen, FIRST, pane, false);
    assert!(harness.has_pane(plugin));
    // The cursor update schedules a render. Fail the pane tab report during
    // that render. Closing a separate pane needs no further pane tab report.
    harness.screen.core.reported_pane_tabs.clear();
    harness.screen.core.bus.senders.to_plugin = None;
    let (close, answered) = completion();
    let replayed = crate::screen::replay_pending_plugin_events(
        &mut harness.screen,
        vec![
            ScreenInstruction::ShowPluginCursor(plugin, CLIENT, Some((0, 0))),
            ScreenInstruction::ClosePane(pane, Some(CLIENT), Some(close), None),
        ],
    );
    assert_eq!(
        replayed.unwrap_err().to_string(),
        "failed to report pane tabs"
    );
    assert!(!harness.has_pane(plugin));
    let result = answer(answered);
    assert!(result.error_message.is_none(), "{result:?}");
}

#[test]
fn a_departed_client_neither_copies_nor_breaks_a_pane_out() {
    for make in &FOCUSED_REQUESTS {
        let mut harness = Harness::new();
        let owners = harness.screen.core.bus.senders.session.clone();
        owners.register_attachment(CLIENT);
        owners.retire_attachment(CLIENT);
        dispatch(&mut harness, make(CLIENT, None));
        assert_eq!(tabs_by_position(&harness.screen), [FIRST]);
    }
}

/// Keys typed before the first layout lands reach the screen ahead of any tab.
#[test]
fn the_screen_thread_survives_keys_typed_before_its_first_tab() {
    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let client = mock.main_client_id;
    for make in FOCUSED_REQUESTS {
        mock.to_screen.send(make(client, None)).unwrap();
    }
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    mock.to_screen
        .send(ScreenInstruction::MoveTab {
            tab: TabTarget::Id(MISSING),
            direction: Direction::Right,
            completion: answers.completion("move"),
        })
        .unwrap();
    mock.to_screen
        .send(ScreenInstruction::CloseFocus {
            target: PaneTarget::Pane(PaneId::Terminal(TerminalId::new(99))),
            completion: answers.completion("close"),
        })
        .unwrap();

    let answered = answers.wait_for(2);
    mock.teardown(vec![screen_thread]);
    for (label, result) in answered {
        assert!(
            result
                .error_message
                .as_deref()
                .is_some_and(|error| error.contains("not found")),
            "{label}: {result:?}"
        );
    }
}

/// A rename that is refused used to be logged only, so its requester took the new name as in use.
/// `requests` holds each requester, and how many notifications are up after its request.
fn assert_rename_refused(
    harness: &mut Harness,
    name: &SessionName,
    reason: &str,
    requests: &[(ClientId, usize)],
) {
    let before = harness.screen.core.session_name.clone();
    for &(requester, notifications) in requests {
        let result = request(harness, |completion| {
            ScreenInstruction::RenameSession(name.clone(), requester, completion)
        });
        assert_eq!(result.exit_status, Some(1), "{requester}: {result:?}");
        let error = result.error_message.unwrap();
        assert!(
            error.starts_with("Failed to rename session: ") && error.contains(reason),
            "{requester}: {error}"
        );
        assert_eq!(harness.screen.core.session_name, before);
        let shown: Vec<_> = harness
            .screen
            .notices
            .notifications
            .iter()
            .map(|notification| notification.text.as_str())
            .collect();
        assert_eq!(shown, vec![error.as_str(); notifications], "{requester}");
    }
}

#[test]
fn a_rename_to_a_name_in_use_is_reported_and_shown() {
    let mut harness = Harness::new();
    let taken = SessionName::new("taken");
    harness.screen.core.peer_sessions_cache.insert(
        taken.clone(),
        yinz_types::data::SessionInfo::new(taken.clone()),
    );
    // A client that is not in the session, such as `yinz action`, has only the completion. A
    // second try by an attached one, which is notified, does not stack another notification.
    assert_rename_refused(
        &mut harness,
        &taken,
        "already exists",
        &[(UNREGISTERED, 0), (CLIENT, 1), (CLIENT, 1)],
    );
}

#[test]
fn a_rename_during_a_stuck_checkpoint_is_reported_and_shown() {
    let mut harness = Harness::new();
    let root = tempfile::tempdir().unwrap();
    let checkpoint = Arc::new(yinz_bus::background_jobs::SessionCheckpointWriter::new(
        root.path().to_owned(),
    ));
    harness.screen.core.bus.senders.session_checkpoint = checkpoint.clone();
    let name = harness.screen.core.session_name.clone();
    let directory = root.path().join(&name);
    std::fs::create_dir_all(&directory).unwrap();
    let lock = std::fs::File::create(directory.join(".checkpoint.lock")).unwrap();
    lock.lock().unwrap();
    let write = std::thread::spawn({
        let checkpoint = checkpoint.clone();
        move || checkpoint.write(name, Default::default(), &Default::default())
    });
    while !checkpoint.progress().contains("Some") {
        std::thread::yield_now();
    }
    let target: SessionName = format!("rename-stuck-{}", uuid::Uuid::new_v4()).into();
    assert_rename_refused(&mut harness, &target, "try again later", &[(CLIENT, 1)]);
    drop(lock);
    write.join().unwrap().unwrap();
}

#[test]
fn plugin_dumps_use_the_attached_viewers_grid() {
    let mut harness = Harness::new();
    let os = FakeInputOutput::default();
    let files = os.fake_filesystem.clone();
    harness.screen.core.bus.os_input = Some(Box::new(os));
    new_tab(&mut harness.screen, 2, SECOND);
    let (to_server, server) = channels::unbounded();
    harness.screen.core.bus.senders.to_server = Some(SenderWithContext::new(to_server));
    let plugin = PluginId::new(7);
    let id = PaneId::Plugin(plugin);
    add_pane_to_tab(&mut harness.screen, SECOND, id, false);
    let tab = harness.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.handle_plugin_bytes(plugin, CLIENT, b"visible".to_vec())
        .unwrap();
    tab.focus_pane_with_id(id, false, false, CLIENT).unwrap();
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(id));
    for pane_id in [None, Some(id)] {
        for ansi in [false, true] {
            for full in [false, true] {
                files.lock().unwrap().clear();
                let result = request(&mut harness, |completion_tx| {
                    ScreenInstruction::DumpScreen(Box::new(yinz_bus::screen::DumpScreenRequest {
                        file: Some("dump.txt".into()),
                        client_id: UNREGISTERED,
                        full,
                        pane_id,
                        completion_tx,
                        cli_client_id: None,
                        ansi,
                    }))
                });
                assert!(result.error_message.is_none(), "{result:?}");
                let captured = files.lock().unwrap()["dump.txt"].clone();
                assert!(captured.contains("visible"));
                harness
                    .screen
                    .dump_screen(yinz_bus::screen::DumpScreenRequest {
                        file: None,
                        client_id: CLIENT,
                        full,
                        pane_id,
                        completion_tx: None,
                        cli_client_id: Some(UNREGISTERED),
                        ansi,
                    })
                    .unwrap();
                let output = server
                    .try_iter()
                    .find_map(|(event, _)| match event {
                        ServerInstruction::Log(lines, client, _) if client == UNREGISTERED => {
                            Some(lines)
                        },
                        _ => None,
                    })
                    .unwrap();
                assert_eq!(output, [captured]);
            }
        }
    }
}

fn assert_refused(result: ActionCompletionResult, reason: &str) {
    assert_eq!(result.exit_status, Some(1), "{reason}: {result:?}");
    assert!(
        result
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains(reason)),
        "{reason}: {result:?}"
    );
}

#[test]
fn rerun_needs_a_held_terminal() {
    let mut harness = Harness::new();
    for (id, reason) in [(99, "not found"), (1, "running")] {
        let result = request(&mut harness, |c| {
            ScreenInstruction::RerunCommandPane(TerminalId::new(id), c)
        });
        assert_refused(result, reason);
    }
}

#[test]
fn rerun_reports_the_held_agents_restart_error() {
    let mut harness = Harness::new();
    let id = TerminalId::new(1);
    let pane = PaneId::Terminal(id);
    let tab = harness.screen.core.tabs.get_mut(&FIRST).unwrap();
    let agent =
        serde_json::from_value(serde_json::json!({"kind": "codex", "state": "Busy"})).unwrap();
    tab.set_pane_agent(pane, Some(agent));
    let command = RunCommand {
        command: "codex".into(),
        args: vec!["--unknown".into(), "prompt".into()],
        ..Default::default()
    };
    tab.hold_pane(pane, Some(7), false, command);
    let result = request(&mut harness, |c| ScreenInstruction::RerunCommandPane(id, c));
    assert_refused(result, "--unknown");
    let terminal = harness.screen.core.tabs[&FIRST].get_terminal(pane).unwrap();
    assert!(terminal.is_held());
    assert_eq!(terminal.exit_status(), Some(7));
}

#[test]
fn targeted_scroll_reports_errors_replaying_queued_output() {
    let id = TerminalId::new(1);
    let pane = PaneId::Terminal(id);
    for motion in [
        ScrollMotion::Down,
        ScrollMotion::ToBottom,
        ScrollMotion::ToTop,
        ScrollMotion::PageDown,
        ScrollMotion::HalfPageDown,
    ] {
        let mut harness = Harness::new();
        let scroll = |completion| ScreenInstruction::Scroll {
            target: PaneTarget::Pane(pane),
            motion,
            completion,
        };
        let boundary = request(&mut harness, scroll);
        assert_eq!((boundary.exit_status, boundary.error_message), (None, None));

        // A search pauses output even without history. The queued cursor report needs a writer.
        let tab = harness.screen.core.tabs.get_mut(&FIRST).unwrap();
        tab.handle_pty_bytes(id, b"needle\r\n".to_vec()).unwrap();
        tab.update_search_term(b"needle".to_vec(), CLIENT);
        tab.handle_pty_bytes(id, b"\x1b[6n".to_vec()).unwrap();
        assert!(tab.terminal_output_paused(pane));
        tab.senders_mut().to_pty_writer = None;
        assert_refused(request(&mut harness, scroll), "pty writer");
    }
}

#[test]
fn targeted_plugin_scroll_reports_undelivered_input() {
    let mut harness = Harness::new();
    let pane = PaneId::Plugin(PluginId::new(7));
    let (tx, rx) = channels::unbounded();
    let tab = harness.screen.core.tabs.get_mut(&FIRST).unwrap();
    let original = tab
        .senders_mut()
        .to_plugin
        .replace(SenderWithContext::new(tx));
    add_pane_to_tab(&mut harness.screen, FIRST, pane, false);
    let tab = harness.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.senders_mut().to_plugin = original;
    drop(rx);
    for motion in [
        ScrollMotion::Up,
        ScrollMotion::Down,
        ScrollMotion::PageUp,
        ScrollMotion::PageDown,
        ScrollMotion::HalfPageUp,
        ScrollMotion::HalfPageDown,
    ] {
        let result = request(&mut harness, |completion| ScreenInstruction::Scroll {
            target: PaneTarget::Pane(pane),
            motion,
            completion,
        });
        assert_refused(result, "deliver input to plugin");
    }
}

#[test]
fn targeted_edit_scrollback_reports_plugin_and_editor_failures() {
    let mut harness = Harness::new();
    let plugin = PaneId::Plugin(PluginId::new(7));
    add_pane_to_tab(&mut harness.screen, FIRST, plugin, false);
    let tab = harness.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.senders_mut().to_pty = None;
    for ansi in [true, false] {
        for (pane, reason) in [
            (plugin, "plugin"),
            (PaneId::Terminal(TerminalId::new(1)), "pty sender"),
        ] {
            let result = request(&mut harness, |completion| {
                ScreenInstruction::EditScrollback {
                    target: PaneTarget::Pane(pane),
                    ansi,
                    completion,
                }
            });
            assert_refused(result, reason);
        }
    }
}

#[test]
fn targeted_rename_reports_a_failed_pane_tab_refresh() {
    use super::paneless_plugins::{mount_compact_tooltip, PLUGIN};
    let mut harness = Harness::new();
    mount_compact_tooltip(&mut harness, 0, 1);
    let tab = harness.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.senders_mut().to_plugin = None;
    let result = request(&mut harness, |completion| ScreenInstruction::RenamePane {
        target: PaneTarget::Pane(PaneId::Plugin(PLUGIN)),
        name: b"new name".to_vec(),
        completion,
    });
    assert_refused(result, "resize pane tab");
}

#[test]
fn stack_refusal_preserves_missing_pane_errors() {
    let mut harness = Harness::new();
    super::overlays::open_overlay_with(&mut harness.screen, 2, Default::default());
    let terminal = PaneId::Terminal(TerminalId::new(1));
    let overlay = PaneId::Terminal(TerminalId::new(2));
    for (panes, reason) in [
        (vec![overlay, terminal], "must be tiled"),
        (vec![PaneId::Terminal(TerminalId::new(99))], "not found"),
        (vec![], "at least two panes"),
    ] {
        let result = request(&mut harness, |c| {
            ScreenInstruction::StackPanes(panes, CLIENT, c)
        });
        assert_refused(result, reason);
    }
}

#[test]
fn stack_reports_insufficient_height_for_a_tiled_root() {
    let mut harness = Harness::new();
    let root = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    add_pane_to_tab(&mut harness.screen, FIRST, other, false);
    let tab = harness.screen.core.tabs.get_mut(&FIRST).unwrap();
    tab.resize_whole_tab(Size {
        cols: 100,
        rows: crate::tab::MIN_TERMINAL_HEIGHT + 1,
    })
    .unwrap();
    let result = request(&mut harness, |c| {
        ScreenInstruction::StackPanes(vec![root, other], CLIENT, c)
    });
    assert_refused(result, "No room for a stack");
}

#[test]
fn stack_rejects_a_repeated_root_before_embedding_it() {
    let mut harness = Harness::new();
    let root = PaneId::Terminal(TerminalId::new(2));
    add_pane_to_tab(&mut harness.screen, FIRST, root, true);
    let result = request(&mut harness, |c| {
        ScreenInstruction::StackPanes(vec![root, root], CLIENT, c)
    });
    assert_refused(result, "with itself");
    assert!(harness.screen.core.tabs[&FIRST].pane_id_is_floating(&root));
}

#[test]
fn stack_rejects_members_that_would_extract_the_root_before_moving_any_pane() {
    use super::pane_tab_layouts::{plugin_run, requested_slot, strip};
    use super::paneless_plugins::PLUGIN;
    let mut harness = Harness::new();
    let root = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    add_pane_to_tab(&mut harness.screen, FIRST, other, false);
    let tab = harness.screen.core.tabs.get_mut(&FIRST).unwrap();
    let (tx, loads) = channels::unbounded();
    tab.senders_mut().to_plugin = Some(SenderWithContext::new(tx));
    let info = tab.mount_pane_tabs(root, strip(0), 1, CLIENT).unwrap();
    let (slot, generation) = requested_slot(&loads, info.id);
    tab.pane_tab_loaded(info.id, 0, generation, Ok((PLUGIN, plugin_run(&slot))))
        .unwrap();
    tab.select_pane_tab(info.id, 1, CLIENT).unwrap();
    let hidden = PaneId::Plugin(PLUGIN);
    assert_eq!(tab.pane_owner_for_extraction(hidden), root);
    let tiles = tab.get_tiled_pane_ids();
    assert!(tiles.contains(&root) && tiles.contains(&other));
    let groups = harness.screen.core.current_pane_group.clone();
    groups
        .borrow_mut()
        .restore_client_group(CLIENT, tiles.clone());
    for (panes, reason) in [
        (vec![root, other, hidden], "with itself"),
        (vec![root, root], "with itself"),
        (vec![hidden, other], "must be tiled"),
    ] {
        let result = request(&mut harness, |c| {
            ScreenInstruction::StackPanes(panes, CLIENT, c)
        });
        assert_refused(result, reason);
        let tab = &harness.screen.core.tabs[&FIRST];
        assert_eq!(tab.get_tiled_pane_ids(), tiles);
        assert_eq!(tab.pane_tabs_info(info.id).unwrap().pane_id, root);
        assert_eq!(
            groups.borrow().get_client_pane_group(&CLIENT),
            HashSet::from([root, other])
        );
    }
}

#[test]
fn close_by_position_reports_failed_teardown() {
    let mut harness = Harness::new();
    harness.screen.core.bus.senders.to_server = None;
    let result = request(&mut harness, |completion| ScreenInstruction::CloseTab {
        tab: TabTarget::Position(yinz_types::internal_ids::TabPosition::new(0)),
        completion,
    });
    assert_refused(result, "server sender");
}

#[test]
fn toggle_by_tab_id_reports_failed_floating_pane_spawn_request() {
    let mut harness = Harness::new();
    let tab = harness.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.senders_mut().to_pty = None;
    let result = request(&mut harness, |completion| {
        ScreenInstruction::ToggleFloatingPanes {
            tab: TabTarget::Id(FIRST),
            default_shell: None,
            completion,
        }
    });
    assert_refused(result, "pty sender");
}
