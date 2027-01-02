use super::*;
use crate::panes::PaneEnvironment;
use yinz_runtime::channels;
use yinz_tile::ui_components::{image_row, place_image_sequence, png_transmit_sequence};
use yinz_types::mouse::MouseEvent;
use yinz_types::pane_size::Dimension;
use yinz_types::ui_components::UI_COMPONENT_DCS_PREFIX;

pub(super) fn test_plugin_pane(rows: usize, cols: usize, content_offset: Offset) -> PluginPane {
    test_plugin_pane_with_cell_size(rows, cols, content_offset, None)
}

pub(super) fn frame_params() -> FrameParams {
    FrameParams {
        focused_client: Some(ClientId::new(1)),
        is_main_client: true,
        other_focused_clients: vec![],
        style: Style::default(),
        color: None,
        use_frame_color_for_title: false,
        other_cursors_exist_in_session: false,
        pane_is_stacked_over: false,
        pane_is_stacked_under: false,
        pane_is_stacked: false,
        should_draw_pane_frames: true,
        titles_style: false,
        pane_is_floating: false,
        show_pinned_indication: false,
        show_scroll_indication: true,
        content_offset: Offset::frame(1),
        mouse_is_hovering_over_pane: false,
        pane_is_selectable: true,
        show_help_text: false,
        highlight_tooltip: None,
        omit_title: false,
        frame_geom_override: None,
        stack_list_entry: None,
        blank_title: false,
        same_worktree: false,
        mouse_scroll_resize: false,
        dimmed: false,
        guest_choice_indicator: None,
        opening_ripple: None,
        title_density: None,
    }
}

fn rendered_text(chunks: &[CharacterChunk]) -> String {
    chunks
        .iter()
        .flat_map(|chunk| chunk.terminal_characters.iter().map(|c| c.character))
        .collect()
}

#[test]
fn a_full_plugin_repaint_dirties_every_client_and_retains_their_own_text() {
    let mut pane = test_plugin_pane(5, 40, Offset::frame(1));
    let views = [(ClientId::new(1), "first"), (ClientId::new(2), "second")];
    for (client, text) in views {
        pane.add_client(client);
        pane.handle_plugin_bytes(client, text.as_bytes().to_vec());
        pane.render(Some(client)).unwrap().unwrap();
    }
    assert!(!pane.should_render());
    pane.render_full_viewport();
    for (client, text) in views {
        let (chunks, ..) = pane.render(Some(client)).unwrap().unwrap();
        assert_eq!(rendered_text(&chunks).trim(), text);
        assert!(pane.render(Some(client)).unwrap().is_none());
    }
}

#[test]
fn plugin_frames_discard_osc52_clipboard_payloads_for_each_client() {
    let mut pane = test_plugin_pane(5, 40, Offset::frame(1));
    let clients = [ClientId::new(1), ClientId::new(2)];
    for client in clients {
        pane.add_client(client);
    }
    for _ in 0..10 {
        for client in clients {
            pane.handle_plugin_bytes(client, b"\x1b]52;c;aGVsbG8=\x07".to_vec());
            assert!(pane
                .grids
                .get_mut(&client)
                .unwrap()
                .take_pending_clipboard_updates()
                .is_empty());
            pane.handle_plugin_bytes(client, b"\x1b]52;c;d29y".to_vec());
            pane.handle_plugin_bytes(client, b"bGQ=\x1b\\visible".to_vec());
            assert!(pane
                .grids
                .get_mut(&client)
                .unwrap()
                .take_pending_clipboard_updates()
                .is_empty());
            assert!(pane.dump_screen(false, Some(client)).contains("visible"));
        }
    }
}

#[test]
fn osc_overflow_skips_embedded_kitty_commands_in_plugin_frames() {
    let mut pane = test_plugin_pane(5, 40, Offset::default());
    let client = ClientId::new(1);
    pane.add_client(client);
    pane.handle_plugin_bytes(client, b"\x1b]52;c;".to_vec());
    let mut frame = vec![b'A'; 16 * 1024 * 1024];
    frame.extend_from_slice(b"\x1b_G\x07visible\x1b_Ga=d,d=A,q=2\x1b\\");
    pane.handle_plugin_bytes(client, frame);
    assert_eq!(screen_of(&pane, client), "visible");
    assert_eq!(pane.grids[&client].kitty_commands_handled(), 1);
}

#[test]
fn initial_contents_seed_each_plugin_client_until_its_first_frame() {
    let mut pane = test_plugin_pane(5, 40, Offset::frame(1));
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    for client in [first, second] {
        pane.add_client(client);
    }
    let pane: &mut dyn Pane = &mut pane;
    pane.set_initial_contents("restored λ\r\nsecond row");
    for client in [first, second] {
        assert_eq!(
            pane.dump_screen(false, Some(client)).trim_end(),
            "restored λ\nsecond row"
        );
    }
    pane.plugin_control_mut()
        .unwrap()
        .handle_plugin_bytes(first, b"live frame".to_vec());
    assert_eq!(
        pane.dump_screen(false, Some(first)).trim_end(),
        "live frame"
    );
    assert!(pane.dump_screen(false, Some(second)).contains("restored λ"));
}

#[test]
fn pane_tabs_views_preserve_each_clients_highlight_and_reveal() {
    let mut pane = test_plugin_pane(5, 40, Offset::frame(1));
    let first = ClientId::new(1);
    let second = ClientId::new(2);
    let first_view = crate::pane_tabs::PaneTabsView {
        highlight: 1,
        reveal: Some(2),
    };
    let second_view = crate::pane_tabs::PaneTabsView {
        highlight: 3,
        reveal: None,
    };
    let pane: &mut dyn Pane = &mut pane;
    pane.set_pane_tabs_views(HashMap::from([(first, first_view), (second, second_view)]));
    assert_eq!(pane.pane_tabs_view(first), first_view);
    assert_eq!(pane.pane_tabs_view(second), second_view);
    assert_eq!(pane.pane_tabs_view(ClientId::new(3)), Default::default());
    pane.remove_client(first);
    assert_eq!(pane.pane_tabs_view(first), Default::default());
    assert_eq!(pane.pane_tabs_view(second), second_view);
}

#[test]
fn ending_a_selection_marks_the_pane_for_rendering() {
    // `start_selection` and `update_selection` set the flag; `end_selection` did
    // not, so a double-click word selection stayed invisible until an unrelated
    // event repainted the pane.
    let (mut pane, _plugin_rx) =
        test_plugin_pane_and_plugin_receiver(5, 40, Offset::frame(1), None);
    let client_id = ClientId::new(1);
    pane.handle_plugin_bytes(client_id, b"some text to select".to_vec());
    pane.set_mouse_selection_support(true);
    pane.start_selection(&Position::new(0, 0), client_id);
    pane.set_should_render(false);

    pane.end_selection(&Position::new(0, 4), client_id);

    assert!(pane.should_render());
}

/// A pane with a finished mouse selection over its first word, as a drag-to-copy leaves it.
fn pane_with_a_selection() -> (
    PluginPane,
    channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    let (mut pane, plugin_rx) = test_plugin_pane_and_plugin_receiver(5, 40, Offset::frame(1), None);
    let client_id = ClientId::new(1);
    pane.handle_plugin_bytes(client_id, b"some text to select".to_vec());
    pane.set_mouse_selection_support(true);
    pane.start_selection(&Position::new(0, 0), client_id);
    pane.update_selection(&Position::new(0, 4), client_id);
    pane.end_selection(&Position::new(0, 4), client_id);
    assert!(pane.grids[&client_id].has_selection());
    (pane, plugin_rx)
}

/// The first key after a drag-to-copy used to be spent clearing the highlight, so the `j`,
/// arrow or Tab that followed every copy did nothing.
#[test]
fn a_key_after_a_selection_clears_it_and_still_reaches_the_plugin() {
    let (mut pane, _plugin_rx) = pane_with_a_selection();
    let client_id = ClientId::new(1);
    let j = KeyWithModifier::new(BareKey::Char('j'));

    let adjusted = pane.adjust_input_to_plugin(&Some(j.clone()), b"j".to_vec(), Some(client_id));

    assert!(
        matches!(&adjusted, Some(AdjustedInput::WriteKeyToPlugin(key)) if *key == j),
        "{adjusted:?}"
    );
    assert!(!pane.grids[&client_id].has_selection());
}

/// Esc is how you let go of a selection, so it stops at clearing it: passed on as well, it
/// would close whatever the plugin has open.
#[test]
fn esc_after_a_selection_only_clears_it() {
    for key in [Some(KeyWithModifier::new(BareKey::Esc)), None] {
        let (mut pane, _plugin_rx) = pane_with_a_selection();
        let client_id = ClientId::new(1);

        let adjusted = pane.adjust_input_to_plugin(&key, vec![27], Some(client_id));

        assert!(adjusted.is_none(), "{key:?}: {adjusted:?}");
        assert!(!pane.grids[&client_id].has_selection());
    }
}

/// A paste after a selection used to lose its bracketed-paste opener to the clearing, so the
/// text arrived as keystrokes - a newline as Enter, letters as commands.
#[test]
fn a_paste_after_a_selection_still_arrives_as_a_paste() {
    let (mut pane, _plugin_rx) = pane_with_a_selection();
    let client_id = ClientId::new(1);

    let adjusted =
        pane.adjust_input_to_plugin(&None, BRACKETED_PASTE_BEGIN.to_vec(), Some(client_id));

    assert!(adjusted.is_none(), "{adjusted:?}");
    assert_eq!(pane.text_being_pasted.get(&Some(client_id)), Some(&vec![]));
    assert!(!pane.grids[&client_id].has_selection());
}

#[test]
fn plugin_pastes_keep_each_clients_bytes_and_destination_separate() {
    let (mut pane, plugin_rx) =
        test_plugin_pane_and_plugin_receiver(5, 40, Offset::default(), None);
    let clients = [Some(ClientId::new(1)), Some(ClientId::new(2)), None];
    let texts = ["first λ", "second paste", "programmatic paste"];
    for (client, text) in clients.into_iter().zip(texts) {
        for bytes in [BRACKETED_PASTE_BEGIN, &text.as_bytes()[..text.len() - 1]] {
            assert!(pane
                .adjust_input_to_plugin(&None, bytes.to_vec(), client)
                .is_none());
        }
    }

    let other = Some(ClientId::new(3));
    assert!(matches!(
        pane.adjust_input_to_plugin(&None, b"x".to_vec(), other),
        Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == b"x"
    ));
    let key = KeyWithModifier::new(BareKey::Enter);
    assert!(matches!(
        pane.adjust_input_to_plugin(&Some(key.clone()), vec![13], other),
        Some(AdjustedInput::WriteKeyToPlugin(actual)) if actual == key
    ));
    assert!(pane
        .adjust_input_to_plugin(&None, BRACKETED_PASTE_END.to_vec(), other)
        .is_none());
    assert!(plugin_rx.try_recv().is_err());

    for (client, text) in clients.into_iter().zip(texts).rev() {
        for bytes in [&text.as_bytes()[text.len() - 1..], BRACKETED_PASTE_END] {
            assert!(pane
                .adjust_input_to_plugin(&None, bytes.to_vec(), client)
                .is_none());
        }
        let (instruction, _) = plugin_rx.try_recv().unwrap();
        assert!(matches!(instruction, PluginInstruction::Update(events)
            if events == vec![(Some(pane.pid), client, Event::PastedText(text.into()))]));
    }
    assert!(pane.text_being_pasted.is_empty());
    assert!(plugin_rx.try_recv().is_err());
}

#[test]
fn removing_a_plugin_client_discards_only_its_unfinished_paste() {
    let (mut pane, plugin_rx) =
        test_plugin_pane_and_plugin_receiver(5, 40, Offset::default(), None);
    let leaving = ClientId::new(1);
    let staying = Some(ClientId::new(2));
    for client in [Some(leaving), staying, None] {
        for bytes in [BRACKETED_PASTE_BEGIN, b"pending"] {
            pane.adjust_input_to_plugin(&None, bytes.to_vec(), client);
        }
    }
    pane.remove_client(leaving);
    pane.add_client(leaving);
    pane.adjust_input_to_plugin(&None, BRACKETED_PASTE_END.to_vec(), Some(leaving));
    assert!(plugin_rx.try_recv().is_err());
    assert!(matches!(
        pane.adjust_input_to_plugin(&None, b"fresh".to_vec(), Some(leaving)),
        Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == b"fresh"
    ));
    for client in [staying, None] {
        pane.adjust_input_to_plugin(&None, BRACKETED_PASTE_END.to_vec(), client);
        let (instruction, _) = plugin_rx.try_recv().unwrap();
        assert!(matches!(instruction, PluginInstruction::Update(events)
            if events == vec![(Some(pane.pid), client, Event::PastedText("pending".into()))]));
    }
    assert!(pane.text_being_pasted.is_empty());
}

#[test]
fn restarted_or_invalid_plugin_pastes_leave_other_clients_untouched() {
    let (mut pane, plugin_rx) =
        test_plugin_pane_and_plugin_receiver(5, 40, Offset::default(), None);
    let first = Some(ClientId::new(1));
    let second = Some(ClientId::new(2));
    for client in [first, second] {
        for bytes in [BRACKETED_PASTE_BEGIN, b"old"] {
            pane.adjust_input_to_plugin(&None, bytes.to_vec(), client);
        }
    }
    for bytes in [BRACKETED_PASTE_BEGIN, &[0xff], BRACKETED_PASTE_END] {
        pane.adjust_input_to_plugin(&None, bytes.to_vec(), first);
    }
    assert!(plugin_rx.try_recv().is_err());
    assert!(matches!(
        pane.adjust_input_to_plugin(&None, b"key".to_vec(), first),
        Some(AdjustedInput::WriteBytesToTerminal(bytes)) if bytes == b"key"
    ));
    pane.adjust_input_to_plugin(&None, BRACKETED_PASTE_END.to_vec(), second);
    let (instruction, _) = plugin_rx.try_recv().unwrap();
    assert!(matches!(instruction, PluginInstruction::Update(events)
        if events == vec![(Some(pane.pid), second, Event::PastedText("old".into()))]));
    for bytes in [BRACKETED_PASTE_BEGIN, b"new", BRACKETED_PASTE_END] {
        pane.adjust_input_to_plugin(&None, bytes.to_vec(), first);
    }
    let (instruction, _) = plugin_rx.try_recv().unwrap();
    assert!(matches!(instruction, PluginInstruction::Update(events)
        if events == vec![(Some(pane.pid), first, Event::PastedText("new".into()))]));
    assert!(pane.text_being_pasted.is_empty());
    assert!(plugin_rx.try_recv().is_err());
}

#[test]
fn a_floating_plugin_toggles_its_pin_on_press_and_preserves_it_on_release() {
    let client = ClientId::new(1);
    let mut pane = test_plugin_pane(8, 60, Offset::frame(1));
    for (checked, expected) in [(" PIN [ ]", true), (" PIN [+]", false)] {
        let params = FrameParams {
            pane_is_floating: true,
            show_pinned_indication: true,
            ..frame_params()
        };
        let (frame, _) = pane
            .render_frame(client, params, InputMode::Normal)
            .unwrap()
            .expect("the change repaints the checkbox");
        let position = frame
            .iter()
            .find_map(|chunk| {
                let text = rendered_text(std::slice::from_ref(chunk));
                let start = text.find(checked)?;
                let prefix = text[..start].chars().count() + " PIN [".len();
                let column = chunk.x
                    + chunk
                        .terminal_characters
                        .iter()
                        .take(prefix)
                        .map(|c| c.width())
                        .sum::<usize>();
                Some(Position::new(
                    chunk.y.try_into().unwrap(),
                    column.try_into().unwrap(),
                ))
            })
            .expect("visible pin control");
        assert!(pane
            .intercept_mouse_event_on_frame(&MouseEvent::new_left_press_event(position), client));
        assert_eq!(pane.current_geom().is_pinned, expected);
        assert!(!pane
            .intercept_mouse_event_on_frame(&MouseEvent::new_left_release_event(position), client));
        assert_eq!(pane.current_geom().is_pinned, expected);
    }
}

#[test]
fn a_plugin_pane_frame_never_shows_a_scroll_indicator() {
    // The host grid keeps a scrollback for a plugin that renders more rows than fit,
    // but the host cannot scroll a plugin pane - `scroll_up` only forwards a mouse
    // event to the plugin - so the indicator sat at `SCROLL: 0/N` for good.
    let mut pane = test_plugin_pane(5, 60, Offset::frame(1));
    let client_id = ClientId::new(1);
    let many_rows: String = (0..30).map(|i| format!("row {i}\r\n")).collect();
    pane.handle_plugin_bytes(client_id, many_rows.into_bytes());
    let scrollback = pane.grids[&client_id].scrollback_position_and_length().1;
    assert!(
        scrollback > 0,
        "precondition: the host grid holds scrollback"
    );

    let (frame, _) = pane
        .render_frame(client_id, frame_params(), InputMode::Normal)
        .unwrap()
        .expect("a framed pane renders a frame");

    // A title can omit or abbreviate the indicator even with a nonzero
    // scrollback. Check the input to the frame renderer as well as its text.
    assert_eq!(pane.frame[&client_id].scroll_position, (0, 0));
    assert!(
        !rendered_text(&frame).contains("SCROLL"),
        "{}",
        rendered_text(&frame)
    );
}

#[test]
fn subtitle_resizes_plugin_content_and_omits_small_or_borderless_panes() {
    for offset in [
        Offset::frame(1),
        Offset::shift_right_top_and_bottom(0, 1, 0),
    ] {
        let mut pane = test_plugin_pane(6, 20, offset);
        let before = pane.get_content_rows();
        pane.set_subtitle(Some("review\n · tests\t · running".into()));
        assert_eq!(pane.subtitle(), Some("review · tests · running"));
        assert_eq!(pane.get_content_rows(), before - 1);
        assert_eq!(pane.get_content_y(), offset.top + 1);
        let mut geom = pane.current_geom();
        geom.rows = Dimension::fixed(offset.top + offset.bottom + 1);
        pane.set_geom(geom);
        assert_eq!(pane.get_content_rows(), 1);
        assert_eq!(pane.subtitle_rows(), 0);
        geom.rows = Dimension::fixed(6);
        geom.cols = Dimension::fixed(offset.left + offset.right);
        pane.set_geom(geom);
        assert_eq!(pane.subtitle_rows(), 0);
        geom.cols = Dimension::fixed(20);
        pane.set_geom(geom);
        assert_eq!(pane.subtitle_rows(), 1);
        pane.set_subtitle(None);
        assert_eq!(pane.get_content_rows(), before);
        pane.set_subtitle(Some("again".into()));
        pane.set_borderless(true);
        assert_eq!(pane.subtitle_rows(), 0);
        assert_eq!(pane.get_content_rows(), 6);
    }
}

/// Placeholder placements are only resolved once the character cell size is known
/// (`Grid::kitty_refresh_placeholder_placements`), so an image test has to supply one.
fn test_plugin_pane_with_cell_size(
    rows: usize,
    cols: usize,
    content_offset: Offset,
    cell_size: Option<SizeInPixels>,
) -> PluginPane {
    test_plugin_pane_and_plugin_receiver(rows, cols, content_offset, cell_size).0
}

/// Capture the updates addressed to the plugin worker.
pub(super) fn test_plugin_pane_and_plugin_receiver(
    rows: usize,
    cols: usize,
    content_offset: Offset,
    cell_size: Option<SizeInPixels>,
) -> (
    PluginPane,
    channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    plugin_receiver_with_shutdown(
        rows,
        cols,
        content_offset,
        cell_size,
        &channels::Shutdown::default(),
    )
}

fn plugin_receiver_with_shutdown(
    rows: usize,
    cols: usize,
    content_offset: Offset,
    cell_size: Option<SizeInPixels>,
    shutdown: &channels::Shutdown,
) -> (
    PluginPane,
    channels::Receiver<(PluginInstruction, yinz_types::diagnostics::ErrorContext)>,
) {
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let geom = PaneGeom {
        rows: Dimension::fixed(rows),
        cols: Dimension::fixed(cols),
        ..Default::default()
    };
    let mut pane = PluginPane::new(
        PluginId::new(1),
        geom,
        shutdown.sender(plugin_tx),
        "test".to_owned(),
        "test".to_owned(),
        vec![],
        Style::default(),
        None,
        &PaneEnvironment {
            character_cell_size: Rc::new(RefCell::new(cell_size)),
            ..PaneEnvironment::default()
        },
    );
    pane.set_content_offset(content_offset);
    (pane, plugin_rx)
}

// regression test: a content offset (the border/title reservation a framed pane applies)
// used to make `cursor_coordinates` reject any cursor on the
// last content row/column, because it bounds-checked the offset-shifted coordinates
// against the un-shifted content extents.
#[test]
fn cursor_coordinates_are_shown_on_the_last_content_row_with_a_top_offset() {
    let mut pane = test_plugin_pane(
        10,
        10,
        Offset {
            top: 1,
            bottom: 0,
            left: 0,
            right: 0,
        },
    );
    let last_content_row = pane.get_content_rows() - 1;
    pane.show_cursor(ClientId::new(1), Some((0, last_content_row)));
    assert_eq!(
        pane.cursor_coordinates(Some(ClientId::new(1))),
        Some((0, last_content_row + 1, true))
    );
}

#[test]
fn cursor_coordinates_are_shown_on_the_last_content_column_with_a_left_offset() {
    let mut pane = test_plugin_pane(
        10,
        10,
        Offset {
            top: 0,
            bottom: 0,
            left: 1,
            right: 0,
        },
    );
    let last_content_column = pane.get_content_columns() - 1;
    pane.show_cursor(ClientId::new(1), Some((last_content_column, 0)));
    assert_eq!(
        pane.cursor_coordinates(Some(ClientId::new(1))),
        Some((last_content_column + 1, 0, true))
    );
}

#[test]
fn a_keyboard_selection_moves_the_cursor_to_the_end_being_moved() {
    let mut pane = test_plugin_pane(
        10,
        10,
        Offset {
            top: 1,
            bottom: 0,
            left: 1,
            right: 0,
        },
    );
    pane.set_mouse_selection_support(true);
    pane.handle_plugin_bytes(ClientId::new(1), b"abcdef".to_vec());
    pane.show_cursor(ClientId::new(1), Some((0, 0)));

    pane.start_text_selection(ClientId::new(1));
    pane.move_text_selection(Direction::Right, ClientId::new(1));
    pane.move_text_selection(Direction::Right, ClientId::new(1));
    assert_eq!(
        pane.cursor_coordinates(Some(ClientId::new(1))),
        Some((3, 1, true)),
        "the cursor follows the selection's live end, offset by the frame"
    );

    pane.swap_text_selection_ends(ClientId::new(1));
    assert_eq!(
        pane.cursor_coordinates(Some(ClientId::new(1))),
        Some((1, 1, true)),
        "swapping the ends is visible on a plugin pane too"
    );

    pane.finish_text_selection(ClientId::new(1));
    assert_eq!(
        pane.cursor_coordinates(Some(ClientId::new(1))),
        Some((1, 1, true)),
        "the plugin's own cursor is back once the selection is finished"
    );
}

fn ytext(x: usize, y: usize, width: usize, text: &str) -> String {
    let bytes = text
        .as_bytes()
        .iter()
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!("{UI_COMPONENT_DCS_PREFIX}text;{x}/{y}/{width}/;{bytes}\u{1b}\\")
}

// regression test: the host pads a component out to the width it is given, so a
// component asked for at an indented `x` with the pane's full width used to run past
// the right edge and wrap. On the bottom row - where a dialog sized to exactly the
// rows it asked for draws its help line - the wrap scrolled the whole frame up by
// one line, and every widget then sat one row above the rectangle the plugin
// hit-tests clicks against.
#[test]
fn a_component_wider_than_the_room_to_its_right_does_not_scroll_the_pane() {
    let mut pane = test_plugin_pane(5, 20, Offset::default());
    let rows = pane.get_content_rows();
    let columns = pane.get_content_columns();
    let frame = format!(
        "{}{}",
        ytext(0, 0, columns, "top"),
        ytext(5, rows - 1, columns, "bottom"),
    );
    pane.handle_plugin_bytes(ClientId::new(1), frame.into_bytes());

    // `Grid`'s `Debug` prints one viewport row per line, each behind a `00 (C): `
    // index prefix.
    let rendered = format!(
        "{:?}",
        pane.grids
            .get(&ClientId::new(1))
            .expect("the grid was created")
    );
    let row_content = |line: &str| {
        line.split_once("): ")
            .map(|(_, content)| content.trim_end().to_owned())
            .unwrap_or_default()
    };
    let lines: Vec<String> = rendered.lines().map(row_content).collect();
    assert_eq!(lines.first().map(String::as_str), Some("top"), "{rendered}");
    assert_eq!(
        lines.last().map(String::as_str),
        Some("     bottom"),
        "{rendered}"
    );
}

#[test]
fn cursor_coordinates_are_none_past_the_content_area() {
    let mut pane = test_plugin_pane(
        10,
        10,
        Offset {
            top: 1,
            bottom: 0,
            left: 0,
            right: 0,
        },
    );
    let content_rows = pane.get_content_rows();
    pane.show_cursor(ClientId::new(1), Some((0, content_rows)));
    assert_eq!(pane.cursor_coordinates(Some(ClientId::new(1))), None);
}

/// The frame a plugin drawing an image emits, built with the very helpers a plugin calls -
/// A second, hand-written copy of the
/// escape sequences here would pass while the two halves disagreed.
pub(super) fn image_frame(id: u32, cols: usize, png: &[u8]) -> Vec<u8> {
    let mut frame = png_transmit_sequence(id, png);
    frame.push_str(&place_image_sequence(id, cols, 1));
    frame.push_str(&image_row(id, 0, cols));
    frame.into_bytes()
}

/// A PNG wide enough that its base64 does not fit in one command, so `transmit_png` has to
/// chunk it - which is the shape agent's wand frames arrive in.
fn chunky_png() -> Vec<u8> {
    let (width, height) = (64u32, 64u32);
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        // Noise rather than a flat colour: a flat image compresses to a single chunk and the
        // chunking test would silently stop testing chunking.
        let pixels: Vec<u8> = (0..(width * height * 4))
            .map(|index| (index.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        writer.write_image_data(&pixels).expect("png data");
    }
    png
}

/// A 2x2 PNG, small enough to go over in one command.
pub(super) fn tiny_png() -> Vec<u8> {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(&[0; 16]).expect("png data");
    }
    png
}

pub(super) fn kitty_chunks(pane: &mut PluginPane, client_id: ClientId) -> Vec<KittyImageChunk> {
    pane.render(Some(client_id))
        .expect("render failed")
        .map(|(_, _, _, kitty)| kitty)
        .unwrap_or_default()
}

#[test]
fn a_plugin_can_place_an_image_with_unicode_placeholders() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 8,
            height: 16,
        }),
    );
    pane.handle_plugin_bytes(ClientId::new(1), image_frame(42, 2, &tiny_png()));
    let chunks = kitty_chunks(&mut pane, ClientId::new(1));
    // A contiguous placeholder run resolves to one chunk covering the cells it spans, not one
    // chunk per cell.
    assert_eq!(chunks.len(), 1, "{chunks:?}");
    assert_eq!(chunks[0].dest_cells, (2, 1));
    assert_eq!((chunks[0].cell_x, chunks[0].cell_y), (0, 0));
}

#[test]
fn plugin_cleanup_releases_only_its_own_images_and_all_caches() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
    );
    let store = pane.kitty_image_store.clone();
    let mut surviving = Vec::new();
    for client in [ClientId::new(1), ClientId::new(2)] {
        pane.handle_plugin_bytes(client, image_frame(42, 2, &tiny_png()));
        let chunks = kitty_chunks(&mut pane, client);
        assert_eq!(chunks.len(), 1);
        let chunk = &chunks[0];
        store
            .borrow_mut()
            .zlib_base64_for(chunk.internal_image_id, Some(chunk.variant_key))
            .unwrap()
            .unwrap();
        store
            .borrow_mut()
            .write_frame(chunk.internal_image_id, None, vec![7; 16], 40)
            .unwrap();
        if client == ClientId::new(2) {
            surviving.push(chunk.internal_image_id);
        }
        // A virtual-only image and an image transmitted without any placement.
        let mut frame = png_transmit_sequence(43, &tiny_png());
        frame.push_str(&place_image_sequence(43, 2, 1));
        frame.push_str(&png_transmit_sequence(44, &tiny_png()));
        frame.push_str(&image_row(42, 0, 2));
        pane.handle_plugin_bytes(client, frame.into_bytes());
        assert_eq!(kitty_chunks(&mut pane, client).len(), 1);
    }
    for id in &surviving {
        store
            .borrow_mut()
            .zlib_base64_for(*id, None)
            .unwrap()
            .unwrap();
    }
    assert_eq!(store.borrow().image_count(), 6);
    pane.remove_client(ClientId::new(1));
    assert_eq!(store.borrow().image_count(), 3);
    for id in surviving {
        assert!(store.borrow().get(id).is_some());
    }
    drop(pane);
    assert_eq!(store.borrow().image_count(), 0);
    assert_eq!(store.borrow().total_bytes(), 0);
}

#[test]
fn closing_a_plugin_reclaims_quota_for_the_next_plugin() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
    );
    let store = Rc::new(RefCell::new(KittyImageStore::with_quota(1616)));
    pane.kitty_image_store = store.clone();
    pane.handle_plugin_bytes(ClientId::new(1), image_frame(42, 2, &tiny_png()));
    assert_eq!(kitty_chunks(&mut pane, ClientId::new(1)).len(), 1);
    assert_eq!(store.borrow().total_bytes(), 1616);
    pane.handle_plugin_bytes(
        ClientId::new(1),
        png_transmit_sequence(43, &tiny_png()).into_bytes(),
    );
    assert_eq!(
        store.borrow().image_count(),
        1,
        "placed pixels prevent eviction"
    );
    drop(pane);
    assert_eq!(store.borrow().total_bytes(), 0);
    let mut next = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
    );
    next.kitty_image_store = store;
    next.handle_plugin_bytes(ClientId::new(1), image_frame(44, 2, &tiny_png()));
    assert_eq!(kitty_chunks(&mut next, ClientId::new(1)).len(), 1);
}

#[test]
fn plugin_reload_releases_saved_alternate_screen_and_resets_parsers() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
    );
    let client = ClientId::new(1);
    for id in 1..4 {
        pane.handle_plugin_bytes(client, image_frame(id, 2, &tiny_png()));
        pane.handle_plugin_bytes(client, b"\x1b[?1049h".to_vec());
        pane.handle_plugin_bytes(client, image_frame(id + 10, 2, &tiny_png()));
        pane.handle_plugin_bytes(client, b"\x1b_Ga=t,m=1;AAAA".to_vec());
        pane.start_loading_indication(LoadingIndication::new("reload".into()));
        assert_eq!(pane.kitty_image_store.borrow().image_count(), 0);
        assert_eq!(pane.kitty_image_store.borrow().total_bytes(), 0);
    }
    pane.start_loading_indication(LoadingIndication::new("reload".into()));
    pane.handle_plugin_bytes(client, image_frame(42, 2, &tiny_png()));
    assert_eq!(kitty_chunks(&mut pane, client).len(), 1);
}

#[test]
fn an_interrupted_kitty_upload_in_a_plugin_pane_hides_no_output() {
    for interrupted in [
        "\x1b_Ga=t,f=100,i=9,m=1;AAAA\x1b\\\x1b_Gm=1;AA",
        "\x1b_Ga=t;AA",
    ] {
        let mut pane = test_plugin_pane_with_cell_size(
            10,
            10,
            Offset::default(),
            Some(SizeInPixels {
                width: 10,
                height: 20,
            }),
        );
        let client = ClientId::new(1);
        pane.handle_plugin_bytes(client, interrupted.into());
        pane.handle_plugin_bytes(client, b"\x1b[Hshown".to_vec());
        let screen = pane.grids[&client].dump_screen(false);
        assert_eq!(screen.trim(), "shown", "{interrupted:?}");
        pane.handle_plugin_bytes(client, image_frame(42, 2, &tiny_png()));
        assert_eq!(kitty_chunks(&mut pane, client).len(), 1, "{interrupted:?}");
    }
}

#[test]
fn one_shot_image_survives_delayed_geometry() {
    for (width, height) in [(10, 20), (23, 43)] {
        for delayed in [false, true] {
            let cell = SizeInPixels { width, height };
            let mut pane = test_plugin_pane_with_cell_size(
                10,
                10,
                Offset::default(),
                if delayed { None } else { Some(cell) },
            );
            pane.handle_plugin_bytes(ClientId::new(1), image_frame(42, 2, &chunky_png()));
            if delayed {
                assert!(kitty_chunks(&mut pane, ClientId::new(1)).is_empty());
                *pane.character_cell_size.borrow_mut() = Some(cell);
                pane.character_cell_size_possibly_changed();
            }
            assert_eq!(
                kitty_chunks(&mut pane, ClientId::new(1)).len(),
                1,
                "cell={cell:?} delayed={delayed}"
            );
        }
    }
}

#[test]
fn a_plugins_image_survives_the_viewport_reset_between_frames() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 8,
            height: 16,
        }),
    );
    // The pixels are transmitted once; every later frame is only the placeholder cells, which
    // is the whole reason a plugin can afford to redraw an image at ten frames a second.
    pane.handle_plugin_bytes(ClientId::new(1), image_frame(42, 2, &tiny_png()));
    let first = kitty_chunks(&mut pane, ClientId::new(1));
    pane.handle_plugin_bytes(ClientId::new(1), image_row(42, 0, 2).into_bytes());
    let second = kitty_chunks(&mut pane, ClientId::new(1));
    assert_eq!(second.len(), first.len());
    // The placement uid is stable across the rebuild, so the host diff does not retransmit.
    assert_eq!(
        second.first().map(|chunk| chunk.placement_uid),
        first.first().map(|chunk| chunk.placement_uid)
    );
}

#[test]
fn a_plugins_image_is_dropped_when_the_host_terminal_cannot_show_one() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 8,
            height: 16,
        }),
    );
    pane.update_kitty_host_support(KittyHostSupport::ProtocolDisabled);
    pane.handle_plugin_bytes(ClientId::new(1), image_frame(42, 2, &tiny_png()));
    assert!(kitty_chunks(&mut pane, ClientId::new(1)).is_empty());
}

/// A PNG wide enough that its base64 does not fit in one command, so the transmission has to
/// be chunked - which is the shape `yinz-tile`'s `transmit_png` actually emits and the shape
/// agent's wand frames arrive in.
#[test]
fn a_plugin_can_transmit_a_png_across_several_chunks() {
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 8,
            height: 16,
        }),
    );
    pane.handle_plugin_bytes(ClientId::new(1), image_frame(0xb000, 2, &chunky_png()));
    assert_eq!(kitty_chunks(&mut pane, ClientId::new(1)).len(), 1);
}

#[test]
fn a_png_whose_later_chunks_never_arrived_is_not_placed() {
    // The complement of the test above, and what makes it mean something: a PNG cut off after
    // its first chunk does not decode, so a placement appearing at all is proof that the
    // chunks were reassembled rather than that the first one happened to be enough.
    let mut pane = test_plugin_pane_with_cell_size(
        10,
        10,
        Offset::default(),
        Some(SizeInPixels {
            width: 8,
            height: 16,
        }),
    );
    let png = chunky_png();
    let whole = png_transmit_sequence(0xb000, &png);
    // Everything up to the end of the first command, which by itself is not a PNG.
    let first_chunk_end = whole.find("\u{1b}\\").expect("a terminated command") + 2;
    assert!(first_chunk_end < whole.len(), "the fixture did not chunk");
    let mut frame = whole[..first_chunk_end].to_owned();
    frame.push_str(&place_image_sequence(0xb000, 2, 1));
    frame.push_str(&image_row(0xb000, 0, 2));
    pane.handle_plugin_bytes(ClientId::new(1), frame.into_bytes());
    assert!(kitty_chunks(&mut pane, ClientId::new(1)).is_empty());
}

#[test]
fn a_plugins_kitty_replies_are_dropped_rather_than_queued_for_a_pty_it_does_not_have() {
    let mut pane = test_plugin_pane(10, 10, Offset::default());
    // `q` omitted, so the grid would ordinarily answer this - onto a queue nobody drains.
    pane.handle_plugin_bytes(
        ClientId::new(1),
        b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\".to_vec(),
    );
    let grid = pane.grids.get_mut(&ClientId::new(1)).expect("grid");
    assert!(grid.take_pending_messages_to_pty().is_empty());
    assert!(!grid.has_pending_forwarded_queries());
}

/// A load old enough to be past the indicator's grace period, so it draws at once.
fn visible_loading(name: &str) -> LoadingIndication {
    LoadingIndication::new(name.into())
        .with_started_at(Instant::now() - std::time::Duration::from_secs(1))
}

/// What `Tab::handle_plugin_frame` does with a frame a client's instance rendered.
fn plugin_frame(pane: &mut PluginPane, client: ClientId, bytes: &[u8]) {
    let mut ended = LoadingIndication::default();
    ended.ended = true;
    pane.update_loading_indication(ended);
    pane.end_client_loading_indication(client);
    pane.handle_plugin_frame(client, bytes.to_vec(), None);
}

fn screen_of(pane: &PluginPane, client: ClientId) -> String {
    pane.dump_screen(false, Some(client)).trim_end().to_owned()
}

#[test]
fn attachment_build_feedback_is_private_until_retry_renders() {
    let mut pane = test_plugin_pane(8, 64, Offset::default());
    let owner = ClientId::new(1);
    let joining = ClientId::new(2);
    pane.add_client(owner);
    plugin_frame(&mut pane, owner, b"owner");
    pane.start_client_loading_indication(joining, LoadingIndication::building("plugin_7".into()));
    pane.add_client(joining);
    assert_eq!(screen_of(&pane, joining), "Building plugin_7");
    let mut failed = LoadingIndication::building("plugin_7".into());
    failed.indicate_loading_error("Build failed. Retry with yinz plugins reload plugin_7".into());
    pane.start_client_loading_indication(joining, failed);
    pane.progress_animation_offset();
    assert!(screen_of(&pane, joining).contains("yinz plugins reload plugin_7"));
    assert_eq!(screen_of(&pane, owner), "owner");
    plugin_frame(&mut pane, joining, b"retry");
    assert_eq!(screen_of(&pane, joining), "retry");
}

// Regression test: a client attaching loads its own instance of every non-shared plugin, and
// that load used to raise the plugin-wide loading indication, wiping the tab bar of every client
// already attached. Their instances get a state update that changes nothing once the newcomer's
// instance is up, so they never drew it again and sat on "Loading tab-bar..." indefinitely.
#[test]
fn a_client_attaching_shows_loading_only_in_its_own_view() {
    let mut pane = test_plugin_pane(5, 40, Offset::default());
    let attached = ClientId::new(1);
    let attaching = ClientId::new(2);
    pane.add_client(attached);
    pane.start_loading_indication(visible_loading("tab-bar"));
    plugin_frame(&mut pane, attached, b"tab one | tab two");

    pane.add_client(attaching);
    pane.start_client_loading_indication(attaching, visible_loading("tab-bar"));
    assert_eq!(screen_of(&pane, attached), "tab one | tab two");
    assert!(
        screen_of(&pane, attaching).starts_with("Loading tab-bar"),
        "{}",
        screen_of(&pane, attaching)
    );

    // The animation clock ticks while the attaching client's instance loads.
    pane.progress_animation_offset();
    assert_eq!(screen_of(&pane, attached), "tab one | tab two");

    plugin_frame(&mut pane, attaching, b"tab one | tab two (attaching)");
    pane.progress_animation_offset();
    assert_eq!(screen_of(&pane, attached), "tab one | tab two");
    assert_eq!(screen_of(&pane, attaching), "tab one | tab two (attaching)");
}

#[test]
fn a_client_loading_indication_that_precedes_its_grid_is_drawn_when_it_attaches() {
    let mut pane = test_plugin_pane(5, 40, Offset::default());
    let attached = ClientId::new(1);
    let attaching = ClientId::new(2);
    pane.add_client(attached);
    plugin_frame(&mut pane, attached, b"rendered");

    pane.start_client_loading_indication(attaching, visible_loading("tab-bar"));
    assert!(!pane.grids.contains_key(&attaching));
    pane.add_client(attaching);
    assert!(screen_of(&pane, attaching).starts_with("Loading tab-bar"));
    assert_eq!(screen_of(&pane, attached), "rendered");
}

#[test]
fn a_plugin_wide_error_or_reload_replaces_a_clients_own_loading_indication() {
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    let attached = ClientId::new(1);
    let attaching = ClientId::new(2);
    pane.add_client(attached);
    plugin_frame(&mut pane, attached, b"rendered");
    pane.add_client(attaching);
    pane.start_client_loading_indication(attaching, visible_loading("tab-bar"));

    let mut error = LoadingIndication::new("tab-bar".into());
    error.indicate_loading_error("boom".into());
    pane.update_loading_indication(error);
    // The client's dots must not animate back over the error.
    pane.progress_animation_offset();
    for client in [attached, attaching] {
        assert!(screen_of(&pane, client).contains("boom"), "{client:?}");
    }

    let mut retry = visible_loading("retry");
    retry.override_previous_error();
    pane.start_loading_indication(retry);
    for client in [attached, attaching] {
        let view = screen_of(&pane, client);
        assert!(view.starts_with("Loading retry"), "{client:?}: {view}");
        assert!(!view.contains("boom"), "{client:?}: {view}");
    }

    let mut pane = test_plugin_pane(5, 60, Offset::default());
    pane.add_client(attached);
    plugin_frame(&mut pane, attached, b"rendered");
    pane.add_client(attaching);
    pane.start_client_loading_indication(attaching, visible_loading("tab-bar"));
    pane.start_loading_indication(visible_loading("reloaded"));
    for client in [attached, attaching] {
        assert!(
            screen_of(&pane, client).starts_with("Loading reloaded"),
            "{client:?}: {}",
            screen_of(&pane, client)
        );
    }
}

// A client attaching while the plugin is still loading for everyone has an indicator of its own as
// well as the plugin-wide one; only its own may draw in its grid, or the two take turns
// overwriting each other on every tick.
#[test]
fn a_client_attaching_mid_load_shows_only_its_own_loading_indication() {
    let mut pane = test_plugin_pane(5, 60, Offset::default());
    let attached = ClientId::new(1);
    let attaching = ClientId::new(2);
    pane.add_client(attached);
    pane.start_loading_indication(visible_loading("everyone"));
    pane.add_client(attaching);
    pane.start_client_loading_indication(attaching, visible_loading("newcomer"));

    pane.progress_animation_offset();
    assert!(
        screen_of(&pane, attached).starts_with("Loading everyone"),
        "{}",
        screen_of(&pane, attached)
    );
    assert!(
        screen_of(&pane, attaching).starts_with("Loading newcomer"),
        "{}",
        screen_of(&pane, attaching)
    );

    // The load for everyone ending must not draw its last frame over the newcomer's own.
    plugin_frame(&mut pane, attached, b"rendered");
    assert!(
        screen_of(&pane, attaching).starts_with("Loading newcomer"),
        "{}",
        screen_of(&pane, attaching)
    );
}

#[test]
fn plugin_pointer_delivery_receiver_lifecycle() {
    let shutdown = channels::Shutdown::default();
    let (mut pane, receiver) =
        plugin_receiver_with_shutdown(5, 40, Offset::default(), None, &shutdown);
    let client = Some(ClientId::new(2));
    let events = [
        Mouse::ScrollUp(3),
        Mouse::ScrollDown(2),
        Mouse::ScrollLeft(5),
        Mouse::ScrollRight(4),
        Mouse::LeftClick(2, 5),
        Mouse::Hold(-1, 6),
        Mouse::Release(3, 7),
    ];
    for target in [client, None] {
        for mouse in events {
            pane.send_mouse(mouse, target).unwrap();
            let (PluginInstruction::Update(updates), _) = receiver.try_recv().unwrap() else {
                panic!("missing pointer update");
            };
            assert_eq!(
                updates,
                [(Some(PluginId::new(1)), target, Event::Mouse(mouse))]
            );
        }
    }
    assert!(receiver.try_recv().is_err());
    drop(receiver);
    for mouse in events {
        assert!(pane
            .send_mouse(mouse, client)
            .unwrap_err()
            .to_string()
            .contains("plugin 1"));
    }
    for bytes in [BRACKETED_PASTE_BEGIN, b"paste", BRACKETED_PASTE_END] {
        assert!(pane
            .adjust_input_to_plugin(&None, bytes.to_vec(), client)
            .is_none());
    }
    assert!(!pane.text_being_pasted.contains_key(&client));
    shutdown.begin();
    for mouse in events {
        pane.send_mouse(mouse, client).unwrap();
    }
}

/// The first client's grid is 20 by 10 cells while the pane's content rect stays 10 by 5.
fn compact_pane(offset: Offset) -> PluginPane {
    let mut pane = test_plugin_pane(5 + offset.top, 10 + offset.left, offset);
    for client in [ClientId::new(1), ClientId::new(2)] {
        pane.add_client(client);
    }
    assert!(pane.set_client_grid_size(ClientId::new(1), Some((20, 10))));
    assert!(!pane.set_client_grid_size(ClientId::new(1), Some((20, 10))));
    pane
}

#[test]
fn compact_pane_size_belongs_to_one_client() {
    let mut pane = compact_pane(Offset::default());
    let (compact, normal) = (ClientId::new(1), ClientId::new(2));
    let lines = "0123456789abcdefghij\r\n".repeat(9) + "0123456789abcdefghij";
    for client in [compact, normal] {
        plugin_frame(&mut pane, client, format!("\x1b[?7l{lines}").as_bytes());
    }
    assert_eq!(screen_of(&pane, compact).lines().count(), 10);
    assert!(screen_of(&pane, compact).ends_with("abcdefghij"));
    assert_eq!(screen_of(&pane, normal).lines().count(), 5);
    assert_eq!(pane.clients_with_grid_size(), [compact]);
    // A client that attaches while it has a size gets a grid of that size.
    pane.remove_client(compact);
    assert_eq!(pane.client_grid_size(compact), None);
    pane.set_client_grid_size(compact, Some((20, 10)));
    pane.add_client(compact);
    plugin_frame(&mut pane, compact, lines.as_bytes());
    assert_eq!(screen_of(&pane, compact).lines().count(), 10);
    assert!(pane.set_client_grid_size(compact, None));
    assert_eq!(pane.client_grid_size(compact), None);
    plugin_frame(&mut pane, compact, b"\x1b[2J\x1b[5;10HZ");
    assert_eq!(screen_of(&pane, compact).lines().count(), 5);
}

#[test]
fn compact_pane_outer_cursor_stays_inside_the_content_rect() {
    let mut pane = compact_pane(Offset {
        top: 1,
        left: 1,
        ..Default::default()
    });
    let client = ClientId::new(1);
    pane.set_mouse_selection_support(true);
    for (at, inside) in [
        ((9, 4), true),
        ((10, 4), false),
        ((9, 5), false),
        ((19, 9), false),
    ] {
        pane.show_cursor(client, Some(at));
        let outer = inside.then_some((at.0 + 1, at.1 + 1, true));
        assert_eq!(pane.cursor_coordinates(Some(client)), outer, "{at:?}");
        assert_eq!(pane.client_grid_cursor(client), Some(at));
        // The end of a keyboard selection is a cursor too.
        plugin_frame(&mut pane, client, b"\x1b[2J\x1b[5;1H0123456789abcdefghij");
        pane.start_text_selection(client);
        assert_eq!(pane.cursor_coordinates(Some(client)), outer, "{at:?}");
        assert_eq!(pane.client_grid_cursor(client), Some(at));
        pane.finish_text_selection(client);
    }
    pane.show_cursor(client, Some((20, 9)));
    assert_eq!(pane.client_grid_cursor(client), None);
    // Another client has no grid of its own to put a cursor in.
    pane.show_cursor(ClientId::new(2), Some((3, 3)));
    assert_eq!(pane.client_grid_cursor(ClientId::new(2)), None);
}

#[test]
fn compact_pane_keyboard_selection_starts_on_its_last_row() {
    let mut pane = compact_pane(Offset::default());
    pane.set_mouse_selection_support(true);
    for (client, row) in [(ClientId::new(1), 9), (ClientId::new(2), 4)] {
        plugin_frame(&mut pane, client, b"text");
        pane.start_text_selection(client);
        let grid = pane.grids.get(&client).unwrap();
        assert_eq!(grid.text_selection_cursor(), Some((0, row)));
    }
}

#[test]
fn compact_pane_tab_states_fill_the_logical_size() {
    use yinz_types::pane_tabs::*;
    let mut pane = compact_pane(Offset::default());
    let theme = yinz_types::style::TerminalTheme {
        foreground: (1, 2, 3),
        background: (4, 5, 6),
        ansi: [(7, 8, 9); 16],
    };
    pane.update_terminal_theme(Some(theme));
    let is_themed = |chunk: &CharacterChunk| {
        use crate::panes::terminal_character::AnsiCode::RgbCode;
        chunk.theme_background
            && chunk.pane_default_fg == Some(RgbCode(theme.foreground))
            && chunk.pane_default_bg == Some(RgbCode(theme.background))
    };
    let client = ClientId::new(1);
    let pid = PluginId::new(1);
    let tabs = |active: usize, state: PaneTabLoadState| {
        let tab = |plugin_id, state| PaneTabInfo {
            descriptor: PaneTabDescriptor {
                label: "Tab".into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: Default::default(),
                metadata: Default::default(),
            },
            plugin_id,
            terminal_id: None,
            state,
        };
        PaneTabsInfo {
            overlay_group: false,
            id: PaneTabsId(1),
            pane_id: PaneId::Plugin(pid),
            bar_focused: vec![],
            active,
            tabs: vec![
                tab(Some(pid), state.clone()),
                tab(None, PaneTabLoadState::Loading),
            ],
        }
    };
    let rows = |pane: &mut PluginPane| {
        pane.set_should_render(true);
        let content = (pane.get_content_x(), pane.get_content_y());
        let (chunks, ..) = pane.render(Some(client)).unwrap().unwrap();
        chunks
            .into_iter()
            .filter(|chunk| chunk.y >= content.1)
            .map(|chunk| {
                assert!(is_themed(&chunk), "row {}", chunk.y - content.1);
                let text: String = chunk
                    .terminal_characters
                    .iter()
                    .map(|c| c.character)
                    .collect();
                (chunk.y - content.1, text)
            })
            .collect::<Vec<_>>()
    };
    pane.set_pane_tabs(Some(tabs(0, PaneTabLoadState::Failed("broken".into()))));
    pane.set_client_grid_size(client, Some((20, 8)));
    plugin_frame(&mut pane, client, b"content");
    let failed = rows(&mut pane);
    assert_eq!(failed.last(), Some(&(7, format!("{:20}", "r: retry"))));
    // The frame shows fewer rows, and gets its own copy of the hint on the last of them.
    let overlay = pane.cropped_content_overlay(client);
    assert_eq!(overlay.len(), 1);
    assert!(is_themed(&overlay[0]));
    assert_eq!(
        overlay[0].y,
        pane.get_content_y() + pane.get_content_rows() - 1
    );
    assert_eq!(overlay[0].terminal_characters.len(), 10);
    assert!(pane.cropped_content_overlay(ClientId::new(2)).is_empty());
    // A grid of larger text ends inside the frame, which then has its hint already.
    pane.set_client_grid_size(client, Some((5, 2)));
    let failed = rows(&mut pane);
    assert_eq!(failed.last(), Some(&(1, "r: re".to_owned())));
    assert!(pane.cropped_content_overlay(client).is_empty());
    pane.set_client_grid_size(client, Some((20, 8)));

    pane.set_pane_tabs(Some(tabs(1, PaneTabLoadState::Ready)));
    let mut loading = rows(&mut pane);
    assert_eq!(loading.pop(), Some((0, "Loading…".into())));
    // It is drawn over a blank screen of the logical size.
    let blank: Vec<_> = (0..8).map(|row| (row, " ".repeat(20))).collect();
    assert_eq!(loading, blank);
}

/// Withdrawing a size keeps the visible part of a plugin's frame, because no other may follow.
/// The pane's own text is wrapped again instead, as nothing draws it a second time.
#[test]
fn compact_pane_withdrawal_crops_frames_and_wraps_own_text() {
    let client = ClientId::new(1);
    let lines: Vec<_> = (0..10)
        .map(|n| format!("{n}123456789abcdefghij")[..20].to_owned())
        .collect();
    let mut pane = compact_pane(Offset::default());
    plugin_frame(&mut pane, client, lines.join("\r\n").as_bytes());
    assert!(pane.set_client_grid_size(client, None));
    let cropped: Vec<_> = lines[..5]
        .iter()
        .map(|line| line[..10].to_owned())
        .collect();
    assert_eq!(
        screen_of(&pane, client).lines().collect::<Vec<_>>(),
        cropped
    );

    let mut pane = compact_pane(Offset::default());
    plugin_frame(&mut pane, client, b"frame");
    let error = "cannot start: it broke";
    pane.handle_plugin_bytes(client, error.as_bytes().to_vec());
    assert!(pane.set_client_grid_size(client, None));
    assert_eq!(screen_of(&pane, client).replace('\n', ""), error);

    // A frame after the text is a frame again, also for a client that left and came back.
    pane.set_client_grid_size(client, Some((20, 10)));
    plugin_frame(&mut pane, client, lines[0].as_bytes());
    pane.set_client_grid_size(client, None);
    assert_eq!(screen_of(&pane, client).trim_end(), &lines[0][..10]);
}

/// Watchers were never shown a crop of a grid with images, so it is resized like any other.
#[test]
fn compact_pane_withdrawal_resizes_a_grid_with_an_image() {
    let client = ClientId::new(1);
    let mut pane = compact_pane(Offset::default());
    pane.handle_plugin_frame(
        client,
        [
            b"0123456789abcdef".to_vec(),
            image_frame(42, 2, &tiny_png()),
        ]
        .concat(),
        None,
    );
    assert!(pane.client_grid_has_images(client));
    assert!(pane.set_client_grid_size(client, None));
    assert!(screen_of(&pane, client).contains("abcdef"));
}

/// The part of the pane that larger text did not reach is blank until the next frame.
#[test]
fn enlarged_pane_withdrawal_keeps_its_frame_and_adds_blanks() {
    let client = ClientId::new(1);
    let mut pane = compact_pane(Offset::default());
    assert!(pane.set_client_grid_size(client, Some((5, 2))));
    plugin_frame(&mut pane, client, b"01234\r\n56789");
    assert!(pane.set_client_grid_size(client, None));
    let (chunks, ..) = pane.render(Some(client)).unwrap().unwrap();
    let rows: Vec<String> = chunks
        .iter()
        .map(|chunk| {
            let characters = chunk.terminal_characters.iter();
            characters.map(|c| c.character).collect()
        })
        .collect();
    let blank = " ".repeat(10);
    let expected = [format!("{:10}", "01234"), format!("{:10}", "56789")];
    assert_eq!(rows[..2], expected);
    assert_eq!(rows[2..], [blank.clone(), blank.clone(), blank]);
}

/// A cursor from before the text grew can be outside the grid while it is inside the frame.
#[test]
fn enlarged_pane_shows_no_cursor_beside_its_grid() {
    let client = ClientId::new(1);
    let mut pane = compact_pane(Offset::default());
    pane.set_client_grid_size(client, None);
    pane.show_cursor(client, Some((8, 1)));
    assert_eq!(pane.cursor_coordinates(Some(client)), Some((8, 1, true)));
    pane.set_client_grid_size(client, Some((5, 2)));
    assert_eq!(pane.client_grid_cursor(client), None);
    assert_eq!(pane.cursor_coordinates(Some(client)), None);
    pane.show_cursor(client, Some((4, 1)));
    assert_eq!(pane.cursor_coordinates(Some(client)), Some((4, 1, true)));
    // A grid larger than the frame can have a cursor the frame does not show.
    pane.set_client_grid_size(client, Some((20, 10)));
    pane.show_cursor(client, Some((12, 1)));
    assert_eq!(pane.client_grid_cursor(client), Some((12, 1)));
    assert_eq!(pane.cursor_coordinates(Some(client)), None);
}
