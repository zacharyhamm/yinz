use super::*;

fn grid(content: &[u8]) -> Grid {
    let mut grid = Grid::new(
        5,
        20,
        Rc::new(RefCell::new(Palette::default())),
        Rc::new(RefCell::new(HashMap::new())),
        Rc::new(RefCell::new(LinkHandler::new())),
        Rc::new(RefCell::new(None)),
        Rc::new(RefCell::new(SixelImageStore::default())),
        Rc::new(RefCell::new(KittyImageStore::default())),
        Style::default(),
        false,
        true,
        true,
        true,
        false,
    );
    vte::Parser::new().advance(&mut grid, content);
    grid
}

#[test]
fn restore_bounds_legacy_titles_and_keeps_the_newest_stack_entries() {
    let mut snapshot = grid(b"").migration_state().unwrap();
    let title = "界".repeat(5000);
    snapshot["title"] = serde_json::json!(title);
    let stack: Vec<_> = (0..100).map(|n| format!("{n:02}{title}")).collect();
    snapshot["title_stack"] = serde_json::json!(stack);

    let mut restored = grid(b"");
    restored.restore_migration_state(snapshot).unwrap();
    assert_eq!(restored.title(), Some(&title[..4095]));
    assert!(restored.title.as_ref().unwrap().capacity() <= 4096);
    assert_eq!(restored.title_stack.len(), 64);
    for (saved, original) in restored.title_stack.iter().zip(&stack[36..]) {
        assert_eq!(saved, &original[..4094]);
        assert!(saved.capacity() <= 4096);
    }
}

#[test]
fn restore_replays_legacy_prompt_markers_in_column_order() {
    use Osc133MarkerKind::{Input, Prompt};
    let mut original = grid(b"\x1b]133;A\x07");
    let prompt = Osc133Marker {
        column: 0,
        kind: Prompt,
    };
    let input = Osc133Marker {
        column: 0,
        kind: Input,
    };
    let later = Osc133Marker {
        column: 2,
        kind: Input,
    };
    original.viewport[0].osc133_markers = vec![later, prompt, input, prompt];
    let mut restored = grid(b"");
    restored
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert_eq!(restored.viewport[0].osc133_markers, [input, prompt, later]);
}

#[test]
fn origin_relative_addressing_survives_snapshot_and_web_replay() {
    let original = grid(b"\x1b[2;4r\x1b[?6h\x1b[2;7H");
    let snapshot = original.migration_state().unwrap();
    // The field's historical spelling is part of the live migration protocol.
    assert_eq!(snapshot["erasure_mode"], true);
    let mut restored = grid(b"");
    restored.restore_migration_state(snapshot).unwrap();
    let web = grid(original.web_terminal_snapshot().unwrap().as_bytes());
    for mut candidate in [restored, web] {
        assert_eq!(
            candidate.cursor_coordinates(),
            original.cursor_coordinates()
        );
        vte::Parser::new().advance(&mut candidate, b"\x1b[99d\x1b[6n");
        assert_eq!(candidate.cursor.y, 3);
        assert_eq!(
            candidate.pending_messages_to_pty.last().unwrap(),
            b"\x1b[3;7R"
        );
    }
}

#[test]
fn semantic_snapshot_retains_alternate_screen_cursor_modes_and_scrollback() {
    let mut original = grid(b"one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix\x1b[?1049h\x1b[31mALTERNATE\x1b[?1h\x1b[?2004h\x1b[?1003h\x1b[3;7H\x1b7");
    let mut replacement = grid(b"unrelated destination");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
    assert!(replacement.is_alternate_mode_active());
    assert!(replacement.cursor_key_mode && replacement.bracketed_paste_mode);
    assert_eq!(replacement.mouse_tracking, original.mouse_tracking);
    assert_eq!(
        replacement.cursor_coordinates(),
        original.cursor_coordinates()
    );
    let suffix = b"\x1b8tail\x1b[?1049l\r\nafter";
    vte::Parser::new().advance(&mut original, suffix);
    vte::Parser::new().advance(&mut replacement, suffix);
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
    assert_eq!(
        replacement.cursor_coordinates(),
        original.cursor_coordinates()
    );
}

#[test]
fn snapshot_preserves_scrolled_viewport_and_rows_below_without_ansi_reflow() {
    let mut original = grid(b"012345678901234567890123456789\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7");
    original.move_viewport_up(2);
    let before = original.migration_state().unwrap();
    let mut replacement = grid(b"");
    replacement.restore_migration_state(before.clone()).unwrap();
    assert_eq!(replacement.migration_state().unwrap(), before);
}

#[test]
fn snapshot_preserves_distinct_agent_palettes_in_history_and_the_active_launch() {
    use yinz_types::agent::theme::*;
    let mut original = grid(b"shell");
    for (launch, role) in [("old", Role::Success), ("current", Role::Error)] {
        original.apply_agent_theme_event(AgentThemeEvent {
            version: EVENT_VERSION,
            launch_id: launch.into(),
            snapshot: Some(AgentThemeSnapshot {
                version: SNAPSHOT_VERSION,
                provider: "codex".into(),
                provider_version: "fixture".into(),
                theme: launch.into(),
                provenance: vec![],
                availability: Availability::Available,
                collisions: vec![],
                definitions: vec![Definition {
                    token: "status".into(),
                    channel: Channel::Foreground,
                    color: SourceColor::Index(2),
                    pair: None,
                    target: Some(role.into()),
                }],
            }),
        });
        vte::Parser::new().advance(
            &mut original,
            format!("\r\n\x1b[32m{launch}\x1b[0m").as_bytes(),
        );
    }
    let before = original.migration_state().unwrap();
    let mut replacement = grid(b"");
    replacement.restore_migration_state(before.clone()).unwrap();
    assert_eq!(replacement.migration_state().unwrap(), before);
    vte::Parser::new().advance(&mut original, b"\r\n\x1b[32mcontinuation");
    vte::Parser::new().advance(&mut replacement, b"\r\n\x1b[32mcontinuation");
    assert_eq!(
        replacement.migration_state().unwrap(),
        original.migration_state().unwrap()
    );
    let completed = original.render(0, 0, &Style::default()).unwrap().unwrap().0;
    vte::Parser::new().advance(&mut original, b"\x1b[?2026h\x1b[2J");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    let restored = replacement
        .render(0, 0, &Style::default())
        .unwrap()
        .unwrap()
        .0;
    assert_eq!(completed.len(), restored.len());
    assert!(completed.iter().any(|chunk| chunk
        .agent_theme
        .as_ref()
        .is_some_and(|palette| palette.has_snapshot())));
    for (before, after) in completed.iter().zip(&restored) {
        let snapshot = |chunk: &CharacterChunk| {
            chunk
                .agent_theme
                .as_ref()
                .and_then(|palette| palette.snapshot().map(|snapshot| snapshot.clone()))
        };
        assert_eq!(snapshot(before), snapshot(after));
        assert_eq!(before.terminal_characters, after.terminal_characters);
        for character in &before.terminal_characters {
            assert_eq!(
                before.application_styles(*character.styles),
                after.application_styles(*character.styles)
            );
        }
    }
}

#[test]
fn malformed_snapshot_does_not_mutate_destination() {
    let original = grid(b"source");
    let mut snapshot = original.migration_state().unwrap();
    snapshot["format"] = serde_json::json!(999);
    let mut replacement = grid(b"destination");
    let before = replacement.migration_state().unwrap();
    assert!(replacement.restore_migration_state(snapshot).is_err());
    assert_eq!(replacement.migration_state().unwrap(), before);
}

fn assert_missing_program_state_preserves_destination(field: &str) {
    let mut snapshot = grid(b"source").migration_state().unwrap();
    snapshot[field] = serde_json::json!([{"updated_ms": 0}]);
    let mut destination = grid(b"destination\x1b]7501;state=working\x07");
    let before = destination.migration_state().unwrap();
    let error = destination.restore_migration_state(snapshot).unwrap_err();
    assert_eq!(error.root_cause().to_string(), "missing program state");
    assert_eq!(destination.migration_state().unwrap(), before);
}

#[test]
fn invalid_program_status_does_not_mutate_destination() {
    assert_missing_program_state_preserves_destination("program_status");
}

#[test]
fn invalid_applicable_program_status_does_not_mutate_destination() {
    assert_missing_program_state_preserves_destination("applicable_program_status");
}

#[test]
fn restore_releases_completed_sixel() {
    let mut destination = grid(b"");
    *destination.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 8,
        height: 6,
    });
    vte::Parser::new().advance(&mut destination, b"\x1bPq~\x1b\\");
    destination
        .render(0, 0, &Style::default())
        .unwrap()
        .unwrap();
    let retained = destination.completed_sixel[0].sixel_image_id;
    let store = destination.sixel_grid.sixel_image_store.clone();
    assert!(store.borrow().image_size(retained).is_some());

    destination
        .restore_migration_state(grid(b"source").migration_state().unwrap())
        .unwrap();
    assert!(destination.completed_sixel.is_empty());
    assert!(store.borrow().image_size(retained).is_none());
}

#[test]
fn migration_preserves_incomplete_frame_but_waits_for_host_reply() {
    let mut original = grid(b"content");
    original.lock_renders();
    let mut destination = grid(b"old");
    destination
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert!(destination.is_mid_frame());
    assert_eq!(destination.dump_screen(true), original.dump_screen(true));
    original.unlock_renders();
    original.pending_messages_to_pty.push(b"reply".to_vec());
    assert!(original.validate_migration().is_err());
    assert!(original.migration_state().is_err());
}

#[test]
fn restore_paints_with_the_receiving_grids_theme() {
    use crate::panes::terminal_character::AnsiCode;
    use yinz_types::agent::theme::AgentThemeMapping;
    use yinz_types::style::TerminalTheme;
    let theme = |shade: u8| TerminalTheme {
        foreground: (shade, 2, 3),
        background: (shade, 5, 6),
        ansi: [(shade, 8, 9); 16],
    };
    // Synchronized output keeps the completed frame, which carries the source's colors.
    for synchronized in [false, true] {
        for receiving in [Some(theme(20)), None] {
            let mut original = grid(b"content");
            original.update_terminal_theme(Some(theme(10)));
            if synchronized {
                original.render(0, 0, &Style::default()).unwrap();
                vte::Parser::new().advance(&mut original, b"\x1b[?2026h");
            }
            let mut destination = grid(b"old");
            destination.update_terminal_theme(receiving);
            destination.set_agent_theme_mapping(AgentThemeMapping::Off);
            let style = destination.style;
            destination
                .restore_migration_state(original.migration_state().unwrap())
                .unwrap();
            assert_eq!(destination.style, style);
            let (chunks, ..) = destination.render(0, 0, &style).unwrap().unwrap();
            let text: String = chunks
                .iter()
                .flat_map(|chunk| &chunk.terminal_characters)
                .map(|character| character.character)
                .collect();
            assert!(text.contains("content"), "{text:?}");
            for chunk in &chunks {
                assert_eq!(
                    chunk.pane_default_bg,
                    receiving.map(|theme| AnsiCode::RgbCode(theme.background)),
                    "synchronized: {synchronized}"
                );
                assert_eq!(
                    chunk.changed_colors.and_then(|colors| colors[1]),
                    receiving.map(|theme| AnsiCode::RgbCode(theme.ansi[1]))
                );
            }
        }
    }
}

#[test]
fn restore_keeps_the_receiving_grids_application_baseline() {
    let mut original = grid(b"content\x1b]11;#102030\x07");
    original.set_application_baseline(yinz_types::style::ApplicationBaseline::fallback(
        yinz_types::style::HostTerminalThemeMode::Dark,
    ));
    let mut destination = grid(b"old");
    let mut baseline = yinz_types::style::ApplicationBaseline::fallback(
        yinz_types::style::HostTerminalThemeMode::Light,
    );
    baseline.theme.foreground = (1, 2, 3);
    destination.set_application_baseline(baseline);
    destination
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert_eq!(destination.style.application, baseline);
    vte::Parser::new().advance(&mut destination, b"\x1b]10;?\x07\x1b]11;?\x07");
    assert_eq!(
        destination.pending_messages_to_pty,
        vec![
            b"\x1b]10;rgb:0101/0202/0303\x07".to_vec(),
            // The migrated application override still wins.
            b"\x1b]11;rgb:1010/2020/3030\x07".to_vec(),
        ]
    );
}

#[test]
fn restore_reports_the_receiving_sessions_styled_underline_support() {
    for supported in [false, true] {
        let mut original = grid(b"");
        original.update_render_options(!supported, true);
        let mut replacement = grid(b"");
        replacement.update_render_options(supported, true);
        replacement
            .restore_migration_state(original.migration_state().unwrap())
            .unwrap();
        // XTGETTCAP for `Su`.
        vte::Parser::new().advance(&mut replacement, b"\x1bP+q5375\x1b\\");
        assert_eq!(
            replacement.take_pending_messages_to_pty(),
            [format!("\x1bP{}+r5375\x1b\\", u8::from(supported)).into_bytes()]
        );
    }
}

#[test]
fn a_restored_synchronized_frame_gets_a_fresh_deadline() {
    let mut original = grid(b"content");
    original.lock_renders();
    let snapshot = original.migration_state().unwrap();
    // The source's lock has lapsed by the time the destination restores it.
    original.render_lock_deadline = Some(std::time::Instant::now());
    let before = std::time::Instant::now();
    let mut destination = grid(b"old");
    destination.restore_migration_state(snapshot).unwrap();
    let deadline = destination.sync_output_deadline().unwrap();
    assert!(deadline >= before + SYNCHRONIZED_OUTPUT_TIMEOUT);
    assert!(destination.expire_sync_output(deadline));
    assert!(!destination.is_mid_frame());
    // A lapsed lock is not carried to another destination.
    let mut lapsed = grid(b"content");
    lapsed.lock_renders();
    lapsed.render_lock_deadline = Some(std::time::Instant::now());
    let mut destination = grid(b"old");
    destination
        .restore_migration_state(lapsed.migration_state().unwrap())
        .unwrap();
    assert!(!destination.is_mid_frame());
    assert_eq!(destination.sync_output_deadline(), None);
}

#[test]
fn a_frame_that_begins_before_the_first_render_does_not_blank_a_restored_grid() {
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(grid(b"finished frame").migration_state().unwrap())
        .unwrap();
    vte::Parser::new().advance(&mut replacement, b"\x1b[?2026h\x1b[H\x1b[2Kpart");
    let shown: String = replacement
        .render(0, 0, &Style::default())
        .unwrap()
        .unwrap()
        .0
        .iter()
        .flat_map(|chunk| &chunk.terminal_characters)
        .map(|cell| cell.character)
        .collect();
    assert!(shown.contains("finished frame"), "{shown:?}");
}

#[test]
fn migration_keeps_the_completed_frame_cursor_with_its_cell() {
    let mut original = grid(b"old");
    let mut parser = vte::Parser::new();
    original.render(0, 0, &Style::default()).unwrap();
    parser.advance(&mut original, b"\x1b[?2026h\x1b[3;2HX\x08\x1b[6 q");
    assert!(original.render(0, 0, &Style::default()).unwrap().is_none());
    parser.advance(&mut original, b"\x1b[?2026l\x1b[?2026hY\x1b[H\x1b[?25l");
    let mut restored = grid(b"");
    restored
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    let cursor = restored.frame_cursor().unwrap();
    assert_eq!((cursor.x, cursor.y, cursor.visible), (1, 2, Some(true)));
    assert_eq!(cursor.shape.get_csi_str(), "\x1b[6 q");
    assert_eq!(
        restored.frame_cell(cursor.x, cursor.y).unwrap().1.character,
        'X'
    );
}

#[test]
fn migration_repaints_the_completed_frame_until_synchronized_output_ends() {
    let mut original = grid(b"\x1b[31mcompleted frame");
    original
        .selection
        .set_start_and_end_positions(Position::new(0, 0), Position::new(0, 5));
    let completed = original.render(3, 2, &Style::default()).unwrap().unwrap().0;
    assert!(!completed[0].selection_and_colors().is_empty());
    vte::Parser::new().advance(&mut original, b"\x1b[?2026h\x1b[H\x1b[32mpartial update ");
    assert!(original.is_mid_frame());
    let snapshot = original.migration_state().unwrap();
    original.render_full_viewport();
    let locked = original.render(3, 2, &Style::default()).unwrap().unwrap().0;
    assert_eq!(format!("{locked:?}"), format!("{completed:?}"));
    for content in [b"".as_slice(), b"previous destination frame"] {
        let mut replacement = grid(content);
        replacement.render(0, 0, &Style::default()).unwrap();
        replacement
            .restore_migration_state(snapshot.clone())
            .unwrap();
        let restored = replacement
            .render(3, 2, &Style::default())
            .unwrap()
            .unwrap()
            .0;
        assert_eq!(format!("{restored:?}"), format!("{locked:?}"));
        assert!(replacement
            .render(3, 2, &Style::default())
            .unwrap()
            .is_none());
        vte::Parser::new().advance(&mut replacement, b"\x1b[?2026l");
        let updated = replacement
            .render(3, 2, &Style::default())
            .unwrap()
            .unwrap()
            .0;
        let text: String = updated
            .iter()
            .flat_map(|chunk| &chunk.terminal_characters)
            .map(|cell| cell.character)
            .collect();
        assert!(text.contains("partial update"));
    }
    // The same restoration path is used to resume the original grid on rollback.
    original.restore_migration_state(snapshot).unwrap();
    let rolled_back = original.render(3, 2, &Style::default()).unwrap().unwrap().0;
    assert_eq!(format!("{rolled_back:?}"), format!("{locked:?}"));
}

#[test]
fn migration_remaps_hyperlinks_in_the_completed_frame() {
    let mut original = grid(b"\x1b]8;;https://source.example\x1b\\source\x1b]8;;\x1b\\");
    original.render(0, 0, &Style::default()).unwrap();
    vte::Parser::new().advance(&mut original, b"\x1b[?2026h\x1b[2J");
    let mut replacement = grid(b"\x1b]8;;https://existing.example\x1b\\existing\x1b]8;;\x1b\\");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    let frame = replacement
        .render(0, 0, &Style::default())
        .unwrap()
        .unwrap()
        .0;
    let anchor = frame[0].terminal_characters[0].styles.link_anchor;
    assert_ne!(anchor, Some(LinkAnchor::Start(0)));
    assert!(replacement
        .link_handler
        .borrow()
        .output_osc8(anchor)
        .unwrap()
        .contains("source.example"));
}

#[test]
fn migration_accepts_snapshots_without_a_completed_frame() {
    let original = grid(b"legacy snapshot");
    let mut snapshot = original.migration_state().unwrap();
    snapshot.as_object_mut().unwrap().remove("completed_text");
    let mut replacement = grid(b"");
    replacement.restore_migration_state(snapshot).unwrap();
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
}

#[test]
fn invalid_completed_frame_does_not_mutate_destination() {
    let mut original = grid(b"source");
    original.render(0, 0, &Style::default()).unwrap();
    original.lock_renders();
    let snapshot = original.migration_state().unwrap();
    for (field, invalid) in [
        ("agent_theme", serde_json::json!(999)),
        ("changed_colors", serde_json::json!([])),
    ] {
        let mut malformed = snapshot.clone();
        malformed["completed_text"][0][0][field] = invalid;
        let mut replacement = grid(b"destination");
        let before = replacement.migration_state().unwrap();
        assert!(replacement.restore_migration_state(malformed).is_err());
        assert_eq!(replacement.migration_state().unwrap(), before);
    }
}

#[test]
fn migration_does_not_turn_temporary_command_feedback_into_a_permanent_highlight() {
    let mut original = grid(b"content");
    original.set_command_output_flash(Position::new(0, 0), Position::new(0, 3));
    assert!(original.command_output_flash_is_shown());
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert!(!replacement.command_output_flash_is_shown());
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
}

#[test]
fn hyperlinks_merge_without_rebinding_existing_destination_links() {
    let source = grid(b"\x1b]8;;https://source.example\x1b\\source\x1b]8;;\x1b\\");
    let mut replacement = grid(b"\x1b]8;;https://existing.example\x1b\\existing\x1b]8;;\x1b\\");
    let links = replacement.link_handler.clone();
    replacement
        .restore_migration_state(source.migration_state().unwrap())
        .unwrap();
    assert!(links
        .borrow()
        .output_osc8(Some(LinkAnchor::Start(0)))
        .unwrap()
        .contains("existing.example"));
    let anchor = replacement.viewport[0].columns[0].styles.link_anchor;
    assert!(links
        .borrow()
        .output_osc8(anchor)
        .unwrap()
        .contains("source.example"));
}

#[test]
fn snapshots_are_exchanged_with_servers_that_followed_printed_urls() {
    let mut original = grid(b"https://a.example/b");
    original.read_changes(0, 0);
    let mut snapshot = original.migration_state().unwrap();
    // Such a server requires the tracker's fields, and sends one that is in use.
    assert_eq!(
        snapshot["hyperlink_tracker"],
        serde_json::json!({
            "buffer": "",
            "cursor_positions": [],
            "start_position": null,
            "last_cursor": null,
        })
    );
    snapshot["hyperlink_tracker"] = serde_json::json!({
        "buffer": "h",
        "cursor_positions": [{"x": 0, "y": 0}],
        "start_position": {"x": 0, "y": 0},
        "last_cursor": {"x": 0, "y": 0},
    });
    let mut replacement = grid(b"");
    replacement.restore_migration_state(snapshot).unwrap();
    // The restored link still follows the text.
    vte::Parser::new().advance(&mut replacement, b"\x1b[1;19Hc");
    replacement.read_changes(0, 0);
    let links = replacement.link_handler.borrow();
    for cell in &replacement.viewport[0].columns {
        assert_eq!(
            links.uri(cell.styles.link_anchor),
            Some("https://a.example/c")
        );
    }
}

/// The snapshot of a server that did not record which ids a program set.
fn without_explicit_ids(mut snapshot: serde_json::Value) -> serde_json::Value {
    for link in snapshot["links"]["links"].as_array_mut().unwrap() {
        link.as_object_mut().unwrap().remove("explicit_id").unwrap();
    }
    snapshot
}

fn shown_uris(grid: &mut Grid) -> Vec<(char, String)> {
    grid.read_changes(0, 0);
    let links = grid.link_handler.borrow();
    grid.viewport
        .iter()
        .flat_map(|row| &row.columns)
        .filter_map(|cell| {
            let uri = links.uri(cell.styles.link_anchor)?;
            Some((cell.character, uri.to_owned()))
        })
        .collect()
}

fn linked(text: &str, uri: &str) -> Vec<(char, String)> {
    text.chars().map(|c| (c, uri.to_owned())).collect()
}

#[test]
fn links_a_program_set_survive_a_snapshot_that_does_not_record_their_ids() {
    let target = "https://set.example/label";
    // An id can look like the number of a detected URL, and even match the index.
    for id in ["1", "0", "link"] {
        for text in ["label", "https://other.example"] {
            let mut original =
                grid(format!("\x1b]8;id={id};{target}\x1b\\{text}\x1b]8;;\x1b\\").as_bytes());
            original.read_changes(0, 0);
            let mut replacement = grid(b"");
            replacement
                .restore_migration_state(without_explicit_ids(original.migration_state().unwrap()))
                .unwrap();
            assert_eq!(
                shown_uris(&mut replacement),
                linked(text, target),
                "{id} {text}"
            );
        }
    }
    // Text printed into a link that was still open belongs to it.
    let original = grid(format!("\x1b]8;id=0;{target}\x1b\\").as_bytes());
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(without_explicit_ids(original.migration_state().unwrap()))
        .unwrap();
    vte::Parser::new().advance(&mut replacement, b"label");
    assert_eq!(shown_uris(&mut replacement), linked("label", target));
}

#[test]
fn detected_links_in_an_older_snapshot_still_follow_the_text() {
    for (number, printed) in [
        ("0", ""),
        // An update merged the table into another one.
        ("7", ""),
        // The end of the URL was overwritten before the snapshot.
        ("0", "\x1b[1;17Hxyz"),
    ] {
        let mut original = grid(b"https://a.example/foo");
        original.read_changes(0, 0);
        vte::Parser::new().advance(&mut original, printed.as_bytes());
        let mut snapshot = without_explicit_ids(original.migration_state().unwrap());
        snapshot["links"]["links"][0]["id"] = number.into();
        let mut replacement = grid(b"");
        replacement.restore_migration_state(snapshot).unwrap();
        vte::Parser::new().advance(&mut replacement, b"\x1b[1;19Hbar");
        let uri: String = shown_uris(&mut replacement)
            .iter()
            .map(|(c, _)| *c)
            .collect();
        assert!(uri.ends_with("bar"), "{uri}");
        assert_eq!(shown_uris(&mut replacement), linked(&uri, &uri));
        vte::Parser::new().advance(&mut replacement, b"\x1b[1;1Hx");
        assert_eq!(shown_uris(&mut replacement), []);
    }
}

#[test]
fn a_snapshot_has_no_scrollback_link_to_a_reused_entry() {
    let mut original = grid(b"");
    let rows = original.height;
    for number in 0..rows * 3 {
        let text = format!("https://a.example/{number}\r\n");
        vte::Parser::new().advance(&mut original, text.as_bytes());
        original.read_changes(0, 0);
    }
    let snapshot: Snapshot = serde_json::from_value(original.migration_state().unwrap()).unwrap();
    assert!(!snapshot.lines_above.is_empty());
    // An older server shows these links as they are.
    for row in snapshot.lines_above.iter().chain(&snapshot.viewport) {
        for run in &row.columns {
            if let Some(uri) = snapshot.links.uri(run.template.styles.link_anchor) {
                assert_eq!(uri, run.text);
            }
        }
    }
    assert!(snapshot
        .viewport
        .iter()
        .flat_map(|row| &row.columns)
        .any(|run| snapshot
            .links
            .uri(run.template.styles.link_anchor)
            .is_some()));
}

#[test]
fn snapshots_keep_where_lines_of_the_alternate_screen_end() {
    let width = grid(b"").width;
    let url = format!("https://a.example/{}", "b".repeat(width - 18));
    let original = grid(format!("\x1b[?1049h{url}\r\nnext").as_bytes());
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert_eq!(shown_uris(&mut replacement), linked(&url, &url));

    // The application wrapped the URL itself.
    let original = grid(format!("\x1b[?1049h{url}\x1b[2;1Hnext").as_bytes());
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    let whole = format!("{url}next");
    assert_eq!(shown_uris(&mut replacement), linked(&whole, &whole));

    // The prompt of less is in place of the next row, which less prints after the move.
    let height = original.height;
    let page = format!("\x1b[?1049h\x1b[{};1H{url} \x08:\x1b[K", height - 1);
    let original = grid(page.as_bytes());
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    vte::Parser::new().advance(&mut replacement, b"\r\x1b[Knext\r\n:\x1b[K");
    assert_eq!(shown_uris(&mut replacement), linked(&whole, &whole));

    // A narrower pane hides the end of the first row until it is wide enough again.
    let mut original = grid(format!("\x1b[?1049h{url}next").as_bytes());
    original.change_size(height, width - 3);
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert!(shown_uris(&mut replacement)
        .iter()
        .all(|(_, uri)| *uri == url[..width - 3]));
    replacement.change_size(height, width);
    assert_eq!(shown_uris(&mut replacement), linked(&whole, &whole));
}

#[test]
fn a_cleared_screen_still_grows_without_its_history_after_a_restore() {
    let history: String = (0..30).map(|n| format!("old{n}\r\n")).collect();
    let mut original = grid(format!("{history}\x1b[H\x1b[2J$ ").as_bytes());
    original.force_change_size(1, 20);
    let snapshot = original.migration_state().unwrap();
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(snapshot.clone())
        .unwrap();
    replacement.force_change_size(5, 20);
    assert_eq!(replacement.dump_screen(false).trim_end(), "$");
    assert_eq!(replacement.cursor.y, 0);

    // A snapshot of an older server does not say where the screen began.
    let mut snapshot = snapshot;
    let row = snapshot["viewport"][0].as_object_mut().unwrap();
    assert_eq!(row.remove("begins_screen"), Some(true.into()));
    replacement.restore_migration_state(snapshot).unwrap();
    replacement.force_change_size(5, 20);
    assert_eq!(replacement.viewport.len(), 5);
    assert_eq!(replacement.cursor.y, 4);
}

#[test]
fn colored_scrollback_snapshot_uses_compact_runs() {
    let mut original = grid(b"\x1b[31mcolored");
    let character = original.viewport[0].columns[0].clone();
    let mut row = Row::new();
    row.columns = std::iter::repeat_n(character, 80).collect();
    original.lines_above = original.lines_above.with_rows(vec![row; 10_000].into());
    original.scrollback_buffer_lines = original.recalculate_scrollback_buffer_count();
    original.validate_migration().unwrap();
    let snapshot = original.migration_state().unwrap();
    assert!(serde_json::to_vec(&snapshot).unwrap().len() < 8_000_000);
    for row in snapshot["lines_above"].as_array().unwrap() {
        assert_eq!(row["columns"].as_array().unwrap().len(), 1);
    }
    let mut replacement = grid(b"");
    replacement.restore_migration_state(snapshot).unwrap();
    assert_eq!(replacement.lines_above.len(), 10_000);
    assert_eq!(
        replacement.migration_state().unwrap(),
        original.migration_state().unwrap()
    );
}

#[test]
fn character_runs_preserve_widths_and_explicit_blanks() {
    let mut original = grid("\x1b[31m界e\u{301}  \x1b[32mx".as_bytes());
    original.viewport[0]
        .columns
        .push_back(EMPTY_TERMINAL_CHARACTER.clone());
    original.viewport[0]
        .columns
        .push_back(TerminalCharacter::new_singlewidth('界'));
    let mut replacement = grid(b"");
    replacement
        .restore_migration_state(original.migration_state().unwrap())
        .unwrap();
    assert!(replacement.viewport[0].columns == original.viewport[0].columns);
}

#[test]
fn clustered_cells_round_trip_as_text_not_table_ids() {
    let family = "\u{1F469}\u{200D}\u{1F467}";
    let mut original =
        grid(format!("e\u{301}\u{302}x{family}\x1b[31ma\u{301}\r\n\u{1F44D}\u{1F3FD}").as_bytes());
    let snapshot = original.migration_state().unwrap();
    let encoded = snapshot.to_string();
    assert!(
        encoded.contains("\u{301}\u{302}"),
        "attached text is stored as text"
    );
    let mut replacement = grid(b"");
    replacement.restore_migration_state(snapshot).unwrap();
    assert!(replacement.viewport[0].columns == original.viewport[0].columns);
    assert!(replacement.viewport[1].columns == original.viewport[1].columns);
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
    // REP after the restore repeats the whole cluster, as it would have before.
    let suffix = "\x1b[2b".as_bytes();
    vte::Parser::new().advance(&mut original, suffix);
    vte::Parser::new().advance(&mut replacement, suffix);
    assert_eq!(replacement.dump_screen(true), original.dump_screen(true));
}

#[test]
fn snapshots_without_attached_text_still_restore() {
    let original = grid("e\u{301}".as_bytes());
    let mut snapshot = original.migration_state().unwrap();
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("attached");
                map.values_mut().for_each(strip);
            },
            serde_json::Value::Array(values) => values.iter_mut().for_each(strip),
            _ => {},
        }
    }
    strip(&mut snapshot);
    let mut replacement = grid(b"");
    replacement.restore_migration_state(snapshot).unwrap();
    assert_eq!(replacement.dump_screen(true), "e");
}

#[test]
fn transferred_alternate_screen_overflow_never_enters_normal_history() {
    let mut original =
        grid(b"normal-1\r\nnormal-2\r\nnormal-3\r\nnormal-4\r\nnormal-5\r\nnormal-6\x1b[3;4H");
    let normal = original.dump_screen(true);
    let cursor = original.cursor_coordinates();
    vte::Parser::new().advance(
        &mut original,
        b"\x1b[?1049h\x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[>1u\x1b[2Jprompt>",
    );
    let state = original.migration_state().unwrap();
    let mut restored = grid(b"");
    restored.restore_migration_state(state).unwrap();
    // A normal prompt submission causes a fullscreen application to repaint
    // more rows than its viewport. These must remain in the alternate buffer.
    for round in 0..3 {
        let output = format!(
            "\x1b[H\x1b[2J{}\x1b[2;1Hprompt-{round}>",
            (0..20)
                .map(|i| format!("transcript-{i}\r\n"))
                .collect::<String>()
        );
        vte::Parser::new().advance(&mut restored, output.as_bytes());
        assert!(restored.lines_above.is_empty());
    }
    assert!(restored.bracketed_paste_mode);
    assert!(restored.supports_kitty_keyboard_protocol);
    assert_eq!(restored.mouse_tracking, original.mouse_tracking);
    vte::Parser::new().advance(&mut restored, b"\x1b[?1049l");
    assert_eq!(restored.dump_screen(true), normal);
    assert_eq!(restored.cursor_coordinates(), cursor);
}

#[test]
fn snapshot_keeps_buttons_and_loads_without_them() {
    let original = grid(b"\x1b[=2mab\x1b[=0mc");
    let mut state = original.migration_state().unwrap();
    let mut replacement = grid(b"");
    replacement.restore_migration_state(state.clone()).unwrap();
    let buttons = |grid: &Grid| -> Vec<_> {
        let columns = grid.viewport[0].columns.iter();
        columns.map(|c| c.styles.button.is_some()).collect()
    };
    assert_eq!(buttons(&replacement), [true, true, false]);

    // An older server's snapshot has no such field.
    fn remove(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                fields.remove("button");
                fields.values_mut().for_each(remove);
            },
            serde_json::Value::Array(values) => values.iter_mut().for_each(remove),
            _ => {},
        }
    }
    remove(&mut state);
    replacement.restore_migration_state(state).unwrap();
    assert_eq!(buttons(&replacement), [false; 3]);
    assert_eq!(replacement.dump_screen(false), original.dump_screen(false));
}

#[test]
fn custom_tab_stops_survive_migration_and_web_replay() {
    for stops in [vec![], vec![0, 3, 11, 18, 19], vec![5], vec![8, 16]] {
        let mut input = String::from("\x1b[3g");
        for &x in stops.iter().rev() {
            input.push_str(&format!("\x1b[{}G\x1bH\x1bH", x + 1));
        }
        let original = grid(input.as_bytes());
        let snapshot = original.migration_state().unwrap();
        assert_eq!(snapshot["horizontal_tabstops"], serde_json::json!(stops));
        let mut restored = grid(b"");
        restored.restore_migration_state(snapshot).unwrap();
        let web = grid(original.web_terminal_snapshot().unwrap().as_bytes());
        for mut candidate in [original, restored, web] {
            // The snapshot's set would hide a stop that is held twice.
            assert!(candidate.horizontal_tabstops.iter().eq(stops.clone()));
            let mut parser = vte::Parser::new();
            for x in 0..candidate.width {
                let cmd = format!("\x1b[{}G", x + 1);
                parser.advance(&mut candidate, cmd.as_bytes());
                parser.advance(&mut candidate, b"\t");
                let next = stops
                    .iter()
                    .copied()
                    .find(|&s| s > x)
                    .unwrap_or(candidate.width - 1);
                assert_eq!(candidate.cursor.x, next, "forward from {x} with {stops:?}");
                parser.advance(&mut candidate, cmd.as_bytes());
                parser.advance(&mut candidate, b"\x1b[Z");
                let previous = stops.iter().copied().rfind(|&s| s < x).unwrap_or(0);
                assert_eq!(candidate.cursor.x, previous, "back from {x} with {stops:?}");
            }
        }
    }
}

#[test]
fn migration_keeps_cleared_alternate_tab_stops_and_custom_normal_stops() {
    for width in [20, 28] {
        let mut original = grid(b"\x1b[3g\x1b[4G\x1bH\r\x1b[?1049h");
        original.change_size(5, width);
        vte::Parser::new().advance(&mut original, b"\x1b[3g");
        original.change_size(5, 10);
        let mut restored = grid(b"");
        restored
            .restore_migration_state(original.migration_state().unwrap())
            .unwrap();
        for mut candidate in [original, restored] {
            candidate.change_size(5, width);
            let mut parser = vte::Parser::new();
            parser.advance(&mut candidate, b"\r\tX\r\n\tY");
            let gap = " ".repeat(width - 1);
            assert_eq!(candidate.dump_screen(false), format!("{gap}X\n{gap}Y"));
            candidate.change_size(5, 20);
            parser.advance(&mut candidate, b"\x1b[?1049l\r\tX\r\n\tY");
            assert_eq!(candidate.dump_screen(false), "   X\n   Y");
        }
    }
}

#[test]
fn legacy_alternate_tab_stops_restore_active_edits_and_default_on_exit() {
    let original = grid(b"\x1b[?1049h\x1b[3g\x1b[4G\x1bH");
    let mut saved = original.migration_state().unwrap();
    saved["alternate"]
        .as_object_mut()
        .unwrap()
        .remove("tabstops");
    let mut restored = grid(b"");
    restored.restore_migration_state(saved).unwrap();
    let mut parser = vte::Parser::new();
    parser.advance(&mut restored, b"\r\t");
    assert_eq!(restored.cursor.x, 3);
    parser.advance(&mut restored, b"\x1b[?1049l\r\t");
    assert_eq!(restored.cursor.x, 8);

    // A previous alternate-screen resize could leave offscreen stops in the normal buffer.
    let mut saved = restored.migration_state().unwrap();
    saved["horizontal_tabstops"] = serde_json::json!([3, 24]);
    restored.restore_migration_state(saved).unwrap();
    restored.force_change_size(5, 20);
    parser.advance(&mut restored, b"\r\t");
    assert_eq!(restored.cursor.x, 3);
}

#[test]
fn alternate_screen_resize_retains_offscreen_tab_stops_on_migration() {
    let mut original = grid(b"\x1b[?1049h");
    original.change_size(5, 8);
    let saved = original.migration_state().unwrap();
    assert_eq!(saved["horizontal_tabstops"], serde_json::json!([8, 16]));
    let mut restored = grid(b"");
    restored.restore_migration_state(saved).unwrap();
    for mut candidate in [original, restored] {
        let mut parser = vte::Parser::new();
        parser.advance(&mut candidate, b"\t");
        assert_eq!(candidate.cursor.x, 7);
        candidate.change_size(5, 30);
        parser.advance(&mut candidate, b"\t\t");
        assert_eq!(candidate.cursor.x, 16);
        parser.advance(&mut candidate, b"\t");
        assert_eq!(candidate.cursor.x, 24);
        parser.advance(&mut candidate, b"\t");
        assert_eq!(candidate.cursor.x, 29);
        parser.advance(&mut candidate, b"\x1b[Z\x1b[Z");
        assert_eq!(candidate.cursor.x, 16);
    }
}

#[test]
fn leaving_a_migrated_alternate_screen_gives_a_new_width_its_tab_stops() {
    let mut parser = vte::Parser::new();
    // Seven columns have no default stops, as if a program had cleared them.
    for columns in [7, 12] {
        let mut original = grid(b"");
        original.change_size(5, columns);
        if columns == 12 {
            parser.advance(&mut original, b"\x1b[3g\x1b[4G\x1bH\r");
        }
        parser.advance(&mut original, b"\x1b[?1049h");
        original.change_size(5, 20);
        let web = grid(original.web_terminal_snapshot().unwrap().as_bytes());
        let mut restored = grid(b"");
        restored
            .restore_migration_state(original.migration_state().unwrap())
            .unwrap();
        for mut candidate in [original, restored, web] {
            parser.advance(&mut candidate, b"\x1b[?1049l");
            let stops: Vec<_> = candidate.horizontal_tabstops.iter().collect();
            assert_eq!(stops, [8, 16], "entered with {columns} columns");
        }
    }
}

#[test]
fn pixel_mouse_reports_survive_a_server_update_and_become_cells_in_a_web_terminal() {
    let event = yinz_types::mouse::MouseEvent::new_left_press_event(Position::new(0, 1));
    let cells = Some("\x1b[<0;2;1M");
    let original = grid(b"\x1b[?1003;1016h");
    let pixels = original.mouse_event_signal(&event, None);
    let saved = original.migration_state().unwrap();
    let mut restored = grid(b"");
    restored.restore_migration_state(saved.clone()).unwrap();
    let web = grid(original.web_terminal_snapshot().unwrap().as_bytes());
    assert!(restored.wants_pixel_motion());
    assert_eq!(restored.mouse_event_signal(&event, None), pixels);
    // A browser has other pixels. It reports the cell, which `web_mouse_reports` converts.
    assert!(!web.wants_pixel_motion());
    assert_eq!(web.mouse_event_signal(&event, None).as_deref(), cells);
    // An older server reads the state as that of mode 1006, which looks the closest.
    let sgr = grid(b"\x1b[?1003;1006h");
    assert_eq!(sgr.mouse_event_signal(&event, None).as_deref(), cells);
    let mut older = saved;
    older
        .as_object_mut()
        .unwrap()
        .remove("pixel_mouse_requested")
        .expect("the mode is saved");
    assert_eq!(older, sgr.migration_state().unwrap());
    // Its own state has no such field.
    let mut restored = grid(b"\x1b[?1016h");
    restored.restore_migration_state(older).unwrap();
    assert!(!restored.wants_pixel_motion());
    assert_eq!(restored.mouse_event_signal(&event, None).as_deref(), cells);
}
