use super::*;

fn status(mode: &ModeInfo) -> StatusSnapshot<'_> {
    StatusSnapshot {
        mode_info: mode,
        tabs: &[],
        segments: &[],
        classic: false,
        hint_revealed: true,
        tip_name: "quicknav",
        counts: AgentCounts::default(),
        time: "00:00",
        date: "Mon",
        session_usage: None,
        usage: None,
        usage_stale: false,
        copied: None,
        clipboard_failure: false,
        new_pane_hovered: false,
        floating_hovered: false,
    }
}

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
    let snapshot = status(&mode);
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
fn floating_status_follows_only_the_active_tab_and_keeps_the_lock_notice() {
    for mode in [InputMode::Normal, InputMode::Locked] {
        let info = ModeInfo {
            mode,
            ..Default::default()
        };
        for visible in [true, false] {
            let tabs = [
                TabInfo {
                    are_floating_panes_visible: !visible,
                    ..Default::default()
                },
                TabInfo {
                    active: true,
                    are_floating_panes_visible: visible,
                    ..Default::default()
                },
            ];
            let snapshot = StatusSnapshot {
                tabs: &tabs,
                classic: true,
                ..status(&info)
            };
            let message = sanitize(&render(&snapshot, 2, 120).rows[1]);
            assert_eq!(
                message.contains("FLOATING PANES VISIBLE"),
                visible,
                "{message}"
            );
            assert_eq!(
                message.contains("INTERFACE LOCKED"),
                mode == InputMode::Locked,
                "{message}"
            );
            if visible {
                assert_eq!(
                    message.contains("to hide"),
                    mode == InputMode::Normal,
                    "{message}"
                );
            }
        }
    }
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
fn status_rows_fill_the_remaining_columns_with_the_theme_background() {
    for (color, sgr) in [
        (PaletteColor::Rgb((11, 22, 33)), "48;2;11;22;33"),
        (PaletteColor::EightBit(101), "48;5;101"),
    ] {
        let mut mode = ModeInfo::default();
        mode.style.colors.text_unselected.background = color;
        for rows in [1, 2] {
            let frame = render(&status(&mode), rows, 80);
            assert!(frame.rows[0].ends_with(&format!("\x1b[{sgr}m\x1b[0K")));
        }
    }
}

#[test]
fn classic_shortcuts_leave_the_hint_background_to_the_terminal() {
    let mode = ModeInfo {
        mode: InputMode::Pane,
        keybinds: vec![(
            InputMode::Pane,
            vec![("n".parse().unwrap(), vec![new_pane(None)])],
        )],
        ..ModeInfo::default()
    };
    let tabs = [TabInfo {
        active: true,
        ..TabInfo::default()
    }];
    let frame = render(
        &StatusSnapshot {
            tabs: &tabs,
            ..status(&mode)
        },
        2,
        100,
    );
    let hints = &frame.rows[1];
    let colors = mode.style.colors.text_unselected;
    for part in [
        paint_ansi("<", Some(colors.base), None, ""),
        paint_ansi("n", Some(colors.emphasis_2), None, "1"),
        paint_ansi(">", Some(colors.base), None, ""),
    ] {
        assert!(hints.contains(&part), "missing {part:?} in {hints:?}");
    }
}

#[test]
fn disabled_mode_tiles_keep_their_label_dim_and_italic() {
    let mode = ModeInfo::default();
    let bar = Bar {
        mode: &mode,
        tab: None,
        arrow: "",
        dimmed: false,
    };
    let tile = bar.classic_tile(TileStyle::Disabled, false, "PANE", None);
    let colors = mode.style.colors.ribbon_unselected;
    let label = paint_ansi(" PANE ", Some(colors.base), Some(colors.background), "2;3");
    assert!(tile.ansi.contains(&label), "{:?}", tile.ansi);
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
                    bind("Ctrl y", InputMode::Normal),
                    bind("Ctrl z", InputMode::Tab),
                    bind("Esc", InputMode::Normal),
                ],
            )],
            ..ModeInfo::default()
        };
        mode.capabilities.arrow_fonts = !arrows;
        let snapshot = StatusSnapshot {
            classic: true,
            hint_revealed: false,
            ..status(&mode)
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
        // Generic exit keys and modes without a key do not break the common prefix.
        assert_eq!(row.matches("Ctrl +").count(), 1, "{row:?}");
        assert_eq!(row.matches("\x1b[=2;0m").count(), 1, "{row:?}");
        assert!(row.contains("\x1b[=1;0m"), "{row:?}");
        for key in ["y", "z"] {
            assert!(row.contains(key), "{key}: {row:?}");
        }

        // Locked mode has only an unlock chord. The other actions, including
        // Session, must all be drawn disabled even though they have no key.
        let locked = ModeInfo {
            mode: InputMode::Locked,
            keybinds: vec![(InputMode::Locked, vec![bind("Ctrl g", InputMode::Normal)])],
            ..mode.clone()
        };
        let locked_snapshot = StatusSnapshot {
            mode_info: &locked,
            ..snapshot
        };
        let row = &render(&locked_snapshot, 2, 200).rows[0];
        for target in MODE_TILES
            .into_iter()
            .filter(|&target| target != Some(InputMode::Locked))
        {
            let (label, _) = tile_label(target);
            assert!(row.contains(&format!("{label} ")), "{label}: {row:?}");
        }
    }
}

#[test]
fn session_fields_round_and_fit_both_widths() {
    assert_eq!(compact_tokens(0), "0 tok");
    assert_eq!(compact_tokens(999_950), "1.0M tok");
    assert_eq!(compact_tokens(u64::MAX), "18.4E tok");
    let mut cost = SessionCost {
        micros: 0,
        currency: "EUR".into(),
        estimated: false,
    };
    assert_eq!(compact_cost(&cost), "0.00 EUR");
    cost.estimated = true;
    cost.micros = 1;
    assert_eq!(compact_cost(&cost), "~<0.01 EUR");
    cost.micros = 1_235_000;
    let session = SessionUsage {
        total_tokens: 12_550,
        input_tokens: Some(12_000),
        output_tokens: Some(550),
        cached_input_tokens: Some(500),
        reasoning_tokens: Some(50),
        cost: Some(cost),
    };
    let mode = ModeInfo::default();
    let bar = Bar {
        mode: &mode,
        tab: None,
        arrow: "",
        dimmed: false,
    };
    let mut state = status(&mode);
    state.session_usage = Some(&session);
    state.usage = Some(WeeklyUsage::Percent(72));
    for expected in [
        "◔ 72% 12.6k tok ~1.24 EUR   00:00",
        "◔ 72% 12.6k tok   00:00",
        "◔ 72%   00:00",
    ] {
        let width = grid_width(expected);
        for (legacy, cols) in [(width, 100), (100, width)] {
            assert_eq!(sanitize(&bar.status(&state, legacy, cols).ansi), expected);
        }
    }
}
