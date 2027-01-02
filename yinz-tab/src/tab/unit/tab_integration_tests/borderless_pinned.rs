use super::*;
use yinz_types::pane_size::Offset;

#[test]
fn borderless_floating_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let mut output = Output::default();

    // Create borderless floating pane
    let coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(10)),
        y: Some(PercentOrFixed::Fixed(5)),
        width: Some(PercentOrFixed::Fixed(50)),
        height: Some(PercentOrFixed::Fixed(10)),
        pinned: None,
        borderless: Some(true),
    };

    tab.new_floating_pane(
        new_pane_id,
        None,
        None,
        false,
        true,
        Some(coordinates),
        None,
    )
    .unwrap();

    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        Vec::from("\n\n\n                   I am borderless".as_bytes()),
    )
    .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn borderless_pane_content_fills_edges() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab(size, ModeInfo::default());
    let new_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let mut output = Output::default();

    let coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(10)),
        y: Some(PercentOrFixed::Fixed(5)),
        width: Some(PercentOrFixed::Fixed(30)),
        height: Some(PercentOrFixed::Fixed(5)),
        pinned: None,
        borderless: Some(true),
    };

    tab.new_floating_pane(
        new_pane_id,
        None,
        None,
        false,
        true,
        Some(coordinates),
        None,
    )
    .unwrap();

    // Fill with X's to verify content reaches edges
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        Vec::from("XXXXXXXXXXXXXXXXXXXXXXXXXXXXXX\r\nXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX\r\nXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX\r\nXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX\r\nXXXXXXXXXXXXXXXXXXXXXXXXXXXXXX".as_bytes()),
    )
    .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn borderless_pinned_floating_pane() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab(size, ModeInfo::default());
    let borderless_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let mut output = Output::default();

    let coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(30)),
        y: Some(PercentOrFixed::Fixed(5)),
        width: Some(PercentOrFixed::Fixed(60)),
        height: Some(PercentOrFixed::Fixed(8)),
        pinned: Some(true),
        borderless: Some(true),
    };

    tab.new_floating_pane(
        borderless_pane_id,
        None,
        None,
        false,
        true,
        Some(coordinates),
        None,
    )
    .unwrap();

    // Toggle floating panes off to test pinned behavior
    tab.toggle_floating_panes(Some(client_id), None, None)
        .unwrap();

    tab.handle_pty_bytes(
        crate::TerminalId::new(1),
        Vec::from("Content behind pinned pane".as_bytes()),
    )
    .unwrap();

    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        Vec::from("\n\nPinned borderless pane".as_bytes()),
    )
    .unwrap();

    tab.render(&mut output, None).unwrap();
    let snapshot = take_snapshot(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert_snapshot!(snapshot);
}

#[test]
fn cursor_hidden_when_floating_pane_is_under_pinned_pane() {
    // Test that cursor is correctly hidden when focused on a floating pane that's under a pinned pane
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();

    // Create first floating pane (will be underneath)
    let bottom_pane_coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(10)),
        y: Some(PercentOrFixed::Fixed(5)),
        width: Some(PercentOrFixed::Fixed(40)),
        height: Some(PercentOrFixed::Fixed(10)),
        pinned: Some(false),
        borderless: Some(false),
    };

    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        Some(bottom_pane_coordinates),
        None,
    )
    .unwrap();

    // Create overlapping pinned pane on top
    let top_pane_coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(15)),
        y: Some(PercentOrFixed::Fixed(6)),
        width: Some(PercentOrFixed::Fixed(30)),
        height: Some(PercentOrFixed::Fixed(8)),
        pinned: Some(true),
        borderless: Some(false),
    };

    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        Some(top_pane_coordinates),
        None,
    )
    .unwrap();

    // Add some text to both panes so we can see them
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        Vec::from("Bottom floating pane".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(3),
        Vec::from("Top pinned pane".as_bytes()),
    )
    .unwrap();

    // Explicitly focus the bottom floating pane (PaneId::Terminal(TerminalId::new(2)))
    // Use move_focus_left to switch from pane 3 to pane 2
    tab.move_focus_left(client_id).unwrap();

    // Render
    tab.render(&mut output, None).unwrap();
    let (_snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // The cursor should be hidden because the focused pane (2) is under the pinned pane (3)
    // and the cursor position falls within the overlapping area
    assert_eq!(
        cursor_coordinates, None,
        "Cursor should be hidden when focused floating pane is under a pinned pane that covers it"
    );
}

#[test]
fn hidden_panes_do_not_inflate_overlay_cursor_z_index() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();
    let hidden_pane_id = PaneId::Terminal(crate::TerminalId::new(2));
    let overlay_pane_id = PaneId::Terminal(crate::TerminalId::new(3));
    let pinned_pane_id = PaneId::Terminal(crate::TerminalId::new(4));
    let coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(10)),
        y: Some(PercentOrFixed::Fixed(5)),
        width: Some(PercentOrFixed::Fixed(30)),
        height: Some(PercentOrFixed::Fixed(8)),
        ..Default::default()
    };

    tab.new_floating_pane(
        hidden_pane_id,
        None,
        None,
        false,
        true,
        Some(coordinates.clone()),
        None,
    )
    .unwrap();
    tab.new_pane(
        overlay_pane_id,
        None,
        None,
        false,
        true,
        NewPanePlacement::Overlay(OverlayPlacement::dismissible(Some(
            FloatingPaneCoordinates {
                ..coordinates.clone()
            },
        ))),
        Some(client_id),
        None,
    )
    .unwrap();
    tab.new_floating_pane(
        pinned_pane_id,
        None,
        None,
        false,
        true,
        Some(FloatingPaneCoordinates {
            pinned: Some(true),
            ..coordinates
        }),
        None,
    )
    .unwrap();
    tab.hide_floating_panes();

    // the hidden pane is in neither occlusion stack, so it cannot push anything drawn above it
    // further down the flat list `Output` clips against
    assert_eq!(
        tab.floating_panes.rendered_pane_ids(),
        vec![pinned_pane_id],
        "a hidden floating pane is not drawn; the pinned one still is"
    );
    assert_eq!(tab.floating_panes.get_pane_z_index(hidden_pane_id), None);
    assert_eq!(tab.floating_panes.get_pane_z_index(pinned_pane_id), Some(0));
    assert_eq!(tab.overlay_panes.rendered_pane_ids(), vec![overlay_pane_id]);
    assert_eq!(tab.overlay_panes.get_pane_z_index(overlay_pane_id), Some(0));

    tab.render(&mut output, None).unwrap();
    let (_, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );
    assert!(
        cursor_coordinates.is_some(),
        "the overlay is drawn above the pinned pane that covers it, so its cursor is visible"
    );
}

#[test]
fn cursor_visible_when_pinned_pane_is_focused() {
    // Test that cursor is visible when focused on a pinned pane that's on top
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let client_id = ClientId::new(1);
    let mut tab = create_new_tab(size, ModeInfo::default());
    let mut output = Output::default();

    // Create first floating pane (will be underneath)
    let bottom_pane_coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(10)),
        y: Some(PercentOrFixed::Fixed(5)),
        width: Some(PercentOrFixed::Fixed(40)),
        height: Some(PercentOrFixed::Fixed(10)),
        pinned: Some(false),
        borderless: Some(false),
    };

    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(2)),
        None,
        None,
        false,
        true,
        Some(bottom_pane_coordinates),
        None,
    )
    .unwrap();

    // Create overlapping pinned pane on top
    let top_pane_coordinates = FloatingPaneCoordinates {
        x: Some(PercentOrFixed::Fixed(15)),
        y: Some(PercentOrFixed::Fixed(6)),
        width: Some(PercentOrFixed::Fixed(30)),
        height: Some(PercentOrFixed::Fixed(8)),
        pinned: Some(true),
        borderless: Some(false),
    };

    tab.new_floating_pane(
        PaneId::Terminal(crate::TerminalId::new(3)),
        None,
        None,
        false,
        true,
        Some(top_pane_coordinates),
        None,
    )
    .unwrap();

    // Add some text to both panes
    tab.handle_pty_bytes(
        crate::TerminalId::new(2),
        Vec::from("Bottom floating pane".as_bytes()),
    )
    .unwrap();
    tab.handle_pty_bytes(
        crate::TerminalId::new(3),
        Vec::from("Top pinned pane".as_bytes()),
    )
    .unwrap();

    // The pinned pane should be focused by default (last created)
    // Render
    tab.render(&mut output, None).unwrap();
    let (_snapshot, cursor_coordinates) = take_snapshot_and_cursor_position(
        output.serialize().unwrap().get(&client_id).unwrap(),
        size.rows,
        size.cols,
        Palette::default(),
    );

    // The cursor should be visible because the focused pane is the pinned pane on top
    assert!(
        cursor_coordinates.is_some(),
        "Cursor should be visible when focused on pinned pane that's on top"
    );
}

/// The left of two tiled panes, or a floating pane, loses its border and gets it back. Each time
/// its content must sit where the frame style puts it, and its process must hear the new size.
#[test]
fn changing_a_border_resizes_the_process_and_follows_the_frame_style() {
    let separator = Offset::shift(0, 1);
    let title_and_separator = Offset::shift_right_top_and_bottom(1, 1, 0);
    for (style, floating, bordered, borderless) in [
        (
            PaneFrameStyle::Full,
            false,
            Offset::frame(1),
            Offset::default(),
        ),
        (
            PaneFrameStyle::Titles,
            false,
            title_and_separator,
            separator,
        ),
        // Without frames a border changes nothing, so the size stays as well.
        (PaneFrameStyle::None, false, separator, separator),
        (
            PaneFrameStyle::Full,
            true,
            Offset::frame(1),
            Offset::default(),
        ),
        (
            PaneFrameStyle::Titles,
            true,
            Offset::frame(1),
            Offset::default(),
        ),
    ] {
        let (tx, rx) = channels::unbounded();
        let mut tab = create_new_tab_with_mock_pty_writer(
            Size {
                cols: 120,
                rows: 30,
            },
            ModeInfo::default(),
            SenderWithContext::new(tx),
        );
        tab.set_pane_frames(style);
        let id = crate::TerminalId::new(if floating { 2 } else { 1 });
        let other = PaneId::Terminal(crate::TerminalId::new(2));
        if floating {
            tab.new_floating_pane(other, None, None, false, true, None, None)
                .unwrap();
        } else {
            tab.vertical_split(other, None, None, TEST_TAB_CLIENT, None, None)
                .unwrap();
        }
        let pane_id = PaneId::Terminal(id);
        let content_offset =
            |tab: &Tab| tab.get_pane_with_id(pane_id).unwrap().get_content_offset();
        assert_eq!(content_offset(&tab), bordered, "{style:?}, {floating}");

        for toggle in [true, false] {
            for (is_borderless, offset) in [(true, borderless), (false, bordered)] {
                let _ = rx.try_iter().count();
                if toggle {
                    tab.toggle_pane_borderless(&pane_id).unwrap();
                } else {
                    tab.set_pane_borderless(&pane_id, is_borderless).unwrap();
                }
                let case = format!("{style:?}, {floating}, {toggle}, {is_borderless}");
                let pane = tab.get_pane_with_id(pane_id).unwrap();
                assert_eq!(pane.borderless(), is_borderless, "{case}");
                assert_eq!(content_offset(&tab), offset, "{case}");
                let sent = rx
                    .try_iter()
                    .filter_map(|(msg, _)| match msg {
                        PtyWriteInstruction::ResizePty(target, cols, rows, ..) if target == id => {
                            Some((cols, rows))
                        },
                        _ => None,
                    })
                    .last();
                let size = pane.pty_size(None);
                assert_eq!(sent, Some((size.cols, size.rows)), "{case}");
            }
        }
    }
}

/// A program is not told of a size that changes and changes back, so a border that leaves the size
/// alone must leave the margins and the cursor of a full-screen program alone as well.
#[test]
fn a_border_that_keeps_the_size_keeps_the_margins_and_cursor() {
    for (style, floating, fullscreen_covers_ui, borderless) in [
        (PaneFrameStyle::Titles, false, None, false),
        (PaneFrameStyle::None, false, None, true),
        (PaneFrameStyle::None, false, None, false),
        (PaneFrameStyle::Titles, true, Some(false), false),
        (PaneFrameStyle::Full, false, Some(true), false),
        (PaneFrameStyle::Full, true, Some(true), false),
    ] {
        let case = format!("{style:?}, {floating}, {fullscreen_covers_ui:?}, {borderless}");
        let screen = |change_border: bool| {
            let mut tab = create_new_tab(
                Size {
                    cols: 120,
                    rows: 30,
                },
                ModeInfo::default(),
            );
            tab.set_pane_frames(style);
            let id = crate::TerminalId::new(if floating { 2 } else { 1 });
            let pane_id = PaneId::Terminal(id);
            let other = PaneId::Terminal(crate::TerminalId::new(2));
            if floating {
                tab.new_floating_pane(other, None, None, false, true, None, None)
                    .unwrap();
            } else {
                tab.vertical_split(other, None, None, TEST_TAB_CLIENT, None, None)
                    .unwrap();
            }
            if let Some(covers_ui) = fullscreen_covers_ui {
                tab.toggle_fullscreen_of(pane_id, covers_ui);
            }
            let rows = tab.get_pane_with_id(pane_id).unwrap().pty_size(None).rows;
            let mut program = String::from("\x1b[?1049h");
            for row in 1..=rows {
                program.push_str(&format!("\x1b[{row};1Hrow {row}"));
            }
            program.push_str(&format!("\x1b[2;5r\x1b[{rows};8H"));
            tab.handle_pty_bytes(id, program.into_bytes()).unwrap();

            if change_border {
                let offset = tab.get_pane_with_id(pane_id).unwrap().get_content_offset();
                tab.set_pane_borderless(&pane_id, borderless).unwrap();
                let pane = tab.get_pane_with_id(pane_id).unwrap();
                assert_eq!(pane.borderless(), borderless, "{case}");
                assert_eq!(pane.get_content_offset(), offset, "{case}");
            }
            // Written where the cursor was left, then scrolled at the bottom margin.
            tab.handle_pty_bytes(id, b"here\x1b[5;1H\nscrolled".to_vec())
                .unwrap();
            tab.get_pane_with_id(pane_id)
                .unwrap()
                .dump_screen(false, None)
        };
        let untouched = screen(false);
        assert!(untouched.contains("here"), "{case}: {untouched}");
        assert!(!untouched.contains("row 2\n"), "{case}: {untouched}");
        assert_eq!(screen(true), untouched, "{case}");
    }
}

/// The open member of a floating stack list keeps rows for the headers above it. A border change
/// must not take them away and give them back: its program would not hear of it, but lose its
/// margins.
#[test]
fn a_border_change_keeps_the_margins_of_a_floating_stack_member() {
    let screen = |change: Option<(bool, bool)>| {
        let mut tab = super::stack_list_headers::stack_tab(
            Size { cols: 80, rows: 40 },
            true,
            PaneFrameStyle::Full,
        );
        let other = PaneId::Terminal(crate::TerminalId::new(9));
        tab.new_floating_pane(other, None, None, false, true, None, None)
            .unwrap();
        let member = tab.stack_lists.values().next().unwrap().visible;
        let PaneId::Terminal(id) = member else {
            panic!("the open member is a terminal");
        };
        tab.render(&mut Output::default(), None).unwrap();
        let rows = tab.get_pane_with_id(member).unwrap().pty_size(None).rows;
        let offset = tab.get_pane_with_id(member).unwrap().get_content_offset();
        let mut program = String::from("\x1b[?1049h");
        for row in 1..=rows {
            program.push_str(&format!("\x1b[{row};1Hrow {row}"));
        }
        program.push_str("\x1b[2;5r");
        tab.handle_pty_bytes(id, program.into_bytes()).unwrap();

        if let Some((of_member, borderless)) = change {
            let changed = if of_member { member } else { other };
            tab.set_pane_borderless(&changed, borderless).unwrap();
            tab.render(&mut Output::default(), None).unwrap();
            let pane = tab.get_pane_with_id(member).unwrap();
            assert_eq!(pane.get_content_offset(), offset, "{change:?}");
        }
        tab.handle_pty_bytes(id, b"\x1b[5;1H\nscrolled".to_vec())
            .unwrap();
        tab.get_pane_with_id(member)
            .unwrap()
            .dump_screen(false, None)
    };
    let untouched = screen(None);
    assert!(!untouched.contains("row 2\n"), "{untouched}");
    for change in [(false, true), (false, false), (true, false)] {
        assert_eq!(screen(Some(change)), untouched, "{change:?}");
    }
}
