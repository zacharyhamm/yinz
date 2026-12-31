use super::*;
use yinz_types::internal_ids::TabId;

#[test]
fn open_new_floating_pane_with_custom_coordinates() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: Some(PercentOrFixed::Percent(10)),
                y: Some(PercentOrFixed::Fixed(5)),
                width: Some(PercentOrFixed::Percent(1)),
                height: Some(PercentOrFixed::Fixed(2)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(active_pane.x(), 12, "x coordinates set properly");
    assert_eq!(active_pane.y(), 5, "y coordinates set properly");
    assert_eq!(active_pane.rows(), 2, "rows set properly");
    assert_eq!(active_pane.cols(), 1, "columns set properly");
}

#[test]
fn open_new_floating_pane_with_custom_coordinates_exceeding_viewport() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: Some(PercentOrFixed::Fixed(122)),
                y: Some(PercentOrFixed::Fixed(21)),
                width: Some(PercentOrFixed::Fixed(10)),
                height: Some(PercentOrFixed::Fixed(10)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(active_pane.x(), 111, "x coordinates set properly");
    assert_eq!(active_pane.y(), 10, "y coordinates set properly");
    assert_eq!(active_pane.rows(), 10, "rows set properly");
    assert_eq!(active_pane.cols(), 10, "columns set properly");
}

#[test]
fn floating_pane_auto_centers_horizontally_with_only_width() {
    let size = Size {
        cols: 120,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: None,
                y: Some(PercentOrFixed::Fixed(5)),
                width: Some(PercentOrFixed::Fixed(60)),
                height: Some(PercentOrFixed::Fixed(10)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(active_pane.x(), 30, "x centered: (120-60)/2 = 30");
    assert_eq!(active_pane.y(), 5, "y explicitly set");
    assert_eq!(active_pane.cols(), 60, "width set");
    assert_eq!(active_pane.rows(), 10, "height set");
}

#[test]
fn floating_pane_auto_centers_vertically_with_only_height() {
    let size = Size {
        cols: 120,
        rows: 40,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: Some(PercentOrFixed::Fixed(10)),
                y: None,
                width: Some(PercentOrFixed::Fixed(50)),
                height: Some(PercentOrFixed::Fixed(20)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(active_pane.x(), 10, "x explicitly set");
    assert_eq!(active_pane.y(), 10, "y centered: (40-20)/2 = 10");
    assert_eq!(active_pane.cols(), 50, "width set");
    assert_eq!(active_pane.rows(), 20, "height set");
}

#[test]
fn floating_pane_auto_centers_both_axes_with_only_size() {
    let size = Size {
        cols: 120,
        rows: 40,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: None,
                y: None,
                width: Some(PercentOrFixed::Fixed(80)),
                height: Some(PercentOrFixed::Fixed(30)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(active_pane.x(), 20, "x centered: (120-80)/2 = 20");
    assert_eq!(active_pane.y(), 5, "y centered: (40-30)/2 = 5");
    assert_eq!(active_pane.cols(), 80, "width set");
    assert_eq!(active_pane.rows(), 30, "height set");
}

#[test]
fn floating_pane_respects_explicit_coordinates_with_size() {
    let size = Size {
        cols: 120,
        rows: 40,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: Some(PercentOrFixed::Fixed(15)),
                y: Some(PercentOrFixed::Fixed(8)),
                width: Some(PercentOrFixed::Fixed(80)),
                height: Some(PercentOrFixed::Fixed(30)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(active_pane.x(), 15, "x explicitly set, not centered");
    assert_eq!(active_pane.y(), 8, "y explicitly set, not centered");
    assert_eq!(active_pane.cols(), 80, "width set");
    assert_eq!(active_pane.rows(), 30, "height set");
}

#[test]
fn floating_pane_centers_with_percentage_width() {
    let size = Size {
        cols: 120,
        rows: 40,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: None,
                y: Some(PercentOrFixed::Fixed(5)),
                width: Some(PercentOrFixed::Percent(50)),
                height: Some(PercentOrFixed::Fixed(20)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    let expected_width = ((50.0_f64 / 100.0) * 120.0).floor() as usize;
    let expected_x = (120 - expected_width) / 2;
    assert_eq!(active_pane.cols(), expected_width, "width is 50% of 120");
    assert_eq!(
        active_pane.x(),
        expected_x,
        "x centered based on calculated width"
    );
    assert_eq!(active_pane.y(), 5, "y explicitly set");
}

#[test]
fn floating_pane_centers_large_pane_safely() {
    let size = Size {
        cols: 100,
        rows: 30,
    };
    let mut screen = create_new_screen(size, true, true);

    new_tab(&mut screen, 1, TabId::new(0));
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    active_tab
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                x: None,
                y: None,
                width: Some(PercentOrFixed::Fixed(150)),
                height: Some(PercentOrFixed::Fixed(50)),
                pinned: None,
                borderless: Some(false),
            })),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let active_pane = active_tab.get_active_pane(crate::ClientId::new(1)).unwrap();
    assert_eq!(
        active_pane.x(),
        0,
        "x is 0 when pane larger than viewport (saturating_sub)"
    );
    assert_eq!(
        active_pane.y(),
        0,
        "y is 0 when pane larger than viewport (saturating_sub)"
    );
    assert!(active_pane.cols() <= 100, "width clamped to viewport");
    assert!(active_pane.rows() <= 30, "height clamped to viewport");
}

/// Terminals 1 and 2 side by side in nine rows, where a floating pane has no room.
struct ShortTab {
    screen: Screen,
    state: crate::screen::thread_main::EventLoopState,
    jobs: Receiver<(BackgroundJob, ErrorContext)>,
    pty_writer: Receiver<(PtyWriteInstruction, ErrorContext)>,
}

const SHORT_TAB: TabId = TabId::new(0);
const SHORT_TAB_CLIENT: ClientId = ClientId::new(1);
const FOCUSED_PANE: PaneId = PaneId::Terminal(TerminalId::new(2));

impl ShortTab {
    fn new() -> Self {
        let mut screen = create_new_screen(Size { cols: 80, rows: 9 }, false, false);
        let (to_jobs, jobs) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(to_jobs));
        let (to_pty_writer, pty_writer) = channels::unbounded();
        screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(to_pty_writer));
        new_tab(&mut screen, 1, SHORT_TAB);
        screen
            .core
            .tabs
            .get_mut(&SHORT_TAB)
            .unwrap()
            .vertical_split(FOCUSED_PANE, None, None, SHORT_TAB_CLIENT, None, None)
            .unwrap();
        ShortTab {
            screen,
            state: Default::default(),
            jobs,
            pty_writer,
        }
    }

    fn dispatch(&mut self, instruction: ScreenInstruction) {
        assert!(crate::screen::thread_main::process_instruction(
            &mut self.screen,
            &mut self.state,
            instruction
        )
        .unwrap()
        .is_continue());
    }

    #[track_caller]
    fn assert_still_tiled_and_told_why(&self, what: &str) {
        let tab = &self.screen.core.tabs[&SHORT_TAB];
        assert!(
            tab.has_non_suppressed_pane_with_pid(&FOCUSED_PANE),
            "{what}"
        );
        assert!(!tab.pane_id_is_floating(&FOCUSED_PANE), "{what}");
        assert!(!tab.are_floating_panes_visible(), "{what}");
        assert_eq!(
            tab.get_active_pane_id(SHORT_TAB_CLIENT),
            Some(FOCUSED_PANE),
            "{what}"
        );
        let jobs = drain_background_jobs(&self.jobs);
        assert!(
            jobs.iter().any(|job| matches!(
                job,
                BackgroundJob::DisplayPaneError(None, panes, message)
                    if panes == &[FOCUSED_PANE] && message.contains("not enough room to float")
            )),
            "{what}: the refusal is drawn on the pane"
        );
        assert!(
            !jobs
                .iter()
                .any(|job| matches!(job, BackgroundJob::HighlightPanesWithMessage(..))),
            "{what}: nothing was ejected"
        );
    }
}

/// Floating a pane where there is no room used to drop it, with its program still running. A
/// `yinz action` names a client that is not in the session, and acts for the one that is.
#[test]
fn a_focused_pane_without_room_to_float_stays_and_the_refusal_is_reported() {
    for requester in [SHORT_TAB_CLIENT, ClientId::new(10)] {
        let what = format!("requested by {requester}");
        let mut short = ShortTab::new();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        short.dispatch(ScreenInstruction::TogglePaneEmbedOrFloating {
            target: PaneTarget::Focused(requester),
            completion: Some(crate::route::NotificationEnd::new(tx)),
        });

        let answer = rx.try_recv().unwrap();
        assert_eq!(answer.exit_status, Some(1), "{what}");
        assert!(
            answer
                .error_message
                .is_some_and(|message| message.contains("not enough room to float")),
            "{what}"
        );
        short.assert_still_tiled_and_told_why(&what);
    }
}

/// The refusal used to read as success, and the key seemed to do nothing.
#[test]
fn floating_the_focused_last_tiled_pane_is_refused_and_reported() {
    const ONLY_PANE: PaneId = PaneId::Terminal(TerminalId::new(1));
    for requester in [SHORT_TAB_CLIENT, ClientId::new(10)] {
        let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
        let (to_jobs, jobs) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(to_jobs));
        new_tab(&mut screen, 1, SHORT_TAB);
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        assert!(crate::screen::thread_main::process_instruction(
            &mut screen,
            &mut Default::default(),
            ScreenInstruction::TogglePaneEmbedOrFloating {
                target: PaneTarget::Focused(requester),
                completion: Some(crate::route::NotificationEnd::new(tx)),
            },
        )
        .unwrap()
        .is_continue());

        let answer = rx.try_recv().unwrap();
        assert_eq!(answer.exit_status, Some(1), "{requester}");
        assert_eq!(
            answer.error_message.as_deref(),
            Some("cannot float the last tiled pane"),
            "{requester}"
        );
        assert!(!screen.core.tabs[&SHORT_TAB].pane_id_is_floating(&ONLY_PANE));
        assert!(
            drain_background_jobs(&jobs).iter().any(|job| matches!(
                job,
                BackgroundJob::DisplayPaneError(None, panes, message)
                    if panes == &[ONLY_PANE] && message == "cannot float the last tiled pane"
            )),
            "{requester}: the refusal is drawn on the pane"
        );
    }
}

/// The tab shrinks while a pane floats over it, so that the pane has no room to return to. The
/// refusal used to read as success, and the key seemed to do nothing.
#[test]
fn a_focused_floating_pane_without_room_to_embed_stays_and_the_refusal_is_reported() {
    for requester in [SHORT_TAB_CLIENT, ClientId::new(10)] {
        let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, false, false);
        let (to_jobs, jobs) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(to_jobs));
        new_tab(&mut screen, 1, SHORT_TAB);
        let tab = screen.core.tabs.get_mut(&SHORT_TAB).unwrap();
        tab.vertical_split(FOCUSED_PANE, None, None, SHORT_TAB_CLIENT, None, None)
            .unwrap();
        tab.toggle_pane_embed_or_floating(SHORT_TAB_CLIENT).unwrap();
        assert!(tab.pane_id_is_floating(&FOCUSED_PANE));
        tab.resize_whole_tab(Size { cols: 5, rows: 3 }).unwrap();
        drain_background_jobs(&jobs);

        let (tx, mut rx) = tokio::sync::oneshot::channel();
        assert!(crate::screen::thread_main::process_instruction(
            &mut screen,
            &mut Default::default(),
            ScreenInstruction::TogglePaneEmbedOrFloating {
                target: PaneTarget::Focused(requester),
                completion: Some(crate::route::NotificationEnd::new(tx)),
            },
        )
        .unwrap()
        .is_continue());

        let answer = rx.try_recv().unwrap();
        assert_eq!(answer.exit_status, Some(1), "{requester}");
        assert!(
            answer
                .error_message
                .is_some_and(|message| message.contains("not enough room to embed")),
            "{requester}"
        );
        let tab = &screen.core.tabs[&SHORT_TAB];
        assert!(tab.pane_id_is_floating(&FOCUSED_PANE), "{requester}");
        assert!(tab.are_floating_panes_visible(), "{requester}");
        assert_eq!(
            tab.get_active_pane_id(SHORT_TAB_CLIENT),
            Some(FOCUSED_PANE),
            "{requester}"
        );
        assert!(
            drain_background_jobs(&jobs).iter().any(|job| matches!(
                job,
                BackgroundJob::DisplayPaneError(None, panes, message)
                    if panes == &[FOCUSED_PANE] && message.contains("not enough room to embed")
            )),
            "{requester}: the refusal is drawn on the pane"
        );
    }
}

/// Only an attached client has a focused pane.
#[test]
fn floating_the_focused_pane_of_a_detached_session_is_reported() {
    let mut short = ShortTab::new();
    short.screen.remove_client(SHORT_TAB_CLIENT).unwrap();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    short.dispatch(ScreenInstruction::TogglePaneEmbedOrFloating {
        target: PaneTarget::Focused(ClientId::new(10)),
        completion: Some(crate::route::NotificationEnd::new(tx)),
    });

    let answer = rx.try_recv().unwrap();
    assert_eq!(answer.exit_status, Some(1));
    assert!(answer
        .error_message
        .is_some_and(|message| message.contains("no client is attached")));
    let tab = &short.screen.core.tabs[&SHORT_TAB];
    assert!(!tab.pane_id_is_floating(&FOCUSED_PANE));
}

#[test]
fn selected_panes_without_room_to_float_are_not_reported_as_ejected() {
    let mut short = ShortTab::new();
    short.dispatch(ScreenInstruction::FloatMultiplePanes(
        vec![FOCUSED_PANE],
        SHORT_TAB_CLIENT,
    ));
    short.assert_still_tiled_and_told_why("selected panes");
}

/// A new pane is another matter: nobody has used it yet, so its terminal is closed.
#[test]
fn a_new_floating_terminal_without_room_is_rejected_once() {
    let mut short = ShortTab::new();
    let terminal = TerminalId::new(3);
    short.state.terminal_placements.insert(terminal, 42);
    short
        .screen
        .place_new_pane(
            NewPaneRequest {
                new_pane_placement: NewPanePlacement::Floating(None),
                ..new_pane_request(
                    PaneId::Terminal(terminal),
                    ClientTabIndexOrPaneId::ClientId(SHORT_TAB_CLIENT),
                )
            },
            &mut Default::default(),
        )
        .unwrap();
    for _ in 0..2 {
        short.dispatch(ScreenInstruction::Render);
    }

    assert!(!short.screen.core.tabs[&SHORT_TAB].has_pane_with_pid(&PaneId::Terminal(terminal)));
    let placements: Vec<_> = short
        .pty_writer
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyWriteInstruction::TerminalPlaced {
                terminal_id,
                placement,
                ..
            } => Some((terminal_id, placement.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(placements, [(terminal, false)]);
}
