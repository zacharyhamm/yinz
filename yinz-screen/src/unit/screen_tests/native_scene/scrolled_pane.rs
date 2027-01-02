//! What a window is sent when another pane takes the rectangle of one that just scrolled, and so
//! how it learns to end the scroll animation there. A tab switch clears the display. A pane
//! replaced in place clears nothing and can keep the geometry, so only its token tells.
//! `native_scroll_replaced_pane_*` in `yinz-native-terminal` covers the window.
use super::*;

/// What a window reads from one frame about the panes it shows.
struct PaneFrame {
    cleared: bool,
    geometry: GeometryRecord,
    tokens: Vec<u64>,
    /// The pane index and lines of each scroll record.
    scrolled: Vec<(u16, i16)>,
}

/// The only frame `NATIVE` gets from one render.
fn next_frame(
    screen: &mut Screen,
    receiver: &channels::Receiver<(ServerInstruction, ErrorContext)>,
) -> PaneFrame {
    screen.render_to_clients().unwrap();
    let mut frames = vec![];
    for (message, _) in receiver.try_iter() {
        if let ServerInstruction::RenderFrames(mut sent) = message {
            frames.extend(sent.remove(&NATIVE));
        }
    }
    assert_eq!(frames.len(), 1, "one render sends one frame");
    let view = decode(&frames[0]).unwrap();
    let header = view.header();
    screen.acknowledge_native_frame(NATIVE, header.seq).unwrap();
    PaneFrame {
        cleared: header.full_repaint() || header.clear(),
        geometry: view.geometry().expect("the frame has geometry"),
        tokens: view
            .pane_grids
            .as_ref()
            .expect("the frame names its panes")
            .panes
            .iter()
            .map(|pane| pane.token)
            .collect(),
        scrolled: view
            .scroll()
            .entries
            .iter()
            .map(|entry| (entry.pane, entry.lines))
            .collect(),
    }
}

/// Scrolls the focused pane, which is at `index` in the geometry, and returns the frame for it.
fn scroll_focused(
    screen: &mut Screen,
    receiver: &channels::Receiver<(ServerInstruction, ErrorContext)>,
    index: u16,
) -> PaneFrame {
    screen.force_client_repaint(NATIVE);
    assert!(next_frame(screen, receiver).cleared);
    tab(screen).scroll_active_terminal_up(NATIVE);
    let frame = next_frame(screen, receiver);
    assert!(!frame.cleared);
    assert_eq!(frame.scrolled, [(index, 1)]);
    frame
}

fn fill(screen: &mut Screen, pane: u32) {
    let lines: String = (0..60).map(|line| format!("\r\nline {line}")).collect();
    print(screen, pane, &lines);
}

#[test]
fn native_scene_scrolled_pane_is_cleared_by_a_switch_to_a_tab_with_the_same_layout() {
    let mut screen = create_non_mirrored_screen(SIZE);
    let receiver = screen_wired_to_server(&mut screen);
    for (index, pane) in [1, 2].into_iter().enumerate() {
        new_tab(&mut screen, pane, TabId::new(index));
        fill(&mut screen, pane);
    }
    enable_grid(&mut screen, NATIVE);
    // A tab also clears the display the first time it is shown, for its new layout. Show both
    // once, so that only the switch itself can clear it below.
    for _ in 0..2 {
        screen.switch_tab_prev(None, false, NATIVE).unwrap();
        next_frame(&mut screen, &receiver);
    }
    assert_eq!(screen.get_active_pane_id(&NATIVE), Some(terminal(2)));
    let scrolled = scroll_focused(&mut screen, &receiver, 0);

    screen.switch_tab_prev(None, false, NATIVE).unwrap();
    assert_eq!(screen.get_active_pane_id(&NATIVE), Some(terminal(1)));
    let switched = next_frame(&mut screen, &receiver);
    assert!(switched.cleared, "a switch repaints the whole display");
    assert_eq!(switched.geometry, scrolled.geometry);
    assert_eq!(switched.scrolled, []);
    assert_ne!(switched.tokens, scrolled.tokens);
}

#[test]
fn native_scene_scrolled_pane_is_replaced_in_place() {
    let (mut screen, receiver) = screen_with_layout(SIZE, side_by_side(), 2);
    fill(&mut screen, 2);
    tab(&mut screen)
        .focus_pane_with_id(terminal(2), false, false, NATIVE)
        .unwrap();
    enable_grid(&mut screen, NATIVE);
    let scrolled = scroll_focused(&mut screen, &receiver, 1);

    // The geometry lists panes by ID, so this one stays last.
    assert!(screen.replace_pane(
        terminal(8),
        None,
        None,
        None,
        yinz_bus::pty::ReplacedPane::Suppress,
        ClientTabIndexOrPaneId::PaneId(terminal(2)),
        &mut None
    ));
    let replaced = next_frame(&mut screen, &receiver);
    assert!(!replaced.cleared);
    assert_eq!(replaced.geometry, scrolled.geometry);
    assert_eq!(replaced.scrolled, []);
    assert_ne!(replaced.tokens[1], scrolled.tokens[1]);
    assert_eq!(
        replaced.tokens[0], scrolled.tokens[0],
        "the neighbour is still the same pane"
    );
}
