use super::*;

#[test]
fn primary_device_attributes_advertise_sixel_when_host_supports_it() {
    let mut grid = create_grid_with_content("");
    let mut vte_parser = vte::Parser::new();
    grid.update_sixel_host_support(true);
    vte_parser.advance(&mut grid, b"\x1b[c");
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![b"\x1b[?62;4;52c".to_vec()]
    );
}

#[test]
fn primary_device_attributes_omit_sixel_when_host_does_not_support_it() {
    let mut grid = create_grid_with_content("");
    let mut vte_parser = vte::Parser::new();
    grid.update_sixel_host_support(false);
    vte_parser.advance(&mut grid, b"\x1b[c");
    assert_eq!(grid.pending_messages_to_pty, vec![b"\x1b[?62;52c".to_vec()]);
}

#[test]
fn xtsmgraphics_color_registers_report_failure_when_host_does_not_support_sixel() {
    let mut grid = create_grid_with_content("");
    let mut vte_parser = vte::Parser::new();
    grid.update_sixel_host_support(false);
    vte_parser.advance(&mut grid, b"\x1b[?1;1S");
    assert_eq!(grid.pending_messages_to_pty, vec![b"\x1b[?1;3;0S".to_vec()]);
}

#[test]
fn xtsmgraphics_geometry_reports_failure_when_host_does_not_support_sixel() {
    let mut grid = create_grid_with_content("");
    let mut vte_parser = vte::Parser::new();
    grid.update_sixel_host_support(false);
    vte_parser.advance(&mut grid, b"\x1b[?2;1S");
    assert_eq!(grid.pending_messages_to_pty, vec![b"\x1b[?2;3;0S".to_vec()]);
}

#[test]
fn osc_52_read_is_forwarded_to_the_host() {
    let mut grid = new_grid_for_forwarding_test();
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(&mut grid, b"\x1b]52;c;?\x07");
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "clipboard reads must never be answered locally"
    );
    assert_eq!(
        grid.pending_forwarded_queries,
        vec![crate::host_query::HostQuery::ClipboardContent {
            selection: 'c',
            terminator: crate::host_query::OscTerminator::Bel,
        }]
    );
}

#[test]
fn osc_52_read_keeps_the_selection_and_terminator_of_the_query() {
    let mut grid = new_grid_for_forwarding_test();
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(&mut grid, b"\x1b]52;p;?\x1b\\");
    assert_eq!(
        grid.pending_forwarded_queries,
        vec![crate::host_query::HostQuery::ClipboardContent {
            selection: 'p',
            terminator: crate::host_query::OscTerminator::St,
        }]
    );
}

#[test]
fn osc_52_write_is_not_forwarded() {
    let mut grid = new_grid_for_forwarding_test();
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(&mut grid, b"\x1b]52;c;aGVsbG8=\x07");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "copying to the clipboard must not go through the forward path"
    );
    assert_eq!(grid.pending_clipboard_updates, vec!["hello"]);
}

#[test]
fn oversized_osc_52_is_dropped_whole_and_parsing_resumes_after_bel_or_st() {
    let payload = vec![b'A'; 16 * 1024 * 1024];
    for terminator in [b"\x07".as_slice(), b"\x1b\\"] {
        let mut grid = new_grid_for_forwarding_test();
        let mut parser = vte::Parser::new();
        parser.advance(&mut grid, b"\x1b]52;c;");
        parser.advance(&mut grid, &payload);
        parser.advance(&mut grid, b";\x1b]52;c;YQ==");
        parser.advance(&mut grid, terminator);
        assert!(grid.pending_clipboard_updates.is_empty());
        parser.advance(&mut grid, b"text\x1b]52;c;Yg==\x07");
        assert_eq!(row_text(&grid.viewport[0]).trim_end(), "text");
        assert_eq!(grid.pending_clipboard_updates, ["b"]);
    }
}

#[test]
fn osc_52_delivers_a_six_mib_copy_intact() {
    let copy = "abc".repeat(2 * 1024 * 1024);
    let mut grid = new_grid_for_forwarding_test();
    let mut parser = vte::Parser::new();
    parser.advance(&mut grid, b"\x1b]52;c;");
    parser.advance(&mut grid, BASE64_ENCODER.encode(&copy).as_bytes());
    parser.advance(&mut grid, b"\x07");
    assert_eq!(grid.pending_clipboard_updates, [copy]);
}

#[test]
fn osc_52_writes_queue_every_value_including_empty_and_repeated_content() {
    let mut grid = new_grid_for_forwarding_test();
    let mut parser = vte::Parser::new();
    parser.advance(
        &mut grid,
        b"\x1b]52;c;YQ==\x07\x1b]52;c;YQ==\x1b\\\x1b]52;c;\x07\x1b]52;c;?\x07\x1b]52;c;!invalid!\x07",
    );
    assert_eq!(grid.pending_clipboard_updates, vec!["a", "a", ""]);
    assert_eq!(grid.pending_forwarded_queries.len(), 1);
}

fn hex(value: &str) -> String {
    value.bytes().map(|byte| format!("{byte:02X}")).collect()
}

/// The replies to one XTGETTCAP request for `names`.
fn xtgettcap_replies(grid: &mut Grid, names: &[&str]) -> Vec<String> {
    let names: Vec<_> = names.iter().map(|name| hex(name)).collect();
    let request = format!("\x1bP+q{}\x1b\\", names.join(";"));
    vte::Parser::new().advance(grid, request.as_bytes());
    std::mem::take(&mut grid.pending_messages_to_pty)
        .into_iter()
        .map(|reply| String::from_utf8(reply).unwrap())
        .collect()
}

#[test]
fn xtgettcap_answers_supported_capabilities() {
    let mut grid = create_grid_with_content("");
    for (name, value) in [
        ("Tc", None),
        ("RGB", Some("8")),
        ("Co", Some("256")),
        ("colors", Some("256")),
        ("setrgbf", Some("\x1b[38:2:%p1%d:%p2%d:%p3%dm")),
        ("setrgbb", Some("\x1b[48:2:%p1%d:%p2%d:%p3%dm")),
        ("Su", None),
        ("Smulx", Some("\x1b[4:%p1%dm")),
        (
            "Setulc",
            Some("\x1b[58:2::%p1%{65536}%/%d:%p1%{256}%/%{255}%&%d:%p1%{255}%&%dm"),
        ),
        ("smxx", Some("\x1b[9m")),
        ("rmxx", Some("\x1b[29m")),
        ("Ss", Some("\x1b[%p1%d q")),
        ("Se", Some("\x1b[0 q")),
        ("Sync", Some("\x1b[?2026%?%p1%{1}%-%tl%eh%;")),
        ("indn", Some("\x1b[%p1%dS")),
        ("Ms", Some("\x1b]52;%p1%s;%p2%s\x07")),
    ] {
        let value = value.map_or_else(String::new, |value| format!("={}", hex(value)));
        assert_eq!(
            xtgettcap_replies(&mut grid, &[name]),
            [format!("\x1bP1+r{}{value}\x1b\\", hex(name))],
            "{name}"
        );
    }
}

#[test]
fn xtgettcap_rejects_unsupported_capabilities_by_name() {
    let mut grid = create_grid_with_content("");
    for name in ["bel", "TN", "name", "Cs"] {
        assert_eq!(
            xtgettcap_replies(&mut grid, &[name]),
            [format!("\x1bP0+r{}\x1b\\", hex(name))],
            "{name}"
        );
    }
}

#[test]
fn xtgettcap_answers_each_requested_capability_in_order() {
    let mut grid = create_grid_with_content("");
    // Neovim's truecolor query, with an unknown name that must not end the list.
    let names = ["Tc", "bel", "RGB", "setrgbf", "setrgbb"];
    let replies = xtgettcap_replies(&mut grid, &names);
    assert_eq!(replies.len(), names.len());
    for (reply, name) in replies.iter().zip(names) {
        let status = if name == "bel" { 0 } else { 1 };
        assert!(
            reply.starts_with(&format!("\x1bP{status}+r{}", hex(name))),
            "{name}: {reply:?}"
        );
    }
}

#[test]
fn xtgettcap_repeats_the_name_as_requested() {
    for name in ["696e646e", "696E646E"] {
        let mut grid = create_grid_with_content("");
        vte::Parser::new().advance(&mut grid, format!("\x1bP+q{name}\x1b\\").as_bytes());
        assert_eq!(
            grid.pending_messages_to_pty,
            vec![format!("\x1bP1+r{name}=1B5B257031256453\x1b\\").into_bytes()]
        );
    }
}

#[test]
fn xtgettcap_omits_styled_underlines_when_they_are_disabled() {
    let mut grid = create_grid_with_content("");
    grid.update_render_options(false, true);
    for name in ["Su", "Smulx", "Setulc"] {
        assert_eq!(
            xtgettcap_replies(&mut grid, &[name]),
            [format!("\x1bP0+r{}\x1b\\", hex(name))],
            "{name}"
        );
    }
    assert!(xtgettcap_replies(&mut grid, &["Tc"])[0].starts_with("\x1bP1+r"));
}

#[test]
fn xtgettcap_rejects_malformed_hex() {
    let mut grid = create_grid_with_content("");
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(&mut grid, b"\x1bP+q4d7\x1b\\");
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![b"\x1bP0+r\x1b\\".to_vec()]
    );
}

#[test]
fn sixel_dcs_is_not_confused_with_xtgettcap() {
    let mut grid = new_grid_for_forwarding_test();
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(&mut grid, b"\x1bPq#0;2;0;0;0\x1b\\");
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "a sixel image must not produce an XTGETTCAP reply"
    );
}

#[test]
fn kitty_keyboard_reports_track_push_set_omitted_flags_and_reset() {
    for op in ['>', '='] {
        for reset in [
            "\x1b[>u", "\x1b[=u", "\x1b[>0u", "\x1b[=0u", "\x1b[<u", "\x1bc",
        ] {
            let mut grid = create_grid_with_content("");
            let mut parser = vte::Parser::new();
            parser.advance(&mut grid, format!("\x1b[{op}1u\x1b[?u").as_bytes());
            assert_eq!(grid.pending_messages_to_pty.pop().unwrap(), b"\x1b[?1u");
            parser.advance(&mut grid, reset.as_bytes());
            parser.advance(&mut grid, b"\x1b[?u");
            assert_eq!(
                grid.pending_messages_to_pty.pop().unwrap(),
                b"\x1b[?0u",
                "after {reset:?}"
            );
        }
    }
}

#[test]
fn disabling_the_kitty_keyboard_protocol_forgets_a_negotiation_and_re_enabling_waits_for_a_new_one()
{
    let mut grid = create_grid_with_content("");
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(&mut grid, b"\x1b[>1u");
    assert!(grid.supports_kitty_keyboard_protocol);

    grid.set_kitty_keyboard_protocol_disabled(true);
    assert!(!grid.supports_kitty_keyboard_protocol);
    vte_parser.advance(&mut grid, b"\x1b[>1u");
    assert!(
        !grid.supports_kitty_keyboard_protocol,
        "an app cannot negotiate the protocol back while it is off"
    );

    grid.set_kitty_keyboard_protocol_disabled(false);
    assert!(
        !grid.supports_kitty_keyboard_protocol,
        "turning it back on waits for the app to ask again"
    );
    vte_parser.advance(&mut grid, b"\x1b[>1u");
    assert!(grid.supports_kitty_keyboard_protocol);
}

#[test]
fn disabling_the_kitty_keyboard_protocol_forgets_the_saved_primary_screen_negotiation() {
    for re_enable_in_alternate_screen in [false, true] {
        let mut grid = create_grid_with_content("");
        let mut vte_parser = vte::Parser::new();
        vte_parser.advance(&mut grid, b"\x1b[>1u\x1b[?1049h\x1b[>1u");
        assert!(grid.supports_kitty_keyboard_protocol);

        grid.set_kitty_keyboard_protocol_disabled(true);
        assert!(!grid.supports_kitty_keyboard_protocol);
        if re_enable_in_alternate_screen {
            grid.set_kitty_keyboard_protocol_disabled(false);
        }
        vte_parser.advance(&mut grid, b"\x1b[?1049l");
        assert!(
            !grid.supports_kitty_keyboard_protocol,
            "leaving the alternate screen must not restore the forgotten negotiation"
        );
        if !re_enable_in_alternate_screen {
            vte_parser.advance(&mut grid, b"\x1b[>1u");
            assert!(!grid.supports_kitty_keyboard_protocol);
            grid.set_kitty_keyboard_protocol_disabled(false);
        }
        assert!(!grid.supports_kitty_keyboard_protocol);
        vte_parser.advance(&mut grid, b"\x1b[>1u");
        assert!(grid.supports_kitty_keyboard_protocol);
    }
}

#[test]
fn osc7501_capability_query_is_ordered_and_uses_the_request_terminator() {
    for terminator in ["\x07", "\x1b\\"] {
        let mut grid = create_grid_with_content("");
        let mut parser = vte::Parser::new();
        for byte in format!("\x1b]7501;?{terminator}\x1b[c").bytes() {
            parser.advance(&mut grid, &[byte]);
        }
        assert_eq!(
            grid.pending_messages_to_pty[0],
            yinz_host_protocol::program_status::query_reply(terminator == "\x07")
        );
        assert_eq!(grid.pending_messages_to_pty.len(), 2);
        parser.advance(&mut grid, b"\x1b]7501;?:states=idle\x07");
        assert_eq!(
            grid.pending_messages_to_pty.len(),
            2,
            "replies never cause replies"
        );
    }
}

#[test]
fn osc633_properties_preserve_status_and_prompt_retires_it() {
    let mut grid = create_grid_with_content("");
    let mut parser = vte::Parser::new();
    parser.advance(
        &mut grid,
        b"\x1b]7501;state=done\x07\x1b]7501;state=blocked:id=worker\x07",
    );
    parser.advance(&mut grid, b"\x1b]633;P;Cwd=/work\x07");
    assert_eq!(grid.program_status.len(), 2);
    assert_eq!(grid.applicable_program_status.len(), 2);

    parser.advance(&mut grid, b"\x1b]633;A\x07");
    assert_eq!(grid.program_status.len(), 1);
    assert!(grid.program_status.root().is_some());
    assert!(grid.program_status.get("worker").is_none());
    assert!(grid.applicable_program_status.is_empty());
}

#[test]
fn osc7501_lifetime_and_screen_switching() {
    let mut grid = create_grid_with_content("");
    let mut parser = vte::Parser::new();
    parser.advance(
        &mut grid,
        b"\x1b]7501;state=done\x07\x1b]7501;state=blocked:id=worker\x07",
    );
    parser.advance(&mut grid, b"\x1b[?1049h\x1b[?1049l\x1b[!p");
    assert_eq!(grid.program_status.len(), 2);
    parser.advance(&mut grid, b"\x1b]133;A\x07");
    assert_eq!(grid.program_status.len(), 1);
    assert!(grid.applicable_program_status.is_empty());
    parser.advance(&mut grid, b"\x1b]7501;state=working:id=new\x07");
    assert!(
        grid.applicable_program_status.root().is_none(),
        "new reports do not reactivate historical results"
    );
    parser.advance(&mut grid, b"\x1bc");
    assert!(grid.program_status.is_empty());
}

#[test]
fn osc7501_revision_tracks_parsed_changes_without_reading_history() {
    let mut grid = create_grid_with_content("");
    let mut parser = vte::Parser::new();
    let initial = grid.program_status_revision();
    for bytes in [
        b"ordinary output".as_slice(),
        b"\x1b]7501;?\x07",
        b"\x1b]7501;state=invalid\x07",
        b"\x1b]7501;state=clear\x07",
        b"\x1b]133;A\x07",
        b"\x1bc",
    ] {
        parser.advance(&mut grid, bytes);
        assert_eq!(grid.program_status_revision(), initial);
    }
    // Fill the retained history with maximum-size messages.
    let message = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        "a".repeat(yinz_host_protocol::program_status::MAX_MSG_DECODED_BYTES),
    );
    for id in 0..yinz_host_protocol::program_status::MAX_RECORDS {
        parser.advance(
            &mut grid,
            format!("\x1b]7501;state=done:id=r{id}:msg={message}\x07").as_bytes(),
        );
    }
    let populated = grid.program_status_revision();
    parser.advance(&mut grid, b"ordinary output");
    assert_eq!(grid.program_status_revision(), populated);
    parser.advance(&mut grid, b"\x1b]7501;state=blocked:id=worker");
    assert_eq!(grid.program_status_revision(), populated);
    parser.advance(&mut grid, b"\x07");
    assert_ne!(grid.program_status_revision(), populated);
    let set = grid.program_status_revision();
    parser.advance(&mut grid, b"\x1b]7501;state=blocked:id=worker\x07");
    assert_ne!(grid.program_status_revision(), set);
    let repeated = grid.program_status_revision();
    parser.advance(&mut grid, b"\x1b]633;A\x07");
    assert_ne!(grid.program_status_revision(), repeated);
    assert!(grid.applicable_program_status.is_empty());
    assert!(!grid.program_status.is_empty());
    let retired = grid.program_status_revision();
    parser.advance(&mut grid, b"ordinary output\x1b]133;A\x07");
    assert_eq!(grid.program_status_revision(), retired);
    parser.advance(&mut grid, b"\x1b]7501;state=clear:id=r1\x07");
    assert_ne!(grid.program_status_revision(), retired);
    let cleared = grid.program_status_revision();
    parser.advance(&mut grid, b"\x1bc");
    assert_ne!(grid.program_status_revision(), cleared);
    assert!(grid.program_status.is_empty());
}

#[test]
fn density_cell_handle_moves_images_on_both_screens_and_ignores_the_shared_cell() {
    let shared = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 10,
        height: 20,
    })));
    let own = Rc::new(RefCell::new(Some(SizeInPixels {
        width: 5,
        height: 10,
    })));
    let (mut grid, _) = new_kitty_grid(10, 20);
    grid.set_character_cell_size(shared.clone());
    let mut parser = vte::Parser::new();
    let mut interceptor = KittyApcInterceptor::new();
    let place = [
        b"\x1b[3;5H\x1bPq~\x1b\\\x1b[3;5H".to_vec(),
        kitty_apc("a=T,f=24,s=2,v=2,i=1,C=1", &rgb_raster(2, 2)),
    ]
    .concat();
    feed_kitty_bytes(&mut grid, &mut parser, &mut interceptor, &place);
    feed_kitty_bytes(&mut grid, &mut parser, &mut interceptor, b"\x1b[?1049h");
    feed_kitty_bytes(&mut grid, &mut parser, &mut interceptor, &place);

    fn origins(
        sixel: &crate::panes::sixel::SixelGrid,
        kitty: &crate::panes::kitty_graphics::KittyGrid,
    ) -> [(usize, isize); 2] {
        let (_, image) = sixel.image_coordinates().next().unwrap();
        let placed = kitty.iter_placements().next().unwrap().display_rect;
        [(image.x, image.y), (placed.x, placed.y)]
    }
    let both = |grid: &Grid| {
        let saved = grid.alternate_screen_state.as_ref().unwrap();
        [
            origins(&grid.sixel_grid, &grid.kitty.grid),
            origins(&saved.sixel_grid, &saved.kitty_grid),
        ]
    };
    assert_eq!(both(&grid), [[(40, 40); 2]; 2]);
    grid.set_character_cell_size(own);
    assert_eq!(both(&grid), [[(20, 20); 2]; 2]);
    *shared.borrow_mut() = Some(SizeInPixels {
        width: 30,
        height: 30,
    });
    grid.character_cell_size_possibly_changed();
    assert_eq!(both(&grid), [[(20, 20); 2]; 2]);
    // Leaving the alternate screen keeps the primary images on their cells.
    feed_kitty_bytes(&mut grid, &mut parser, &mut interceptor, b"\x1b[?1049l");
    assert_eq!(origins(&grid.sixel_grid, &grid.kitty.grid), [(20, 20); 2]);
    grid.set_character_cell_size(shared);
    assert_eq!(origins(&grid.sixel_grid, &grid.kitty.grid), [(120, 60); 2]);
}
