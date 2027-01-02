use super::*;
use crate::hook_fixtures::flat_hook;
use crate::output::Output;
use serde_json::json;
use std::time::Duration;
use yinz_types::internal_ids::{PluginId, SessionName};
use yinz_types::keys::{BareKey, KeyWithModifier};

mod macros;
mod replies;

const CLIENT: ClientId = ClientId::new(1);
const SIZE: Size = Size { cols: 80, rows: 24 };

fn selection_screen() -> (Screen, Receiver<(PluginInstruction, ErrorContext)>) {
    selection_screen_with_keybinds(vec![])
}

fn selection_screen_with_keybinds(
    keybinds: yinz_types::data::KeybindsVec,
) -> (Screen, Receiver<(PluginInstruction, ErrorContext)>) {
    let mut screen = create_non_mirrored_screen(SIZE);
    // The synthetic default theme gives selected and ordinary text the same colors.
    screen.core.style.colors.text_selected.background =
        yinz_types::colors::PaletteColor::Rgb((30, 80, 130));
    let (sender, receiver) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    new_tab(&mut screen, 1, TabId::new(0));
    screen.core.mode_info.entry(CLIENT).or_default().keybinds = keybinds;
    screen.change_mode(InputMode::Normal, None, CLIENT).unwrap();
    screen.toggle_command_palette(CLIENT);
    // Apply the mode update sent by the server when the palette opens.
    screen.change_mode(InputMode::Locked, None, CLIENT).unwrap();
    assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Locked);
    screen
        .palette
        .state_mut(CLIENT)
        .widget_mut()
        .open_text("alpha beta".into());
    (screen, receiver)
}

fn palette_text_position(screen: &mut Screen, client: ClientId, text: &str) -> Position {
    let surface = screen.command_palette_surface(client).unwrap();
    let widget = screen.palette.state_mut(client).widget_mut();
    let layout = widget.layout(surface);
    widget
        .chunks(&layout, &screen.core.style)
        .iter()
        .find_map(|chunk| {
            let line: String = chunk
                .terminal_characters
                .iter()
                .map(|c| c.character)
                .collect();
            use unicode_width::UnicodeWidthStr;
            line.find(text)
                .map(|byte| Position::new(chunk.y as i32, (chunk.x + line[..byte].width()) as u16))
        })
        .unwrap_or_else(|| panic!("missing palette text {text:?}"))
}

fn copied_text(receiver: &Receiver<(PluginInstruction, ErrorContext)>) -> Vec<String> {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::RecordClipboard(entry) => Some(entry.content),
            _ => None,
        })
        .collect()
}

#[test]
fn palette_drag_uses_clipboard_setting_and_explicit_copy_including_busy_views() {
    for automatic in [false, true] {
        for busy in [false, true] {
            let key = KeyWithModifier::new(BareKey::Char('c')).with_ctrl_modifier();
            let (mut screen, plugins) = selection_screen_with_keybinds(vec![(
                InputMode::Normal,
                vec![(key.clone(), vec![Action::Copy])],
            )]);
            screen.core.copy_options.copy_on_select = automatic;
            screen.palette.state_mut(CLIENT).widget_mut().set_busy(busy);
            let renders = screen_wired_to_server(&mut screen);
            let mut grid = grid_for_render_snapshot(SIZE);
            render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
            let start = palette_text_position(&mut screen, CLIENT, "alpha");
            let end = Position::new(start.line() as i32, (start.column() + 5) as u16);
            let before_background = grid.as_character_lines()[start.line() as usize]
                [start.column()]
            .styles
            .background;
            screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
            screen.handle_mouse_event(MouseEvent::new_left_motion_event(end), CLIENT);
            render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
            let cells = grid.as_character_lines();
            assert_ne!(
                cells[start.line() as usize][start.column()]
                    .styles
                    .background,
                before_background
            );
            assert!(copied_text(&plugins).is_empty(), "motion must not copy");
            screen.handle_mouse_event(MouseEvent::new_left_release_event(end), CLIENT);
            if automatic {
                assert_eq!(copied_text(&plugins), vec!["alpha"]);
            } else {
                assert!(copied_text(&plugins).is_empty());
                assert!(screen.command_palette_handles_input(&Some(key), &[], false, CLIENT));
                assert_eq!(copied_text(&plugins), vec!["alpha"]);
            }
            assert!(!screen.palette.palette_captures_mouse(CLIENT));
            // Ordinary clicks clear the previous highlight and do not copy again.
            screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
            screen.handle_mouse_event(MouseEvent::new_left_release_event(start), CLIENT);
            assert!(copied_text(&plugins).is_empty());
        }
    }
}

#[test]
fn palette_copy_respects_explicit_locked_bindings() {
    for actions in [vec![Action::Copy], vec![Action::NoOp], vec![]] {
        let key = KeyWithModifier::new(BareKey::Char('c')).with_ctrl_modifier();
        let should_copy = actions.contains(&Action::Copy);
        let (mut screen, plugins) = selection_screen_with_keybinds(vec![
            (InputMode::Normal, vec![(key.clone(), vec![Action::Copy])]),
            (InputMode::Locked, vec![(key.clone(), actions)]),
        ]);
        screen.core.copy_options.copy_on_select = false;
        let start = palette_text_position(&mut screen, CLIENT, "alpha");
        let end = Position::new(start.line() as i32, (start.column() + 5) as u16);
        screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_left_release_event(end), CLIENT);
        assert!(copied_text(&plugins).is_empty());
        assert!(screen.command_palette_handles_input(&Some(key), &[], false, CLIENT));
        assert_eq!(
            copied_text(&plugins),
            if should_copy { vec!["alpha"] } else { vec![] }
        );
    }
}

#[test]
fn palette_drag_captures_outside_release_and_cancelled_gestures() {
    for cancel in ["outside", "text", "scroll", "key", "close", "suspend"] {
        let (mut screen, plugins) = selection_screen();
        let start = palette_text_position(&mut screen, CLIENT, "alpha");
        let end = Position::new(start.line() as i32, (start.column() + 5) as u16);
        screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_left_motion_event(end), CLIENT);
        match cancel {
            "text" => screen
                .palette
                .state_mut(CLIENT)
                .widget_mut()
                .open_text("changed".into()),
            "scroll" => screen.handle_mouse_event(MouseEvent::new_scroll_down_event(start), CLIENT),
            "key" => {
                palette_key(&mut screen, BareKey::Down);
            },
            "close" => {
                screen.close_command_palette(CLIENT);
            },
            "suspend" => {
                screen.palette.state_mut(CLIENT).set_suspended(true);
            },
            _ => {},
        }
        let outside = Position::new(0, 0);
        screen.handle_mouse_event(MouseEvent::new_left_motion_event(outside), CLIENT);
        screen.handle_mouse_event(MouseEvent::new_left_release_event(outside), CLIENT);
        assert!(!screen.palette.palette_captures_mouse(CLIENT), "{cancel}");
        if cancel != "outside" {
            assert!(copied_text(&plugins).is_empty(), "{cancel}");
        }
        let pane = screen
            .get_active_tab(CLIENT)
            .unwrap()
            .get_active_pane(CLIENT)
            .unwrap();
        assert!(
            pane.get_selected_text(CLIENT).is_none(),
            "{cancel}: no pane selection"
        );
        assert!(!screen.active_pane_is_scrolled(CLIENT));
    }
}

#[test]
fn palette_drag_on_a_picker_row_does_not_click_it() {
    let mut screen = theme_screen();
    open_themes(&mut screen);
    let start = palette_text_position(&mut screen, CLIENT, "alpha");
    let end = Position::new(start.line() as i32, (start.column() + 5) as u16);
    screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
    screen.handle_mouse_event(MouseEvent::new_left_motion_event(end), CLIENT);
    screen.handle_mouse_event(MouseEvent::new_left_release_event(end), CLIENT);
    assert_eq!(screen.core.style.colors, screen.core.themes["beta"]);
    screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
    screen.handle_mouse_event(MouseEvent::new_left_release_event(start), CLIENT);
    assert_eq!(screen.core.style.colors, screen.core.themes["alpha"]);
}

#[test]
fn palette_selections_belong_to_the_client_that_dragged() {
    let (mut screen, plugins) = selection_screen();
    screen.core.copy_options.copy_on_select = false;
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.toggle_command_palette(other);
    screen
        .palette
        .state_mut(other)
        .widget_mut()
        .open_text("second client".into());
    let start = palette_text_position(&mut screen, CLIENT, "alpha");
    let end = Position::new(start.line() as i32, (start.column() + 5) as u16);
    screen.handle_mouse_event(MouseEvent::new_left_press_event(start), CLIENT);
    screen.handle_mouse_event(MouseEvent::new_left_release_event(end), CLIENT);
    screen.copy_selection(other).unwrap();
    assert!(copied_text(&plugins).is_empty());
    screen.copy_selection(CLIENT).unwrap();
    assert_eq!(copied_text(&plugins), vec!["alpha"]);
}

#[test]
fn palette_wheel_moves_selection_without_scrolling_terminal() {
    let mut screen = screen();
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .get_active_pane_mut(CLIENT)
        .unwrap()
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"scrollback\r\n".repeat(100));
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b" ", false, CLIENT);
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    screen.handle_mouse_event(
        MouseEvent::new_scroll_down_event(Position::new(10, 30)),
        CLIENT,
    );
    let after = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_ne!(before, after);
    screen.handle_mouse_event(
        MouseEvent::new_scroll_up_event(Position::new(10, 30)),
        CLIENT,
    );
    assert_eq!(
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        before
    );
    // A trackpad's own count reaches the list too: three lines are a notch.
    let mut event = MouseEvent::new_scroll_down_event(Position::new(10, 30));
    for (wheel_lines, same) in [(1, false), (2, true)] {
        event.wheel_lines = wheel_lines;
        screen.handle_mouse_event(event, CLIENT);
        let now = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(now == after, same, "{wheel_lines}");
    }
    assert!(!screen.active_pane_is_scrolled(CLIENT));
}

fn screen() -> Screen {
    let mut screen = create_non_mirrored_screen(SIZE);
    new_tab(&mut screen, 1, TabId::new(0));
    screen
}

#[test]
fn palette_text_spaces_cover_dividers_and_dismissal_restores_them() {
    let mut screen = screen();
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(
            PaneId::Terminal(TerminalId::new(2)),
            None,
            None,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    for opacity in [85, 0, 100, 85] {
        let mut config = test_screen_config();
        config.background_opacity = opacity;
        screen
            .reconfigure(config, Keybinds::default(), CLIENT)
            .unwrap();
        let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let cells = grid.as_character_lines();
        assert_eq!(cells[11][17].character, '─', "{before}");
        screen.toggle_command_palette(CLIENT);
        screen.command_palette_handles_input(&None, b" ", false, CLIENT);
        for step in 0..=6 {
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                frame.contains("Archived agents…"),
                "opacity={opacity}, step={step}:\n{frame}"
            );
            if step < 5 {
                palette_key(&mut screen, BareKey::Down);
            } else {
                palette_key(&mut screen, BareKey::Up);
            }
        }
        screen
            .resize_to_screen(Size { cols: 70, rows: 24 })
            .unwrap();
        grid.change_size(24, 70);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Archived agents…"), "{frame}");
        screen.resize_to_screen(SIZE).unwrap();
        grid.change_size(SIZE.rows, SIZE.cols);
        screen.close_command_palette(CLIENT);
        assert_eq!(
            render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
            before
        );
        assert_eq!(grid.as_character_lines(), cells);
    }
}

fn floating_only_screen() -> Screen {
    let mut screen = screen();
    let tab = screen.get_active_tab_mut(CLIENT).unwrap();
    tab.new_floating_pane(
        PaneId::Terminal(TerminalId::new(2)),
        None,
        None,
        false,
        true,
        None,
        None,
    )
    .unwrap();
    tab.close_pane(PaneId::Terminal(TerminalId::new(1)), false, None);
    screen
}

#[test]
fn palette_dismissal_restores_cells_outside_floating_panes() {
    let mut screen = floating_only_screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (cursor_before, before) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    let cells_before = grid.as_character_lines();
    screen.toggle_command_palette(CLIENT);
    let opened = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(opened.contains("Do · Project:"), "{opened}");
    let compact_cells = grid.as_character_lines();
    screen.command_palette_handles_input(&None, b"Rename tab", false, CLIENT);
    let expanded = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(expanded.contains("> Rename tab"), "{expanded}");
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
        &[],
        false,
        CLIENT,
    );
    assert_eq!(
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        opened
    );
    assert_eq!(grid.as_character_lines(), compact_cells);
    screen.close_command_palette(CLIENT);
    let (cursor_after, after) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(after, before);
    assert_eq!(grid.as_character_lines(), cells_before);
    assert_eq!(cursor_after, cursor_before);
}

#[test]
fn watchers_see_only_the_followed_palette_and_restore_the_floating_background() {
    let mut screen = floating_only_screen();
    let other = ClientId::new(2);
    let watcher = ClientId::new(3);
    screen.add_client(other).unwrap();
    screen.add_watcher_client(watcher).unwrap();
    screen.set_watcher_size(watcher, SIZE);
    screen.set_followed_client(CLIENT).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (cursor_before, before) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    let cells_before = grid.as_character_lines();

    screen.toggle_command_palette(other);
    screen.command_palette_handles_input(&None, b"private", false, other);
    let snapshot = render_frame_into(&mut screen, &receiver, watcher, &mut grid);
    assert_eq!(snapshot, before, "another client's palette stays private");

    screen.toggle_command_palette(CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert!(snapshot.contains("Do · Project:"), "{snapshot}");
    assert!(!snapshot.contains("private"), "{snapshot}");
    assert_eq!(cursor, Some((6, 3)));
    screen.command_palette_handles_input(&None, b"Rename tab", false, CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert!(
        snapshot.contains("> Rename tab") && snapshot.contains("Rename tab"),
        "{snapshot}"
    );
    assert!(!snapshot.contains("New pane"), "{snapshot}");
    assert_eq!(cursor, Some((16, 3)));

    screen.close_command_palette(CLIENT);
    let (cursor_after, after) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert_eq!(after, before);
    assert_eq!(grid.as_character_lines(), cells_before);
    assert_eq!(cursor_after, cursor_before);
}

#[test]
fn a_smaller_watcher_crops_the_palette_cursor_and_restores_it_when_back_in_bounds() {
    let mut screen = screen();
    let watcher = ClientId::new(2);
    let size = Size { cols: 20, rows: 8 };
    screen.add_watcher_client(watcher).unwrap();
    screen.set_watcher_size(watcher, size);
    screen.set_followed_client(CLIENT).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(size);
    screen.toggle_command_palette(CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert!(snapshot.contains("> "), "{snapshot}");
    assert_eq!(cursor, Some((6, 3)));
    screen.command_palette_handles_input(&None, b"a very long query", false, CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert!(snapshot.contains("> a very long qu"), "{snapshot}");
    assert_eq!(
        cursor, None,
        "the input cursor is outside this watcher's width"
    );
    assert!(screen.core.watcher_clients[&watcher].cursor_was_cropped());
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Home)),
        &[],
        false,
        CLIENT,
    );
    let (cursor, _) = render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert_eq!(cursor, Some((6, 3)));
    assert!(!screen.core.watcher_clients[&watcher].cursor_was_cropped());
    screen.close_command_palette(CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, watcher, &mut grid);
    assert!(!snapshot.contains("a very long qu"), "{snapshot}");
    assert_eq!(cursor, Some(pane_cursor(&mut screen, CLIENT)));
}

#[test]
fn palette_keeps_focus_owns_input_and_resets_on_reopen() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let pane = screen.get_active_pane_id(&CLIENT);
    let underlying_cursor = pane_cursor(&mut screen, CLIENT);
    screen.toggle_command_palette(CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(cursor, Some((6, 3)), "{snapshot}");
    assert!(snapshot.contains("Do · Project:") && !snapshot.contains("New pane"));
    assert_eq!(screen.get_active_pane_id(&CLIENT), pane);
    // Even an intercepting plugin must not get the palette's keys.
    assert!(!screen
        .write_character(
            Some(KeyWithModifier::new(BareKey::Char('☃'))),
            "☃".as_bytes().to_vec(),
            false,
            CLIENT,
            &HashMap::from([(CLIENT, crate::PluginId::new(5))]),
            None
        )
        .unwrap());
    assert!(screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Enter)),
        &[],
        false,
        CLIENT
    ));
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("No matches"), "{snapshot}");
    assert!(!snapshot.contains("New pane"), "{snapshot}");
    assert_eq!(screen.get_active_pane_id(&CLIENT), pane);
    assert!(screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Esc)),
        &[],
        false,
        CLIENT
    ));
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(cursor, Some(underlying_cursor), "{snapshot}");
    assert!(
        !snapshot.contains("Selected:") && !snapshot.contains("Do · Project:"),
        "{snapshot}"
    );
    screen.toggle_command_palette(CLIENT);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("Do · Project:") && !snapshot.contains("Selected:"),
        "{snapshot}"
    );
}

#[test]
fn palette_is_private_to_each_client_and_dismisses_on_tab_change_or_disconnect() {
    let mut screen = screen();
    let second = ClientId::new(2);
    screen.add_client(second).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.toggle_command_palette(CLIENT);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, second, &mut grid);
    assert!(!snapshot.contains("Do · Project:"), "{snapshot}");
    assert_eq!(cursor, Some(pane_cursor(&mut screen, second)));
    screen.toggle_command_palette(second);
    screen.command_palette_handles_input(&None, b"Rename tab", false, CLIENT);
    screen.command_palette_handles_input(&None, b"Close pane", false, second);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("Rename tab") && !snapshot.contains("Close pane"),
        "{snapshot}"
    );
    let snapshot = render_frame_into(&mut screen, &receiver, second, &mut grid);
    assert!(
        snapshot.contains("Close pane") && !snapshot.contains("Rename tab"),
        "{snapshot}"
    );
    new_tab(&mut screen, 2, TabId::new(1));
    screen.render().unwrap();
    assert!(!screen.palette.command_palette_is_open(CLIENT));
    assert!(screen.palette.command_palette_is_open(second));
    screen.remove_client(second).unwrap();
    assert!(!screen.palette.has_open_palettes());
}

#[test]
fn agent_info_requests_keep_each_clients_timezone_and_clear_it_on_disconnect() {
    use yinz_runtime::{
        channels::{unbounded, SenderWithContext},
        client_time::ClientTimeZone,
    };
    let mut screen = screen();
    let second = ClientId::new(2);
    screen.add_client(second).unwrap();
    let (tx, rx) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    for (client, timezone, expected) in [
        (CLIENT, "America/Chicago", "Dec. 31st, 1969, 6pm"),
        (second, "Asia/Tokyo", "Jan. 1st, 1970, 9am"),
    ] {
        screen
            .core
            .client_timezones
            .insert(client, ClientTimeZone::from_client(Some(timezone)));
        screen.toggle_command_palette(client);
        screen.command_palette_handles_input(&None, b"codex project", false, client);
        screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Enter)),
            b"",
            false,
            client,
        );
        let request = rx
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PaletteAgent(request) => Some(request),
                _ => None,
            })
            .unwrap();
        assert_eq!(request.client, client);
        assert_eq!(request.timezone.timestamp(Some(0)), expected);
    }
    screen.remove_client(second).unwrap();
    assert!(!screen.core.client_timezones.contains_key(&second));
    assert_eq!(
        screen.core.client_timezones[&CLIENT].timestamp(Some(0)),
        "Dec. 31st, 1969, 6pm"
    );
}

#[test]
fn palette_paste_resize_and_outside_click_repaint_without_changing_focus() {
    let mut screen = screen();
    let other_pane = PaneId::Terminal(TerminalId::new(2));
    let tab = screen.get_active_tab_mut(CLIENT).unwrap();
    tab.horizontal_split(other_pane, None, None, CLIENT, None, None)
        .unwrap();
    tab.move_focus_up(CLIENT).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let pane = screen.get_active_pane_id(&CLIENT);
    screen.toggle_command_palette(CLIENT);
    for bytes in [b"\x1b[200~".as_slice(), b"New\npane", b"\x1b[201~"] {
        assert!(!screen
            .write_character(None, bytes.to_vec(), false, CLIENT, &HashMap::new(), None)
            .unwrap());
    }
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("> New pane") && !snapshot.contains("New tab"),
        "{snapshot}"
    );
    let small = Size { cols: 30, rows: 8 };
    screen.resize_to_screen(small).unwrap();
    grid.change_size(small.rows, small.cols);
    let (cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("New pane"), "{snapshot}");
    assert!(cursor.is_some_and(|(x, y)| x < small.cols && y < small.rows));
    screen.resize_to_screen(SIZE).unwrap();
    grid.change_size(SIZE.rows, SIZE.cols);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    screen.handle_mouse_event(
        MouseEvent::new_left_press_event(Position::new(20, 60)),
        CLIENT,
    );
    screen.handle_mouse_event(
        MouseEvent::new_left_release_event(Position::new(20, 60)),
        CLIENT,
    );
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!snapshot.contains("New pane"), "{snapshot}");
    assert_eq!(screen.get_active_pane_id(&CLIENT), pane);
    // The same click after dismissal reaches the other pane normally.
    screen.handle_mouse_event(
        MouseEvent::new_left_press_event(Position::new(20, 60)),
        CLIENT,
    );
    screen.handle_mouse_event(
        MouseEvent::new_left_release_event(Position::new(20, 60)),
        CLIENT,
    );
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(other_pane));
}

#[test]
fn mixed_save_keeps_shared_palette_arrows_and_peer_mode() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use crate::thread_bus::ThreadConfigChange;
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for simplified in [true, false] {
        let peer = ClientId::new(2);
        let plugin = PluginId::new(77);
        let (mut screen, capture) = create_new_screen_with_theme_capture(SIZE);
        let owners = screen.core.bus.senders.session.clone();
        owners.register_attachment(CLIENT);
        owners.register_attachment(peer);
        new_tab(&mut screen, 1, TabId::new(0));
        screen.add_client(peer).unwrap();
        add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(plugin), false);
        let (tx, rx) = channels::unbounded();
        let senders = ThreadSenders {
            context: Some(test_context()),
            to_screen: Some(SenderWithContext::new(tx)),
            ..ThreadSenders::sink()
        };
        let mut state = EventLoopState::default();
        let mut deliver = |screen: &mut Screen, change: ThreadConfigChange, saved| {
            senders.reconfigure_threads(vec![change], None, None, saved);
            let instruction = rx.try_recv().unwrap().0;
            assert!(process_instruction(screen, &mut state, instruction)
                .unwrap()
                .is_continue());
        };
        let mut active = Config::default();
        active.options.simplified_ui = Some(simplified);
        deliver(&mut screen, (CLIENT, active).into(), false);
        capture.drain_plugin_updates();

        // Only the peer's mouse setting changed. The server keeps the active
        // rendering defaults while forwarding the peer's own mode preference.
        let mut recipient = Config::default();
        recipient.options.simplified_ui = Some(!simplified);
        recipient.options.mouse_mode = Some(false);
        recipient.ui.pane_frames.hide_session_name = true;
        let mut change = ThreadConfigChange::from((peer, recipient));
        change.config.options.simplified_ui = Some(simplified);
        deliver(&mut screen, change, true);
        let modes: Vec<_> = capture
            .drain_plugin_updates()
            .into_iter()
            .filter_map(|(id, client, event)| match event {
                Event::ModeUpdate(info) if id == Some(plugin) && client == Some(peer) => Some(info),
                _ => None,
            })
            .collect();
        assert_eq!(modes.len(), 1);
        // ModeInfo's legacy arrow_fonts capability is inverted.
        assert_eq!(modes[0].capabilities.arrow_fonts, !simplified);
        assert!(modes[0].style.hide_session_name);
        assert_eq!(
            screen.core.default_mode_info.capabilities.arrow_fonts,
            simplified
        );

        screen.get_active_tab_mut(CLIENT).unwrap().set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Waiting,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: Some("permission".into()),
                wait_reason: None,
                wait_needs_a_person: true,
                cwd: None,
                session_id: None,
                run_id: None,
            }),
        );
        let renders = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        palette_search(&mut screen, "provider:codex");
        palette_key(&mut screen, BareKey::Enter);
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        let button = grid
            .as_character_lines()
            .iter()
            .map(|cells| cells.iter().map(|cell| cell.character).collect::<String>())
            .find(|line| line.contains(" Focus "))
            .expect("agent info has a Focus button");
        assert_eq!(button.contains('\u{e0b0}'), !simplified, "{button}");
    }
}

#[test]
fn palette_focus_click_captures_release_before_terminal_mouse_reporting() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = create_non_mirrored_screen(SIZE);
    let (pty_writer_tx, pty_writer_rx) =
        channels::unbounded::<(PtyWriteInstruction, ErrorContext)>();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(pty_writer_tx));
    new_tab(&mut screen, 1, TabId::new(0));
    let terminal = TerminalId::new(1);
    let pane = PaneId::Terminal(terminal);
    let tab = screen.get_active_tab_mut(CLIENT).unwrap();
    tab.handle_pty_bytes(terminal, b"\x1b[?1002h\x1b[?1006h".to_vec())
        .unwrap();
    tab.set_pane_agent(
        pane,
        Some(AgentInfo {
            kind: "claude".into(),
            state: AgentState::Waiting,
            source: AgentSource::Reported,
            detail: None,
            waiting_on: Some("permission".into()),
            wait_reason: None,
            wait_needs_a_person: true,
            cwd: None,
            session_id: None,
            run_id: None,
        }),
    );
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    palette_search(&mut screen, "state:waiting");
    palette_key(&mut screen, BareKey::Enter);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    let (row, col) = grid
        .as_character_lines()
        .iter()
        .enumerate()
        .find_map(|(row, cells)| {
            let line = cells.iter().map(|cell| cell.character).collect::<String>();
            line.find("Focus")
                .map(|byte| (row, line[..byte].chars().count()))
        })
        .expect("agent info has a Focus button");
    pty_writer_rx.try_iter().for_each(drop);
    screen.handle_mouse_event(
        MouseEvent::new_left_press_event(Position::new(row as i32, col as u16)),
        CLIENT,
    );
    assert!(!screen.palette.command_palette_is_open(CLIENT));
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
    assert!(screen.palette.has_mouse_capture(CLIENT));
    let position = Position::new(5, 5);
    screen.handle_mouse_event(MouseEvent::new_left_motion_event(position), CLIENT);
    screen.handle_mouse_event(MouseEvent::new_left_release_event(position), CLIENT);
    assert!(pty_writer_rx.try_recv().is_err());
    assert!(!screen.palette.has_mouse_capture(CLIENT));

    // Capture ends at release, so the next click reaches the mouse-reporting app.
    screen.handle_mouse_event(MouseEvent::new_left_press_event(position), CLIENT);
    screen.handle_mouse_event(MouseEvent::new_left_release_event(position), CLIENT);
    let writes = pty_writer_rx
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyWriteInstruction::Write(bytes, id, _) => Some((bytes, id)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(writes.len(), 2);
    assert!(writes
        .iter()
        .all(|(bytes, id)| { *id == terminal && bytes.starts_with(b"\x1b[<") }));
    assert!(writes[0].0.ends_with(b"M"));
    assert!(writes[1].0.ends_with(b"m"));
}

#[test]
fn opening_palette_closes_context_menu_and_toggle_key_closes_palette() {
    let mut screen = screen();
    screen.open_context_menu(
        yinz_types::data::ContextMenuContext {
            pane_id: screen.get_active_pane_id(&CLIENT).unwrap(),
            ..Default::default()
        },
        CLIENT,
    );
    screen.toggle_command_palette(CLIENT);
    assert!(!screen.menus.context_menu_is_open(CLIENT));
    assert!(screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Char('d')).with_ctrl_modifier()),
        &[],
        true,
        CLIENT
    ));
    assert!(!screen.palette.has_open_palettes());
}

#[test]
fn palette_cursor_is_opaque_on_query_idle_and_watcher_frames() {
    use yinz_terminal::panes::terminal_character::AnsiCode;

    for watching in [false, true] {
        let mut screen = screen();
        let mut config = test_screen_config();
        config.background_opacity = 50;
        config.theme.text_unselected.background =
            yinz_types::colors::PaletteColor::Rgb((90, 80, 70));
        screen
            .reconfigure(config, Keybinds::default(), CLIENT)
            .unwrap();
        let watcher = ClientId::new(2);
        screen.add_watcher_client(watcher).unwrap();
        screen.set_watcher_size(watcher, SIZE);
        screen.set_followed_client(CLIENT).unwrap();
        let client = if watching { watcher } else { CLIENT };
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let paint = (1..=SIZE.rows)
            .map(|row| format!("\x1b[{row};1H{}", "w".repeat(SIZE.cols)))
            .collect::<String>();
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(1),
                format!("\x1b[?7l\x1b[48;2;10;20;30m{paint}").into_bytes(),
            )
            .unwrap();
        screen.toggle_command_palette(CLIENT);
        let background = Some(AnsiCode::from(
            screen.core.style.colors.text_unselected.background,
        ));
        for (query, expected_x) in [("", 6), ("pane", 10)] {
            screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT);
            for _ in 0..2 {
                let (cursor, frame) =
                    render_frame_and_cursor_into(&mut screen, &receiver, client, &mut grid);
                assert_eq!(cursor, Some((expected_x, 3)), "{frame}");
                let cells = grid.as_character_lines();
                assert_eq!(cells[3][expected_x].character, ' ');
                assert_eq!(cells[3][expected_x].styles.background, background);
                assert_eq!(cells[3][expected_x + 1].character, 'w');
                assert_ne!(cells[3][expected_x + 1].styles.background, background);
            }
        }
        palette_key(&mut screen, BareKey::Left);
        let (cursor, _) = render_frame_and_cursor_into(&mut screen, &receiver, client, &mut grid);
        assert_eq!(cursor, Some((9, 3)));
        let cells = grid.as_character_lines();
        assert_eq!(cells[3][9].character, 'e');
        assert_eq!(cells[3][9].styles.background, background);
        assert_eq!(cells[3][10].character, 'w');
        assert_ne!(cells[3][10].styles.background, background);
    }
}

#[test]
fn palette_hides_covered_emoji_and_restores_them_on_dismissal() {
    for opacity in [0, 50, 85, 100] {
        let mut screen = screen();
        let mut config = test_screen_config();
        config.background_opacity = opacity;
        screen
            .reconfigure(config, Keybinds::default(), CLIENT)
            .unwrap();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(1),
                "\x1b[4;40Hemoji:👇end\x1b[22;40Houtside:👇end"
                    .as_bytes()
                    .to_vec(),
            )
            .unwrap();
        let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(before.contains("emoji:👇end"), "{before}");
        screen.toggle_command_palette(CLIENT);
        let expected = if opacity == 0 {
            "emoji:👇end"
        } else {
            "emoji:  end"
        };
        let open = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(open.contains(expected), "opacity={opacity}:\n{open}");
        assert!(open.contains("outside:👇end"), "{open}");
        // A query-only frame reuses the backing without new pane output.
        palette_key(&mut screen, BareKey::Left);
        let idle = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(idle.contains(expected), "{idle}");
        screen.close_command_palette(CLIENT);
        let closed = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(closed.contains("emoji:👇end"), "{closed}");
        assert!(closed.contains("outside:👇end"), "{closed}");
    }
}

#[test]
fn palette_repaints_its_background_on_frames_without_new_pane_output() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.toggle_command_palette(CLIENT);
    for text in ["background one", "background two"] {
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), format!("\x1b[4;40H{text}").into_bytes())
            .unwrap();
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(snapshot.contains(text), "{snapshot}");
        let cells = grid.as_character_lines();
        // A query-only frame must tint fresh pane cells too, rather than clearing the backing text.
        screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Left)),
            &[],
            false,
            CLIENT,
        );
        let unchanged = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(snapshot, unchanged);
        assert_eq!(
            cells,
            grid.as_character_lines(),
            "backing colors must not accumulate tint"
        );
    }
    screen.close_command_palette(CLIENT);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("background two") && !snapshot.contains("Do · Project:"),
        "{snapshot}"
    );
}

#[test]
fn palette_navigation_does_not_repaint_pane_contents_or_borders() {
    for query in [" ", "pane"] {
        let mut screen = screen();
        let mut config = test_screen_config();
        config.pane_frame_style = PaneFrameStyle::Full;
        screen
            .reconfigure(config, Keybinds::default(), CLIENT)
            .unwrap();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        screen.toggle_command_palette(CLIENT);
        screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT);
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let original = grid.as_character_lines();
        for key in [BareKey::Down, BareKey::Up, BareKey::Down, BareKey::Up] {
            let before = grid.as_character_lines();
            palette_key(&mut screen, key);
            let mut output = Output::default();
            output.pane_change_client = Some(CLIENT);
            screen.prepare_command_palette_render();
            output.set_input_overlay_clients(std::iter::once(CLIENT));
            screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .render_panes(&mut output, None)
                .unwrap();
            assert!(
                output.rendered_pane_contents.is_empty(),
                "navigation repainted pane contents"
            );
            assert!(
                output.rendered_pane_frames.is_empty(),
                "navigation repainted pane frames"
            );
            assert!(
                !output.rendered_pane_boundaries,
                "navigation repainted pane boundaries"
            );
            screen
                .render_command_palettes(&mut output, std::iter::once(CLIENT), false)
                .unwrap();
            let rendered = output.serialize().unwrap();
            take_snapshot_and_cursor_coordinates(&rendered[&CLIENT], &mut grid);
            assert_ne!(
                before,
                grid.as_character_lines(),
                "navigation changes selection"
            );
        }
        assert_eq!(original, grid.as_character_lines());
    }
}

#[test]
fn palette_backing_refreshes_terminal_colors_and_theme() {
    use yinz_types::colors::PaletteColor;
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(
            TerminalId::new(1),
            b"\x1b[4;40Hdefault \x1b[31mindexed".to_vec(),
        )
        .unwrap();
    screen.toggle_command_palette(CLIENT);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    for change in 0..8 {
        let before = grid.as_character_lines();
        match change {
            0 => {
                screen.core.terminal_emulator_colors.borrow_mut().fg =
                    PaletteColor::Rgb((12, 34, 56))
            },
            1 => {
                screen.core.terminal_emulator_colors.borrow_mut().bg =
                    PaletteColor::Rgb((65, 43, 21))
            },
            2 => {
                screen
                    .core
                    .terminal_emulator_color_codes
                    .borrow_mut()
                    .insert(1, "rgb:00/ff/00".into());
            },
            3..=6 => {
                let osc = match change {
                    3 | 5 => "\x1b]4;1;rgb:ff/00/ff\x07",
                    4 => "\x1b]104;1\x07",
                    _ => "\x1b]104\x07",
                };
                screen
                    .get_active_tab_mut(CLIENT)
                    .unwrap()
                    .handle_pty_bytes(TerminalId::new(1), osc.as_bytes().to_vec())
                    .unwrap();
            },
            _ => {
                let mut config = test_screen_config();
                config.theme.text_unselected.background = PaletteColor::Rgb((90, 80, 70));
                screen
                    .reconfigure(config, Keybinds::default(), CLIENT)
                    .unwrap();
            },
        }
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let refreshed = grid.as_character_lines();
        assert_ne!(before[3][39..54], refreshed[3][39..54]);
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .set_force_render();
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(
            refreshed,
            grid.as_character_lines(),
            "cached colors match a full repaint"
        );
    }
}

#[test]
fn palette_backing_clears_exposed_notifications_outside_floating_panes() {
    use yinz_types::animation::Tween;
    for moved in [false, true] {
        let mut screen = floating_only_screen();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let now = std::time::Instant::now();
        screen.core.pinned_now = Some(now);
        screen.toggle_command_palette(CLIENT);
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let before = grid.as_character_lines()[3][60].clone();
        assert_eq!(before.character, ' ');

        let mut notification = crate::screen::Notification::new(
            NotificationId::new(0),
            "a toast over the empty tab background".into(),
            None,
            None,
            now,
        );
        notification.reveal = Tween::settled(1.0);
        screen.notices.notifications.push(notification);
        let surface = yinz_types::pane_size::Viewport {
            x: 0,
            y: 0,
            cols: SIZE.cols,
            rows: SIZE.rows,
        };
        let y = screen.notification_layout(surface, now, ClientId::new(1))[0].y;
        screen.notices.notifications[0].y_offset = Tween::settled(3.0 - y as f32);
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(grid.as_character_lines()[3][60].character, '─');

        if moved {
            screen.notices.notifications[0].y_offset = Tween::settled(9.0 - y as f32);
        } else {
            screen.notices.notifications.clear();
        }
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(grid.as_character_lines()[3][60], before, "moved: {moved}");
    }
}

#[test]
fn palette_backing_keeps_watcher_notifications_separate() {
    use yinz_types::animation::Tween;
    let mut screen = screen();
    let watcher = ClientId::new(2);
    screen.add_watcher_client(watcher).unwrap();
    screen.set_watcher_size(watcher, SIZE);
    screen.set_followed_client(CLIENT).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let now = std::time::Instant::now();
    screen.core.pinned_now = Some(now);
    let mut notification = crate::screen::Notification::new(
        NotificationId::new(0),
        "a toast visible to regular clients".into(),
        None,
        None,
        now,
    );
    notification.reveal = Tween::settled(1.0);
    screen.notices.notifications.push(notification);
    let surface = yinz_types::pane_size::Viewport {
        x: 0,
        y: 0,
        cols: SIZE.cols,
        rows: SIZE.rows,
    };
    let y = screen.notification_layout(surface, now, ClientId::new(1))[0].y;
    screen.notices.notifications[0].y_offset = Tween::settled(3.0 - y as f32);
    screen.toggle_command_palette(CLIENT);
    let mut grids = [
        grid_for_render_snapshot(SIZE),
        grid_for_render_snapshot(SIZE),
    ];
    let mut initial = None;
    for _ in 0..3 {
        palette_key(&mut screen, BareKey::Left);
        screen.render_to_clients().unwrap();
        for (instruction, _) in receiver.try_iter() {
            if let ServerInstruction::Render(Some(rendered)) = instruction {
                for (client, grid) in [CLIENT, watcher].into_iter().zip(&mut grids) {
                    if let Some(bytes) = rendered.get(&client) {
                        take_snapshot_and_cursor_coordinates(bytes, grid);
                    }
                }
            }
        }
        let cells = grids
            .each_ref()
            .map(|grid| grid.as_character_lines()[3][60].clone());
        assert_ne!(
            cells[0], cells[1],
            "only the regular client's backing contains the toast"
        );
        assert_eq!(*initial.get_or_insert(cells.clone()), cells);
    }
}

#[test]
#[ignore = "manual navigation timing and output-volume measurement"]
fn palette_navigation_measurement() {
    for size in [
        SIZE,
        Size {
            cols: 240,
            rows: 80,
        },
    ] {
        for query in ["", "pane"] {
            let mut screen = create_non_mirrored_screen(size);
            new_tab(&mut screen, 1, TabId::new(0));
            let receiver = screen_wired_to_server(&mut screen);
            let paint = (1..size.rows)
                .map(|row| format!("\x1b[{row};1H{}", "background ".repeat(size.cols / 11)))
                .collect::<String>();
            screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .handle_pty_bytes(TerminalId::new(1), paint.into_bytes())
                .unwrap();
            screen.toggle_command_palette(CLIENT);
            screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT);
            screen.render_to_clients().unwrap();
            receiver.try_iter().for_each(drop);
            let started = std::time::Instant::now();
            let mut bytes = 0;
            // Direct screen calls, with no background runner: exactly one frame per key.
            for index in 0..200 {
                palette_key(
                    &mut screen,
                    if index % 2 == 0 {
                        BareKey::Down
                    } else {
                        BareKey::Up
                    },
                );
                screen.render_to_clients().unwrap();
                for (instruction, _) in receiver.try_iter() {
                    if let ServerInstruction::Render(Some(rendered)) = instruction {
                        bytes += rendered.get(&CLIENT).map_or(0, String::len);
                    }
                }
            }
            eprintln!(
                "palette {}x{} query={query:?}: {:?}/move, {} bytes/move",
                size.cols,
                size.rows,
                started.elapsed() / 200,
                bytes / 200
            );
        }
    }
}

fn palette_key(screen: &mut Screen, key: BareKey) {
    assert!(screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(key)),
        &[],
        false,
        CLIENT
    ));
}

fn palette_search(screen: &mut Screen, query: &str) {
    screen.toggle_command_palette(CLIENT);
    assert!(screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT));
}

fn assert_palette_query(snapshot: &str, expected: &str) {
    let query = snapshot.lines().find_map(|line| {
        let (_, query) = line.split_once("> ")?;
        let (query, _) = query.split_once('│')?;
        Some(query.trim_end())
    });
    assert_eq!(query, Some(expected), "{snapshot}");
}

fn palette_actions_receiver(screen: &mut Screen) -> Receiver<(ScreenInstruction, ErrorContext)> {
    let (sender, receiver) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(sender));
    receiver
}

fn enqueued_palette_action(receiver: &Receiver<(ScreenInstruction, ErrorContext)>) -> Action {
    let (instruction, _) = receiver.try_recv().unwrap();
    match instruction {
        ScreenInstruction::ActivateCommandPaletteAction {
            pane_id,
            tab_id,
            action,
            client_id,
            ..
        } => {
            assert_eq!(pane_id, PaneId::Terminal(TerminalId::new(1)));
            assert_eq!(tab_id, TabId::new(0));
            assert_eq!(client_id, CLIENT);
            action
        },
        other => panic!("unexpected instruction: {other:?}"),
    }
}

#[test]
fn palette_builtin_actions_capture_origin_and_close_before_dispatch() {
    for (query, expected) in [
        (
            "Fullscreen",
            Action::ToggleFocusFullscreenByPaneId {
                pane_id: PaneId::Terminal(TerminalId::new(1)),
            },
        ),
        (
            "Float/embed",
            Action::TogglePaneEmbedOrFloatingByPaneId {
                pane_id: PaneId::Terminal(TerminalId::new(1)),
            },
        ),
        (
            "Show/hide",
            Action::ToggleFloatingPanesByTabId { id: TabId::new(0) },
        ),
        ("Move pane to new tab", Action::BreakPane),
        ("Move pane to previous tab", Action::BreakPaneLeft),
        ("Move pane to next tab", Action::BreakPaneRight),
        (
            "Move tab left",
            Action::MoveTabByTabId {
                id: TabId::new(0),
                direction: Direction::Left,
            },
        ),
        (
            "Move tab right",
            Action::MoveTabByTabId {
                id: TabId::new(0),
                direction: Direction::Right,
            },
        ),
        ("Detach", Action::Detach),
    ] {
        let mut screen = screen();
        let receiver = palette_actions_receiver(&mut screen);
        palette_search(&mut screen, query);
        palette_key(&mut screen, BareKey::Enter);
        assert!(!screen.palette.has_open_palettes());
        assert_eq!(enqueued_palette_action(&receiver), expected, "{query}");
    }
}

#[test]
fn palette_rejects_directional_splits_without_losing_input() {
    for target in ["floating", "overlay", "tiled-with-floating-visible"] {
        for (query, placement_steps) in [("Split right", 1), ("Split down", 2)] {
            for form in [false, true] {
                let mut screen = screen();
                let other = PaneId::Terminal(TerminalId::new(2));
                if target == "overlay" {
                    screen
                        .get_active_tab_mut(CLIENT)
                        .unwrap()
                        .new_overlay_pane(
                            other,
                            None,
                            None,
                            false,
                            true,
                            OverlayPlacement::dismissible(None),
                            None,
                            None,
                        )
                        .unwrap();
                    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(other));
                } else if target == "floating" {
                    screen = floating_only_screen();
                }
                let receiver = palette_actions_receiver(&mut screen);
                let renders = screen_wired_to_server(&mut screen);
                palette_search(&mut screen, if form { "New pane…" } else { query });
                if form {
                    palette_key(&mut screen, BareKey::Enter);
                    screen.command_palette_handles_input(&None, b"keep-name", false, CLIENT);
                    palette_key(&mut screen, BareKey::Enter);
                    screen.command_palette_handles_input(&None, b"/tmp", false, CLIENT);
                    palette_key(&mut screen, BareKey::Enter);
                    for _ in 0..placement_steps {
                        palette_key(&mut screen, BareKey::Right);
                    }
                    palette_key(&mut screen, BareKey::Enter);
                }
                if target == "tiled-with-floating-visible" {
                    screen
                        .get_active_tab_mut(CLIENT)
                        .unwrap()
                        .new_floating_pane(other, None, None, false, true, None, None)
                        .unwrap();
                }
                palette_key(&mut screen, BareKey::Enter);
                assert!(screen.palette.command_palette_is_open(CLIENT));
                assert!(receiver.try_recv().is_err(), "the palette says it");
                let mut grid = grid_for_render_snapshot(SIZE);
                let rendered = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
                assert!(
                    rendered.contains("splits require a tiled pane"),
                    "{rendered}"
                );
                if form {
                    for value in [
                        "keep-name",
                        "/tmp",
                        if placement_steps == 1 {
                            "Right"
                        } else {
                            "Down"
                        },
                    ] {
                        assert!(rendered.contains(value), "{rendered}");
                    }
                } else {
                    assert!(rendered.contains(&format!("> {query}")), "{rendered}");
                }
            }
        }
    }
}

#[test]
fn palette_rechecks_directional_splits_before_dispatch() {
    for query in ["Split right", "Split down"] {
        for change in ["floating-visible", "target-floating", "target-moved"] {
            let mut screen = screen();
            let receiver = palette_actions_receiver(&mut screen);
            palette_search(&mut screen, query);
            palette_key(&mut screen, BareKey::Enter);
            assert!(!screen.palette.has_open_palettes());
            let action = enqueued_palette_action(&receiver);
            let origin = PaneId::Terminal(TerminalId::new(1));
            let other = PaneId::Terminal(TerminalId::new(2));
            let tab = screen.get_active_tab_mut(CLIENT).unwrap();
            if change == "floating-visible" {
                tab.new_floating_pane(other, None, None, false, true, None, None)
                    .unwrap();
            } else {
                tab.horizontal_split(other, None, None, CLIENT, None, None)
                    .unwrap();
                if change == "target-floating" {
                    tab.toggle_pane_embed_or_floating_for_pane_id(origin, None)
                        .unwrap();
                    tab.hide_floating_panes();
                } else {
                    new_tab(&mut screen, 3, TabId::new(1));
                    screen
                        .move_command_palette_pane(
                            origin,
                            TabId::new(0),
                            Some(Direction::Right),
                            CLIENT,
                        )
                        .unwrap();
                }
            }
            if change == "target-moved" {
                assert!(
                    matches!(receiver.try_recv().unwrap().0, ScreenInstruction::Notify(message, ..) if message == "Completed: Move pane to next tab")
                );
            }
            let (sender, pty_receiver) = channels::unbounded();
            screen.core.bus.senders.to_pty = Some(SenderWithContext::new(sender));
            screen.dispatch_command_palette_action(
                origin,
                TabId::new(0),
                action,
                CLIENT,
                "Test action".into(),
            );
            assert!(matches!(
                receiver.try_recv().unwrap().0,
                ScreenInstruction::Notify(message, None, None, None)
                    if message == "Test action: Directional splits require a tiled pane with floating panes hidden."
            ));
            assert!(pty_receiver.try_recv().is_err());
        }
    }
}

#[test]
fn palette_dispatches_supported_pane_placements() {
    for floating_visible in [false, true] {
        for (query, placement_steps, direction, floating) in [
            ("Split right", None, Some(Direction::Right), false),
            ("Split down", None, Some(Direction::Down), false),
            ("New pane…", Some(1), Some(Direction::Right), false),
            ("New pane…", Some(2), Some(Direction::Down), false),
            ("New pane…", Some(0), None, false),
            ("New pane…", Some(3), None, true),
            ("New floating pane", None, None, true),
            ("New pane", None, None, floating_visible),
        ] {
            if floating_visible && direction.is_some() {
                continue;
            }
            let expected = if floating {
                NewPanePlacement::Floating(None)
            } else {
                NewPanePlacement::Tiled {
                    direction,
                    borderless: None,
                }
            };
            let mut screen = if floating_visible {
                floating_only_screen()
            } else {
                screen()
            };
            let origin = screen.get_active_pane_id(&CLIENT).unwrap();
            let receiver = palette_actions_receiver(&mut screen);
            palette_search(&mut screen, query);
            if let Some(placement_steps) = placement_steps {
                for _ in 0..3 {
                    palette_key(&mut screen, BareKey::Enter);
                }
                for _ in 0..placement_steps {
                    palette_key(&mut screen, BareKey::Right);
                }
                palette_key(&mut screen, BareKey::Enter);
            }
            palette_key(&mut screen, BareKey::Enter);
            assert!(!screen.palette.has_open_palettes());
            let ScreenInstruction::ActivateCommandPaletteAction {
                pane_id,
                tab_id,
                action,
                client_id,
                ..
            } = receiver.try_recv().unwrap().0
            else {
                panic!("expected palette activation");
            };
            assert_eq!(pane_id, origin);
            let (sender, pty_receiver) = channels::unbounded();
            screen.core.bus.senders.to_pty = Some(SenderWithContext::new(sender));
            screen.dispatch_command_palette_action(
                pane_id,
                tab_id,
                action,
                client_id,
                "Test action".into(),
            );
            let instruction = pty_receiver
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap()
                .0;
            match instruction {
                PtyInstruction::SpawnTerminal(_, _, placement, _, target, completion, _) => {
                    assert_eq!(placement, expected);
                    assert_eq!(target, ClientTabIndexOrPaneId::PaneId(origin));
                    drop(completion);
                },
                other => panic!("unexpected instruction: {other:?}"),
            }
        }
    }
}

#[test]
fn palette_forms_capture_creation_values() {
    let mut screen = screen();
    let receiver = palette_actions_receiver(&mut screen);
    palette_search(&mut screen, "New pane…");
    palette_key(&mut screen, BareKey::Enter);
    screen.command_palette_handles_input(&None, b"named", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    screen.command_palette_handles_input(&None, b"/tmp", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Right);
    palette_key(&mut screen, BareKey::Enter);
    assert!(receiver.try_recv().is_err(), "fields cannot submit");
    palette_key(&mut screen, BareKey::Enter);
    match enqueued_palette_action(&receiver) {
        Action::NewTiledPane {
            direction,
            command,
            pane_name,
            near_current_pane,
            ..
        } => {
            assert_eq!(direction, Some(Direction::Right));
            assert_eq!(pane_name.as_deref(), Some("named"));
            assert_eq!(
                command.unwrap().cwd.as_deref(),
                Some(std::path::Path::new("/tmp"))
            );
            assert!(near_current_pane);
        },
        other => panic!("unexpected creation action: {other:?}"),
    }
}

#[test]
fn palette_close_confirmation_defaults_to_cancel_and_keeps_original_pane() {
    let mut screen = screen();
    let receiver = palette_actions_receiver(&mut screen);
    palette_search(&mut screen, "Close pane…");
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    assert!(receiver.try_recv().is_err(), "Enter defaults to cancel");
    palette_key(&mut screen, BareKey::Enter);
    let other = PaneId::Terminal(TerminalId::new(2));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(other, None, None, CLIENT, None, None)
        .unwrap();
    palette_key(&mut screen, BareKey::Down);
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(
        enqueued_palette_action(&receiver),
        Action::CloseFocusByPaneId {
            pane_id: PaneId::Terminal(TerminalId::new(1))
        }
    );
}

#[test]
fn palette_never_retargets_a_vanished_origin_or_destination() {
    let mut screen = screen();
    let receiver = palette_actions_receiver(&mut screen);
    palette_search(&mut screen, "Close pane…");
    palette_key(&mut screen, BareKey::Enter);
    let other = PaneId::Terminal(TerminalId::new(2));
    let tab = screen.get_active_tab_mut(CLIENT).unwrap();
    tab.horizontal_split(other, None, None, CLIENT, None, None)
        .unwrap();
    tab.close_pane(PaneId::Terminal(TerminalId::new(1)), false, None);
    palette_key(&mut screen, BareKey::Down);
    palette_key(&mut screen, BareKey::Enter);
    let renders = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(
        frame.contains("Close pane: Target no longer exists"),
        "{frame}"
    );
    assert!(receiver.try_recv().is_err(), "the palette says it");
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(other));
    screen.dispatch_command_palette_action(
        PaneId::Terminal(TerminalId::new(1)),
        TabId::new(0),
        Action::BreakPane,
        CLIENT,
        "Test action".into(),
    );
    assert!(matches!(
        receiver.try_recv().unwrap().0,
        ScreenInstruction::Notify(..)
    ));
}

#[test]
fn palette_dispatch_does_not_wait_for_the_screen_thread() {
    let mut screen = screen();
    let receiver = palette_actions_receiver(&mut screen);
    screen.dispatch_command_palette_action(
        PaneId::Terminal(TerminalId::new(1)),
        TabId::new(0),
        Action::RenameTabById {
            id: TabId::new(0),
            name: "renamed".into(),
        },
        CLIENT,
        "Test action".into(),
    );
    // Receiving this instruction proves dispatch returned while its worker awaits completion.
    let (instruction, _) = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(
        matches!(
            instruction,
            ScreenInstruction::RenameTab {
                tab: TabTarget::Id(_),
                ..
            }
        ),
        "{instruction:?}"
    );
}

#[test]
fn palette_float_and_embed_reveal_and_focus_the_captured_pane() {
    let mut screen = screen();
    let origin = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(other, None, None, CLIENT, None, None)
        .unwrap();
    let receiver = palette_actions_receiver(&mut screen);
    for floating in [true, false] {
        screen
            .focus_pane_with_id(origin, false, false, CLIENT)
            .unwrap();
        palette_search(&mut screen, "Float/embed");
        palette_key(&mut screen, BareKey::Enter);
        let action = enqueued_palette_action(&receiver);
        // Focus changes after selection must not retarget the captured action.
        screen
            .focus_pane_with_id(other, false, false, CLIENT)
            .unwrap();
        assert!(!screen.core.tabs[&TabId::new(0)].are_floating_panes_visible());
        screen.dispatch_command_palette_action(
            origin,
            TabId::new(0),
            action,
            CLIENT,
            "Test action".into(),
        );
        let instruction = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .0;
        match instruction {
            ScreenInstruction::TogglePaneEmbedOrFloating {
                target: PaneTarget::Pane(pane_id),
                completion,
            } => {
                assert_eq!(pane_id, origin);
                screen
                    .tab_containing_pane_mut(pane_id)
                    .unwrap()
                    .toggle_pane_embed_or_floating_for_pane_id(pane_id, None)
                    .unwrap();
                // Dropping completion releases the real overlay-action worker.
                drop(completion);
            },
            other => panic!("unexpected instruction: {other:?}"),
        }
        let instruction = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap()
            .0;
        match instruction {
            ScreenInstruction::FocusPaneWithId(pane_id, float, in_place, client, completion) => {
                assert_eq!((pane_id, client), (origin, CLIENT));
                screen
                    .focus_pane_with_id(pane_id, float, in_place, client)
                    .unwrap();
                drop(completion);
            },
            other => panic!("unexpected instruction: {other:?}"),
        }
        assert!(
            matches!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0,
            ScreenInstruction::Notify(message, ..) if message == "Completed: Test action")
        );
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(origin));
        assert_eq!(
            screen.core.tabs[&TabId::new(0)].are_floating_panes_visible(),
            floating
        );
    }
}

#[test]
fn palette_moves_reveal_and_focus_tiled_and_floating_panes_in_both_directions() {
    for direction in [Direction::Left, Direction::Right] {
        for floating in [false, true] {
            let mut screen = screen();
            let origin = PaneId::Terminal(TerminalId::new(1));
            let other = PaneId::Terminal(TerminalId::new(2));
            let tab = screen.get_active_tab_mut(CLIENT).unwrap();
            tab.horizontal_split(other, None, None, CLIENT, None, None)
                .unwrap();
            if floating {
                tab.toggle_pane_embed_or_floating_for_pane_id(origin, None)
                    .unwrap();
            }
            new_tab(&mut screen, 3, TabId::new(1));
            new_tab(&mut screen, 4, TabId::new(2));
            let destination = if direction == Direction::Left {
                TabId::new(2)
            } else {
                TabId::new(1)
            };
            let previous = PaneId::Terminal(TerminalId::new(if floating {
                5
            } else if direction == Direction::Left {
                4
            } else {
                3
            }));
            if floating {
                // Focus is remembered separately for tiled and floating panes.
                let tab = screen.core.tabs.get_mut(&destination).unwrap();
                tab.new_floating_pane(previous, None, None, false, true, None, None)
                    .unwrap();
                tab.hide_floating_panes();
            }
            let (sender, receiver) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            screen.core.cli_event_subscribers_present = true;
            screen
                .move_command_palette_pane(origin, TabId::new(0), Some(direction), CLIENT)
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], destination);
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(origin));
            assert_eq!(
                screen.core.tabs[&destination].are_floating_panes_visible(),
                floating
            );
            let published = receiver
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    PluginInstruction::Update(events) => Some(events),
                    _ => None,
                })
                .flatten()
                .filter_map(|(_, _, event)| match event {
                    Event::PaneUpdate(manifest) => Some(manifest),
                    _ => None,
                })
                .last()
                .expect("move publishes pane state");
            let cached = &screen.core.peer_sessions_cache[&screen.core.session_name].panes;
            for manifest in [&published, cached] {
                let panes = &manifest.panes[&screen.core.tabs[&destination].position()];
                assert!(
                    panes
                        .iter()
                        .find(|pane| pane.id == origin)
                        .unwrap()
                        .focus
                        .is_focused
                );
                assert!(
                    !panes
                        .iter()
                        .find(|pane| pane.id == previous)
                        .unwrap()
                        .focus
                        .is_focused
                );
            }
        }
    }
}

#[test]
fn palette_moves_sync_scroll_mode_to_the_moved_pane() {
    for moved_is_scrolled in [false, true] {
        let mut screen = screen();
        let origin = PaneId::Terminal(TerminalId::new(1));
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .horizontal_split(
                PaneId::Terminal(TerminalId::new(2)),
                None,
                None,
                CLIENT,
                None,
                None,
            )
            .unwrap();
        new_tab(&mut screen, 3, TabId::new(1));
        let scrolled = if moved_is_scrolled {
            origin
        } else {
            PaneId::Terminal(TerminalId::new(3))
        };
        let pane = screen
            .tab_containing_pane_mut(scrolled)
            .unwrap()
            .get_pane_with_id_mut(scrolled)
            .unwrap();
        pane.terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"scrollback\r\n".repeat(100));
        pane.terminal_mut().unwrap().scroll_up(5);
        let (before, after) = if moved_is_scrolled {
            (InputMode::Normal, InputMode::Scroll)
        } else {
            (InputMode::Scroll, InputMode::Normal)
        };
        screen.change_mode(before, None, CLIENT).unwrap();
        let receiver = screen_wired_to_server(&mut screen);
        screen
            .move_command_palette_pane(origin, TabId::new(0), Some(Direction::Right), CLIENT)
            .unwrap();
        assert_eq!(screen.active_pane_is_scrolled(CLIENT), moved_is_scrolled);
        // The server owns the input mode used for keybindings; check the final request to it.
        let mode = receiver
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::ChangeMode(client, mode, _) if client == CLIENT => Some(mode),
                _ => None,
            })
            .last();
        assert_eq!(mode, Some(after));
    }
}

#[test]
fn palette_refused_move_keeps_destination_focus() {
    let mut screen = screen();
    let origin = PaneId::Terminal(TerminalId::new(1));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(
            PaneId::Terminal(TerminalId::new(2)),
            None,
            None,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    new_tab(&mut screen, 3, TabId::new(1));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .resize_whole_tab(Size { cols: 4, rows: 2 })
        .unwrap();
    screen
        .move_command_palette_pane(origin, TabId::new(0), Some(Direction::Right), CLIENT)
        .unwrap();
    assert!(screen.core.tabs[&TabId::new(0)].has_pane_with_pid(&origin));
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    assert_eq!(
        screen.get_active_pane_id(&CLIENT),
        Some(PaneId::Terminal(TerminalId::new(3)))
    );
}

#[test]
fn palette_moves_only_the_captured_pane_and_never_a_replacement() {
    let mut screen = screen();
    let origin = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(other, None, None, CLIENT, None, None)
        .unwrap();
    new_tab(&mut screen, 3, TabId::new(1));
    screen
        .move_command_palette_pane(origin, TabId::new(0), Some(Direction::Right), CLIENT)
        .unwrap();
    assert!(screen.core.tabs[&TabId::new(1)].has_pane_with_pid(&origin));
    assert!(screen.core.tabs[&TabId::new(0)].has_pane_with_pid(&other));
    // The same stale origin-tab pair cannot move the other pane that remains there.
    assert!(screen
        .move_command_palette_pane(origin, TabId::new(0), None, CLIENT)
        .is_err());
    assert_eq!(screen.core.tabs.len(), 2);
    assert!(screen.core.tabs[&TabId::new(0)].has_pane_with_pid(&other));
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(origin));
}

#[test]
fn palette_releases_its_input_lock_on_every_dismissal_path() {
    for dismissal in ["toggle", "escape", "click", "action", "tab", "disconnect"] {
        let mut screen = screen();
        let receiver = screen_wired_to_server(&mut screen);
        screen.toggle_command_palette(CLIENT);
        match dismissal {
            "toggle" => screen.toggle_command_palette(CLIENT),
            "escape" => {
                screen.command_palette_handles_input(
                    &Some(KeyWithModifier::new(BareKey::Esc)),
                    &[],
                    false,
                    CLIENT,
                );
            },
            "click" => {
                screen.command_palette_handles_mouse(
                    &MouseEvent::new_left_press_event(Position::new(0, 0)),
                    CLIENT,
                );
            },
            "action" => {
                screen.command_palette_handles_input(&None, b"Fullscreen", false, CLIENT);
                screen.command_palette_handles_input(
                    &Some(KeyWithModifier::new(BareKey::Enter)),
                    &[],
                    false,
                    CLIENT,
                );
            },
            "tab" => {
                new_tab(&mut screen, 2, TabId::new(1));
                screen.render().unwrap();
            },
            "disconnect" => screen.remove_client(CLIENT).unwrap(),
            _ => unreachable!(),
        }
        assert!(!screen.palette.has_open_palettes(), "{dismissal}");
        let lifecycle: Vec<_> = receiver
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::SetCommandPaletteOpen(client, open) => Some((client, open)),
                _ => None,
            })
            .collect();
        assert_eq!(
            lifecycle,
            vec![(CLIENT, true), (CLIENT, false)],
            "{dismissal}"
        );
        assert!(!screen.close_command_palette(CLIENT));
        assert!(receiver.try_recv().is_err());
    }
}

#[test]
fn palette_keeps_screen_mode_locked_only_for_its_client() {
    let mut screen = screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.toggle_command_palette(CLIENT);
    for mode in [InputMode::Normal, InputMode::Pane, InputMode::Scroll] {
        screen.change_mode(mode, None, CLIENT).unwrap();
        assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Locked);
        screen.change_mode_for_all_clients(mode).unwrap();
        assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Locked);
        assert_eq!(screen.core.mode_info[&other].mode, mode);
    }
    screen.close_command_palette(CLIENT);
    screen.change_mode(InputMode::Normal, None, CLIENT).unwrap();
    assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Normal);
}

#[test]
fn palette_default_shortcuts_prefer_regular_modes() {
    let mut screen = screen();
    screen.core.default_mode_info.keybinds = Config::from_default_assets()
        .unwrap()
        .keybinds
        .to_keybinds_vec();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    for (query, hint) in [
        ("Fullscreen", "Ctrl p → f"),
        ("New pane", "Alt n"),
        ("New tab", "Ctrl t → n"),
        ("Split right", "Ctrl p → r"),
        ("Split down", "Ctrl p → d"),
    ] {
        screen.toggle_command_palette(CLIENT);
        screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT);
        let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(rendered.contains(hint), "{query}: {rendered}");
        assert!(!rendered.contains("Ctrl g →"), "{query}: {rendered}");
        screen.close_command_palette(CLIENT);
    }
}

#[test]
fn palette_shows_client_shortcuts_and_refreshes_reconfigured_bindings() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    screen.change_mode(InputMode::Locked, None, CLIENT).unwrap();
    let mode_info = screen.core.mode_info.get_mut(&CLIENT).unwrap();
    mode_info.keybinds = vec![
        (
            InputMode::Normal,
            vec![(
                KeyWithModifier::new(BareKey::Char('g')).with_ctrl_modifier(),
                vec![Action::SwitchToMode {
                    input_mode: InputMode::Pane,
                }],
            )],
        ),
        (
            InputMode::Pane,
            vec![(
                KeyWithModifier::new(BareKey::Char('f')),
                vec![
                    Action::ToggleFocusFullscreen,
                    Action::SwitchToMode {
                        input_mode: InputMode::Locked,
                    },
                ],
            )],
        ),
    ];
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"Fullscreen", false, CLIENT);
    let mut grid = grid_for_render_snapshot(SIZE);
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("Ctrl g → f"), "{rendered}");
    screen.core.mode_info.get_mut(&CLIENT).unwrap().keybinds = vec![(
        InputMode::Normal,
        vec![(
            KeyWithModifier::new(BareKey::Char('z')).with_alt_modifier(),
            vec![Action::ToggleFocusFullscreen],
        )],
    )];
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("Alt z"), "{rendered}");
    assert!(!rendered.contains("Ctrl g → f"), "{rendered}");
    let (background_sender, background_receiver) = channels::unbounded();
    screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(background_sender));
    screen
        .reconfigure(test_screen_config(), Keybinds::default(), CLIENT)
        .unwrap();
    assert!(background_receiver
        .try_iter()
        .any(|(job, _)| matches!(job, BackgroundJob::RenderToClients)));
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("> Fullscreen"), "{rendered}");
    assert!(!rendered.contains("Alt z"), "{rendered}");
}

#[test]
fn palette_skips_shortcut_searches_for_entries_without_actions() {
    let mut screen = screen();
    screen.core.default_mode_info.keybinds = Config::from_default_assets()
        .unwrap()
        .keybinds
        .to_keybinds_vec();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.toggle_command_palette(CLIENT);
    let lookups = screen.palette.palettes()[&CLIENT].shortcut_lookups;

    screen
        .core
        .themes
        .insert("test-theme".into(), screen.core.style.colors);
    screen.core.projects.insert("test-project".into());
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(screen.palette.palettes()[&CLIENT].shortcut_lookups, lookups);

    screen.command_palette_handles_input(&None, b"Change theme", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("test-theme"), "{rendered}");
    screen.close_command_palette(CLIENT);
    screen.toggle_command_palette(CLIENT);
    assert_eq!(screen.palette.palettes()[&CLIENT].shortcut_lookups, lookups);
}

#[test]
fn palette_shortcut_caches_use_independent_client_bindings() {
    let mut screen = screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    for (client, letter) in [(CLIENT, 'x'), (other, 'y')] {
        screen.change_mode(InputMode::Locked, None, client).unwrap();
        screen.core.mode_info.get_mut(&client).unwrap().keybinds = vec![(
            InputMode::Normal,
            vec![(
                KeyWithModifier::new(BareKey::Char(letter)).with_alt_modifier(),
                vec![Action::ToggleFocusFullscreen],
            )],
        )];
        screen.toggle_command_palette(client);
        screen.command_palette_handles_input(&None, b"Fullscreen", false, client);
    }
    for (client, hint) in [(CLIENT, "Alt x"), (other, "Alt y")] {
        let rendered = render_frame_into(&mut screen, &receiver, client, &mut grid);
        assert!(rendered.contains(hint), "{rendered}");
    }
    let other_lookups = screen.palette.palettes()[&other].shortcut_lookups;
    screen
        .core
        .mode_info
        .get_mut(&CLIENT)
        .unwrap()
        .keybinds
        .clear();
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!rendered.contains("Alt x"), "{rendered}");
    let rendered = render_frame_into(&mut screen, &receiver, other, &mut grid);
    assert!(rendered.contains("Alt y"), "{rendered}");
    assert_eq!(
        screen.palette.palettes()[&other].shortcut_lookups,
        other_lookups
    );
}

#[test]
fn palette_new_pane_keeps_default_shortcut_when_floating_panes_are_visible() {
    let mut screen = screen();
    screen.core.default_mode_info.keybinds = Config::from_default_assets()
        .unwrap()
        .keybinds
        .to_keybinds_vec();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"New pane", false, CLIENT);
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("Alt n"), "{rendered}");
    assert!(!rendered.contains("Ctrl g →"), "{rendered}");
    let lookups = screen.palette.palettes()[&CLIENT].shortcut_lookups;
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .new_floating_pane(
            PaneId::Terminal(TerminalId::new(2)),
            None,
            None,
            false,
            true,
            None,
            None,
        )
        .unwrap();
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("Alt n"), "{rendered}");
    assert!(!rendered.contains("Ctrl g →"), "{rendered}");
    assert_eq!(
        screen.palette.palettes()[&CLIENT].shortcut_lookups,
        lookups + 2,
        "new-pane original and floating target changed"
    );
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .hide_floating_panes();
    screen.close_command_palette(CLIENT);
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"New floating pane", false, CLIENT);
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!rendered.contains("Alt n"), "{rendered}");
}

#[test]
fn palette_session_scan_refreshes_current_age_without_replacing_local_metadata() {
    use std::time::Duration;
    let mut screen = screen();
    let name = screen.core.session_name.clone();
    let current = screen.core.peer_sessions_cache.get_mut(&name).unwrap();
    current.creation_time = Duration::from_secs(10);
    current.connected_clients = 7;
    let mut scanned = current.clone();
    scanned.creation_time = Duration::from_secs(70);
    scanned.connected_clients = 99;
    screen
        .update_session_infos(
            [(name.clone(), scanned)].into_iter().collect(),
            Default::default(),
        )
        .unwrap();
    let current = &screen.core.peer_sessions_cache[&name];
    assert_eq!(current.creation_time, Duration::from_secs(70));
    assert_eq!(current.connected_clients, 7);
}

#[test]
fn project_context_tracks_focus_membership_and_client_lifetime() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let pane = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(other, None, None, CLIENT, None, None)
        .unwrap();
    screen.core.projects = ["alpha", "beta", "gamma"].map(String::from).into();
    screen.core.pane_projects = [(pane, "beta".into()), (other, "gamma".into())].into();
    screen
        .focus_pane_with_id(pane, false, false, CLIENT)
        .unwrap();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("beta")
    );
    palette_search(&mut screen, "Switch current project");
    palette_key(&mut screen, BareKey::Enter);
    screen.command_palette_handles_input(&None, b"alpha", false, CLIENT);
    palette_key(&mut screen, BareKey::Esc);
    assert_palette_query(
        &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        "Switch current project",
    );
    palette_key(&mut screen, BareKey::Enter);
    screen.command_palette_handles_input(&None, b"alpha", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    assert_palette_query(
        &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        "",
    );
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("alpha")
    );
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("alpha")
    );
    let second = ClientId::new(2);
    screen.add_client(second).unwrap();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&second].current.as_deref(),
        Some("beta")
    );
    screen.close_command_palette(CLIENT);
    screen
        .focus_pane_with_id(other, false, false, CLIENT)
        .unwrap();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("gamma")
    );
    screen.core.pane_projects.insert(other, "beta".into());
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("beta")
    );
    screen.core.pane_projects.clear();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("beta")
    );
    screen.core.projects.remove("beta");
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("alpha")
    );
    screen.core.projects.clear();
    screen.reconcile_project_contexts();
    assert_eq!(screen.palette.client_projects()[&CLIENT].current, None);
    screen.remove_client(second).unwrap();
    assert!(!screen.palette.client_projects().contains_key(&second));
}

#[test]
fn vanished_project_selection_stays_open_with_an_error() {
    let mut screen = screen();
    screen.core.projects.insert("gone".into());
    palette_search(&mut screen, "Switch current project");
    palette_key(&mut screen, BareKey::Enter);
    screen.command_palette_handles_input(&None, b"gone", false, CLIENT);
    screen.core.projects.clear();
    palette_key(&mut screen, BareKey::Enter);
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_palette_query(&rendered, "gone");
    assert!(rendered.contains("Project no longer exists"), "{rendered}");
    palette_key(&mut screen, BareKey::Esc);
    assert_palette_query(
        &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        "Switch current project",
    );
}

#[test]
fn remembered_project_survives_empty_startup_and_explicit_switching() {
    use crate::last_project::LastProject;
    let dir = tempfile::tempdir().unwrap();
    LastProject::load(dir.path().into()).remember("beta");
    let mut first = screen();
    first.core.last_project = LastProject::load(dir.path().into());
    first.reconcile_project_contexts();
    assert_eq!(first.palette.client_projects()[&CLIENT].current, None);
    assert_eq!(LastProject::load(dir.path().into()).name().unwrap(), "beta");
    first.core.projects = ["alpha", "beta"].map(String::from).into();
    first.reconcile_project_contexts();
    assert_eq!(
        first.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("beta")
    );
    palette_search(&mut first, "Switch current project");
    palette_key(&mut first, BareKey::Enter);
    palette_key(&mut first, BareKey::Enter);
    assert_eq!(first.core.last_project.name().unwrap(), "alpha");
    let projects = first.core.projects.clone();
    drop(first);

    let mut restarted = screen();
    restarted.core.last_project = LastProject::load(dir.path().into());
    restarted.core.projects = projects.clone();
    restarted.reconcile_project_contexts();
    assert_eq!(
        restarted.palette.client_projects()[&CLIENT]
            .current
            .as_deref(),
        Some("alpha")
    );
    LastProject::load(dir.path().into()).remember("beta");
    palette_search(&mut restarted, "Switch current project");
    palette_key(&mut restarted, BareKey::Enter);
    palette_key(&mut restarted, BareKey::Enter);
    assert_eq!(restarted.core.last_project.name().unwrap(), "alpha");
    drop(restarted);
    assert_eq!(
        LastProject::load(dir.path().into()).name().unwrap(),
        "alpha"
    );

    let mut known_folder = screen();
    known_folder.core.last_project = LastProject::load(dir.path().into());
    known_folder.core.projects = projects;
    known_folder
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "beta".into());
    known_folder.reconcile_project_contexts();
    assert_eq!(
        known_folder.palette.client_projects()[&CLIENT]
            .current
            .as_deref(),
        Some("beta")
    );
    drop(known_folder);
    assert_eq!(LastProject::load(dir.path().into()).name().unwrap(), "beta");
}

#[test]
fn remembered_project_yields_to_focus_and_late_discovery_without_repeated_writes() {
    use crate::last_project::LastProject;
    let dir = tempfile::tempdir().unwrap();
    LastProject::load(dir.path().into()).remember("beta");
    let mut screen = screen();
    screen.core.last_project = LastProject::load(dir.path().into());
    screen.core.projects = ["alpha", "beta", "gamma"].map(String::from).into();
    let pane = PaneId::Terminal(TerminalId::new(1));
    let other = PaneId::Terminal(TerminalId::new(2));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(other, None, None, CLIENT, None, None)
        .unwrap();
    screen
        .focus_pane_with_id(pane, false, false, CLIENT)
        .unwrap();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("beta")
    );
    screen.core.pane_projects = [(pane, "gamma".into()), (other, "alpha".into())].into();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("gamma")
    );
    assert_eq!(screen.core.last_project.name().unwrap(), "gamma");

    let second = ClientId::new(2);
    screen.add_client(second).unwrap();
    screen.reconcile_project_contexts();
    screen
        .focus_pane_with_id(other, false, false, CLIENT)
        .unwrap();
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("alpha")
    );
    assert_eq!(
        screen.palette.client_projects()[&second].current.as_deref(),
        Some("gamma")
    );
    assert_eq!(screen.core.last_project.name().unwrap(), "alpha");
    drop(std::mem::take(&mut screen.core.last_project));
    screen.core.last_project = LastProject::load(dir.path().into());
    assert_eq!(
        LastProject::load(dir.path().into()).name().unwrap(),
        "alpha"
    );

    // A different session's choice must survive unchanged clients reconciling again.
    LastProject::load(dir.path().into()).remember("beta");
    screen.reconcile_project_contexts();
    assert_eq!(LastProject::load(dir.path().into()).name().unwrap(), "beta");
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("alpha")
    );
    assert_eq!(
        screen.palette.client_projects()[&second].current.as_deref(),
        Some("gamma")
    );
}

#[test]
fn remembered_project_fallbacks_do_not_replace_the_saved_preference() {
    use crate::last_project::LastProject;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("last-project.json");
    for contents in [None, Some("malformed"), Some("\"deleted\"")] {
        if let Some(contents) = contents {
            std::fs::write(&path, contents).unwrap();
        }
        let mut screen = screen();
        screen.core.last_project = LastProject::load(dir.path().into());
        screen.core.projects = ["alpha", "beta"].map(String::from).into();
        screen.reconcile_project_contexts();
        assert_eq!(
            screen.palette.client_projects()[&CLIENT].current.as_deref(),
            Some("alpha")
        );
        screen.reconcile_project_contexts();
        assert_eq!(std::fs::read_to_string(&path).ok().as_deref(), contents);
    }
    LastProject::load(dir.path().into()).remember("beta");
    let mut screen = screen();
    screen.core.last_project = LastProject::load(dir.path().into());
    screen.core.projects = ["alpha", "beta"].map(String::from).into();
    screen.reconcile_project_contexts();
    screen.core.projects.remove("beta");
    screen.reconcile_project_contexts();
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("alpha")
    );
    assert_eq!(LastProject::load(dir.path().into()).name().unwrap(), "beta");
}

#[test]
fn global_opacity_reloads_open_palettes_and_applies_when_reopened() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let paint = (1..=SIZE.rows)
        .map(|row| format!("\x1b[{row};1H{}", "w".repeat(SIZE.cols)))
        .collect::<String>();
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .handle_pty_bytes(
            TerminalId::new(1),
            format!("\x1b[?7l\x1b[38;2;200;100;0m{paint}").into_bytes(),
        )
        .unwrap();
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    screen.toggle_command_palette(CLIENT);
    let mut tinted = None;
    let mut control = None;
    for (index, opacity) in [85, 100, 85, 0, 85].into_iter().enumerate() {
        let mut config = test_screen_config();
        config.background_opacity = opacity;
        screen
            .reconfigure(config, Keybinds::default(), CLIENT)
            .unwrap();
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Do · Project:"), "{frame}");
        let cells = grid.as_character_lines();
        assert_eq!(*control.get_or_insert(cells[5][11].clone()), cells[5][11]);
        // Sample blank palette space, away from the input, choices and border.
        let (x, y) = (60, 3);
        let cell = cells[y][x].clone();
        assert_eq!(cell.character, 'w');
        if opacity == 100 {
            // The compositor hides backing glyphs by blending foreground and background to the same tint.
            assert_eq!(cell.styles.foreground, cell.styles.background);
        }
        if opacity == 85 {
            assert_eq!(*tinted.get_or_insert(cell.clone()), cell);
        } else if opacity == 0 {
            assert_ne!(
                tinted.as_ref().unwrap().styles.foreground,
                cell.styles.foreground
            );
        }
        screen.close_command_palette(CLIENT);
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        // Tabs created after a reload inherit it too.
        let terminal = u32::try_from(index + 3).unwrap();
        new_tab(&mut screen, terminal, TabId::new(index + 1));
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(terminal),
                format!("\x1b[?7l\x1b[38;2;200;100;0m{paint}").into_bytes(),
            )
            .unwrap();
        // A plugin's percentage opts in; a newly created overlay uses the same global tint.
        let overlay = PaneId::Terminal(TerminalId::new(2));
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .new_pane(
                overlay,
                None,
                None,
                false,
                true,
                yinz_types::data::NewPanePlacement::Overlay(yinz_types::data::OverlayPlacement {
                    background_opacity: Some(1),
                    coordinates: Some(yinz_types::geometry::FloatingPaneCoordinates {
                        x: Some(yinz_types::geometry::PercentOrFixed::Fixed(8)),
                        y: Some(yinz_types::geometry::PercentOrFixed::Fixed(3)),
                        width: Some(yinz_types::geometry::PercentOrFixed::Fixed(64)),
                        height: Some(yinz_types::geometry::PercentOrFixed::Fixed(11)),
                        borderless: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                Some(CLIENT),
                None,
            )
            .unwrap();
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let overlay_cell = grid.as_character_lines()[y][x].clone();
        assert_eq!(
            overlay_cell.character,
            if opacity == 100 { ' ' } else { 'w' }
        );
        if opacity < 100 {
            assert_eq!(overlay_cell.styles.foreground, cell.styles.foreground);
            assert_eq!(overlay_cell.styles.background, cell.styles.background);
        }
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .close_pane(overlay, false, None);
        screen.toggle_command_palette(CLIENT);
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(grid.as_character_lines()[y][x], cell);
    }
}

#[test]
fn plugin_palette_rejects_obsolete_work_and_scopes_close_to_its_opening() {
    for static_actions in [false, true] {
        plugin_palette_rejects_obsolete_work_and_scopes_close_to_its_opening_with_source(
            static_actions,
        );
    }
}

fn plugin_palette_rejects_obsolete_work_and_scopes_close_to_its_opening_with_source(
    static_actions: bool,
) {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use yinz_bus::command_palette::{Delivery, Instruction, Owner};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::command_palette::{Action, Command, Message, Reply};
    use yinz_types::internal_ids::PluginId;

    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (sender, requests) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let owner = Owner {
        plugin_id: PluginId::new(50),
        generation: 9,
        client_id: Some(CLIENT),
    };
    let unavailable = Arc::new(AtomicBool::new(false));
    let command = |command| Instruction::Command {
        owner: owner.clone(),
        client: CLIENT,
        unavailable: unavailable.clone(),
        command,
    };
    screen.plugin_palette_instruction(command(Command::Register {
        static_actions,
        id: "remote".into(),
        title: "Remote".into(),
        registration: "1".into(),
    }));
    screen.toggle_command_palette(CLIENT);
    let next = || {
        requests
            .try_iter()
            .find_map(|(request, _)| match request {
                PluginInstruction::PluginPalette(
                    delivery @ Delivery {
                        message: Message::Discover { .. } | Message::Execute { .. },
                        ..
                    },
                ) => Some(delivery),
                _ => None,
            })
            .expect("private request")
    };
    let first = next();
    let Message::Discover {
        scope: first_scope,
        context,
        ..
    } = &first.message
    else {
        panic!()
    };
    assert_eq!(context.client_id, CLIENT.get());
    // Repainting never requests discovery again.
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!requests.try_iter().any(|(request, _)| matches!(
        request,
        PluginInstruction::PluginPalette(Delivery {
            message: Message::Discover { .. },
            ..
        })
    )));
    screen.command_palette_handles_input(&None, b"remote-query", false, CLIENT);
    assert!(!first.active.unwrap().load(Ordering::Acquire));
    let reply = |scope, label: &str| {
        command(Command::Reply {
            scope,
            result: Ok(Reply::Actions {
                actions: vec![Action {
                    aliases: vec!["remote-queryxpaste".into()],
                    id: "action".into(),
                    label: label.into(),
                    description: String::new(),
                    handle: "handle".into(),
                    cells: None,
                    status: false,
                    resolves: None,
                }],
            }),
        })
    };
    assert!(!screen.plugin_palette_instruction(reply(first_scope.clone(), "Obsolete")));
    let releases: Vec<_> = requests
        .try_iter()
        .filter_map(|(request, _)| match request {
            PluginInstruction::PluginPalette(Delivery {
                message: Message::Release { handles },
                ..
            }) => Some(handles),
            _ => None,
        })
        .collect();
    assert_eq!(releases, vec![vec!["handle".to_owned()]]);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!snapshot.contains("Obsolete"));
    // Drive the debounce deterministically, without sleeping.
    screen.plugin_palette_instruction(Instruction::Discover {
        client: CLIENT,
        opening: first_scope.opening,
        revision: first_scope.revision + 1,
    });
    let Message::Discover { scope, .. } = next().message else {
        panic!()
    };
    assert!(screen.plugin_palette_instruction(reply(scope, "Semantic result")));
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("Semantic result"), "{snapshot}");
    // Typing and paste preserve the semantic action while replacement is debounced.
    palette_key(&mut screen, BareKey::Char('x'));
    screen.command_palette_handles_input(&None, b"paste", false, CLIENT);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("Semantic result"), "{snapshot}");
    assert!(snapshot.contains("Searching…"), "{snapshot}");
    assert!(!snapshot.contains("Loading"), "{snapshot}");
    assert!(!requests.try_iter().any(|(request, _)| matches!(
        request,
        PluginInstruction::PluginPalette(Delivery {
            message: Message::Release { .. },
            ..
        })
    )));
    assert!(
        screen.plugin_palette_instruction(command(Command::Register {
            static_actions,
            id: "unrelated".into(),
            title: "Unrelated".into(),
            registration: "3".into(),
        }))
    );
    for (request, _) in requests.try_iter() {
        assert!(!matches!(
            request,
            PluginInstruction::PluginPalette(Delivery {
                message: Message::Release { .. },
                ..
            })
        ));
    }
    let native_actions = palette_actions_receiver(&mut screen);
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Enter)),
        &[],
        false,
        CLIENT,
    );
    let execution = next();
    let Message::Execute { scope, handle, .. } = execution.message else {
        panic!()
    };
    assert_eq!(handle, "handle");
    assert!(native_actions.try_recv().is_err());
    // Loading an unrelated provider must not cancel an action already running.
    screen.plugin_palette_instruction(command(Command::Register {
        static_actions,
        id: "other".into(),
        title: "Other".into(),
        registration: "2".into(),
    }));
    let executing = execution.active.unwrap();
    assert!(executing.load(Ordering::Acquire));
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Enter)),
        &[],
        false,
        CLIENT,
    );
    assert!(!requests.try_iter().any(|(request, _)| matches!(
        request,
        PluginInstruction::PluginPalette(Delivery {
            message: Message::Execute { .. },
            ..
        })
    )));
    screen.plugin_palette_instruction(command(Command::Close {
        scope: scope.clone(),
    }));
    assert!(!screen.palette.command_palette_is_open(CLIENT));
    // Only the user cancels a request. This one still has its final reply to send.
    assert!(executing.load(Ordering::Acquire));
    screen.toggle_command_palette(CLIENT);
    screen.plugin_palette_instruction(command(Command::Close {
        scope: scope.clone(),
    }));
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::Close),
    }));
    assert!(screen.palette.command_palette_is_open(CLIENT));
    screen.plugin_palette_instruction(Instruction::Dispose {
        plugin_id: owner.plugin_id,
        generation: owner.generation,
    });
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!snapshot.contains("Remote"));
}

#[test]
fn plugin_palette_sections_sort_by_title_then_owner_and_timeout_independently() {
    for static_actions in [false, true] {
        plugin_palette_sections_sort_by_title_then_owner_and_timeout_independently_with_source(
            static_actions,
        );
    }
}

fn plugin_palette_sections_sort_by_title_then_owner_and_timeout_independently_with_source(
    static_actions: bool,
) {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::command_palette::{Action, Command, Message, Reply};
    use yinz_types::internal_ids::PluginId;
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (sender, requests) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let command = |owner, command| Instruction::Command {
        owner,
        client: CLIENT,
        unavailable: Arc::new(AtomicBool::new(false)),
        command,
    };
    for (id, title) in [(3, "Z provider"), (2, "A provider"), (1, "A provider")] {
        screen.plugin_palette_instruction(command(
            Owner {
                plugin_id: PluginId::new(id),
                generation: u64::from(id),
                client_id: None,
            },
            Command::Register {
                static_actions,
                id: "same-id".into(),
                title: title.into(),
                registration: "1".into(),
            },
        ));
    }
    screen.toggle_command_palette(CLIENT);
    let request = requests
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginPalette(delivery) => Some(delivery),
            _ => None,
        })
        .unwrap();
    let Message::Discover { scope, .. } = request.message else {
        panic!()
    };
    screen.command_palette_handles_input(&None, b"zz-no-native", false, CLIENT);
    screen.plugin_palette_instruction(Instruction::Discover {
        client: CLIENT,
        opening: scope.opening,
        revision: scope.revision + 1,
    });
    let mut deliveries: Vec<_> = requests.try_iter().filter_map(|(instruction, _)| match instruction {
        PluginInstruction::PluginPalette(delivery) if matches!(&delivery.message, Message::Discover { scope: current, .. } if current.revision == scope.revision + 1) => Some(delivery), _ => None,
    }).collect();
    deliveries.reverse();
    for delivery in deliveries {
        let Message::Discover { scope, .. } = delivery.message else {
            panic!()
        };
        let id = delivery.owner.plugin_id.get();
        if id == 3 {
            screen.plugin_palette_instruction(Instruction::Timeout {
                owner: delivery.owner,
                client: CLIENT,
                scope,
            });
            assert!(!delivery.active.unwrap().load(Ordering::Acquire));
        } else {
            screen.plugin_palette_instruction(command(
                delivery.owner,
                Command::Reply {
                    scope,
                    result: Ok(Reply::Actions {
                        actions: vec![Action {
                            aliases: vec!["zz-no-native".into()],
                            id: "same-action-id".into(),
                            label: format!("Result {id}"),
                            description: String::new(),
                            handle: "1".into(),
                            cells: None,
                            status: false,
                            resolves: None,
                        }],
                    }),
                },
            ));
        }
    }
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.find("Result 1").unwrap() < snapshot.find("Result 2").unwrap(),
        "{snapshot}"
    );
    assert!(
        snapshot.contains("timed out after 10 seconds"),
        "{snapshot}"
    );
    screen.command_palette_handles_input(&None, b"x", false, CLIENT);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    // Static rows are filtered here, so none are left while the plugins answer.
    let searching = if static_actions {
        "Loading"
    } else {
        "Searching"
    };
    assert!(snapshot.contains(searching), "{snapshot}");
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Esc)),
        &[],
        false,
        CLIENT,
    );
    // Escape also cancels a query whose debounce has not dispatched yet.
    screen.plugin_palette_instruction(Instruction::Discover {
        client: CLIENT,
        opening: scope.opening,
        revision: scope.revision + 2,
    });
    assert!(!requests.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::PluginPalette(yinz_bus::command_palette::Delivery {
            message: Message::Discover { .. },
            ..
        })
    )));
    assert!(!screen.palette.command_palette_is_open(CLIENT));
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!snapshot.contains(searching), "{snapshot}");
}

#[test]
fn plugin_palette_availability_and_client_scope_control_discovery_and_rendering() {
    for static_actions in [false, true] {
        plugin_palette_availability_and_client_scope_control_discovery_and_rendering_with_source(
            static_actions,
        );
    }
}

fn plugin_palette_availability_and_client_scope_control_discovery_and_rendering_with_source(
    static_actions: bool,
) {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::command_palette::{Command, Message};
    use yinz_types::internal_ids::PluginId;

    for shared in [false, true] {
        for during_debounce in [false, true] {
            let mut screen = screen();
            let other = ClientId::new(2);
            screen.add_client(other).unwrap();
            let (sender, requests) = unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            let unavailable = Arc::new(AtomicBool::new(false));
            let owner = Owner {
                plugin_id: PluginId::new(50),
                generation: 9,
                client_id: if shared { None } else { Some(CLIENT) },
            };
            let register = || Instruction::Command {
                owner: owner.clone(),
                client: CLIENT,
                unavailable: unavailable.clone(),
                command: Command::Register {
                    static_actions,
                    id: "provider".into(),
                    title: "Provider".into(),
                    registration: "1".into(),
                },
            };
            assert!(!screen.plugin_palette_instruction(register()));
            screen.toggle_command_palette(CLIENT);
            screen.toggle_command_palette(other);
            assert!(!screen.plugin_palette_instruction(register()));
            let discoveries: Vec<_> = requests
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    PluginInstruction::PluginPalette(delivery)
                        if matches!(delivery.message, Message::Discover { .. }) =>
                    {
                        Some(delivery)
                    },
                    _ => None,
                })
                .collect();
            assert_eq!(discoveries.len(), if shared { 2 } else { 1 });
            let request = discoveries.iter().find(|d| d.client == CLIENT).unwrap();
            let Message::Discover { scope, .. } = &request.message else {
                panic!()
            };
            if !during_debounce {
                unavailable.store(true, Ordering::Release);
            }
            screen.command_palette_handles_input(&None, b"query", false, CLIENT);
            unavailable.store(true, Ordering::Release);
            let changed = screen.plugin_palette_instruction(Instruction::Discover {
                client: CLIENT,
                opening: scope.opening,
                revision: scope.revision + 1,
            });
            assert_eq!(changed, during_debounce);
            for request in discoveries {
                assert!(!request.active.unwrap().load(Ordering::Acquire));
            }
            assert!(!requests.try_iter().any(|(instruction, _)| matches!(
                instruction, PluginInstruction::PluginPalette(delivery)
                    if matches!(delivery.message, Message::Discover { .. })
                        || matches!(delivery.message, Message::Release { ref handles } if handles.is_empty())
            )));
            assert!(!screen.plugin_palette_instruction(Instruction::Dispose {
                plugin_id: owner.plugin_id,
                generation: owner.generation,
            }));
        }
    }
}

#[test]
fn plugin_palette_filter_submission_refreshes_results_and_releases_old_handles() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Action as PaletteAction, Command, Message, Reply};

    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (sender, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let owner = Owner {
        plugin_id: PluginId::new(50),
        generation: 9,
        client_id: Some(CLIENT),
    };
    let unavailable = Arc::new(AtomicBool::new(false));
    let command = |command| Instruction::Command {
        owner: owner.clone(),
        client: CLIENT,
        unavailable: unavailable.clone(),
        command,
    };
    let next = || {
        requests
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery) => match delivery.message {
                    Message::Discover { scope, query, .. } => Some((scope, query)),
                    _ => None,
                },
                _ => None,
            })
            .expect("plugin discovery")
    };
    let reply = |scope, label: &str, handle: &str| {
        command(Command::Reply {
            scope,
            result: Ok(Reply::Actions {
                actions: vec![PaletteAction {
                    aliases: vec![],
                    id: "stable".into(),
                    label: label.into(),
                    description: String::new(),
                    handle: handle.into(),
                    cells: None,
                    status: false,
                    resolves: None,
                }],
            }),
        })
    };
    screen.plugin_palette_instruction(command(Command::Register {
        static_actions: false,
        id: "provider".into(),
        title: "Provider".into(),
        registration: "1".into(),
    }));
    screen.toggle_command_palette(CLIENT);
    let (scope, _) = next();
    assert!(screen.plugin_palette_instruction(reply(scope, "Previous result", "old")));
    assert!(screen.command_palette_handles_input(&None, b"Agent filters", false, CLIENT));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Previous result"), "{frame}");
    palette_key(&mut screen, BareKey::Enter);
    assert!(screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
        &[],
        false,
        CLIENT,
    ));
    assert!(screen.command_palette_handles_input(&None, b"hello provider:codex", false, CLIENT));
    // Up wraps from Search to Apply; submit through the normal input handler.
    palette_key(&mut screen, BareKey::Up);
    palette_key(&mut screen, BareKey::Enter);
    let (scope, query) = next();
    let parsed = yinz_bus::command_palette::query::AgentQuery::parse(
        &query,
        yinz_bus::command_palette::query::LIVE_FIELDS,
    )
    .unwrap();
    assert_eq!(parsed.text, "hello provider:codex");
    assert!(parsed.filters.is_empty());
    assert_eq!(scope.view, 0);
    assert!(screen.plugin_palette_instruction(reply(scope, "Replacement result", "new")));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Replacement result"), "{frame}");
    assert!(!frame.contains("Previous result"), "{frame}");
    let releases: Vec<_> = requests
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginPalette(delivery) => match delivery.message {
                Message::Release { handles } => Some(handles),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(releases, vec![vec!["old".to_owned()]]);
}

#[test]
fn plugin_palette_replacements_release_handles_and_nested_removal_restores_root() {
    for static_actions in [false, true] {
        plugin_palette_replacements_release_handles_and_nested_removal_restores_root_with_source(
            static_actions,
        );
    }
}

fn plugin_palette_replacements_release_handles_and_nested_removal_restores_root_with_source(
    static_actions: bool,
) {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::command_palette::{Action as PaletteAction, Command, Message, Reply, View};
    use yinz_types::internal_ids::PluginId;

    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (sender, requests) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let unavailable = Arc::new(AtomicBool::new(false));
    let owner = Owner {
        plugin_id: PluginId::new(50),
        generation: 9,
        client_id: Some(CLIENT),
    };
    let command = |command| Instruction::Command {
        owner: owner.clone(),
        client: CLIENT,
        unavailable: unavailable.clone(),
        command,
    };
    let action = |handle: &str| PaletteAction {
        aliases: vec!["zz-no-nativeretry".into()],
        id: "stable".into(),
        label: "Retained action".into(),
        description: String::new(),
        handle: handle.into(),
        cells: None,
        status: false,
        resolves: None,
    };
    let next = || {
        requests
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery)
                    if matches!(
                        delivery.message,
                        Message::Discover { .. } | Message::Execute { .. }
                    ) =>
                {
                    Some(delivery)
                },
                _ => None,
            })
            .unwrap()
    };
    screen.plugin_palette_instruction(command(Command::Register {
        static_actions,
        id: "provider".into(),
        title: "Provider".into(),
        registration: "1".into(),
    }));
    screen.toggle_command_palette(CLIENT);
    let Message::Discover { scope, .. } = next().message else {
        panic!()
    };
    assert!(screen.plugin_palette_instruction(command(Command::Reply {
        scope: scope.clone(),
        result: Ok(Reply::Actions {
            actions: vec![action("old")]
        }),
    })));
    screen.command_palette_handles_input(&None, b"zz-no-native", false, CLIENT);
    assert!(!screen.plugin_palette_instruction(Instruction::Discover {
        client: CLIENT,
        opening: scope.opening,
        revision: scope.revision + 1,
    }));
    let Message::Discover { scope, .. } = next().message else {
        panic!()
    };
    assert!(screen.plugin_palette_instruction(command(Command::Reply {
        scope: scope.clone(),
        result: Ok(Reply::Actions {
            actions: vec![action("new")]
        }),
    })));
    let releases: Vec<_> = requests
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginPalette(delivery) => match delivery.message {
                Message::Release { handles } => Some(handles),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(releases, vec![vec!["old".to_owned()]]);
    screen.command_palette_handles_input(&None, b"retry", false, CLIENT);
    assert!(!screen.plugin_palette_instruction(Instruction::Discover {
        client: CLIENT,
        opening: scope.opening,
        revision: scope.revision + 1,
    }));
    let Message::Discover { scope, .. } = next().message else {
        panic!()
    };
    assert!(screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Err("discovery failed".into()),
    })));
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { scope, handle, .. } = next().message else {
        panic!()
    };
    assert_eq!(handle, "new");
    assert!(screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::View {
            view: View::Actions {
                columns: vec![],
                description: "Choose a configuration section.".into(),
                initial_query: "nested query".into(),
                title: "Nested".into(),
                actions: vec![action("nested")],
                source: Some("source".into()),
            }
        }),
    })));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Choose a configuration section."), "{frame}");
    let nested_request = next();
    let Message::Discover { scope, .. } = nested_request.message else {
        panic!()
    };
    assert!(screen.plugin_palette_instruction(Instruction::Timeout {
        owner: owner.clone(),
        client: CLIENT,
        scope,
    }));
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { scope, handle, .. } = next().message else {
        panic!()
    };
    assert_eq!(handle, "nested");
    // Finishing execution without a new view leaves the retained list available.
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Err("retry".into()),
    }));
    assert_palette_query(
        &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        "nested query",
    );
    palette_key(&mut screen, BareKey::Esc);
    assert_palette_query(
        &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        "zz-no-nativeretry",
    );
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { scope, handle, .. } = next().message else {
        panic!()
    };
    assert_eq!(handle, "new");
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::View {
            view: View::Actions {
                columns: vec![],
                description: String::new(),
                initial_query: String::new(),
                title: "Nested again".into(),
                actions: vec![action("nested2")],
                source: Some("source2".into()),
            },
        }),
    }));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        !frame.contains("Choose a configuration section."),
        "{frame}"
    );
    let pending = next();
    unavailable.store(true, Ordering::Release);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!pending.active.unwrap().load(Ordering::Acquire));
    let releases: Vec<_> = requests
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginPalette(delivery) => match delivery.message {
                Message::Release { handles } => Some(handles),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(releases.contains(&vec!["new".to_owned()]));
    assert!(releases.contains(&vec!["nested2".to_owned(), "source2".to_owned()]));
    assert!(releases.iter().all(|handles| !handles.is_empty()));
}

#[test]
fn plugin_palette_completion_clears_saved_searches_and_keeps_the_new_initial_query() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Action as PaletteAction, Command, Message, Reply, View};

    for initial_query in ["", "provided query"] {
        let mut screen = screen();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let (sender, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        let owner = Owner {
            plugin_id: PluginId::new(50),
            generation: 9,
            client_id: Some(CLIENT),
        };
        let unavailable = Arc::new(AtomicBool::new(false));
        let command = |command| Instruction::Command {
            owner: owner.clone(),
            client: CLIENT,
            unavailable: unavailable.clone(),
            command,
        };
        let next = || {
            requests
                .try_iter()
                .find_map(|(instruction, _)| match instruction {
                    PluginInstruction::PluginPalette(delivery)
                        if matches!(
                            delivery.message,
                            Message::Discover { .. } | Message::Execute { .. }
                        ) =>
                    {
                        Some(delivery.message)
                    },
                    _ => None,
                })
                .expect("palette request")
        };
        let actions = || {
            vec![PaletteAction {
                id: "action".into(),
                label: "Provider action".into(),
                description: String::new(),
                aliases: vec![],
                handle: "run".into(),
                cells: None,
                status: false,
                resolves: None,
            }]
        };
        let view = |query: &str| View::Actions {
            columns: vec![],
            title: "Provider results".into(),
            description: String::new(),
            actions: actions(),
            source: Some("source".into()),
            initial_query: query.into(),
        };
        screen.plugin_palette_instruction(command(Command::Register {
            static_actions: false,
            id: "provider".into(),
            title: "Provider".into(),
            registration: "1".into(),
        }));
        screen.toggle_command_palette(CLIENT);
        let Message::Discover { scope, .. } = next() else {
            panic!()
        };
        screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::Actions { actions: actions() }),
        }));
        screen.command_palette_handles_input(&None, b"plugin-search", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        let Message::Execute { scope, .. } = next() else {
            panic!()
        };
        screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::View {
                view: view("nested search"),
            }),
        }));
        let Message::Discover { scope, query, .. } = next() else {
            panic!()
        };
        assert_eq!(query, "nested search");
        screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::Actions { actions: actions() }),
        }));

        palette_key(&mut screen, BareKey::Enter);
        let Message::Execute { scope, .. } = next() else {
            panic!()
        };
        palette_key(&mut screen, BareKey::Esc);
        assert!(!screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::Complete {
                notification: "Cancelled completion".into(),
                view: Some(view(initial_query)),
            }),
        })));
        assert_palette_query(
            &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
            "nested search",
        );

        palette_key(&mut screen, BareKey::Enter);
        let Message::Execute { scope, .. } = next() else {
            panic!()
        };
        screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::Complete {
                notification: "Completed action".into(),
                view: Some(view(initial_query)),
            }),
        }));
        assert_palette_query(
            &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
            initial_query,
        );
        let Message::Discover { scope, query, .. } = next() else {
            panic!()
        };
        assert_eq!(query, initial_query);
        screen.plugin_palette_instruction(command(Command::Reply {
            scope: scope.clone(),
            result: Ok(Reply::Actions { actions: actions() }),
        }));
        palette_key(&mut screen, BareKey::Esc);
        assert_palette_query(
            &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
            "",
        );
        if !initial_query.is_empty() {
            screen.plugin_palette_instruction(Instruction::Discover {
                client: CLIENT,
                opening: scope.opening,
                revision: scope.revision + 1,
            });
        }
        let Message::Discover { scope, query, .. } = next() else {
            panic!()
        };
        assert_eq!(query, "");
        screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::Actions { actions: actions() }),
        }));
        palette_key(&mut screen, BareKey::Esc);
        assert_palette_query(
            &render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
            "",
        );
        let Message::Discover { scope, query, .. } = next() else {
            panic!()
        };
        assert_eq!(scope.view, 0);
        assert_eq!(query, "");
    }
}

#[test]
fn root_palette_escape_cancels_discovery_and_debounce() {
    for static_actions in [false, true] {
        root_palette_escape_cancels_discovery_and_debounce_with_source(static_actions);
    }
}

fn root_palette_escape_cancels_discovery_and_debounce_with_source(static_actions: bool) {
    for debounce in [false, true] {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        use yinz_bus::command_palette::{Delivery, Instruction, Owner};
        use yinz_runtime::channels::{unbounded, SenderWithContext};
        use yinz_types::command_palette::{Action, Command, Message, Reply};
        use yinz_types::internal_ids::PluginId;

        let mut screen = screen();
        let receiver = screen_wired_to_server(&mut screen);
        let (sender, requests) = unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        let owner = Owner {
            plugin_id: PluginId::new(50),
            generation: 9,
            client_id: Some(CLIENT),
        };
        let unavailable = Arc::new(AtomicBool::new(false));
        let command = |command| Instruction::Command {
            owner: owner.clone(),
            client: CLIENT,
            unavailable: unavailable.clone(),
            command,
        };
        screen.plugin_palette_instruction(command(Command::Register {
            static_actions,
            id: "remote".into(),
            title: "Remote".into(),
            registration: "1".into(),
        }));
        screen.toggle_command_palette(CLIENT);
        let next = || {
            requests
                .try_iter()
                .find_map(|(request, _)| match request {
                    PluginInstruction::PluginPalette(
                        delivery @ Delivery {
                            message: Message::Discover { .. } | Message::Execute { .. },
                            ..
                        },
                    ) => Some(delivery),
                    _ => None,
                })
                .expect("private request")
        };
        let request = next();
        let Message::Discover { scope, .. } = request.message else {
            panic!()
        };
        if debounce {
            screen.command_palette_handles_input(&None, b"query", false, CLIENT);
        }
        palette_key(&mut screen, BareKey::Esc);
        assert!(!screen.palette.command_palette_is_open(CLIENT));
        assert!(!request.active.unwrap().load(Ordering::Acquire));
        assert!(requests.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PluginInstruction::PluginPalette(Delivery {
                message: Message::Cancel { .. },
                ..
            })
        )));
        assert!(receiver
            .try_iter()
            .any(|(instruction, _)| matches!(instruction,
        ServerInstruction::SetCommandPaletteOpen(client, false) if client == CLIENT)));
        assert!(!screen.command_palette_handles_input(&None, b"unlocked", false, CLIENT));
        screen.plugin_palette_instruction(Instruction::Discover {
            client: CLIENT,
            opening: scope.opening,
            revision: scope.revision + u64::from(debounce),
        });
        screen.plugin_palette_instruction(command(Command::Reply {
            scope,
            result: Ok(Reply::Actions {
                actions: vec![Action {
                    aliases: vec![],
                    id: "late".into(),
                    label: "Late".into(),
                    description: String::new(),
                    handle: "late".into(),
                    cells: None,
                    status: false,
                    resolves: None,
                }],
            }),
        }));
        assert!(!screen.palette.command_palette_is_open(CLIENT));
        assert!(!requests.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PluginInstruction::PluginPalette(Delivery {
                message: Message::Discover { .. },
                ..
            })
        )));
    }
}

fn warp_peer(screen: &mut Screen, name: &str) -> SessionName {
    screen.log_and_report_session_state().unwrap();
    let name = SessionName::new(name);
    let mut peer = screen.core.peer_sessions_cache[&screen.core.session_name].clone();
    peer.name = name.clone();
    peer.web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
    peer.is_current_session = false;
    peer.tabs[0].tab_id = TabId::new(42);
    peer.tabs[0].name = "Remote tab".into();
    screen.core.peer_sessions_cache.insert(name.clone(), peer);
    name
}

#[test]
fn warp_palette_filters_peers_and_panes_and_revalidates_stale_selections() {
    let mut screen = screen();
    let source = warp_peer(&mut screen, "warp-peer");
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen
        .core
        .resurrectable_sessions_cache
        .insert(SessionName::new("exited-peer"), Duration::ZERO);
    for command in ["Warp tab", "Warp pane"] {
        palette_search(&mut screen, command);
        palette_key(&mut screen, BareKey::Enter);
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(snapshot.contains("warp-peer"), "{snapshot}");
        assert!(!snapshot.contains("exited-peer"), "{snapshot}");
        for unavailable in [screen.core.session_name.to_string(), "exited-peer".into()] {
            screen.command_palette_handles_input(&None, unavailable.as_bytes(), false, CLIENT);
            let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(snapshot.contains("No matches"), "{snapshot}");
            palette_key(&mut screen, BareKey::Enter);
            screen.command_palette_handles_input(
                &Some(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
                &[],
                false,
                CLIENT,
            );
        }
        // Only the peer is offered; the current session cannot be activated here.
        palette_key(&mut screen, BareKey::Enter);
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(snapshot.contains("Remote tab"), "{snapshot}");
        let saved = screen.core.peer_sessions_cache.remove(&source).unwrap();
        palette_key(&mut screen, BareKey::Enter);
        assert!(screen.palette.command_palette_is_open(CLIENT));
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            snapshot.contains("Source session no longer exists"),
            "{snapshot}"
        );
        screen.close_command_palette(CLIENT);
        screen
            .core
            .peer_sessions_cache
            .insert(source.clone(), saved);
    }
    for (suppressed, selectable, held, plugin, eligible) in [
        (true, true, false, false, false),
        (false, false, false, false, false),
        (false, true, true, false, true),
        (false, true, false, true, true),
    ] {
        let peer = screen.core.peer_sessions_cache.get_mut(&source).unwrap();
        let pane = peer.panes.panes.values_mut().flatten().next().unwrap();
        pane.title = "Candidate".into();
        pane.display_title = None;
        pane.focus.is_suppressed = suppressed;
        pane.focus.is_selectable = selectable;
        pane.process.is_held = held;
        pane.id = if plugin {
            PaneId::Plugin(PluginId::new(9))
        } else {
            PaneId::Terminal(TerminalId::new(1))
        };
        palette_search(&mut screen, "Warp pane");
        palette_key(&mut screen, BareKey::Enter);
        palette_key(&mut screen, BareKey::Enter);
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(snapshot.contains("Candidate"), eligible, "{snapshot}");
        // Remove it after rendering but before activation.
        screen
            .core
            .peer_sessions_cache
            .get_mut(&source)
            .unwrap()
            .panes
            .panes
            .values_mut()
            .flatten()
            .next()
            .unwrap()
            .focus
            .is_selectable = false;
        palette_key(&mut screen, BareKey::Enter);
        assert!(screen.palette.command_palette_is_open(CLIENT));
        screen.close_command_palette(CLIENT);
    }
}

#[test]
fn warp_palette_worker_captures_ordered_ids_and_stops_after_failure() {
    use interprocess::local_socket::{prelude::*, GenericFilePath, ListenerOptions};
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    for mode in ["batch", "tab", "pane"] {
        std::fs::create_dir_all(test_context().paths.socket_dir()).unwrap();
        let directory = tempfile::tempdir_in(test_context().paths.socket_dir()).unwrap();
        let name = directory.path().file_name().unwrap().to_str().unwrap();
        // A unique sibling path is a session socket, while the directory reserves its name.
        let name = format!("{name}-warp");
        let path = test_context().paths.socket_dir().to_path_buf().join(&name);
        let listener = ListenerOptions::new()
            .name(path.to_fs_name::<GenericFilePath>().unwrap())
            .create_sync()
            .unwrap();
        let mut screen = screen();
        let source = warp_peer(&mut screen, &name);
        let destination = screen.core.session_name.clone();
        let peer = screen.core.peer_sessions_cache.get_mut(&source).unwrap();
        let mut second = peer.tabs[0].clone();
        second.position = yinz_types::internal_ids::TabPosition::new(1);
        second.tab_id = TabId::new(7);
        let mut third = second.clone();
        third.position = yinz_types::internal_ids::TabPosition::new(2);
        third.tab_id = TabId::new(99);
        peer.tabs = vec![second, peer.tabs[0].clone()];
        let notifications = palette_actions_receiver(&mut screen);
        palette_search(
            &mut screen,
            if mode == "pane" {
                "Warp pane"
            } else {
                "Warp tab"
            },
        );
        palette_key(&mut screen, BareKey::Enter);
        palette_key(&mut screen, BareKey::Enter);
        if mode == "batch" {
            screen.command_palette_handles_input(&None, b"All tabs", false, CLIENT);
            // Capture the latest metadata at activation, including a tab discovered after rendering.
            screen
                .core
                .peer_sessions_cache
                .get_mut(&source)
                .unwrap()
                .tabs
                .insert(0, third);
        }
        palette_key(&mut screen, BareKey::Enter);
        assert!(!screen.palette.command_palette_is_open(CLIENT));
        // Execution returned before any server reply: screen remains available for adoption.
        screen
            .core
            .peer_sessions_cache
            .get_mut(&source)
            .unwrap()
            .tabs
            .clear();
        for (index, expected) in (if mode == "batch" {
            vec![42, 7]
        } else {
            vec![42]
        })
        .into_iter()
        .enumerate()
        {
            let stream = listener.accept().unwrap();
            let mut sender: IpcSenderWithContext<ServerToClientMsg> =
                IpcSenderWithContext::new(stream);
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            let IpcRecv::Msg(message, _) = receiver.recv_client_msg() else {
                panic!("missing warp request");
            };
            if mode == "pane" {
                assert!(matches!(message, ClientToServerMsg::Action {
                action: Action::WarpPane { pane_id: Some(PaneId::Terminal(id)), to_session,
                    placement: yinz_types::data::WarpPlacement::NewTab }, ..
            } if id == TerminalId::new(1) && to_session == destination));
            } else {
                assert!(matches!(message, ClientToServerMsg::Action {
                action: Action::WarpTab { tab_id: Some(id), to_session }, ..
            } if id == TabId::new(expected) && to_session == destination));
            }
            sender
                .send_server_msg(if index == 0 {
                    ServerToClientMsg::Log {
                        lines: vec!["done".into()],
                    }
                } else {
                    ServerToClientMsg::LogError {
                        lines: vec!["back in this session".into()],
                    }
                })
                .unwrap();
        }
        let (notification, _) = notifications.recv_timeout(Duration::from_secs(10)).unwrap();
        let ScreenInstruction::Notify(message, ..) = notification else {
            panic!("expected notification");
        };
        if mode == "batch" {
            assert!(
                message.contains("1/3 completed")
                    && message.contains("tab 7")
                    && message.contains("back in this session"),
                "{message}"
            );
        } else {
            assert!(message.contains("Brought"), "{message}");
        }
        listener
            .set_nonblocking(interprocess::local_socket::ListenerNonblockingMode::Accept)
            .unwrap();
        assert!(
            listener.accept().is_err(),
            "later tabs must not be requested"
        );
    }
}

#[test]
fn warp_palette_live_refresh_preserves_session_and_tab_identity() {
    let mut screen = screen();
    let source = warp_peer(&mut screen, "session");
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    palette_search(&mut screen, "Warp tab");
    palette_key(&mut screen, BareKey::Enter);
    // Navigation makes the source choice explicit before discovery reorders it.
    palette_key(&mut screen, BareKey::Up);
    // Inserting an earlier session must not move the selection off the chosen source.
    let earlier = warp_peer(&mut screen, "42");
    screen
        .core
        .peer_sessions_cache
        .get_mut(&earlier)
        .unwrap()
        .tabs[0]
        .name = "Wrong peer".into();
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    palette_key(&mut screen, BareKey::Enter);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("› Remote tab"), "{snapshot}");
    assert!(!snapshot.contains("Wrong peer"), "{snapshot}");
    palette_key(&mut screen, BareKey::Up);
    let peer = screen.core.peer_sessions_cache.get_mut(&source).unwrap();
    let mut inserted = peer.tabs[0].clone();
    inserted.name = "Earlier tab".into();
    inserted.tab_id = TabId::new(8);
    peer.tabs[0].position = TabPosition::new(1);
    peer.tabs[0].name = "Renamed tab".into();
    peer.tabs.push(inserted);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("› Renamed tab (tab 2)"), "{snapshot}");
    assert!(snapshot.find("Earlier tab").unwrap() < snapshot.find("Renamed tab").unwrap());
    assert!(snapshot.find("Renamed tab").unwrap() < snapshot.find("All tabs").unwrap());
    screen
        .core
        .peer_sessions_cache
        .get_mut(&source)
        .unwrap()
        .tabs
        .retain(|tab| tab.tab_id != TabId::new(42));
    palette_key(&mut screen, BareKey::Enter);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("Warp target no longer exists"),
        "{snapshot}"
    );
    screen
        .core
        .peer_sessions_cache
        .get_mut(&source)
        .unwrap()
        .tabs[0]
        .tab_id = TabId::new(42);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    palette_key(&mut screen, BareKey::Esc);
    palette_key(&mut screen, BareKey::Up);
    // Source "42" must not collide with tab 42 in source "session".
    palette_key(&mut screen, BareKey::Enter);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("Wrong peer"), "{snapshot}");
}

#[test]
fn native_agent_palette_search_context_cancellation_and_stale_replies() {
    use yinz_bus::command_palette::{
        AgentAction, AgentChoice, AgentProject, AgentReply, AgentSpawn, Instruction,
    };
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::agent::control::AgentPlacement;
    use yinz_types::agent::provider::{self, AgentProvider};
    let registered = AgentProvider {
        kind: "_custom_".into(),
        executable: "palette-test-agent".into(),
        ..Default::default()
    };
    provider::register(98981, registered).unwrap();
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, rx) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.core.projects = ["**project**".into(), "other".into()].into_iter().collect();
    let enter = Some(KeyWithModifier::new(BareKey::Enter));
    let esc = Some(KeyWithModifier::new(BareKey::Esc));
    let next = || {
        rx.try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PaletteAgent(request) => Some(*request),
                _ => None,
            })
            .unwrap()
    };
    for kind in ["claude", "codex", "pi", "muse", "agy", "cursor", "_custom_"] {
        screen.toggle_command_palette(CLIENT);
        screen.command_palette_handles_input(
            &None,
            format!("{kind} current directory").as_bytes(),
            false,
            CLIENT,
        );
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            snapshot.contains(&format!("Spawn {kind} agent in current directory")),
            "{snapshot}"
        );
        screen.command_palette_handles_input(&enter, b"", false, CLIENT);
        let request = next();
        assert!(
            matches!(request.action, AgentAction::Current(spawn) if spawn == AgentSpawn::automatic(kind))
        );
        screen.close_command_palette(CLIENT);
        for (destination, expected) in [
            ("project", AgentPlacement::Automatic),
            ("new tab", AgentPlacement::NewTab(None)),
            ("new tab group", AgentPlacement::NewTabGroup),
        ] {
            screen.toggle_command_palette(CLIENT);
            screen.command_palette_handles_input(
                &None,
                format!("{kind} {destination}").as_bytes(),
                false,
                CLIENT,
            );
            let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                snapshot.contains(&format!("Spawn {kind} agent in {destination}…")),
                "{snapshot}"
            );
            screen.command_palette_handles_input(&enter, b"", false, CLIENT);
            assert!(
                matches!(next().action, AgentAction::Projects(spawn)
                if spawn.kind == kind && spawn.placement == expected),
                "{snapshot}"
            );
            screen.close_command_palette(CLIENT);
        }
        screen.toggle_command_palette(CLIENT);
        screen.command_palette_handles_input(
            &None,
            format!("{kind} worktree").as_bytes(),
            false,
            CLIENT,
        );
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            snapshot.contains(&format!("Spawn {kind} agent in worktree…")),
            "{snapshot}"
        );
        screen.command_palette_handles_input(&enter, b"", false, CLIENT);
        let request = next();
        assert!(
            matches!(&request.action, AgentAction::Start { spawn, project: Some(project) } if *spawn == AgentSpawn::automatic(kind) && project == "**project**")
        );
        // Repeated Enter cannot submit the request twice.
        screen.command_palette_handles_input(&enter, b"", false, CLIENT);
        assert!(!rx
            .try_iter()
            .any(|(i, _)| matches!(i, PluginInstruction::PaletteAgent(_))));
        screen.command_palette_handles_input(&esc, b"", false, CLIENT);
        assert!(!request.active.load(std::sync::atomic::Ordering::Acquire));
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::Choices {
                title: "STALE".into(),
                choices: vec![],
            }),
        });
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(!snapshot.contains("STALE"));
        screen.close_command_palette(CLIENT);
    }
    provider::unregister_owner(98981);
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"claude worktree", false, CLIENT);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let request = next();
    let action = AgentAction::Checkout {
        spawn: AgentSpawn::automatic("claude"),
        project: AgentProject::Registered("**project**".into()),
        path: None,
    };
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::Choices {
            title: "**project** · Worktrees".into(),
            choices: vec![AgentChoice {
                label: "Create new worktree…".into(),
                description: "".into(),
                action: action.clone(),
            }],
        }),
    });
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("**project** · Worktrees"), "{snapshot}");
    assert_eq!(
        snapshot.matches("Create new worktree").count(),
        1,
        "{snapshot}"
    );
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let form = next();
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: form.opening,
        step: form.step,
        reply: Ok(AgentReply::Form {
            title: "Create new worktree".into(),
            labels: vec!["Branch name".into()],
            submit: "Launch".into(),
            action: action.clone(),
        }),
    });
    screen.command_palette_handles_input(&None, b"my-branch", false, CLIENT);
    screen.command_palette_handles_input(&esc, b"", false, CLIENT);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let form = next();
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: form.opening,
        step: form.step,
        reply: Ok(AgentReply::Form {
            title: "Create new worktree".into(),
            labels: vec!["Branch name".into()],
            submit: "Launch".into(),
            action,
        }),
    });
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("my-branch"), "{snapshot}");
}

#[test]
fn native_new_project_form_preserves_both_fields_and_guards_submission() {
    use yinz_bus::command_palette::{AgentAction, AgentReply, Instruction};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, rx) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || {
        rx.try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PaletteAgent(request) => Some(*request),
                _ => None,
            })
            .unwrap()
    };
    let show_form = |screen: &mut Screen, request: &yinz_bus::command_palette::AgentRequest| {
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::Form {
                title: "New **project**_[name]".into(),
                labels: vec!["Project name".into(), "Destination directory".into()],
                submit: "Create and launch".into(),
                action: request.action.clone(),
            }),
        });
    };
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"claude project", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    let projects = next();
    let AgentAction::Projects(spawn) = projects.action else {
        panic!("expected project picker");
    };
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: projects.opening,
        step: projects.step,
        reply: Ok(AgentReply::Choices {
            title: "Choose project".into(),
            choices: vec![yinz_bus::command_palette::AgentChoice {
                label: "Create new project…".into(),
                description: String::new(),
                action: AgentAction::NewProject(spawn),
            }],
        }),
    });
    palette_key(&mut screen, BareKey::Enter);
    show_form(&mut screen, &next());
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("New **project**_[name]"), "{snapshot}");
    assert!(snapshot.contains("Project name"), "{snapshot}");
    assert!(snapshot.contains("Destination directory"), "{snapshot}");
    assert!(snapshot.contains("Create and launch"), "{snapshot}");
    screen.command_palette_handles_input(&None, b"new-app", false, CLIENT);
    palette_key(&mut screen, BareKey::Tab);
    screen.command_palette_handles_input(&None, b"/tmp/new-app", false, CLIENT);
    palette_key(&mut screen, BareKey::Esc);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("Choose project"), "{snapshot}");
    assert!(snapshot.contains("Create new project"), "{snapshot}");
    palette_key(&mut screen, BareKey::Enter);
    show_form(&mut screen, &next());
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("new-app"), "{snapshot}");
    assert!(snapshot.contains("/tmp/new-app"), "{snapshot}");
    for _ in 0..3 {
        palette_key(&mut screen, BareKey::Enter);
    }
    let submitted = next();
    assert!(matches!(submitted.action, AgentAction::NewProject(_)));
    assert_eq!(submitted.values, ["new-app", "/tmp/new-app"]);
    palette_key(&mut screen, BareKey::Enter);
    assert!(!rx
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: submitted.opening,
        step: submitted.step,
        reply: Ok(AgentReply::Launched(
            yinz_types::agent::control::AgentResponse {
                outcome: yinz_types::agent::control::AgentOutcome::Rejected,
                message: Some("project destination already exists".into()),
                ..Default::default()
            },
        )),
    });
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("project destination already exists"),
        "{snapshot}"
    );
    assert!(snapshot.contains("new-app"), "{snapshot}");
    assert!(snapshot.contains("/tmp/new-app"), "{snapshot}");
    palette_key(&mut screen, BareKey::Enter);
    let submitted = next();
    assert_eq!(submitted.values, ["new-app", "/tmp/new-app"]);
    palette_key(&mut screen, BareKey::Esc);
    assert!(!submitted.active.load(std::sync::atomic::Ordering::Acquire));
    palette_key(&mut screen, BareKey::Enter);
    assert!(!rx
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("Launch already submitted"), "{snapshot}");
}

#[test]
fn native_agent_launch_replies_are_client_and_opening_scoped_and_errors_do_not_retry() {
    use yinz_bus::command_palette::{AgentReply, Instruction};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::agent::control::{AgentOutcome, AgentResponse};
    let mut screen = screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, rx) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let enter = Some(KeyWithModifier::new(BareKey::Enter));
    screen.toggle_command_palette(CLIENT);
    screen.toggle_command_palette(other);
    screen.command_palette_handles_input(&None, b"claude current directory", false, CLIENT);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let request = rx
        .try_iter()
        .find_map(|(i, _)| match i {
            PluginInstruction::PaletteAgent(r) => Some(r),
            _ => None,
        })
        .unwrap();
    let failure = || {
        Ok(AgentReply::Launched(AgentResponse {
            outcome: AgentOutcome::TimedOut,
            message: Some("Launch outcome unknown".into()),
            launch_resources: Some(yinz_types::agent::AgentLaunchResources {
                cwd: Some("/created/checkout".into()),
                branch: Some("_topic_".into()),
                ..Default::default()
            }),
            ..Default::default()
        }))
    };
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: other,
        opening: request.opening,
        step: request.step,
        reply: failure(),
    });
    let snapshot = render_frame_into(&mut screen, &receiver, other, &mut grid);
    assert!(!snapshot.contains("outcome unknown"));
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: failure(),
    });
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("Launch outcome unknown"), "{snapshot}");
    assert!(snapshot.contains("/created/checkout"), "{snapshot}");
    assert!(snapshot.contains("Branch: _topic_"), "{snapshot}");
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    assert!(!rx
        .try_iter()
        .any(|(i, _)| matches!(i, PluginInstruction::PaletteAgent(_))));
    screen.close_command_palette(CLIENT);
    screen.toggle_command_palette(CLIENT);
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: failure(),
    });
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!snapshot.contains("outcome unknown"));
}

#[test]
fn live_agent_focus_marker_tracks_each_client_and_excludes_peer_sessions() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for picker in [false, true] {
        let mut screen = screen();
        let first = PaneId::Terminal(TerminalId::new(1));
        let second = PaneId::Terminal(TerminalId::new(2));
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .horizontal_split(second, None, None, CLIENT, None, None)
            .unwrap();
        for pane in [first, second] {
            screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .set_pane_agent(
                    pane,
                    Some(AgentInfo {
                        kind: "codex".into(),
                        state: AgentState::Idle,
                        source: AgentSource::Reported,
                        detail: None,
                        waiting_on: None,
                        wait_reason: None,
                        wait_needs_a_person: false,
                        cwd: None,
                        session_id: None,
                        run_id: None,
                    }),
                );
        }
        // This peer has the same pane IDs as the current session.
        warp_peer(&mut screen, "peer-agents");
        let other_client = ClientId::new(2);
        screen.add_client(other_client).unwrap();
        screen
            .focus_pane_with_id(first, false, false, CLIENT)
            .unwrap();
        screen
            .focus_pane_with_id(second, false, false, other_client)
            .unwrap();
        for client in [CLIENT, other_client] {
            if picker {
                screen.open_agents(client);
            } else {
                screen.toggle_command_palette(client);
                screen.command_palette_handles_input(&None, b"provider:codex", false, client);
            }
        }
        let renders = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let check = |screen: &Screen, client, expected: &str| {
            let widget = screen.palette.palettes()[&client].widget();
            assert_eq!(widget.agent_presentations().len(), 4);
            let marked = widget
                .agent_presentations()
                .iter()
                .filter(|(_, p)| p.focused)
                .collect::<Vec<_>>();
            assert_eq!(marked.len(), 1);
            assert_eq!(marked[0].1.pane_id, expected);
            assert_eq!(
                widget.agent_metadata()[marked[0].0]["session"],
                screen.core.session_name.as_str()
            );
        };
        for (client, expected) in [(CLIENT, "1"), (other_client, "2")] {
            let frame = render_frame_into(&mut screen, &renders, client, &mut grid);
            check(&screen, client, expected);
            assert!(frame.contains(&format!("⌖ [{expected}]")), "{frame}");
            for id in [1, 2] {
                assert!(
                    frame.contains(&format!("session:peer-agents [{id}]")),
                    "{frame}"
                );
            }
            if picker {
                let widget = screen.palette.palettes()[&client].widget();
                let selected = &widget.selected_entry().unwrap().id;
                assert!(widget.agent_presentations()[selected].focused);
                assert!(widget.agent_picker(), "keep the agent list open");
            }
        }
        // Refresh uses current focus, rather than the pane captured on opening.
        screen
            .focus_pane_with_id(second, false, false, CLIENT)
            .unwrap();
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        check(&screen, CLIENT, "2");
        check(&screen, other_client, "2");
        if picker {
            let widget = screen.palette.palettes()[&CLIENT].widget();
            let selected = &widget.selected_entry().unwrap().id;
            assert_eq!(widget.agent_presentations()[selected].pane_id, "1");
            // Reopening clears the search and selects the newly focused agent.
            screen.command_palette_handles_input(&None, b"stale search", false, CLIENT);
            screen.open_agents(CLIENT);
            let widget = screen.palette.palettes()[&CLIENT].widget();
            let selected = &widget.selected_entry().unwrap().id;
            assert!(widget.query().is_empty());
            assert!(widget.agent_presentations()[selected].focused);
            assert!(widget.agent_picker());
        }
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(second, None);
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(!frame.contains('⌖'), "{frame}");
        assert!(screen.palette.palettes()[&CLIENT]
            .widget()
            .agent_presentations()
            .values()
            .all(|p| !p.focused));
        if picker {
            screen.open_agents(CLIENT);
            let widget = screen.palette.palettes()[&CLIENT].widget();
            assert!(widget.agent_picker());
            assert_eq!(widget.selected_entry().unwrap().id, "agent-filters");
        }
    }
}

#[test]
fn live_agent_last_replies_refresh_coalesce_and_reject_old_openings_and_runs() {
    use yinz_bus::command_palette::{
        AgentLabels, AgentLabelsRequest, AgentReplyPreview, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for picker in [false, true] {
        let mut screen = screen();
        let pane = PaneId::Terminal(TerminalId::new(1));
        let mut agent = AgentInfo {
            kind: "codex".into(),
            state: AgentState::Busy,
            source: AgentSource::Reported,
            detail: Some("Current activity".into()),
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: Some("provider-session".into()),
            run_id: Some(" old-run ".into()),
        };
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent.clone()));
        warp_peer(&mut screen, "peer-agents");
        // A more recent local hook must not outrank the peer's newer prompt.
        screen.with_pane(pane, |pane| {
            pane.terminal_mut().unwrap().set_last_hook_at_ms(500)
        });
        let (plugin_tx, plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        let (screen_tx, screen_rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(screen_tx));
        let renders = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let open = |screen: &mut Screen| {
            if picker {
                screen.open_agents(CLIENT);
            } else {
                palette_search(screen, "provider:codex");
            }
        };
        let next_labels = || loop {
            let (instruction, _) = plugin_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgentLabels(request) = instruction {
                break request;
            }
        };
        let reply = |request: &AgentLabelsRequest, text: &str, at: i64| Instruction::AgentLabels {
            client: request.client,
            opening: request.opening,
            revision: request.revision,
            labels: Ok(request
                .sources
                .iter()
                .map(|source| {
                    let peer = source.run.as_ref().unwrap().session.as_str() == "peer-agents";
                    (
                        source.id.clone(),
                        AgentLabels {
                            project: "project".into(),
                            branch: "branch".into(),
                            last_prompt_at_ms: Some(if peer { 200 } else { at }),
                            last_reply: Some(AgentReplyPreview {
                                revision: 1,
                                created_at_ms: Some(if peer { 10 } else { 500 }),
                                text: if peer { "peer reply" } else { text }.into(),
                                truncated: false,
                            }),
                        },
                    )
                })
                .collect()),
        };
        open(&mut screen);
        let first = next_labels();
        assert_eq!(first.sources.len(), 2);
        assert!(first
            .sources
            .iter()
            .all(|source| source.run.as_ref().unwrap().id == "old-run"));
        assert!(first
            .sources
            .iter()
            .any(|source| source.run.as_ref().unwrap().session.as_str() == "peer-agents"));
        assert!(first
            .sources
            .iter()
            .all(|source| source.run.as_ref().unwrap().host_id
                == yinz_types::internal_ids::HostId::new("test-host")));
        let local_id = first
            .sources
            .iter()
            .find(|source| source.run.as_ref().unwrap().session == screen.core.session_name)
            .unwrap()
            .id
            .clone();
        screen
            .palette
            .state_mut(CLIENT)
            .widget_mut()
            .select_id(&local_id);
        let before = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(!before.contains("↳ "));
        // Exercise the real one-second timer, then hold its archive read open.
        let tick = loop {
            let (instruction, _) = screen_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let ScreenInstruction::CommandPalette(Instruction::AgentLabelsTick {
                client,
                opening,
            }) = instruction
            {
                break Instruction::AgentLabelsTick { client, opening };
            }
        };
        assert!(screen.plugin_palette_instruction(tick));
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(!plugin_rx.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PluginInstruction::PaletteAgentLabels(_)
        )));
        screen.plugin_palette_instruction(reply(&first, "**first reply** 雪", 100));
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(frame.contains("↳ **first reply** 雪"), "{frame}");
        assert!(
            frame.find("peer reply").unwrap() < frame.find("first reply").unwrap(),
            "{frame}"
        );
        assert!(frame.contains("Current activity"), "{frame}");
        assert!(frame.contains("⌖ [1]"), "{frame}");
        assert_eq!(
            screen.palette.palettes()[&CLIENT]
                .widget()
                .selected_entry()
                .unwrap()
                .id,
            local_id
        );
        let refresh = next_labels();
        assert!(refresh.revision > first.revision);
        screen.plugin_palette_instruction(reply(&refresh, "new progress update", 300));
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(frame.contains("↳ new progress update"), "{frame}");
        assert!(
            frame.find("peer reply").unwrap() < frame.find("new progress").unwrap(),
            "{frame}"
        );

        // Reopening Agents applies the latest prompt times, even within the same palette.
        screen.open_agents(CLIENT);
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(
            frame.find("new progress").unwrap() < frame.find("peer reply").unwrap(),
            "{frame}"
        );

        // A pending response must not restore the previous run's reply.
        screen.plugin_palette_instruction(Instruction::AgentLabelsTick {
            client: CLIENT,
            opening: first.opening,
        });
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        let previous_run = next_labels();
        agent.run_id = None; // The existing provider/session fallback still resolves.
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent.clone()));
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        screen.plugin_palette_instruction(reply(&previous_run, "stale old run", 400));
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(!frame.contains("stale old run"), "{frame}");
        let changed = next_labels();
        assert_eq!(
            changed
                .sources
                .iter()
                .find(|s| s.id == local_id)
                .unwrap()
                .run
                .as_ref()
                .unwrap()
                .id,
            "codex:provider-session"
        );
        // Reopen within this palette while the replacement run's labels are pending.
        if picker {
            screen.open_agents(CLIENT);
        } else {
            palette_key(&mut screen, BareKey::Esc);
            screen.command_palette_handles_input(&None, b"Agents", false, CLIENT);
            palette_key(&mut screen, BareKey::Enter);
        }
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(
            frame.contains("Agent filters…") && !frame.contains("↳ "),
            "{frame}"
        );
        screen.plugin_palette_instruction(reply(&changed, "current run reply", 100));
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(
            frame.find("peer reply").unwrap() < frame.find("current run reply").unwrap(),
            "{frame}"
        );

        // The reply and resolved branch are searchable in both the root and picker.
        let widget = screen.palette.state_mut(CLIENT).widget_mut();
        widget.set_query("project:project branch:branch current run reply".into());
        assert_eq!(
            widget.selected_entry().unwrap().kind,
            crate::ui::command_palette::EntryKind::Agent
        );
        widget.set_query("branch:different current run reply".into());
        assert!(widget
            .selected_entry()
            .is_none_or(|e| e.kind != crate::ui::command_palette::EntryKind::Agent));

        screen.close_command_palette(CLIENT);
        assert!(
            !screen.plugin_palette_instruction(Instruction::AgentLabelsTick {
                client: CLIENT,
                opening: changed.opening
            })
        );
        open(&mut screen);
        let reopened = next_labels();
        assert_ne!(reopened.opening, changed.opening);
        screen.plugin_palette_instruction(reply(&changed, "stale opening", 600));
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(!frame.contains("stale opening"), "{frame}");
        screen.plugin_palette_instruction(Instruction::AgentLabels {
            client: CLIENT,
            opening: reopened.opening,
            revision: reopened.revision,
            labels: Err("history unavailable".into()),
        });
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(!frame.contains("↳ "), "{frame}");
        assert!(frame.contains("⌖ [1]"), "{frame}");

        // A failed read leaves the opening sort for the first successful response.
        screen.plugin_palette_instruction(Instruction::AgentLabelsTick {
            client: CLIENT,
            opening: reopened.opening,
        });
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        screen.plugin_palette_instruction(reply(&next_labels(), "retry reply", 100));
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(
            frame.find("peer reply").unwrap() < frame.find("retry reply").unwrap(),
            "{frame}"
        );
    }
}

#[test]
fn live_agent_results_refresh_panel_presentation_in_root_and_picker() {
    use yinz_bus::command_palette::{AgentLabels, AgentLabelsRequest, Instruction};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for picker in [false, true] {
        let mut screen = screen();
        let pane = PaneId::Terminal(TerminalId::new(1));
        let mut agent = AgentInfo {
            kind: "codex".into(),
            state: AgentState::Busy,
            source: AgentSource::Reported,
            detail: Some("Run `cargo` **tests**".into()),
            waiting_on: Some("Choose [a] or *b*".into()),
            wait_reason: None,
            wait_needs_a_person: true,
            cwd: Some("/work/tree".into()),
            session_id: None,
            run_id: None,
        };
        screen.with_pane(pane, |pane| {
            pane.update_name("**task**_[title]");
        });
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent.clone()));
        let receiver = screen_wired_to_server(&mut screen);
        let (plugin_tx, plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        let next_labels = || loop {
            let (instruction, _) = plugin_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgentLabels(request) = instruction {
                break request;
            }
        };
        let reply =
            |request: &AgentLabelsRequest, project: &str, branch: &str| Instruction::AgentLabels {
                client: request.client,
                opening: request.opening,
                revision: request.revision,
                labels: Ok(request
                    .sources
                    .iter()
                    .map(|source| {
                        (
                            source.id.clone(),
                            AgentLabels {
                                project: project.into(),
                                branch: branch.into(),
                                ..Default::default()
                            },
                        )
                    })
                    .collect()),
            };
        let mut grid = grid_for_render_snapshot(SIZE);
        palette_search(
            &mut screen,
            if picker { "Agents" } else { "provider:codex" },
        );
        if picker {
            palette_key(&mut screen, BareKey::Enter);
            // The filter action leads the picker; select the live pane explicitly.
            palette_key(&mut screen, BareKey::Down);
        }
        let request = next_labels();
        assert_eq!(request.sources.len(), 1);
        assert_eq!(request.sources[0].cwd.as_deref(), Some("/work/tree"));
        screen.plugin_palette_instruction(reply(&request, "**project**", "topic/雪"));
        for (state, main, activity) in [
            (
                AgentState::Busy,
                "● codex  working",
                "Run `cargo` **tests**",
            ),
            (
                AgentState::Waiting,
                "! codex  needs input",
                "Choose [a] or *b*",
            ),
            (AgentState::Idle, "○ codex  idle", "**task**_[title]"),
        ] {
            agent.state = state;
            screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .set_pane_agent(pane, Some(agent.clone()));
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(frame.contains(main), "{frame}");
            assert!(frame.contains("› **project** · topic/雪"), "{frame}");
            assert!(frame.contains(activity), "{frame}");
            assert!(frame.contains("[1]"), "{frame}");
        }
        // Project renames and branch changes at the same cwd invalidate the labels.
        screen.invalidate_agent_event_projects();
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let refresh = next_labels();
        assert!(refresh.revision > request.revision);
        screen.plugin_palette_instruction(reply(&request, "stale", "old"));
        screen.plugin_palette_instruction(reply(&refresh, "renamed", "new-branch"));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("› renamed · new-branch"), "{frame}");
        assert!(!frame.contains("stale"), "{frame}");

        // A reply for the previous checkout cannot overwrite a new location.
        screen.invalidate_agent_event_projects();
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let previous = next_labels();
        agent.cwd = Some("/work/other".into());
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent));
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        screen.plugin_palette_instruction(reply(&previous, "wrong checkout", "old"));
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let moved = next_labels();
        assert_eq!(moved.sources[0].cwd.as_deref(), Some("/work/other"));
        screen.plugin_palette_instruction(reply(&moved, "other", "resolved-worktree"));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("› other"), "{frame}");
        assert!(!frame.contains("wrong checkout"), "{frame}");
        // Resolved labels are searchable even when absent from the pane metadata.
        assert!(screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
            &[],
            false,
            CLIENT,
        ));
        assert!(screen.command_palette_handles_input(&None, b"resolved-worktree", false, CLIENT));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("other · resolved-worktree"), "{frame}");
        assert!(frame.contains("[1]"), "{frame}");
    }
}

#[test]
fn agent_activity_updates_info_and_preserves_registration_and_run_metadata() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = screen();
    let pane = PaneId::Terminal(TerminalId::new(1));
    let agent: AgentInfo = serde_json::from_value(serde_json::json!({
        "kind": "codex", "state": "Idle", "source": "Registered", "cwd": "/work/tree"
    }))
    .unwrap();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(pane, Some(agent));
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    palette_search(&mut screen, "provider:codex");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("○ codex  idle"), "{frame}");

    for (state, label) in [
        (AgentState::Busy, "● codex  working"),
        (AgentState::Idle, "○ codex  idle"),
    ] {
        let expected = screen.get_pane_info(pane).unwrap().process.agent.unwrap();
        screen
            .set_pane_agent_activity(pane, expected.clone(), state)
            .unwrap();
        let current = screen.get_pane_info(pane).unwrap().process.agent.unwrap();
        assert_eq!(current.state, state);
        assert_eq!(current.source, AgentSource::Registered);
        assert_eq!(current.cwd, expected.cwd);
        assert_eq!(current.run_id, expected.run_id);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains(label), "{frame}");
        // The same old sample cannot undo a transition already accepted by the host.
        screen
            .set_pane_agent_activity(pane, expected.clone(), expected.state)
            .unwrap();
        assert_eq!(
            screen.get_pane_info(pane).unwrap().process.agent,
            Some(current)
        );
    }
}

#[test]
fn agent_activity_cannot_overwrite_reports_restarts_or_exits() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = screen();
    let pane = PaneId::Terminal(TerminalId::new(1));
    let expected: AgentInfo = serde_json::from_value(serde_json::json!({
        "kind": "codex", "state": "Idle", "source": "Registered", "session_id": "old"
    }))
    .unwrap();
    for (source, state, session) in [
        (AgentSource::Reported, AgentState::Idle, "old"),
        (AgentSource::Registered, AgentState::Idle, "new"),
        (AgentSource::Registered, AgentState::Exited, "old"),
    ] {
        let mut current = expected.clone();
        current.source = source;
        current.state = state;
        current.session_id = Some(session.into());
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(current.clone()));
        screen
            .set_pane_agent_activity(pane, expected.clone(), AgentState::Busy)
            .unwrap();
        assert_eq!(
            screen.get_pane_info(pane).unwrap().process.agent,
            Some(current.clone())
        );
        if source == AgentSource::Reported || state == AgentState::Exited {
            screen
                .set_pane_agent_activity(pane, current.clone(), AgentState::Busy)
                .unwrap();
            assert_eq!(
                screen.get_pane_info(pane).unwrap().process.agent,
                Some(current)
            );
        }
    }
}

#[test]
fn agent_info_focus_reports_success_when_focus_changes_or_is_already_set() {
    use crate::screen::thread_main::PendingEvents;
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for scenario in ["already focused", "another tab", "focused while queued"] {
        let mut screen = screen();
        let pane = PaneId::Terminal(TerminalId::new(1));
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                pane,
                Some(AgentInfo {
                    kind: "codex".into(),
                    state: AgentState::Waiting,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: Some("permission".into()),
                    wait_reason: None,
                    wait_needs_a_person: true,
                    cwd: None,
                    session_id: None,
                    run_id: None,
                }),
            );
        if scenario != "already focused" {
            new_tab(&mut screen, 2, TabId::new(1));
            assert_ne!(screen.get_active_pane_id(&CLIENT), Some(pane));
        }
        let renders = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        palette_search(&mut screen, "provider:codex");
        palette_key(&mut screen, BareKey::Enter);
        render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        let (row, col) = grid
            .as_character_lines()
            .iter()
            .enumerate()
            .find_map(|(row, cells)| {
                let line = cells.iter().map(|cell| cell.character).collect::<String>();
                line.find("Focus")
                    .map(|byte| (row, line[..byte].chars().count()))
            })
            .expect("agent info has a Focus button");
        let actions = palette_actions_receiver(&mut screen);
        screen.handle_mouse_event(
            MouseEvent::new_left_press_event(Position::new(row as i32, col as u16)),
            CLIENT,
        );
        assert!(!screen.palette.command_palette_is_open(CLIENT));
        if scenario == "focused while queued" {
            screen
                .focus_pane_with_id(pane, false, false, CLIENT)
                .unwrap();
        }
        match actions.recv_timeout(Duration::from_secs(5)).unwrap().0 {
            ScreenInstruction::FocusPaneWithId(id, float, in_place, client, completion) => {
                assert_eq!((id, client), (pane, CLIENT));
                screen
                    .focus_pane_by_request(
                        id,
                        float,
                        in_place,
                        client,
                        completion,
                        &mut PendingEvents::default(),
                    )
                    .unwrap();
            },
            other => panic!("unexpected instruction: {other:?}"),
        }
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane), "{scenario}");
        let notification = actions.recv_timeout(Duration::from_secs(5)).unwrap().0;
        assert!(
            matches!(&notification, ScreenInstruction::Notify(message, ..) if message == "Completed: Focus agent"),
            "{scenario}: {notification:?}"
        );
    }
}

#[test]
fn agent_info_keeps_missing_history_readable_and_rejects_replaced_identity() {
    use base64::Engine;
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let mut screen = create_non_mirrored_screen(SIZE);
    // The tab captures its senders at construction.
    let receiver = screen_wired_to_server(&mut screen);
    let (sender, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    new_tab(&mut screen, 1, TabId::new(0));
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    assert!(screen.core.tabs[&TabId::new(0)].has_connected_client(&other));
    let pane = PaneId::Terminal(TerminalId::new(1));
    let agent = AgentInfo {
        kind: "codex".into(),
        state: AgentState::Waiting,
        source: AgentSource::Reported,
        detail: Some("inspection task".into()),
        waiting_on: Some("permission".into()),
        wait_reason: None,
        wait_needs_a_person: true,
        cwd: Some("/work/café space".into()),
        session_id: None,
        run_id: None,
    };
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(pane, Some(agent.clone()));
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.with_pane(pane, |pane| {
        pane.update_name("shell");
        pane.terminal_mut()
            .unwrap()
            .set_title_prefix(Some("project:branch".into()));
    });
    palette_search(&mut screen, "state:waiting directory:\"café space\"");
    let result = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(result.contains("codex"), "{result}");
    assert!(result.contains("! codex  needs input"), "{result}");
    assert!(result.contains("permission"), "{result}");
    let enter = Some(KeyWithModifier::new(BareKey::Enter));
    screen.command_palette_handles_input(&enter, b"\r", false, CLIENT);
    let info = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        info.contains("No recorded history") && info.contains("Focus"),
        "{info}"
    );
    assert!(info.contains("! codex  needs input"), "{info}");
    let mut busy = agent.clone();
    busy.state = AgentState::Busy;
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(pane, Some(busy));
    let updated = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(updated.contains("● codex  working"), "{updated}");
    assert!(updated.contains("No recorded history"), "{updated}");
    let mut replacement = agent;
    replacement.session_id = Some("replacement".into());
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(pane, Some(replacement));
    screen.command_palette_handles_input(&enter, b"\r", false, CLIENT);
    let timeline = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(timeline.contains("Agent info"), "{timeline}");
    assert!(!timeline.contains("changed identity"), "{timeline}");
    // Search -> empty messages: Enter must not invoke Focus.
    palette_key(&mut screen, BareKey::Tab);
    palette_key(&mut screen, BareKey::Enter);
    // Messages -> prompt -> Focus. A stale draft must not reach the replacement.
    palette_key(&mut screen, BareKey::Tab);
    let draft = "private\nsecond\nthird\nfourth\nfifth\nreview changes";
    screen.command_palette_handles_input(&None, draft.as_bytes(), false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    let refused = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        refused.contains("changed identity")
            && refused.contains("Draft kept")
            && refused.contains("review changes"),
        "{refused}"
    );
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Tab)),
        b"\t",
        false,
        CLIENT,
    );
    screen.command_palette_handles_input(&enter, b"\r", false, CLIENT);
    let stale = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        stale.contains("changed identity") && stale.contains("Copy draft and stay"),
        "{stale}"
    );
    assert!(!stale.contains("Discard and focus"), "{stale}");
    palette_key(&mut screen, BareKey::Down);
    palette_key(&mut screen, BareKey::Enter);
    let writes: Vec<_> = receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ServerInstruction::ClipboardUpdate(clients) => Some(clients),
            _ => None,
        })
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].len(), 1);
    let encoded = base64::engine::general_purpose::STANDARD.encode(draft);
    assert!(writes[0][&CLIENT].contains(&format!("]52;c;{encoded}")));
    assert_eq!(copied_text(&plugins), [draft]);
    assert_eq!(
        screen.palette.palettes()[&CLIENT]
            .widget()
            .unsent_agent_prompt(),
        Some(draft)
    );
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Esc)),
        b"\x1b",
        false,
        CLIENT,
    );
    palette_key(&mut screen, BareKey::Esc); // After collapsing the expanded search, return.
    let restored = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(restored.contains("state:waiting"), "{restored}");
}

#[test]
fn archive_queries_discard_stale_replies_and_resume_cannot_be_submitted_twice() {
    use yinz_bus::command_palette::{
        AgentReply, ArchiveColumns, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            if matches!(
                request.action,
                yinz_bus::command_palette::AgentAction::Usage { .. }
            ) {
                continue;
            }
            break *request;
        }
    };
    let reply = |request: &yinz_bus::command_palette::AgentRequest, id: &str, label: &str| {
        Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(HistoryReply::Rows {
                archive: [(
                    id.into(),
                    ArchiveColumns {
                        provider: "codex".into(),
                        settings: Default::default(),
                        session: "dev_test".into(),
                        outcome: "Completed".into(),
                        age: "4h".into(),
                    },
                )]
                .into(),
                rows: vec![HistoryRow {
                    id: id.into(),
                    label: label.into(),
                    description: "dev_test · /tmp/my_dir".into(),
                    action: HistoryAction::Run {
                        id: id.into(),
                        from: None,
                        query: String::new(),
                    },
                }],
                status: "Partial results · Ended runs".into(),
            })),
        }
    };
    let enter = Some(KeyWithModifier::new(BareKey::Enter));
    palette_search(&mut screen, "Archived agents");
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let old = next();
    screen.command_palette_handles_input(&None, b"needle", false, CLIENT);
    let current = next();
    assert!(!old.active.load(std::sync::atomic::Ordering::Acquire));
    screen.plugin_palette_instruction(reply(&old, "run", "STALE ARCHIVE"));
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!snapshot.contains("STALE ARCHIVE"));
    screen.plugin_palette_instruction(reply(&current, "run", "[report]: /tmp/output"));
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    for field in [
        "Title",
        "Provider",
        "Session",
        "Outcome",
        "Age",
        "Sort and filter…",
        "Partial results",
        "[report]: /tmp/output",
    ] {
        assert!(snapshot.contains(field), "{field}: {snapshot}");
    }
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Down)),
        b"",
        false,
        CLIENT,
    );
    let selected = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(selected.contains("dev_test · /tmp/my_dir"), "{selected}");
    // Changing the filter resets selection even if the run still matches.
    screen.command_palette_handles_input(&None, b" provider:codex", false, CLIENT);
    screen.plugin_palette_instruction(reply(&next(), "run", "Report"));
    assert_eq!(
        selected_palette_entry(&screen).as_deref(),
        Some("history-filters")
    );
    palette_key(&mut screen, BareKey::Down);
    let selected_id = selected_palette_entry(&screen).unwrap();
    // A partial token can return ordinary text matches before the colon is typed.
    screen.command_palette_handles_input(&None, b" sort", false, CLIENT);
    screen.plugin_palette_instruction(reply(&next(), "other", "Other"));
    assert_eq!(
        selected_palette_entry(&screen).as_deref(),
        Some("history-filters")
    );
    screen.command_palette_handles_input(&None, b":title", false, CLIENT);
    let sorted = next();
    screen.plugin_palette_instruction(reply(&current, "other", "STALE ARCHIVE"));
    screen.plugin_palette_instruction(reply(&sorted, "run", "Report"));
    assert_eq!(selected_palette_entry(&screen), Some(selected_id));

    // A new order can put the selected run outside the result limit.
    for _ in "title".chars() {
        palette_key(&mut screen, BareKey::Backspace);
    }
    screen.command_palette_handles_input(&None, b"model", false, CLIENT);
    screen.plugin_palette_instruction(reply(&next(), "recorded", "Other"));
    assert_eq!(
        selected_palette_entry(&screen).as_deref(),
        Some("history-filters")
    );
    palette_key(&mut screen, BareKey::Down);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let details = next();
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: details.opening,
        step: details.step,
        reply: Ok(AgentReply::History(history_run(vec![HistoryRow {
            id: "resume".into(),
            label: "Resume".into(),
            description: String::new(),
            action: HistoryAction::Resume {
                id: "recorded".into(),
            },
        }]))),
    });
    palette_key(&mut screen, BareKey::Tab); // Search -> messages.
    palette_key(&mut screen, BareKey::Tab); // Messages -> Resume.
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let submitted = next();
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Esc)),
        b"",
        false,
        CLIENT,
    );
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("may still complete"), "{snapshot}");
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    assert!(!submitted.active.load(std::sync::atomic::Ordering::Acquire));
    assert!(!rx
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
}

#[test]
fn history_live_run_id_updates_retarget_reads_and_reset_pagination() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, HistoryAction, HistoryRow, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for session_id in [None, Some("provider-session".to_owned())] {
        let mut screen = screen();
        let pane = PaneId::Terminal(TerminalId::new(1));
        let mut agent = AgentInfo {
            kind: "codex".into(),
            state: AgentState::Idle,
            source: AgentSource::Reported,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id,
            run_id: None,
        };
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent.clone()));
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                if matches!(
                    request.action,
                    yinz_bus::command_palette::AgentAction::Usage { .. }
                ) {
                    continue;
                }
                break *request;
            }
        };
        let (tick_tx, tick_rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tick_tx));
        palette_search(&mut screen, "provider:codex");
        screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Enter)),
            b"",
            false,
            CLIENT,
        );
        if agent.session_id.is_some() {
            let request = next();
            assert!(
                matches!(&request.action, AgentAction::History(HistoryAction::Run { id, .. }) if id == "codex:provider-session")
            );
            screen.plugin_palette_instruction(Instruction::AgentReply {
                client: CLIENT,
                opening: request.opening,
                step: request.step,
                reply: Ok(AgentReply::History(history_run(vec![HistoryRow {
                    id: "event:90".into(),
                    label: "Old event".into(),
                    description: String::new(),
                    action: HistoryAction::Event {
                        id: "codex:provider-session".into(),
                        revision: 90,
                    },
                }]))),
            });
        }
        palette_key(&mut screen, BareKey::Enter); // Expand Search.
        screen.command_palette_handles_input(&None, b"needle", false, CLIENT);
        let query = next();
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: query.opening,
            step: query.step,
            reply: Ok(AgentReply::History(history_run(vec![]))),
        });
        agent.run_id = Some("explicit-run".into());
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent));
        loop {
            let (instruction, _) = tick_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
                instruction
            {
                let Instruction::HistoryTick { generation, .. } = tick else {
                    unreachable!()
                };
                screen.plugin_palette_instruction(tick);
                if generation == 2 {
                    break;
                }
                assert!(!rx.try_iter().any(|(instruction, _)| matches!(
                    instruction,
                    PluginInstruction::PaletteAgent(_)
                )));
            }
        }
        let updated = next();
        assert!(
            matches!(&updated.action, AgentAction::History(HistoryAction::Run { id, from: None, query }) if id == "explicit-run" && query == "needle")
        );
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: updated.opening,
            step: updated.step,
            reply: Ok(AgentReply::History(history_run(vec![]))),
        });
        palette_key(&mut screen, BareKey::Esc);
        let cleared = next();
        assert!(
            matches!(&cleared.action, AgentAction::History(HistoryAction::Run { id, query, .. }) if id == "explicit-run" && query.is_empty())
        );
    }
}

#[test]
fn history_typing_preserves_pending_hit_and_event_replies() {
    use std::sync::atomic::Ordering;
    use yinz_bus::command_palette::{
        AgentReply, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };

    for action in [
        HistoryAction::Hit {
            id: "recorded".into(),
            revision: 7,
        },
        HistoryAction::Event {
            id: "recorded".into(),
            revision: 7,
        },
    ] {
        let mut screen = screen();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                if matches!(
                    request.action,
                    yinz_bus::command_palette::AgentAction::Usage { .. }
                ) {
                    continue;
                }
                break *request;
            }
        };
        let enter = Some(KeyWithModifier::new(BareKey::Enter));
        palette_search(&mut screen, "Archived agents");
        screen.command_palette_handles_input(&enter, b"", false, CLIENT);
        let search = next();
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: search.opening,
            step: search.step,
            reply: Ok(AgentReply::History(HistoryReply::Rows {
                archive: Default::default(),
                rows: vec![HistoryRow {
                    id: "result".into(),
                    label: "Result".into(),
                    description: String::new(),
                    action: action.clone(),
                }],
                status: String::new(),
            })),
        });
        screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Down)),
            b"",
            false,
            CLIENT,
        );
        screen.command_palette_handles_input(&enter, b"", false, CLIENT);
        let request = loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                if matches!(
                    request.action,
                    yinz_bus::command_palette::AgentAction::Usage { .. }
                ) {
                    continue;
                }
                break *request;
            }
        };
        palette_key(&mut screen, BareKey::Char('/'));
        palette_key(&mut screen, BareKey::Char('n'));
        assert!(request.active.load(Ordering::Acquire));
        screen.command_palette_handles_input(&None, b"eedle", false, CLIENT);
        assert!(request.active.load(Ordering::Acquire));
        let loading = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(loading.contains("Loading"), "{loading}");
        let reply = match action {
            HistoryAction::Hit { .. } => history_run(vec![HistoryRow {
                id: "event:7".into(),
                label: "Loaded history content".into(),
                description: String::new(),
                action: HistoryAction::Event {
                    id: "recorded".into(),
                    revision: 7,
                },
            }]),
            _ => HistoryReply::Reader {
                header: "Event".into(),
                markdown: "Loaded history content with needle".into(),
                tool: String::new(),
            },
        };
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(reply)),
        });
        let loaded = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        if matches!(action, HistoryAction::Hit { .. }) {
            use yinz_bus::command_palette::AgentAction;
            assert!(
                loaded.contains("Searching history") && !loaded.contains("Loaded history content"),
                "{loaded}"
            );
            palette_key(&mut screen, BareKey::Enter);
            palette_key(&mut screen, BareKey::Enter);
            let query = next();
            assert!(
                matches!(&query.action, AgentAction::History(HistoryAction::Run { id, query, .. })
                if id == "recorded" && query == "needle")
            );
            assert!(query.active.load(Ordering::Acquire));
            screen.plugin_palette_instruction(Instruction::AgentReply {
                client: CLIENT,
                opening: query.opening,
                step: query.step,
                reply: Ok(AgentReply::History(history_run(history_page_rows(
                    11..=11,
                    false,
                    None,
                )))),
            });
            let results = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                results.contains("Enter Context") && results.contains("Event 11"),
                "{results}"
            );
            palette_key(&mut screen, BareKey::Enter);
            assert!(matches!(
                next().action,
                AgentAction::History(HistoryAction::Hit { revision: 11, .. })
            ));
            continue;
        }
        assert!(loaded.contains("Loaded history content"), "{loaded}");
        assert!(!loaded.contains("Loading"), "{loaded}");
        assert!(
            loaded.contains("Find source") && loaded.contains("1/1"),
            "{loaded}"
        );
        palette_key(&mut screen, BareKey::Char('x'));
        let edited = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            edited.contains("needlex") && edited.contains("No matches"),
            "{edited}"
        );
        palette_key(&mut screen, BareKey::Esc);
        let restored = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            restored.contains("Loaded history content") && !restored.contains("Find source"),
            "{restored}"
        );
    }
}

#[test]
fn history_poll_generations_reject_ticks_after_search_refresh_and_event_return() {
    use yinz_bus::command_palette::{
        AgentReply, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let mut screen = screen();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some("session".into()),
                run_id: Some("run".into()),
            }),
        );
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            if matches!(
                request.action,
                yinz_bus::command_palette::AgentAction::Usage { .. }
            ) {
                continue;
            }
            break *request;
        }
    };
    let (tx, ticks) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    let next_tick = || loop {
        let (instruction, _) = ticks.recv_timeout(Duration::from_secs(5)).unwrap();
        if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
            instruction
        {
            break tick;
        }
    };
    let reply = |request: &yinz_bus::command_palette::AgentRequest| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(history_run(vec![
            HistoryRow {
                id: "latest".into(),
                label: "Latest / Refresh".into(),
                description: String::new(),
                action: HistoryAction::Run {
                    id: "run".into(),
                    from: None,
                    query: String::new(),
                },
            },
            HistoryRow {
                id: "event:1".into(),
                label: "Event".into(),
                description: String::new(),
                action: HistoryAction::Event {
                    id: "run".into(),
                    revision: 1,
                },
            },
        ]))),
    };
    palette_search(&mut screen, "provider:codex");
    let enter = Some(KeyWithModifier::new(BareKey::Enter));
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    screen.plugin_palette_instruction(reply(&next()));
    let mut obsolete = vec![next_tick()];
    for operation in ["search", "refresh", "event"] {
        if operation == "search" {
            palette_key(&mut screen, BareKey::Enter); // Expand Search.
            screen.command_palette_handles_input(&None, b"needle", false, CLIENT);
        } else {
            if operation == "refresh" {
                // Search -> messages -> prompt -> Focus -> Latest / Refresh.
                for key in [BareKey::Tab, BareKey::Tab, BareKey::Tab, BareKey::Right] {
                    palette_key(&mut screen, key);
                }
            }
            screen.command_palette_handles_input(&enter, b"", false, CLIENT);
        }
        let request = next();
        if operation == "event" {
            screen.plugin_palette_instruction(Instruction::AgentReply {
                client: CLIENT,
                opening: request.opening,
                step: request.step,
                reply: Ok(AgentReply::History(HistoryReply::Reader {
                    header: "Event".into(),
                    markdown: "Event detail".into(),
                    tool: String::new(),
                })),
            });
            // The event reader must not reload during a local find, even if
            // a tick arrives for this view. Esc restores the event first.
            let view = screen.palette.palettes()[&CLIENT].widget().view();
            palette_key(&mut screen, BareKey::Char('/'));
            screen.command_palette_handles_input(&None, b"detail", false, CLIENT);
            for generation in 0..=1 {
                let tick = Instruction::HistoryTick {
                    client: CLIENT,
                    opening: request.opening,
                    view,
                    generation,
                };
                screen.plugin_palette_instruction(tick.clone());
                obsolete.push(tick);
            }
            palette_key(&mut screen, BareKey::Esc);
            assert_eq!(screen.palette.palettes()[&CLIENT].widget().view(), view);
            screen.command_palette_handles_input(
                &Some(KeyWithModifier::new(BareKey::Esc)),
                b"",
                false,
                CLIENT,
            );
            screen.plugin_palette_instruction(reply(&next()));
        } else {
            screen.plugin_palette_instruction(reply(&request));
        }
        for tick in &obsolete {
            screen.plugin_palette_instruction(tick.clone());
        }
        assert!(!rx
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
        // Wait for the replacement timer before checking the archive channel, so a
        // wrongly accepted tick has time to pass the request debounce.
        let current = next_tick();
        assert!(!rx
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
        screen.plugin_palette_instruction(current.clone());
        let request = next();
        // A consumed generation cannot launch a second request after this reply.
        screen.plugin_palette_instruction(reply(&request));
        obsolete.push(current);
        for tick in &obsolete {
            screen.plugin_palette_instruction(tick.clone());
        }
        obsolete.push(next_tick());
        assert!(!rx
            .try_iter()
            .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
    }
}

#[test]
fn archive_filter_forms_preserve_literal_search_text() {
    use yinz_bus::command_palette::{
        query::{AgentQuery, ARCHIVE_FIELDS},
        AgentAction, AgentReply, HistoryAction, HistoryReply, Instruction,
    };
    let mut screen = screen();
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            if matches!(
                request.action,
                yinz_bus::command_palette::AgentAction::Usage { .. }
            ) {
                continue;
            }
            break *request;
        }
    };
    let reply = |request: &yinz_bus::command_palette::AgentRequest| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(HistoryReply::Rows {
            archive: Default::default(),
            rows: vec![],
            status: String::new(),
        })),
    };
    palette_search(&mut screen, "Archived agents");
    palette_key(&mut screen, BareKey::Enter);
    let initial = next();
    screen.plugin_palette_instruction(reply(&initial));
    let input = r#""hello provider:codex" provider:claude"#;
    screen.command_palette_handles_input(&None, input.as_bytes(), false, CLIENT);
    let request = next();
    screen.plugin_palette_instruction(reply(&request));
    let mut expected = AgentQuery::parse(input, ARCHIVE_FIELDS).unwrap();
    for text in [
        None,
        Some("provider:codex"),
        Some("  café \"quoted\" C:\\work\\  "),
    ] {
        // Filters is the first archive action. Opening it preserves the existing query.
        palette_key(&mut screen, BareKey::Enter);
        if let Some(text) = text {
            screen.command_palette_handles_input(
                &Some(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
                &[],
                false,
                CLIENT,
            );
            screen.command_palette_handles_input(&None, text.as_bytes(), false, CLIENT);
            expected.text = text.into();
        }
        // Up wraps from Search to Apply; the first iteration applies without edits.
        palette_key(&mut screen, BareKey::Up);
        palette_key(&mut screen, BareKey::Enter);
        let request = next();
        let AgentAction::History(HistoryAction::Search(query)) = &request.action else {
            panic!("expected archive search")
        };
        assert_eq!(query, &expected);
        screen.plugin_palette_instruction(reply(&request));
    }
}

#[test]
fn modal_overlay_placement_keeps_its_tab_and_only_focuses_its_requester() {
    use yinz_types::data::OverlayPlacement;
    for switched in [false, true] {
        let mut screen = screen();
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        let destination = TabId::new(0);
        let original = screen.core.tabs[&destination].get_active_pane_id(other);
        if switched {
            new_tab(&mut screen, 2, TabId::new(1));
        }
        let requester_tab = screen.core.active_tab_ids[&CLIENT];
        let requester_focus = screen.core.tabs[&requester_tab].get_active_pane_id(CLIENT);
        let editor = PaneId::Terminal(TerminalId::new(9));
        screen
            .place_new_pane(
                NewPaneRequest {
                    initial_pane_title: Some("Editor".into()),
                    new_pane_placement: NewPanePlacement::Overlay(OverlayPlacement::modal(None)),
                    ..new_pane_request(
                        editor,
                        ClientTabIndexOrPaneId::TabIndexForClient(destination, CLIENT),
                    )
                },
                &mut super::super::thread_main::PendingEvents::default(),
            )
            .unwrap();
        assert!(screen.core.tabs[&destination].has_pane_with_pid(&editor));
        assert_eq!(screen.core.active_tab_ids[&CLIENT], requester_tab);
        assert_eq!(screen.core.active_tab_ids[&other], destination);
        assert_eq!(
            screen.core.tabs[&destination].get_active_pane_id(other),
            original
        );
        assert_eq!(
            screen.core.tabs[&requester_tab].get_active_pane_id(CLIENT),
            if switched {
                requester_focus
            } else {
                Some(editor)
            }
        );
    }
}

#[test]
fn palette_rename_keeps_raw_title() {
    let mut screen = screen();
    let pane = PaneId::Terminal(TerminalId::new(1));
    screen.with_pane(pane, |pane| {
        pane.terminal_mut()
            .unwrap()
            .set_title_prefix(Some("project:branch".into()));
        pane.update_name("shell");
    });
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let actions = palette_actions_receiver(&mut screen);
    palette_search(&mut screen, "Rename pane");
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(
        enqueued_palette_action(&actions),
        Action::RenamePaneByPaneId {
            pane_id: Some(pane),
            name: b"shell".to_vec()
        }
    );

    palette_search(&mut screen, "Close pane");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        frame.contains("Close [1] project:branch: shell?"),
        "{frame}"
    );
}

#[test]
fn warp_palette_uses_peer_display_titles_and_falls_back_for_old_metadata() {
    for display_title in [None, Some("host project:branch: shell".to_owned())] {
        let mut screen = screen();
        let source = warp_peer(&mut screen, "warp-peer");
        let peer = screen.core.peer_sessions_cache.get_mut(&source).unwrap();
        for pane in peer.panes.panes.values_mut().flatten() {
            pane.title = "shell".into();
            pane.display_title = display_title.clone();
        }
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        palette_search(&mut screen, "Warp pane");
        palette_key(&mut screen, BareKey::Enter);
        palette_key(&mut screen, BareKey::Enter);
        screen.command_palette_handles_input(&None, b"terminal_1", false, CLIENT);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let title = display_title.as_deref().unwrap_or("shell");
        assert!(frame.contains(&format!("› [1] {title}")), "{frame}");
    }
}

fn theme_screen() -> Screen {
    let mut screen = screen();
    let mut alpha = screen.core.style.colors;
    alpha.text_unselected.background = yinz_types::colors::PaletteColor::Rgb((20, 30, 40));
    let mut beta = alpha;
    beta.text_unselected.background = yinz_types::colors::PaletteColor::Rgb((220, 230, 240));
    screen.core.themes =
        std::collections::BTreeMap::from([("alpha".into(), alpha), ("beta".into(), beta)]);
    screen.core.terminal_themes.insert(
        "alpha".into(),
        yinz_types::style::TerminalTheme {
            foreground: (1, 2, 3),
            background: (4, 5, 6),
            ansi: [(7, 8, 9); 16],
        },
    );
    screen.core.theme_name = Some("beta".into());
    screen.repaint_theme(beta, None).unwrap();
    screen
}

fn open_themes(screen: &mut Screen) {
    palette_search(screen, "Change theme");
    palette_key(screen, BareKey::Enter);
}

#[test]
fn native_theme_form_preserves_literal_name_and_saves_raw_value() {
    let mut screen = theme_screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let name = "**theme**_[name]";
    screen.core.themes =
        std::collections::BTreeMap::from([(name.into(), screen.core.style.colors)]);
    open_themes(&mut screen);
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains(&format!("Apply theme {name}")), "{frame}");
    palette_key(&mut screen, BareKey::Enter);
    assert!(receiver.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ServerInstruction::SavePaletteTheme { name: saved, permanent: false, .. } if saved == name
    )));
}

#[test]
fn a_theme_page_has_a_button_for_each_place_to_save_it() {
    for (down, saved) in [(0, false), (1, true)] {
        let mut screen = theme_screen();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        open_themes(&mut screen);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Enter Choose"), "{frame}");
        palette_key(&mut screen, BareKey::Enter);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        for button in ["[ Apply to this session ]", "[ Save permanently ]"] {
            assert!(frame.contains(button), "{frame}");
        }
        assert!(!frame.contains("Destination"), "{frame}");
        for _ in 0..down {
            palette_key(&mut screen, BareKey::Down);
        }
        palette_key(&mut screen, BareKey::Enter);
        let permanent: Vec<_> = receiver
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::SavePaletteTheme { permanent, .. } => Some(permanent),
                _ => None,
            })
            .collect();
        assert_eq!(permanent, [saved]);
    }
}

#[test]
fn theme_preview_initial_selection_filter_empty_and_cancel() {
    let mut screen = theme_screen();
    let receiver = screen_wired_to_server(&mut screen);
    let original = screen.core.style.colors;
    assert_eq!(screen.core.style.terminal, None);
    open_themes(&mut screen);
    assert_eq!(screen.core.style.colors, original);
    palette_key(&mut screen, BareKey::Up);
    assert_eq!(
        screen.core.style.terminal,
        Some(screen.core.terminal_themes["alpha"])
    );
    assert_eq!(screen.core.style.colors, screen.core.themes["alpha"]);
    assert_eq!(
        screen.core.default_mode_info.style.colors,
        screen.core.themes["alpha"]
    );
    screen.command_palette_handles_input(&None, b"missing", false, CLIENT);
    assert_eq!(screen.core.style.colors, original);
    palette_key(&mut screen, BareKey::Esc);
    assert!(screen.palette.theme_preview_client().is_none());
    assert_eq!(screen.core.style.terminal, None);
    assert_eq!(screen.core.style.colors, original);
    assert!(!receiver
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, ServerInstruction::SavePaletteTheme { .. })));
}

#[test]
fn theme_preview_excludes_other_clients_and_restores_latest_host_report() {
    use yinz_types::style::HostTerminalThemeMode;
    let mut screen = theme_screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.core.host_theme_dark_styling = Some(screen.core.themes["alpha"]);
    screen.core.host_theme_light_styling = Some(screen.core.themes["beta"]);
    screen
        .update_host_terminal_theme_mode(HostTerminalThemeMode::Light)
        .unwrap();
    open_themes(&mut screen);
    screen.toggle_command_palette(other);
    screen.command_palette_handles_input(&None, b"Change theme", false, other);
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Enter)),
        &[],
        false,
        other,
    );
    let snapshot = render_frame_into(&mut screen, &receiver, other, &mut grid);
    assert!(
        snapshot.contains("Theme picker is open in another client"),
        "{snapshot}"
    );
    assert_eq!(screen.palette.theme_preview_client().unwrap(), CLIENT);
    screen
        .update_host_terminal_theme_mode(HostTerminalThemeMode::Dark)
        .unwrap();
    assert_eq!(screen.core.style.colors, screen.core.themes["beta"]);
    screen.close_command_palette(CLIENT);
    assert_eq!(screen.core.style.colors, screen.core.themes["alpha"]);
    assert_eq!(
        screen.core.mode_info[&other].style.colors,
        screen.core.themes["alpha"]
    );
}

#[test]
fn theme_preview_disconnect_reload_and_failed_save() {
    let mut screen = theme_screen();
    let receiver = screen_wired_to_server(&mut screen);
    open_themes(&mut screen);
    palette_key(&mut screen, BareKey::Up);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Right);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    let request = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ServerInstruction::SavePaletteTheme { request, name, .. } => {
                assert_eq!(name, "alpha");
                Some(request)
            },
            _ => None,
        })
        .unwrap();
    screen.palette_theme_saved(CLIENT, uuid::Uuid::new_v4(), Ok("Theme: other".into()));
    assert!(screen.palette.theme_preview_client().is_some());
    screen.palette_theme_saved(CLIENT, request, Err("disk is read-only".into()));
    let mut grid = grid_for_render_snapshot(SIZE);
    let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(snapshot.contains("disk is read-only"), "{snapshot}");
    palette_key(&mut screen, BareKey::Enter);
    let retry = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ServerInstruction::SavePaletteTheme { request, .. } => Some(request),
            _ => None,
        })
        .unwrap();
    assert_ne!(retry, request);
    screen.palette_theme_saved(CLIENT, retry, Err("still read-only".into()));
    assert_eq!(screen.core.style.colors, screen.core.themes["beta"]);
    assert_eq!(screen.core.style.terminal, None);
    palette_key(&mut screen, BareKey::Esc);
    assert_eq!(screen.core.style.colors, screen.core.themes["beta"]);
    screen.close_command_palette(CLIENT);
    open_themes(&mut screen);
    palette_key(&mut screen, BareKey::Up);
    let mut config = test_screen_config();
    config.theme = Styling::default();
    screen
        .reconfigure(config, Keybinds::default(), CLIENT)
        .unwrap();
    assert!(screen.palette.theme_preview_client().is_none());
    assert_eq!(screen.core.style.colors, Styling::default());
    screen.core.themes.insert("one".into(), Styling::default());
    open_themes(&mut screen);
    screen.remove_client(CLIENT).unwrap();
    assert!(screen.palette.theme_preview_client().is_none());
}

#[test]
fn theme_preview_mouse_selection_toggle_and_outside_click_restore() {
    for outside_click in [false, true] {
        let mut screen = theme_screen();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        open_themes(&mut screen);
        let snapshot = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let row = snapshot
            .lines()
            .position(|line| line.contains("alpha"))
            .unwrap();
        let col = snapshot.lines().nth(row).unwrap().find("alpha").unwrap();
        screen.command_palette_handles_mouse(
            &MouseEvent::new_left_press_event(Position::new(row as i32, col as u16)),
            CLIENT,
        );
        screen.command_palette_handles_mouse(
            &MouseEvent::new_left_release_event(Position::new(row as i32, col as u16)),
            CLIENT,
        );
        assert_eq!(screen.core.style.colors, screen.core.themes["alpha"]);
        if outside_click {
            screen.command_palette_handles_mouse(
                &MouseEvent::new_left_press_event(Position::new(0, 0)),
                CLIENT,
            );
        } else {
            screen.toggle_command_palette(CLIENT);
        }
        assert!(screen.palette.theme_preview_client().is_none());
        assert_eq!(screen.core.style.colors, screen.core.themes["beta"]);
    }
}

#[test]
fn theme_preview_cancel_invalidates_queued_save() {
    let mut screen = theme_screen();
    let receiver = screen_wired_to_server(&mut screen);
    open_themes(&mut screen);
    palette_key(&mut screen, BareKey::Up);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    let cancelled = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ServerInstruction::SavePaletteTheme { cancelled, .. } => Some(cancelled),
            _ => None,
        })
        .unwrap();
    assert!(!cancelled.load(std::sync::atomic::Ordering::Acquire));
    palette_key(&mut screen, BareKey::Esc);
    assert!(cancelled.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(screen.core.style.colors, screen.core.themes["beta"]);
}

fn selected_palette_entry(screen: &Screen) -> Option<String> {
    screen
        .palette
        .palettes()
        .get(&CLIENT)
        .and_then(|state| state.widget().selected_entry())
        .map(|entry| entry.id.clone())
}

#[test]
fn theme_picker_preselects_active_theme_under_auto_pair_after_viewer_light_report() {
    use yinz_types::style::{HostTerminalThemeMode, TerminalTheme};
    let mut screen = screen();
    let block = |shade: u8| TerminalTheme {
        foreground: (shade, shade, shade),
        background: (shade, 0, 0),
        ansi: [(shade, 1, 1); 16],
    };
    let mut night = screen.core.style.colors;
    night.text_unselected.background = yinz_types::colors::PaletteColor::Rgb((17, 17, 17));
    let mut day = night;
    day.text_unselected.background = yinz_types::colors::PaletteColor::Rgb((238, 238, 238));
    let mut own = night;
    own.text_unselected.background = yinz_types::colors::PaletteColor::Rgb((90, 0, 90));
    screen.core.themes = std::collections::BTreeMap::from([
        ("day".into(), day),
        ("night".into(), night),
        ("own".into(), own),
    ]);
    screen.core.terminal_themes =
        std::collections::BTreeMap::from([("day".into(), block(200)), ("night".into(), block(10))]);
    screen.core.theme_dark_name = Some("night".into());
    screen.core.theme_light_name = Some("day".into());
    screen.core.host_theme_dark_styling = Some(night);
    screen.core.host_theme_light_styling = Some(day);
    screen
        .set_application_theme_config(yinz_config::screen_config::ApplicationThemeConfig {
            static_terminal: None,
            static_background: night.text_unselected.background,
            pair: Some((Some(block(10)), Some(block(200)))),
            explicit_theme_hue: None,
        })
        .unwrap();
    screen
        .update_host_terminal_theme_mode(HostTerminalThemeMode::Light)
        .unwrap();
    // Chrome follows the viewer, panes stay on the dark baseline block.
    assert_eq!(screen.core.style.colors, day);
    assert_eq!(screen.core.style.terminal, Some(block(10)));
    open_themes(&mut screen);
    assert_eq!(
        selected_palette_entry(&screen).as_deref(),
        Some("theme:day")
    );
    screen.close_command_palette(CLIENT);

    // A client reconfigured with its own static theme gets it preselected too.
    let mut config = test_screen_config();
    config.theme = own;
    config.theme_name = Some("own".into());
    config.themes = screen.core.themes.clone();
    config.terminal_themes = screen.core.terminal_themes.clone();
    screen
        .reconfigure(config, Keybinds::default(), CLIENT)
        .unwrap();
    assert_eq!(screen.core.style.colors, own);
    assert_eq!(screen.core.style.terminal, Some(block(10)));
    open_themes(&mut screen);
    assert_eq!(
        selected_palette_entry(&screen).as_deref(),
        Some("theme:own")
    );
}

fn history_run(
    mut rows: Vec<yinz_bus::command_palette::HistoryRow>,
) -> yinz_bus::command_palette::HistoryReply {
    use yinz_bus::command_palette::{HistoryAction, HistoryEvent, HistoryHeader, HistoryReply};
    let events: Vec<_> = rows
        .iter()
        .filter_map(|row| match row.action {
            HistoryAction::Event { revision, .. } => Some(HistoryEvent {
                range: None,
                revision,
                tool_calls: 0,
                created_at_ms: None,
                kind: "Message".into(),
                time: String::new(),
                markdown: row.label.clone(),
                truncated: false,
            }),
            _ => None,
        })
        .collect();
    let received = events
        .iter()
        .map(|e: &HistoryEvent| e.revision)
        .max()
        .unwrap_or(0);
    rows.push(yinz_bus::command_palette::HistoryRow {
        id: "received".into(),
        label: String::new(),
        description: String::new(),
        action: HistoryAction::Run {
            id: "run".into(),
            from: Some(received + 1),
            query: String::new(),
        },
    });
    HistoryReply::Run {
        header: HistoryHeader {
            name: "Recorded run".into(),
            ..Default::default()
        },
        suppressed_result_revisions: vec![],
        activity_ranges: vec![],
        events,
        rows,
        status: String::new(),
    }
}

#[test]
fn history_workers_refresh_retains_results_until_the_new_list_arrives() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            break *request;
        }
    };
    let reply = |request: &AgentRequest, worker: &str| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(HistoryReply::Rows {
            archive: Default::default(),
            rows: vec![HistoryRow {
                id: worker.into(),
                label: format!("Worker {worker}"),
                description: String::new(),
                action: HistoryAction::Conversation {
                    id: "run".into(),
                    worker: Some(worker.into()),
                    before: None,
                    after_revision: None,
                },
            }],
            status: "Workers".into(),
        })),
    };
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        None,
        Some(HistoryAction::Workers { id: "run".into() }),
    );
    screen.plugin_palette_instruction(reply(&next(), "alpha"));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Worker alpha"), "{frame}");
    let position = palette_text_position(&mut screen, CLIENT, "Refresh");
    screen.command_palette_handles_mouse(&MouseEvent::new_left_press_event(position), CLIENT);
    screen.command_palette_handles_mouse(&MouseEvent::new_left_release_event(position), CLIENT);
    palette_key(&mut screen, BareKey::Enter); // Picker clicks select; Enter activates.
    let pending = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(pending.contains("Worker alpha"), "{pending}");
    let refresh = next();
    assert!(matches!(
        &refresh.action,
        AgentAction::History(HistoryAction::Workers { id }) if id == "run"
    ));
    screen.plugin_palette_instruction(reply(&refresh, "bravo"));
    let refreshed = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(refreshed.contains("Worker bravo"), "{refreshed}");
    assert!(!refreshed.contains("Worker alpha"), "{refreshed}");
}

#[test]
fn history_workers_picker_opens_selected_conversation_and_restores_parent() {
    history_workers_picker_case(false);
}

#[test]
fn history_live_workers_picker_keeps_polling_the_selected_conversation() {
    history_workers_picker_case(true);
}

fn history_workers_picker_case(live: bool) {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = screen();
    if live {
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                PaneId::Terminal(TerminalId::new(1)),
                Some(AgentInfo {
                    kind: "codex".into(),
                    state: AgentState::Idle,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    wait_reason: None,
                    wait_needs_a_person: false,
                    cwd: None,
                    session_id: Some("session".into()),
                    run_id: Some("run".into()),
                }),
            );
    }
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && matches!(request.action, AgentAction::History(_))
        {
            break *request;
        }
    };
    let (tx, ticks) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    let reply = |request: &AgentRequest, history| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(history)),
    };
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        screen.live_palette_agents().pop(),
        Some(HistoryAction::Run {
            id: "run".into(),
            from: None,
            query: String::new(),
        }),
    );
    screen.plugin_palette_instruction(reply(
        &next(),
        history_run(vec![
            HistoryRow {
                id: "event:1".into(),
                label: "Parent message".into(),
                description: String::new(),
                action: HistoryAction::Event {
                    id: "run".into(),
                    revision: 1,
                },
            },
            HistoryRow {
                id: "workers".into(),
                label: "Workers…".into(),
                description: String::new(),
                action: HistoryAction::Workers { id: "run".into() },
            },
        ]),
    ));
    let parent = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(parent.contains("Parent message"), "{parent}");
    palette_key(&mut screen, BareKey::Tab); // Search -> messages.
    palette_key(&mut screen, BareKey::Tab); // Messages -> prompt (live) or Workers.
    if live {
        palette_key(&mut screen, BareKey::Tab); // Prompt -> Focus.
        palette_key(&mut screen, BareKey::Right); // Focus -> Workers.
    }
    let parent = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    palette_key(&mut screen, BareKey::Enter);
    let workers = next();
    assert!(matches!(
        &workers.action,
        AgentAction::History(HistoryAction::Workers { id }) if id == "run"
    ));
    screen.plugin_palette_instruction(reply(
        &workers,
        HistoryReply::Rows {
            archive: Default::default(),
            rows: ["alpha", "bravo"]
                .into_iter()
                .map(|worker| HistoryRow {
                    id: worker.into(),
                    label: format!("Worker {worker}"),
                    description: String::new(),
                    action: HistoryAction::Conversation {
                        id: "run".into(),
                        worker: Some(worker.into()),
                        before: None,
                        after_revision: None,
                    },
                })
                .collect(),
            status: "Workers".into(),
        },
    ));
    let picker = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(picker.contains("Worker alpha"), "{picker}");
    assert!(picker.contains("Worker bravo"), "{picker}");
    palette_key(&mut screen, BareKey::Down);
    palette_key(&mut screen, BareKey::Enter);
    let conversation = next();
    palette_key(&mut screen, BareKey::Char('p'));
    assert!(screen.palette.palettes()[&CLIENT]
        .widget()
        .agent_prompt_text()
        .is_none());
    assert!(matches!(
        &conversation.action,
        AgentAction::History(HistoryAction::Conversation {
            id,
            worker: Some(worker),
            before: None,
            after_revision: None,
        }) if id == "run" && worker == "bravo"
    ));
    screen.plugin_palette_instruction(reply(
        &conversation,
        history_run(vec![
            HistoryRow {
                id: "resume".into(),
                label: "Resume".into(),
                description: String::new(),
                action: HistoryAction::Resume { id: "run".into() },
            },
            HistoryRow {
                id: "event:2".into(),
                label: "Worker message".into(),
                description: String::new(),
                action: HistoryAction::Event {
                    id: "run".into(),
                    revision: 2,
                },
            },
        ]),
    ));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Worker message"), "{frame}");
    assert!(!frame.contains("Resume"), "{frame}");
    assert!(
        frame.contains("Worker bravo") && frame.contains("Read only"),
        "{frame}"
    );
    palette_key(&mut screen, BareKey::Char('p'));
    assert!(screen.palette.palettes()[&CLIENT]
        .widget()
        .agent_prompt_text()
        .is_none());
    if live {
        let worker_view = screen.palette.palettes()[&CLIENT].widget().view();
        loop {
            let (instruction, _) = ticks.recv_timeout(Duration::from_secs(5)).unwrap();
            if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { view, .. }) =
                instruction
                && view == worker_view
            {
                screen.plugin_palette_instruction(tick);
                break;
            }
        }
        let poll = next();
        assert!(matches!(
            &poll.action,
            AgentAction::History(HistoryAction::Conversation {
                id,
                worker: Some(worker),
                before: None,
                after_revision: Some(3),
            }) if id == "run" && worker == "bravo"
        ));
        screen.plugin_palette_instruction(reply(
            &poll,
            history_run(vec![HistoryRow {
                id: "event:3".into(),
                label: "Updated worker message".into(),
                description: String::new(),
                action: HistoryAction::Event {
                    id: "run".into(),
                    revision: 3,
                },
            }]),
        ));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Updated worker message"), "{frame}");
        assert!(!frame.contains("Parent message"), "{frame}");
    }
    palette_key(&mut screen, BareKey::Esc);
    let restored = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(restored.contains("Worker alpha"), "{restored}");
    assert!(restored.contains("Worker bravo"), "{restored}");
    palette_key(&mut screen, BareKey::Esc);
    assert_eq!(
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        parent
    );
}

#[test]
fn history_navigation_keeps_live_target_only_for_the_current_run() {
    use yinz_bus::command_palette::{
        query::AgentQuery, AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply,
        HistoryRow, Instruction,
    };
    use yinz_types::agent::{history::Range, AgentInfo, AgentSource, AgentState};

    let range = Range {
        start: None,
        end: None,
        worker: Some("worker".into()),
    };
    for action in [
        HistoryAction::Tools {
            id: "run".into(),
            range: range.clone(),
            before: None,
        },
        HistoryAction::Run {
            id: "previous".into(),
            from: None,
            query: String::new(),
        },
        HistoryAction::Search(AgentQuery::default()),
    ] {
        let keeps_live = matches!(action, HistoryAction::Tools { .. });
        let mut screen = screen();
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                PaneId::Terminal(TerminalId::new(1)),
                Some(AgentInfo {
                    kind: "codex".into(),
                    state: AgentState::Idle,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    wait_reason: None,
                    wait_needs_a_person: false,
                    cwd: None,
                    session_id: Some("session".into()),
                    run_id: Some("run".into()),
                }),
            );
        screen.with_pane(PaneId::Terminal(TerminalId::new(1)), |pane| {
            pane.terminal_mut()
                .unwrap()
                .set_session_usage(yinz_types::agent::SessionUsage::parse(
                    r#"{"total_tokens":321}"#,
                ));
        });
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let (tx, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction
                && matches!(request.action, AgentAction::History(_))
            {
                break *request;
            }
        };
        let reply = |request: &AgentRequest, history| Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history)),
        };
        screen.toggle_command_palette(CLIENT);
        screen.open_palette_history(CLIENT, screen.live_palette_agents().pop(), None);
        screen.plugin_palette_instruction(reply(
            &next(),
            history_run(vec![HistoryRow {
                id: "navigate".into(),
                label: "Open history".into(),
                description: String::new(),
                action: action.clone(),
            }]),
        ));
        let previous = matches!(action, HistoryAction::Run { .. });
        if previous {
            palette_key(&mut screen, BareKey::Char('p'));
            screen.command_palette_handles_input(&None, b"parent\ndraft", false, CLIENT);
        }
        let position = palette_text_position(&mut screen, CLIENT, "Open history");
        screen.command_palette_handles_mouse(&MouseEvent::new_left_press_event(position), CLIENT);
        screen.command_palette_handles_mouse(&MouseEvent::new_left_release_event(position), CLIENT);
        let child = next();
        let history = if matches!(action, HistoryAction::Search(_)) {
            HistoryReply::Rows {
                archive: Default::default(),
                rows: vec![],
                status: String::new(),
            }
        } else if previous {
            history_run(vec![HistoryRow {
                id: "resume".into(),
                label: "Resume".into(),
                description: String::new(),
                action: HistoryAction::Resume {
                    id: "previous".into(),
                },
            }])
        } else {
            history_run(vec![])
        };
        screen.plugin_palette_instruction(reply(&child, history));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(!frame.contains("Tokens: 321"), "{action:?}: {frame}");
        if keeps_live {
            palette_key(&mut screen, BareKey::Char('d'));
            let details = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                details.contains("Reader") && !details.contains("Tokens: 321"),
                "{details}"
            );
            palette_key(&mut screen, BareKey::Esc);
        }
        assert_eq!(frame.contains("Focus"), keeps_live, "{action:?}: {frame}");
        let view = screen.palette.palettes()[&CLIENT].widget().view();
        // A successful live reply schedules generation 1; an archived view stays at 0.
        for generation in 0..=1 {
            screen.plugin_palette_instruction(Instruction::HistoryTick {
                client: CLIENT,
                opening: child.opening,
                view,
                generation,
            });
        }
        if previous {
            palette_key(&mut screen, BareKey::Tab);
            palette_key(&mut screen, BareKey::Tab);
            for choice in [None, Some(BareKey::Down), Some(BareKey::Up)] {
                palette_key(&mut screen, BareKey::Enter);
                let warning = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
                assert!(
                    warning.contains("Copy draft and stay")
                        && warning.contains("Discard and resume"),
                    "{warning}"
                );
                if let Some(key) = choice {
                    palette_key(&mut screen, key);
                }
                palette_key(&mut screen, BareKey::Enter);
                assert_eq!(
                    screen.palette.palettes()[&CLIENT]
                        .widget()
                        .unsent_agent_prompt(),
                    Some("parent\ndraft")
                );
                if choice == Some(BareKey::Up) {
                    assert!(
                        matches!(next().action, AgentAction::History(HistoryAction::Resume { id }) if id == "previous")
                    );
                } else {
                    assert!(!requests.try_iter().any(|(instruction, _)| matches!(instruction,
                        PluginInstruction::PaletteAgent(request) if matches!(request.action, AgentAction::History(HistoryAction::Resume { .. })))));
                }
            }
        }
        if keeps_live {
            let poll = next();
            assert!(matches!(&poll.action,
                AgentAction::History(HistoryAction::Tools { id, range: actual, before: None })
                    if id == "run" && actual == &range));
        }
        assert!(
            !requests.try_iter().any(|(instruction, _)| matches!(
                instruction,
                PluginInstruction::PaletteAgent(request)
                    if matches!(request.action, AgentAction::History(_))
            )),
            "unexpected history request after {action:?}"
        );
    }
}

#[test]
fn history_tool_navigation_remains_visible_and_pages_with_the_original_range() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };
    use yinz_types::agent::history::{Cursor, Range};
    let mut screen = screen();
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            break *request;
        }
    };
    let reply = |request: &AgentRequest, history| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(history)),
    };
    let range = Range {
        start: None,
        end: None,
        worker: Some("worker".into()),
    };
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        None,
        Some(HistoryAction::Conversation {
            id: "run".into(),
            worker: range.worker.clone(),
            before: None,
            after_revision: None,
        }),
    );
    let mut conversation = history_run(history_page_rows(1..=1, false, None));
    if let HistoryReply::Run { events, rows, .. } = &mut conversation {
        events[0].range = Some(range.clone());
        events[0].kind = "tools".into();
        rows.push(HistoryRow {
            id: "tools".into(),
            label: "Tools…".into(),
            description: String::new(),
            action: HistoryAction::Tools {
                id: "run".into(),
                range: range.clone(),
                before: None,
            },
        });
    }
    screen.plugin_palette_instruction(reply(&next(), conversation));
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Tools…"), "{frame}");
    palette_key(&mut screen, BareKey::Tab); // Search -> events.
    palette_key(&mut screen, BareKey::Tab); // Events -> Tools… (skip tool-event action).
    palette_key(&mut screen, BareKey::Enter);
    let tools = next();
    assert!(matches!(&tools.action,
        AgentAction::History(HistoryAction::Tools { range: actual, before: None, .. }) if actual == &range));
    let cursor = Cursor {
        created_at_ms: None,
        revision: 31,
    };
    let mut rows = history_page_rows(31..=60, false, None);
    rows.push(HistoryRow {
        id: "earlier".into(),
        label: "Load earlier messages".into(),
        description: String::new(),
        action: HistoryAction::Tools {
            id: "run".into(),
            range: range.clone(),
            before: Some(cursor),
        },
    });
    screen.plugin_palette_instruction(reply(&tools, history_run(rows)));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Load earlier messages"), "{frame}");
    palette_key(&mut screen, BareKey::Tab);
    palette_key(&mut screen, BareKey::Tab);
    palette_key(&mut screen, BareKey::Enter);
    let older = next();
    assert!(matches!(&older.action,
        AgentAction::History(HistoryAction::Tools { range: actual, before: Some(actual_cursor), .. })
            if actual == &range && *actual_cursor == cursor));
    screen.plugin_palette_instruction(reply(
        &older,
        history_run(history_page_rows(1..=30, false, None)),
    ));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!frame.contains("Load earlier messages"), "{frame}");
    palette_key(&mut screen, BareKey::Home);
    palette_key(&mut screen, BareKey::Enter);
    assert!(matches!(
        next().action,
        AgentAction::History(HistoryAction::Event { revision: 1, .. })
    ));
}

#[test]
fn history_tool_activity_search_restores_range_and_cursor() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, Instruction,
    };
    use yinz_types::agent::history::{Cursor, Range};

    for worker in [None, Some("worker")] {
        let mut screen = screen();
        let (tx, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                break *request;
            }
        };
        let reply = |request: &AgentRequest, rows| Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history_run(rows))),
        };
        let range = Range {
            start: Some(Cursor {
                created_at_ms: Some(10),
                revision: 10,
            }),
            end: Some(Cursor {
                created_at_ms: Some(90),
                revision: 90,
            }),
            worker: worker.map(str::to_owned),
        };
        let cursor = Cursor {
            created_at_ms: Some(60),
            revision: 60,
        };
        let action = HistoryAction::Tools {
            id: "run".into(),
            range: range.clone(),
            before: Some(cursor),
        };
        screen.toggle_command_palette(CLIENT);
        screen.open_palette_history(CLIENT, None, Some(action.clone()));
        let tools = next();
        assert!(matches!(&tools.action,
            AgentAction::History(HistoryAction::Tools { id, range: actual, before: Some(before) })
                if id == "run" && actual == &range && *before == cursor));
        screen.plugin_palette_instruction(reply(&tools, history_page_rows(31..=59, false, None)));
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let loaded = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(loaded.contains("Search"), "{loaded}");
        palette_key(&mut screen, BareKey::Enter);
        screen.command_palette_handles_input(&None, b"needle", false, CLIENT);
        let search = next();
        assert!(matches!(&search.action,
            AgentAction::History(HistoryAction::Run { id, from: None, query })
                if id == "run" && query == "needle"));
        screen.plugin_palette_instruction(reply(&search, vec![]));
        palette_key(&mut screen, BareKey::Esc);
        let restored = next();
        assert!(matches!(&restored.action,
            AgentAction::History(HistoryAction::Tools { id, range: actual, before: Some(before) })
                if id == "run" && actual == &range && *before == cursor));
        screen
            .plugin_palette_instruction(reply(&restored, history_page_rows(31..=59, false, None)));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Event 59"), "{frame}");
    }
}

#[test]
fn history_latest_from_archived_hit_can_backfill_the_whole_conversation() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, HistoryAction, HistoryRow, Instruction,
    };
    use yinz_types::agent::history::Cursor;

    let mut screen = screen();
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        None,
        Some(HistoryAction::Hit {
            id: "run".into(),
            revision: 50,
        }),
    );
    let page = |before: Option<u64>| HistoryAction::Conversation {
        id: "run".into(),
        worker: None,
        before: before.map(|revision| Cursor {
            created_at_ms: None,
            revision,
        }),
        after_revision: None,
    };
    // The hit stops at 50. Latest begins at 101, with two pages in between.
    for (label, first, last) in [
        ("", 21, 50),
        ("Latest / Refresh", 101, 130),
        ("Load earlier messages", 71, 100),
        ("Load earlier messages", 41, 70),
        ("Load earlier messages", 11, 40),
        ("Load earlier messages", 1, 10),
    ] {
        if !label.is_empty() {
            let position = palette_text_position(&mut screen, CLIENT, label);
            screen
                .command_palette_handles_mouse(&MouseEvent::new_left_press_event(position), CLIENT);
            screen.command_palette_handles_mouse(
                &MouseEvent::new_left_release_event(position),
                CLIENT,
            );
        }
        let request = loop {
            let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                break request;
            }
        };
        let mut rows = history_page_rows(first..=last, first > 1, None);
        match &request.action {
            AgentAction::History(HistoryAction::Hit { revision: 50, .. }) if label.is_empty() => {
                rows.push(HistoryRow {
                    id: "context".into(),
                    label: String::new(),
                    description: String::new(),
                    action: page(Some(51)),
                });
            },
            AgentAction::History(HistoryAction::Conversation { before, .. }) => {
                assert_eq!(
                    before.as_ref().map(|c| c.revision),
                    (last < 130).then_some(last + 1)
                );
            },
            other => panic!("unexpected request {other:?}"),
        }
        rows.push(HistoryRow {
            id: "latest".into(),
            label: "Latest / Refresh".into(),
            description: String::new(),
            action: page(None),
        });
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history_run(rows))),
        });
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_eq!(
            screen.palette.palettes()[&CLIENT]
                .widget()
                .agent_first_revision(),
            Some(first)
        );
        if first == 1 {
            assert!(
                frame.contains("130/130") && !frame.contains("Load earlier messages"),
                "{frame}"
            );
        }
    }
}

#[test]
fn history_latest_retargets_live_conversation_polling_after_a_search_hit() {
    history_latest_polling_case(false, None);
}

#[test]
fn history_latest_retargets_live_worker_polling_after_a_search_hit() {
    history_latest_polling_case(false, Some("worker"));
}

#[test]
fn history_latest_retargets_live_tool_polling() {
    history_latest_polling_case(true, Some("worker"));
}

fn history_latest_polling_case(tools: bool, worker: Option<&str>) {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryRow, Instruction,
    };
    use yinz_types::agent::{history::Cursor, history::Range, AgentInfo, AgentSource, AgentState};
    let mut screen = screen();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some("session".into()),
                run_id: Some("run".into()),
            }),
        );
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && matches!(request.action, AgentAction::History(_))
        {
            break *request;
        }
    };
    let (tx, ticks) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    let next_tick = || loop {
        let (instruction, _) = ticks.recv_timeout(Duration::from_secs(5)).unwrap();
        if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
            instruction
        {
            break tick;
        }
    };
    let action = |before| {
        if tools {
            HistoryAction::Tools {
                id: "run".into(),
                range: Range {
                    start: Some(Cursor {
                        created_at_ms: None,
                        revision: 1,
                    }),
                    end: Some(Cursor {
                        created_at_ms: None,
                        revision: 100,
                    }),
                    worker: worker.map(str::to_owned),
                },
                before,
            }
        } else {
            HistoryAction::Conversation {
                id: "run".into(),
                worker: worker.map(str::to_owned),
                before,
                after_revision: None,
            }
        }
    };
    let anchored = action(Some(Cursor {
        created_at_ms: None,
        revision: 51,
    }));
    let latest = action(None);
    let assert_action =
        |request: &AgentRequest, expected: &HistoryAction| match (&request.action, expected) {
            (
                AgentAction::History(HistoryAction::Conversation {
                    id,
                    worker,
                    before,
                    after_revision,
                }),
                HistoryAction::Conversation {
                    id: expected_id,
                    worker: expected_worker,
                    before: expected_before,
                    after_revision: expected_after,
                },
            ) => assert_eq!(
                (id, worker, before, after_revision),
                (
                    expected_id,
                    expected_worker,
                    expected_before,
                    expected_after
                )
            ),
            (
                AgentAction::History(HistoryAction::Tools { id, range, before }),
                HistoryAction::Tools {
                    id: expected_id,
                    range: expected_range,
                    before: expected_before,
                },
            ) => assert_eq!(
                (id, range, before),
                (expected_id, expected_range, expected_before)
            ),
            _ => panic!("expected {expected:?}, received {:?}", request.action),
        };
    let reply = |request: &AgentRequest, revision| {
        let mut rows = history_page_rows(revision..=revision, false, None);
        if !tools {
            rows.push(HistoryRow {
                id: "received".into(),
                label: String::new(),
                description: String::new(),
                action: HistoryAction::Conversation {
                    id: "run".into(),
                    worker: worker.map(str::to_owned),
                    before: None,
                    after_revision: Some(revision + 1),
                },
            });
        }
        for (id, label, action) in [
            ("context", "", anchored.clone()),
            (
                "earlier",
                "Load earlier messages",
                action(Some(Cursor {
                    created_at_ms: None,
                    revision,
                })),
            ),
            ("latest", "Latest / Refresh", latest.clone()),
        ] {
            rows.push(HistoryRow {
                id: id.into(),
                label: label.into(),
                description: String::new(),
                action,
            });
        }
        Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history_run(rows))),
        }
    };
    let live = screen.live_palette_agents().pop().unwrap();
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        Some(live),
        Some(if tools {
            anchored.clone()
        } else {
            HistoryAction::Hit {
                id: "run".into(),
                revision: 50,
            }
        }),
    );
    screen.plugin_palette_instruction(reply(&next(), 50));
    palette_key(&mut screen, BareKey::End);
    let pinned = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        pinned.contains("Paused") && pinned.contains("Use Latest"),
        "{pinned}"
    );
    assert!(!screen.palette.palettes()[&CLIENT]
        .widget()
        .agent_following());
    let delivery = |next| HistoryAction::Conversation {
        id: "run".into(),
        worker: worker.map(str::to_owned),
        before: None,
        after_revision: Some(next),
    };
    for (label, expected_poll, revision) in [
        ("Load earlier messages", anchored.clone(), 49),
        (
            "Latest / Refresh",
            if tools { latest.clone() } else { delivery(91) },
            90,
        ),
        // Backfill cannot move the delivery watermark backwards.
        (
            "Load earlier messages",
            if tools { latest.clone() } else { delivery(92) },
            48,
        ),
    ] {
        // Consume the previous generation's timer before issuing a new request.
        let _obsolete = next_tick();
        let position = palette_text_position(&mut screen, CLIENT, label);
        screen.command_palette_handles_mouse(&MouseEvent::new_left_press_event(position), CLIENT);
        screen.command_palette_handles_mouse(&MouseEvent::new_left_release_event(position), CLIENT);
        let request = next();
        if label == "Latest / Refresh" {
            assert_action(&request, &latest);
        } else {
            assert!(matches!(
                &request.action,
                AgentAction::History(
                    HistoryAction::Conversation {
                        before: Some(_),
                        ..
                    } | HistoryAction::Tools {
                        before: Some(_),
                        ..
                    }
                )
            ));
        }
        screen.plugin_palette_instruction(reply(&request, revision));
        screen.plugin_palette_instruction(next_tick());
        let poll = next();
        assert_action(&poll, &expected_poll);
        screen.plugin_palette_instruction(reply(&poll, revision + 1));
        if label == "Latest / Refresh" {
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(frame.contains("Event 91"), "{frame}");
            if !tools {
                assert!(frame.contains("Following"), "{frame}");
            }
        }
    }
}

#[test]
fn history_of_a_live_agent_never_offers_resume() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryRow, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let mut screen = screen();
    let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.set_pane_agent(
        PaneId::Terminal(TerminalId::new(1)),
        Some(AgentInfo {
            kind: "codex".into(),
            state: AgentState::Busy,
            source: AgentSource::Reported,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: Some("session".into()),
            run_id: Some("run".into()),
        }),
    );
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && matches!(request.action, AgentAction::History(_))
        {
            break *request;
        }
    };
    let row = |id: &str, label: &str, action| HistoryRow {
        id: id.into(),
        label: label.into(),
        description: String::new(),
        action,
    };
    let workers = HistoryAction::Workers { id: "run".into() };
    let resume = HistoryAction::Resume { id: "run".into() };
    let reply = |request: &AgentRequest| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(history_run(vec![
            row("resume", "Resume", resume.clone()),
            row("workers", "Workers…", workers.clone()),
        ]))),
    };
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let live = screen.live_palette_agents().pop().unwrap();
    screen.toggle_command_palette(CLIENT);
    for live in [None, Some(live)] {
        let is_live = live.is_some();
        let action = HistoryAction::Run {
            id: "run".into(),
            from: None,
            query: String::new(),
        };
        screen.open_palette_history(CLIENT, live, Some(action));
        screen.plugin_palette_instruction(reply(&next()));
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Workers…"), "{frame}");
        assert_eq!(frame.contains("Focus"), is_live, "{frame}");
        assert_eq!(frame.contains("Resume"), !is_live, "{frame}");
    }
}

#[test]
fn history_opens_at_tail_and_polls_before_explicit_backfill_preserving_manual_scroll() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, HistoryAction, HistoryRow, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let mut screen = screen();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some("session".into()),
                run_id: Some("run".into()),
            }),
        );
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            if matches!(
                request.action,
                yinz_bus::command_palette::AgentAction::Usage { .. }
            ) {
                continue;
            }
            break *request;
        }
    };
    let (tick_tx, tick_rx) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tick_tx));
    palette_search(&mut screen, "provider:codex");
    palette_key(&mut screen, BareKey::Enter);
    let initial = next();
    let reply =
        |request: &yinz_bus::command_palette::AgentRequest, start: u64| Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history_run(
                (start..start + 30)
                    .map(|revision| HistoryRow {
                        id: format!("event:{revision}"),
                        label: format!("Event {revision}"),
                        description: String::new(),
                        action: HistoryAction::Event {
                            id: "run".into(),
                            revision,
                        },
                    })
                    .collect(),
            ))),
        };
    let mut first = reply(&initial, 50);
    if let Instruction::AgentReply {
        reply: Ok(AgentReply::History(yinz_bus::command_palette::HistoryReply::Run { rows, .. })),
        ..
    } = &mut first
    {
        rows.push(HistoryRow {
            id: "earlier".into(),
            label: "Load earlier messages".into(),
            description: String::new(),
            action: HistoryAction::Conversation {
                id: "run".into(),
                worker: None,
                before: Some(yinz_types::agent::history::Cursor {
                    created_at_ms: None,
                    revision: 50,
                }),
                after_revision: None,
            },
        });
    }
    screen.plugin_palette_instruction(first);
    let next_tick = || loop {
        let (instruction, _) = tick_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
            instruction
        {
            break tick;
        }
    };
    let tick = next_tick();
    // The scheduled live tick also gives any accidental automatic backfill time
    // to pass the request debounce and appear on the plugin channel.
    assert!(!rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::PaletteAgent(request) if matches!(request.action, AgentAction::History(_))
    )));
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Event 79"), "{frame}");
    assert!(frame.contains("Load earlier messages"), "{frame}");
    assert!(!frame.contains("Loading history"), "{frame}");
    let pane = PaneId::Terminal(TerminalId::new(1));
    let original = screen
        .live_palette_agents()
        .pop()
        .unwrap()
        .pane
        .process
        .agent
        .unwrap();
    let mut replacement = original.clone();
    replacement.session_id = Some("replacement".into());
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .set_pane_agent(pane, Some(replacement));
    screen.plugin_palette_instruction(tick);
    for key in [BareKey::Char('?'), BareKey::Esc, BareKey::End] {
        palette_key(&mut screen, key);
    }
    let offline = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        offline.contains("Offline · Retrying") && !offline.contains("Following"),
        "{offline}"
    );
    assert!(!screen.palette.palettes()[&CLIENT]
        .widget()
        .agent_following());
    let retry = next_tick();
    assert!(!rx.try_iter().any(|(instruction, _)| matches!(instruction,
        PluginInstruction::PaletteAgent(request) if matches!(request.action, AgentAction::History(_)))));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .set_pane_agent(pane, Some(original));
    screen.plugin_palette_instruction(retry);
    let latest = next();
    assert!(matches!(
        latest.action,
        AgentAction::History(HistoryAction::Run { from: Some(80), .. })
    ));
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: latest.opening,
        step: latest.step,
        reply: Err("Temporary read failure".into()),
    });
    let failed = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(failed.contains("Temporary read failure"), "{failed}");
    screen.plugin_palette_instruction(next_tick());
    let latest = next();
    assert!(matches!(
        latest.action,
        AgentAction::History(HistoryAction::Run { from: Some(80), .. })
    ));
    screen.plugin_palette_instruction(reply(&latest, 80));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        frame.contains("Following") && !frame.contains("Temporary read failure"),
        "{frame}"
    );
    assert!(frame.contains("Event 109"), "{frame}");
    assert!(frame.contains("Load earlier messages"), "{frame}");

    // End above already moved focus from Search to Messages.
    palette_key(&mut screen, BareKey::Up);
    let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    screen.plugin_palette_instruction(next_tick());
    let latest = next();
    assert!(matches!(
        latest.action,
        AgentAction::History(HistoryAction::Run {
            from: Some(110),
            ..
        })
    ));
    screen.plugin_palette_instruction(reply(&latest, 110));
    // The loaded count changes, but the selected event and viewport stay still.
    assert!(before.contains("Paused · 59/60"));
    assert_eq!(
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid),
        before.replace("59/60", "59/90")
    );

    palette_key(&mut screen, BareKey::Tab); // Messages -> prompt.
    palette_key(&mut screen, BareKey::Tab); // Prompt -> Focus.
    palette_key(&mut screen, BareKey::Right); // Focus -> Load earlier messages.
    palette_key(&mut screen, BareKey::Enter);
    let backfill = next();
    assert!(matches!(
        backfill.action,
        AgentAction::History(HistoryAction::Conversation {
            before: Some(_),
            ..
        })
    ));
    screen.plugin_palette_instruction(reply(&backfill, 1));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Event 108"), "{frame}");
    assert!(!frame.contains("Load earlier messages"), "{frame}");
    palette_key(&mut screen, BareKey::End);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Event 139"), "{frame}");
    palette_key(&mut screen, BareKey::Home);
    palette_key(&mut screen, BareKey::Enter);
    assert!(matches!(
        next().action,
        AgentAction::History(HistoryAction::Event { revision: 1, .. })
    ));
    drop(tick_rx);
}

#[test]
fn live_history_backfill_cannot_acknowledge_repaired_messages_in_loaded_intervals() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    let mut screen = screen();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some("session".into()),
                run_id: Some("run".into()),
            }),
        );
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && matches!(request.action, AgentAction::History(_))
        {
            break *request;
        }
    };
    let (tx, ticks) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    let next_tick = || loop {
        let (instruction, _) = ticks.recv_timeout(Duration::from_secs(5)).unwrap();
        if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
            instruction
        {
            break tick;
        }
    };
    let reply = |request: &AgentRequest, revisions, earlier, received: u64| {
        let mut history = history_run(history_page_rows(revisions, earlier, None));
        if let HistoryReply::Run { events, rows, .. } = &mut history {
            for event in events {
                event.created_at_ms = Some(event.revision as i64 * 10);
                if event.revision == 91 {
                    event.created_at_ms = Some(455);
                    event.markdown = "Repaired message".into();
                }
            }
            let watermark = rows.iter_mut().find(|r| r.id == "received").unwrap();
            watermark.action = HistoryAction::Run {
                id: "run".into(),
                from: Some(received + 1),
                query: String::new(),
            };
        }
        Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history)),
        }
    };
    palette_search(&mut screen, "provider:codex");
    palette_key(&mut screen, BareKey::Enter);
    screen.plugin_palette_instruction(reply(&next(), 61..=90, true, 90));
    let _initial_tick = next_tick();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    for (revisions, earlier, received, before) in [
        (31..=60, true, 90, 61),
        // Repair inserted revision 91 between loaded messages 45 and 46.
        // This older page advertises it without returning the message.
        (1..=30, false, 91, 31),
    ] {
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let row = frame
            .lines()
            .position(|line| line.contains("Load earlier messages"))
            .unwrap();
        let col = frame
            .lines()
            .nth(row)
            .unwrap()
            .find("Load earlier messages")
            .unwrap();
        let position = Position::new(row as i32, col as u16);
        screen.command_palette_handles_mouse(&MouseEvent::new_left_press_event(position), CLIENT);
        screen.command_palette_handles_mouse(&MouseEvent::new_left_release_event(position), CLIENT);
        let request = next();
        assert!(matches!(request.action,
            AgentAction::History(HistoryAction::Conversation { before: Some(cursor), .. })
                if cursor.revision == before));
        screen.plugin_palette_instruction(reply(&request, revisions, earlier, received));
        let tick = next_tick();
        if !earlier {
            screen.plugin_palette_instruction(tick);
        }
    }
    let delivery = next();
    assert!(matches!(
        delivery.action,
        AgentAction::History(HistoryAction::Run { from: Some(91), .. })
    ));
    screen.plugin_palette_instruction(reply(&delivery, 91..=91, false, 91));
    palette_key(&mut screen, BareKey::Home);
    for _ in 0..45 {
        palette_key(&mut screen, BareKey::Down);
    }
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Repaired message"), "{frame}");
    palette_key(&mut screen, BareKey::Enter);
    assert!(matches!(
        next().action,
        AgentAction::History(HistoryAction::Event { revision: 91, .. })
    ));
}

#[test]
fn live_history_keeps_chronological_backfill_across_search() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, Instruction,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    for tail_start in [10, 11, 71] {
        let mut screen = screen();
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                PaneId::Terminal(TerminalId::new(1)),
                Some(AgentInfo {
                    kind: "codex".into(),
                    state: AgentState::Idle,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    wait_reason: None,
                    wait_needs_a_person: false,
                    cwd: None,
                    session_id: Some("session".into()),
                    run_id: Some("run".into()),
                }),
            );
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction
                && matches!(request.action, AgentAction::History(_))
            {
                break *request;
            }
        };
        let reply = |request: &AgentRequest, revisions, earlier| Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(history_run(history_page_rows(
                revisions, earlier, None,
            )))),
        };
        palette_search(&mut screen, "provider:codex");
        palette_key(&mut screen, BareKey::Enter);
        screen.plugin_palette_instruction(reply(&next(), 1..=10, false));
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let search_and_clear = |screen: &mut Screen| {
            palette_key(screen, BareKey::Enter); // Expand Search.
            screen.command_palette_handles_input(&None, b"needle", false, CLIENT);
            let search = next();
            assert!(matches!(&search.action,
                AgentAction::History(HistoryAction::Run { query, .. }) if query == "needle"));
            screen.plugin_palette_instruction(reply(&search, 1..=1, false));
            palette_key(screen, BareKey::Esc);
            let latest = next();
            assert!(matches!(&latest.action,
                AgentAction::History(HistoryAction::Run { from: None, query, .. }) if query.is_empty()));
            screen.plugin_palette_instruction(reply(&latest, tail_start..=tail_start + 29, true));
        };
        let mut before = tail_start;
        loop {
            search_and_clear(&mut screen);
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            // Cached prose can overlap a new tail. Only an explicit chronological
            // read establishes that the prefix has been exhausted.
            assert!(frame.contains("Load earlier messages"), "{frame}");
            palette_key(&mut screen, BareKey::Tab); // Search -> messages.
            palette_key(&mut screen, BareKey::Tab); // Messages -> prompt.
            palette_key(&mut screen, BareKey::Tab); // Prompt -> Focus.
            palette_key(&mut screen, BareKey::Right); // Focus -> Load earlier messages.
            palette_key(&mut screen, BareKey::Enter);
            let request = next();
            assert!(matches!(request.action,
                AgentAction::History(HistoryAction::Conversation { before: Some(cursor), .. })
                    if cursor.revision == before));
            let start = before.saturating_sub(30).max(1);
            screen.plugin_palette_instruction(reply(&request, start..=before - 1, start > 1));
            if start == 1 {
                break;
            }
            before = start;
            screen.command_palette_handles_input(
                &Some(KeyWithModifier::new_with_modifiers(
                    BareKey::Tab,
                    [yinz_types::keys::KeyModifier::Shift].into(),
                )),
                b"",
                false,
                CLIENT,
            );
        }
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(!frame.contains("Load earlier messages"), "{frame}");
        palette_key(&mut screen, BareKey::Home);
        for _ in 0..10 {
            palette_key(&mut screen, BareKey::Down);
        }
        palette_key(&mut screen, BareKey::Enter);
        assert!(matches!(
            next().action,
            AgentAction::History(HistoryAction::Event { revision: 11, .. })
        ));
    }
}

#[test]
fn archived_history_keeps_earlier_action_across_search_until_prefix_is_loaded() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryRow, Instruction,
    };
    let mut screen = screen();
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            break *request;
        }
    };
    let reply = |request: &AgentRequest, rows| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(history_run(rows))),
    };
    let event = |revision| HistoryRow {
        id: format!("event:{revision}"),
        label: format!("Event {revision}"),
        description: String::new(),
        action: HistoryAction::Event {
            id: "run".into(),
            revision,
        },
    };
    let latest_rows = || {
        vec![
            event(80),
            HistoryRow {
                id: "earlier".into(),
                label: "Load earlier messages".into(),
                description: String::new(),
                action: HistoryAction::Conversation {
                    id: "run".into(),
                    worker: None,
                    before: Some(yinz_types::agent::history::Cursor {
                        created_at_ms: None,
                        revision: 80,
                    }),
                    after_revision: None,
                },
            },
        ]
    };
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        None,
        Some(HistoryAction::Run {
            id: "run".into(),
            from: None,
            query: String::new(),
        }),
    );
    screen.plugin_palette_instruction(reply(&next(), latest_rows()));
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    for before in [80, 50, 20] {
        for query in ["needle", ""] {
            if query.is_empty() {
                palette_key(&mut screen, BareKey::Esc);
            } else {
                palette_key(&mut screen, BareKey::Enter);
                screen.command_palette_handles_input(&None, query.as_bytes(), false, CLIENT);
            }
            let request = next();
            assert!(matches!(&request.action,
                AgentAction::History(HistoryAction::Run { query: actual, .. }) if actual == query));
            screen.plugin_palette_instruction(reply(
                &request,
                if query.is_empty() {
                    latest_rows()
                } else {
                    vec![event(80)]
                },
            ));
        }
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Load earlier messages"), "{frame}");
        palette_key(&mut screen, BareKey::Tab); // Search -> messages.
        palette_key(&mut screen, BareKey::Tab); // Messages -> Load earlier messages.
        palette_key(&mut screen, BareKey::Enter);
        let request = next();
        assert!(matches!(request.action,
                AgentAction::History(HistoryAction::Conversation { before: Some(cursor), .. })
                    if cursor.revision == before));
        let start = before.saturating_sub(30).max(1);
        screen.plugin_palette_instruction(reply(
            &request,
            history_page_rows(start..=before - 1, start > 1, None),
        ));
        screen.command_palette_handles_input(
            &Some(KeyWithModifier::new_with_modifiers(
                BareKey::Tab,
                [yinz_types::keys::KeyModifier::Shift].into(),
            )),
            b"",
            false,
            CLIENT,
        );
    }
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(!frame.contains("Load earlier messages"), "{frame}");
}

// Build realistic run pages while keeping pagination requests visible to the tests.
fn history_page_rows(
    revisions: std::ops::RangeInclusive<u64>,
    earlier: bool,
    _next: Option<u64>,
) -> Vec<yinz_bus::command_palette::HistoryRow> {
    use yinz_bus::command_palette::{HistoryAction, HistoryRow};
    let first = *revisions.start();
    let mut rows: Vec<_> = revisions
        .map(|revision| HistoryRow {
            id: format!("event:{revision}"),
            label: format!("Event {revision}"),
            description: String::new(),
            action: HistoryAction::Event {
                id: "run".into(),
                revision,
            },
        })
        .collect();
    if earlier {
        rows.push(HistoryRow {
            id: "earlier".into(),
            label: "Load earlier messages".into(),
            description: String::new(),
            action: HistoryAction::Conversation {
                id: "run".into(),
                worker: None,
                before: Some(yinz_types::agent::history::Cursor {
                    created_at_ms: None,
                    revision: first,
                }),
                after_revision: None,
            },
        });
    }
    rows
}

fn history_navigation_case(worker: Option<&str>, search: bool, cancel: bool) {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply, HistoryRow, Instruction,
    };
    let mut screen = screen();
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction {
            break *request;
        }
    };
    let reply = |request: &AgentRequest, rows| Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::History(history_run(rows))),
    };
    let rows = |range, earlier| {
        let mut rows = history_page_rows(range, earlier, None);
        for row in &mut rows {
            if let HistoryAction::Conversation { worker: w, .. } = &mut row.action {
                *w = worker.map(str::to_owned);
            }
        }
        rows
    };
    screen.toggle_command_palette(CLIENT);
    screen.open_palette_history(
        CLIENT,
        None,
        Some(HistoryAction::Hit {
            id: "run".into(),
            revision: 100,
        }),
    );
    let initial = next();
    let mut initial_rows = rows(98..=100, true);
    initial_rows.push(HistoryRow {
        id: "context".into(),
        label: String::new(),
        description: String::new(),
        action: HistoryAction::Conversation {
            id: "run".into(),
            worker: worker.map(str::to_owned),
            before: None,
            after_revision: None,
        },
    });
    screen.plugin_palette_instruction(reply(&initial, initial_rows));
    if search {
        palette_key(&mut screen, BareKey::Enter);
        screen.command_palette_handles_input(&None, b"needle", false, CLIENT);
        let query = next();
        assert!(
            matches!(&query.action,AgentAction::History(HistoryAction::Run {query,..}) if query=="needle")
        );
        screen.plugin_palette_instruction(reply(&query, rows(100..=100, false)));
        palette_key(&mut screen, BareKey::Esc);
        let restored = next();
        assert!(
            matches!(&restored.action,AgentAction::History(HistoryAction::Conversation {worker:w,..}) if w.as_deref()==worker)
        );
        screen.plugin_palette_instruction(reply(&restored, rows(98..=100, true)));
    }
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(before.contains("Event 100"), "{before}");
    palette_key(&mut screen, BareKey::Tab);
    palette_key(&mut screen, BareKey::Tab);
    palette_key(&mut screen, BareKey::Enter);
    let older = next();
    let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        matches!(&older.action,AgentAction::History(HistoryAction::Conversation {worker:w,before:Some(c),..}) if w.as_deref()==worker && c.revision==98)
    );
    if cancel {
        screen.open_palette_history(
            CLIENT,
            None,
            Some(HistoryAction::Event {
                id: "run".into(),
                revision: 100,
            }),
        );
        let reader = next();
        assert!(!older.active.load(std::sync::atomic::Ordering::Acquire));
        screen.plugin_palette_instruction(reply(&older, rows(1..=30, false)));
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: reader.opening,
            step: reader.step,
            reply: Ok(AgentReply::History(HistoryReply::Reader {
                header: "message".into(),
                markdown: "Selected reply 100".into(),
                tool: String::new(),
            })),
        });
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Selected reply 100"), "{frame}");
        palette_key(&mut screen, BareKey::Esc);
        assert!(render_frame_into(&mut screen, &receiver, CLIENT, &mut grid).contains("Event 100"));
    } else {
        screen.plugin_palette_instruction(reply(&older, rows(68..=97, true)));
        assert_eq!(
            screen.palette.palettes()[&CLIENT]
                .widget()
                .agent_first_revision(),
            Some(68)
        );
        let after = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(before.contains("3/3 · End") && after.contains("33/33 · End"));
        // The position grows by 30 earlier events. Every other row stays anchored.
        let body = |frame: &str| {
            frame
                .lines()
                .filter(|line| !line.contains(" · End ↓"))
                .collect::<String>()
        };
        assert_eq!(body(&after), body(&before));
    }
}

#[test]
fn history_hit_search_restores_chronological_parent_cursor() {
    history_navigation_case(None, true, false);
}

#[test]
fn history_hit_worker_search_restores_its_own_cursor() {
    history_navigation_case(Some("worker"), true, false);
}

#[test]
fn palette_completion_notifications_are_scoped_and_readable() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Delivery, Instruction, Owner};
    use yinz_types::command_palette::{Action, Command, Message, Reply, View};
    for early_close in [false, true] {
        for kind in [
            "default",
            "custom",
            "view",
            "error",
            "cancel",
            "reload",
            "disconnect",
            "disconnect-shared",
            "form",
            "form-error",
            "nested",
            "nested-error",
            "invalid",
            "oversized",
        ] {
            let mut screen = screen();
            let notifications = palette_actions_receiver(&mut screen);
            let renders = screen_wired_to_server(&mut screen);
            let (sender, requests) = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            let owner = Owner {
                plugin_id: PluginId::new(50),
                generation: 9,
                client_id: (kind != "disconnect-shared").then_some(CLIENT),
            };
            let command = |command| Instruction::Command {
                owner: owner.clone(),
                client: CLIENT,
                unavailable: Arc::new(AtomicBool::new(false)),
                command,
            };
            screen.plugin_palette_instruction(command(Command::Register {
                id: "test".into(),
                title: "Test".into(),
                registration: "1".into(),
                static_actions: true,
            }));
            screen.toggle_command_palette(CLIENT);
            let next_scope = || {
                requests
                    .try_iter()
                    .find_map(|(request, _)| match request {
                        PluginInstruction::PluginPalette(Delivery {
                            message:
                                Message::Discover { scope, .. } | Message::Execute { scope, .. },
                            ..
                        }) => Some(scope),
                        _ => None,
                    })
                    .unwrap()
            };
            screen.plugin_palette_instruction(command(Command::Reply {
                scope: next_scope(),
                result: Ok(Reply::Actions {
                    actions: vec![Action {
                        id: "save".into(),
                        label: "**Save** report\\-file".into(),
                        description: String::new(),
                        aliases: vec![],
                        handle: "save".into(),
                        cells: None,
                        status: false,
                        resolves: None,
                    }],
                }),
            }));
            assert!(notifications.try_recv().is_err(), "discovery is quiet");
            screen.command_palette_handles_input(&None, b"Save report-file", false, CLIENT);
            palette_key(&mut screen, BareKey::Enter);
            let mut scope = next_scope();
            if matches!(kind, "form" | "form-error") {
                screen.plugin_palette_instruction(command(Command::Reply {
                    scope,
                    result: Ok(Reply::View {
                        view: View::Form {
                            description: String::new(),
                            actions: vec![],
                            confirmation: false,
                            title: "**Edit** report\\-file".into(),
                            fields: vec![],
                            submit_label: "Save".into(),
                            handle: "submit".into(),
                        },
                    }),
                }));
                assert!(notifications.try_recv().is_err());
                palette_key(&mut screen, BareKey::Enter);
                scope = next_scope();
            }
            if matches!(kind, "nested" | "nested-error") {
                screen.plugin_palette_instruction(command(Command::Reply {
                    scope,
                    result: Ok(Reply::View {
                        view: View::Actions {
                            columns: vec![],
                            title: "Report".into(),
                            description: String::new(),
                            actions: vec![Action {
                                id: "export".into(),
                                label: "**Export** report\\-file".into(),
                                description: String::new(),
                                aliases: vec![],
                                handle: "export".into(),
                                cells: None,
                                status: false,
                                resolves: None,
                            }],
                            source: None,
                            initial_query: String::new(),
                        },
                    }),
                }));
                assert!(notifications.try_recv().is_err());
                palette_key(&mut screen, BareKey::Enter);
                scope = next_scope();
            }
            if early_close {
                screen.plugin_palette_instruction(command(Command::Close {
                    scope: scope.clone(),
                }));
                assert!(
                    notifications.try_recv().is_err(),
                    "early close waits for settlement"
                );
            }
            match kind {
                "cancel" if !early_close => {
                    screen.close_command_palette(CLIENT);
                },
                "reload" => {
                    screen.plugin_palette_instruction(Instruction::Dispose {
                        plugin_id: owner.plugin_id,
                        generation: owner.generation,
                    });
                },
                "disconnect" | "disconnect-shared" => {
                    screen.palette.on_client_removed(&mut screen.core, CLIENT);
                },
                _ => {},
            }
            let result = match kind {
                "custom" => Ok(Reply::Complete {
                    notification: "Report saved".into(),
                    view: Some(View::Text {
                        title: "Report".into(),
                        text: "Contents".into(),
                    }),
                }),
                "view" => Ok(Reply::View {
                    view: View::Text {
                        title: "Report".into(),
                        text: "Contents".into(),
                    },
                }),
                "error" | "form-error" | "nested-error" => Err("Disk full".into()),
                "invalid" => Ok(Reply::Complete {
                    notification: " ".into(),
                    view: None,
                }),
                "oversized" => Ok(Reply::Complete {
                    notification: "x".repeat(yinz_types::command_palette::MAX_DISPLAY_BYTES),
                    view: None,
                }),
                _ => Ok(Reply::Close),
            };
            let reply = command(Command::Reply { scope, result });
            screen.plugin_palette_instruction(reply.clone());
            let messages: Vec<_> = notifications
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    ScreenInstruction::Notify(message, pane, ..) => {
                        assert_eq!(pane, Some(PaneId::Plugin(owner.plugin_id)));
                        Some(message)
                    },
                    _ => None,
                })
                .collect();
            let expected = match kind {
                "reload" | "disconnect" => None,
                "cancel" | "disconnect-shared" if !early_close => None,
                "view" if !early_close => None,
                "custom" => Some("Report saved"),
                "form" => Some("Completed: Edit report-file"),
                "form-error" => Some("Edit report-file: Disk full"),
                "nested" => Some("Completed: Export report-file"),
                "nested-error" => Some("Export report-file: Disk full"),
                "invalid" => Some("Save report-file: Palette labels and IDs must be nonempty text without controls"),
                "oversized" => Some("Save report-file: Palette display data exceeds 256 KiB"),
                "error" => Some("Save report-file: Disk full"),
                _ => Some("Completed: Save report-file"),
            };
            // An open palette is the only place that says why its action failed.
            let failed = expected.filter(|text| !early_close && text.contains("report-file: "));
            let expected = expected.filter(|_| failed.is_none());
            if let Some(failed) = failed {
                let mut grid = grid_for_render_snapshot(SIZE);
                let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
                // An open form has its name at the top, so the message does not repeat it.
                let shown = match kind {
                    "form-error" => "Disk full",
                    _ => failed,
                };
                assert!(shows_in_words(&frame, shown), "{kind}: {frame}");
                assert!(kind != "form-error" || !shows_in_words(&frame, failed));
            }
            assert_eq!(
                messages,
                expected.into_iter().map(str::to_owned).collect::<Vec<_>>(),
                "{kind}, early close {early_close}"
            );
            screen.plugin_palette_instruction(reply);
            assert!(
                notifications.try_recv().is_err(),
                "duplicate reply is quiet"
            );
        }
    }
}

#[test]
fn palette_cursor_hides_under_toasts_and_returns_when_uncovered() {
    use crate::screen::Notification;
    use yinz_types::pane_size::Viewport;
    use yinz_types::{animation::Tween, input::options::NotificationPosition};

    for dismiss in [false, true] {
        for watching in [false, true] {
            let mut screen = screen();
            let watcher = ClientId::new(2);
            screen.add_watcher_client(watcher).unwrap();
            screen.set_watcher_size(watcher, SIZE);
            screen.set_followed_client(CLIENT).unwrap();
            let client = if watching { watcher } else { CLIENT };
            let receiver = screen_wired_to_server(&mut screen);
            let mut grid = grid_for_render_snapshot(SIZE);
            let now = std::time::Instant::now();
            screen.core.pinned_now = Some(now);
            screen.toggle_command_palette(CLIENT);
            let (cursor, _) =
                render_frame_and_cursor_into(&mut screen, &receiver, client, &mut grid);
            let (x, y) = cursor.expect("palette cursor is visible");

            let id = NotificationId::new(99);
            let mut notification =
                Notification::new(id, "Toast covering palette cursor".into(), None, None, now);
            notification.reveal = Tween::settled(1.0);
            screen.notices.notification_position = NotificationPosition::TopLeft;
            screen.notices.notifications.push(notification);
            let surface = Viewport {
                x: 0,
                y: 0,
                cols: SIZE.cols,
                rows: SIZE.rows,
            };
            let toast_y = screen.notification_layout(surface, now, ClientId::new(1))[0].y;
            screen.notices.notifications[0].y_offset = Tween::settled(y as f32 - toast_y as f32);
            assert!(screen
                .notification_cell_rects(surface, now, ClientId::new(1))
                .iter()
                .any(|rect| rect.contains(x, y)));
            let (covered_cursor, _) =
                render_frame_and_cursor_into(&mut screen, &receiver, client, &mut grid);
            assert_eq!(covered_cursor, if watching { cursor } else { None });

            if dismiss {
                screen.dismiss_notification(id, now).unwrap();
                screen.core.pinned_now = Some(now + Duration::from_secs(1));
            } else {
                screen.notices.notifications[0].y_offset =
                    Tween::settled((y + 2) as f32 - toast_y as f32);
            }
            let (restored_cursor, _) =
                render_frame_and_cursor_into(&mut screen, &receiver, client, &mut grid);
            assert_eq!(restored_cursor, cursor);
        }
    }
}

#[test]
fn palette_popup_is_visible_preserves_cursor_and_restores_covered_content() {
    use crate::screen::Notification;
    use yinz_types::{animation::Tween, internal_ids::NotificationId};
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.toggle_command_palette(CLIENT);
    let (cursor, before) = render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    let now = std::time::Instant::now();
    screen.core.pinned_now = Some(now);
    let mut notification = Notification::new(
        NotificationId::new(99),
        "Report successfully saved above palette".into(),
        None,
        None,
        now,
    );
    notification.reveal = Tween::settled(1.0);
    notification.y_offset = Tween::settled(8.0);
    screen.notices.notification_position =
        yinz_types::input::options::NotificationPosition::TopRight;
    screen.notices.notifications.push(notification);
    let (after_cursor, snapshot) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        snapshot.contains("Report successfully saved above palette"),
        "{snapshot}"
    );
    assert_eq!(after_cursor, cursor);
    let line = snapshot
        .lines()
        .position(|line| line.contains("Report successfully saved above palette"))
        .unwrap();
    let col = snapshot
        .lines()
        .nth(line)
        .unwrap()
        .find("Report successfully saved above palette")
        .unwrap();
    screen.handle_mouse_event(
        MouseEvent::new_left_press_event(Position::new(line as i32, col as u16)),
        CLIENT,
    );
    assert!(screen.palette.command_palette_is_open(CLIENT));
    screen
        .dismiss_notification(NotificationId::new(99), now)
        .unwrap();
    screen.core.pinned_now = Some(now + Duration::from_secs(1));
    let (after_cursor, after) =
        render_frame_and_cursor_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(after, before);
    assert_eq!(after_cursor, cursor);
}

#[test]
fn palette_moves_without_another_tab_report_a_noop() {
    let mut screen = screen();
    let notifications = palette_actions_receiver(&mut screen);
    screen
        .move_command_palette_pane(
            PaneId::Terminal(TerminalId::new(1)),
            TabId::new(0),
            Some(Direction::Right),
            CLIENT,
        )
        .unwrap();
    assert!(
        matches!(notifications.try_recv().unwrap().0, ScreenInstruction::Notify(message, ..) if message == "Pane was not moved: no other tab")
    );
    screen.dispatch_command_palette_action(
        PaneId::Terminal(TerminalId::new(1)),
        TabId::new(0),
        Action::MoveTabByTabId {
            id: TabId::new(0),
            direction: Direction::Right,
        },
        CLIENT,
        "Move tab right".into(),
    );
    assert!(
        matches!(notifications.try_recv().unwrap().0, ScreenInstruction::Notify(message, ..) if message == "Tab was not moved: no other tab")
    );
}

#[test]
fn palette_nonzero_completion_without_message_does_not_focus_or_report_success() {
    let mut screen = screen();
    let receiver = palette_actions_receiver(&mut screen);
    let pane = PaneId::Terminal(TerminalId::new(1));
    screen.dispatch_command_palette_action(
        pane,
        TabId::new(0),
        Action::TogglePaneEmbedOrFloatingByPaneId { pane_id: pane },
        CLIENT,
        "Float/embed pane".into(),
    );
    match receiver.recv_timeout(Duration::from_secs(5)).unwrap().0 {
        ScreenInstruction::TogglePaneEmbedOrFloating {
            target: PaneTarget::Pane(_),
            mut completion,
        } => {
            completion.as_mut().unwrap().set_exit_status(1);
            drop(completion);
        },
        other => panic!("unexpected instruction: {other:?}"),
    }
    assert!(
        matches!(receiver.recv_timeout(Duration::from_secs(5)).unwrap().0,
        ScreenInstruction::Notify(message, ..) if message.starts_with("Float/embed pane:"))
    );
    assert!(receiver.try_recv().is_err());
}

#[test]
fn suspended_palette_keeps_notifications_hidden_and_releases_mode_only_on_close() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Action as PaletteAction, Command, Message, Reply};

    for resume in [false, true] {
        let mut screen = screen();
        let receiver = screen_wired_to_server(&mut screen);
        let (sender, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        let command = |command| Instruction::Command {
            owner: Owner {
                plugin_id: PluginId::new(50),
                generation: 9,
                client_id: Some(CLIENT),
            },
            client: CLIENT,
            unavailable: Arc::new(AtomicBool::new(false)),
            command,
        };
        let next = || {
            requests
                .try_iter()
                .find_map(|(instruction, _)| match instruction {
                    PluginInstruction::PluginPalette(delivery) => match delivery.message {
                        Message::Discover { scope, .. } | Message::Execute { scope, .. } => {
                            Some(scope)
                        },
                        _ => None,
                    },
                    _ => None,
                })
                .expect("palette request")
        };
        screen
            .change_mode(InputMode::Notifications, None, CLIENT)
            .unwrap();
        screen.plugin_palette_instruction(command(Command::Register {
            id: "test".into(),
            title: "Test".into(),
            registration: "1".into(),
            static_actions: true,
        }));
        screen.toggle_command_palette(CLIENT);
        screen.plugin_palette_instruction(command(Command::Reply {
            scope: next(),
            result: Ok(Reply::Actions {
                actions: vec![PaletteAction {
                    id: "browse".into(),
                    label: "Unique browse action".into(),
                    handle: "browse".into(),
                    description: String::new(),
                    aliases: vec![],
                    cells: None,
                    status: false,
                    resolves: None,
                }],
            }),
        }));
        screen.command_palette_handles_input(&None, b"Unique browse action", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        let scope = next();
        assert!(screen.plugin_palette_instruction(command(Command::Suspend {
            scope: scope.clone(),
            suspended: true,
        })));
        assert!(!screen.palette.palette_owns_input(CLIENT));
        assert!(!screen.notification_browser_is_visible(CLIENT));
        for mode in [InputMode::Normal, InputMode::Notifications] {
            screen.change_mode(mode, None, CLIENT).unwrap();
            screen.change_mode_for_all_clients(mode).unwrap();
            assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Locked);
            assert!(screen.notices.notification_browsers.contains_key(&CLIENT));
            assert!(!screen.notification_browser_is_visible(CLIENT));
        }
        for key in [
            BareKey::Up,
            BareKey::Down,
            BareKey::Enter,
            BareKey::Char(' '),
        ] {
            assert!(!screen.command_palette_handles_input(
                &Some(KeyWithModifier::new(key)),
                b"picker input",
                false,
                CLIENT,
            ));
        }
        if resume {
            assert!(screen.plugin_palette_instruction(command(Command::Suspend {
                scope: scope.clone(),
                suspended: false,
            })));
            assert!(screen.palette.palette_owns_input(CLIENT));
            assert!(!screen.notification_browser_is_visible(CLIENT));
        }
        assert!(!receiver.try_iter().any(|(instruction, _)| matches!(
            instruction,
            ServerInstruction::SetCommandPaletteOpen(CLIENT, false)
        )));
        screen.close_command_palette(CLIENT);
        assert_eq!(
            receiver
                .try_iter()
                .filter(|(instruction, _)| matches!(
                    instruction,
                    ServerInstruction::SetCommandPaletteOpen(CLIENT, false)
                ))
                .count(),
            1
        );
        screen
            .change_mode(InputMode::Notifications, None, CLIENT)
            .unwrap();
        assert!(screen.notification_browser_is_visible(CLIENT));
        assert!(
            !screen.plugin_palette_instruction(command(Command::Suspend {
                scope,
                suspended: false,
            }))
        );
    }
}

#[test]
fn dynamic_palette_refresh_recovers_after_execution_error_and_stops_after_close() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Action as PaletteAction, Command, Message, Reply, View};
    let mut screen = screen();
    let ticks = palette_actions_receiver(&mut screen);
    let (sender, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let command = |command| Instruction::Command {
        owner: Owner {
            plugin_id: PluginId::new(50),
            generation: 9,
            client_id: Some(CLIENT),
        },
        client: CLIENT,
        unavailable: Arc::new(AtomicBool::new(false)),
        command,
    };
    let next = || {
        requests
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery) => match delivery.message {
                    message @ (Message::Discover { .. } | Message::Execute { .. }) => Some(message),
                    _ => None,
                },
                _ => None,
            })
            .expect("palette request")
    };
    let action = |id: &str| PaletteAction {
        id: id.into(),
        label: id.into(),
        handle: id.into(),
        description: String::new(),
        aliases: vec![],
        cells: None,
        status: false,
        resolves: None,
    };
    screen.plugin_palette_instruction(command(Command::Register {
        id: "test".into(),
        title: "Test".into(),
        registration: "1".into(),
        static_actions: true,
    }));
    screen.toggle_command_palette(CLIENT);
    let Message::Discover { scope, .. } = next() else {
        panic!("discover")
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::Actions {
            actions: vec![action("unique-provider")],
        }),
    }));
    screen.command_palette_handles_input(&None, b"unique-provider", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { scope, .. } = next() else {
        panic!("execute")
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::View {
            view: View::Actions {
                columns: vec![],
                description: String::new(),
                initial_query: String::new(),
                title: "Dynamic".into(),
                actions: vec![],
                source: Some("source".into()),
            },
        }),
    }));
    let Message::Discover { scope, .. } = next() else {
        panic!("discover")
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: scope.clone(),
        result: Ok(Reply::Actions {
            actions: vec![action("first"), action("second")],
        }),
    }));
    palette_key(&mut screen, BareKey::Down);
    assert!(screen.plugin_palette_instruction(Instruction::Refresh {
        client: CLIENT,
        scope: scope.clone()
    }));
    let Message::Discover {
        scope: refreshed,
        query,
        ..
    } = next()
    else {
        panic!("refresh")
    };
    assert_eq!(query, "");
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: refreshed.clone(),
        result: Ok(Reply::Actions {
            actions: vec![action("new"), action("first"), action("second")],
        }),
    }));
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute {
        handle,
        scope: execution,
        ..
    } = next()
    else {
        panic!("execute")
    };
    assert_eq!(handle, "second");
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: execution.clone(),
        result: Err("Destination disappeared".into()),
    }));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (instruction, _) = ticks
            .recv_deadline(deadline)
            .expect("execution error must re-arm dynamic refresh");
        if let ScreenInstruction::CommandPalette(instruction @ Instruction::Refresh { .. }) =
            instruction
            && screen.plugin_palette_instruction(instruction)
        {
            break;
        }
    }
    let Message::Discover {
        scope: recovered,
        query,
        source,
        ..
    } = next()
    else {
        panic!("discovery after execution error")
    };
    assert!(recovered.revision > execution.revision);
    assert_eq!(query, "");
    assert_eq!(source.as_deref(), Some("source"));
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: recovered.clone(),
        result: Ok(Reply::Actions {
            actions: vec![action("first")],
        }),
    }));
    palette_key(&mut screen, BareKey::Esc);
    assert!(!screen.plugin_palette_instruction(Instruction::Refresh {
        client: CLIENT,
        scope: recovered.clone()
    }));
    screen.close_command_palette(CLIENT);
    assert!(!screen.plugin_palette_instruction(Instruction::Refresh {
        client: CLIENT,
        scope: recovered
    }));
    screen.toggle_command_palette(CLIENT);
    assert!(!screen.plugin_palette_instruction(Instruction::Refresh {
        client: CLIENT,
        scope
    }));
}

#[test]
fn palette_uses_displayed_tab_names_but_renames_the_stored_name() {
    let mut screen = screen();
    screen
        .core
        .tab_projects
        .insert(TabId::new(0), "yinz:topic".into());
    screen.log_and_report_session_state().unwrap();
    let renders = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);

    palette_search(&mut screen, "Close tab");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(
        frame.contains("Close yinz:topic (tab 1, 1 panes)?"),
        "{frame}"
    );
    screen.close_command_palette(CLIENT);

    palette_search(&mut screen, "Rename tab");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(frame.contains("Tab #1"), "{frame}");
    assert!(!frame.contains("yinz:topic"), "{frame}");
}

#[test]
fn palette_tab_group_actions_capture_identity_and_confirm_closure() {
    let mut screen = screen();
    let receiver = palette_actions_receiver(&mut screen);
    palette_search(&mut screen, "New tab group");
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(enqueued_palette_action(&receiver), Action::NewTabGroup);

    palette_search(&mut screen, "Rename tab group");
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Esc);
    assert!(receiver.try_recv().is_err(), "cancel must not rename");
    screen.close_command_palette(CLIENT);

    palette_search(&mut screen, "Close tab group");
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    assert!(
        receiver.try_recv().is_err(),
        "confirmation defaults to cancel"
    );
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Down);
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(
        enqueued_palette_action(&receiver),
        Action::CloseTabGroup { id: 0 }
    );
}

#[test]
fn palette_closes_groups_by_project_name_but_edits_the_fallback() {
    let mut screen = screen();
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "project".into());
    screen.log_and_report_session_state().unwrap();
    let renders = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    palette_search(&mut screen, "Close tab group");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(
        frame.contains("Close project (1 tabs, 1 panes)?"),
        "{frame}"
    );
    screen.close_command_palette(CLIENT);
    palette_search(&mut screen, "Rename tab group");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(frame.contains("Default"), "{frame}");
}

#[test]
fn disabled_tab_groups_are_absent_from_the_command_palette() {
    let mut screen = screen();
    screen.core.default_mode_info.tab_groups = Some(false);
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    palette_search(&mut screen, "tab group");
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("No matches"), "{frame}");
}

#[test]
fn plugin_markdown_survives_results_forms_and_text_view_transitions() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Delivery, Instruction, Owner};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::command_palette::{Action, Command, Field, Message, Reply, View};
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (sender, requests) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let command = |command| Instruction::Command {
        owner: Owner {
            plugin_id: PluginId::new(50),
            generation: 9,
            client_id: Some(CLIENT),
        },
        client: CLIENT,
        unavailable: Arc::new(AtomicBool::new(false)),
        command,
    };
    screen.plugin_palette_instruction(command(Command::Register {
        id: "markdown".into(),
        title: "**Provider**".into(),
        registration: "1".into(),
        static_actions: true,
    }));
    screen.toggle_command_palette(CLIENT);
    let next_scope = || {
        requests
            .try_iter()
            .find_map(|(request, _)| match request {
                PluginInstruction::PluginPalette(Delivery {
                    message: Message::Discover { scope, .. } | Message::Execute { scope, .. },
                    ..
                }) => Some(scope),
                _ => None,
            })
            .unwrap()
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: next_scope(),
        result: Ok(Reply::Actions {
            actions: vec![Action {
                id: "edit".into(),
                label: "**Edit** report".into(),
                description: "Use `Markdown`".into(),
                aliases: vec![],
                handle: "edit".into(),
                cells: None,
                status: false,
                resolves: None,
            }],
        }),
    }));
    screen.command_palette_handles_input(&None, b"Edit report", false, CLIENT);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Edit report — Use Markdown"), "{frame}");
    assert!(!frame.contains("**Edit**"));
    palette_key(&mut screen, BareKey::Enter);
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: next_scope(),
        result: Ok(Reply::View {
            view: View::Form {
                title: "**Report form**".into(),
                description: "# Instructions\n\nUse **care**.".into(),
                fields: vec![Field::Text {
                    id: "value".into(),
                    label: "**Value**".into(),
                    initial_value: "**literal**".into(),
                }],
                submit_label: "**Save**".into(),
                handle: "submit".into(),
                actions: vec![],
                confirmation: false,
            },
        }),
    }));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Value: **literal**"), "{frame}");
    assert!(frame.contains("Report form"));
    assert!(!frame.contains("**Value**"));
    palette_key(&mut screen, BareKey::Tab);
    palette_key(&mut screen, BareKey::Enter);
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: next_scope(),
        result: Ok(Reply::View {
            view: View::Text {
                title: "**Saved**".into(),
                text: "# Report\n\n**Finished**\n\n- first item".into(),
            },
        }),
    }));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Finished"), "{frame}");
    assert!(frame.contains("first item"));
    assert!(!frame.contains("**Finished**"));
}

#[test]
fn native_project_names_remain_literal_in_markdown_results() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let name = "**project**_[name]";
    screen.core.projects.insert(name.into());
    palette_search(&mut screen, "Switch current project");
    palette_key(&mut screen, BareKey::Enter);
    screen.command_palette_handles_input(&None, name.as_bytes(), false, CLIENT);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains(name), "{frame}");
    assert!(frame.contains(&format!("› {name}")), "{frame}");
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some(name)
    );
}

#[test]
fn project_picker_shows_literal_sources_and_current_marker() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.core.projects = ["alpha", "beta", "gamma"].map(String::from).into();
    screen.core.project_sources = [
        ("alpha".into(), "git@host:雪/[a].git".into()),
        ("beta".into(), "/home/*notes*".into()),
    ]
    .into();
    screen.reconcile_project_contexts();
    palette_search(&mut screen, "Switch current project");
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Current · git@host:雪/[a].git"), "{frame}");
    assert!(frame.contains("Create new project…"), "{frame}");
    assert!(frame.contains("Adopt existing project…"), "{frame}");
    assert!(frame.contains("/home/*notes*"), "{frame}");
    assert!(frame.contains("gamma"), "{frame}");
    screen.core.project_sources.clear();
    screen.reconcile_project_contexts();
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Current"), "{frame}");
    assert!(!frame.contains("git@host"), "{frame}");
    screen
        .core
        .project_sources
        .insert("alpha".into(), "git@host:雪/[a].git".repeat(10));
    screen
        .resize_to_screen(Size { cols: 35, rows: 24 })
        .unwrap();
    grid.change_size(24, 35);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("alpha"), "{frame}");
    assert!(grid
        .as_character_lines()
        .iter()
        .all(|line| line.len() <= 35));
}

#[test]
fn peer_agent_quota_is_unavailable_without_local_usage_collection() {
    use yinz_bus::command_palette::{AgentAction, AgentReply, HistoryReply, Instruction};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for conversation in [None, Some("peer-conversation")] {
        let mut screen = screen();
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                PaneId::Terminal(TerminalId::new(1)),
                Some(AgentInfo {
                    kind: "codex".into(),
                    state: AgentState::Idle,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    wait_reason: None,
                    wait_needs_a_person: false,
                    cwd: None,
                    session_id: conversation.map(str::to_owned),
                    run_id: None,
                }),
            );
        warp_peer(&mut screen, "quota-peer");
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        palette_search(&mut screen, "provider:codex session:quota-peer");
        palette_key(&mut screen, BareKey::Enter);
        if conversation.is_some() {
            let request = loop {
                let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
                if let PluginInstruction::PaletteAgent(request) = instruction {
                    assert!(matches!(request.action, AgentAction::History(_)));
                    break request;
                }
            };
            screen.plugin_palette_instruction(Instruction::AgentReply {
                client: CLIENT,
                opening: request.opening,
                step: request.step,
                reply: Ok(AgentReply::History(HistoryReply::Run {
                    header: Default::default(),
                    suppressed_result_revisions: vec![],
                    activity_ranges: vec![],
                    events: vec![],
                    rows: vec![],
                    status: "No recorded history".into(),
                })),
            });
        }
        assert!(!rx.try_iter().any(|(instruction, _)| matches!(
            instruction,
            PluginInstruction::PaletteAgent(request)
                if matches!(request.action, AgentAction::Usage { .. })
        )));
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("session:quota-peer [1]"), "{frame}");
        assert!(frame.contains("Usage unavailable"), "{frame}");
        assert!(frame.contains("Quota unavailable…"), "{frame}");
        // The two-column header clips the explanation; the compact header has room for it.
        screen
            .resize_to_screen(Size { cols: 80, rows: 11 })
            .unwrap();
        grid.change_size(11, 80);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("session:quota-peer [1]"), "{frame}");
        assert!(
            frame.contains("Quota unavailable for peer-session agents"),
            "{frame}"
        );
    }
}

#[test]
fn agent_info_usage_and_prompt_are_scoped_to_the_selected_agent() {
    use yinz_bus::command_palette::{AgentAction, AgentReply, HistoryReply, Instruction};
    use yinz_types::agent::control::{
        AgentOutcome, AgentResponse, ProviderUsage, ProviderUsageStatus, ProviderUsageWindow,
    };
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    for (kind, conversation) in [
        ("codex◆", None),
        ("codex", Some("selected-conversation")),
        ("codex", Some("rejected")),
        ("codex", Some("reset")),
    ] {
        let mut screen = screen();
        let pane = PaneId::Terminal(TerminalId::new(1));
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                pane,
                Some(AgentInfo {
                    kind: kind.into(),
                    state: AgentState::Idle,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    wait_reason: None,
                    wait_needs_a_person: false,
                    cwd: None,
                    session_id: conversation.map(str::to_owned),
                    run_id: None,
                }),
            );
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        palette_search(&mut screen, "provider:codex");
        palette_key(&mut screen, BareKey::Enter);
        // A quick prompt can begin before history loads. A later reply
        // must not move focus or replace the draft.
        palette_key(&mut screen, BareKey::Char('p'));
        palette_key(&mut screen, BareKey::Char('c'));
        let usage_request = loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                if let AgentAction::Usage { provider } = &request.action {
                    assert_eq!(provider, "codex");
                    break request;
                }
                assert!(matches!(request.action, AgentAction::History(_)));
                // A pinned conversation loads its retained history before usage.
                screen.plugin_palette_instruction(Instruction::AgentReply {
                    client: CLIENT,
                    opening: request.opening,
                    step: request.step,
                    reply: Ok(AgentReply::History(HistoryReply::Run {
                        header: Default::default(),
                        suppressed_result_revisions: vec![],
                        activity_ranges: vec![],
                        events: vec![],
                        rows: vec![],
                        status: "No recorded history".into(),
                    })),
                });
            }
        };
        let view = usage_request.step;
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let usage = ProviderUsage {
            provider: "codex".into(),
            status: ProviderUsageStatus::Ok,
            observed_at_ms: None,
            plan: None,
            message: None,
            windows: vec![ProviderUsageWindow {
                label: "7d".into(),
                used_percent: 25.0,
                resets_at_ms: None,
            }],
        };
        screen.plugin_palette_instruction(Instruction::UsageReply {
            client: CLIENT,
            opening: usage_request.opening,
            view,
            usage,
        });
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(frame.contains("Weekly") && frame.contains("75%"), "{frame}");
        screen.command_palette_handles_input(&None, b"ontinue\nwith tests", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        if conversation.is_none() {
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                frame.contains("no conversation ID")
                    && frame.contains("continue")
                    && frame.contains("with tests"),
                "{frame}"
            );
            assert!(!rx.try_iter().any(|(instruction, _)| matches!(instruction,
                PluginInstruction::PaletteAgent(request) if matches!(request.action, AgentAction::Prompt { .. }))));
            palette_key(&mut screen, BareKey::Tab);
            palette_key(&mut screen, BareKey::Enter);
            let warning = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                warning.contains("discards unsent drafts")
                    && warning.contains("Copy draft and stay"),
                "{warning}"
            );
            palette_key(&mut screen, BareKey::Enter); // Cancel is the default.
            assert_eq!(
                screen.palette.palettes()[&CLIENT]
                    .widget()
                    .agent_prompt_text()
                    .as_deref(),
                Some("continue\nwith tests")
            );
            palette_key(&mut screen, BareKey::Enter);
            palette_key(&mut screen, BareKey::Down);
            palette_key(&mut screen, BareKey::Enter);
            let kept = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(kept.contains("Draft copy requested"), "{kept}");
            assert_eq!(
                screen.palette.palettes()[&CLIENT]
                    .widget()
                    .agent_prompt_text()
                    .as_deref(),
                Some("continue\nwith tests")
            );
            palette_key(&mut screen, BareKey::Enter);
            palette_key(&mut screen, BareKey::Up);
            palette_key(&mut screen, BareKey::Enter);
            assert!(!screen.palette.command_palette_is_open(CLIENT));
            continue;
        }
        let prompt_request = loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction {
                break request;
            }
        };
        assert!(
            matches!(&prompt_request.action, AgentAction::Prompt { pane_id, session_id, submission_id, peer: None } if *pane_id == pane && session_id.as_deref() == conversation && !submission_id.is_empty())
        );
        assert_eq!(prompt_request.values, vec!["continue\nwith tests"]);
        // The oversized paste would drop the constraints and replay "Proceed" + Enter.
        screen.command_palette_handles_input(&None, b"Proceed", false, CLIENT);
        screen.command_palette_handles_input(
            &None,
            "limit scope\n".repeat(500).as_bytes(),
            false,
            CLIENT,
        );
        palette_key(&mut screen, BareKey::Enter);
        let actions = palette_actions_receiver(&mut screen);
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: prompt_request.opening,
            step: prompt_request.step,
            reply: if conversation == Some("rejected") {
                Err("Send failed".into())
            } else if conversation == Some("reset") {
                let mut sent = AgentResponse::new(AgentOutcome::CommandSent);
                sent.message = Some("Reset command sent.".into());
                Ok(AgentReply::Prompted(sent))
            } else {
                Ok(AgentReply::Prompted(AgentResponse::new(
                    AgentOutcome::Submitted,
                )))
            },
        });
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            frame.contains("Queued input too long") && !frame.contains("Proceed"),
            "{frame}"
        );
        assert!(!rx.try_iter().any(|(instruction, _)| matches!(instruction,
            PluginInstruction::PaletteAgent(request) if matches!(request.action, AgentAction::Prompt { .. }))));
        if conversation != Some("rejected") {
            let expected = if conversation == Some("reset") {
                "Reset command sent."
            } else {
                "Prompt sent"
            };
            let notices: Vec<_> = actions
                .try_iter()
                .filter_map(|(instruction, _)| match instruction {
                    ScreenInstruction::Notify(message, ..) => Some(message),
                    _ => None,
                })
                .collect();
            assert_eq!(notices, [expected]);
            assert!(!frame.contains("Reset command sent."), "{frame}");
            assert!(!frame.contains("continue"), "{frame}");
            assert!(frame.contains("Agent info"), "{frame}");
            assert!(frame.contains("Weekly") && frame.contains("75%"), "{frame}");
        } else {
            assert!(frame.contains("Prompt:"), "{frame}");
            assert!(frame.contains("Send failed"), "{frame}");
            assert!(frame.contains("continue"), "{frame}");
            assert!(frame.contains("with tests"), "{frame}");
            // A provider-level rejection also retains the draft, and a later success clears it.
            for outcome in [AgentOutcome::Rejected, AgentOutcome::Steered] {
                palette_key(&mut screen, BareKey::Enter);
                let retry = loop {
                    let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    if let PluginInstruction::PaletteAgent(request) = instruction {
                        break request;
                    }
                };
                assert!(
                    matches!((&retry.action, &prompt_request.action), (AgentAction::Prompt { submission_id: retry, .. }, AgentAction::Prompt { submission_id: original, .. }) if retry == original)
                );
                assert_eq!(retry.values, vec!["continue\nwith tests"]);
                screen.plugin_palette_instruction(Instruction::AgentReply {
                    client: CLIENT,
                    opening: retry.opening,
                    step: retry.step,
                    reply: Ok(AgentReply::Prompted(AgentResponse::new(outcome))),
                });
                let retried = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
                assert!(retried.contains("Agent info"), "{retried}");
                assert_eq!(
                    retried.contains("continue"),
                    outcome != AgentOutcome::Steered,
                    "{retried}"
                );
                if outcome == AgentOutcome::Rejected {
                    assert!(retried.contains("Rejected"), "{retried}");
                }
            }
        }
    }
}

#[test]
fn prompt_picker_searches_off_thread_and_fills_the_draft_without_sending() {
    use std::sync::Arc;
    use yinz_bus::command_palette::{AgentAction, AgentReply, Instruction, PromptRecord};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = screen();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some("conversation".into()),
                run_id: Some("run".into()),
            }),
        );
    let (tx, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || loop {
        let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && !matches!(request.action, AgentAction::Usage { .. })
        {
            break *request;
        }
    };
    let (tx, to_screen) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    let next_matches = || loop {
        let (instruction, _) = to_screen.recv_timeout(Duration::from_secs(5)).unwrap();
        if let ScreenInstruction::CommandPalette(
            matches @ Instruction::PromptLibraryMatches { .. },
        ) = instruction
        {
            break matches;
        }
    };
    let ctrl_r = |screen: &mut Screen| {
        assert!(screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Char('r')).with_ctrl_modifier()),
            &[],
            false,
            CLIENT,
        ));
    };
    fn widget(screen: &Screen) -> &crate::ui::command_palette::CommandPalette {
        screen.palette.palettes().get(&CLIENT).unwrap().widget()
    }
    let draft = |screen: &Screen| widget(screen).agent_prompt_text();

    palette_search(&mut screen, "provider:codex");
    palette_key(&mut screen, BareKey::Enter);
    let open = next();
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: open.opening,
        step: open.step,
        reply: Ok(AgentReply::History(history_run(vec![]))),
    });
    for _ in 0..2 {
        palette_key(&mut screen, BareKey::Tab);
    }
    screen.command_palette_handles_input(&None, b"my draft", false, CLIENT);
    let agent_view = widget(&screen).view();

    // Esc from the picker returns to the untouched draft, even with the list still loading.
    ctrl_r(&mut screen);
    let load = next();
    assert!(matches!(load.action, AgentAction::PromptLibrary));
    assert_eq!(widget(&screen).query(), "my draft");
    assert_eq!(load.step, widget(&screen).view());
    palette_key(&mut screen, BareKey::Esc);
    assert_eq!(widget(&screen).view(), agent_view);
    assert_eq!(draft(&screen).as_deref(), Some("my draft"));
    let oversized = "a".repeat(2_600);
    let prompts: Arc<[PromptRecord]> = ["newest", "fix\nthe build", "fix the tests", &oversized]
        .into_iter()
        .chain(std::iter::repeat_n("another prompt", 96))
        .map(|text| PromptRecord {
            text: Arc::from(text),
            description: "codex · 1h".into(),
        })
        .collect();
    // A load finishing after its view closed is ignored.
    screen.plugin_palette_instruction(Instruction::PromptLibraryLoaded {
        client: CLIENT,
        opening: load.opening,
        view: load.step,
        prompts: Ok(prompts.clone()),
    });
    assert_eq!(widget(&screen).view(), agent_view);

    ctrl_r(&mut screen);
    let load = loop {
        let request = next();
        if matches!(request.action, AgentAction::PromptLibrary) {
            break request;
        }
    };
    for _ in 0.."my draft".len() {
        palette_key(&mut screen, BareKey::Backspace);
    }
    screen.command_palette_handles_input(&None, oversized.as_bytes(), false, CLIENT);
    screen.plugin_palette_instruction(Instruction::PromptLibraryLoaded {
        client: CLIENT,
        opening: load.opening,
        view: load.step,
        prompts: Ok(prompts),
    });
    // Oversized atoms still deliver a completed generation and leave the query intact.
    let oversized_matches = next_matches();
    assert!(matches!(
        &oversized_matches,
        Instruction::PromptLibraryMatches { matches, .. } if matches.is_empty()
    ));
    screen.plugin_palette_instruction(oversized_matches);
    assert_eq!(widget(&screen).query(), oversized);
    assert!(widget(&screen).selected_entry().is_none());
    palette_key(&mut screen, BareKey::Enter);
    assert_ne!(widget(&screen).view(), agent_view);

    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Char('u')).with_ctrl_modifier()),
        &[],
        false,
        CLIENT,
    );
    screen.plugin_palette_instruction(next_matches());
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    assert!(widget(&screen).selected_entry().is_some());
    screen.command_palette_handles_input(&None, b"fix", false, CLIENT);
    let pending = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        pending.contains("Searching prompts") && !pending.contains("Enter Choose"),
        "{pending}"
    );
    assert!(widget(&screen).selected_entry().is_none());
    // A normal query after an oversized one can still search and accept a prompt.
    let first = next_matches();
    let Instruction::PromptLibraryMatches {
        opening,
        view,
        generation,
        ref matches,
        ..
    } = first
    else {
        unreachable!();
    };
    assert_eq!(matches, &[1, 2]);

    // A newer query makes the earlier generation's results stale.
    screen.command_palette_handles_input(&None, b" tests", false, CLIENT);
    let second = next_matches();
    screen.plugin_palette_instruction(second);
    let shown = |screen: &Screen| {
        widget(screen)
            .selected_entry()
            .map(|entry| entry.id.clone())
    };
    assert_eq!(shown(&screen).as_deref(), Some("prompt-library:2"));
    screen.plugin_palette_instruction(first.clone());
    assert_eq!(shown(&screen).as_deref(), Some("prompt-library:2"));

    // New results start from the top, even with a lower row explicitly selected.
    let results = Instruction::PromptLibraryMatches {
        client: CLIENT,
        opening,
        view,
        generation: generation + 1,
        matches: vec![1, 2],
    };
    screen.plugin_palette_instruction(results.clone());
    assert_eq!(shown(&screen).as_deref(), Some("prompt-library:1"));
    palette_key(&mut screen, BareKey::Down);
    assert_eq!(shown(&screen).as_deref(), Some("prompt-library:2"));
    screen.plugin_palette_instruction(results);
    assert_eq!(shown(&screen).as_deref(), Some("prompt-library:1"));

    // Rows ranking an older query can't be accepted: Enter waits for the newer results.
    screen.command_palette_handles_input(&None, b"!", false, CLIENT);
    let newer = next_matches();
    palette_key(&mut screen, BareKey::Enter);
    assert_ne!(widget(&screen).view(), agent_view);
    assert_eq!(draft(&screen), None);
    screen.plugin_palette_instruction(newer);
    screen.plugin_palette_instruction(Instruction::PromptLibraryMatches {
        client: CLIENT,
        opening,
        view,
        generation: generation + 2,
        matches: vec![1, 2],
    });

    // Enter fills the draft, line breaks intact, and returns to the prompt without sending.
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(widget(&screen).view(), agent_view);
    assert_eq!(draft(&screen).as_deref(), Some("fix\nthe build"));
    // Polling restarts for the agent view, and only the next Enter submits.
    let poll = next();
    assert!(matches!(poll.action, AgentAction::History(_)), "{poll:?}");
    palette_key(&mut screen, BareKey::Enter);
    let submit = loop {
        let request = next();
        if matches!(request.action, AgentAction::Prompt { .. }) {
            break request;
        }
    };
    assert_eq!(submit.values, ["fix\nthe build"]);
}

#[test]
fn agent_prompt_retries_keep_identity_and_unsuccessful_submissions_restart_polling() {
    use std::sync::atomic::Ordering;
    use yinz_bus::command_palette::{AgentAction, AgentReply, AgentRequest, Instruction};
    use yinz_types::agent::control::{AgentOutcome, AgentResponse};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    for failure in ["error", "rejected", "cancelled", "dispatch"] {
        let mut screen = screen();
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(
                PaneId::Terminal(TerminalId::new(1)),
                Some(AgentInfo {
                    kind: "codex".into(),
                    state: AgentState::Idle,
                    source: AgentSource::Reported,
                    detail: None,
                    waiting_on: None,
                    wait_reason: None,
                    wait_needs_a_person: false,
                    cwd: None,
                    session_id: Some("conversation".into()),
                    run_id: Some("run".into()),
                }),
            );
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction
                && !matches!(request.action, AgentAction::Usage { .. })
            {
                break *request;
            }
        };
        let (tx, ticks) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
        let next_tick = || loop {
            let (instruction, _) = ticks.recv_timeout(Duration::from_secs(5)).unwrap();
            if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
                instruction
            {
                break tick;
            }
        };
        let reply = |request: &AgentRequest, reply| Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply,
        };
        let id = |request: &AgentRequest| {
            let AgentAction::Prompt { submission_id, .. } = &request.action else {
                panic!("expected prompt, got {:?}", request.action);
            };
            submission_id.clone()
        };
        palette_search(&mut screen, "provider:codex");
        palette_key(&mut screen, BareKey::Enter);
        screen.plugin_palette_instruction(reply(
            &next(),
            Ok(AgentReply::History(history_run(vec![]))),
        ));
        let old_tick = next_tick();
        screen.plugin_palette_instruction(old_tick.clone());
        let poll = next();
        assert!(matches!(poll.action, AgentAction::History(_)));
        for _ in 0..2 {
            palette_key(&mut screen, BareKey::Tab);
        }
        screen.command_palette_handles_input(&None, b"continue", false, CLIENT);
        let original = if failure == "dispatch" {
            let saved = screen.core.bus.senders.to_plugin.clone();
            let (tx, disconnected) = channels::unbounded();
            drop(disconnected);
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
            palette_key(&mut screen, BareKey::Enter);
            screen.core.bus.senders.to_plugin = saved;
            None
        } else {
            palette_key(&mut screen, BareKey::Enter);
            let request = next();
            if failure == "cancelled" {
                let receiver = screen_wired_to_server(&mut screen);
                let mut grid = grid_for_render_snapshot(SIZE);
                let busy = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
                assert!(busy.contains("Esc stops waiting"), "{busy}");
                palette_key(&mut screen, BareKey::Esc);
                assert!(!request.active.load(Ordering::Acquire));
                // A late success after cancelling the wait must not clear the draft.
                screen.plugin_palette_instruction(reply(
                    &request,
                    Ok(AgentReply::Prompted(AgentResponse::new(AgentOutcome::Ok))),
                ));
            } else {
                let response = if failure == "error" {
                    Err("Uncertain peer reply".into())
                } else {
                    Ok(AgentReply::Prompted(AgentResponse::new(
                        AgentOutcome::Rejected,
                    )))
                };
                screen.plugin_palette_instruction(reply(&request, response));
            }
            Some(request)
        };
        assert!(!poll.active.load(Ordering::Acquire));
        screen
            .plugin_palette_instruction(reply(&poll, Ok(AgentReply::History(history_run(vec![])))));
        screen.plugin_palette_instruction(old_tick);
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let before = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(before.contains("continue"), "{failure}: {before}");
        let error = match failure {
            "error" => "Uncertain peer reply",
            "rejected" => "Rejected",
            "dispatch" => "Send prompt:",
            "cancelled" => "Prompt may have been sent. Check the pane before retrying.",
            _ => "",
        };
        assert!(before.contains(error), "{failure}: {before}");
        // Only the re-armed timer can restart history: the cancelled reply and
        // previously consumed tick above cannot schedule or start another poll.
        screen.plugin_palette_instruction(next_tick());
        let refreshed = next();
        assert!(matches!(refreshed.action, AgentAction::History(_)));
        screen.plugin_palette_instruction(reply(
            &refreshed,
            Ok(AgentReply::History(history_run(vec![]))),
        ));
        let after = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(
            after.contains("continue") && after.contains(error),
            "{failure}: {after}"
        );
        palette_key(&mut screen, BareKey::Enter);
        let retry = next();
        if let Some(original) = original {
            assert_eq!(id(&retry), id(&original));
        }
        assert_eq!(retry.values, vec!["continue"]);
        palette_key(&mut screen, BareKey::Esc);
        screen.command_palette_handles_input(&None, b" again", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        let edited = next();
        assert_ne!(id(&edited), id(&retry));
        assert_eq!(edited.values, vec!["continue again"]);
        screen.plugin_palette_instruction(reply(
            &edited,
            Ok(AgentReply::Prompted(AgentResponse::new(AgentOutcome::Ok))),
        ));
        let cleared = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert!(!cleared.contains("continue"), "{cleared}");
        screen.plugin_palette_instruction(reply(
            &next(),
            Ok(AgentReply::History(history_run(vec![]))),
        ));
        screen.command_palette_handles_input(&None, b"continue again", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        let fresh = next();
        assert_ne!(id(&fresh), id(&edited));
        assert_eq!(fresh.values, edited.values);
    }
}

#[test]
fn live_agent_palette_resolves_osc_status_for_presentation_filtering_and_order() {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = screen();
    let pane_id = PaneId::Terminal(TerminalId::new(1));
    let agent = AgentInfo {
        kind: "codex".into(),
        state: AgentState::Busy,
        source: AgentSource::Reported,
        detail: Some("local task".into()),
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: Some("conversation".into()),
        run_id: None,
    };
    screen.with_pane(pane_id, |pane| {
        pane.terminal_mut()
            .unwrap()
            .set_agent_info(Some(agent.clone()));
        pane.terminal_mut().unwrap().set_last_hook_at_ms(100);
    });
    screen.log_and_report_session_state().unwrap();
    for (name, stamp, state) in [
        ("busy", 200, AgentState::Busy),
        ("waiting", 50, AgentState::Waiting),
    ] {
        let peer = warp_peer(&mut screen, name);
        for pane in screen
            .core
            .peer_sessions_cache
            .get_mut(&peer)
            .unwrap()
            .panes
            .panes
            .values_mut()
            .flatten()
        {
            pane.process.last_hook_at_ms = Some(stamp);
            let agent = pane.process.agent.as_mut().unwrap();
            agent.state = state;
            agent.wait_reason = (state == AgentState::Waiting)
                .then_some(yinz_types::agent::AgentWaitReason::Permission);
            agent.detail = Some(format!("{name} task"));
            agent.waiting_on = agent.detail.clone();
        }
    }
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    for (report, state, names) in [
        (
            // OSC text fields are base64; this message is "local task".
            "blocked:kind=question:app=codex:msg=bG9jYWwgdGFzaw==",
            AgentState::Waiting,
            ["local task", "busy task", "waiting task"],
        ),
        (
            "clear",
            AgentState::Busy,
            ["busy task", "waiting task", "local task"],
        ),
    ] {
        screen
            .get_active_tab_mut(CLIENT)
            .unwrap()
            .handle_pty_bytes(
                TerminalId::new(1),
                format!("\x1b]7501;state={report}\x07").into_bytes(),
            )
            .unwrap();
        assert_eq!(
            screen.get_pane_info(pane_id).unwrap().process.agent,
            Some(agent.clone())
        );
        let local = screen
            .live_palette_agents()
            .into_iter()
            .find(|live| live.session == screen.core.session_name)
            .unwrap();
        assert_eq!(local.pane.process.agent, Some(agent.clone()));
        assert_eq!(local.presentation().unwrap().state, state);
        assert_eq!(local.metadata["state"], state.to_string().to_lowercase());

        palette_search(&mut screen, "provider:codex");
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let positions = names.map(|name| {
            frame
                .find(name)
                .unwrap_or_else(|| panic!("missing {name}: {frame}"))
        });
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{frame}"
        );
        screen.toggle_command_palette(CLIENT);
        for (query, expected) in [
            ("state:waiting", AgentState::Waiting),
            ("state:busy", AgentState::Busy),
        ] {
            palette_search(&mut screen, query);
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert_eq!(frame.contains("local task"), state == expected, "{frame}");
            if state == AgentState::Waiting && state == expected {
                assert!(frame.contains("! codex  needs input"), "{frame}");
            }
            screen.toggle_command_palette(CLIENT);
        }
    }
}

fn screen_with_peer_agents() -> Screen {
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = screen();
    let pane = PaneId::Terminal(TerminalId::new(1));
    screen.with_pane(pane, |pane| {
        let terminal = pane.terminal_mut().unwrap();
        terminal.set_agent_info(Some(AgentInfo {
            kind: "codex".into(),
            state: AgentState::Busy,
            source: AgentSource::Reported,
            detail: Some("local task".into()),
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: None,
            session_id: None,
            run_id: None,
        }));
        terminal.set_last_hook_at_ms(100);
    });
    warp_peer(&mut screen, "older");
    warp_peer(&mut screen, "newer");
    screen
}

fn visible_agents(screen: &mut Screen) -> Vec<String> {
    screen.prepare_command_palette_render();
    screen.palette.palettes()[&CLIENT]
        .widget()
        .visible_entry_ids()
        .into_iter()
        .filter(|id| id.starts_with("live-agent:"))
        .map(str::to_owned)
        .collect()
}

fn take_agent_labels(
    rx: &Receiver<(PluginInstruction, ErrorContext)>,
) -> yinz_bus::command_palette::AgentLabelsRequest {
    rx.try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::PaletteAgentLabels(request) => Some(request),
            _ => None,
        })
        .unwrap()
}

fn live_prompt(text: &str, at: i64) -> yinz_bus::command_palette::AgentLabels {
    yinz_bus::command_palette::AgentLabels {
        last_prompt_at_ms: Some(at),
        last_reply: Some(yinz_bus::command_palette::AgentReplyPreview {
            revision: 1,
            created_at_ms: Some(1000 - at),
            text: format!("{text} reply"),
            truncated: false,
        }),
        ..Default::default()
    }
}

#[test]
fn live_agent_finished_is_specific_to_the_viewer_and_conversation() {
    use yinz_types::agent::AgentState;

    let mut screen = screen_with_peer_agents();
    let pane = PaneId::Terminal(TerminalId::new(1));
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .focus_pane_with_id(pane, false, false, other)
        .unwrap();
    let agent = screen.get_pane_info(pane).unwrap().process.agent.unwrap();
    let publish = |screen: &mut Screen, state, conversation: &str| {
        let mut next = agent.clone();
        next.state = state;
        next.session_id = Some(conversation.into());
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(next));
        screen.log_and_report_session_state().unwrap();
    };
    let finished = |screen: &mut Screen, client| {
        screen.open_agents(client);
        screen.palette.palettes()[&client]
            .widget()
            .agent_presentations()
            .values()
            .any(|p| p.finished)
    };

    publish(&mut screen, AgentState::Busy, "one");
    publish(&mut screen, AgentState::Idle, "one");
    assert!(finished(&mut screen, CLIENT));
    assert!(!finished(&mut screen, other));
    publish(&mut screen, AgentState::Idle, "two");
    assert!(!finished(&mut screen, CLIENT));
}

fn finished_peers(screen: &mut Screen, client: ClientId) -> Vec<String> {
    screen.prepare_command_palette_render();
    let widget = screen.palette.palettes()[&client].widget();
    widget
        .agent_presentations()
        .values()
        .filter(|row| row.finished)
        .filter_map(|row| row.peer_session.clone())
        .collect()
}

#[test]
fn live_agent_first_run_binding_preserves_finish_and_checkpoint() {
    use yinz_types::agent::AgentState;
    let mut screen = screen_with_peer_agents();
    let pane = PaneId::Terminal(TerminalId::new(1));
    new_tab(&mut screen, 2, TabId::new(1));
    let mut agent = screen.get_pane_info(pane).unwrap().process.agent.unwrap();
    let mut publish = |screen: &mut Screen, state, run: Option<&str>| {
        agent.state = state;
        agent.run_id = run.map(str::to_owned);
        screen
            .core
            .tabs
            .get_mut(&TabId::new(0))
            .unwrap()
            .set_pane_agent(pane, Some(agent.clone()));
        screen.report_pane_state().unwrap();
        screen.open_agents(CLIENT);
        let finished = screen.palette.palettes()[&CLIENT]
            .widget()
            .agent_presentations()
            .values()
            .any(|row| row.finished);
        let stamp = screen.core.peer_sessions_cache[&screen.core.session_name]
            .agent_finished_at_us
            .get(&pane)
            .copied();
        (finished, stamp)
    };

    let (finished, stamp) = publish(&mut screen, AgentState::Idle, None);
    assert!(finished && stamp.is_some());
    assert_eq!(
        publish(&mut screen, AgentState::Idle, Some("first")),
        (true, stamp)
    );
    assert_eq!(
        publish(&mut screen, AgentState::Idle, Some("second")),
        (false, None)
    );
    assert_eq!(
        publish(&mut screen, AgentState::Busy, Some("second")),
        (false, None)
    );
    assert_eq!(
        publish(&mut screen, AgentState::Waiting, Some("second")),
        (false, None)
    );
    assert_eq!(
        publish(&mut screen, AgentState::Idle, Some("second")),
        (false, None)
    );
}

#[test]
fn live_agent_first_scan_ranks_unobserved_peer_finish_before_or_after_labels() {
    use yinz_bus::command_palette::Instruction;
    use yinz_types::agent::AgentState;

    for labels_first in [true, false] {
        let mut screen = screen_with_peer_agents();
        let pane = PaneId::Terminal(TerminalId::new(1));
        // Even with a stale busy snapshot, a finish before attachment is already seen.
        let mut peers = screen.core.peer_sessions_cache.clone();
        let peer = peers.get_mut("older").unwrap();
        let row = peer.panes.panes.values_mut().flatten().next().unwrap();
        row.process.agent.as_mut().unwrap().state = AgentState::Idle;
        peer.agent_finished_at_us.insert(pane, 1);
        screen
            .update_session_infos(peers.clone(), Default::default())
            .unwrap();
        screen.open_agents(CLIENT);
        assert!(finished_peers(&mut screen, CLIENT).is_empty());
        screen.close_command_palette(CLIENT);

        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        screen.open_agents(CLIENT);
        let request = take_agent_labels(&rx);
        let widget = screen.palette.palettes()[&CLIENT].widget();
        let older = widget
            .agent_metadata()
            .iter()
            .find(|(_, row)| row["session"] == "older")
            .unwrap()
            .0
            .clone();
        let labels = widget
            .agent_metadata()
            .keys()
            .map(|id| {
                (
                    id.clone(),
                    live_prompt("test", if id == &older { 1 } else { 2 }),
                )
            })
            .collect();
        let apply = |screen: &mut Screen| {
            screen.plugin_palette_instruction(Instruction::AgentLabels {
                client: CLIENT,
                opening: request.opening,
                revision: request.revision,
                labels: Ok(labels),
            });
        };
        // Synthetic stamps after both attachments, independent of wall clock precision.
        peers
            .get_mut("older")
            .unwrap()
            .agent_finished_at_us
            .insert(pane, i64::MAX - 1);
        if labels_first {
            apply(&mut screen);
            assert_ne!(visible_agents(&mut screen)[0], older);
            screen
                .update_session_infos(peers.clone(), Default::default())
                .unwrap();
        } else {
            screen
                .update_session_infos(peers.clone(), Default::default())
                .unwrap();
            apply(&mut screen);
        }
        assert_eq!(visible_agents(&mut screen)[0], older);
        assert_eq!(finished_peers(&mut screen, CLIENT), ["older"]);

        select_older_peer(&mut screen);
        palette_key(&mut screen, BareKey::Enter);
        screen.open_agents(CLIENT);
        screen.open_agents(other);
        screen
            .update_session_infos(peers.clone(), Default::default())
            .unwrap();
        assert!(finished_peers(&mut screen, CLIENT).is_empty());
        assert_eq!(finished_peers(&mut screen, other), ["older"]);
        let before = visible_agents(&mut screen);
        peers
            .get_mut("older")
            .unwrap()
            .agent_finished_at_us
            .insert(pane, i64::MAX);
        screen
            .update_session_infos(peers, Default::default())
            .unwrap();
        assert_eq!(finished_peers(&mut screen, CLIENT), ["older"]);
        assert_eq!(visible_agents(&mut screen), before);
    }
}

#[test]
fn live_agent_ambiguous_peer_cannot_transfer_busy_or_checkpoint_finish() {
    use yinz_types::agent::AgentState;
    for stamped in [false, true] {
        let mut screen = screen_with_peer_agents();
        let mut peers = screen.core.peer_sessions_cache.clone();
        let instance = peers["newer"].web_peer_instance.clone();
        let peer = peers.get_mut("older").unwrap();
        peer.web_peer_instance = instance;
        let pane = peer.panes.panes.values_mut().flatten().next().unwrap();
        pane.process.agent.as_mut().unwrap().state = AgentState::Idle;
        if stamped {
            peer.agent_finished_at_us.insert(pane.id, i64::MAX);
        }
        screen
            .update_session_infos(peers.clone(), Default::default())
            .unwrap();
        peers.remove("newer");
        screen
            .update_session_infos(peers, Default::default())
            .unwrap();
        screen.open_agents(CLIENT);
        assert!(finished_peers(&mut screen, CLIENT).is_empty());
    }
}

#[test]
fn live_agent_order_puts_unseen_finishes_before_questions_and_recent_prompts() {
    use yinz_bus::command_palette::Instruction;
    use yinz_types::agent::{AgentState, AgentWaitReason};

    for picker in [false, true] {
        let mut screen = screen_with_peer_agents();
        // Observe both peers working before the palette opens.
        screen.log_and_report_session_state().unwrap();
        let mut peers = screen.core.peer_sessions_cache.clone();
        for (name, state) in [("older", AgentState::Idle), ("newer", AgentState::Waiting)] {
            let peer = peers.get_mut(name).unwrap();
            let pane = peer.panes.panes.values_mut().flatten().next().unwrap();
            let agent = pane.process.agent.as_mut().unwrap();
            agent.state = state;
            if state == AgentState::Waiting {
                agent.wait_reason = Some(AgentWaitReason::Question);
                agent.wait_needs_a_person = true;
            }
        }
        screen
            .update_session_infos(peers, Default::default())
            .unwrap();
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        if picker {
            screen.open_agents(CLIENT);
        } else {
            palette_search(&mut screen, "provider:codex");
        }
        let request = take_agent_labels(&rx);
        let widget = screen.palette.palettes()[&CLIENT].widget();
        let labels = widget
            .agent_metadata()
            .iter()
            .map(|(id, metadata)| {
                let at = match metadata["session"].as_str() {
                    "older" => 10,
                    "newer" => 20,
                    _ => 30,
                };
                (id.clone(), live_prompt("test", at))
            })
            .collect();
        screen.plugin_palette_instruction(Instruction::AgentLabels {
            client: CLIENT,
            opening: request.opening,
            revision: request.revision,
            labels: Ok(labels),
        });
        let order = |screen: &mut Screen| {
            screen.prepare_command_palette_render();
            let widget = screen.palette.palettes()[&CLIENT].widget();
            widget
                .visible_entry_ids()
                .into_iter()
                .filter_map(|id| {
                    widget
                        .agent_presentations()
                        .get(id)
                        .map(|p| (p.peer_session.clone(), p.finished))
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            order(&mut screen),
            [
                (Some("older".into()), true),
                (Some("newer".into()), false),
                (None, false)
            ]
        );
        select_older_peer(&mut screen);
        palette_key(&mut screen, BareKey::Enter);
        screen.open_agents(CLIENT);
        assert_eq!(
            order(&mut screen),
            [
                (Some("newer".into()), false),
                (None, false),
                (Some("older".into()), false)
            ]
        );
    }
}

#[test]
fn live_agent_order_uses_initial_project_and_branch_without_prompt_times() {
    use yinz_bus::command_palette::{AgentLabels, Instruction};

    let mut screen = screen_with_peer_agents();
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.open_agents(CLIENT);
    let initial = visible_agents(&mut screen);
    assert_eq!(initial.len(), 3);
    let respond = |screen: &mut Screen, labels: &[(&str, &str)]| {
        let request = take_agent_labels(&rx);
        screen.plugin_palette_instruction(Instruction::AgentLabels {
            client: CLIENT,
            opening: request.opening,
            revision: request.revision,
            labels: Ok(initial
                .iter()
                .zip(labels)
                .map(|(id, &(project, branch))| {
                    (
                        id.clone(),
                        AgentLabels {
                            project: project.into(),
                            branch: branch.into(),
                            ..Default::default()
                        },
                    )
                })
                .collect()),
        });
    };
    let reversed = [("beta", "a"), ("alpha", "z"), ("alpha", "b")];
    respond(&mut screen, &reversed);
    let sorted = visible_agents(&mut screen);
    assert_eq!(sorted, initial.iter().rev().cloned().collect::<Vec<_>>());
    let refresh = |screen: &mut Screen, labels: &[(&str, &str)]| {
        screen.invalidate_agent_event_projects();
        screen.prepare_command_palette_render();
        respond(screen, labels);
    };
    refresh(
        &mut screen,
        &[("alpha", "a"), ("alpha", "b"), ("beta", "z")],
    );
    assert_eq!(visible_agents(&mut screen), sorted);
    screen.open_agents(CLIENT);
    assert_eq!(visible_agents(&mut screen), initial);

    // An empty first response also completes the read for these sources.
    screen.close_command_palette(CLIENT);
    screen.open_agents(CLIENT);
    respond(&mut screen, &[]);
    assert_eq!(visible_agents(&mut screen), initial);
    screen.open_agents(CLIENT);
    assert_eq!(visible_agents(&mut screen), initial);
    refresh(&mut screen, &reversed);
    assert_eq!(visible_agents(&mut screen), initial);
}

#[test]
fn live_agent_order_appends_arrivals_before_the_first_labels() {
    use yinz_bus::command_palette::Instruction;

    let mut screen = screen_with_peer_agents();
    let late = screen.core.peer_sessions_cache.remove("newer").unwrap();
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.open_agents(CLIENT);
    let initial = visible_agents(&mut screen);
    let stale = take_agent_labels(&rx);
    screen
        .core
        .peer_sessions_cache
        .insert(late.name.clone(), late);
    let appended = visible_agents(&mut screen);
    assert_eq!(appended.len(), 3);
    assert_eq!(appended[..2], initial);
    screen.plugin_palette_instruction(Instruction::AgentLabels {
        client: CLIENT,
        opening: stale.opening,
        revision: stale.revision,
        labels: Ok(Default::default()),
    });
    assert_eq!(visible_agents(&mut screen), appended);
    let current = take_agent_labels(&rx);
    screen.plugin_palette_instruction(Instruction::AgentLabels {
        client: CLIENT,
        opening: current.opening,
        revision: current.revision,
        labels: Ok(appended
            .iter()
            .zip([100, 200, 300])
            .map(|(id, at)| (id.clone(), live_prompt("agent", at)))
            .collect()),
    });
    let [a, b, late] = [0, 1, 2].map(|i| appended[i].as_str());
    assert_eq!(visible_agents(&mut screen), [b, a, late]);
    screen.open_agents(CLIENT);
    assert_eq!(visible_agents(&mut screen), [late, b, a]);
}

fn inspected_run(rx: &Receiver<(PluginInstruction, ErrorContext)>) -> String {
    use yinz_bus::command_palette::{AgentAction, HistoryAction};

    loop {
        let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && let AgentAction::History(HistoryAction::Run { id, .. }) = request.action
        {
            return id;
        }
    }
}

#[test]
fn session_usage_details_survive_initial_history_failure() {
    use yinz_bus::command_palette::{AgentAction, Instruction};
    use yinz_types::agent::SessionUsage;

    let mut screen = screen_with_peer_agents();
    let renders = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.with_pane(PaneId::Terminal(TerminalId::new(1)), |pane| {
        let term = pane.terminal_mut().unwrap();
        let mut agent = term.agent_info().unwrap().clone();
        agent.kind = "demo-agent".into();
        agent.session_id = Some("conversation".into());
        agent.run_id = Some("run".into());
        term.set_agent_info(Some(agent));
        term.set_session_usage(SessionUsage::parse(
            r#"{"total_tokens":18446744073709551615,"cost":{"micros":1,"currency":"USD","estimated":true}}"#,
        ));
    });
    screen.open_agents(CLIENT);
    let local = screen
        .live_palette_agents()
        .into_iter()
        .find(|a| a.current_session);
    screen.open_palette_history(CLIENT, local, None);
    let request = loop {
        let (instruction, _) = rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if let PluginInstruction::PaletteAgent(request) = instruction
            && matches!(request.action, AgentAction::History(_))
        {
            break request;
        }
    };
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Err("Temporary read failure".into()),
    });
    let failed = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(
        failed.contains("Temporary read failure") && failed.contains("Tokens:"),
        "{failed}"
    );
    palette_key(&mut screen, BareKey::Char('d'));
    let details = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(
        details.contains("Reader")
            && details.contains("Tokens: 18446744073709551615")
            && details.contains("Cost: ~USD 0.000001"),
        "{details}"
    );
}

#[test]
fn session_usage_refreshes_for_the_selected_local_or_peer_agent() {
    use yinz_types::agent::SessionUsage;

    let mut screen = screen_with_peer_agents();
    let renders = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let pane = PaneId::Terminal(TerminalId::new(1));
    let usage = |total| SessionUsage::parse(&format!(r#"{{"total_tokens":{total}}}"#));
    let agent = screen
        .with_pane(pane, |pane| {
            let term = pane.terminal_mut().unwrap();
            let mut agent = term.agent_info().unwrap().clone();
            agent.kind = "demo-agent".into();
            agent.session_id = Some("local-conversation".into());
            term.set_agent_info(Some(agent.clone()));
            agent.session_id = Some("peer-conversation".into());
            agent
        })
        .unwrap();
    let peer = screen.core.peer_sessions_cache.get_mut("older").unwrap();
    peer.panes
        .panes
        .values_mut()
        .flatten()
        .next()
        .unwrap()
        .process
        .agent = Some(agent);
    screen.open_agents(CLIENT);
    let local = screen
        .live_palette_agents()
        .into_iter()
        .find(|a| a.current_session);
    screen.open_palette_history(CLIENT, local, None);
    for total in [123, 456] {
        screen.with_pane(pane, |pane| {
            pane.terminal_mut().unwrap().set_session_usage(usage(total));
        });
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(frame.contains(&format!("Tokens: {total}")), "{frame}");
    }
    palette_key(&mut screen, BareKey::Esc);
    select_older_peer(&mut screen);
    palette_key(&mut screen, BareKey::Enter);
    for total in [789, 987] {
        let peer = screen.core.peer_sessions_cache.get_mut("older").unwrap();
        let live = peer.panes.panes.values_mut().flatten().next().unwrap();
        live.process.session_usage = usage(total);
        let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
        assert!(frame.contains(&format!("Tokens: {total}")), "{frame}");
        assert!(!frame.contains("Tokens: 456"), "{frame}");
    }
    screen.core.peer_sessions_cache.remove("older");
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(!frame.contains("Tokens:"), "{frame}");
}

#[test]
fn live_agent_selection_and_inspect_follow_the_peer_after_socket_reuse() {
    let mut screen = screen_with_peer_agents();
    for socket in ["older", "newer"] {
        let peer = screen.core.peer_sessions_cache.get_mut(socket).unwrap();
        let pane = peer.panes.panes.values_mut().flatten().next().unwrap();
        pane.process.agent.as_mut().unwrap().run_id = Some(socket.into());
    }
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen.open_agents(CLIENT);
    let initial = visible_agents(&mut screen);
    select_older_peer(&mut screen);
    reuse_peer_socket(&mut screen, false);
    assert_eq!(visible_agents(&mut screen), initial);
    palette_key(&mut screen, BareKey::Enter);
    assert_eq!(inspected_run(&rx), "older");
}

fn select_older_peer(screen: &mut Screen) {
    let widget = screen.palette.state_mut(CLIENT).widget_mut();
    let id = widget
        .agent_metadata()
        .iter()
        .find(|(_, metadata)| metadata["session"] == "older")
        .unwrap()
        .0
        .clone();
    widget.select_id(&id);
    assert_eq!(widget.held_id(), Some(id.as_str()));
}

fn reuse_peer_socket(screen: &mut Screen, published: bool) {
    let mut peers = screen.core.peer_sessions_cache.clone();
    let mut original = peers.remove("older").unwrap();
    if published {
        original.name = "renamed".into();
    }
    peers.insert("renamed".into(), original);
    let replacement = peers.remove("newer").unwrap();
    peers.insert("older".into(), replacement);
    screen
        .update_session_infos(peers, Default::default())
        .unwrap();
}

#[test]
fn peer_prompt_follows_the_verified_instance_on_submit_and_retry_or_keeps_the_draft() {
    use yinz_bus::command_palette::{AgentAction, Instruction};

    for case in ["rename", "duplicate", "legacy", "malformed", "replaced"] {
        let mut screen = screen_with_peer_agents();
        let peers = &mut screen.core.peer_sessions_cache;
        for socket in ["older", "newer"] {
            let peer = peers.get_mut(socket).unwrap();
            let pane = peer.panes.panes.values_mut().flatten().next().unwrap();
            pane.process.agent.as_mut().unwrap().session_id = Some("same-conversation".into());
        }
        let instance = peers["older"].web_peer_instance.clone().unwrap();
        match case {
            "duplicate" => {
                peers.get_mut("newer").unwrap().web_peer_instance = Some(instance.clone())
            },
            "legacy" => peers.get_mut("older").unwrap().web_peer_instance = None,
            "malformed" => {
                peers.get_mut("older").unwrap().web_peer_instance = Some("invalid".into())
            },
            _ => {},
        }
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        screen.open_agents(CLIENT);
        select_older_peer(&mut screen);
        palette_key(&mut screen, BareKey::Enter);
        palette_key(&mut screen, BareKey::Char('p'));
        screen.command_palette_handles_input(&None, b"private draft", false, CLIENT);
        if case == "rename" {
            reuse_peer_socket(&mut screen, false);
        } else if case == "replaced" {
            screen
                .core
                .peer_sessions_cache
                .get_mut("older")
                .unwrap()
                .web_peer_instance = Some(uuid::Uuid::new_v4().to_string());
        }
        let prompt = || {
            rx.try_iter()
                .find_map(|(instruction, _)| match instruction {
                    PluginInstruction::PaletteAgent(request)
                        if matches!(request.action, AgentAction::Prompt { .. }) =>
                    {
                        Some(request)
                    },
                    _ => None,
                })
        };
        palette_key(&mut screen, BareKey::Enter);
        if case != "rename" {
            assert!(prompt().is_none(), "{case}");
            assert_eq!(
                screen.palette.palettes()[&CLIENT]
                    .widget()
                    .agent_prompt_text()
                    .as_deref(),
                Some("private draft"),
                "{case}"
            );
            continue;
        }
        let mut previous = None;
        for socket in ["renamed", "again"] {
            let request = prompt().expect("expected a peer prompt");
            let AgentAction::Prompt {
                pane_id,
                session_id,
                peer: Some(peer),
                submission_id,
            } = request.action
            else {
                panic!("missing peer guard")
            };
            assert_eq!(request.values, ["private draft"]);
            assert_eq!(pane_id, PaneId::Terminal(TerminalId::new(1)));
            assert_eq!(session_id.as_deref(), Some("same-conversation"));
            assert_eq!(peer.socket.as_str(), socket);
            assert_eq!(peer.instance, instance);
            assert_eq!(peer.kind, "codex");
            if let Some(original) = previous.replace(submission_id.clone()) {
                assert_eq!(submission_id, original);
                break;
            }
            screen.plugin_palette_instruction(Instruction::AgentReply {
                client: CLIENT,
                opening: request.opening,
                step: request.step,
                reply: Err("Prompt outcome unknown".into()),
            });
            let mut peers = screen.core.peer_sessions_cache.clone();
            let original = peers.remove("renamed").unwrap();
            peers.insert("again".into(), original);
            screen
                .update_session_infos(peers, Default::default())
                .unwrap();
            palette_key(&mut screen, BareKey::Enter);
        }
    }
}

#[test]
fn peer_history_refresh_keeps_project_and_branch_in_details() {
    use yinz_bus::command_palette::{AgentLabels, Instruction};
    let mut screen = screen_with_peer_agents();
    let renders = screen_wired_to_server(&mut screen);
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (tx, ticks) = channels::unbounded();
    screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
    screen.open_agents(CLIENT);
    let request = take_agent_labels(&rx);
    let labels = request
        .sources
        .into_iter()
        .map(|source| {
            (
                source.id,
                AgentLabels {
                    project: "yinz".into(),
                    branch: "topic".into(),
                    ..Default::default()
                },
            )
        })
        .collect();
    screen.plugin_palette_instruction(Instruction::AgentLabels {
        client: CLIENT,
        opening: request.opening,
        revision: request.revision,
        labels: Ok(labels),
    });
    select_older_peer(&mut screen);
    palette_key(&mut screen, BareKey::Enter);
    loop {
        let (instruction, _) = ticks
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if let ScreenInstruction::CommandPalette(tick @ Instruction::HistoryTick { .. }) =
            instruction
        {
            screen.plugin_palette_instruction(tick);
            break;
        }
    }
    let details = palette_text_position(&mut screen, CLIENT, "Details");
    screen.handle_mouse_event(MouseEvent::new_left_press_event(details), CLIENT);
    let mut grid = grid_for_render_snapshot(SIZE);
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    assert!(
        frame.contains("project: yinz") && frame.contains("branch: topic"),
        "{frame}"
    );
}

#[test]
fn live_agent_info_focus_uses_the_current_socket_without_conversation_or_run_ids() {
    for disappeared in [false, true] {
        let mut screen = screen_with_peer_agents();
        let renders = screen_wired_to_server(&mut screen);
        screen.open_agents(CLIENT);
        select_older_peer(&mut screen);
        palette_key(&mut screen, BareKey::Enter);
        reuse_peer_socket(&mut screen, true);
        if disappeared {
            screen.core.peer_sessions_cache.remove("renamed");
        }
        let focus = palette_text_position(&mut screen, CLIENT, "Focus");
        screen.handle_mouse_event(MouseEvent::new_left_press_event(focus), CLIENT);
        if disappeared {
            let mut grid = grid_for_render_snapshot(SIZE);
            let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
            assert!(frame.contains("changed identity"), "{frame}");
        } else {
            loop {
                if let ServerInstruction::SwitchSession(target, client, _) =
                    renders.recv_timeout(Duration::from_secs(5)).unwrap().0
                {
                    assert_eq!(client, CLIENT);
                    assert_eq!(target.name, Some("renamed".into()));
                    assert_eq!(target.pane_id, Some(PaneId::Terminal(TerminalId::new(1))));
                    break;
                }
            }
        }
    }
}

#[test]
fn live_agent_selection_requires_a_new_choice_for_missing_or_ambiguous_peers() {
    for case in ["replaced", "legacy", "duplicate"] {
        let mut screen = screen_with_peer_agents();
        if case != "replaced" {
            let instance = screen.core.peer_sessions_cache["newer"]
                .web_peer_instance
                .clone();
            screen
                .core
                .peer_sessions_cache
                .get_mut("older")
                .unwrap()
                .web_peer_instance = if case == "legacy" { None } else { instance };
        }
        screen.open_agents(CLIENT);
        select_older_peer(&mut screen);
        let retained = screen
            .live_palette_agents()
            .into_iter()
            .find(|agent| agent.session.as_str() == "older")
            .unwrap();
        let mut peers = screen.core.peer_sessions_cache.clone();
        if case == "replaced" {
            peers.get_mut("older").unwrap().web_peer_instance =
                Some(uuid::Uuid::new_v4().to_string());
        }
        screen
            .update_session_infos(peers, Default::default())
            .unwrap();
        screen.prepare_command_palette_render();
        assert!(screen.live_agent_focus_action(&retained).is_err(), "{case}");
        let widget = screen.palette.palettes()[&CLIENT].widget();
        assert!(widget.selected_entry().is_none(), "{case}");
        screen.command_palette_handles_input(
            &Some(KeyWithModifier::new(BareKey::Enter).with_ctrl_modifier()),
            &[],
            false,
            CLIENT,
        );
        palette_key(&mut screen, BareKey::Enter);
        assert!(screen.palette.palettes()[&CLIENT].widget().agent_picker());
        select_older_peer(&mut screen);
    }
}

#[test]
fn live_agent_order_and_inspect_use_distinct_replies_for_aliased_peer_panes() {
    use yinz_bus::command_palette::Instruction;

    let mut screen = screen_with_peer_agents();
    for socket in ["newer", "older"] {
        let peer = screen.core.peer_sessions_cache.get_mut(socket).unwrap();
        peer.name = "older".into();
        let pane = peer.panes.panes.values_mut().flatten().next().unwrap();
        pane.process.agent.as_mut().unwrap().run_id = Some(socket.into());
    }
    for peer in screen
        .live_palette_agents()
        .into_iter()
        .filter(|a| !a.current_session)
    {
        assert!(matches!(screen.live_agent_focus_action(&peer),
            Ok(Action::SwitchSession { name, .. }) if Some(name.to_string()) == peer.run()));
    }
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let renders = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    screen.open_agents(CLIENT);
    let request = take_agent_labels(&rx);
    let labels = request
        .sources
        .iter()
        .map(|source| {
            let (text, stamp) = match &source.run {
                Some(run) => {
                    assert_eq!(run.session.as_str(), "older");
                    assert!(!run.include_legacy);
                    (run.id.as_str(), if run.id == "newer" { 300 } else { 100 })
                },
                None => ("local", 200),
            };
            (source.id.clone(), live_prompt(text, stamp))
        })
        .collect();
    screen.plugin_palette_instruction(Instruction::AgentLabels {
        client: CLIENT,
        opening: request.opening,
        revision: request.revision,
        labels: Ok(labels),
    });
    let frame = render_frame_into(&mut screen, &renders, CLIENT, &mut grid);
    let positions = ["newer", "local", "older"].map(|name| {
        frame
            .find(&format!("↳ {name} reply"))
            .unwrap_or_else(|| panic!("{frame}"))
    });
    assert!(
        positions[0] < positions[1] && positions[1] < positions[2],
        "{frame}"
    );
    let ids = visible_agents(&mut screen);
    assert_eq!(ids.len(), 3);
    assert_ne!(ids[0], ids[2]);
    for (index, expected) in [(0, "newer"), (2, "older")] {
        screen
            .palette
            .state_mut(CLIENT)
            .widget_mut()
            .select_id(&ids[index]);
        palette_key(&mut screen, BareKey::Enter);
        assert_eq!(inspected_run(&rx), expected);
        screen.open_agents(CLIENT);
    }
    screen
        .core
        .peer_sessions_cache
        .get_mut("newer")
        .unwrap()
        .name = "newer".into();
    assert_eq!(visible_agents(&mut screen), ids);
}

#[test]
fn live_agent_order_survives_hook_and_state_updates_in_root_and_picker() {
    use yinz_types::agent::AgentState;
    for picker in [false, true] {
        let mut screen = screen_with_peer_agents();
        let pane_id = PaneId::Terminal(TerminalId::new(1));
        for (name, stamp) in [("older", Some(50)), ("newer", Some(200))] {
            for pane in screen
                .core
                .peer_sessions_cache
                .get_mut(name)
                .unwrap()
                .panes
                .panes
                .values_mut()
                .flatten()
            {
                pane.process.last_hook_at_ms = stamp;
                pane.process.agent.as_mut().unwrap().detail = Some(format!("{name} task"));
            }
        }
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        palette_search(
            &mut screen,
            if picker { "Agents" } else { "provider:codex" },
        );
        if picker {
            palette_key(&mut screen, BareKey::Enter);
        }
        let assert_order = |frame: &str, names: [&str; 3]| {
            let positions = names.map(|name| {
                frame
                    .find(name)
                    .unwrap_or_else(|| panic!("missing {name}:\n{frame}"))
            });
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "{frame}"
            );
        };
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_order(&frame, ["newer task", "older task", "local task"]);
        screen.with_pane(pane_id, |pane| {
            pane.terminal_mut().unwrap().set_last_hook_at_ms(300)
        });
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_order(&frame, ["newer task", "older task", "local task"]);
        for name in ["older", "newer"] {
            for pane in screen
                .core
                .peer_sessions_cache
                .get_mut(name)
                .unwrap()
                .panes
                .panes
                .values_mut()
                .flatten()
            {
                pane.process.last_hook_at_ms = None;
                let agent = pane.process.agent.as_mut().unwrap();
                agent.state = AgentState::Waiting;
                agent.wait_reason =
                    (name == "older").then_some(yinz_types::agent::AgentWaitReason::Question);
                agent.waiting_on = agent.detail.clone();
            }
        }
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_order(&frame, ["newer task", "older task", "local task"]);
        assert!(frame.contains("needs input"), "{frame}");

        // On reopening only the classified question jumps ahead.
        screen.open_agents(CLIENT);
        let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        assert_order(&frame, ["older task", "newer task", "local task"]);
    }
}

#[test]
fn expanded_palette_quota_clips_notifications_and_releases_rasters_with_the_view() {
    use crate::screen::Notification;
    use yinz_bus::command_palette::{AgentAction, Instruction};
    use yinz_types::agent::control::{ProviderUsage, ProviderUsageStatus, ProviderUsageWindow};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};
    use yinz_types::pane_size::{SizeInPixels, Viewport};
    use yinz_types::{
        animation::Tween, input::options::NotificationPosition, internal_ids::NotificationId,
    };
    let mut screen = screen();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_agent(
            PaneId::Terminal(TerminalId::new(1)),
            Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: None,
                run_id: None,
            }),
        );
    screen
        .core
        .kitty_host_capabilities
        .borrow_mut()
        .insert(CLIENT, true);
    screen.core.client_cell_pixel_sizes.insert(
        CLIENT,
        Some(SizeInPixels {
            width: 8,
            height: 18,
        }),
    );
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let open = |screen: &mut Screen| {
        palette_search(screen, "provider:codex");
        palette_key(screen, BareKey::Enter);
        let request = loop {
            let (instruction, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction
                && matches!(request.action, AgentAction::Usage { .. })
            {
                break request;
            }
        };
        screen.plugin_palette_instruction(Instruction::UsageReply {
            client: CLIENT,
            opening: request.opening,
            view: request.step,
            usage: ProviderUsage {
                provider: "codex".into(),
                status: ProviderUsageStatus::Ok,
                observed_at_ms: None,
                plan: None,
                message: None,
                windows: vec![ProviderUsageWindow {
                    label: "7d".into(),
                    used_percent: 75.0,
                    resets_at_ms: None,
                }],
            },
        });
    };
    open(&mut screen);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 1);
    let full = screen.core.client_kitty_host_state.borrow()[&CLIENT]
        .live_placements
        .values()
        .next()
        .unwrap()
        .geometry;
    assert_eq!((full.source_px_width, full.source_px_height), (144, 36));
    let now = std::time::Instant::now();
    screen.core.pinned_now = Some(now);
    let id = NotificationId::new(99);
    let mut notification = Notification::new(
        id,
        "Quota refresh finished; notification above the quota".into(),
        None,
        None,
        now,
    );
    notification.reveal = Tween::settled(1.0);
    screen.notices.notifications.push(notification);
    screen.notices.notification_position = NotificationPosition::TopRight;
    let surface = Viewport {
        x: 0,
        y: 0,
        cols: SIZE.cols,
        rows: SIZE.rows,
    };
    let settled_y = screen.notification_layout(surface, now, CLIENT)[0].y;
    for (y, visible_rows) in [
        (full.cell_y + 1, 1),
        (full.cell_y, 0),
        (full.cell_y + 3, 2),
        (full.cell_y, 0),
    ] {
        screen.notices.notifications[0].y_offset = Tween::settled(y as f32 - settled_y as f32);
        render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
        let visible_pixels: usize = screen.core.client_kitty_host_state.borrow()[&CLIENT]
            .live_placements
            .values()
            .filter(|record| record.geometry.internal_image_id == full.internal_image_id)
            .map(|record| record.geometry.source_px_width * record.geometry.source_px_height)
            .sum();
        assert_eq!(visible_pixels, 144 * 18 * visible_rows);
        assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 1);
    }
    screen.dismiss_notification(id, now).unwrap();
    screen.core.pinned_now = Some(now + Duration::from_secs(1));
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    let restored: Vec<_> = screen.core.client_kitty_host_state.borrow()[&CLIENT]
        .live_placements
        .values()
        .map(|record| record.geometry)
        .collect();
    assert_eq!(restored, [full]);
    screen
        .resize_to_screen(Size { cols: 40, rows: 24 })
        .unwrap();
    grid.change_size(24, 40);
    let compact = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 0);
    assert!(compact.contains("Weekly · 25%"), "{compact}");
    screen.resize_to_screen(SIZE).unwrap();
    grid.change_size(SIZE.rows, SIZE.cols);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 1);
    palette_key(&mut screen, BareKey::Esc);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 0);
    screen.close_command_palette(CLIENT);
    open(&mut screen);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 1);
    // A tab-level palette can straddle framed pane contents. Even with a proven
    // graphics-capable viewer its text meter must survive that layout.
    let tab = screen.get_active_tab_mut(CLIENT).unwrap();
    for (parent, child) in [(1, 2), (1, 3), (2, 4), (1, 5), (2, 6), (3, 7), (4, 8)] {
        tab.vertical_split_of_pane_id(
            PaneId::Terminal(TerminalId::new(child)),
            None,
            None,
            PaneId::Terminal(TerminalId::new(parent)),
            None,
            Some(false),
        )
        .unwrap();
    }
    use yinz_types::render_negotiation::{Offer, Request};
    screen
        .negotiate_render(CLIENT, Request::Offer(Offer::reader(None)))
        .unwrap();
    screen.render_to_clients().unwrap();
    let mut fallback = false;
    for (instruction, _) in receiver.try_iter() {
        if let ServerInstruction::RenderFrames(frames) = instruction
            && let Some(frame) = frames.get(&CLIENT)
        {
            let view = yinz_types::structured_render::decode(frame).unwrap();
            assert!(view.graphics().iter().all(|r| !matches!(
                r,
                yinz_types::structured_render::GraphicsRecord::Placement { .. }
            )));
            fallback |= view.rows().any(|(_, cells)| {
                cells
                    .iter()
                    .map(|c| c.character())
                    .collect::<String>()
                    .contains("25%")
            });
        }
    }
    assert!(fallback, "the native palette must retain its textual quota");
    screen.close_command_palette(CLIENT);
    assert_eq!(screen.core.kitty_image_store.borrow().image_count(), 0);
}

#[test]
fn history_hit_cancelled_earlier_page_cannot_replace_reader() {
    history_navigation_case(None, false, true);
}

#[test]
fn history_hit_earlier_page_preserves_selection_without_automatic_backfill() {
    history_navigation_case(None, false, false);
}

#[test]
fn hook_flash_renders_matching_agent_in_both_views_and_clock_restores_dot() {
    use crate::screen::thread_main::apply_queued_agent_report;
    use yinz_types::agent::report::{AgentReport, AgentReportState};
    use yinz_types::agent::AgentEvent;
    use yinz_types::animation::FRAME_PERIOD;
    let start = std::time::Instant::now();
    let (mut screen, jobs) = screen_with_background_jobs(SIZE);
    for colors in [
        &mut screen.core.style.colors.text_unselected,
        &mut screen.core.style.colors.text_selected,
    ] {
        colors.emphasis_0 = yinz_types::colors::PaletteColor::Rgb((17, 80, 190));
        colors.emphasis_2 = yinz_types::colors::PaletteColor::Rgb((40, 170, 50));
    }
    new_tab(&mut screen, 1, TabId::new(0));
    screen.core.pinned_now = Some(start);
    let pane = PaneId::Terminal(TerminalId::new(1));
    let busy = yinz_types::agent::AgentInfo {
        kind: "codex".into(),
        state: yinz_types::agent::AgentState::Busy,
        source: yinz_types::agent::AgentSource::Reported,
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd: None,
        session_id: None,
        run_id: None,
    };
    crate::screen::apply_pane_agent_report(&mut screen, pane, Some(busy)).unwrap();
    // A peer with the same pane ID must retain its ordinary dot.
    warp_peer(&mut screen, "peer");
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    palette_search(&mut screen, "provider:codex");
    let dots = |grid: &crate::panes::grid::Grid| {
        grid.as_character_lines()
            .into_iter()
            .flatten()
            .filter(|cell| cell.character == '●')
            .map(|cell| cell.styles.foreground)
            .collect::<Vec<_>>()
    };
    let send_hook = |screen: &mut Screen| {
        let hook = flat_hook(json!({
            "hook_event_name": "PreCompact",
        }));
        apply_queued_agent_report(
            screen,
            &AgentReport {
                report_id: "flash".into(),
                process_id: ProcessId::new(1),
                pane_id: pane,
                kind: "codex".into(),
                state: AgentReportState::Unchanged,
                event: Some(AgentEvent::from_hook(
                    "codex",
                    TerminalId::new(1),
                    &hook,
                    serde_json::to_string(&hook).unwrap(),
                )),
                trace: false,
            },
            start,
        )
        .unwrap();
    };
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(dots(&grid).len(), 2);
    assert!(
        frame.rfind('●').unwrap() < frame.find("⌖ [1]").unwrap(),
        "{frame}"
    );
    palette_key(&mut screen, BareKey::Down);
    send_hook(&mut screen);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    let accent = Some(screen.core.style.colors.text_unselected.emphasis_0.into());
    let ordinary = Some(screen.core.style.colors.text_unselected.emphasis_2.into());
    assert_eq!(dots(&grid), vec![ordinary, accent]);
    assert_eq!(screen.animation_clock_period(start), Some(FRAME_PERIOD));
    drain_background_jobs(&jobs);
    let expired = start + Duration::from_millis(150);
    screen.core.pinned_now = Some(expired);
    screen.on_animation_tick(expired).unwrap();
    let sent = drain_background_jobs(&jobs);
    assert!(sent.contains(&BackgroundJob::RenderToClients));
    assert!(sent.contains(&BackgroundJob::StopAnimationClock));
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(dots(&grid), vec![ordinary, ordinary]);

    // The local agent flashed in its original row and remains selected.
    palette_key(&mut screen, BareKey::Enter);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(frame.contains("Agent info"), "{frame}");
    send_hook(&mut screen);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(dots(&grid), vec![accent]);
    assert_eq!(screen.animation_clock_period(expired), Some(FRAME_PERIOD));
    screen.core.pinned_now = Some(expired + Duration::from_millis(150));
    screen.on_animation_tick(screen.frame_now()).unwrap();
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(dots(&grid), vec![ordinary]);
    assert_eq!(screen.animation_clock_period(screen.frame_now()), None);

    send_hook(&mut screen);
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(
        screen.animation_clock_period(screen.frame_now()),
        Some(FRAME_PERIOD)
    );
    screen.close_command_palette(CLIENT);
    screen.sync_animation_clock(screen.frame_now()).unwrap();
    // This fixture has no pane titles, so closing the palette removes the only flash surface.
    assert_eq!(screen.animation_clock_period(screen.frame_now()), None);
    palette_search(&mut screen, "provider:codex");
    render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(
        screen.animation_clock_period(screen.frame_now()),
        Some(FRAME_PERIOD)
    );
    screen.close_pane_explicitly(pane, None);
    screen.sync_animation_clock(screen.frame_now()).unwrap();
    assert_eq!(screen.animation_clock_period(screen.frame_now()), None);
}

#[test]
fn native_worktree_search_launches_typed_branch_once_without_a_form() {
    use yinz_bus::command_palette::{
        AgentAction, AgentChoice, AgentProject, AgentReply, AgentSpawn, Instruction,
    };
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    let mut screen = screen();
    let (tx, rx) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let enter = Some(KeyWithModifier::new(BareKey::Enter));
    let next = || {
        rx.try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PaletteAgent(request) => Some(*request),
                _ => None,
            })
            .unwrap()
    };
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"claude worktree", false, CLIENT);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let request = next();
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::Choices {
            title: "project · Worktrees".into(),
            choices: vec![AgentChoice {
                label: "Create new worktree…".into(),
                description: String::new(),
                action: AgentAction::Checkout {
                    spawn: AgentSpawn::automatic("claude"),
                    project: AgentProject::Registered("project".into()),
                    path: None,
                },
            }],
        }),
    });
    screen.command_palette_handles_input(&None, b"feature/typed-branch", false, CLIENT);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    let launch = next();
    assert!(matches!(launch.action, AgentAction::Checkout {
        spawn, project: AgentProject::Registered(project), path: None,
    } if spawn == AgentSpawn::automatic("claude") && project == "project"));
    assert_eq!(launch.values, ["feature/typed-branch"]);
    screen.command_palette_handles_input(&enter, b"", false, CLIENT);
    assert!(!rx
        .try_iter()
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::PaletteAgent(_))));
}

#[test]
fn open_agents_starts_empty_returns_to_root_and_is_client_local() {
    let mut screen = screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.toggle_command_palette(other);
    screen.command_palette_handles_input(&None, b"private query", false, other);
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let other_before = render_frame_into(&mut screen, &receiver, other, &mut grid);

    screen.open_agents(CLIENT);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        frame.contains("Agents") && frame.contains("Agent filters…"),
        "{frame}"
    );
    screen.command_palette_handles_input(&None, b"stale search", false, CLIENT);
    screen.open_agents(CLIENT);
    let reopened = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert_eq!(
        frame, reopened,
        "opening an existing picker clears its search"
    );
    assert_eq!(
        render_frame_into(&mut screen, &receiver, other, &mut grid),
        other_before
    );

    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Esc)),
        &[],
        false,
        CLIENT,
    );
    let root = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(root.contains("Do · Project:"), "{root}");
    assert!(screen.palette.command_palette_is_open(CLIENT));
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Esc)),
        &[],
        false,
        CLIENT,
    );
    assert!(!screen.palette.command_palette_is_open(CLIENT));
    assert!(screen.palette.command_palette_is_open(other));
}

#[test]
fn open_agents_cancels_theme_preview_and_releases_other_clients() {
    let mut screen = theme_screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    let original_colors = screen.core.style.colors;
    let original_terminal = screen.core.style.terminal;
    open_themes(&mut screen);
    palette_key(&mut screen, BareKey::Up);
    assert_ne!(screen.core.style.colors, original_colors);
    assert_ne!(screen.core.style.terminal, original_terminal);

    screen.open_agents(CLIENT);

    assert!(screen.palette.theme_preview_client().is_none());
    assert_eq!(screen.core.style.colors, original_colors);
    assert_eq!(screen.core.style.terminal, original_terminal);
    assert_eq!(screen.core.default_mode_info.style.colors, original_colors);
    assert_eq!(screen.core.mode_info[&other].style.colors, original_colors);
    let mut grid = grid_for_render_snapshot(SIZE);
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        frame.contains("Agents") && frame.contains("Agent filters…"),
        "{frame}"
    );

    screen.toggle_command_palette(other);
    screen.command_palette_handles_input(&None, b"Change theme", false, other);
    screen.command_palette_handles_input(
        &Some(KeyWithModifier::new(BareKey::Enter)),
        &[],
        false,
        other,
    );
    assert_eq!(screen.palette.theme_preview_client().unwrap(), other);
}

#[test]
fn open_agents_preserves_another_clients_theme_preview() {
    let mut screen = theme_screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    let receiver = screen_wired_to_server(&mut screen);
    open_themes(&mut screen);
    palette_key(&mut screen, BareKey::Up);
    let preview_colors = screen.core.style.colors;
    let preview_terminal = screen.core.style.terminal;

    screen.open_agents(other);

    assert_eq!(screen.palette.theme_preview_client().unwrap(), CLIENT);
    assert_eq!(screen.core.style.colors, preview_colors);
    assert_eq!(screen.core.style.terminal, preview_terminal);
    let mut grid = grid_for_render_snapshot(SIZE);
    let frame = render_frame_into(&mut screen, &receiver, other, &mut grid);
    assert!(
        frame.contains("Agents") && frame.contains("Agent filters…"),
        "{frame}"
    );
}

#[test]
fn plugin_table_refresh_validates_shape_and_preserves_original_handle() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{
        Action as PaletteAction, Column, Command, Message, Reply, View,
    };
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    let (sender, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let command = |command| Instruction::Command {
        owner: Owner {
            plugin_id: PluginId::new(50),
            generation: 9,
            client_id: Some(CLIENT),
        },
        client: CLIENT,
        unavailable: Arc::new(AtomicBool::new(false)),
        command,
    };
    let next = || {
        requests
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery) => match delivery.message {
                    message @ (Message::Discover { .. } | Message::Execute { .. }) => Some(message),
                    _ => None,
                },
                _ => None,
            })
            .expect("palette request")
    };
    let action = |id: &str, cells| PaletteAction {
        id: id.into(),
        label: id.into(),
        handle: format!("handle-{id}"),
        description: String::new(),
        aliases: vec![],
        cells,
        status: false,
        resolves: None,
    };
    screen.plugin_palette_instruction(command(Command::Register {
        id: "table".into(),
        title: "Table".into(),
        registration: "1".into(),
        static_actions: true,
    }));
    screen.toggle_command_palette(CLIENT);
    let Message::Discover { scope, .. } = next() else {
        panic!()
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::Actions {
            actions: vec![action("unique-table", None)],
        }),
    }));
    screen.command_palette_handles_input(&None, b"unique-table", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { scope, .. } = next() else {
        panic!()
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::View {
            view: View::Actions {
                title: "Records".into(),
                description: String::new(),
                initial_query: String::new(),
                source: Some("source".into()),
                columns: vec![Column {
                    header: "Subject".into(),
                    width: None,
                    max_lines: 3,
                    ..Default::default()
                }],
                actions: vec![],
            },
        }),
    }));
    let Message::Discover { scope, .. } = next() else {
        panic!()
    };
    screen.plugin_palette_instruction(command(Command::Reply {
        scope: scope.clone(),
        result: Ok(Reply::Actions {
            actions: vec![
                action(
                    "original",
                    Some(vec!["A long Unicode 雪 subject ".repeat(20)]),
                ),
                action("jump", None),
            ],
        }),
    }));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        frame.contains("Subject") && frame.contains("Unicode 雪"),
        "{frame}"
    );
    assert!(screen.plugin_palette_instruction(Instruction::Refresh {
        client: CLIENT,
        scope
    }));
    let Message::Discover { scope, context, .. } = next() else {
        panic!()
    };
    let viewport = context.viewport.expect("nested source viewport");
    assert_eq!(viewport.selected_id.as_deref(), Some("original"));
    assert!(viewport.visible_ids.contains(&"original".to_string()));
    assert_eq!(
        viewport
            .visible_ids
            .iter()
            .filter(|id| *id == "original")
            .count(),
        1
    );
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::Actions {
            actions: vec![action(
                "malformed",
                Some(vec!["extra".into(), "cell".into()]),
            )],
        }),
    }));
    let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(
        frame.contains("Unicode 雪") && !frame.contains("malformed"),
        "{frame}"
    );
    assert!(requests
        .try_iter()
        .any(|(instruction, _)| matches!(instruction,
        PluginInstruction::PluginPalette(yinz_bus::command_palette::Delivery {
            message: Message::Release { handles }, ..
        }) if handles == vec!["handle-malformed".to_string()])));
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { handle, .. } = next() else {
        panic!()
    };
    assert_eq!(handle, "handle-original");
}

#[test]
fn created_project_choices_replace_the_form_and_open_a_local_terminal() {
    use std::sync::Arc;
    use yinz_bus::command_palette::{AgentAction, AgentReply, Instruction, SavedProject};
    use yinz_runtime::channels::{unbounded, SenderWithContext};
    use yinz_types::command::PaneTarget;
    use yinz_types::input::command::{RunCommand, TerminalAction};
    let root = std::env::current_dir().unwrap();
    let directory = Arc::new(std::fs::File::open(&root).unwrap());
    let mut screen = screen();
    screen.core.default_shell_action = Some(TerminalAction::RunCommand(RunCommand {
        command: "shell".into(),
        target: PaneTarget::Ssh {
            host: "remote".into(),
        },
        ..Default::default()
    }));
    let (pty, commands) = unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(pty));
    let (tx, rx) = unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let next = || {
        rx.try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PaletteAgent(request) => Some(*request),
                _ => None,
            })
            .unwrap()
    };
    let create = |screen: &mut Screen,
                  next: &dyn Fn() -> yinz_bus::command_palette::AgentRequest| {
        palette_search(screen, "Create new project");
        palette_key(screen, BareKey::Enter);
        let request = next();
        assert!(matches!(request.action, AgentAction::CreateProject));
        assert!(request.values.is_empty());
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::Form {
                title: "Create new project".into(),
                labels: vec!["Project path".into(), "Project name".into()],
                submit: "Create".into(),
                action: AgentAction::CreateProject,
            }),
        });
        screen.command_palette_handles_input(&None, b"/projects/new-app", false, CLIENT);
        for _ in 0..3 {
            palette_key(screen, BareKey::Enter);
        }
        let request = next();
        assert_eq!(request.values, ["/projects/new-app", ""]);
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::ProjectSaved(SavedProject {
                name: "new-app".into(),
                root: root.clone(),
                directory: directory.clone(),
            })),
        });
    };

    create(&mut screen, &next);
    palette_key(&mut screen, BareKey::Esc);
    assert_eq!(
        screen.palette.client_projects()[&CLIENT].current.as_deref(),
        Some("new-app")
    );
    let palette = screen.palette.palettes()[&CLIENT].widget();
    assert!(palette.is_root(), "Esc must skip the submitted form");
    assert!(palette.form_values().is_none());
    assert_eq!(Arc::strong_count(&directory), 1);
    screen.close_command_palette(CLIENT);

    create(&mut screen, &next);
    screen.command_palette_handles_input(&None, b"Spawn claude agent", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    assert!(matches!(
        next().action,
        AgentAction::ProjectFolder { project, .. }
        if project.root == root && Arc::ptr_eq(&project.directory, &directory)
    ));
    screen.close_command_palette(CLIENT);

    create(&mut screen, &next);
    screen.command_palette_handles_input(&None, b"Open terminal", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    let request = next();
    let AgentAction::OpenTerminal(project) = request.action else {
        panic!("expected terminal validation");
    };
    assert_eq!(project.name, "new-app");
    assert!(Arc::ptr_eq(&project.directory, &directory));
    assert!(commands.is_empty());
    let notifications = palette_actions_receiver(&mut screen);
    screen.plugin_palette_instruction(Instruction::AgentReply {
        client: CLIENT,
        opening: request.opening,
        step: request.step,
        reply: Ok(AgentReply::OpenTerminal(project)),
    });
    assert!(!screen.palette.has_open_palettes());
    let yinz_bus::pty::PtyInstruction::SpawnTerminal(
        Some(TerminalAction::RunCommand(command)),
        ..,
        Some(mut completion),
        _,
    ) = commands.recv_timeout(Duration::from_secs(5)).unwrap().0
    else {
        panic!("expected a shell");
    };
    assert!(command.require_cwd);
    assert!(Arc::ptr_eq(
        &command.project_directory.unwrap().0,
        &directory
    ));
    assert_eq!(command.cwd, Some(root));
    assert_eq!(command.target, PaneTarget::Local);
    completion.set_error_message("Project folder changed".into());
    drop(completion);
    loop {
        if let ScreenInstruction::Notify(message, ..) = notifications
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .0
        {
            assert!(message.contains("Select the project again"), "{message}");
            break;
        }
    }
}

#[test]
fn project_save_cancellation_and_retry_point_to_the_project_picker() {
    use yinz_bus::command_palette::{AgentAction, AgentReply, Instruction};
    for action in [AgentAction::CreateProject, AgentAction::AdoptProject(None)] {
        let mut screen = screen();
        let receiver = screen_wired_to_server(&mut screen);
        let mut grid = grid_for_render_snapshot(SIZE);
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || {
            rx.try_iter()
                .find_map(|(instruction, _)| match instruction {
                    PluginInstruction::PaletteAgent(request) => Some(*request),
                    _ => None,
                })
        };
        palette_search(
            &mut screen,
            if matches!(action, AgentAction::CreateProject) {
                "Create new project"
            } else {
                "Adopt existing project"
            },
        );
        palette_key(&mut screen, BareKey::Enter);
        let request = next().unwrap();
        screen.plugin_palette_instruction(Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::Form {
                title: "Project".into(),
                labels: vec!["Project path".into()],
                submit: "Save".into(),
                action,
            }),
        });
        screen.command_palette_handles_input(&None, b"/projects/app", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        palette_key(&mut screen, BareKey::Enter);
        let pending = next().unwrap();
        for key in [BareKey::Esc, BareKey::Enter] {
            palette_key(&mut screen, key);
            let frame = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
            assert!(
                frame.contains("Project save") && frame.contains("Switch current project"),
                "{frame}"
            );
            assert!(!frame.contains("Inspect agents"));
            assert!(next().is_none());
        }
        assert!(!pending.active.load(std::sync::atomic::Ordering::Acquire));
    }
}

#[test]
fn client_timezone_palette_discovery_execution_and_refresh_use_current_report() {
    use std::sync::{atomic::AtomicBool, Arc};
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Action as PaletteAction, Command, Message, Reply};
    let mut screen = screen();
    let (sender, requests) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let command = |command| Instruction::Command {
        owner: Owner {
            plugin_id: PluginId::new(50),
            generation: 9,
            client_id: None,
        },
        client: CLIENT,
        unavailable: Arc::new(AtomicBool::new(false)),
        command,
    };
    let next = || {
        requests
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery) => match delivery.message {
                    message @ (Message::Discover { .. } | Message::Execute { .. }) => Some(message),
                    _ => None,
                },
                _ => None,
            })
            .expect("palette request")
    };
    screen.set_client_timezone(CLIENT, Some("America/Chicago"));
    screen.plugin_palette_instruction(command(Command::Register {
        id: "timezone".into(),
        title: "Timezone".into(),
        registration: "1".into(),
        static_actions: false,
    }));
    screen.toggle_command_palette(CLIENT);
    let Message::Discover { scope, context, .. } = next() else {
        panic!()
    };
    assert_eq!(context.timezone.as_deref(), Some("America/Chicago"));
    let opening = scope.opening;
    let revision = scope.revision;
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::Actions {
            actions: vec![PaletteAction {
                id: "unique-timezone".into(),
                label: "unique-timezone".into(),
                handle: "timezone-handle".into(),
                description: String::new(),
                aliases: vec![],
                cells: None,
                status: false,
                resolves: None,
            }],
        }),
    }));
    screen.set_client_timezone(CLIENT, Some("Asia/Kolkata"));
    screen.command_palette_handles_input(&None, b"unique-timezone", false, CLIENT);
    // Refresh explicitly to avoid depending on the debounce worker's scheduling.
    screen.plugin_palette_instruction(Instruction::Discover {
        client: CLIENT,
        opening,
        revision: revision + 1,
    });
    let Message::Discover { scope, context, .. } = next() else {
        panic!()
    };
    assert_eq!(context.timezone.as_deref(), Some("Asia/Kolkata"));
    screen.plugin_palette_instruction(command(Command::Reply {
        scope,
        result: Ok(Reply::Actions {
            actions: vec![PaletteAction {
                id: "unique-timezone".into(),
                label: "unique-timezone".into(),
                handle: "timezone-handle".into(),
                description: String::new(),
                aliases: vec![],
                cells: None,
                status: false,
                resolves: None,
            }],
        }),
    }));
    palette_key(&mut screen, BareKey::Enter);
    let Message::Execute { context, .. } = next() else {
        panic!()
    };
    assert_eq!(context.timezone.as_deref(), Some("Asia/Kolkata"));
}

#[test]
fn manifest_reset_refreshes_palette_shortcuts_without_changing_mode() {
    let mut screen = screen();
    let receiver = screen_wired_to_server(&mut screen);
    screen.change_mode(InputMode::Locked, None, CLIENT).unwrap();
    let mut keys = Keybinds::default();
    keys.0.entry(InputMode::Normal).or_default().insert(
        KeyWithModifier::new(BareKey::Char('z')).with_alt_modifier(),
        vec![Action::ToggleFocusFullscreen],
    );
    screen.update_keybinds(CLIENT, keys).unwrap();
    screen.toggle_command_palette(CLIENT);
    screen.command_palette_handles_input(&None, b"Fullscreen", false, CLIENT);
    let mut grid = grid_for_render_snapshot(SIZE);
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("Alt z"), "{rendered}");

    screen.update_keybinds(CLIENT, Keybinds::default()).unwrap();
    assert_eq!(screen.core.mode_info[&CLIENT].mode, InputMode::Locked);
    assert!(screen.core.default_mode_info.keybinds.is_empty());
    let rendered = render_frame_into(&mut screen, &receiver, CLIENT, &mut grid);
    assert!(rendered.contains("> Fullscreen"), "{rendered}");
    assert!(!rendered.contains("Alt z"), "{rendered}");
}

/// A provider's nested source view, played against the real screen.
struct SourceView {
    screen: Screen,
    to_server: channels::Receiver<(ServerInstruction, ErrorContext)>,
    requests: Receiver<(PluginInstruction, ErrorContext)>,
    grid: Grid,
    scope: yinz_types::command_palette::Scope,
    next_handle: usize,
}

impl SourceView {
    fn open(screen: Screen) -> Self {
        Self::open_with(screen, vec![], String::new())
    }

    /// No palette is open and no provider is registered.
    fn closed(mut screen: Screen) -> Self {
        let to_server = screen_wired_to_server(&mut screen);
        let (sender, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        Self {
            screen,
            to_server,
            requests,
            grid: grid_for_render_snapshot(SIZE),
            scope: yinz_types::command_palette::Scope {
                registration: String::new(),
                opening: 0,
                view: 0,
                revision: 0,
            },
            next_handle: 0,
        }
    }

    fn root(screen: Screen) -> Self {
        let mut view = Self::closed(screen);
        view.register("sessions", "1");
        view.screen.toggle_command_palette(CLIENT);
        view.discovered();
        view
    }

    fn register(&mut self, id: &str, registration: &str) {
        self.command(yinz_types::command_palette::Command::Register {
            id: id.into(),
            title: if id == "sessions" {
                "Sessions"
            } else {
                "Other"
            }
            .into(),
            registration: registration.into(),
            static_actions: true,
        });
    }

    fn unregister(&mut self, registration: &str) {
        self.command(yinz_types::command_palette::Command::Unregister {
            registration: registration.into(),
        });
    }

    fn open_with(
        screen: Screen,
        actions: Vec<yinz_types::command_palette::Action>,
        initial_query: String,
    ) -> Self {
        use yinz_types::command_palette::View;
        let mut view = Self::root(screen);
        view.open_nested(View::Actions {
            title: "Switch session".into(),
            description: String::new(),
            initial_query,
            source: Some("source".into()),
            columns: vec![],
            actions,
        });
        view
    }

    fn open_nested(&mut self, nested: yinz_types::command_palette::View) {
        use yinz_types::command_palette::{Command, Message, Reply};
        self.reply(&["unique-source"]);
        self.screen
            .command_palette_handles_input(&None, b"unique-source", false, CLIENT);
        self.key(BareKey::Enter);
        let scope = self
            .messages()
            .into_iter()
            .find_map(|message| match message {
                Message::Execute { scope, .. } => Some(scope),
                _ => None,
            })
            .expect("the provider's root action");
        self.command(Command::Reply {
            scope,
            result: Ok(Reply::View { view: nested }),
        });
    }

    fn command(&mut self, command: yinz_types::command_palette::Command) {
        use std::sync::{atomic::AtomicBool, Arc};
        self.screen
            .plugin_palette_instruction(yinz_bus::command_palette::Instruction::Command {
                owner: yinz_bus::command_palette::Owner {
                    plugin_id: PluginId::new(50),
                    generation: 9,
                    client_id: Some(CLIENT),
                },
                client: CLIENT,
                unavailable: Arc::new(AtomicBool::new(false)),
                command,
            });
    }

    fn messages(&self) -> Vec<yinz_types::command_palette::Message> {
        self.requests
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery) => Some(delivery.message),
                _ => None,
            })
            .collect()
    }

    /// The row that the latest discovery asks the provider to keep.
    fn discovered(&mut self) -> Option<String> {
        use yinz_types::command_palette::Message;
        let (scope, viewport) = self
            .messages()
            .into_iter()
            .filter_map(|message| match message {
                Message::Discover { scope, context, .. } => Some((scope, context.viewport)),
                _ => None,
            })
            .next_back()
            .expect("a discovery");
        self.scope = scope;
        viewport.and_then(|viewport| viewport.selected_id)
    }

    /// The provider's periodic refresh.
    fn refresh(&mut self) -> Option<String> {
        let scope = self.scope.clone();
        assert!(self.screen.plugin_palette_instruction(
            yinz_bus::command_palette::Instruction::Refresh {
                client: CLIENT,
                scope,
            }
        ));
        self.discovered()
    }

    /// Answer the latest discovery. Rows whose ID starts with `status-` report a state. Returns
    /// the number this reply's handles end with.
    fn reply(&mut self, ids: &[&str]) -> usize {
        use yinz_types::command_palette::{Command, Reply};
        self.next_handle += 1;
        let number = self.next_handle;
        let actions = ids.iter().map(|id| source_action(id, number)).collect();
        self.command(Command::Reply {
            scope: self.scope.clone(),
            result: Ok(Reply::Actions { actions }),
        });
        number
    }

    fn paint(&mut self) -> String {
        render_frame_into(&mut self.screen, &self.to_server, CLIENT, &mut self.grid)
    }

    fn key(&mut self, key: BareKey) {
        palette_key(&mut self.screen, key);
    }

    /// The handle that Enter executes, if it executes any.
    fn enter(&mut self) -> Option<String> {
        use yinz_types::command_palette::Message;
        let _ = self.messages();
        self.key(BareKey::Enter);
        self.messages()
            .into_iter()
            .find_map(|message| match message {
                Message::Execute { handle, .. } => Some(handle),
                _ => None,
            })
    }

    /// Choose the highlighted row, whose action fails with `error`.
    fn fail(&mut self, error: &str) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        use yinz_types::command_palette::{Command, Message};
        let _ = self.messages();
        self.key(BareKey::Enter);
        let (scope, request) = self
            .requests
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::PluginPalette(delivery) => match delivery.message {
                    Message::Execute { scope, .. } => Some((scope, delivery.active.unwrap())),
                    _ => None,
                },
                _ => None,
            })
            .expect("the row's action");
        self.scope = scope.clone();
        self.command(Command::Reply {
            scope,
            result: Err(error.into()),
        });
        request
    }

    fn highlighted(&self) -> Option<String> {
        self.screen.palette.palettes()[&CLIENT]
            .widget()
            .selected_entry()
            .map(|entry| entry.label.clone())
    }
}

/// Whether the palette in `frame` shows `text`, which can wrap at a space.
fn shows_in_words(frame: &str, text: &str) -> bool {
    let words = |text: &str| {
        text.split(|c: char| c.is_whitespace() || c == '│')
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let rows: Vec<_> = frame
        .lines()
        .filter_map(|line| line.split_once('│'))
        .map(|(_, row)| row)
        .collect();
    words(&rows.join(" ")).contains(&words(text))
}

fn source_action(id: &str, number: usize) -> yinz_types::command_palette::Action {
    let status = id.starts_with("status-");
    yinz_types::command_palette::Action {
        id: id.into(),
        label: id.into(),
        description: if status {
            format!("{id} is not ready")
        } else {
            String::new()
        },
        aliases: vec![],
        handle: format!("{id}#{number}"),
        cells: None,
        status,
        resolves: None,
    }
}

#[test]
fn session_palette_cancel_after_reconfirmation_returns_to_the_list() {
    use yinz_types::command_palette::{Command, Message, Reply, View};

    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["work"]);
    view.paint();
    let mut previous = None;
    for handle in ["original", "changed", "changed-again"] {
        if previous.is_some() {
            view.key(BareKey::Down);
        }
        view.key(BareKey::Enter);
        let scope = view
            .messages()
            .into_iter()
            .find_map(|message| match message {
                Message::Execute { scope, .. } => Some(scope),
                _ => None,
            })
            .expect("submit the selected action");
        view.command(Command::Reply {
            scope,
            result: Ok(Reply::View {
                view: View::Form {
                    title: handle.into(),
                    description: String::new(),
                    fields: vec![],
                    submit_label: "Kill sessions".into(),
                    handle: handle.into(),
                    actions: vec![],
                    confirmation: true,
                },
            }),
        });
        if let Some(old) = previous.replace(handle) {
            assert!(view.messages().into_iter().any(|message| {
                matches!(message, Message::Release { handles } if handles == [old])
            }));
        }
        let frame = view.paint();
        assert!(frame.contains(handle), "{frame}");
    }
    view.key(BareKey::Enter);
    view.discovered();
    view.reply(&["work"]);
    let frame = view.paint();
    assert!(frame.contains("› work"), "{frame}");
}

#[test]
fn plugin_palette_refresh_executes_the_row_the_user_saw() {
    let mut view = SourceView::open(screen());
    assert_eq!(view.discovered(), None);
    view.reply(&["a", "b", "c"]);
    let frame = view.paint();
    assert!(frame.contains("› a"), "{frame}");
    assert_eq!(view.refresh().as_deref(), Some("a"));
    let latest = view.reply(&["new", "c", "b", "a"]);
    assert_eq!(view.enter(), Some(format!("a#{latest}")));
}

#[test]
fn plugin_palette_refresh_sends_nothing_after_the_held_row_is_gone() {
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["a", "b", "c"]);
    view.paint();
    view.key(BareKey::Down);
    assert_eq!(view.refresh().as_deref(), Some("b"));
    view.reply(&["a", "c"]);
    assert_eq!(view.enter(), None);
    let frame = view.paint();
    assert!(frame.contains("Select again"), "{frame}");
    assert_eq!(view.enter(), None);
    // The next request says that no row must be kept, and its reply selects none.
    assert_eq!(view.refresh(), None);
    let latest = view.reply(&["a", "c"]);
    assert_eq!(view.enter(), None);
    view.key(BareKey::Down);
    assert_eq!(view.enter(), Some(format!("c#{latest}")));
}

/// Only the message that a reply or the host takes back goes away.
#[test]
fn plugin_palette_refresh_removes_only_the_error_it_resolves() {
    use yinz_bus::command_palette::Instruction;
    use yinz_types::command_palette::{Command, Reply, ResolvedError};
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["a"]);
    view.paint();
    let answer = |view: &mut SourceView, resolves| {
        view.refresh();
        let action = yinz_types::command_palette::Action {
            resolves,
            ..source_action("a", 0)
        };
        view.command(Command::Reply {
            scope: view.scope.clone(),
            result: Ok(Reply::Actions {
                actions: vec![action],
            }),
        });
        view.paint()
    };
    let resolved = |error: &str, replacement: Option<&str>| {
        Some(ResolvedError {
            error: error.into(),
            replacement: replacement.map(str::to_owned),
        })
    };
    let refresh = |view: &mut SourceView, error: Option<&str>| {
        answer(view, error.and_then(|error| resolved(error, None)))
    };
    view.fail("Still checking");
    assert!(view.paint().contains("Still checking"));
    for unrelated in [None, Some("Checking again")] {
        let frame = refresh(&mut view, unrelated);
        assert!(frame.contains("Still checking"), "{frame}");
    }
    let frame = refresh(&mut view, Some("Still checking"));
    assert!(!frame.contains("Still checking"), "{frame}");
    assert!(frame.contains("Enter Choose"), "{frame}");

    // A replacement appears only where the error was, however often the provider repeats it.
    view.fail("Still checking");
    for _ in 0..2 {
        let frame = answer(&mut view, resolved("Still checking", Some("Check failed")));
        assert!(!frame.contains("Still checking"), "{frame}");
        assert!(frame.contains("Check failed"), "{frame}");
    }

    let request = view.fail("SSH unavailable");
    let frame = refresh(&mut view, Some("Still checking"));
    assert!(frame.contains("SSH unavailable"), "{frame}");
    let frame = answer(&mut view, resolved("Still checking", Some("Check failed")));
    assert!(frame.contains("SSH unavailable"), "{frame}");
    for (error, shown) in [("Other", true), ("SSH unavailable", false)] {
        view.screen
            .plugin_palette_instruction(Instruction::ErrorResolved {
                client: CLIENT,
                request: request.clone(),
                error: error.into(),
            });
        let frame = view.paint();
        assert_eq!(frame.contains("SSH unavailable"), shown, "{frame}");
    }
}

#[test]
fn plugin_palette_late_save_keeps_the_retry_warning() {
    use yinz_bus::command_palette::Instruction;
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["a"]);
    view.paint();
    let warning = "Session save was not confirmed in time";
    let first = view.fail(warning);
    assert!(view.paint().contains(warning));
    let retry = view.fail(warning);
    assert!(view.paint().contains(warning));
    // A failed retry sends no correction. Only its own success could clear this warning.
    for (request, shown) in [(first, true), (retry, false)] {
        view.screen
            .plugin_palette_instruction(Instruction::ErrorResolved {
                client: CLIENT,
                request,
                error: warning.into(),
            });
        let frame = view.paint();
        assert_eq!(frame.contains(warning), shown, "{frame}");
    }
}

/// A host call that the action is waiting in reads this flag.
#[test]
fn plugin_palette_escape_cancels_the_running_action() {
    use std::sync::atomic::Ordering;
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["a"]);
    view.paint();
    view.key(BareKey::Enter);
    let running = view
        .requests
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::PluginPalette(delivery)
                if matches!(
                    delivery.message,
                    yinz_types::command_palette::Message::Execute { .. }
                ) =>
            {
                delivery.active
            },
            _ => None,
        })
        .expect("the row's action");
    assert!(running.load(Ordering::Acquire));
    let ticks = palette_actions_receiver(&mut view.screen);
    view.key(BareKey::Esc);
    assert!(!running.load(Ordering::Acquire));
    assert!(view.screen.palette.command_palette_is_open(CLIENT));

    let (instruction, _) = ticks
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let ScreenInstruction::CommandPalette(tick) = instruction else {
        panic!("expected the next source refresh");
    };
    assert!(view.screen.plugin_palette_instruction(tick));
    assert_eq!(view.discovered().as_deref(), Some("a"));
    view.reply(&["a", "new-tab"]);
    assert!(view.paint().contains("new-tab"));
}

#[test]
fn plugin_palette_refresh_names_no_row_until_one_is_held() {
    let mut view = SourceView::open(screen());
    assert_eq!(view.discovered(), None);
    view.reply(&["a", "b"]);
    assert_eq!(view.refresh(), None, "not painted");
    view.reply(&["status-a"]);
    view.paint();
    assert_eq!(view.refresh(), None, "a status row");
    view.reply(&["status-a", "b"]);
    view.paint();
    assert_eq!(view.refresh().as_deref(), Some("b"));
    view.reply(&["status-a", "b"]);
    view.key(BareKey::Up);
    assert_eq!(
        view.refresh().as_deref(),
        Some("status-a"),
        "a status row the user moved to"
    );
}

#[test]
fn plugin_palette_refresh_holds_a_row_of_the_opening_page() {
    let mut view = SourceView::open_with(
        screen(),
        vec![source_action("a", 0), source_action("b", 0)],
        "first\nquery".into(),
    );
    view.paint();
    // Sent before the first paint, so it names no row.
    assert_eq!(view.discovered(), None);
    view.reply(&["b", "a"]);
    assert_eq!(view.highlighted().as_deref(), Some("a"));
}

#[test]
fn plugin_palette_refresh_keeps_a_highlight_moved_across_the_page_boundary() {
    for found in [true, false] {
        let rows: Vec<_> = (0..98).map(|n| format!("r{n}")).collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let mut view = SourceView::open(screen());
        view.discovered();
        view.reply(&rows);
        view.paint();
        for _ in 0..50 {
            view.key(BareKey::Down);
        }
        view.paint();
        assert_eq!(view.refresh().as_deref(), Some("r50"));
        for _ in 50..97 {
            view.key(BareKey::Down);
        }
        let mut shifted = vec!["new"];
        shifted.extend(&rows[..97]);
        let released = view.reply(&shifted);
        let messages = view.messages();
        assert!(
            messages.iter().any(|message| matches!(
                message,
                yinz_types::command_palette::Message::Release { handles }
                    if handles.len() == 98 && handles[0] == format!("new#{released}")
            )),
            "{messages:?}"
        );
        assert_eq!(view.highlighted().as_deref(), Some("r97"));
        let (scope, selected) = messages
            .into_iter()
            .find_map(|message| match message {
                yinz_types::command_palette::Message::Discover { scope, context, .. } => {
                    Some((scope, context.viewport.unwrap().selected_id))
                },
                _ => None,
            })
            .expect("a new request");
        view.scope = scope;
        assert_eq!(selected.as_deref(), Some("r97"));

        let latest = view.reply(if found { &rows } else { &shifted });
        assert_eq!(
            view.enter(),
            found.then(|| format!("r97#{latest}")),
            "{found}"
        );
        if !found {
            let frame = view.paint();
            assert!(frame.contains("Select again"), "{frame}");
            assert_eq!(view.enter(), None);
        }
    }
}

#[test]
fn plugin_palette_static_status_rows_explain_without_executing() {
    use yinz_types::command_palette::View;
    let mut root = SourceView::root(screen());
    root.reply(&["status-host"]);
    root.screen
        .command_palette_handles_input(&None, b"status-host", false, CLIENT);

    let mut nested = SourceView::root(screen());
    nested.open_nested(View::Actions {
        title: "Hosts".into(),
        description: String::new(),
        initial_query: String::new(),
        source: None,
        columns: vec![],
        actions: vec![source_action("status-host", 0)],
    });
    for mut view in [root, nested] {
        assert_eq!(view.highlighted().as_deref(), Some("status-host"));
        assert_eq!(view.enter(), None);
        let frame = view.paint();
        assert!(frame.contains("status-host is not ready"), "{frame}");
    }

    let mut form = SourceView::root(screen());
    form.open_nested(View::Form {
        title: "Hosts".into(),
        description: String::new(),
        fields: vec![],
        submit_label: "Connect".into(),
        handle: "connect".into(),
        actions: vec![source_action("status-host", 0)],
        confirmation: false,
    });
    form.key(BareKey::Down);
    assert_eq!(form.enter(), None);
    let frame = form.paint();
    assert!(frame.contains("status-host is not ready"), "{frame}");
}

#[test]
fn plugin_palette_status_row_replacement_waits_for_the_paint() {
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["status-host"]);
    view.paint();
    assert_eq!(view.enter(), None);
    let frame = view.paint();
    assert!(frame.contains("status-host is not ready"), "{frame}");
    view.refresh();
    let latest = view.reply(&["first", "second"]);
    assert_eq!(view.enter(), None, "nothing was painted yet");
    view.paint();
    assert_eq!(view.enter(), Some(format!("first#{latest}")));
}

#[test]
fn plugin_palette_status_row_replacement_waits_for_a_client_that_is_behind() {
    let mut screen = screen();
    let fake_os_input = FakeInputOutput::default();
    let backlog = fake_os_input.render_backlog.clone();
    screen.core.bus.os_input = Some(Box::new(fake_os_input));
    let mut view = SourceView::open(screen);
    view.discovered();
    view.reply(&["status-host"]);
    view.paint();
    view.refresh();
    *backlog.lock().unwrap() = vec![(CLIENT, RenderBacklog { queued_renders: 1 })];
    let latest = view.reply(&["first", "second"]);
    for _ in 0..2 {
        assert_eq!(view.paint(), "", "the client's writer is behind");
        assert_eq!(view.enter(), None);
    }
    backlog.lock().unwrap().clear();
    let frame = view.paint();
    assert!(frame.contains("› first"), "{frame}");
    assert_eq!(view.enter(), Some(format!("first#{latest}")));
}

/// A watcher's copy of the palette does not prove that its owner saw the row.
#[test]
fn plugin_palette_status_row_replacement_ignores_a_watchers_paint() {
    let mut view = SourceView::open(screen());
    view.discovered();
    view.reply(&["status-host"]);
    view.paint();
    view.refresh();
    let latest = view.reply(&["first"]);
    let mut output = Output::default();
    view.screen
        .render_command_palettes(&mut output, std::iter::once(CLIENT), true)
        .unwrap();
    assert_eq!(view.enter(), None);
    view.paint();
    assert_eq!(view.enter(), Some(format!("first#{latest}")));
}

const LIST_TITLE: &str = "Switch session";
const NOT_STARTED: &str = "The session plugin has not started. Is session-palette in load_plugins?";
const REMOVED: &str = "Palette provider was removed or reloaded";

/// The session plugin's part of `open_sessions`.
impl SourceView {
    /// A closed palette, with the session plugin and another provider registered.
    fn with_two_providers() -> Self {
        let mut view = Self::closed(screen());
        view.register("sessions", "1");
        view.register("other", "2");
        view
    }

    fn open_sessions(&mut self) {
        assert_eq!(self.screen.open_sessions(CLIENT), Ok(()));
    }

    /// The handle and scope of the action that just ran.
    fn executed(&mut self) -> (String, yinz_types::command_palette::Scope) {
        use yinz_types::command_palette::Message;
        self.messages()
            .into_iter()
            .find_map(|message| match message {
                Message::Execute { handle, scope, .. } => Some((handle, scope)),
                _ => None,
            })
            .expect("an execution")
    }

    /// Answer the opening's discovery. Returns the scope of the execution that follows.
    fn answer_discovery(&mut self) -> yinz_types::command_palette::Scope {
        let number = self.reply(&["new-session", "switch-session"]);
        let (handle, scope) = self.executed();
        assert_eq!(handle, format!("switch-session#{number}"));
        scope
    }

    fn show_list(
        &mut self,
        scope: yinz_types::command_palette::Scope,
        actions: Vec<yinz_types::command_palette::Action>,
    ) {
        use yinz_types::command_palette::{Command, Reply, View};
        self.command(Command::Reply {
            scope,
            result: Ok(Reply::View {
                view: View::Actions {
                    title: LIST_TITLE.into(),
                    description: String::new(),
                    initial_query: String::new(),
                    source: Some("source".into()),
                    columns: vec![],
                    actions,
                },
            }),
        });
    }

    /// Play the whole opening, from the discovery that was just sent to the list's rows.
    fn answer_launch(&mut self, rows: &[&str]) {
        self.discovered();
        let scope = self.answer_discovery();
        self.show_list(scope, vec![]);
        self.discovered();
        self.reply(rows);
    }

    fn launch_timeout(&self) -> yinz_bus::command_palette::Instruction {
        self.screen.palette.palettes()[&CLIENT].launch_timeout(CLIENT)
    }

    fn is_open(&self) -> bool {
        self.screen.palette.command_palette_is_open(CLIENT)
    }

    #[track_caller]
    fn assert_loading(&mut self) {
        let frame = self.paint();
        assert!(
            frame.contains(LIST_TITLE) && frame.contains("Loading…") && frame.contains("Esc Close"),
            "{frame}"
        );
        assert!(!frame.contains("New pane"), "{frame}");
    }

    #[track_caller]
    fn assert_list(&mut self, row: &str) {
        let frame = self.paint();
        assert!(
            frame.contains(LIST_TITLE)
                && frame.contains(&format!("› {row}"))
                && frame.contains("Esc Close"),
            "{frame}"
        );
        assert!(!frame.contains("New pane"), "{frame}");
    }

    #[track_caller]
    fn assert_reason(&mut self, reason: &str) {
        let frame = self.paint();
        assert!(
            frame.contains(LIST_TITLE) && frame.contains(reason) && frame.contains("Esc Close"),
            "{frame}"
        );
        assert!(!frame.contains("Loading…"), "{frame}");
    }

    /// One Escape closes the palette and gives the keyboard back.
    #[track_caller]
    fn assert_escape_closes(&mut self) {
        while self.to_server.try_recv().is_ok() {}
        self.key(BareKey::Esc);
        assert!(!self.is_open());
        assert!(self.to_server.try_iter().any(|(instruction, _)| matches!(
            instruction,
            ServerInstruction::SetCommandPaletteOpen(client, false) if client == CLIENT
        )));
    }

    fn released(&self) -> Vec<String> {
        use yinz_types::command_palette::Message;
        self.messages()
            .into_iter()
            .filter_map(|message| match message {
                Message::Release { handles } => Some(handles),
                _ => None,
            })
            .flatten()
            .collect()
    }
}

#[test]
fn open_sessions_asks_only_the_session_provider() {
    use yinz_types::command_palette::Message;
    let mut view = SourceView::with_two_providers();
    view.open_sessions();
    view.assert_loading();
    let messages = view.messages();
    let [Message::Discover {
        scope,
        query,
        source: None,
        ..
    }] = messages.as_slice()
    else {
        panic!("expected one root discovery: {messages:?}");
    };
    assert_eq!((scope.registration.as_str(), query.as_str()), ("1", ""));
    view.scope = scope.clone();
    let scope = view.answer_discovery();
    view.assert_loading();
    view.show_list(scope, vec![]);
    view.discovered();
    view.reply(&["work", "play"]);
    view.assert_list("work");
    assert!(view.enter().unwrap().starts_with("work#"));
}

#[test]
fn open_sessions_waits_for_a_provider_that_registers_late() {
    for after_reason in [false, true] {
        let mut view = SourceView::closed(screen());
        view.open_sessions();
        view.assert_loading();
        if after_reason {
            let timeout = view.launch_timeout();
            assert!(view.screen.plugin_palette_instruction(timeout));
            view.assert_reason(NOT_STARTED);
        }
        view.register("other", "2");
        assert!(view.messages().is_empty());
        let timeout = view.launch_timeout();
        view.register("sessions", "1");
        view.assert_loading();
        view.answer_launch(&["work"]);
        assert!(
            !view.screen.plugin_palette_instruction(timeout),
            "the wait is over"
        );
        view.assert_list("work");
        view.assert_escape_closes();
        // The provider registered after the palette opened, and still hears that it closed.
        assert!(view.messages().iter().any(|message| matches!(
            message,
            yinz_types::command_palette::Message::Dismiss { .. }
        )));
    }
}

#[test]
fn open_sessions_gives_a_reason_when_the_list_cannot_open() {
    use yinz_bus::command_palette::{Instruction, Owner};
    use yinz_types::command_palette::{Command, Reply};

    let started = || {
        let mut view = SourceView::with_two_providers();
        view.open_sessions();
        view.discovered();
        view
    };

    let mut missing = started();
    missing.reply(&["new-session"]);
    missing.assert_reason("The session plugin has no Switch session action.");
    missing.assert_escape_closes();

    let mut discovery = started();
    discovery.command(Command::Reply {
        scope: discovery.scope.clone(),
        result: Err("discovery failed".into()),
    });
    discovery.assert_reason("discovery failed");
    discovery.assert_escape_closes();

    let mut hung = started();
    assert!(hung
        .screen
        .plugin_palette_instruction(Instruction::Timeout {
            owner: Owner {
                plugin_id: PluginId::new(50),
                generation: 9,
                client_id: Some(CLIENT),
            },
            client: CLIENT,
            scope: hung.scope.clone(),
        }));
    hung.assert_reason("Provider timed out after 10 seconds");
    hung.assert_escape_closes();

    for (result, reason) in [
        (Err("no session list".to_owned()), "no session list"),
        (
            Ok(Reply::Fields {
                values: Default::default(),
            }),
            "Action returned an invalid palette reply",
        ),
    ] {
        let mut execution = started();
        let scope = execution.answer_discovery();
        execution.command(Command::Reply { scope, result });
        execution.assert_reason(reason);
        execution.assert_escape_closes();
    }

    // Using the action again tries again.
    let mut again = started();
    again.reply(&["new-session"]);
    again.open_sessions();
    again.assert_loading();
    again.answer_launch(&["work"]);
    again.assert_list("work");
}

#[test]
fn open_sessions_ignores_replies_and_timers_of_an_earlier_opening() {
    use yinz_types::command_palette::{Command, Reply};
    let mut waiting = SourceView::closed(screen());
    waiting.open_sessions();
    let stale = waiting.launch_timeout();
    waiting.open_sessions();
    assert!(!waiting.screen.plugin_palette_instruction(stale));
    waiting.assert_loading();
    let stale = waiting.launch_timeout();
    waiting.assert_escape_closes();
    waiting.open_sessions();
    assert!(!waiting.screen.plugin_palette_instruction(stale));
    waiting.assert_loading();

    let mut asked = SourceView::with_two_providers();
    asked.open_sessions();
    asked.discovered();
    let stale = asked.scope.clone();
    asked.open_sessions();
    asked.command(Command::Reply {
        scope: stale,
        result: Ok(Reply::Actions {
            actions: vec![source_action("switch-session", 9)],
        }),
    });
    assert_eq!(asked.released(), ["switch-session#9"]);
    asked.assert_loading();
}

#[test]
fn open_sessions_replaces_an_open_palette() {
    let other = ClientId::new(2);
    let with_other_client = || {
        let mut screen = screen();
        screen.add_client(other).unwrap();
        screen.toggle_command_palette(other);
        screen.command_palette_handles_input(&None, b"private query", false, other);
        screen
    };
    let finish = |mut view: SourceView, released: &[&str]| {
        let _ = view.messages();
        view.open_sessions();
        let query = view.screen.palette.palettes()[&CLIENT]
            .widget()
            .query()
            .to_owned();
        assert_eq!(query, "", "the list opens with an empty search");
        view.assert_loading();
        let (discoveries, others): (Vec<_>, Vec<_>) =
            view.messages().into_iter().partition(|message| {
                matches!(
                    message,
                    yinz_types::command_palette::Message::Discover { .. }
                )
            });
        let handles: Vec<_> = others
            .iter()
            .filter_map(|message| match message {
                yinz_types::command_palette::Message::Release { handles } => Some(handles),
                _ => None,
            })
            .flatten()
            .map(String::as_str)
            .collect();
        assert_eq!(handles, released);
        let [yinz_types::command_palette::Message::Discover { scope, .. }] = discoveries.as_slice()
        else {
            panic!("expected one discovery: {discoveries:?}");
        };
        view.scope = scope.clone();
        let scope = view.answer_discovery();
        view.show_list(scope, vec![]);
        view.discovered();
        view.reply(&["work"]);
        view.assert_list("work");
        view.assert_escape_closes();
        let untouched = &view.screen.palette.palettes()[&other];
        assert_eq!(untouched.widget().query(), "private query");
    };

    let mut root = SourceView::root(with_other_client());
    root.screen
        .command_palette_handles_input(&None, b"stale search", false, CLIENT);
    finish(root, &[]);

    finish(
        SourceView::open_with(
            with_other_client(),
            vec![source_action("nested", 7)],
            String::new(),
        ),
        &["nested#7", "source"],
    );

    let mut list = SourceView::closed(with_other_client());
    list.register("sessions", "1");
    list.open_sessions();
    list.answer_launch(&[]);
    list.screen
        .command_palette_handles_input(&None, b"stale search", false, CLIENT);
    finish(list, &["source"]);

    let mut agents = SourceView::root(with_other_client());
    agents.screen.open_palette_history(CLIENT, None, None);
    let page = agents.screen.palette.palettes()[&CLIENT].widget().view();
    assert_ne!(page, 0);
    finish(agents, &[]);
}

#[test]
fn open_sessions_cancels_only_its_own_clients_theme_preview() {
    let other = ClientId::new(2);
    for (client, cancelled) in [(CLIENT, true), (other, false)] {
        let mut screen = theme_screen();
        screen.add_client(other).unwrap();
        let _receiver = screen_wired_to_server(&mut screen);
        let original = screen.core.style.colors;
        open_themes(&mut screen);
        palette_key(&mut screen, BareKey::Up);
        let preview = screen.core.style.colors;
        assert_ne!(preview, original);

        assert_eq!(screen.open_sessions(client), Ok(()));

        assert_eq!(screen.palette.theme_preview_client().is_none(), cancelled);
        let colors = if cancelled { original } else { preview };
        assert_eq!(screen.core.style.colors, colors);
    }
}

#[test]
fn open_sessions_closes_on_escape() {
    use yinz_types::command_palette::{Command, Reply, View};

    let mut waiting = SourceView::closed(screen());
    waiting.open_sessions();
    waiting.assert_escape_closes();
    let mut asked = SourceView::with_two_providers();
    asked.open_sessions();
    asked.assert_escape_closes();
    let mut executing = SourceView::with_two_providers();
    executing.open_sessions();
    executing.discovered();
    executing.answer_discovery();
    executing.assert_escape_closes();

    let list = || {
        let mut view = SourceView::with_two_providers();
        view.open_sessions();
        view.answer_launch(&["work"]);
        view.assert_list("work");
        view
    };
    list().assert_escape_closes();
    let mut refreshing = list();
    refreshing.refresh();
    refreshing.assert_escape_closes();

    // A page opened from the list returns to it, and so does a switch that is still running.
    let mut nested = list();
    nested.key(BareKey::Enter);
    let (_, scope) = nested.executed();
    nested.command(Command::Reply {
        scope,
        result: Ok(Reply::View {
            view: View::Text {
                title: "Details".into(),
                text: "Session details".into(),
            },
        }),
    });
    let frame = nested.paint();
    assert!(
        frame.contains("Session details") && frame.contains("Esc Back"),
        "{frame}"
    );
    nested.key(BareKey::Esc);
    nested.assert_list("work");
    nested.key(BareKey::Enter);
    nested.key(BareKey::Esc);
    nested.assert_list("work");
    nested.assert_escape_closes();
}

#[test]
fn open_sessions_searches_for_text_typed_while_loading() {
    use yinz_types::command_palette::Message;
    let mut view = SourceView::closed(screen());
    view.open_sessions();
    let type_text = |view: &mut SourceView, text: &str| {
        view.screen
            .command_palette_handles_input(&None, text.as_bytes(), false, CLIENT);
    };
    type_text(&mut view, "w");
    view.assert_loading();
    view.register("sessions", "1");
    let messages = view.messages();
    let [Message::Discover { scope, query, .. }] = messages.as_slice() else {
        panic!("expected one discovery: {messages:?}");
    };
    assert_eq!(query, "", "the text is not for the plugin's root");
    view.scope = scope.clone();
    type_text(&mut view, "o");
    assert!(view.messages().is_empty(), "typing cancels nothing");
    let scope = view.answer_discovery();
    type_text(&mut view, "r");
    assert!(view.messages().is_empty(), "typing cancels nothing");
    view.show_list(scope, vec![source_action("other", 0)]);
    let messages = view.messages();
    let [Message::Discover {
        scope,
        query,
        source: Some(_),
        ..
    }] = messages.as_slice()
    else {
        panic!("expected the list's search: {messages:?}");
    };
    assert_eq!(query, "wor");
    view.scope = scope.clone();
    view.paint();
    assert_eq!(view.enter(), None, "this row does not answer the search");
    let number = view.reply(&["work"]);
    assert_eq!(view.executed().0, format!("work#{number}"));
    assert_palette_query(&view.paint(), "wor");
}

#[test]
fn open_sessions_recovers_when_its_provider_reloads_while_loading() {
    for executing in [false, true] {
        let mut view = SourceView::with_two_providers();
        view.open_sessions();
        view.discovered();
        if executing {
            view.answer_discovery();
        }
        view.unregister("1");
        view.assert_loading();
        view.register("sessions", "3");
        view.answer_launch(&["work"]);
        view.assert_list("work");
    }
}

/// The root asks every provider, so an opening that replaces it still knows the others.
#[test]
fn open_sessions_keeps_loading_when_another_provider_goes_away() {
    for executing in [false, true] {
        for escape in [false, true] {
            let mut view = SourceView::with_two_providers();
            view.screen.toggle_command_palette(CLIENT);
            let _ = view.messages();
            view.open_sessions();
            view.discovered();
            let running = executing.then(|| view.answer_discovery());
            view.unregister("2");
            view.assert_loading();
            if escape {
                view.assert_escape_closes();
                continue;
            }
            let scope = running.unwrap_or_else(|| view.answer_discovery());
            view.show_list(scope, vec![]);
            view.discovered();
            view.reply(&["work"]);
            view.assert_list("work");
        }
    }

    let mut failed = SourceView::with_two_providers();
    failed.screen.toggle_command_palette(CLIENT);
    let _ = failed.messages();
    failed.open_sessions();
    failed.discovered();
    failed.reply(&["new-session"]);
    failed.unregister("2");
    failed.assert_reason("The session plugin has no Switch session action.");
}

#[test]
fn open_sessions_falls_back_to_the_root_when_its_provider_goes_away() {
    let mut view = SourceView::with_two_providers();
    view.open_sessions();
    let session = "work-session";
    view.answer_launch(&[session]);
    view.assert_list(session);
    view.screen
        .command_palette_handles_input(&None, b"wo", false, CLIENT);
    view.unregister("1");
    let frame = view.paint();
    assert!(
        frame.contains(REMOVED) && frame.contains("New pane"),
        "{frame}"
    );
    assert!(!frame.contains(session) && !frame.contains('›'), "{frame}");
    assert_palette_query(&frame, "");

    // An Enter meant for a session runs no command.
    let actions = palette_actions_receiver(&mut view.screen);
    assert_eq!(view.enter(), None);
    assert!(view.is_open());
    assert!(!actions.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::ActivateCommandPaletteAction { .. }
    )));
    view.register("sessions", "3");
    let frame = view.paint();
    assert!(frame.contains(REMOVED), "{frame}");
    view.assert_escape_closes();
}

#[test]
fn open_sessions_reports_a_client_it_cannot_open_for() {
    let mut screen = screen();
    assert_eq!(
        screen.open_sessions(ClientId::new(99)),
        Err("Cannot open the session list: the client has no active pane.")
    );
    assert!(!screen.palette.has_open_palettes());
}

#[test]
fn resume_past_agent_pickers_keep_the_worktree_and_launch_the_selected_run() {
    use yinz_bus::command_palette::{
        AgentAction, AgentReply, AgentRequest, HistoryAction, HistoryReply, HistoryRow,
        Instruction, ResumeScope,
    };
    for (command, scope) in [
        ("Resume past agent", ResumeScope::All),
        ("Resume agent by worktree", ResumeScope::Worktrees),
    ] {
        let mut screen = screen();
        let (tx, requests) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
        let next = || loop {
            let (instruction, _) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
            if let PluginInstruction::PaletteAgent(request) = instruction
                && matches!(request.action, AgentAction::History(_))
            {
                break *request;
            }
        };
        let reply = |request: &AgentRequest, action| Instruction::AgentReply {
            client: CLIENT,
            opening: request.opening,
            step: request.step,
            reply: Ok(AgentReply::History(HistoryReply::Rows {
                archive: Default::default(),
                rows: vec![HistoryRow {
                    id: "choice".into(),
                    label: "Choice".into(),
                    description: String::new(),
                    action,
                }],
                status: String::new(),
            })),
        };
        palette_search(&mut screen, command);
        palette_key(&mut screen, BareKey::Enter);
        let initial = next();
        assert!(
            matches!(&initial.action, AgentAction::History(HistoryAction::ResumeSearch { scope: actual, .. }) if actual == &scope)
        );
        let expected = if scope == ResumeScope::Worktrees {
            screen.command_palette_handles_input(&None, b"my tree", false, CLIENT);
            let current = next();
            assert!(
                matches!(&current.action, AgentAction::History(HistoryAction::ResumeSearch { scope: ResumeScope::Worktrees, query }) if query.text == "my tree")
            );
            let chosen = ResumeScope::Directory("/src/my tree".into());
            screen.plugin_palette_instruction(reply(
                &current,
                HistoryAction::ResumeSearch {
                    scope: chosen.clone(),
                    query: Default::default(),
                },
            ));
            palette_key(&mut screen, BareKey::Enter);
            let opened = next();
            assert!(
                matches!(&opened.action, AgentAction::History(HistoryAction::ResumeSearch { scope, query }) if scope == &chosen && query.text.is_empty())
            );
            chosen
        } else {
            scope
        };
        screen.command_palette_handles_input(&None, b"fix provider:codex", false, CLIENT);
        let current = next();
        assert!(
            matches!(&current.action, AgentAction::History(HistoryAction::ResumeSearch {scope,query}) if scope == &expected && query.text == "fix" && query.filters["provider"] == "codex")
        );
        screen.plugin_palette_instruction(reply(
            &current,
            HistoryAction::Resume {
                id: "selected".into(),
            },
        ));
        palette_key(&mut screen, BareKey::Enter);
        assert!(
            matches!(next().action, AgentAction::History(HistoryAction::Resume {id}) if id == "selected")
        );
    }
}
