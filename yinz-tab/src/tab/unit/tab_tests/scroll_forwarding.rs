use super::*;
use yinz_types::keys::{BareKey, KeyWithModifier};
use yinz_types::mouse::MouseEvent;
use yinz_types::position::Position;

#[test]
pub fn scroll_terminal_up_forwards_sgr_when_pane_tracks_mouse() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        b"\x1b[?1000h\x1b[?1006h".to_vec(),
    )
    .unwrap();

    tab.scroll_terminal_up(crate::TerminalId::new(1)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(!writes.is_empty(), "expected at least one pty write");
    match &writes[0] {
        PtyWriteInstruction::Write(bytes, terminal_id, _) => {
            assert_eq!(*terminal_id, crate::TerminalId::new(1));
            let s = String::from_utf8_lossy(bytes);
            assert!(
                s.starts_with("\u{1b}[<64;"),
                "expected SGR wheel-up (button 64) prefix, got {s:?}"
            );
        },
        other => panic!("expected PtyWriteInstruction::Write, got {other:?}"),
    }
}

#[test]
pub fn scroll_terminal_down_forwards_sgr_when_pane_tracks_mouse() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);
    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        b"\x1b[?1000h\x1b[?1006h".to_vec(),
    )
    .unwrap();

    tab.scroll_terminal_down(crate::TerminalId::new(1)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(!writes.is_empty(), "expected at least one pty write");
    match &writes[0] {
        PtyWriteInstruction::Write(bytes, terminal_id, _) => {
            assert_eq!(*terminal_id, crate::TerminalId::new(1));
            let s = String::from_utf8_lossy(bytes);
            assert!(
                s.starts_with("\u{1b}[<65;"),
                "expected SGR wheel-down (button 65) prefix, got {s:?}"
            );
        },
        other => panic!("expected PtyWriteInstruction::Write, got {other:?}"),
    }
}

#[test]
pub fn scroll_terminal_up_emits_arrow_up_in_alt_mode_without_mouse() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);
    tab.handle_pty_bytes(crate::TerminalId::new(1), b"\x1b[?1049h".to_vec())
        .unwrap();

    tab.scroll_terminal_up(crate::TerminalId::new(1)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(!writes.is_empty(), "expected at least one pty write");
    match &writes[0] {
        PtyWriteInstruction::Write(bytes, terminal_id, _) => {
            assert_eq!(*terminal_id, crate::TerminalId::new(1));
            assert_eq!(bytes.as_slice(), b"\x1b[A");
        },
        other => panic!("expected PtyWriteInstruction::Write, got {other:?}"),
    }
}

#[test]
pub fn scroll_terminal_down_emits_arrow_down_in_alt_mode_without_mouse() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);
    tab.handle_pty_bytes(crate::TerminalId::new(1), b"\x1b[?1049h".to_vec())
        .unwrap();

    tab.scroll_terminal_down(crate::TerminalId::new(1)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(!writes.is_empty(), "expected at least one pty write");
    match &writes[0] {
        PtyWriteInstruction::Write(bytes, terminal_id, _) => {
            assert_eq!(*terminal_id, crate::TerminalId::new(1));
            assert_eq!(bytes.as_slice(), b"\x1b[B");
        },
        other => panic!("expected PtyWriteInstruction::Write, got {other:?}"),
    }
}

#[test]
pub fn scroll_terminal_up_walks_scrollback_in_regular_mode_no_pty_write() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);

    tab.scroll_terminal_up(crate::TerminalId::new(1)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(
        writes.is_empty(),
        "expected no pty writes in regular mode, got {writes:?}"
    );
}

#[test]
pub fn scroll_terminal_down_walks_scrollback_in_regular_mode_no_pty_write() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);

    tab.scroll_terminal_down(crate::TerminalId::new(1)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(
        writes.is_empty(),
        "expected no pty writes in regular mode, got {writes:?}"
    );
}

#[test]
pub fn scroll_terminal_up_nonexistent_pane_id_is_a_noop() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);

    tab.scroll_terminal_up(crate::TerminalId::new(999)).unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(writes.is_empty());
}

#[test]
pub fn scroll_terminal_down_nonexistent_pane_id_is_a_noop() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut tab = create_new_tab(size, true);
    let rx = install_pty_writer_capture(&mut tab);

    tab.scroll_terminal_down(crate::TerminalId::new(999))
        .unwrap();

    let writes = drain_pty_writer(&rx);
    assert!(writes.is_empty());
}

#[test]
fn accept_extracted_pane_takes_a_tiled_pane_in() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut source = create_new_tab(size, true);
    let mut destination = create_new_tab(size, true);
    source
        .vertical_split(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            crate::ClientId::new(1),
            None,
            None,
        )
        .unwrap();
    let pane = source
        .extract_pane(PaneId::Terminal(crate::TerminalId::new(2)), true)
        .unwrap();

    assert!(matches!(
        destination.accept_extracted_pane(pane, ExtractedPanePlacement::Tiled),
        AcceptedPane::Accepted
    ));
    assert!(destination.has_pane_with_pid(&PaneId::Terminal(crate::TerminalId::new(2))));
    assert!(!destination.pane_id_is_floating(&PaneId::Terminal(crate::TerminalId::new(2))));
}

#[test]
fn accept_extracted_pane_keeps_a_floating_pane_floating() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut source = create_new_tab(size, true);
    let mut destination = create_new_tab(size, true);
    source
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            false,
            NewPanePlacement::Floating(None),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    let pane = source
        .extract_pane(PaneId::Terminal(crate::TerminalId::new(2)), true)
        .unwrap();

    assert!(matches!(
        destination.accept_extracted_pane(pane, ExtractedPanePlacement::Floating),
        AcceptedPane::Accepted
    ));
    assert!(destination.pane_id_is_floating(&PaneId::Terminal(crate::TerminalId::new(2))));
}

/// A modal that moves between tabs has to arrive as a modal. Overlay-ness lives in the
/// collection the pane leaves, not on the pane, so it only survives the trip if the caller
/// reads the placement before extracting and hands it back in here.
#[test]
fn accept_extracted_pane_keeps_an_overlay_an_overlay() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut source = create_new_tab(size, true);
    let mut destination = create_new_tab(size, true);
    source
        .new_pane(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            false,
            false,
            NewPanePlacement::Overlay(OverlayPlacement::modal(None)),
            Some(crate::ClientId::new(1)),
            None,
        )
        .unwrap();
    // read before the extraction, which is what forgets it
    let placement = source.placement_for_extraction(PaneId::Terminal(crate::TerminalId::new(2)));
    assert!(matches!(placement, ExtractedPanePlacement::Overlay(..)));
    let pane = source
        .extract_pane(PaneId::Terminal(crate::TerminalId::new(2)), true)
        .unwrap();

    assert!(matches!(
        destination.accept_extracted_pane(pane, placement),
        AcceptedPane::Accepted
    ));
    assert!(destination.pane_is_overlay(PaneId::Terminal(crate::TerminalId::new(2))));
    assert!(
        destination
            .overlay_panes
            .is_modal(&PaneId::Terminal(crate::TerminalId::new(2))),
        "a modal arrives as a modal, not as a dismissible overlay"
    );
    assert!(
        !destination.are_floating_panes_visible(),
        "an overlay arriving does not raise the destination's floating layer"
    );
}

/// The whole reason this method exists: `add_tiled_pane` would drop the box here and
/// return `Ok(())`, destroying a pane that has already left the tab it came from.
#[test]
fn accept_extracted_pane_hands_the_pane_back_when_the_tab_is_full() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut source = create_new_tab(size, true);
    source
        .vertical_split(
            PaneId::Terminal(crate::TerminalId::new(2)),
            None,
            None,
            crate::ClientId::new(1),
            None,
            None,
        )
        .unwrap();
    let pane = source
        .extract_pane(PaneId::Terminal(crate::TerminalId::new(2)), true)
        .unwrap();

    // a tab too small to hold anything more than what it already has
    let mut destination = create_new_tab(Size { cols: 10, rows: 5 }, true);
    while destination.tiled_panes.has_room_for_new_pane(None) {
        let next = PaneId::Terminal(crate::TerminalId::new(
            destination.get_all_pane_ids().len() as u32 + 100,
        ));
        destination
            .vertical_split(next, None, None, crate::ClientId::new(1), None, None)
            .unwrap();
    }

    match destination.accept_extracted_pane(pane, ExtractedPanePlacement::Tiled) {
        AcceptedPane::NoRoom(pane) => assert_eq!(
            pane.pid(),
            PaneId::Terminal(crate::TerminalId::new(2)),
            "the pane comes back intact, so the caller can put it back"
        ),
        _ => panic!("a full tab must refuse the pane rather than swallow it"),
    }
    assert!(!destination.has_pane_with_pid(&PaneId::Terminal(crate::TerminalId::new(2))));
}

#[test]
fn suspended_input_resumes_only_the_addressed_terminal() {
    use crate::pty::PtyInstruction;
    use yinz_runtime::channels;
    let client = ClientId::new(1);
    let mut tab = create_new_tab(
        Size {
            cols: 120,
            rows: 20,
        },
        true,
    );
    let id = PaneId::Terminal(crate::TerminalId::new(2));
    tab.new_pane(
        id,
        None,
        None,
        false,
        false,
        NewPanePlacement::default(),
        Some(client),
        None,
    )
    .unwrap();
    let writer = install_pty_writer_capture(&mut tab);
    let (tx, pty) = channels::unbounded();
    tab.senders.to_pty = Some(SenderWithContext::new(tx));
    let (tx, screen) = channels::unbounded();
    tab.senders.to_screen = Some(SenderWithContext::new(tx));
    tab.set_pane_suspended(id, true).unwrap();
    for byte in *b"x\r " {
        tab.write_to_pane_id(&None, vec![byte], false, id, Some(client), None)
            .unwrap();
        if byte != b'x' {
            assert!(
                matches!(pty.try_recv().unwrap().0, PtyInstruction::ResumeSuspendedPane(target) if target == id)
            );
        }
        assert!(
            pty.try_recv().is_err() && writer.try_recv().is_err() && screen.try_recv().is_err()
        );
    }
    tab.set_pane_suspended(id, false).unwrap();
    tab.write_to_pane_id(&None, vec![b'x'], false, id, Some(client), None)
        .unwrap();
    assert!(
        matches!(writer.try_recv().unwrap().0, PtyWriteInstruction::Write(bytes, target, _) if bytes == b"x" && PaneId::Terminal(target) == id)
    );
}

/// The lines of the scrollback can take many more rows than their number, and every action that
/// goes to the top or to the bottom has to arrive. Output that waits is shown at the bottom.
#[test]
fn actions_to_the_top_and_to_the_bottom_cross_more_rows_than_the_scrollback_has_lines() {
    for action in ["active pane", "terminal ID", "pane ID", "clear scroll"] {
        let mut tab = create_new_tab(Size { cols: 22, rows: 6 }, true);
        let cols = tab
            .get_pane_with_id(QUEUE_PANE)
            .unwrap()
            .get_content_columns();
        // Three rows for each line.
        let lines = yinz_terminal::panes::scrollback::limit() - 100;
        let wrapped_line = [vec![b'X'; cols * 3], b"\r\n".to_vec()].concat();
        let output = [b"FIRST\r\n".to_vec(), wrapped_line.repeat(lines)].concat();
        tab.handle_pty_bytes(QUEUE_TERMINAL, output).unwrap();

        match action {
            "active pane" | "clear scroll" => {
                tab.scroll_active_terminal_to_top(QUEUE_CLIENT).unwrap()
            },
            "terminal ID" => tab.scroll_terminal_to_top(QUEUE_TERMINAL),
            _ => tab.scroll_to_top_by_pane_id(QUEUE_PANE).unwrap(),
        }
        let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
        assert!(viewport.starts_with("FIRST\n"), "{action}: {viewport}");
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"queued output".to_vec())
            .unwrap();
        assert_queued(&tab, action);

        match action {
            "active pane" => tab.scroll_active_terminal_to_bottom(QUEUE_CLIENT).unwrap(),
            "terminal ID" => tab.scroll_terminal_to_bottom(QUEUE_TERMINAL),
            "pane ID" => tab.scroll_to_bottom_by_pane_id(QUEUE_PANE).unwrap(),
            _ => assert!(tab.clear_active_terminal_scroll(QUEUE_CLIENT).unwrap()),
        }
        assert!(!queue_pane_is_scrolled(&tab), "{action}");
        assert!(!tab.terminal_output_paused(QUEUE_PANE), "{action}");
        let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
        assert_eq!(viewport.lines().last(), Some("queued output"), "{action}");
    }
}

const QUEUE_CLIENT: ClientId = ClientId::new(1);
const QUEUE_TERMINAL: TerminalId = TerminalId::new(1);
const QUEUE_PANE: PaneId = PaneId::Terminal(QUEUE_TERMINAL);

/// A tab whose pane shows the end of thirty shell prompts. "needle" is on the second and on the
/// last, which has no line break after it, so that its row is the bottom of the viewport.
fn tab_with_prompt_history() -> Tab {
    let mut tab = create_new_tab(Size { cols: 60, rows: 8 }, true);
    let history: Vec<String> = (0..30)
        .map(|line| {
            let word = if [1, 29].contains(&line) {
                "needle"
            } else {
                "command"
            };
            format!("\x1b]133;A\x07$ \x1b]133;B\x07{word} {line}")
        })
        .collect();
    tab.handle_pty_bytes(QUEUE_TERMINAL, history.join("\r\n").into_bytes())
        .unwrap();
    tab
}

fn queue_pane_is_scrolled(tab: &Tab) -> bool {
    tab.get_terminal(QUEUE_PANE).unwrap().is_scrolled()
}

fn assert_queued(tab: &Tab, what: &str) {
    assert!(queue_pane_is_scrolled(tab), "{what}: the pane is scrolled");
    assert!(
        tab.pending_vte_events.contains_key(&QUEUE_TERMINAL),
        "{what}: output waits while the pane is scrolled"
    );
}

/// What a scrolled pane holds back is parsed at once in the end, so its size has to be bounded and
/// not only the number of reads it came in.
#[test]
fn a_scrolled_pane_returns_to_the_bottom_when_it_holds_too_many_bytes() {
    let mut tab = tab_with_prompt_history();
    tab.scroll_terminal_up(QUEUE_TERMINAL).unwrap();
    // Null bytes print nothing.
    let mut output = vec![0; crate::tab::MAX_PENDING_VTE_BYTES / 2];
    tab.handle_pty_bytes(QUEUE_TERMINAL, output.clone())
        .unwrap();
    assert_queued(&tab, "half of the limit");
    output.extend(b" newest");
    tab.handle_pty_bytes(QUEUE_TERMINAL, output).unwrap();
    assert!(!queue_pane_is_scrolled(&tab));
    assert!(!tab.terminal_output_paused(QUEUE_PANE));
    let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
    assert_eq!(viewport.lines().last(), Some("$ needle 29 newest"));
}

/// Output that arrived while a pane was scrolled is older than anything that arrives after it, so
/// it has to be on screen as soon as the viewport is back at the bottom, whichever action brought
/// it there.
#[test]
fn every_action_that_reaches_the_bottom_shows_queued_output_before_newer_output() {
    let previous_prompts = |tab: &mut Tab| {
        for _ in 0..5 {
            tab.scroll_active_terminal_to_previous_prompt(QUEUE_CLIENT);
        }
    };
    let find_first_needle = |tab: &mut Tab| {
        tab.update_search_term(b"needle".to_vec(), QUEUE_CLIENT);
        tab.search_up(QUEUE_CLIENT);
        tab.search_up(QUEUE_CLIENT);
    };
    let below_the_pane = Position::new(40, 5);
    for action in [
        "next prompt",
        "alt+wheel down",
        "search down",
        "search up past the top",
        "keyboard selection",
        "mouse selection",
    ] {
        let mut tab = tab_with_prompt_history();
        match action {
            "search down" => find_first_needle(&mut tab),
            "search up past the top" => {
                tab.toggle_search_wrap(QUEUE_CLIENT);
                find_first_needle(&mut tab);
            },
            "keyboard selection" => {
                previous_prompts(&mut tab);
                tab.start_text_selection(QUEUE_CLIENT);
            },
            "mouse selection" => {
                previous_prompts(&mut tab);
                tab.handle_mouse_event(
                    &MouseEvent::new_left_press_event(Position::new(2, 5)),
                    QUEUE_CLIENT,
                )
                .unwrap();
            },
            _ => previous_prompts(&mut tab),
        }
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"\r\nFIRST\r\n".to_vec())
            .unwrap();
        assert_queued(&tab, action);

        let mut steps = 0;
        while queue_pane_is_scrolled(&tab) {
            assert_queued(&tab, action);
            steps += 1;
            assert!(
                steps < 100,
                "{action}: the viewport never reached the bottom"
            );
            match action {
                "next prompt" => tab.scroll_active_terminal_to_next_prompt(QUEUE_CLIENT),
                "alt+wheel down" => {
                    tab.handle_mouse_event(
                        &MouseEvent::new_alt_scroll_down_event(Position::new(3, 5)),
                        QUEUE_CLIENT,
                    )
                    .unwrap();
                },
                "search down" => tab.search_down(QUEUE_CLIENT),
                "search up past the top" => tab.search_up(QUEUE_CLIENT),
                "keyboard selection" => tab.move_text_selection(Direction::Down, QUEUE_CLIENT),
                _ => {
                    // A drag past the edge scrolls at most once per interval.
                    std::thread::sleep(std::time::Duration::from_millis(
                        crate::panes::terminal_pane::SELECTION_SCROLL_INTERVAL_MS,
                    ));
                    tab.handle_mouse_event(
                        &MouseEvent::new_left_motion_event(below_the_pane),
                        QUEUE_CLIENT,
                    )
                    .unwrap();
                },
            }
        }

        assert!(
            !tab.terminal_output_paused(QUEUE_PANE),
            "{action}: a pane at the bottom has no output waiting"
        );
        let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
        assert!(
            viewport.contains("FIRST"),
            "{action}: queued output is missing from the live viewport: {viewport}"
        );
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"SECOND\r\n".to_vec())
            .unwrap();
        tab.clear_active_terminal_scroll(QUEUE_CLIENT).unwrap();
        let transcript = tab.get_dump_terminal_screen(QUEUE_PANE, true).unwrap();
        assert!(
            transcript.trim_end().ends_with("needle 29\nFIRST\nSECOND"),
            "{action}: output is out of order: {transcript}"
        );
    }
}

/// Typing a search term pauses the output of a pane that has no history. Scrolling that pane to
/// the top leaves it at the bottom too.
#[test]
fn scrolling_a_pane_without_history_to_the_top_shows_queued_output() {
    for action in ["active pane", "terminal ID", "pane ID"] {
        let mut tab = create_new_tab(Size { cols: 60, rows: 8 }, true);
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"needle\r\n".to_vec())
            .unwrap();
        tab.update_search_term(b"needle".to_vec(), QUEUE_CLIENT);
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"FIRST\r\n".to_vec())
            .unwrap();
        assert_queued(&tab, action);

        match action {
            "active pane" => tab.scroll_active_terminal_to_top(QUEUE_CLIENT).unwrap(),
            "terminal ID" => tab.scroll_terminal_to_top(QUEUE_TERMINAL),
            _ => tab.scroll_to_top_by_pane_id(QUEUE_PANE).unwrap(),
        }

        assert!(!tab.terminal_output_paused(QUEUE_PANE), "{action}");
        let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
        assert_eq!(viewport.trim_end(), "needle\nFIRST", "{action}");
    }
}

/// A pane that grows until all of its text fits has nothing left to scroll back through, so its
/// output goes on without another action.
#[test]
fn a_scrolled_pane_that_grows_to_show_all_of_its_text_shows_queued_output() {
    let mut tab = create_new_tab(Size { cols: 60, rows: 8 }, true);
    let lines: String = (0..12).map(|line| format!("line {line}\r\n")).collect();
    tab.handle_pty_bytes(QUEUE_TERMINAL, lines.into_bytes())
        .unwrap();
    tab.scroll_to_top_by_pane_id(QUEUE_PANE).unwrap();
    tab.handle_pty_bytes(QUEUE_TERMINAL, b"FIRST\r\n".to_vec())
        .unwrap();
    for (rows, scrolled) in [(10, true), (30, false)] {
        tab.resize_whole_tab(Size { cols: 60, rows }).unwrap();
        let mut output = crate::output::Output::default();
        output.add_clients(
            &[QUEUE_CLIENT].into_iter().collect(),
            Default::default(),
            None,
        );
        tab.render(&mut output, None).unwrap();
        assert_eq!(queue_pane_is_scrolled(&tab), scrolled, "{rows} rows");
        assert_eq!(
            tab.terminal_output_paused(QUEUE_PANE),
            scrolled,
            "{rows} rows"
        );
    }
    let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
    assert!(viewport.starts_with("line 0\nline 1\n"), "{viewport}");
    assert!(
        viewport.trim_end().ends_with("line 11\nFIRST"),
        "{viewport}"
    );
}

/// Whatever moved the viewport, output that arrives at the bottom comes after what is queued. A
/// program that redraws a line in place ends up with the wrong screen otherwise.
#[test]
fn arriving_output_never_overtakes_queued_output() {
    let mut tab = tab_with_prompt_history();
    tab.scroll_active_terminal_up(QUEUE_CLIENT);
    tab.handle_pty_bytes(QUEUE_TERMINAL, b"\r\nstatus 10%\r\n".to_vec())
        .unwrap();
    tab.handle_pty_bytes(QUEUE_TERMINAL, b"\x1b[1A\x1b[2Kstatus 20%\r\n".to_vec())
        .unwrap();
    assert_queued(&tab, "status line");

    // Not through the tab, which would feed the queue itself.
    tab.get_terminal_mut(QUEUE_PANE).unwrap().scroll_down(1);
    for rest in ["\x1b[1A\x1b[2Kstatus 100%\r\n", "done\r\n"] {
        tab.handle_pty_bytes(QUEUE_TERMINAL, rest.as_bytes().to_vec())
            .unwrap();
    }

    let transcript = tab.get_dump_terminal_screen(QUEUE_PANE, true).unwrap();
    assert!(
        transcript
            .trim_end()
            .ends_with("needle 29\nstatus 100%\ndone"),
        "{transcript}"
    );
}

/// Output queued before a clear is part of what the clear erases. It is still parsed: a program
/// that entered the alternate screen meanwhile is on it, and a clear leaves that alone.
#[test]
fn clearing_a_scrolled_pane_clears_its_queued_output_too() {
    type Clear = fn(&mut Tab);
    let clears: [(&str, Clear); 2] = [
        ("active pane", |tab| {
            tab.clear_active_terminal_screen(QUEUE_CLIENT).unwrap()
        }),
        ("pane ID", |tab| tab.clear_screen_for_pane_id(QUEUE_PANE)),
    ];
    for (action, clear) in clears {
        let mut tab = tab_with_prompt_history();
        tab.scroll_active_terminal_up(QUEUE_CLIENT);
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"\r\nFIRST\r\n".to_vec())
            .unwrap();
        assert_queued(&tab, action);

        clear(&mut tab);
        assert!(!tab.terminal_output_paused(QUEUE_PANE), "{action}");
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"SECOND\r\n".to_vec())
            .unwrap();
        tab.clear_active_terminal_scroll(QUEUE_CLIENT).unwrap();
        let transcript = tab.get_dump_terminal_screen(QUEUE_PANE, true).unwrap();
        assert_eq!(transcript.trim_end(), "SECOND", "{action}");

        let mut tab = tab_with_prompt_history();
        tab.scroll_active_terminal_up(QUEUE_CLIENT);
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"\x1b[?1049h\x1b[Hfull screen".to_vec())
            .unwrap();
        clear(&mut tab);
        assert!(!tab.terminal_output_paused(QUEUE_PANE), "{action}");
        let viewport = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
        assert_eq!(viewport.trim_end(), "full screen", "{action}");
    }
}

/// The queue of a pane that is scrolled when its command is replaced belongs to the command that
/// exited, so none of it can appear in what the next one prints.
#[test]
fn a_restarted_command_does_not_print_the_queued_output_of_the_one_before() {
    for (action, kept) in [
        ("rerun", ""),
        ("replace", ""),
        ("replace and keep the scrollback", "needle 29\nFIRST\n"),
        ("drop to shell", ""),
    ] {
        let mut tab = tab_with_prompt_history();
        tab.scroll_active_terminal_up(QUEUE_CLIENT);
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"\r\nFIRST".to_vec())
            .unwrap();
        tab.hold_pane(QUEUE_PANE, Some(0), false, RunCommand::default());
        assert_queued(&tab, action);

        match action {
            "rerun" => assert!(tab.rerun_terminal_pane_with_id(QUEUE_TERMINAL, None)),
            "replace" | "replace and keep the scrollback" => {
                assert!(tab.run_command_in_pane_with_id(
                    QUEUE_TERMINAL,
                    RunCommand::default(),
                    action != "replace",
                ))
            },
            _ => {
                let esc = KeyWithModifier::new(BareKey::Esc);
                tab.write_to_pane_id(&Some(esc), vec![27], false, QUEUE_PANE, None, None)
                    .unwrap();
            },
        }

        assert!(!tab.terminal_output_paused(QUEUE_PANE), "{action}");
        tab.handle_pty_bytes(QUEUE_TERMINAL, b"SECOND".to_vec())
            .unwrap();
        let transcript = tab.get_dump_terminal_screen(QUEUE_PANE, true).unwrap();
        let expected = format!("{kept}SECOND");
        assert!(
            transcript.trim_end().ends_with(&expected)
                && transcript.matches("FIRST").count() == kept.matches("FIRST").count(),
            "{action}: {transcript}"
        );
    }
}

/// A query to the host terminal holds back the output behind it until the reply. If the user
/// scrolls meanwhile, that output waits like any other instead of being drawn into the history.
#[test]
fn output_held_back_by_a_host_query_stays_out_of_a_scrolled_viewport() {
    let mut tab = tab_with_prompt_history();
    tab.handle_pty_bytes(QUEUE_TERMINAL, b"\x1b[14t\r\nFIRST\r\n".to_vec())
        .unwrap();
    assert!(tab.get_terminal(QUEUE_PANE).unwrap().is_forward_paused());
    for _ in 0..4 {
        tab.scroll_active_terminal_up(QUEUE_CLIENT);
    }
    tab.handle_pty_bytes(QUEUE_TERMINAL, b"SECOND\r\n".to_vec())
        .unwrap();
    let reading = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();

    tab.resume_pane_after_forward(QUEUE_TERMINAL, vec![])
        .unwrap();
    assert_queued(&tab, "resumed pane");
    assert_eq!(
        tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap(),
        reading
    );

    tab.scroll_active_terminal_to_bottom(QUEUE_CLIENT).unwrap();
    let transcript = tab.get_dump_terminal_screen(QUEUE_PANE, true).unwrap();
    assert!(
        transcript.trim_end().ends_with("needle 29\nFIRST\nSECOND"),
        "{transcript}"
    );
}

/// The text of a styled dump, which has no control sequences but SGR.
fn without_styles(dump: &str) -> String {
    let mut parts = dump.split("\x1b[");
    let before = parts.next().unwrap_or_default();
    let after = parts.map(|part| part.split_once('m').expect("only styles in a dump").1);
    std::iter::once(before).chain(after).collect()
}

/// `agent read` and `dump-screen --full` return what a pane has printed, also while somebody reads
/// further up. They leave that reader where they are, and the output still arrives once for them.
#[test]
fn a_full_dump_of_a_scrolled_pane_includes_its_queued_output() {
    type Dump = fn(&mut Tab) -> String;
    let dumps: [(&str, Dump); 4] = [
        ("pane ID", |tab| {
            tab.get_dump_terminal_screen(QUEUE_PANE, true).unwrap()
        }),
        ("pane ID with styles", |tab| {
            tab.get_dump_with_ansi_terminal_screen(QUEUE_PANE, true)
                .unwrap()
        }),
        ("active pane", |tab| {
            tab.get_dump_active_terminal_screen(QUEUE_CLIENT, true)
        }),
        ("active pane with styles", |tab| {
            tab.get_dump_with_ansi_active_terminal_screen(QUEUE_CLIENT, true)
        }),
    ];
    for (name, dump) in dumps {
        let mut tab = tab_with_prompt_history();
        tab.scroll_active_terminal_up_page(QUEUE_CLIENT);
        let shown = tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap();
        for output in ["\r\nstatus 10%", "\r\x1b[2Kstatus 100%\r\n", "QUESTION?"] {
            tab.handle_pty_bytes(QUEUE_TERMINAL, output.as_bytes().to_vec())
                .unwrap();
        }
        assert_queued(&tab, name);

        let first = dump(&mut tab);
        let text = without_styles(&first);
        assert!(
            text.contains("needle 29\nstatus 100%\nQUESTION?"),
            "{name}: the dump ends before the output that waits: {text}"
        );
        assert_eq!(dump(&mut tab), first, "{name}: a second dump differs");
        assert!(queue_pane_is_scrolled(&tab), "{name}: the dump scrolled");
        assert_eq!(
            tab.get_dump_terminal_screen(QUEUE_PANE, false).unwrap(),
            shown,
            "{name}: the dump moved the viewport"
        );

        tab.clear_active_terminal_scroll(QUEUE_CLIENT).unwrap();
        assert_eq!(dump(&mut tab), first, "{name}: at the bottom");
    }
}

#[test]
fn queued_theme_observations_follow_shell_bytes_and_own_only_direct_output() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use yinz_types::agent::theme::*;
    use yinz_types::codex_terminal_colors::terminal_colors;

    let managed = r#"{"version":1,"provider":"claude","provider_version":"fixture","theme":"dark",
        "provenance":[],"availability":"Available","collisions":[],"definitions":[]}"#;
    let marker = |suffix: &str, snapshot: &str| {
        let encoded = STANDARD.encode(format!(
            r#"{{"version":1,"launch_id":"managed","snapshot":{snapshot}}}"#
        ));
        format!("\x1b]777;yinz-agent-theme{suffix};{encoded}\x1b\\").into_bytes()
    };
    let direct = |resolved: bool| {
        let mut snapshot = AgentThemeSnapshot::pending("codex");
        snapshot.availability = Availability::Available;
        snapshot.theme = "direct".into();
        Some(DetectedAgentTheme {
            launch_id: "detected:next".into(),
            provider: "codex".into(),
            snapshot: resolved.then_some(snapshot),
        })
    };
    for pause in [false, true] {
        for forward in [false, true] {
            for early in [false, true] {
                let mut tab = tab_with_prompt_history();
                let rx = install_pty_writer_capture(&mut tab);
                tab.handle_pty_bytes(QUEUE_TERMINAL, marker("", managed))
                    .unwrap();
                tab.scroll_active_terminal_up(QUEUE_CLIENT);
                if pause {
                    tab.handle_pty_bytes(QUEUE_TERMINAL, marker("-pause", managed))
                        .unwrap();
                }
                tab.handle_pty_bytes(QUEUE_TERMINAL, marker("", "null"))
                    .unwrap();
                if forward {
                    tab.handle_pty_bytes(QUEUE_TERMINAL, b"\x1b[?996n".to_vec())
                        .unwrap();
                }
                tab.handle_pty_bytes(QUEUE_TERMINAL, b"\r\n\x1b[32mSHELL\x1b]10;?;?\x07".to_vec())
                    .unwrap();
                tab.handle_detected_agent_theme(QUEUE_TERMINAL, direct(false))
                    .unwrap();
                tab.handle_pty_bytes(
                    QUEUE_TERMINAL,
                    b"\x1b]10;#112233;#445566\x07\x1b]10;?;?\x07EARLY".to_vec(),
                )
                .unwrap();
                if early {
                    tab.handle_detected_agent_theme(QUEUE_TERMINAL, direct(true))
                        .unwrap();
                }
                assert_queued(&tab, "before replay");
                assert!(tab
                    .get_dump_terminal_screen(QUEUE_PANE, true)
                    .unwrap()
                    .contains("SHELLEARLY"));
                tab.scroll_active_terminal_to_bottom(QUEUE_CLIENT).unwrap();
                if forward {
                    assert!(tab.get_terminal(QUEUE_PANE).unwrap().is_forward_paused());
                    tab.resume_pane_after_forward(QUEUE_TERMINAL, vec![])
                        .unwrap();
                }
                if !early {
                    tab.handle_detected_agent_theme(QUEUE_TERMINAL, direct(true))
                        .unwrap();
                }
                tab.handle_pty_bytes(QUEUE_TERMINAL, b"LATE".to_vec())
                    .unwrap();
                let (text, handoff) = tab
                    .get_terminal(QUEUE_PANE)
                    .unwrap()
                    .serialize_handoff(None, 100_000)
                    .unwrap();
                let handoff = handoff.unwrap();
                let active = handoff.active.unwrap();
                assert_eq!(active.launch_id, "detected:next");
                let snapshot = &handoff.snapshots[active.palette];
                assert_eq!(snapshot.theme, "direct");
                assert_eq!(
                    terminal_colors(snapshot),
                    [(10, Some((17, 34, 51))), (11, Some((68, 85, 102)))]
                );
                let palette = |label: &str| {
                    let offset = text.find(label).unwrap();
                    handoff
                        .associations
                        .iter()
                        .rev()
                        .find(|a| a.offset <= offset)
                        .and_then(|a| a.palette)
                };
                assert_eq!(palette("SHELL"), None);
                assert_eq!(palette("EARLY"), Some(active.palette));
                assert_eq!(palette("LATE"), Some(active.palette));
                assert!(drain_pty_writer(&rx).iter().any(|msg| matches!(msg,
                    PtyWriteInstruction::RetainAgentTheme(_, event) if event.snapshot.as_ref() == Some(snapshot)
                )));

                tab.scroll_active_terminal_up(QUEUE_CLIENT);
                tab.handle_pty_bytes(QUEUE_TERMINAL, b"LAST".to_vec())
                    .unwrap();
                tab.handle_detected_agent_theme(QUEUE_TERMINAL, None)
                    .unwrap();
                tab.handle_detected_agent_theme(QUEUE_TERMINAL, direct(true))
                    .unwrap();
                tab.handle_pty_bytes(QUEUE_TERMINAL, b"AFTER".to_vec())
                    .unwrap();
                tab.scroll_active_terminal_to_bottom(QUEUE_CLIENT).unwrap();
                let (_, handoff) = tab
                    .get_terminal(QUEUE_PANE)
                    .unwrap()
                    .serialize_handoff(None, 100_000)
                    .unwrap();
                assert!(handoff.unwrap().active.is_none());
            }
        }
    }
}

/// A trackpad's count moves everything by that many steps. A notch, which is also what older
/// windows and terminals send, is three lines or keys but one report.
#[test]
fn a_wheel_event_scrolls_by_its_count_and_a_notch_by_three_lines() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let pane = PaneId::Terminal(crate::TerminalId::new(1));
    let event = |up: bool, wheel_lines| MouseEvent {
        wheel_lines,
        ..if up {
            MouseEvent::new_scroll_up_event(Position::new(5, 5))
        } else {
            MouseEvent::new_scroll_down_event(Position::new(5, 5))
        }
    };
    let written = |setup: &[u8], event: MouseEvent| {
        let mut tab = create_new_tab(size, true);
        let rx = install_pty_writer_capture(&mut tab);
        tab.handle_pty_bytes(crate::TerminalId::new(1), setup.to_vec())
            .unwrap();
        tab.handle_mouse_event(&event, ClientId::new(1)).unwrap();
        let bytes: Vec<u8> = drain_pty_writer(&rx)
            .into_iter()
            .flat_map(|write| match write {
                PtyWriteInstruction::Write(bytes, ..) => bytes,
                other => panic!("expected a write, got {other:?}"),
            })
            .collect();
        String::from_utf8(bytes).unwrap()
    };
    for (lines, keys, reports) in [(0, 3, 1), (1, 1, 1), (5, 5, 5), (20, 20, 20)] {
        for (up, arrow, button) in [(true, "\x1b[A", 64), (false, "\x1b[B", 65)] {
            assert_eq!(
                written(b"\x1b[?1049h", event(up, lines)),
                arrow.repeat(keys),
                "{lines}"
            );
            let got = written(b"\x1b[?1000h\x1b[?1006h", event(up, lines));
            let report = format!("\x1b[<{button};");
            assert_eq!(got.matches(&report).count(), reports, "{lines}: {got:?}");
            assert_eq!(got.matches('\x1b').count(), reports, "{lines}: {got:?}");
        }
    }

    let mut tab = create_new_tab(size, true);
    tab.handle_pty_bytes(crate::TerminalId::new(1), b"line\r\n".repeat(100))
        .unwrap();
    for (up, lines, offset) in [
        (true, 0, 3),
        (true, 1, 4),
        (true, 7, 11),
        (false, 2, 9),
        (false, 0, 6),
        (false, 20, 0),
    ] {
        tab.handle_mouse_event(&event(up, lines), ClientId::new(1))
            .unwrap();
        let (now, _) = tab
            .get_pane_with_id(pane)
            .unwrap()
            .viewport_scroll_state()
            .unwrap();
        assert_eq!(now, offset, "{up} {lines}");
    }
}
