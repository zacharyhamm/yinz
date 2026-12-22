use super::*;

#[test]
fn snapshot_is_bounded_and_recomputes_hit_regions() {
    let mode = ModeInfo {
        keybinds: vec![(
            InputMode::Normal,
            vec![
                ("Ctrl 界".parse().unwrap(), vec![new_pane(None)]),
                ("Alt f".parse().unwrap(), vec![Action::ToggleFloatingPanes]),
            ],
        )],
        ..ModeInfo::default()
    };
    let snapshot = StatusSnapshot {
        mode_info: &mode,
        tabs: &[],
        classic: false,
        hint_revealed: true,
        tip_name: "quicknav",
        counts: AgentCounts::default(),
        time: "00:00",
        date: "Mon",
        usage: None,
        usage_stale: false,
        copied: None,
        clipboard_failure: false,
        new_pane_hovered: false,
        floating_hovered: false,
    };
    let frame = render(&snapshot, 1, 80);
    assert_eq!(frame, render(&snapshot, 1, 80));
    let new_pane = frame.new_pane.unwrap();
    let floating = frame.floating.unwrap();
    assert!(new_pane.start < new_pane.end && new_pane.end <= floating.start);
    assert!(floating.start < floating.end && floating.end <= 80);
    for (rows, cols) in [(0, 80), (1, 0)] {
        assert_eq!(render(&snapshot, rows, cols), StatusFrame::default());
    }
    for (rows, cols) in [(1, 1), (1, 15), (2, 80), (7, 80)] {
        let small = render(&snapshot, rows, cols);
        assert_eq!(small.rows.len(), rows.min(2));
        assert_eq!((small.new_pane, small.floating), (None, None));
    }
    for status in [
        StatusSnapshot {
            hint_revealed: false,
            ..snapshot
        },
        StatusSnapshot {
            classic: true,
            ..snapshot
        },
        StatusSnapshot {
            copied: Some(CopyDestination::System),
            ..snapshot
        },
        StatusSnapshot {
            clipboard_failure: true,
            ..snapshot
        },
    ] {
        let replaced = render(&status, 1, 80);
        assert_eq!((replaced.new_pane, replaced.floating), (None, None));
    }
    let nested_mode = ModeInfo {
        session_ascended: Some(true),
        nested_descend_keys: vec![KeyWithModifier::new(BareKey::Char('\r'))],
        ..mode.clone()
    };
    let nested = render(
        &StatusSnapshot {
            mode_info: &nested_mode,
            ..snapshot
        },
        1,
        80,
    );
    assert_eq!((nested.new_pane, nested.floating), (None, None));
    assert!(sanitize(&nested.rows[0]).starts_with(" Descend: <�>"));
    assert!(!nested.rows[0].contains('\r'));

    let text = "a\u{301}👩‍💻界";
    assert_eq!(prefix(text, 4), "a\u{301}");
    assert_eq!(prefix(text, 5), "a\u{301}👩‍💻");
    assert_eq!(prefix(text, 6), "a\u{301}👩‍💻");
    assert_eq!(prefix(text, 7), text);
}

#[test]
fn clipped_lines_keep_styles_and_whole_characters_within_both_widths() {
    let color = Some(PaletteColor::EightBit(4));
    let joined = "👩\u{200d}💻";
    let mut line = Line::encoded("ab".into(), 2, 2);
    line.add(paint("界e\u{301}m", color, None, "1"));
    line.add(paint(joined, None, color, ""));
    // The text of a joined emoji is two columns wide, but the terminal fills four.
    let rest = "\x1b[0m\x1b[48;5;4m";
    for (cols, text, filled) in [
        (0, "\x1b[1;38;5;4m\x1b[0m\x1b[48;5;4m\x1b[0m".to_owned(), 0),
        (3, format!("ab\x1b[1;38;5;4m{rest}\x1b[0m"), 2),
        (5, format!("ab\x1b[1;38;5;4m界e\u{301}{rest}\x1b[0m"), 5),
        (9, format!("ab\x1b[1;38;5;4m界e\u{301}m{rest}\x1b[0m"), 6),
        (10, line.ansi.clone(), 10),
    ] {
        let clipped = line.clone().clip(cols);
        assert_eq!((clipped.ansi, clipped.cols), (text, filled), "{cols}");
    }
    // This emoji fills one column, but its text is two wide.
    let heart = paint("❤\u{fe0f}", None, None, "");
    let heart = Line::encoded(heart.ansi, 2, heart.cols);
    assert_eq!(heart.clone().clip(1).ansi, "");
    assert_eq!(heart.clone().clip(2).ansi, heart.ansi);
}

#[test]
fn mode_tiles_are_buttons_and_the_current_mode_looks_pressed() {
    let bind = |key: &str, mode| {
        (
            key.parse().unwrap(),
            vec![Action::SwitchToMode { input_mode: mode }],
        )
    };
    for arrows in [false, true] {
        let mut mode = ModeInfo {
            mode: InputMode::Pane,
            keybinds: vec![(
                InputMode::Pane,
                vec![
                    bind("Ctrl p", InputMode::Normal),
                    bind("Ctrl t", InputMode::Tab),
                ],
            )],
            ..ModeInfo::default()
        };
        mode.capabilities.arrow_fonts = !arrows;
        let snapshot = StatusSnapshot {
            mode_info: &mode,
            tabs: &[],
            classic: true,
            hint_revealed: false,
            tip_name: "quicknav",
            counts: AgentCounts::default(),
            time: "00:00",
            date: "Mon",
            usage: None,
            usage_stale: false,
            copied: None,
            clipboard_failure: false,
            new_pane_hovered: false,
            floating_hovered: false,
        };
        for cols in [200, 40, 9] {
            let row = &render(&snapshot, 2, cols).rows[0];
            let started = |mark: &str| row.matches(mark).count();
            assert_eq!(
                started("\x1b[=1;0m") + started("\x1b[=2;0m"),
                started("\x1b[=0m"),
                "{row:?}"
            );
        }
        let row = &render(&snapshot, 2, 200).rows[0];
        assert_eq!(row.matches("\x1b[=2;0m").count(), 1, "{row:?}");
        assert!(row.contains("\x1b[=1;0m"), "{row:?}");
    }
}
