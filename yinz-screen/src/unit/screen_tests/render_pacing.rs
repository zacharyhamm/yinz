use super::*;

const CLIENT: ClientId = ClientId::new(1);
const OTHER_CLIENT: ClientId = ClientId::new(2);
const SIZE: Size = Size {
    cols: 121,
    rows: 20,
};

struct PacedScreen {
    screen: Screen,
    to_server: ServerReceiver,
    to_background_jobs: Receiver<(BackgroundJob, ErrorContext)>,
    backlog: RenderBacklogs,
    ready: RenderReadyCallbacks,
    to_screen: Receiver<(ScreenInstruction, ErrorContext)>,
    client_messages: CapturedClientMessages,
}

fn screen_with_backlog() -> PacedScreen {
    let (mut screen, _held, to_server) =
        create_new_screen_with_capture(SIZE, true, true, true, false);
    let fake_os_input = FakeInputOutput::default();
    let backlog = fake_os_input.render_backlog.clone();
    let ready = fake_os_input.render_ready.clone();
    let client_messages = fake_os_input.server_to_client_messages.clone();
    screen.core.bus.os_input = Some(Box::new(fake_os_input));
    let (to_background_jobs, background_jobs_receiver) = channels::unbounded();
    screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(to_background_jobs));
    let (to_screen, screen_receiver) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(to_screen));
    new_tab(&mut screen, 1, TabId::new(0));
    PacedScreen {
        screen,
        to_server,
        to_background_jobs: background_jobs_receiver,
        backlog,
        ready,
        to_screen: screen_receiver,
        client_messages,
    }
}

fn backlog(queued_renders: usize) -> RenderBacklog {
    RenderBacklog { queued_renders }
}

fn behind() -> RenderBacklog {
    backlog(1)
}

fn rendered_bytes(receiver: &ServerReceiver) -> String {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::Render(Some(output)) => output.get(&CLIENT).cloned(),
            _ => None,
        })
        .collect()
}

fn render_retries_requested(receiver: &Receiver<(BackgroundJob, ErrorContext)>) -> usize {
    receiver
        .try_iter()
        .filter(|(job, _)| matches!(job, BackgroundJob::RenderToClients))
        .count()
}

/// What `thread_main` does with each debounced `RenderToClients`.
fn paced_render(screen: &mut Screen) {
    screen.render_to_clients().unwrap();
}

#[test]
fn a_client_with_a_queued_frame_holds_back_rendering() {
    let mut paced = screen_with_backlog();
    assert!(paced.screen.deferred_tabs().is_empty());

    // Writing the only frame it has is keeping up.
    *paced.backlog.lock().unwrap() = vec![(CLIENT, backlog(0))];
    assert!(paced.screen.deferred_tabs().is_empty());

    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
    assert!(!paced.screen.deferred_tabs().is_empty());
}

#[test]
fn single_ready_client_clears_stale_deferrals() {
    let mut paced = screen_with_backlog();
    assert!(paced.screen.deferred_tabs().is_empty());
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
    assert_eq!(
        paced.screen.deferred_tabs(),
        &[TabId::new(0)].into_iter().collect()
    );
    assert!(paced.ready.lock().unwrap().contains_key(&CLIENT));

    // A removed subscriber or tab can leave deferral state until the next pass.
    paced.screen.core.deferred_subscriber_renders = true;
    paced
        .screen
        .core
        .deferred_render_tabs
        .insert(TabId::new(99));
    paced.backlog.lock().unwrap().clear();
    assert!(paced.screen.deferred_tabs().is_empty());
    assert!(paced.screen.core.deferred_render_tabs.is_empty());
    assert!(!paced.screen.core.deferred_subscriber_renders);
}

#[test]
fn deferred_panes_deliver_bells_and_directory_updates_once_after_resuming() {
    for visual_bell in [false, true] {
        let mut paced = screen_with_backlog();
        paced.screen.core.visual_bell = visual_bell;
        paced_render(&mut paced.screen);
        let _ = rendered_bytes(&paced.to_server);
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
        let osc7 = "\x1b]7;file://host/deferred\x1b\\";
        paced
            .screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(1),
                format!("pending-content\x07{osc7}").into_bytes(),
            )
            .unwrap();

        let previous_osc7 = paced.screen.core.last_forwarded_osc7.clone();
        for _ in 0..2 {
            paced_render(&mut paced.screen);
            assert!(!paced.screen.core.deferred_render_tabs.is_empty());
            assert!(rendered_by_client(&paced.to_server).is_empty());
            assert_eq!(paced.screen.core.last_forwarded_osc7, previous_osc7);
            let tab = paced.screen.core.tabs.get(&TabId::new(0)).unwrap();
            assert!(tab
                .get_active_pane(CLIENT)
                .unwrap()
                .terminal()
                .unwrap()
                .has_bell());
        }

        paced.backlog.lock().unwrap().clear();
        let ready = paced.ready.lock().unwrap().remove(&CLIENT).unwrap();
        ready();
        assert!(paced.to_screen.try_iter().any(|(instruction, _)| {
            matches!(instruction, ScreenInstruction::RenderWriterReady)
        }));
        paced.screen.resume_deferred_render();
        paced_render(&mut paced.screen);
        let bytes = rendered_bytes(&paced.to_server);
        assert!(bytes.contains("pending-content"), "{bytes:?}");
        assert_eq!(bytes.matches('\x07').count(), 1, "{bytes:?}");
        assert_eq!(bytes.matches(osc7).count(), 1, "{bytes:?}");
        assert_eq!(
            paced.screen.core.last_forwarded_osc7[&CLIENT].as_deref(),
            Some("file://host/deferred")
        );
        paced_render(&mut paced.screen);
        let bytes = rendered_bytes(&paced.to_server);
        assert!(!bytes.contains('\x07'), "{bytes:?}");
        assert!(!bytes.contains(osc7), "{bytes:?}");
    }
}

#[test]
fn deferred_clients_do_not_receive_another_tabs_bell_or_directory_updates() {
    for visual_bell in [false, true] {
        let mut paced = screen_with_backlog();
        paced.screen.core.visual_bell = visual_bell;
        paced.screen.add_client(OTHER_CLIENT).unwrap();
        new_tab(&mut paced.screen, 2, TabId::new(1));
        assert_eq!(paced.screen.core.active_tab_ids[&CLIENT], TabId::new(1));
        assert_eq!(
            paced.screen.core.active_tab_ids[&OTHER_CLIENT],
            TabId::new(0)
        );
        paced_render(&mut paced.screen);
        let _ = rendered_by_client(&paced.to_server);
        *paced.backlog.lock().unwrap() = vec![(OTHER_CLIENT, behind())];
        let previous_osc7 = paced
            .screen
            .core
            .last_forwarded_osc7
            .get(&OTHER_CLIENT)
            .cloned();
        for (tab_id, terminal, text) in [(0, 1, "blocked"), (1, 2, "ready")] {
            paced
                .screen
                .core
                .tabs
                .get_mut(&TabId::new(tab_id))
                .unwrap()
                .handle_pty_bytes(
                    TerminalId::new(terminal),
                    format!("{text}\x07\x1b]7;file://host/{text}\x1b\\").into_bytes(),
                )
                .unwrap();
        }
        paced_render(&mut paced.screen);
        let frames = rendered_by_client(&paced.to_server);
        assert!(!frames.contains_key(&OTHER_CLIENT), "{frames:?}");
        assert!(frames[&CLIENT].contains('\x07'), "{frames:?}");
        assert!(frames[&CLIENT].contains("\x1b]7;file://host/ready\x1b\\"));
        assert_eq!(
            paced.screen.core.last_forwarded_osc7.get(&OTHER_CLIENT),
            previous_osc7.as_ref()
        );
        paced.backlog.lock().unwrap().clear();
        paced_render(&mut paced.screen);
        let frames = rendered_by_client(&paced.to_server);
        assert!(frames[&OTHER_CLIENT].contains('\x07'), "{frames:?}");
        assert!(frames[&OTHER_CLIENT].contains("\x1b]7;file://host/blocked\x1b\\"));
    }
}

#[test]
fn queued_frames_hold_back_pending_updates_until_the_writer_is_ready() {
    for kind in ["clients", "watchers", "subscribers"] {
        let mut paced = screen_with_backlog();
        let recipient = match kind {
            "watchers" => {
                paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
                paced.screen.remove_client(CLIENT).unwrap();
                OTHER_CLIENT
            },
            "subscribers" => {
                paced.screen.subscribe_to_pane_renders(
                    OTHER_CLIENT,
                    vec![PaneId::Terminal(TerminalId::new(1))],
                    None,
                    false,
                );
                OTHER_CLIENT
            },
            _ => CLIENT,
        };
        paced_render(&mut paced.screen);
        let _ = rendered_by_client(&paced.to_server);
        paced.client_messages.lock().unwrap().clear();
        for row in 1..=3 {
            *paced.backlog.lock().unwrap() = vec![(CLIENT, backlog(1)), (recipient, backlog(1))];
            paced
                .screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .handle_pty_bytes(
                    TerminalId::new(1),
                    format!("\x1b[{row};1Hpending-{row}").into_bytes(),
                )
                .unwrap();
            paced.screen.render().unwrap();
            let _ = render_retries_requested(&paced.to_background_jobs);
            for _ in 0..2 {
                paced_render(&mut paced.screen);
                assert!(
                    rendered_by_client(&paced.to_server).is_empty(),
                    "{kind}: {row}"
                );
                assert!(
                    paced.client_messages.lock().unwrap().is_empty(),
                    "{kind}: {row}"
                );
                assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);
                assert!(
                    paced.ready.lock().unwrap().contains_key(&recipient),
                    "{kind}"
                );
            }
        }
        paced.backlog.lock().unwrap().clear();
        paced.ready.lock().unwrap().remove(&recipient).unwrap()();
        assert!(paced
            .to_screen
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, ScreenInstruction::RenderWriterReady)));
        paced.screen.resume_deferred_render();
        assert_eq!(render_retries_requested(&paced.to_background_jobs), 1);
        paced_render(&mut paced.screen);
        let contents = if kind == "subscribers" {
            paced.client_messages.lock().unwrap()[&recipient]
                .iter()
                .filter_map(|message| match message {
                    ServerToClientMsg::PaneRenderUpdate { viewport, .. } => {
                        Some(viewport.join("\n"))
                    },
                    _ => None,
                })
                .collect::<String>()
        } else {
            rendered_by_client(&paced.to_server)
                .remove(&recipient)
                .unwrap()
        };
        for row in 1..=3 {
            assert!(
                contents.contains(&format!("pending-{row}")),
                "{kind}: {contents:?}"
            );
        }
    }
}

#[test]
fn queued_frames_do_not_bypass_other_blocked_recipients() {
    let slow = ClientId::new(3);
    for kind in ["clients", "watchers", "subscribers"] {
        let mut paced = screen_with_backlog();
        match kind {
            "clients" => {
                paced.screen.add_client(slow).unwrap();
                paced.screen.add_client(OTHER_CLIENT).unwrap();
                paced.screen.remove_client(CLIENT).unwrap();
            },
            "watchers" => {
                paced.screen.add_watcher_client(slow).unwrap();
                paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
                paced.screen.remove_client(CLIENT).unwrap();
            },
            _ => {
                for client in [slow, OTHER_CLIENT] {
                    paced.screen.subscribe_to_pane_renders(
                        client,
                        vec![PaneId::Terminal(TerminalId::new(1))],
                        None,
                        false,
                    );
                }
            },
        }
        paced_render(&mut paced.screen);
        paced.to_server.try_iter().for_each(drop);
        paced.client_messages.lock().unwrap().clear();
        *paced.backlog.lock().unwrap() = vec![
            (CLIENT, behind()),
            (slow, backlog(1)),
            (OTHER_CLIENT, backlog(1)),
        ];
        paced
            .screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), b"pending-healthy-writer".to_vec())
            .unwrap();
        paced.screen.render().unwrap();
        paced_render(&mut paced.screen);
        assert!(paced.client_messages.lock().unwrap().is_empty(), "{kind}");
        assert!(
            !paced.to_server.try_iter().any(|(instruction, _)| {
                matches!(instruction, ServerInstruction::Render(Some(output))
                if output.values().any(|bytes| bytes.contains("pending-healthy-writer")))
            }),
            "{kind}"
        );
        assert!(paced.ready.lock().unwrap().contains_key(&slow), "{kind}");
        assert!(
            paced.ready.lock().unwrap().contains_key(&OTHER_CLIENT),
            "{kind}"
        );

        paced
            .backlog
            .lock()
            .unwrap()
            .retain(|(id, _)| *id != OTHER_CLIENT);
        paced.ready.lock().unwrap().remove(&OTHER_CLIENT).unwrap()();
        assert!(paced
            .to_screen
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, ScreenInstruction::RenderWriterReady)));
        paced_render(&mut paced.screen);
        if kind == "subscribers" {
            assert!(paced.client_messages.lock().unwrap()[&OTHER_CLIENT]
                .iter()
                .any(|message| {
                    matches!(message, ServerToClientMsg::PaneRenderUpdate { viewport, .. }
                    if viewport.iter().any(|line| line.contains("pending-healthy-writer")))
                }));
        } else {
            assert!(paced.to_server.try_iter().any(|(instruction, _)| {
                matches!(instruction, ServerInstruction::Render(Some(output))
                    if output.get(&OTHER_CLIENT).is_some_and(|bytes| bytes.contains("pending-healthy-writer")))
            }), "{kind}");
        }
    }
}

#[test]
fn ready_recipients_do_not_prevent_arming_blocked_recipients() {
    let mut paced = screen_with_backlog();
    for id in 2..10 {
        let client = ClientId::new(id);
        paced.screen.add_watcher_client(client).unwrap();
        paced.backlog.lock().unwrap().push((client, behind()));
    }
    assert!(paced.screen.deferred_tabs().is_empty());
    for id in 2..10 {
        assert!(paced.ready.lock().unwrap().contains_key(&ClientId::new(id)));
    }
}

#[test]
fn watcher_pacing_uses_the_departed_clients_last_tab() {
    let mut paced = screen_with_backlog();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.remove_client(CLIENT).unwrap();
    *paced.backlog.lock().unwrap() = vec![(OTHER_CLIENT, behind())];
    assert_eq!(
        paced.screen.deferred_tabs(),
        &[TabId::new(1)].into_iter().collect()
    );
    paced.screen.close_tab_by_id(TabId::new(1)).unwrap();
    assert_eq!(
        paced.screen.deferred_tabs(),
        &[TabId::new(0)].into_iter().collect()
    );
    paced.screen.remove_watcher_client(OTHER_CLIENT);
    assert!(paced.screen.deferred_tabs().is_empty());
}

#[test]
fn one_slow_client_does_not_hold_back_the_others() {
    let mut paced = screen_with_backlog();
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    // Attaching asks for a frame of its own.
    let _ = render_retries_requested(&paced.to_background_jobs);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
    assert!(paced.screen.deferred_tabs().is_empty());
    assert!(paced.screen.deferred_tabs().is_empty());
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);

    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, behind())];
    assert!(!paced.screen.deferred_tabs().is_empty());
}

#[test]
fn a_slow_regular_client_does_not_hold_back_a_healthy_watcher() {
    let mut paced = screen_with_backlog();
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_followed_client(CLIENT).unwrap();
    paced.screen.render_to_clients().unwrap();
    let _ = rendered_bytes(&paced.to_server);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];

    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"watcher-still-updates".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let watcher_frame: String = paced
        .to_server
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::Render(Some(output)) => output.get(&OTHER_CLIENT).cloned(),
            _ => None,
        })
        .collect();
    assert!(
        watcher_frame.contains("watcher-still-updates"),
        "{watcher_frame:?}"
    );

    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, behind())];
    assert!(!paced.screen.deferred_tabs().is_empty());
}

#[test]
fn hover_only_changes_wake_a_healthy_watcher() {
    let mut paced = screen_with_backlog();
    let hovered_pane = PaneId::Terminal(TerminalId::new(1));
    add_pane_to_tab(
        &mut paced.screen,
        TabId::new(0),
        PaneId::Terminal(TerminalId::new(2)),
        false,
    );
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .set_pane_frames(PaneFrameStyle::Full);
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
    paced.screen.set_followed_client(CLIENT).unwrap();
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"unchanged-hover-content".to_vec())
        .unwrap();
    paced.screen.render_to_clients().unwrap();
    let _ = rendered_bytes(&paced.to_server);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];

    let pane = paced.screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(hovered_pane)
        .unwrap();
    let position = Position::new(pane.y() as i32 + 2, pane.x() as u16 + 2);
    // Enter the unfocused pane, then leave the tab. Both only change frame state.
    for position in [position, Position::new(-1, 0)] {
        paced
            .screen
            .handle_mouse_event(MouseEvent::new_buttonless_motion(position), CLIENT);
        paced_render(&mut paced.screen);
        // Rendering is synchronous, so this channel contains the complete frame.
        let frame: String = paced
            .to_server
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::Render(Some(output)) => output.get(&OTHER_CLIENT).cloned(),
                _ => None,
            })
            .collect();
        assert!(!frame.is_empty());
        assert!(!frame.contains("unchanged-hover-content"), "{frame:?}");
        assert!(!paced.screen.core.watcher_clients[&OTHER_CLIENT].should_force_render());
        paced
            .screen
            .handle_mouse_event(MouseEvent::new_buttonless_motion(position), CLIENT);
    }
}

#[test]
fn watchers_receive_only_the_lines_that_changed() {
    let mut paced = screen_with_backlog();
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
    paced.screen.set_followed_client(CLIENT).unwrap();
    fn write(paced: &mut PacedScreen, bytes: &[u8]) {
        paced
            .screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), bytes.to_vec())
            .unwrap();
        paced_render(&mut paced.screen);
    }
    write(&mut paced, b"unchanged-first-line\r\n");
    let _ = rendered_bytes(&paced.to_server);

    write(&mut paced, b"\x1b]2;watched command\x07newly-written-line");
    let frames: Vec<_> = paced
        .to_server
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::Render(Some(output)) => Some(output),
            _ => None,
        })
        .collect();
    for client in [CLIENT, OTHER_CLIENT] {
        let frame: String = frames
            .iter()
            .filter_map(|frame| frame.get(&client).cloned())
            .collect();
        assert!(
            frame.contains("newly-written-line"),
            "{client:?}: {frame:?}"
        );
        assert!(
            frame.matches("watched command\x07").count() == 1,
            "{client:?}: {frame:?}"
        );
        assert!(
            !frame.contains("unchanged-first-line"),
            "{client:?}: {frame:?}"
        );
    }
}

#[test]
fn watcher_only_sessions_pace_until_the_watcher_drains_or_detaches() {
    let mut paced = screen_with_backlog();
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.remove_client(CLIENT).unwrap();
    *paced.backlog.lock().unwrap() = vec![(OTHER_CLIENT, behind())];
    assert!(!paced.screen.deferred_tabs().is_empty());

    *paced.backlog.lock().unwrap() = vec![(OTHER_CLIENT, backlog(0))];
    assert!(paced.screen.deferred_tabs().is_empty());
    *paced.backlog.lock().unwrap() = vec![(OTHER_CLIENT, behind())];
    paced.screen.remove_watcher_client(OTHER_CLIENT);
    assert!(paced.screen.deferred_tabs().is_empty());
}

#[test]
fn a_slow_terminal_does_not_hold_back_a_pane_subscriber() {
    let mut paced = screen_with_backlog();
    paced.screen.subscribe_to_pane_renders(
        OTHER_CLIENT,
        vec![PaneId::Terminal(TerminalId::new(1))],
        None,
        false,
    );
    paced.screen.render_to_clients().unwrap();
    let _ = rendered_bytes(&paced.to_server);
    paced.client_messages.lock().unwrap().clear();
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"subscriber-still-updates".to_vec())
        .unwrap();

    paced.screen.render().unwrap();
    let _ = render_retries_requested(&paced.to_background_jobs);

    paced_render(&mut paced.screen);
    assert_eq!(
        rendered_bytes(&paced.to_server),
        "",
        "snapshots must not enqueue a full terminal frame"
    );
    let messages = paced.client_messages.lock().unwrap();
    assert!(
        messages.get(&OTHER_CLIENT).is_some_and(|messages| {
            messages.iter().any(|message| {
        matches!(message, ServerToClientMsg::PaneRenderUpdate { viewport, is_initial: false, .. }
            if viewport.iter().any(|line| line.contains("subscriber-still-updates")))
    })
        }),
        "{messages:?}"
    );
    drop(messages);
    paced.backlog.lock().unwrap().clear();
    paced_render(&mut paced.screen);
    assert!(
        rendered_bytes(&paced.to_server).contains("subscriber-still-updates"),
        "snapshot delivery must preserve the terminal's pending dirty state"
    );
}

#[test]
fn slow_terminal_and_subscriber_defer_until_the_subscriber_drains() {
    let mut paced = screen_with_backlog();
    paced.screen.subscribe_to_pane_renders(
        OTHER_CLIENT,
        vec![PaneId::Terminal(TerminalId::new(1))],
        None,
        false,
    );
    paced.screen.render_to_clients().unwrap();
    paced.client_messages.lock().unwrap().clear();
    let _ = rendered_bytes(&paced.to_server);
    let _ = render_retries_requested(&paced.to_background_jobs);
    // The subscriber's backlog is a coalesced PaneRenderUpdate, not a Render.
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, behind())];
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"deferred-subscriber-update".to_vec())
        .unwrap();

    paced.screen.render().unwrap();
    let _ = render_retries_requested(&paced.to_background_jobs);

    paced_render(&mut paced.screen);
    assert!(paced.client_messages.lock().unwrap().is_empty());
    assert_eq!(rendered_bytes(&paced.to_server), "");
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);

    // The attached terminal is still slow, but the subscriber is ready again.
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
    paced_render(&mut paced.screen);
    let messages = paced.client_messages.lock().unwrap();
    let subscriber_messages = messages.get(&OTHER_CLIENT).expect("subscriber update");
    assert!(subscriber_messages.iter().any(|message| {
        matches!(message, ServerToClientMsg::PaneRenderUpdate { viewport, is_initial: false, .. }
            if viewport.iter().any(|line| line.contains("deferred-subscriber-update")))
    }), "{subscriber_messages:?}");
    assert_eq!(rendered_bytes(&paced.to_server), "");
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);
}

#[test]
fn deferred_subscriber_snapshots_wait_for_new_render_requests() {
    let pane = PaneId::Terminal(TerminalId::new(1));
    for ansi in [false, true] {
        let mut paced = screen_with_backlog();
        paced
            .screen
            .subscribe_to_pane_renders(OTHER_CLIENT, vec![pane], None, ansi);
        paced.screen.render_to_clients().unwrap();
        paced.client_messages.lock().unwrap().clear();
        let _ = rendered_bytes(&paced.to_server);
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
        paced
            .screen
            .handle_pty_bytes(
                TerminalId::new(1),
                b"first-subscriber-update".to_vec(),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        paced_render(&mut paced.screen);
        assert!(!paced.client_messages.lock().unwrap().is_empty());
        paced.client_messages.lock().unwrap().clear();

        // Forget the comparison cache: another snapshot query would now send an update even
        // with unchanged pane contents, exposing work that an equality check normally hides.
        paced
            .screen
            .core
            .pane_render_subscribers
            .get_mut(&OTHER_CLIENT)
            .unwrap()
            .previous_viewports
            .clear();
        for _ in 0..3 {
            paced_render(&mut paced.screen);
        }
        assert!(paced.client_messages.lock().unwrap().is_empty());
        paced.screen.render().unwrap();
        paced_render(&mut paced.screen);
        assert!(!paced.client_messages.lock().unwrap().is_empty());
        paced.client_messages.lock().unwrap().clear();

        // PTY events schedule directly, bypassing Screen::render(). They must invalidate too.
        paced
            .screen
            .handle_pty_bytes(
                TerminalId::new(1),
                b"\r\nnext-subscriber-update".to_vec(),
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        paced_render(&mut paced.screen);
        let messages = paced.client_messages.lock().unwrap();
        assert!(messages[&OTHER_CLIENT]
            .iter()
            .any(|message| matches!(message,
            ServerToClientMsg::PaneRenderUpdate { viewport, is_initial: false, .. }
                if viewport.iter().any(|line| line.contains("next-subscriber-update")))));
        drop(messages);
        assert_eq!(rendered_bytes(&paced.to_server), "");
        paced.backlog.lock().unwrap().clear();
        paced_render(&mut paced.screen);
        let frame = rendered_bytes(&paced.to_server);
        assert!(frame.contains("first-subscriber-update"), "{frame:?}");
        assert!(frame.contains("next-subscriber-update"), "{frame:?}");
    }
}

#[test]
fn an_idle_subscribed_pane_does_not_bypass_a_slow_terminals_backlog() {
    let mut paced = screen_with_backlog();
    paced.screen.subscribe_to_pane_renders(
        OTHER_CLIENT,
        vec![PaneId::Terminal(TerminalId::new(1))],
        None,
        false,
    );
    new_tab(&mut paced.screen, 2, TabId::new(1));
    paced.screen.render_to_clients().unwrap();
    paced.client_messages.lock().unwrap().clear();
    let _ = rendered_bytes(&paced.to_server);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(2), b"only-the-slow-tab-changed".to_vec())
        .unwrap();

    paced_render(&mut paced.screen);
    assert_eq!(rendered_bytes(&paced.to_server), "");
    assert!(paced.client_messages.lock().unwrap().is_empty());
    paced.backlog.lock().unwrap().clear();
    paced_render(&mut paced.screen);
    assert!(rendered_bytes(&paced.to_server).contains("only-the-slow-tab-changed"));
}

#[test]
fn deferred_plugin_snapshots_use_the_same_client_across_tabs() {
    let subscriber = ClientId::new(3);
    for ansi in [false, true] {
        let mut paced = screen_with_backlog();
        paced.screen.add_client(OTHER_CLIENT).unwrap();
        new_tab(&mut paced.screen, 2, TabId::new(1));
        let panes = [
            (TabId::new(0), crate::PluginId::new(20), OTHER_CLIENT),
            (TabId::new(1), crate::PluginId::new(21), CLIENT),
        ];
        let (plugin_sender, _plugin_receiver) = channels::unbounded();
        let plugin_sender = SenderWithContext::new(plugin_sender);
        for (tab, plugin, client) in panes {
            assert!(paced.screen.core.tabs[&tab].has_connected_client(&client));
            paced
                .screen
                .core
                .tabs
                .get_mut(&tab)
                .unwrap()
                .senders_mut()
                .to_plugin = Some(plugin_sender.clone());
            paced
                .screen
                .core
                .tabs
                .get_mut(&tab)
                .unwrap()
                .new_pane(
                    PaneId::Plugin(plugin),
                    None,
                    None,
                    false,
                    false,
                    NewPanePlacement::default(),
                    Some(client),
                    None,
                )
                .unwrap();
            paced
                .screen
                .core
                .tabs
                .get_mut(&tab)
                .unwrap()
                .handle_plugin_bytes(plugin, CLIENT, b"initial-plugin-content".to_vec())
                .unwrap();
        }
        paced.screen.subscribe_to_pane_renders(
            subscriber,
            panes
                .iter()
                .map(|(_, plugin, _)| PaneId::Plugin(*plugin))
                .collect(),
            None,
            ansi,
        );
        let messages = paced.client_messages.lock().unwrap();
        let initial = &messages[&subscriber];
        assert_eq!(initial.len(), 2);
        assert!(initial.iter().all(|message| matches!(message,
            ServerToClientMsg::PaneRenderUpdate { viewport, is_initial: true, .. }
            if viewport.iter().any(|line| line.contains("initial-plugin-content")))));
        drop(messages);
        paced.client_messages.lock().unwrap().clear();
        let _ = rendered_bytes(&paced.to_server);
        for (tab, plugin, _) in panes {
            paced
                .screen
                .core
                .tabs
                .get_mut(&tab)
                .unwrap()
                .handle_plugin_bytes(plugin, CLIENT, b"updated-plugin-content".to_vec())
                .unwrap();
        }
        paced.screen.render().unwrap();
        *paced.backlog.lock().unwrap() = vec![
            (CLIENT, behind()),
            (OTHER_CLIENT, behind()),
            (subscriber, backlog(0)),
        ];
        paced_render(&mut paced.screen);
        assert_eq!(rendered_bytes(&paced.to_server), "");
        let messages = paced.client_messages.lock().unwrap();
        let updates = &messages[&subscriber];
        assert_eq!(updates.len(), 2);
        assert!(updates.iter().all(|message| matches!(message,
            ServerToClientMsg::PaneRenderUpdate { viewport, is_initial: false, .. }
            if viewport.iter().any(|line| line.contains("updated-plugin-content")))));
    }
}

#[test]
fn an_idle_watched_tab_does_not_bypass_a_slow_terminals_backlog() {
    let mut paced = screen_with_backlog();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    // Production also registers watcher clients with the screen. They must not
    // enter the regular-client readiness check through that second membership.
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    // Watchers can retain a departed followed client; without its active-tab entry
    // the renderer uses tab zero, while the attached terminal is on tab one.
    paced.screen.set_followed_client(ClientId::new(99)).unwrap();
    paced.screen.render_to_clients().unwrap();
    let _ = rendered_bytes(&paced.to_server);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(2), b"unwatched-change".to_vec())
        .unwrap();

    paced_render(&mut paced.screen);
    assert!(paced
        .to_server
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, ServerInstruction::Render(_))));

    // A change to the followed tab must still wake the healthy watcher.
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"watched-change".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let frames: String = paced
        .to_server
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::Render(Some(output)) => output.get(&OTHER_CLIENT).cloned(),
            _ => None,
        })
        .collect();
    assert!(frames.contains("watched-change"), "{frames:?}");
}

#[test]
fn caption_changes_wake_a_watcher_and_idle_frames_resume_pacing() {
    for pane_id in [
        PaneId::Terminal(TerminalId::new(2)),
        PaneId::Plugin(crate::PluginId::new(2)),
    ] {
        let mut paced = screen_with_backlog();
        let (plugin_sender, _plugin_receiver) = channels::unbounded();
        let tab = paced.screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
        tab.senders_mut().to_plugin = Some(SenderWithContext::new(plugin_sender));
        // The shared fixture hides all pane frames; this test exercises visible titles.
        tab.set_pane_frames(PaneFrameStyle::Full);
        add_pane_to_tab(&mut paced.screen, TabId::new(0), pane_id, false);
        if let PaneId::Plugin(plugin) = pane_id {
            let departed_client = ClientId::new(3);
            paced.screen.add_client(departed_client).unwrap();
            paced
                .screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .handle_plugin_bytes(plugin, departed_client, b"departed-viewer".to_vec())
                .unwrap();
            paced.screen.render_to_clients().unwrap();
            paced.screen.remove_client(departed_client).unwrap();
            // Removing the client force-renders every cached plugin grid. Its
            // now-inactive grid must not keep the watched client's frame ready.
        }
        paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
        paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
        paced.screen.set_followed_client(CLIENT).unwrap();
        paced.screen.render_to_clients().unwrap();
        let _ = rendered_bytes(&paced.to_server);
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];

        paced
            .screen
            .with_pane(pane_id, |pane| pane.set_title("changed-caption".into()))
            .unwrap();
        paced_render(&mut paced.screen);
        let watcher_frame: String = paced
            .to_server
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::Render(Some(output)) => output.get(&OTHER_CLIENT).cloned(),
                _ => None,
            })
            .collect();
        assert!(
            watcher_frame.contains("changed-caption"),
            "{pane_id:?}: {watcher_frame:?}"
        );
        paced
            .screen
            .with_pane(pane_id, |pane| pane.set_title("changed-caption".into()))
            .unwrap();
        for highlight in [true, false] {
            let set_override = |pane: &mut dyn Pane| {
                if highlight {
                    pane.add_highlight_pane_frame_color_override(
                        Some("highlighted-caption".into()),
                        Some(CLIENT),
                    );
                } else {
                    pane.clear_pane_frame_color_override(Some(CLIENT));
                }
            };
            paced.screen.with_pane(pane_id, set_override).unwrap();
            paced_render(&mut paced.screen);
            let frames = rendered_bytes(&paced.to_server);
            assert!(
                frames.contains(if highlight {
                    "highlighted-caption"
                } else {
                    "changed-caption"
                }),
                "{frames:?}"
            );
            paced.screen.with_pane(pane_id, set_override).unwrap();
        }
    }
}

#[test]
fn watcher_replays_display_clear_created_during_stack_list_rendering() {
    let mut paced = screen_with_backlog();
    paced.screen.core.stacked_pane_list.set(false);
    let collapsed = PaneId::Terminal(TerminalId::new(1));
    let tab = paced.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.new_stacked_pane(
        PaneId::Terminal(TerminalId::new(2)),
        None,
        None,
        false,
        true,
        Some(collapsed),
        Some(CLIENT),
        None,
        None,
    )
    .unwrap();
    tab.handle_pty_bytes(TerminalId::new(2), b"stack-content".to_vec())
        .unwrap();
    tab.get_pane_with_id_mut(collapsed)
        .unwrap()
        .set_title("collapsed-caption".into());
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
    paced.screen.set_followed_client(CLIENT).unwrap();
    paced_render(&mut paced.screen);
    let initial = rendered_by_client(&paced.to_server);
    for client in [CLIENT, OTHER_CLIENT] {
        assert!(initial[&client].contains("stack-content"));
    }
    assert!(!paced.screen.core.tabs[&TabId::new(0)].should_clear_display_before_rendering());
    assert!(!paced.screen.core.watcher_clients[&OTHER_CLIENT].should_force_render());
    assert!(paced.screen.core.tabs[&TabId::new(0)]
        .get_pane_with_id(collapsed)
        .unwrap()
        .current_geom()
        .rows
        .is_fixed());

    // The regular render adopts the classic stack and consumes its new clear flag.
    paced.screen.core.stacked_pane_list.set(true);
    paced_render(&mut paced.screen);
    assert!(paced.screen.core.tabs[&TabId::new(0)].pane_is_hidden_stack_list_member(&collapsed));
    let frames = rendered_by_client(&paced.to_server);
    for client in [CLIENT, OTHER_CLIENT] {
        let frame = &frames[&client];
        assert!(frame.contains("\x1b[2J"), "{client}: {frame:?}");
        assert!(frame.contains("stack-content"), "{client}: {frame:?}");
        assert!(frame.contains("collapsed-caption"), "{client}: {frame:?}");
    }

    // Once the stack headers are cached, resizing a watcher clears its display again.
    for cols in [SIZE.cols - 1, SIZE.cols] {
        paced
            .screen
            .set_watcher_size(OTHER_CLIENT, Size { cols, ..SIZE });
        paced_render(&mut paced.screen);
        let frames = rendered_by_client(&paced.to_server);
        let frame = &frames[&OTHER_CLIENT];
        assert!(frame.contains("\x1b[2J"), "{frame:?}");
        assert!(frame.contains("stack-content"), "{frame:?}");
        assert!(frame.contains("collapsed-caption"), "{frame:?}");
    }
}

#[test]
fn a_clear_on_another_tab_does_not_clear_the_watcher() {
    let mut paced = screen_with_backlog();
    let watched_client = ClientId::new(3);
    paced.screen.add_client(watched_client).unwrap();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    assert_eq!(
        paced.screen.core.active_tab_ids[&watched_client],
        TabId::new(0)
    );
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
    paced.screen.set_followed_client(watched_client).unwrap();
    paced_render(&mut paced.screen);
    let _ = rendered_by_client(&paced.to_server);

    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(1))
        .unwrap()
        .set_should_clear_display_before_rendering();
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"watched-change".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let frames = rendered_by_client(&paced.to_server);
    assert!(frames[&CLIENT].contains("\x1b[2J"));
    for client in [watched_client, OTHER_CLIENT] {
        assert!(!frames[&client].contains("\x1b[2J"), "{frames:?}");
        assert!(frames[&client].contains("watched-change"), "{frames:?}");
    }
}

#[test]
fn collapsed_stack_titles_wake_watchers_without_losing_hidden_content() {
    for stack_list in [false, true] {
        let mut paced = screen_with_backlog();
        paced.screen.core.stacked_pane_list.set(stack_list);
        let collapsed = PaneId::Terminal(TerminalId::new(1));
        paced
            .screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .new_stacked_pane(
                PaneId::Terminal(TerminalId::new(2)),
                None,
                None,
                false,
                true,
                Some(collapsed),
                Some(CLIENT),
                None,
                None,
            )
            .unwrap();
        if stack_list {
            assert!(
                paced.screen.core.tabs[&TabId::new(0)].pane_is_hidden_stack_list_member(&collapsed)
            );
        } else {
            assert!(paced.screen.core.tabs[&TabId::new(0)]
                .get_pane_with_id(collapsed)
                .unwrap()
                .current_geom()
                .rows
                .is_fixed());
        }
        paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
        paced.screen.set_followed_client(CLIENT).unwrap();
        paced.screen.render_to_clients().unwrap();
        let _ = rendered_bytes(&paced.to_server);
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];

        paced
            .screen
            .with_pane(collapsed, |pane| pane.set_title("collapsed-caption".into()))
            .unwrap();
        paced_render(&mut paced.screen);
        let watcher_frame: String = paced
            .to_server
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::Render(Some(output)) => output.get(&OTHER_CLIENT).cloned(),
                _ => None,
            })
            .collect();
        assert!(
            watcher_frame.contains("collapsed-caption"),
            "{watcher_frame:?}"
        );

        paced
            .screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), b"hidden-content-survives".to_vec())
            .unwrap();
        paced_render(&mut paced.screen);
        let unexpected: Vec<_> = paced
            .to_server
            .try_iter()
            .filter(|(instruction, _)| matches!(instruction, ServerInstruction::Render(_)))
            .collect();
        // Stack-list chrome may clear its spacer row on a render pass, but hidden
        // content must remain unconsumed until this member is expanded.
        assert!(
            unexpected.iter().all(|(instruction, _)| match instruction {
                ServerInstruction::Render(Some(output)) => output
                    .values()
                    .all(|frame| !frame.contains("hidden-content-survives")),
                _ => true,
            }),
            "{unexpected:?}"
        );
        paced
            .screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), b"\x1b]2;osc-caption\x07".to_vec())
            .unwrap();
        paced_render(&mut paced.screen);
        assert!(rendered_bytes(&paced.to_server).contains("osc-caption"));
        paced
            .screen
            .with_pane(collapsed, |pane| {
                pane.terminal_mut().unwrap().set_bell_notification(true)
            })
            .unwrap();
        paced_render(&mut paced.screen);
        let _ = rendered_bytes(&paced.to_server);
        paced
            .screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .focus_pane_with_id(collapsed, false, false, CLIENT)
            .unwrap();
        paced_render(&mut paced.screen);
        assert!(rendered_bytes(&paced.to_server).contains("hidden-content-survives"));
    }
}

#[test]
fn fullscreen_hidden_floating_panes_do_not_keep_idle_watchers_ready() {
    let mut paced = screen_with_backlog();
    let floating = PaneId::Terminal(TerminalId::new(2));
    add_pane_to_tab(&mut paced.screen, TabId::new(0), floating, true);
    paced
        .screen
        .with_pane(floating, |pane| pane.set_pinned(true))
        .unwrap();
    let tab = paced.screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.toggle_pane_no_ui_fullscreen(PaneId::Terminal(TerminalId::new(1)));
    assert!(tab.fullscreen_covers_ui());
    assert!(!tab.has_floating_panes_to_render());
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_followed_client(CLIENT).unwrap();
    paced.screen.render_to_clients().unwrap();
    let _ = rendered_bytes(&paced.to_server);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, backlog(0))];
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(2), b"hidden-floater-change".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    assert!(paced
        .to_server
        .try_iter()
        .all(|(instruction, _)| !matches!(instruction, ServerInstruction::Render(_))));

    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .toggle_pane_no_ui_fullscreen(PaneId::Terminal(TerminalId::new(1)));
    paced_render(&mut paced.screen);
    assert!(rendered_bytes(&paced.to_server).contains("hidden-floater-change"));
}

#[test]
fn unavailable_backlog_does_not_panic_or_hold_back_the_screen() {
    let mut paced = screen_with_backlog();
    let backlog = paced.backlog.clone();
    assert!(std::thread::spawn(move || {
        let _guard = backlog.lock().unwrap();
        panic!("poison the backlog query");
    })
    .join()
    .is_err());
    assert!(paced.screen.deferred_tabs().is_empty());
    paced.screen.render_to_clients().unwrap();
}

#[test]
fn a_frame_skipped_while_behind_is_retried_and_carried_by_the_next_render() {
    let mut paced = screen_with_backlog();
    paced.screen.render_to_clients().unwrap();
    let _ = rendered_bytes(&paced.to_server);
    let _ = render_retries_requested(&paced.to_background_jobs);

    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
    let tab = paced.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.handle_pty_bytes(TerminalId::new(1), b"\x1b[3;1Hskipped-frame".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    assert_eq!(rendered_bytes(&paced.to_server), "");
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);

    // More output arrives before the client drains. The retried frame must carry both.
    let tab = paced.screen.get_active_tab_mut(CLIENT).unwrap();
    tab.handle_pty_bytes(TerminalId::new(1), b"\x1b[5;1Hnext-frame".to_vec())
        .unwrap();
    paced.backlog.lock().unwrap().clear();
    paced_render(&mut paced.screen);
    // These renders run synchronously, so the channel holds every byte of the frame.
    let frame = rendered_bytes(&paced.to_server);
    assert!(frame.contains("skipped-frame"), "{frame:?}");
    assert!(frame.contains("next-frame"), "{frame:?}");
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);
}

#[test]
fn writer_notification_resumes_deferred_frames_through_the_debouncer() {
    let mut paced = screen_with_backlog();
    paced_render(&mut paced.screen);
    let _ = rendered_bytes(&paced.to_server);
    let _ = render_retries_requested(&paced.to_background_jobs);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"notification-resumed".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let jobs: Vec<_> = paced
        .to_background_jobs
        .try_iter()
        .map(|(job, _)| job)
        .collect();
    assert!(!jobs.contains(&BackgroundJob::RenderToClients));
    paced_render(&mut paced.screen);
    assert!(paced.to_background_jobs.try_iter().next().is_none());
    assert_eq!(rendered_bytes(&paced.to_server), "");

    let first_ready = paced.ready.lock().unwrap()[&CLIENT].clone();
    paced_render(&mut paced.screen);
    assert!(Arc::ptr_eq(
        &first_ready,
        &paced.ready.lock().unwrap()[&CLIENT]
    ));

    paced.backlog.lock().unwrap().clear();
    let ready = paced.ready.lock().unwrap().remove(&CLIENT).unwrap();
    ready();
    assert!(paced
        .to_screen
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, ScreenInstruction::RenderWriterReady)));
    paced.screen.resume_deferred_render();
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 1);
    paced_render(&mut paced.screen);
    assert!(rendered_bytes(&paced.to_server).contains("notification-resumed"));
    assert!(paced.screen.core.deferred_render_tabs.is_empty());
    let _ = render_retries_requested(&paced.to_background_jobs);
    paced.screen.resume_deferred_render();
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 0);
}

#[test]
fn disconnect_releases_deferred_work() {
    let mut paced = screen_with_backlog();
    paced_render(&mut paced.screen);
    let _ = rendered_bytes(&paced.to_server);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"pending-frame".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    assert!(!paced.screen.core.deferred_render_tabs.is_empty());
    let _ = render_retries_requested(&paced.to_background_jobs);
    paced.screen.remove_client(CLIENT).unwrap();
    assert_eq!(render_retries_requested(&paced.to_background_jobs), 1);
    paced_render(&mut paced.screen);
    assert!(paced.screen.core.deferred_render_tabs.is_empty());
}

#[test]
fn watcher_replays_shared_boundaries_after_a_split() {
    let mut paced = screen_with_backlog();
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .set_pane_frames(PaneFrameStyle::Titles);
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
    paced.screen.set_followed_client(CLIENT).unwrap();
    paced_render(&mut paced.screen);
    let _ = rendered_bytes(&paced.to_server);
    add_pane_to_tab(
        &mut paced.screen,
        TabId::new(0),
        PaneId::Terminal(TerminalId::new(2)),
        false,
    );
    paced_render(&mut paced.screen);
    let frames: String = paced
        .to_server
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::Render(Some(output)) => output.get(&OTHER_CLIENT).cloned(),
            _ => None,
        })
        .collect();
    assert!(frames.contains('│'), "{frames:?}");
}

#[test]
fn output_on_another_tab_does_not_repaint_watched_contents() {
    let mut paced = screen_with_backlog();
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"unchanged-watched-content".to_vec())
        .unwrap();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
    paced.screen.set_watcher_size(OTHER_CLIENT, SIZE);
    paced.screen.set_followed_client(ClientId::new(99)).unwrap();
    paced_render(&mut paced.screen);
    let _ = rendered_bytes(&paced.to_server);
    paced
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(1))
        .unwrap()
        .handle_pty_bytes(TerminalId::new(2), b"other-tab-content".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let frames: Vec<_> = paced
        .to_server
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::Render(Some(output)) => Some(output),
            _ => None,
        })
        .collect();
    assert!(frames.iter().any(|frame| frame
        .get(&CLIENT)
        .is_some_and(|s| s.contains("other-tab-content"))));
    assert!(frames
        .iter()
        .all(|frame| !frame.contains_key(&OTHER_CLIENT)));
}

#[test]
fn queued_frames_keep_each_tabs_pending_work_deferred() {
    let mut paced = screen_with_backlog();
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, behind())];
    assert_eq!(
        paced.screen.deferred_tabs(),
        &HashSet::from([TabId::new(0), TabId::new(1)])
    );
}

/// Every client's bytes from the frames sent so far.
fn rendered_by_client(receiver: &ServerReceiver) -> HashMap<ClientId, String> {
    let mut by_client: HashMap<ClientId, String> = HashMap::new();
    for (instruction, _) in receiver.try_iter() {
        if let ServerInstruction::Render(Some(output)) = instruction {
            for (client_id, bytes) in output {
                by_client.entry(client_id).or_default().push_str(&bytes);
            }
        }
    }
    by_client
}

/// The last absolute cursor move in `bytes`, as `(row, column)`.
fn last_goto(bytes: &str) -> Option<(usize, usize)> {
    bytes
        .match_indices("\x1b[")
        .filter_map(|(start, _)| {
            let rest = &bytes[start + 2..];
            let end = rest.find(|c: char| !(c.is_ascii_digit() || c == ';'))?;
            if !rest[end..].starts_with('H') {
                return None;
            }
            let (row, column) = rest[..end].split_once(';')?;
            Some((row.parse().ok()?, column.parse().ok()?))
        })
        .last()
}

fn show_toast(screen: &mut Screen) {
    use crate::screen::Notification;
    use yinz_types::animation::Tween;
    use yinz_types::internal_ids::NotificationId;
    let mut toast = Notification::new(
        NotificationId::new(0),
        "build finished".to_owned(),
        None,
        None,
        std::time::Instant::now(),
    );
    toast.reveal = Tween::settled(1.0);
    toast.y_offset = Tween::settled(0.0);
    screen.notices.notifications.push(toast);
}

fn open_menu(screen: &mut Screen, client_id: ClientId) {
    use yinz_types::data::{ContextMenuContext, ContextMenuItem};
    use yinz_types::input::actions::Action;
    let request_id = screen.open_context_menu(
        ContextMenuContext {
            pane_id: PaneId::Terminal(TerminalId::new(1)),
            click: (40, 10),
            ..Default::default()
        },
        client_id,
    );
    screen.set_context_menu_items(
        request_id,
        vec![ContextMenuItem::new("Copy", vec![Action::Copy])],
        Some(crate::PluginId::new(7)),
        client_id,
    );
}

/// A held-back client gets no frame at all, overlays included: toasts, menus and palettes paint
/// only for clients a rendered tab put in the frame, so none can leave the cursor on its last
/// goto. Once the client catches up, the overlay arrives with the pane and the cursor where it
/// belongs.
#[test]
fn overlays_wait_with_a_held_back_tab_and_arrive_with_its_cursor() {
    for overlay in ["toast", "menu", "palette"] {
        let mut paced = screen_with_backlog();
        paced.screen.add_client(OTHER_CLIENT).unwrap();
        paced
            .screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), b"\x1b[4;7H".to_vec())
            .unwrap();
        paced_render(&mut paced.screen);
        let pane_cursor = last_goto(&rendered_bytes(&paced.to_server)).expect("cursor placed");
        let _ = rendered_by_client(&paced.to_server);
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, behind())];
        // Written without moving the cursor the host was last shown.
        paced
            .screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), b"\x1b7held-back\x1b8".to_vec())
            .unwrap();
        match overlay {
            "toast" => show_toast(&mut paced.screen),
            "menu" => open_menu(&mut paced.screen, CLIENT),
            _ => paced.screen.toggle_command_palette(CLIENT),
        }
        for _ in 0..2 {
            paced_render(&mut paced.screen);
            assert!(
                paced
                    .screen
                    .core
                    .deferred_render_tabs
                    .contains(&TabId::new(0)),
                "{overlay}"
            );
            assert_eq!(
                rendered_by_client(&paced.to_server),
                HashMap::new(),
                "{overlay}"
            );
        }

        paced.backlog.lock().unwrap().clear();
        paced_render(&mut paced.screen);
        let frame = rendered_bytes(&paced.to_server);
        assert!(frame.contains("held-back"), "{overlay}: {frame:?}");
        match overlay {
            "toast" => assert!(frame.contains("build finished"), "{frame:?}"),
            "menu" => assert!(frame.contains("Copy"), "{frame:?}"),
            // The palette places its own cursor, in its input, after everything else.
            _ => assert!(frame.ends_with("\x1b[2 q\x1b[?25h"), "{frame:?}"),
        }
        if overlay != "palette" {
            assert_eq!(last_goto(&frame), Some(pane_cursor), "{overlay}: {frame:?}");
        }
    }
}

/// A held-back client that still owes its host a Kitty delete keeps it for its own next frame,
/// rather than making every pass dirty and sending everyone else empty frames meanwhile.
#[test]
fn deletes_owed_by_a_held_back_client_wait_for_its_next_frame() {
    use crate::output::{HostImageRecord, HostKittyState};
    let mut paced = screen_with_backlog();
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    assert_ne!(
        paced.screen.core.active_tab_ids[&CLIENT],
        paced.screen.core.active_tab_ids[&OTHER_CLIENT]
    );
    paced_render(&mut paced.screen);
    let _ = rendered_by_client(&paced.to_server);
    paced
        .screen
        .core
        .kitty_host_capabilities
        .borrow_mut()
        .insert(CLIENT, true);
    // An image the host still holds, and the store has since freed.
    let mut host_state = HostKittyState::default();
    host_state.transmitted.insert(
        (1, None),
        HostImageRecord {
            host_image_id: 9,
            raster_revision: 0,
        },
    );
    paced
        .screen
        .core
        .client_kitty_host_state
        .borrow_mut()
        .insert(CLIENT, host_state);
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
    paced_render(&mut paced.screen);
    paced_render(&mut paced.screen);
    assert_eq!(rendered_by_client(&paced.to_server), HashMap::new());

    paced.backlog.lock().unwrap().clear();
    paced_render(&mut paced.screen);
    let frames = rendered_by_client(&paced.to_server);
    assert!(
        frames
            .get(&CLIENT)
            .is_some_and(|frame| frame.contains("\x1b_Ga=d,q=2,d=I,i=9")),
        "{frames:?}"
    );
    assert!(!frames.contains_key(&OTHER_CLIENT), "{frames:?}");
}

/// Bells go to regular clients. A watcher's stream is the watcher pass's: a bell reaching it from
/// the regular pass would be a frame of its own.
#[test]
fn bells_do_not_reach_watchers_through_the_regular_pass() {
    let mut paced = screen_with_backlog();
    let watcher = ClientId::new(3);
    paced.screen.add_watcher_client(watcher).unwrap();
    paced.screen.add_client(watcher).unwrap();
    paced_render(&mut paced.screen);
    let _ = rendered_by_client(&paced.to_server);
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(1), b"ring\x07".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let frames = rendered_by_client(&paced.to_server);
    assert!(
        frames
            .get(&CLIENT)
            .is_some_and(|frame| frame.contains('\x07')),
        "{frames:?}"
    );
    assert!(
        !frames
            .get(&watcher)
            .is_some_and(|frame| frame.contains('\x07')),
        "{frames:?}"
    );
}

#[test]
fn screensaver_repaint_completes_after_full_frame_and_survives_backpressure() {
    for watcher in [false, true] {
        let mut paced = screen_with_backlog();
        let recipient = if watcher {
            paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
            OTHER_CLIENT
        } else {
            CLIENT
        };
        paced
            .screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), b"restore-this-view".to_vec())
            .unwrap();
        paced_render(&mut paced.screen);
        let _ = paced.to_server.try_iter().collect::<Vec<_>>();
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (recipient, behind())];
        paced.screen.request_client_repaint(recipient).unwrap();
        paced_render(&mut paced.screen);
        assert!(paced
            .screen
            .core
            .pending_client_repaints
            .contains(&recipient));
        assert!(!paced
            .to_server
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, ServerInstruction::RepaintComplete(_))));
        paced.backlog.lock().unwrap().clear();
        paced_render(&mut paced.screen);
        let mut saw_frame = false;
        let mut completed = false;
        for (instruction, _) in paced.to_server.try_iter() {
            match instruction {
                ServerInstruction::Render(Some(output)) => {
                    if let Some(content) = output.get(&recipient) {
                        assert!(content.contains("\x1b[2J"));
                        assert!(content.contains("restore-this-view"));
                        saw_frame = true;
                    }
                },
                ServerInstruction::RepaintComplete(client) if client == recipient => {
                    assert!(saw_frame, "completion must follow the complete render");
                    completed = true;
                },
                _ => {},
            }
        }
        assert!(completed);
        assert!(!paced
            .screen
            .core
            .pending_client_repaints
            .contains(&recipient));
    }
}

fn restore_update_client(paced: &mut PacedScreen, source: ClientId, operation: &str) {
    use yinz_types::session_migration::SessionMigrationMap;
    let (mut inventory, _, _, _) = paced.screen.migration_inventory(CLIENT).unwrap();
    let mut focus = inventory
        .clients
        .iter()
        .find(|focus| focus.client_id == CLIENT)
        .unwrap()
        .clone();
    focus.client_id = source;
    inventory.clients = vec![focus];
    let mapping = SessionMigrationMap {
        tabs: inventory
            .tabs
            .iter()
            .map(|tab| (tab.tab_id, tab.tab_id))
            .collect(),
        panes: inventory
            .tabs
            .iter()
            .flat_map(|tab| tab.panes.iter().map(|pane| (*pane, *pane)))
            .collect(),
    };
    paced.screen.transfer.completed_migration = Some((operation.into(), inventory, mapping));
    let (reply, result) = crossbeam::channel::bounded(1);
    paced
        .screen
        .session_migration(yinz_bus::migration::ScreenRequest::RestoreClient {
            operation: operation.into(),
            source,
            destination: OTHER_CLIENT,
            reply,
        });
    result.recv().unwrap().unwrap();
}

#[test]
fn restored_client_readiness_follows_its_frame_after_pacing_and_supersedes_old_restore() {
    let mut paced = screen_with_backlog();
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    new_tab(&mut paced.screen, 2, TabId::new(1));
    paced
        .screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(TerminalId::new(2), b"restored-update-tab".to_vec())
        .unwrap();
    paced_render(&mut paced.screen);
    let _ = paced.to_server.try_iter().collect::<Vec<_>>();
    // The restored tab has both clients as viewers; pacing defers it only when
    // every viewer is behind.
    *paced.backlog.lock().unwrap() = vec![(CLIENT, behind()), (OTHER_CLIENT, behind())];
    restore_update_client(&mut paced, CLIENT, "first-operation");
    assert!(!paced.to_server.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ServerInstruction::UpdateClientReady { .. }
    )));
    paced_render(&mut paced.screen);
    assert!(paced
        .screen
        .transfer
        .pending_update_client_ready
        .contains_key(&OTHER_CLIENT));
    assert!(!paced.to_server.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ServerInstruction::UpdateClientReady { .. }
    )));

    let source = ClientId::new(9);
    restore_update_client(&mut paced, source, "second-operation");
    paced.backlog.lock().unwrap().clear();
    let ready = paced.ready.lock().unwrap().remove(&OTHER_CLIENT).unwrap();
    ready();
    paced.screen.resume_deferred_render();
    paced_render(&mut paced.screen);
    let mut saw_frame = false;
    let mut completed = false;
    for (instruction, _) in paced.to_server.try_iter() {
        match instruction {
            ServerInstruction::Render(Some(output)) => {
                if let Some(content) = output.get(&OTHER_CLIENT) {
                    assert!(content.contains("restored-update-tab"));
                    assert!(content.contains("\x1b[2J"));
                    saw_frame = true;
                }
            },
            ServerInstruction::UpdateClientReady {
                client,
                operation,
                source_client,
            } => {
                assert!(saw_frame, "readiness must follow the restored frame");
                assert_eq!(client, OTHER_CLIENT);
                assert_eq!(source_client, source);
                assert_eq!(operation, "second-operation");
                assert!(!completed);
                completed = true;
            },
            _ => {},
        }
    }
    assert!(completed);
    assert!(!paced
        .screen
        .transfer
        .pending_update_client_ready
        .contains_key(&OTHER_CLIENT));
}

#[test]
fn restored_client_disconnect_discards_pending_readiness() {
    let mut paced = screen_with_backlog();
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    restore_update_client(&mut paced, CLIENT, "operation");
    assert!(paced
        .screen
        .transfer
        .pending_update_client_ready
        .contains_key(&OTHER_CLIENT));
    paced.screen.remove_client(OTHER_CLIENT).unwrap();
    assert!(!paced
        .screen
        .transfer
        .pending_update_client_ready
        .contains_key(&OTHER_CLIENT));
    paced_render(&mut paced.screen);
    assert!(!paced.to_server.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ServerInstruction::UpdateClientReady { .. }
    )));
}

#[test]
fn restored_client_render_enqueue_failure_propagates_without_completing_readiness() {
    let mut paced = screen_with_backlog();
    paced.screen.add_client(OTHER_CLIENT).unwrap();
    restore_update_client(&mut paced, CLIENT, "operation");
    drop(paced.to_server);
    let error = paced.screen.render_to_clients().unwrap_err();
    assert!(
        format!("{error:#}").contains("failed to send message to server"),
        "{error:#}"
    );
    assert!(paced
        .screen
        .transfer
        .pending_update_client_ready
        .contains_key(&OTHER_CLIENT));
}

#[test]
fn screensaver_wake_replays_cached_terminal_title() {
    for floating in [false, true] {
        let mut paced = screen_with_backlog();
        let terminal = if floating {
            let terminal = TerminalId::new(2);
            add_pane_to_tab(
                &mut paced.screen,
                TabId::new(0),
                PaneId::Terminal(terminal),
                true,
            );
            paced
                .screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .toggle_floating_panes(Some(CLIENT), None, None)
                .unwrap();
            terminal
        } else {
            TerminalId::new(1)
        };
        for title in ["old-title", "hidden-title"] {
            paced
                .screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .handle_pty_bytes(terminal, format!("\x1b]2;{title}\x07").into_bytes())
                .unwrap();
            paced_render(&mut paced.screen);
            let frames: Vec<_> = paced.to_server.try_iter().collect();
            assert!(frames.iter().any(|(instruction, _)| matches!(instruction,
                ServerInstruction::Render(Some(output)) if output.get(&CLIENT).is_some_and(|content| content.contains(&yinz_runtime::shared::make_terminal_title(title, Some(&"yinz-test".into())))))), "floating={floating}, title={title}, frames={frames:?}");
        }
        *paced.backlog.lock().unwrap() = vec![(CLIENT, behind())];
        paced.screen.request_client_repaint(CLIENT).unwrap();
        paced_render(&mut paced.screen);
        assert!(paced.screen.core.pending_client_repaints.contains(&CLIENT));
        paced.backlog.lock().unwrap().clear();
        paced_render(&mut paced.screen);
        assert!(paced.to_server.try_iter().any(|(instruction, _)| matches!(instruction,
            ServerInstruction::Render(Some(output)) if output.get(&CLIENT).is_some_and(|content| content.contains(&yinz_runtime::shared::make_terminal_title("hidden-title", Some(&"yinz-test".into())))))));
    }
}

#[test]
fn screensaver_wake_restores_graphics_overlays_and_cursor() {
    for watcher in [false, true] {
        let mut paced = screen_with_backlog();
        let recipient = if watcher {
            paced.screen.add_watcher_client(OTHER_CLIENT).unwrap();
            OTHER_CLIENT
        } else {
            CLIENT
        };
        paced.screen.update_kitty_graphics_support(CLIENT, true);
        paced.screen.update_kitty_graphics_support(recipient, true);
        *paced.screen.core.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 23,
            height: 43,
        });
        paced
            .screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .get_active_pane_mut(CLIENT)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"\x1b_Ga=T,q=2,f=24,s=2,v=2,m=0;////////////////\x1b\\".to_vec());
        open_menu(&mut paced.screen, CLIENT);
        paced_render(&mut paced.screen);
        let initial: String = paced
            .to_server
            .try_iter()
            .filter_map(|(instruction, _)| {
                if let ServerInstruction::Render(Some(mut output)) = instruction {
                    output.remove(&recipient)
                } else {
                    None
                }
            })
            .collect();
        // Existing watcher serialization supports text and Sixel, while Kitty is regular-client only.
        assert_eq!(initial.contains("\x1b_Ga=t,"), !watcher);
        paced.screen.request_client_repaint(recipient).unwrap();
        paced_render(&mut paced.screen);
        let mut frame = String::new();
        for (instruction, _) in paced.to_server.try_iter() {
            if let ServerInstruction::Render(Some(mut output)) = instruction {
                frame.push_str(&output.remove(&recipient).unwrap_or_default());
            }
        }
        assert!(frame.contains("\x1b[2J"));
        if !watcher {
            assert!(
                frame.contains("\x1b_Ga=t,"),
                "image data is transmitted again for watcher={watcher}: {frame:?}"
            );
            assert!(
                frame.contains("\x1b_Ga=p,"),
                "placements are restored: {frame:?}"
            );
        }
        assert!(
            frame.contains("Copy"),
            "the open menu is restored: {frame:?}"
        );
        assert!(
            frame.contains("\x1b[?25"),
            "cursor visibility is restated: {frame:?}"
        );
    }
}

/// Native clients are also paced by the frames they have not acknowledged. The writer in these
/// tests has nothing queued unless a test says so, as when socket buffers absorb the frames.
mod native_window {
    use super::super::capabilities::native_shifts::Rebuilt;
    use super::*;
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use std::time::{Duration, Instant};
    use yinz_types::render_negotiation::{Offer, Request};

    mod held_clients;
    mod input_acks;

    const WINDOW_FRAMES: u64 = 4;
    const WINDOW_BYTES: usize = 32 * 1024;

    #[derive(Debug, PartialEq, Eq)]
    struct Sent {
        seq: u64,
        len: usize,
        cleared: bool,
        input_ack: Option<u64>,
        navigation: Option<yinz_types::structured_render::Navigation>,
    }

    /// A session whose viewers are rebuilt from the frames they are sent.
    struct Session {
        paced: PacedScreen,
        state: EventLoopState,
        viewers: HashMap<ClientId, Rebuilt>,
        /// When frames are sent and acknowledged. Only an ACK moves it, by `round_trip`, so
        /// scheduling cannot change how long an ACK took.
        now: Instant,
        round_trip: Duration,
        pictures: HashMap<ClientId, held_clients::Picture>,
        /// Clipboard and notification messages, with the clients each was sent to.
        messages: Vec<(&'static str, Vec<ClientId>)>,
        /// Features each native client offers besides the usual ones.
        offers: u32,
    }

    impl Session {
        fn unattached() -> Self {
            Session {
                paced: screen_with_backlog(),
                state: EventLoopState::default(),
                viewers: HashMap::new(),
                now: Instant::now(),
                // Slow enough to leave the byte limit at its floor for anything sent here.
                round_trip: Duration::from_secs(10),
                pictures: HashMap::new(),
                messages: vec![],
                offers: 0,
            }
        }

        /// One native client that has acknowledged its first full repaint.
        fn new(negotiated: bool) -> Self {
            let mut session = Session::unattached();
            if negotiated {
                session.negotiate(CLIENT);
            } else {
                session.legacy(true);
            }
            session.catch_up(CLIENT);
            session
        }

        fn legacy(&mut self, supported: bool) {
            self.instruct(ScreenInstruction::SetStructuredRenderSupport {
                client_id: CLIENT,
                supported,
            });
        }

        fn negotiate(&mut self, client: ClientId) {
            let mut offer = Offer::reader(None);
            offer.features |= self.offers;
            self.instruct(ScreenInstruction::NativeRenderRequest(
                client,
                Request::Offer(offer),
            ));
            assert!(self
                .paced
                .screen
                .core
                .native_render_clients
                .contains_key(&client));
        }

        fn instruct(&mut self, instruction: ScreenInstruction) {
            assert!(
                process_instruction(&mut self.paced.screen, &mut self.state, instruction)
                    .unwrap()
                    .is_continue()
            );
            // The instruction may have created a stream, which has yet to send a frame.
            self.set_clocks();
        }

        fn set_clocks(&mut self) {
            for state in self.paced.screen.core.native_render_clients.values_mut() {
                state.set_test_now(self.now);
            }
        }

        fn ack(&mut self, client_id: ClientId, seq: u64) {
            self.now += self.round_trip;
            self.set_clocks();
            self.instruct(ScreenInstruction::RenderFrameAck { client_id, seq });
        }

        /// Renders and acknowledges until nothing is outstanding or pending for `client`.
        fn catch_up(&mut self, client: ClientId) {
            while let Some(last) = self.render().native(client).last() {
                let seq = last.seq;
                self.ack(client, seq);
            }
            self.renders_requested();
        }

        /// Output of the first terminal, with the render request production makes for it.
        fn print(&mut self, bytes: &str) {
            self.print_to(TerminalId::new(1), bytes);
        }

        fn print_to(&mut self, terminal: TerminalId, bytes: &str) {
            self.renders_requested();
            self.instruct(ScreenInstruction::PtyBytes(
                terminal,
                bytes.as_bytes().to_vec(),
            ));
            assert_eq!(self.renders_requested(), 1);
        }

        /// Rewrites `rows` whole rows, at 20 bytes a cell.
        fn print_rows(&mut self, rows: usize, ch: char) {
            let line = ch.to_string().repeat(SIZE.cols - 2);
            for row in 1..=rows {
                self.print(&format!("\x1b[{row};1H{line}"));
            }
        }

        /// One debounced render, applied by every viewer.
        fn render(&mut self) -> Rendered {
            paced_render(&mut self.paced.screen);
            let mut rendered = Rendered::default();
            for (instruction, _) in self.paced.to_server.try_iter() {
                match instruction {
                    ServerInstruction::RenderFrames(frames) => {
                        for (client, bytes) in frames {
                            let viewer = self.viewers.entry(client).or_default();
                            viewer.apply(&bytes);
                            self.pictures.entry(client).or_default().apply(&bytes);
                            rendered.native.entry(client).or_default().push(Sent {
                                seq: viewer.seq,
                                len: bytes.len(),
                                cleared: viewer.cleared,
                                navigation: yinz_types::structured_render::decode(&bytes)
                                    .unwrap()
                                    .navigation,
                                input_ack: yinz_types::structured_render::decode(&bytes)
                                    .unwrap()
                                    .input_ack,
                            });
                        }
                    },
                    ServerInstruction::Render(Some(output)) => {
                        for (client, bytes) in output {
                            rendered.ansi.entry(client).or_default().push_str(&bytes);
                        }
                    },
                    ServerInstruction::ClipboardUpdate(sent) => self
                        .messages
                        .push(("clipboard", sent.into_keys().collect())),
                    ServerInstruction::DesktopNotification(sent) => self
                        .messages
                        .push(("notification", sent.into_keys().collect())),
                    _ => {},
                }
            }
            rendered
        }

        /// Prints and renders until the sole client's window holds four small frames.
        fn fill(&mut self) -> Vec<Sent> {
            let sent: Vec<Sent> = (0..WINDOW_FRAMES)
                .map(|n| {
                    assert!(!self.is_deferred());
                    self.print(&format!("\x1b[{};1Hsent-{n}", n + 1));
                    self.render().only(CLIENT)
                })
                .collect();
            assert!(sent.iter().map(|sent| sent.len).sum::<usize>() < WINDOW_BYTES);
            assert_eq!(self.renders_requested(), 0);
            sent
        }

        fn is_deferred(&self) -> bool {
            self.paced
                .screen
                .core
                .deferred_render_tabs
                .contains(&TabId::new(0))
        }

        /// Prints `text`, which no viewer may receive yet.
        fn print_deferred(&mut self, text: &str) {
            self.print(&format!("\x1b[10;1H{text}"));
            for _ in 0..2 {
                assert_eq!(self.render(), Rendered::default(), "{text}");
                assert!(self.is_deferred());
            }
            assert_eq!(self.renders_requested(), 0, "{text}");
        }

        fn renders_requested(&self) -> usize {
            render_retries_requested(&self.paced.to_background_jobs)
        }

        fn text(&self, client: ClientId) -> String {
            self.viewers[&client].text()
        }

        fn set_writer(&self, client: ClientId, queued_renders: usize) {
            let mut writers = self.paced.backlog.lock().unwrap();
            writers.retain(|(id, _)| *id != client);
            writers.push((client, backlog(queued_renders)));
        }

        /// Runs the callback `client`'s writer was armed with, and what it sends the screen.
        fn writer_drained(&mut self, client: ClientId) {
            self.set_writer(client, 0);
            let ready = self.paced.ready.lock().unwrap().remove(&client);
            ready.expect("the writer was armed")();
            let sent: Vec<_> = self.paced.to_screen.try_iter().collect();
            for (instruction, _) in sent {
                self.instruct(instruction);
            }
        }
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct Rendered {
        native: HashMap<ClientId, Vec<Sent>>,
        ansi: HashMap<ClientId, String>,
    }

    impl Rendered {
        fn native(&self, client: ClientId) -> &[Sent] {
            self.native.get(&client).map_or(&[], Vec::as_slice)
        }

        /// The only frame this render sent anyone, which went to `client`.
        fn only(mut self, client: ClientId) -> Sent {
            assert!(self.ansi.is_empty(), "{self:?}");
            let mut sent = self.native.remove(&client).unwrap_or_default();
            assert!(self.native.is_empty(), "{self:?}");
            assert_eq!(sent.len(), 1, "{sent:?}");
            sent.remove(0)
        }
    }

    #[test]
    fn a_sole_client_that_stops_acknowledging_gets_four_frames_then_the_final_content() {
        for negotiated in [true, false] {
            // An ACK of the oldest frame reopens the window as well as one of them all.
            for acknowledged in [0, WINDOW_FRAMES as usize - 1] {
                let mut session = Session::new(negotiated);
                let sent = session.fill();
                for n in 0..3 {
                    session.print_deferred(&format!("deferred-{n}"));
                }
                session.ack(CLIENT, sent[acknowledged].seq);
                assert_eq!(session.renders_requested(), 1);
                let resumed = session.render().only(CLIENT);
                assert_eq!(resumed.seq, sent[3].seq + 1);
                assert!(!resumed.cleared);
                let text = session.text(CLIENT);
                for n in 0..WINDOW_FRAMES {
                    assert!(text.contains(&format!("sent-{n}")), "{text}");
                }
                assert!(text.contains("deferred-2"), "{text}");
                assert!(!text.contains("deferred-1"), "{text}");
                // Nothing is left over for another pass.
                session.ack(CLIENT, resumed.seq);
                assert_eq!(session.renders_requested(), 0);
                assert_eq!(session.render(), Rendered::default());
            }
        }
    }

    #[test]
    fn a_resumed_legacy_client_starts_with_an_open_window() {
        let mut session = Session::new(false);
        let sent = session.fill();
        session.print_deferred("before the pause");
        session.legacy(false);
        let rendered = session.render();
        assert!(
            rendered.ansi[&CLIENT].contains("before the pause"),
            "{rendered:?}"
        );
        session.legacy(true);
        let baseline = session.render().only(CLIENT);
        assert_eq!(baseline.seq, sent[3].seq + 1);
        assert!(baseline.cleared);
        assert!(session.text(CLIENT).contains("before the pause"));
    }

    #[test]
    fn encoded_bytes_fill_the_window_before_four_frames() {
        let mut session = Session::new(true);
        session.print_rows(9, 'a');
        let first = session.render().only(CLIENT);
        assert!(first.len < WINDOW_BYTES, "{first:?}");
        session.print_rows(9, 'b');
        let second = session.render().only(CLIENT);
        assert!(first.len + second.len >= WINDOW_BYTES);
        session.print_deferred("over the byte limit");
        session.ack(CLIENT, first.seq);
        assert_eq!(session.renders_requested(), 1);
        session.render().only(CLIENT);
        assert!(session.text(CLIENT).contains("over the byte limit"));
    }

    /// The repaint left outstanding fills the window at its lowest byte limit. A fast ACK raises
    /// the limit past it, which must resume the deferred render without another wake-up.
    #[test]
    fn a_fast_ack_raises_the_byte_limit_and_resumes_a_deferred_render_once() {
        for (round_trip, resumed) in [(Duration::from_millis(50), 1), (Duration::from_secs(10), 0)]
        {
            let mut session = Session::new(true);
            session.print_rows(9, 'a');
            let first = session.render().only(CLIENT);
            session.paced.screen.force_client_repaint(CLIENT);
            let repaint = session.render().only(CLIENT);
            assert!((WINDOW_BYTES..4 * first.len).contains(&repaint.len));
            session.renders_requested();
            session.print_deferred("behind the repaint");
            session.round_trip = round_trip;
            session.ack(CLIENT, first.seq);
            assert_eq!(session.renders_requested(), resumed, "{round_trip:?}");
            let rendered = session.render();
            assert_eq!(rendered.native(CLIENT).len(), resumed, "{round_trip:?}");
            let text = session.text(CLIENT);
            assert_eq!(text.contains("behind the repaint"), resumed == 1, "{text}");
            // The same ACK again resumes nothing.
            session.ack(CLIENT, first.seq);
            assert_eq!(session.renders_requested(), 0, "{round_trip:?}");
        }
    }

    #[test]
    fn one_oversized_frame_is_sent_and_then_waits_for_its_own_ack() {
        let mut session = Session::new(true);
        session.print("small");
        let small = session.render().only(CLIENT);
        session.paced.screen.force_client_repaint(CLIENT);
        let oversized = session.render().only(CLIENT);
        assert!(oversized.len >= WINDOW_BYTES, "{oversized:?}");
        session.print_deferred("after the repaint");
        // The oversized frame alone still fills the window.
        session.ack(CLIENT, small.seq);
        assert_eq!(session.renders_requested(), 0);
        assert_eq!(session.render(), Rendered::default());
        session.ack(CLIENT, oversized.seq);
        assert_eq!(session.renders_requested(), 1);
        session.render().only(CLIENT);
        assert!(session.text(CLIENT).contains("after the repaint"));

        // With nothing outstanding, a frame of any size goes.
        session.catch_up(CLIENT);
        session.ack(CLIENT, session.viewers[&CLIENT].seq);
        session.paced.screen.request_client_repaint(CLIENT).unwrap();
        assert!(session.render().only(CLIENT).len >= WINDOW_BYTES);
    }

    #[test]
    fn stale_duplicate_and_future_acks_resume_nothing() {
        let mut session = Session::new(true);
        let sent = session.fill();
        session.print_deferred("waiting");
        for seq in [0, sent[0].seq - 1, sent[3].seq + 1, u64::MAX] {
            session.ack(CLIENT, seq);
            assert_eq!(session.renders_requested(), 0, "ACK {seq}");
            assert_eq!(session.render(), Rendered::default(), "ACK {seq}");
        }
        session.ack(CLIENT, sent[0].seq);
        assert_eq!(session.renders_requested(), 1);
        session.ack(CLIENT, sent[0].seq);
        assert_eq!(session.renders_requested(), 0, "a duplicate ACK");
        session.render().only(CLIENT);
        assert!(session.text(CLIENT).contains("waiting"));
    }

    #[test]
    fn repaints_and_resizes_while_blocked_arrive_as_one_clearing_frame() {
        let resized = Size {
            cols: 100,
            rows: 18,
        };
        for size in [None, Some(resized)] {
            let mut session = Session::new(true);
            let sent = session.fill();
            session.print_deferred("before the repaint");
            match size {
                Some(size) => session.paced.screen.set_client_size(CLIENT, size).unwrap(),
                None => session.paced.screen.force_client_repaint(CLIENT),
            }
            assert_eq!(session.render(), Rendered::default());
            session.renders_requested();
            session.ack(CLIENT, sent[3].seq);
            assert_eq!(session.renders_requested(), 1);
            assert!(session.render().only(CLIENT).cleared);
            let viewer = &session.viewers[&CLIENT];
            let expected = size.unwrap_or(SIZE);
            assert_eq!((viewer.cols, viewer.rows), (expected.cols, expected.rows));
            let text = session.text(CLIENT);
            assert!(text.contains("sent-0"), "{text}");
            assert!(text.contains("before the repaint"), "{text}");
        }
    }

    #[test]
    fn withdrawal_while_blocked_continues_in_ansi_without_an_ack() {
        let mut session = Session::new(true);
        let sent = session.fill();
        session.print_deferred("withdrawn");
        session.instruct(ScreenInstruction::NativeRenderRequest(
            CLIENT,
            Request::Withdraw,
        ));
        assert!(session.renders_requested() > 0);
        for text in ["withdrawn", "later"] {
            let rendered = session.render();
            assert!(rendered.native.is_empty(), "{rendered:?}");
            assert!(rendered.ansi[&CLIENT].contains(text), "{rendered:?}");
            session.print("\x1b[12;1Hlater");
        }
        // The ACK of the withdrawn prefix reaches the retired stream and resumes nothing.
        session.render();
        session.renders_requested();
        session.ack(CLIENT, sent[3].seq);
        assert_eq!(session.renders_requested(), 0);
        let retired = &session.paced.screen.core.retired_native_clients[&CLIENT];
        assert_eq!(retired.acknowledged, sent[3].seq);
    }

    #[test]
    fn a_sealed_drain_while_blocked_leaves_the_tab_to_the_remaining_viewer() {
        let mut session = Session::new(true);
        session.paced.screen.add_client(OTHER_CLIENT).unwrap();
        session.negotiate(OTHER_CLIENT);
        session.catch_up_all(&[CLIENT, OTHER_CLIENT]);
        let mut last = HashMap::new();
        for n in 0..WINDOW_FRAMES {
            session.print(&format!("\x1b[{};1Hsent-{n}", n + 1));
            let rendered = session.render();
            for client in [CLIENT, OTHER_CLIENT] {
                last.insert(client, rendered.native(client).last().unwrap().seq);
            }
        }
        session.renders_requested();
        session.print_deferred("both blocked");
        // The server wrote all but the client's last frame.
        let high = last[&CLIENT] - 1;
        session.instruct(ScreenInstruction::SealNativePrefix(CLIENT, high));
        assert!(session.renders_requested() > 0);
        assert_eq!(session.render(), Rendered::default());
        session.ack(OTHER_CLIENT, last[&OTHER_CLIENT]);
        assert_eq!(session.renders_requested(), 1);
        session.render().only(OTHER_CLIENT);
        assert!(session.text(OTHER_CLIENT).contains("both blocked"));

        session.ack(CLIENT, high);
        assert_eq!(session.renders_requested(), 0);
        let retired = &session.paced.screen.core.retired_native_clients[&CLIENT];
        assert_eq!((retired.seq, retired.acknowledged), (high, high));
    }

    #[test]
    fn a_full_window_and_a_queued_frame_reopen_in_either_order() {
        for ack_first in [true, false] {
            let mut session = Session::new(true);
            let sent = session.fill();
            session.set_writer(CLIENT, 1);
            session.print_deferred("blocked twice");
            if ack_first {
                session.ack(CLIENT, sent[3].seq);
                assert_eq!(session.renders_requested(), 1);
                // The resumed pass finds the writer behind and arms it.
                assert_eq!(session.render(), Rendered::default());
                session.writer_drained(CLIENT);
            } else {
                session.set_writer(CLIENT, 0);
                session.instruct(ScreenInstruction::RenderWriterReady);
                assert_eq!(session.renders_requested(), 1);
                assert_eq!(session.render(), Rendered::default());
                session.ack(CLIENT, sent[3].seq);
            }
            assert_eq!(session.renders_requested(), 1, "ACK first: {ack_first}");
            session.render().only(CLIENT);
            assert!(session.text(CLIENT).contains("blocked twice"));
        }
    }

    #[test]
    fn a_blocked_native_client_misses_frames_beside_a_ready_ansi_client() {
        let mut session = Session::new(true);
        session.paced.screen.add_client(OTHER_CLIENT).unwrap();
        session.catch_up(CLIENT);
        let mut seqs = vec![];
        for n in 0..6 {
            session.print(&format!("\x1b[1;1Htick-{n}"));
            let rendered = session.render();
            assert!(rendered.ansi[&OTHER_CLIENT].contains(&n.to_string()));
            seqs.extend(rendered.native(CLIENT).iter().map(|sent| sent.seq));
        }
        assert_eq!(seqs.len() as u64, WINDOW_FRAMES);
        // The tab waits once the ANSI client is behind too, and then for either of them.
        session.set_writer(OTHER_CLIENT, 1);
        session.print_deferred("everyone is behind");
        session.ack(CLIENT, seqs[0]);
        assert_eq!(session.renders_requested(), 1);
        let rendered = session.render();
        assert_eq!(rendered.native(CLIENT).len(), 1, "{rendered:?}");
        let text = session.text(CLIENT);
        assert!(text.contains("tick-5"), "{text}");
        assert!(text.contains("everyone is behind"), "{text}");
        assert!(rendered.ansi[&OTHER_CLIENT].contains("everyone is behind"));
    }

    fn open_modal(session: &mut Session) {
        use yinz_types::data::{PermissionType, PluginPermission};
        let mut request = PluginPermission::new(
            "held-back.scm".into(),
            vec![PermissionType::ReadApplicationState],
        );
        request.request_id = 1;
        session
            .paced
            .screen
            .open_permission_modal(crate::PluginId::new(42), request);
        assert!(session
            .paced
            .screen
            .permissions
            .permission_modal_open(CLIENT));
    }

    #[test]
    fn a_permission_modal_waits_for_the_window_to_reopen() {
        for closed in [false, true] {
            let mut session = Session::new(true);
            let sent = session.fill();
            open_modal(&mut session);
            session.renders_requested();
            session.print_deferred("under a modal");
            if closed {
                session.paced.screen.cancel_permission_modal(1);
                assert_eq!(session.render(), Rendered::default());
                session.renders_requested();
            }
            session.ack(CLIENT, sent[3].seq);
            assert_eq!(session.renders_requested(), 1);
            session.render().only(CLIENT);
            let text = session.text(CLIENT);
            assert_eq!(text.contains("held-back.scm"), !closed, "{text}");
            assert!(text.contains("under a modal"), "{text}");
        }
    }

    /// The window changes nothing for ANSI clients: one whose writer is behind is still told to
    /// hide its cursor, and its modal paints once the writer catches up.
    #[test]
    fn a_permission_modal_over_a_behind_ansi_client_is_unchanged() {
        for closed in [false, true] {
            let mut session = Session::unattached();
            session.render();
            session.set_writer(CLIENT, 1);
            open_modal(&mut session);
            session.print("\x1b[10;1Hunder a modal");
            let rendered = session.render();
            assert!(session.is_deferred());
            assert_eq!(rendered.ansi[&CLIENT], "\x1b[?25l");
            if closed {
                session.paced.screen.cancel_permission_modal(1);
                assert_eq!(session.render(), Rendered::default());
            }
            session.renders_requested();
            session.writer_drained(CLIENT);
            assert_eq!(session.renders_requested(), 1);
            let bytes = &session.render().ansi[&CLIENT];
            assert_eq!(bytes.contains("held-back.scm"), !closed, "{bytes:?}");
            assert!(bytes.contains("under a modal"), "{bytes:?}");
        }
    }

    impl Session {
        /// Two native clients on one tab, both caught up.
        fn pair() -> Self {
            let mut session = Session::new(true);
            session.join_other();
            session
        }

        /// Adds the second native client and catches both up.
        fn join_other(&mut self) {
            self.paced.screen.add_client(OTHER_CLIENT).unwrap();
            self.paced
                .screen
                .set_client_size(OTHER_CLIENT, SIZE)
                .unwrap();
            self.negotiate(OTHER_CLIENT);
            self.catch_up_all(&[CLIENT, OTHER_CLIENT]);
        }

        /// Renders and acknowledges until no client in `clients` has a frame outstanding.
        fn catch_up_all(&mut self, clients: &[ClientId]) {
            for _ in 0..20 {
                let rendered = self.render();
                if rendered == Rendered::default() {
                    self.renders_requested();
                    return;
                }
                for client in clients {
                    if let Some(last) = rendered.native(*client).last() {
                        self.ack(*client, last.seq);
                    }
                }
            }
            panic!("the session never went quiet");
        }

        /// Renders and lets only the healthy client acknowledge.
        fn render_healthy(&mut self) -> Rendered {
            let rendered = self.render();
            for sent in rendered.native(OTHER_CLIENT) {
                self.ack(OTHER_CLIENT, sent.seq);
            }
            rendered
        }
    }

    #[test]
    fn a_held_client_gets_one_repaint_while_a_healthy_one_gets_every_frame() {
        let mut session = Session::pair();
        let mut held = vec![];
        for n in 0..10 {
            session.print(&format!("\x1b[{};1Htick-{n}", n + 1));
            let rendered = session.render_healthy();
            assert_eq!(rendered.native(OTHER_CLIENT).len(), 1, "{n}: {rendered:?}");
            held.extend(rendered.native(CLIENT).iter().map(|sent| sent.seq));
            assert!(session.text(OTHER_CLIENT).contains(&format!("tick-{n}")));
        }
        assert_eq!(held.len() as u64, WINDOW_FRAMES);
        assert_eq!(session.renders_requested(), 0);
        assert!(!session.text(CLIENT).contains("tick-4"));

        session.ack(CLIENT, *held.last().unwrap());
        assert_eq!(session.renders_requested(), 1);
        let recovery = session.render().only(CLIENT);
        assert!(!recovery.cleared);
        assert_eq!(recovery.seq, held.last().unwrap() + 1);
        assert_eq!(session.text(CLIENT), session.text(OTHER_CLIENT));
        session.ack(CLIENT, recovery.seq);
        assert_eq!(session.renders_requested(), 0);
        assert_eq!(session.render(), Rendered::default());
    }
}
