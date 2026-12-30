use super::GridSnapshot;

fn snapshot(text: &str) -> GridSnapshot {
    GridSnapshot {
        text: text.to_owned(),
        cursor: None,
        styles: vec![],
    }
}

#[test]
fn palette_action_waits_for_both_the_query_and_its_selection() {
    let ready = |screen| super::palette_choice_ready(screen, "New session", "New session…");
    assert!(!ready("> \n› New session…"));
    assert!(!ready("> New session\n› New tab"));
    assert!(ready("> New session\n› New session…"));
}

#[test]
fn a_context_menu_needs_its_hook_actions_even_after_the_shell_is_ready() {
    use super::HookMenu;
    let read = |screen| HookMenu::read(screen, &["Duplicate agent", "Fork agent"]);
    assert_eq!(read("yinz-test>"), HookMenu::Pending);
    assert_eq!(read("Duplicate agent"), HookMenu::Pending);
    assert_eq!(read("Duplicate agent\nFork agent"), HookMenu::Ready);
}

#[test]
fn a_configured_menu_action_can_also_appear_in_the_fallback() {
    use super::HookMenu;
    let read = |screen| HookMenu::read(screen, &["New tab"]);
    assert_eq!(read("Copy\nNew tab"), HookMenu::Fallback);
    assert_eq!(read("New tab"), HookMenu::Ready);
    assert_eq!(HookMenu::read("Copy", &["Copy URL"]), HookMenu::Fallback);
    assert_eq!(HookMenu::read("Copy URL", &["Copy URL"]), HookMenu::Ready);
}

#[test]
fn frames_after_matches_full_replay_across_split_writes() {
    use std::io::Write;

    let size = crate::TERMINAL_SIZE;
    let screen = super::ClientScreen::new(super::Arc::new(super::Mutex::new(size)));
    let mut writer = screen.writer();
    // This writer alone sets the frame boundaries. Split both an SGR and a UTF-8 glyph.
    for bytes in [
        b"base".as_slice(),
        b"\x1b[1;",
        b"31m\xf0\x9f",
        b"\x8c\x90",
        b"\rX",
    ] {
        writer.write_all(bytes).unwrap();
    }
    let writes = screen.inner.received_bytes.lock().unwrap().writes.clone();
    let bytes = screen.raw_bytes();
    for start in [0, 4, 5, bytes.len()] {
        let frames = screen.frames_after(start);
        let expected = writes.iter().filter(|(end, _)| *end > start);
        assert_eq!(frames.len(), expected.clone().count());
        for ((at, frame), &(end, written)) in frames.iter().zip(expected) {
            let prefix = super::render_bytes(&bytes[..end], size);
            assert_eq!(*at, written);
            assert_eq!(frame.text, prefix.text);
            assert_eq!(frame.cursor, prefix.cursor);
            assert_eq!(frame.styles, prefix.styles);
        }
    }
}

#[test]
fn a_screen_check_can_request_more_output_without_blocking_the_writer() {
    use std::io::Write;

    let screen = super::ClientScreen::new(super::Arc::new(super::Mutex::new(crate::TERMINAL_SIZE)));
    let write = |bytes: &[u8]| {
        assert!(
            screen.inner.received_bytes.try_lock().is_ok(),
            "the wait holds the writer lock while checking the frame"
        );
        screen.writer().write_all(bytes).unwrap();
    };

    // Write from each kind of callback, before it has returned to its wait.
    let snapshot = screen.wait_until("first response", |grid| {
        if grid.contains("ONE") {
            return true;
        }
        write(b"ONE");
        false
    });
    assert!(snapshot.contains("ONE"));
    let bytes = screen.wait_until_raw_output("second response", |bytes| {
        if bytes.ends_with(b"TWO") {
            return true;
        }
        write(b"TWO");
        false
    });
    assert_eq!(bytes, b"ONETWO");
    let row = screen.wait_for_grid("third response", |grid| {
        let row = grid.row_of_line("ONETWOTHREE");
        if row.is_none() {
            write(b"THREE");
        }
        row
    });
    assert_eq!(row, 0);
}

#[test]
fn a_new_tile_needs_its_own_prompt_at_the_expected_cursor() {
    let expected = super::col(6).row(1);
    let mut grid = snapshot("$ \n$   █       ");
    grid.cursor = Some(super::CursorPosition { x: 4, y: 1 });
    assert!(!grid.prompt_at(expected));
    grid.text = "$ \n$     █     ".into();
    grid.cursor = Some(super::CursorPosition { x: 6, y: 1 });
    assert!(!grid.prompt_at(expected));
    grid.text = "$ \n$   $ █     ".into();
    assert!(grid.prompt_at(expected));
    assert!(!grid.prompt_at(super::col(2).row(0)));
}

#[test]
fn a_floating_frame_and_a_tiled_prompt_do_not_make_a_focused_floating_prompt() {
    let mut grid = snapshot("$ \n ┌─ Pane #2 ─┐\n │█          │");
    grid.cursor = Some(super::CursorPosition { x: 2, y: 2 });
    assert!(!grid.cursor_follows("│$ "));
    grid.text = "$ █\n ┌─ Pane #2 ─┐\n │$          │".into();
    grid.cursor = Some(super::CursorPosition { x: 2, y: 0 });
    assert!(!grid.cursor_follows("│$ "));
    grid.text = "$  \n ┌─ Pane #2 ─┐\n │$ █        │".into();
    grid.cursor = Some(super::CursorPosition { x: 4, y: 2 });
    assert!(grid.cursor_follows("│$ "));
}

#[test]
fn a_search_hit_cannot_stand_in_for_the_full_frame_tab_bar() {
    let hit = "NEEDLE on screen  Tab #1\n Ctrl + LOCK";
    assert!(!snapshot(hit).tab_bar_contains(" Tab #1"));
    let ready = snapshot(&format!(" Yinz (test)  Tab #1 \n{hit}"));
    assert!(ready.tab_bar_contains(" Tab #1"));
}

#[test]
fn a_held_member_waits_for_the_current_pane_marker_in_the_bar() {
    let held = "[0] Pane #1\n[1] member-command [ EXIT CODE: 2 ]";
    for bar in ["", " Yinz (test)  Tab #1", " Yinz (test)  [1] Tab #1"] {
        assert!(!snapshot(&format!("{bar}\n{held}")).tab_bar_contains("[0] Tab #1"));
    }
    let ready = snapshot(&format!(" Yinz (test)  [0] Tab #1 \n{held}"));
    assert!(ready.tab_bar_contains("[0] Tab #1"));
}

#[test]
fn a_watcher_can_see_the_split_before_the_single_pane_marker_clears() {
    let watcher = |bar| {
        snapshot(&format!(
            "{bar}\n [0] WATCHER_DONE │ [1] Pane #2\n Ctrl + LOCK"
        ))
    };
    for bar in ["", "Yinz (test)", "Yinz (test)  [17] Tab #1 "] {
        assert!(!crate::tab_bar_shows_no_lone_pane_id(&watcher(bar)));
    }
    assert!(crate::tab_bar_shows_no_lone_pane_id(&watcher(
        "Yinz (test)  Tab #1 "
    )));
}

#[test]
fn tab_bar_detection_accepts_current_titles_ids_and_layout_positions() {
    for text in [
        " Yinz (test-0)  [0] Tab #1  + \n$ ",
        " Yinz (test-0)  [17] survivor  + \n$ ",
        " Yinz (test-0)  renamed tab  + \n$ ",
        "$ \n Yinz (test-0)  [0] Tab #1  + ",
    ] {
        assert!(snapshot(text).tab_bar_appears(), "{text}");
    }
}

#[test]
fn tab_bar_detection_does_not_confuse_pane_titles_or_terminal_text_with_chrome() {
    for text in [
        " [1] Pane #2\n$ ",
        " Tab #1\n$ ",
        " Yinz terminal output\n unrelated ribbon ",
        " output about Yinz (test-0)  a tab ",
    ] {
        assert!(!snapshot(text).tab_bar_appears(), "{text}");
    }
}
