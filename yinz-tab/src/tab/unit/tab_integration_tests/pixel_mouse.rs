//! Mouse reports in pixels (mode 1016) for panes beside and above others.
use super::*;
use yinz_types::pointer::PointerOffset;
use yinz_types::structured_render::CellDensity;

const CLIENT: ClientId = TEST_TAB_CLIENT;
const TILED: PaneId = PaneId::Terminal(TerminalId::new(1));
const FLOATING: PaneId = PaneId::Terminal(TerminalId::new(2));
const SIZE: Size = Size { cols: 80, rows: 24 };
/// The cell that clients measure in, and the one that the programs have.
const CELL: (u16, u16) = (8, 16);
const DENSITY: CellDensity = CellDensity {
    normal: CELL,
    cell: (4, 8),
};

type Writes = Receiver<(PtyWriteInstruction, ErrorContext)>;

/// A framed shell under a focused floating one. Both track all motion in pixels.
fn shells() -> (Tab, Writes) {
    let (sender, writes) = channels::unbounded();
    let mut tab = create_new_tab_with_mock_pty_writer(
        SIZE,
        ModeInfo::default(),
        SenderWithContext::new(sender),
    );
    tab.set_pane_frames(PaneFrameStyle::Full);
    tab.toggle_floating_panes(Some(CLIENT), None, None).unwrap();
    tab.new_pane(
        FLOATING,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(CLIENT),
        None,
    )
    .unwrap();
    for id in [TILED, FLOATING] {
        tab.set_pane_density(id, Some(DENSITY)).unwrap();
        print(&mut tab, id, "\x1b[?1003;1016h");
    }
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(FLOATING));
    (tab, writes)
}

fn print(tab: &mut Tab, id: PaneId, bytes: &str) {
    let PaneId::Terminal(id) = id else { panic!() };
    tab.handle_pty_bytes(id, bytes.as_bytes().to_vec()).unwrap();
}

fn focus_tiled(tab: &mut Tab) {
    tab.hide_floating_panes();
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(TILED));
}

/// Where in the tab a cell of the pane's content is.
fn cell_of(tab: &Tab, id: PaneId, (x, y): (usize, usize)) -> Position {
    let pane = tab.get_pane_with_id(id).unwrap();
    Position::new(
        (pane.get_content_y() + y) as i32,
        (pane.get_content_x() + x) as u16,
    )
}

fn offset(at: (u16, u16)) -> Option<PointerOffset> {
    Some(PointerOffset::new(at, CELL).unwrap())
}

fn written(writes: &Writes) -> Vec<(TerminalId, String)> {
    writes
        .try_iter()
        .filter_map(|(write, _)| match write {
            PtyWriteInstruction::Write(bytes, id, _) => {
                Some((id, String::from_utf8(bytes).unwrap()))
            },
            _ => None,
        })
        .collect()
}

fn reported(writes: &Writes, id: PaneId) -> Vec<String> {
    let written = written(writes);
    assert!(written.iter().all(|(to, _)| PaneId::Terminal(*to) == id));
    written.into_iter().map(|(_, report)| report).collect()
}

fn send(tab: &mut Tab, event: MouseEvent, offset: Option<PointerOffset>) {
    tab.handle_grid_mouse(&event, CLIENT, None, None, offset)
        .unwrap();
}

#[test]
fn every_mouse_report_counts_pixels_from_the_panes_own_content() {
    for id in [FLOATING, TILED] {
        let (mut tab, writes) = shells();
        if id == TILED {
            focus_tiled(&mut tab);
        }
        let pane = tab.get_pane_with_id(id).unwrap();
        // The frame and the place of the floating pane are no part of the report.
        assert!(pane.get_content_x() > 0 && pane.get_content_y() > 0);
        written(&writes);
        let at = cell_of(&tab, id, (5, 2));
        let events = [
            (MouseEvent::new_buttonless_motion(at), "\x1b[<35;24;23M"),
            (MouseEvent::new_left_press_event(at), "\x1b[<0;24;23M"),
            (MouseEvent::new_left_motion_event(at), "\x1b[<32;24;23M"),
            (MouseEvent::new_left_release_event(at), "\x1b[<0;24;23m"),
            (MouseEvent::new_middle_press_event(at), "\x1b[<1;24;23M"),
            (MouseEvent::new_middle_release_event(at), "\x1b[<1;24;23m"),
            (MouseEvent::new_scroll_up_event(at), "\x1b[<64;24;23M"),
            (MouseEvent::new_scroll_down_event(at), "\x1b[<65;24;23M"),
            (MouseEvent::new_alt_scroll_up_event(at), "\x1b[<72;24;23M"),
        ];
        // Measured in 8x16 and reported in the 4x8 that the PTY has. A client without an offset
        // points at the middle of the cell.
        for (offset, pixel) in [(offset((7, 13)), "24;23"), (None, "23;21")] {
            for (event, expected) in events {
                send(&mut tab, event, offset);
                let expected = expected.replace("24;23", pixel);
                assert_eq!(reported(&writes, id), [expected], "{event:?}");
            }
        }
    }
}

#[test]
fn a_mouse_click_through_to_an_unfocused_pane_is_in_its_own_pixels() {
    let (mut tab, writes) = shells();
    tab.update_mouse_click_through(true);
    written(&writes);
    let press = MouseEvent::new_left_press_event(cell_of(&tab, TILED, (0, 1)));
    send(&mut tab, press, offset((2, 4)));
    assert_eq!(reported(&writes, TILED), ["\x1b[<0;2;11M"]);
}

/// The program is told that the button went up where it last saw the pointer, so that the release
/// moves nothing.
#[test]
fn an_interrupted_pixel_mouse_press_is_released_at_its_last_pixel() {
    let (mut tab, writes) = shells();
    let at = cell_of(&tab, FLOATING, (5, 2));
    let drag = MouseEvent::new_left_motion_event(at);
    let next = MouseEvent::new_left_motion_event(cell_of(&tab, FLOATING, (6, 2)));
    for (pressed, moved, expected) in [
        (offset((7, 13)), None, "\x1b[<0;24;23m"),
        // Nothing is known but the cell.
        (None, None, "\x1b[<0;23;21m"),
        (offset((7, 13)), Some((drag, false)), "\x1b[<0;22;18m"),
        (offset((7, 13)), Some((next, true)), "\x1b[<0;26;18m"),
    ] {
        send(&mut tab, MouseEvent::new_left_press_event(at), pressed);
        match moved {
            Some((event, true)) => send(&mut tab, event, offset((2, 2))),
            Some((event, false)) => tab
                .pixel_motion(&event, CLIENT, None, None, offset((2, 2)))
                .unwrap(),
            None => {},
        }
        written(&writes);
        tab.release_terminal_mouse(CLIENT, crate::tab::MouseButton::Left)
            .unwrap();
        assert_eq!(reported(&writes, FLOATING), [expected]);
    }
}

#[test]
fn a_pixel_mouse_offset_counts_only_in_the_grid_it_was_measured_in() {
    let (mut tab, writes) = shells();
    written(&writes);
    let hover = MouseEvent::new_buttonless_motion(cell_of(&tab, FLOATING, (5, 2)));
    let own = PointerOffset::new((3, 4), (6, 12)).unwrap();
    for (measured, expected) in [
        // The cell (9, 3) of the client's own grid, whose cells are 6x12.
        (FLOATING, "\x1b[<35;39;27M"),
        // Another pane's cells say nothing about this one.
        (TILED, "\x1b[<35;23;21M"),
    ] {
        let local = Some((measured, Position::new(3, 9)));
        tab.handle_grid_mouse(&hover, CLIENT, None, local, Some(own))
            .unwrap();
        assert_eq!(reported(&writes, FLOATING), [expected], "{measured:?}");
    }
}

#[test]
fn pixel_mouse_motion_follows_the_rules_of_ordinary_motion() {
    let (mut tab, writes) = shells();
    let inside = cell_of(&tab, FLOATING, (5, 2));
    let mut frame = inside;
    frame.change_line(cell_of(&tab, FLOATING, (0, 0)).line() - 1);
    let beside = cell_of(&tab, TILED, (0, 0));
    let hover = MouseEvent::new_buttonless_motion;
    let drag = MouseEvent::new_left_motion_event;
    let motion = |tab: &mut Tab, event: MouseEvent| {
        tab.pixel_motion(&event, CLIENT, None, None, offset((7, 13)))
            .unwrap();
        written(&writes)
    };
    let to_floating = |report: &str| vec![(TerminalId::new(2), report.to_owned())];
    written(&writes);
    assert_eq!(
        motion(&mut tab, hover(inside)),
        to_floating("\x1b[<35;24;23M")
    );
    assert!(motion(&mut tab, hover(frame)).is_empty(), "on the frame");
    assert!(motion(&mut tab, hover(beside)).is_empty(), "not focused");
    let mut alt = hover(inside);
    alt.alt = true;
    assert!(motion(&mut tab, alt).is_empty(), "the host's gesture");

    // Only drags are of interest to a program in mode 1002.
    print(&mut tab, FLOATING, "\x1b[?1002h");
    assert!(motion(&mut tab, hover(inside)).is_empty());
    assert!(motion(&mut tab, drag(inside)).is_empty(), "not its press");
    send(&mut tab, MouseEvent::new_left_press_event(inside), None);
    written(&writes);
    assert_eq!(
        motion(&mut tab, drag(inside)),
        to_floating("\x1b[<32;24;23M")
    );
    send(&mut tab, MouseEvent::new_left_release_event(inside), None);
    written(&writes);
    // A program that gets cells has had its one report.
    print(&mut tab, FLOATING, "\x1b[?1003;1006h");
    assert!(motion(&mut tab, hover(inside)).is_empty());
    assert!(!tab.pointer_wants_pixels(&hover(inside), CLIENT).unwrap());

    // A selection that began before the program asked for the mouse goes on without it.
    print(&mut tab, FLOATING, "\x1b[?1003l");
    send(&mut tab, MouseEvent::new_left_press_event(inside), None);
    assert!(tab.is_dragging_selection(CLIENT));
    print(&mut tab, FLOATING, "\x1b[?1003;1016h");
    assert!(motion(&mut tab, drag(inside)).is_empty());
}
