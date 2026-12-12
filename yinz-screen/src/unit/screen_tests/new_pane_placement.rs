use super::*;
use yinz_test_support::Watched;
use yinz_types::internal_ids::TabId;

/// A plugin that has a pane is still the anchor: "near me" means beside it, and the fallback
/// must not quietly take over the case it was not written for.
#[test]
fn a_placement_near_a_pane_that_exists_resolves_to_that_pane() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));

    assert_eq!(
        screen.resolve_pane_placement(ClientTabIndexOrPaneId::PaneIdOrClient(
            PaneId::Terminal(crate::TerminalId::new(1)),
            crate::ClientId::new(1)
        )),
        ClientTabIndexOrPaneId::PaneId(PaneId::Terminal(crate::TerminalId::new(1))),
    );
}

/// The case the variant exists for: a plugin loaded while no client was attached has no pane
/// of its own, so there is nothing to be near.
#[test]
fn a_placement_near_a_pane_that_does_not_exist_falls_back_to_the_client() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));

    assert_eq!(
        screen.resolve_pane_placement(ClientTabIndexOrPaneId::PaneIdOrClient(
            PaneId::Plugin(crate::PluginId::new(999)),
            crate::ClientId::new(1)
        )),
        // NoFocus: the `PaneId` placement this stands in for does not steal focus either
        ClientTabIndexOrPaneId::ClientIdNoFocus(crate::ClientId::new(1)),
    );
}

/// Every other spelling is none of this resolution's business.
#[test]
fn other_placements_pass_through_untouched() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    new_tab(&mut screen, 1, TabId::new(0));

    for target in [
        ClientTabIndexOrPaneId::ClientId(crate::ClientId::new(1)),
        ClientTabIndexOrPaneId::ClientIdNoFocus(crate::ClientId::new(1)),
        ClientTabIndexOrPaneId::TabIndex(TabId::new(0)),
        ClientTabIndexOrPaneId::TabIndexNoFocus(TabId::new(0)),
        ClientTabIndexOrPaneId::PaneId(PaneId::Plugin(crate::PluginId::new(999))),
    ] {
        assert_eq!(screen.resolve_pane_placement(target), target);
    }
}

/// End to end, the failure the fallback exists to stop: the pty thread has already started the
/// process by the time the screen decides where it goes, so a placement with nowhere to land is
/// not an error the caller sees - it is `forget_unplaced_pane` closing the process behind its
/// back, one `log::error!` the only trace. With the fallback the pane is placed and lives.
#[test]
fn a_pane_opened_near_a_plugin_with_no_pane_is_placed_rather_than_closed() {
    let size = Size { cols: 80, rows: 10 };
    let mut mock_screen = MockScreen::new(size);
    let client_id = mock_screen.main_client_id;
    let pty_receiver = mock_screen.pty_receiver.take().unwrap();
    let server_receiver = mock_screen.server_receiver.take().unwrap();
    let screen_thread = mock_screen.run(Some(TiledPaneLayout::default()), vec![]);

    let received_pty_instructions = Watched::new(vec![]);
    let pty_thread = log_actions_in_thread!(
        received_pty_instructions,
        PtyInstruction::Exit,
        pty_receiver
    );
    let received_server_instructions = Watched::new(vec![]);
    let server_thread = log_actions_in_thread!(
        received_server_instructions,
        ServerInstruction::KillSession,
        server_receiver
    );

    // No tab holds `Plugin(999)`: this is a plugin whose own `AddPlugin` never landed.
    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
            pane_id: PaneId::Terminal(crate::TerminalId::new(9)),
            initial_pane_title: Some("spawned_by_a_headless_plugin".to_owned()),
            hold_for_command: None,
            invoked_with: None,
            new_pane_placement: NewPanePlacement::default(),
            start_suppressed: false,
            client_or_tab_index: ClientTabIndexOrPaneId::PaneIdOrClient(
                PaneId::Plugin(crate::PluginId::new(999)),
                client_id,
            ),
            completion_tx: None,
            set_blocking: false,
        })));

    // The pane's own title in a frame is the placement: a forgotten pane never renders.
    //
    // The wait has to come before the teardown, which sends `KillSession` straight to the server
    // channel and so races the render. Two things are done by hand rather than through
    // `wait_for_settled_render`: the bound is seconds rather than `default_timeout()`, because
    // that is 60s and nextest kills the process at 60s - a failing run would be an unexplained
    // timeout rather than a message - and the wait is caught so the threads are joined before it
    // is re-raised. One instruction produces this render; a correct run returns in milliseconds.
    let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        received_server_instructions.wait_until(
            "a render showing the pane the paneless plugin opened",
            std::time::Duration::from_secs(10),
            |events| {
                take_snapshots_and_cursor_coordinates_from_render_events(events.iter(), size)
                    .into_iter()
                    .find(|(_, snapshot)| snapshot.contains("spawned_by_a_headless_plugin"))
            },
        )
    }));

    mock_screen.teardown(vec![pty_thread, server_thread, screen_thread]);

    if let Err(panic) = rendered {
        std::panic::resume_unwind(panic);
    }

    let closed_by_pty: Vec<PaneId> = received_pty_instructions
        .lock()
        .iter()
        .filter_map(|instruction| match instruction {
            PtyInstruction::ClosePane(pane_id, _) => Some(*pane_id),
            _ => None,
        })
        .collect();
    assert!(
        closed_by_pty.is_empty(),
        "the pane was placed, not forgotten: {closed_by_pty:?}"
    );
}

fn startup_placement(stage: u8) {
    use crate::screen::thread_main::{replay_pending_pane_event, PendingEvents};
    use yinz_bus::pty_writer::PtyWriteInstruction;
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let client = ClientId::new(1);
    let tab = TabId::new(0);
    let pane = PaneId::Terminal(TerminalId::new(9));
    let mut pending = PendingEvents::default();
    let mut confirmations = HashMap::from([(TerminalId::new(9), 42)]);
    let (tx, placements) = yinz_runtime::channels::unbounded();
    screen.core.bus.senders.to_pty_writer =
        Some(yinz_runtime::channels::SenderWithContext::new(tx));
    if stage > 0 {
        screen
            .new_tab(tab, (vec![], vec![]), None, Some(client))
            .unwrap();
    }
    if stage == 2 {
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
    }
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    screen
        .place_new_pane(
            pane,
            Some("immediate CLI pane".into()),
            None,
            None,
            NewPanePlacement::default(),
            false,
            ClientTabIndexOrPaneId::ClientId(client),
            Some(crate::route::NotificationEnd::new(tx)),
            false,
            &mut pending,
        )
        .unwrap();
    if stage < 2 {
        screen
            .confirm_terminal_placements(&mut confirmations, &pending)
            .unwrap();
        assert_eq!(confirmations.len(), 1, "startup still needs a destination");
        assert!(placements.try_recv().is_err());
        assert!(
            matches!(
                rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ),
            "placement must wait for a live destination"
        );
        if stage == 0 {
            screen
                .new_tab(tab, (vec![], vec![]), None, Some(client))
                .unwrap();
        }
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
        for event in std::mem::take(&mut pending.waiting_for_tab) {
            replay_pending_pane_event(&mut screen, event, &mut pending).unwrap();
        }
    }
    screen
        .confirm_terminal_placements(&mut confirmations, &pending)
        .unwrap();
    assert!(confirmations.is_empty());
    let placement = placements.try_iter().find_map(|(event, _)| match event {
        PtyWriteInstruction::TerminalPlaced {
            terminal_id,
            generation: 42,
            placement: Some((size, placed_tab)),
        } => Some((terminal_id, size, placed_tab)),
        _ => None,
    });
    let (terminal_id, size, placed_tab) = placement.expect("successful startup placement");
    assert_eq!((terminal_id, placed_tab), (TerminalId::new(9), tab));
    assert!(size.is_positive());
    let reply = rx.try_recv().expect("completed placement");
    assert!(reply.error_message.is_none(), "{reply:?}");
    assert_eq!(reply.affected_pane_id, Some(pane));
    assert!(screen.core.tabs.get(&tab).unwrap().has_pane_with_pid(&pane));
}

#[test]
fn new_pane_before_initial_tab_waits_for_its_destination() {
    startup_placement(0);
}

#[test]
fn new_pane_during_initial_layout_survives_landing() {
    startup_placement(1);
}

#[test]
fn new_pane_after_initial_layout_completes_immediately() {
    startup_placement(2);
}

#[test]
fn deferred_startup_pane_is_closed_if_initial_destination_closes_or_fails() {
    use crate::screen::thread_main::{replay_pending_pane_event, PendingEvents};
    use yinz_types::agent::launch::LaunchReason;
    for (failed, managed) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
        let (tx, instructions) = yinz_runtime::channels::unbounded();
        screen.core.bus.senders.to_pty = Some(yinz_runtime::channels::SenderWithContext::new(tx));
        let client = ClientId::new(1);
        let tab = TabId::new(0);
        let pane = PaneId::Terminal(TerminalId::new(9));
        let mut pending = PendingEvents::default();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let mut completion = crate::route::NotificationEnd::new(tx);
        let gate = managed.then(|| {
            std::sync::Arc::new(yinz_bus::agent_launch::LaunchGate::new(
                "startup".into(),
                false,
            ))
        });
        completion.launch = gate.clone();
        screen
            .place_new_pane(
                pane,
                None,
                None,
                None,
                NewPanePlacement::default(),
                false,
                ClientTabIndexOrPaneId::ClientId(client),
                Some(completion),
                false,
                &mut pending,
            )
            .unwrap();
        pending.waiting_for_pane.insert(pane, vec![]);
        screen
            .new_tab(tab, (vec![], vec![]), None, Some(client))
            .unwrap();
        if failed {
            screen.recover_pending_tab(tab, None).unwrap();
        } else {
            screen.close_tab_by_id(tab).unwrap();
        }
        for event in std::mem::take(&mut pending.waiting_for_tab) {
            replay_pending_pane_event(&mut screen, event, &mut pending).unwrap();
        }
        assert!(rx
            .try_recv()
            .unwrap()
            .error_message
            .unwrap()
            .contains("destination tab no longer exists"));
        if let Some(gate) = gate {
            assert_eq!(
                gate.snapshot().revoked,
                Some(LaunchReason::DestinationClosed)
            );
            assert!(gate.snapshot().slot.is_none());
        }
        assert!(
            pending.waiting_for_tab.is_empty(),
            "closed destinations are not startup"
        );
        assert!(screen.tab_containing_pane(pane).is_none());
        assert!(!pending.waiting_for_pane.contains_key(&pane));
        assert!(instructions.try_iter().any(|(instruction, _)| matches!(instruction, PtyInstruction::ClosePane(id, _) if id == pane)), "rejected startup process must be closed");
    }
}

#[test]
fn cancelling_startup_before_any_layout_cannot_report_successful_placement() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let mut pending = crate::screen::thread_main::PendingEvents::default();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    screen
        .place_new_pane(
            PaneId::Terminal(TerminalId::new(9)),
            None,
            None,
            None,
            NewPanePlacement::default(),
            false,
            ClientTabIndexOrPaneId::ClientId(ClientId::new(1)),
            Some(crate::route::NotificationEnd::new(tx)),
            false,
            &mut pending,
        )
        .unwrap();
    drop(pending);
    assert!(
        rx.try_recv().unwrap().error_message.is_some(),
        "no live tab ever accepted the pane"
    );
}

#[test]
fn terminal_placement_rejects_destroyed_startup_panes_and_unqueued_missing_panes() {
    use crate::screen::thread_main::PendingEvents;
    use yinz_bus::pty_writer::PtyWriteInstruction;

    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let mut pending = PendingEvents::default();
    let queued = TerminalId::new(9);
    screen
        .place_new_pane(
            PaneId::Terminal(queued),
            None,
            None,
            None,
            NewPanePlacement::default(),
            false,
            ClientTabIndexOrPaneId::ClientId(ClientId::new(1)),
            None,
            false,
            &mut pending,
        )
        .unwrap();
    screen.core.destroyed_panes.insert(PaneId::Terminal(queued));
    let missing = TerminalId::new(10);
    let (tx, placements) = yinz_runtime::channels::unbounded();
    screen.core.bus.senders.to_pty_writer =
        Some(yinz_runtime::channels::SenderWithContext::new(tx));
    let mut confirmations = HashMap::from([(queued, 42), (missing, 43)]);
    screen
        .confirm_terminal_placements(&mut confirmations, &pending)
        .unwrap();
    assert!(confirmations.is_empty());
    let rejected: std::collections::HashSet<_> = placements
        .try_iter()
        .map(|(event, _)| match event {
            PtyWriteInstruction::TerminalPlaced {
                terminal_id,
                placement: None,
                ..
            } => terminal_id,
            event => panic!("expected rejection, got {event:?}"),
        })
        .collect();
    assert_eq!(rejected, [queued, missing].into_iter().collect());
}

#[test]
fn settled_query_and_pending_placement_have_distinct_writer_traffic() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use PtyWriteInstruction::*;
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
    let (writer, traffic) = channels::unbounded();
    let writer = SenderWithContext::new(writer);
    screen.core.bus.senders.to_pty_writer = Some(writer.clone());
    let (tx, fifo) = channels::unbounded();
    let tx = SenderWithContext::new(tx);
    let mut state = EventLoopState::default();
    let terminal = TerminalId::new(1);
    let pane = PaneId::Terminal(terminal);
    new_tab(&mut screen, 1, TabId::new(0));

    // The second FIFO response fences the preceding instruction's complete epilogue.
    // The fence is itself a settled read: exercise it alone before using it to delimit queries.
    let turn = |screen: &mut Screen, state: &mut EventLoopState, query: bool| {
        let (list_tx, list_rx) = crossbeam::channel::bounded(1);
        let (info_tx, info_rx) = crossbeam::channel::bounded(1);
        if query {
            tx.send(ScreenInstruction::ListNotifications {
                response_channel: list_tx,
            })
            .unwrap();
        }
        tx.send(ScreenInstruction::GetPaneInfo {
            pane_id: pane,
            response_channel: info_tx,
        })
        .unwrap();
        for _ in 0..if query { 2 } else { 1 } {
            let (event, _) = fifo.recv().unwrap();
            assert!(process_instruction(screen, state, event)
                .unwrap()
                .is_continue());
        }
        if query {
            list_rx.try_recv().unwrap();
        }
        assert!(info_rx.try_recv().unwrap().is_some());
        writer
            .send(Write(b"query fence".to_vec(), terminal, None))
            .unwrap();
        let mut events = Vec::new();
        loop {
            let (event, _) = traffic
                .try_recv()
                .expect("writer must see the synchronously enqueued fence");
            if matches!(&event, Write(bytes, _, _) if bytes == b"query fence") {
                break events;
            }
            events.push(event);
        }
    };
    let _setup = turn(&mut screen, &mut state, false);
    assert!(turn(&mut screen, &mut state, false).is_empty());
    assert!(turn(&mut screen, &mut state, true).is_empty());
    state.terminal_placements.insert(terminal, 101);
    let messages = turn(&mut screen, &mut state, true);
    assert!(
        matches!(messages.as_slice(), [StartCachingResizes, TerminalPlaced {terminal_id, generation: 101, placement: Some((size, tab))}, ApplyCachedResizes] if *terminal_id == terminal && size.is_positive() && *tab == TabId::new(0)),
        "{messages:?}"
    );
    assert!(turn(&mut screen, &mut state, true).is_empty());
}
