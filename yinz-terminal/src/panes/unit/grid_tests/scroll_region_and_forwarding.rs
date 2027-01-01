use super::*;
use crate::panes::terminal_character::NamedColor;

#[test]
fn unknown_sgr_codes_leave_later_styles_and_color_arguments_intact() {
    for (params, bold) in [("53;31", false), ("53;1;31", true)] {
        let grid = create_grid_with_content(&format!("\x1b[{params}mA"));
        let style = styled_cells_of(&grid, 'A')[0];
        assert_eq!(
            style.foreground,
            Some(AnsiCode::NamedColor(NamedColor::Red))
        );
        assert_eq!(style.bold == Some(AnsiCode::On), bold);
    }

    let grid = create_grid_with_content("\x1b[53;38;2;1;2;3;53;48;5;31;58;5;4;9mA");
    let style = styled_cells_of(&grid, 'A')[0];
    assert_eq!(style.foreground, Some(AnsiCode::RgbCode((1, 2, 3))));
    assert_eq!(style.background, Some(AnsiCode::ColorIndex(31)));
    assert_eq!(style.underline_color, Some(AnsiCode::ColorIndex(4)));
    assert_eq!(style.strike, Some(AnsiCode::On));
    assert_ne!(style.bold, Some(AnsiCode::On));
}

#[test]
fn resetting_intensity_preserves_the_active_underline() {
    use crate::panes::terminal_character::{AnsiCode, DEFAULT_STYLES};

    for reset in [
        DEFAULT_STYLES.bold(Some(AnsiCode::Reset)),
        DEFAULT_STYLES.dim(Some(AnsiCode::Reset)),
    ] {
        let output = format!("\x1b[1;2;4mA{reset}B");
        let grid = create_grid_with_size_and_raw(2, 8, output.as_bytes());
        let before = styled_cells_of(&grid, 'A')[0];
        let after = styled_cells_of(&grid, 'B')[0];
        assert_eq!(before.underline, Some(AnsiCode::Underline(None)));
        assert_eq!(after.underline, before.underline);
        assert_ne!(after.bold, Some(AnsiCode::On));
        assert_ne!(after.dim, Some(AnsiCode::On));
    }
}

#[test]
fn private_mode_save_and_restore_leave_cursor_and_scroll_region_alone() {
    let mut grid = create_grid_with_size_and_raw(10, 20, b"\x1b[3;8r\x1b[5;3H\x1b[s\x1b[8;20H");
    for sequence in ["?1049s", "?1001s", "?1049r", "?1;7r"] {
        feed_bytes(&mut grid, format!("\x1b[{sequence}").as_bytes());
        assert_eq!(grid.scroll_region, (2, 7), "{sequence}");
        assert_eq!((grid.cursor.x, grid.cursor.y), (19, 7), "{sequence}");
    }
    feed_bytes(&mut grid, b"\x1b[u");
    assert_eq!((grid.cursor.x, grid.cursor.y), (2, 4));
}

#[test]
fn omitted_scroll_region_end_is_the_last_visible_row() {
    for margins in ["2;", "2;0", "2;4"] {
        let mut grid = create_grid_with_size_and_raw(4, 10, b"fixed");
        feed_bytes(&mut grid, format!("\x1b[{margins}r\x1b[2;1H").as_bytes());
        feed_bytes(&mut grid, b"one\r\ntwo\r\nthree\r\nfour");
        assert_eq!(grid.scroll_region, (1, 3));
        assert_eq!(viewport_texts(&grid), ["fixed", "two", "three", "four"]);
    }
}

#[test]
fn cursor_up_inside_a_wrapped_paste_moves_by_display_rows() {
    let mut grid = create_grid_with_size_and_raw(4, 4, b"abcdefghij");
    feed_bytes(&mut grid, b"\x1b[AX");
    assert_eq!(viewport_texts(&grid), ["abcd", "efXh", "ij"]);
    feed_bytes(&mut grid, b"\x1b[AY");
    assert_eq!(viewport_texts(&grid), ["abcY", "efXh", "ij"]);
}

#[test]
fn reverse_index_materializes_a_sparse_scroll_margin_after_cursor_restore() {
    let mut grid =
        create_grid_with_size_and_raw(6, 8, b"primary\x1b[3;5r\x1b[3;1H\x1b7\x1b[?1049hother\x1b8");
    assert_eq!(grid.viewport.len(), 1);
    feed_bytes(&mut grid, b"\x1bMX");
    assert_eq!((grid.cursor.x, grid.cursor.y), (1, 2));
    assert_eq!(viewport_texts(&grid)[..3], ["other", "", "X"]);
    feed_bytes(&mut grid, b"\x1b[?1049l");
    assert_eq!(viewport_texts(&grid)[0], "primary");
}

#[test]
fn scroll_edits_keep_new_rows_separate_when_the_screen_widens() {
    for (movement, row, expected) in [
        ("\x1bM", 1, ["one", "", "two", "three", "five"]),
        ("\x1b[L", 1, ["one", "", "two", "three", "five"]),
        ("\x1b[M", 3, ["one", "three", "four", "", "five"]),
    ] {
        let mut grid = create_grid_with_size_and_raw(
            5,
            8,
            b"one\r\ntwo\r\nthree\r\nfour\r\nfive\x1b[2;4r\x1b[2;1H",
        );
        feed_bytes(&mut grid, movement.as_bytes());
        assert_eq!(viewport_texts(&grid), expected, "{movement:?}");
        assert!(grid.viewport[row].is_canonical, "{movement:?}");
        grid.change_size(5, 16);
        assert_eq!(viewport_texts(&grid), expected, "{movement:?}");
        assert!(grid.lines_above.is_empty());
    }
}

#[test]
fn right_margin_reports_and_explicit_cursor_motion_stay_in_bounds() {
    for movement in [
        "\x1b[999C",
        "\x1b[4a",
        "abcd\x1b[C",
        "\x1b[1;999H",
        "\x1b[1;999f",
    ] {
        let mut grid = create_grid_with_size_and_raw(3, 4, movement.as_bytes());
        assert_eq!(grid.cursor.x, 3, "{movement:?}");
        feed_bytes(&mut grid, b"\x1b[6nX");
        assert_eq!(grid.pending_messages_to_pty, [b"\x1b[1;4R".to_vec()]);
        assert_eq!(grid.get_character_at(3, 0).unwrap().character, 'X');
    }
    for movement in ["\x1b[B", "\x1b[e", "\x1b[2d", "\n", "\x1bD"] {
        let mut grid = create_grid_with_size_and_raw(3, 4, b"abcd");
        feed_bytes(&mut grid, format!("{movement}X").as_bytes());
        assert_eq!(grid.cursor.y, 1, "{movement:?}");
        assert_eq!(grid.get_character_at(3, 1).unwrap().character, 'X');
    }
    for movement in ["\x1b[A", "\x1bM"] {
        let mut grid = create_grid_with_size_and_raw(3, 4, b"\x1b[2;1Habcd");
        feed_bytes(&mut grid, format!("{movement}X").as_bytes());
        assert_eq!(grid.get_character_at(3, 0).unwrap().character, 'X');

        // A query alone leaves the pending wrap intact.
        feed_bytes(&mut grid, b"\x1b[6nY");
        assert_eq!(grid.pending_messages_to_pty, [b"\x1b[1;4R".to_vec()]);
        assert_eq!(grid.get_character_at(0, 1).unwrap().character, 'Y');
    }
}

#[test]
fn next_and_previous_line_start_at_column_one_without_scrolling() {
    // A progress display often redraws from the edge of a scroll region.
    // CNL and CPL can move the cursor but must leave all rows in place.
    for (movement, row) in [("E", 3), ("F", 1), ("999E", 3), ("999F", 1)] {
        let mut grid = create_grid_with_size_and_raw(
            5,
            4,
            b"one\r\ntwo\r\nold\r\nnew\r\nend\x1b[2;4r\x1b[3;1Hold!",
        );
        feed_bytes(&mut grid, format!("\x1b[{movement}").as_bytes());
        assert_eq!((grid.cursor.x, grid.cursor.y), (0, row), "{movement}");
        assert_eq!(viewport_texts(&grid), ["one", "two", "old!", "new", "end"]);
        assert!(grid.lines_above.is_empty());
    }
}

#[test]
fn cursor_style_requests_distinguish_the_host_default_from_a_block() {
    let mut grid = create_grid_with_size_and_raw(2, 4, b"");
    assert_eq!(grid.cursor_shape().get_csi_str(), "\x1b[0 q");
    for shape in [2, 6, 0, 1, 3, 4, 5] {
        let sequence = format!("\x1b[{shape} q");
        feed_bytes(&mut grid, sequence.as_bytes());
        assert_eq!(grid.cursor_shape().get_csi_str(), sequence);
    }
    feed_bytes(&mut grid, b"\x1b[ q");
    assert_eq!(grid.cursor_shape().get_csi_str(), "\x1b[0 q");
}

#[test]
fn switching_color_encodings_preserves_other_attributes_until_reset() {
    use crate::panes::terminal_character::AnsiCode;

    let grid = create_grid_with_size_and_raw(
        2,
        8,
        b"\x1b[1;94;103mA\x1b[38;2;12;34;56;48;5;202mB\x1b[0mC",
    );
    let bright = styled_cells_of(&grid, 'A')[0];
    assert_eq!(
        bright.foreground,
        Some(AnsiCode::NamedColor(NamedColor::BrightBlue))
    );
    assert_eq!(
        bright.background,
        Some(AnsiCode::NamedColor(NamedColor::BrightYellow))
    );
    let mixed = styled_cells_of(&grid, 'B')[0];
    assert_eq!(mixed.foreground, Some(AnsiCode::RgbCode((12, 34, 56))));
    assert_eq!(mixed.background, Some(AnsiCode::ColorIndex(202)));
    assert_eq!(mixed.bold, Some(AnsiCode::On));
    let reset = styled_cells_of(&grid, 'C')[0];
    for attribute in [reset.foreground, reset.background, reset.bold] {
        assert!(matches!(attribute, None | Some(AnsiCode::Reset)));
    }
}

#[test]
fn styled_underline_diffs_survive_mid_line_changes_and_reset() {
    use crate::panes::terminal_character::{AnsiCode, AnsiStyledUnderline, RESET_STYLES};

    let curl = AnsiCode::Underline(Some(AnsiStyledUnderline::Undercurl));
    let indexed = RESET_STYLES
        .underline(Some(curl))
        .underline_color(Some(AnsiCode::ColorIndex(123)));
    let rgb = indexed.underline_color(Some(AnsiCode::RgbCode((10, 20, 30))));
    // The host controls underline support. An incoming cell must not turn
    // off the capability while updating the running style.
    let mut active = RESET_STYLES.enable_styled_underlines(true);
    let mut wire = String::new();
    for (letter, style, color) in [
        ('A', indexed, "\x1b[58:5:123m"),
        ('B', rgb, "\x1b[58:2::10:20:30m"),
        ('C', RESET_STYLES, "\x1b[m"),
    ] {
        let diff = active.update_and_return_diff(&style, None).unwrap();
        assert_eq!(diff.underline_color, style.underline_color, "{letter}");
        let encoded = diff.to_string();
        assert!(encoded.contains(color), "{letter} {encoded:?}");
        assert!(active.update_and_return_diff(&style, None).is_none());
        wire.push_str(&encoded);
        wire.push(letter);
    }
    let grid = create_grid_with_size_and_raw(2, 8, wire.as_bytes());
    for (letter, expected) in [('A', indexed), ('B', rgb), ('C', RESET_STYLES)] {
        let style = styled_cells_of(&grid, letter)[0];
        assert_eq!(style.underline, expected.underline, "{letter}");
        assert_eq!(style.underline_color, expected.underline_color, "{letter}");
    }
}

#[test]
fn changing_height_replaces_old_scroll_margins_on_both_screens() {
    for screen in ["", "\x1b[?1049h"] {
        let mut grid = create_grid_with_size_and_raw(6, 8, screen.as_bytes());
        for (height, margins) in [(3, "5;6"), (7, "1;2")] {
            feed_bytes(&mut grid, format!("\x1b[{margins}r").as_bytes());
            grid.change_size(height, 8);
            assert_eq!(grid.scroll_region, (0, height - 1));
            feed_bytes(&mut grid, b"\x1b[H1\r\n2\r\n3");
            assert_eq!(viewport_texts(&grid)[..3], ["1", "2", "3"]);
            if height == 3 {
                feed_bytes(&mut grid, b"\r\n4");
                assert_eq!(viewport_texts(&grid)[..3], ["2", "3", "4"]);
            }
        }
    }
}

#[test]
fn trimming_erased_padding_on_resize_keeps_text_after_wide_characters() {
    for text in ["界ab", "x界界y", "你我他"] {
        let mut grid =
            create_grid_with_size_and_raw(4, 12, format!("{text}\x1b[K\r\nnext").as_bytes());
        for width in [7, 4, 12] {
            grid.change_size(4, width);
            assert_eq!(grid.dump_screen(false), format!("{text}\nnext"), "{width}");
        }
    }
}

#[test]
fn narrowing_and_widening_keep_blank_rows_between_wide_lines() {
    let mut grid = create_grid_with_size_and_raw(8, 10, "a界b\r\n\r\nc界d".as_bytes());
    for width in [3, 5, 10] {
        grid.change_size(8, width);
        assert_eq!(grid.dump_screen(false), "a界b\n\nc界d", "{width}");
    }
}

#[test]
fn right_margin_tabs_use_the_visible_column_during_a_pending_wrap() {
    let mut grid = create_grid_with_size_and_raw(3, 9, b"123456789\x1b[ZX");
    assert_eq!(viewport_texts(&grid), ["X23456789"]);
    feed_bytes(&mut grid, b"\r123456789\x1b[g");
    assert_eq!(grid.horizontal_tabstops.iter().next(), None);
    feed_bytes(&mut grid, b"\r123456789\x1bH");
    assert!(grid.horizontal_tabstops.iter().eq([8]));
}

#[test]
fn tab_stops_reset_on_width_change_and_terminal_reset() {
    let mut grid = create_grid_with_size_and_raw(3, 16, b"\x1b[3g\x1b[4G\x1bH\r");
    grid.change_size(4, 16);
    assert!(grid.horizontal_tabstops.iter().eq([3]));
    // Terminal panes resize with this, which wraps the text again.
    grid.force_change_size(5, 16);
    assert!(grid.horizontal_tabstops.iter().eq([3]));
    grid.change_size(4, 24);
    assert!(grid.horizontal_tabstops.iter().eq([8, 16, 24]));
    feed_bytes(&mut grid, b"\x1b[3g\x1bc\t");
    assert_eq!(grid.cursor.x, 8);
}

/// A pane that only moves is laid out again at the size it has, and its program is not told.
#[test]
fn a_layout_at_the_same_size_keeps_margins_and_tab_stops_on_both_screens() {
    for screen in ["", "\x1b[?1049h"] {
        let mut grid = create_grid_with_size_and_raw(4, 16, screen.as_bytes());
        feed_bytes(
            &mut grid,
            b"\x1b[3g\x1b[4G\x1bH\x1b[4;1Hstatus\x1b[1;3r\x1b[H1\r\n2\r\n3",
        );
        grid.force_change_size(4, 16);
        feed_bytes(&mut grid, b"\r\n4");
        assert_eq!(
            viewport_texts(&grid),
            ["2", "3", "4", "status"],
            "{screen:?}"
        );
        assert!(grid.horizontal_tabstops.iter().eq([3]), "{screen:?}");
    }
}

#[test]
fn widening_the_alternate_screen_gives_only_the_new_columns_default_tab_stops() {
    let mut grid = create_grid_with_size_and_raw(4, 20, b"\x1b[?1049h");
    grid.force_change_size(4, 40);
    for expected in [8, 16, 24, 32, 39] {
        feed_bytes(&mut grid, b"\t");
        assert_eq!(grid.cursor.x, expected);
    }

    // The program moved its stops. Column 16 is new, and 8 is not.
    let mut grid = create_grid_with_size_and_raw(4, 16, b"\x1b[3g\x1b[6G\x1bH\x1b[?1049h");
    feed_bytes(&mut grid, b"\x1b[3g\x1b[4G\x1bH");
    grid.force_change_size(4, 24);
    assert!(grid.horizontal_tabstops.iter().eq([3, 16, 24]));
    // A stop cleared there stays cleared when the pane is narrow for a while.
    feed_bytes(&mut grid, b"\x1b[17G\x1b[g");
    grid.force_change_size(4, 10);
    grid.force_change_size(4, 24);
    assert!(grid.horizontal_tabstops.iter().eq([3, 24]));
    // Back at the first width, as after a zoom, the shell still has its own stops.
    grid.force_change_size(4, 16);
    feed_bytes(&mut grid, b"\x1b[?1049l\r\t");
    assert_eq!(grid.cursor.x, 5);
    feed_bytes(&mut grid, b"\t");
    assert_eq!(grid.cursor.x, 15);
}

#[test]
fn leaving_the_alternate_screen_drops_its_margins_and_keeps_tab_stops() {
    let mut grid = create_grid_with_size_and_raw(4, 16, b"\x1b[3g\x1b[4G\x1bH");
    feed_bytes(&mut grid, b"\x1b[?1049h\x1b[2;3r\x1b[?1049l");
    assert_eq!(grid.scroll_region, (0, 3));
    assert!(grid.horizontal_tabstops.iter().eq([3]));
    // The columns that the pane gained meanwhile have stops as well.
    feed_bytes(&mut grid, b"\x1b[?1049h");
    grid.force_change_size(4, 24);
    feed_bytes(&mut grid, b"\x1b[?1049l");
    assert!(grid.horizontal_tabstops.iter().eq([8, 16, 24]));
}

#[test]
fn disabled_autowrap_overwrites_the_last_cell_and_keeps_combining_marks() {
    for (width, expected) in [(4, "abcf"), (1, "f")] {
        let mut grid = create_grid_with_size_and_raw(3, width, b"\x1b[?7labcdef");
        assert_eq!(viewport_texts(&grid), [expected]);
        feed_bytes(&mut grid, "\u{0301}".as_bytes());
        assert_eq!(grid.dump_screen(false), format!("{expected}\u{0301}"));
        feed_bytes(&mut grid, b"\r\x1b[?7habcde");
        assert!(!grid.lines_above.is_empty() || grid.viewport.len() > 1);
    }
    let grid = create_grid_with_size_and_raw(3, 4, "\x1b[?7lab界Z".as_bytes());
    assert_eq!(viewport_texts(&grid), ["ab Z"]);
}

#[test]
fn cursor_position_reports_are_absolute_with_origin_mode_off() {
    let grid = create_grid_with_size_and_raw(12, 8, b"\x1b[5;10r\x1b[6n\x1b[6;3H\x1b[6n");

    assert_eq!(
        grid.pending_messages_to_pty,
        [b"\x1b[1;1R".to_vec(), b"\x1b[6;3R".to_vec()]
    );
}

#[test]
fn cursor_position_reports_are_relative_with_origin_mode_on() {
    let grid =
        create_grid_with_size_and_raw(12, 8, b"\x1b[5;10r\x1b[?6h\x1b[H\x1b[6n\x1b[3;2H\x1b[6n");

    assert_eq!(
        grid.pending_messages_to_pty,
        [b"\x1b[1;1R".to_vec(), b"\x1b[3;2R".to_vec()]
    );
}

#[test]
fn origin_mode_bounds_both_row_and_row_column_addressing() {
    // The region starts below its own height, so even a small relative
    // row number can put the cursor beyond the bottom if clamped too early.
    for command in ["H", "f", "d"] {
        for (row, expected) in [(1, 1), (2, 2), (3, 2), (65535, 2)] {
            let mut grid = create_grid_with_size_and_raw(12, 8, b"\x1b[7;8r\x1b[?6h\x1b[H");
            feed_bytes(&mut grid, format!("\x1b[{row}{command}\x1b[6n").as_bytes());
            assert_eq!(grid.cursor.y, 5 + expected, "{row}{command}");
            assert_eq!(
                grid.pending_messages_to_pty,
                [format!("\x1b[{expected};1R").into_bytes()]
            );
            feed_bytes(&mut grid, format!("\x1b[?6l\x1b[{row}{command}").as_bytes());
            assert_eq!(grid.cursor.y, row.min(12) - 1);
        }
    }
}

#[test]
fn changing_origin_mode_moves_the_cursor_to_the_new_home() {
    let mut grid = create_grid_with_size_and_raw(10, 8, b"\x1b[3;7r\x1b[5;4H");
    feed_bytes(&mut grid, b"\x1b[?6h");
    assert_eq!((grid.cursor.x, grid.cursor.y), (0, 2));
    feed_bytes(&mut grid, b"\x1b[2;5H\x1b[?6l");
    assert_eq!((grid.cursor.x, grid.cursor.y), (0, 0));
}

#[test]
fn cursor_position_report_above_origin_margin_does_not_underflow() {
    // A cursor saved before the margins changed can be restored above them.
    let mut grid = create_grid_with_size_and_raw(12, 8, b"\x1b7\x1b[5;10r\x1b[?6h\x1b8");
    assert!(grid.cursor.y < grid.scroll_region.0);

    feed_bytes(&mut grid, b"\x1b[6n");

    assert_eq!(grid.pending_messages_to_pty, [b"\x1b[1;1R".to_vec()]);
}

#[test]
fn cursor_forward_on_a_restored_sparse_row_pads_to_the_requested_column() {
    // Restoring the primary cursor on the alternate screen can place it on
    // a row that has never received text. CUF moves the cursor without writing.
    let mut grid = create_grid_with_size_and_raw(4, 8, b"\x1b[3;1H\x1b7\x1b[?1049h\x1b8");
    feed_bytes(&mut grid, b"\x1b[3C");
    assert_eq!((grid.cursor.x, grid.cursor.y), (3, 2));
    feed_bytes(&mut grid, "界Z".as_bytes());
    assert_eq!(row_text(&grid.viewport[2]), "   界Z");
    assert_eq!(grid.cursor.x, 6);
}

#[test]
fn prefix_erase_after_restoring_cursor_on_alternate_screen_preserves_primary() {
    for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[s", "\x1b[u")] {
        let mut grid = create_grid_with_size_and_raw(3, 8, b"one\r\ntwo\r\nthree\r\nfour");
        let primary_viewport = viewport_texts(&grid);
        let primary_scrollback = scrollback_texts(&grid);
        let primary_cursor = (grid.cursor.x, grid.cursor.y);

        feed_bytes(&mut grid, format!("{save}\x1b[?1049h{restore}").as_bytes());
        assert!(grid.viewport.get(grid.cursor.y).is_none());
        let alternate_viewport = viewport_texts(&grid);

        feed_bytes(&mut grid, b"\x1b[1K");

        assert_eq!(viewport_texts(&grid), alternate_viewport);
        feed_bytes(&mut grid, b"\x1b[?1049l");
        assert_eq!(viewport_texts(&grid), primary_viewport);
        assert_eq!(scrollback_texts(&grid), primary_scrollback);
        assert_eq!((grid.cursor.x, grid.cursor.y), primary_cursor);
    }
}

#[test]
fn cursor_movement_and_backspace_tolerate_zero_dimensions() {
    for (rows, cols) in [(5, 0), (0, 8), (0, 0)] {
        for command in [
            "\x1b[2;2H",
            "\x1b[2;2f",
            "\x1b[2d",
            "\x1b[B",
            "\x1b[e",
            "\x1b[E",
            "\x08",
            "\x1b[D",
        ] {
            let grid = create_grid_with_size_and_raw(rows, cols, command.as_bytes());

            assert!(grid.cursor.x <= cols.saturating_sub(1), "{command:?}");
            assert!(grid.cursor.y <= rows.saturating_sub(1), "{command:?}");
            assert_eq!((grid.height, grid.width), (rows, cols));
        }
    }
}

#[test]
fn vertical_motion_outside_margins_uses_the_screen_edges_without_scrolling() {
    let mut grid = create_grid_with_size_and_raw(8, 4, b"top\x1b[8;1Hend\x1b[3;5r");
    let before = viewport_texts(&grid);
    for (movement, expected) in [
        ("\x1b[7;1H\x1b[99B", 7),
        ("\x1b[2;1H\x1b[99A", 0),
        ("\x1b[4;1H\x1b[99B", 4),
        ("\x1b[4;1H\x1b[99A", 2),
    ] {
        feed_bytes(&mut grid, movement.as_bytes());
        assert_eq!(grid.cursor.y, expected, "{movement:?}");
        assert_eq!(viewport_texts(&grid), before);
        assert!(grid.lines_above.is_empty());
    }
}

#[test]
fn positioning_on_an_unwritten_row_does_not_paint_the_gap_with_the_cursor_style() {
    for movement in [
        "\x1b[3;4H",
        "\x1b[2B\x1b[4G",
        "\x1b[3d\x1b[4G",
        "\x1b8\x1b[4G",
    ] {
        let mut grid =
            create_grid_with_size_and_raw(5, 8, b"\x1b[3;1H\x1b[42m\x1b7\x1b[?1049h\x1b[42m");
        feed_bytes(&mut grid, movement.as_bytes());
        // Check before writing X, which would materialize the missing row itself.
        assert!(grid.viewport[2].width() >= 3, "{movement:?}");
        feed_bytes(&mut grid, b"X");
        let cells = &grid.viewport[2].columns;
        for cell in cells.iter().take(3) {
            assert_eq!(cell.character, ' ');
            assert_eq!(
                cell.styles.background,
                Some(AnsiCode::Reset),
                "{movement:?}"
            );
        }
        assert_eq!(cells[3].character, 'X');
        assert_eq!(
            cells[3].styles.background,
            Some(AnsiCode::NamedColor(NamedColor::Green))
        );
    }
}

#[test]
fn cursor_down_outside_scroll_margins_tolerates_zero_height() {
    for cols in [0, 8] {
        for command in ["\x1b[B", "\x1b[e", "\x1b[E"] {
            let mut grid = create_grid_with_size_and_raw(0, cols, b"");
            grid.cursor.y = grid.scroll_region.1 + 1;

            feed_bytes(&mut grid, command.as_bytes());

            assert_eq!(grid.cursor.y, 0, "{command:?}");
            assert_eq!((grid.height, grid.width), (0, cols));
        }
    }
}

#[test]
fn cursor_down_materializes_rows_before_erasing_or_inserting() {
    for movement in ["B", "e", "E"] {
        for edit in ["1K", "1L"] {
            let mut grid = create_grid_with_size_and_raw(5, 8, b"top");

            feed_bytes(
                &mut grid,
                format!("\x1b[2{movement}\x1b[{edit}X").as_bytes(),
            );

            assert_eq!(grid.cursor.y, 2);
            assert_eq!(grid.viewport[0].columns[0].character, 't');
            assert_eq!(
                grid.get_character_at(grid.cursor.x - 1, 2)
                    .unwrap()
                    .character,
                'X'
            );
        }
    }
}

#[test]
fn resetting_a_partly_scrolled_wrapped_line_reaches_the_live_bottom() {
    let mut grid = create_grid_with_size_and_raw(3, 5, b"aaaaabbbbbcccccdddddeeeeefffffggggghhhhh");
    let bottom = viewport_texts(&grid);
    grid.move_viewport_up(4);
    // A partial step back can leave several display rows in a single logical line below.
    grid.move_viewport_down(1);
    assert!(grid.is_scrolled);
    assert_ne!(viewport_texts(&grid), bottom);
    grid.reset_viewport();
    assert!(!grid.is_scrolled);
    assert_eq!(viewport_texts(&grid), bottom);
}

#[test]
fn switching_screen_buffers_repaints_untouched_rows() {
    let mut grid = create_grid_with_size_and_raw(3, 8, b"one\r\ntwo\r\nthree");
    grid.read_changes(0, 0);
    for (switch, expected) in [
        ("\x1b[?1049h", ["", "", ""]),
        ("\x1b[?1049l", ["one", "two", "three"]),
    ] {
        feed_bytes(&mut grid, switch.as_bytes());
        assert!(grid.viewport.get(grid.cursor.y).is_some(), "{switch:?}");
        let (chunks, _, _) = grid.read_changes(0, 0);
        let rows = chunks
            .iter()
            .map(|chunk| {
                let text: String = chunk
                    .terminal_characters
                    .iter()
                    .map(|c| c.character)
                    .collect();
                text.trim_end().to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(rows, expected, "{switch:?}");
    }
}

#[test]
fn repeated_alternate_screen_entry_preserves_primary_screen_and_scrollback() {
    let mut grid = create_grid_with_size_and_raw(3, 8, b"one\r\ntwo\r\nthree\r\nfour");
    let primary_viewport = viewport_texts(&grid);
    let primary_scrollback = scrollback_texts(&grid);
    let primary_cursor = (grid.cursor.x, grid.cursor.y);
    assert!(!primary_scrollback.is_empty());

    feed_bytes(&mut grid, b"\x1b[?1049halt\x1b[?25l");
    let alternate_viewport = viewport_texts(&grid);
    feed_bytes(&mut grid, b"\x1b[?1049;25h");
    assert_eq!(viewport_texts(&grid), alternate_viewport);
    assert!(!grid.cursor_is_hidden);

    feed_bytes(&mut grid, b"\x1b[?1049l");
    assert_eq!(viewport_texts(&grid), primary_viewport);
    assert_eq!(scrollback_texts(&grid), primary_scrollback);
    assert_eq!((grid.cursor.x, grid.cursor.y), primary_cursor);
    assert!(!grid.is_alternate_mode_active());
}

#[test]
fn reverse_index_moves_outside_scroll_margins_without_scrolling() {
    for (row, expected_y) in [(1, 0), (2, 0), (4, 2), (6, 4), (7, 5)] {
        let mut grid =
            create_grid_with_size_and_raw(7, 5, b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF\r\nGGG");
        feed_bytes(&mut grid, format!("\x1b[3;5r\x1b[{row};2H").as_bytes());
        let viewport_before = viewport_texts(&grid);

        feed_bytes(&mut grid, b"\x1bM");

        assert_eq!((grid.cursor.x, grid.cursor.y), (1, expected_y));
        assert_eq!(viewport_texts(&grid), viewport_before);
    }
}

#[test]
fn reverse_index_scrolls_only_at_top_margin_and_preserves_background() {
    let mut grid =
        create_grid_with_size_and_raw(7, 5, b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF\r\nGGG");
    feed_bytes(&mut grid, b"\x1b[3;5r\x1b[5;2H\x1b[48;5;2m");
    let viewport_before = viewport_texts(&grid);

    grid.move_cursor_up_with_scrolling(2);

    assert_eq!(viewport_texts(&grid), viewport_before);
    feed_bytes(&mut grid, b"\x1bM");

    assert_eq!((grid.cursor.x, grid.cursor.y), (1, 2));
    assert_eq!(
        viewport_texts(&grid),
        ["AAA", "BBB", "", "CCC", "DDD", "FFF", "GGG"]
    );
    let (chunks, _, _) = grid.read_changes(0, 0);
    assert!(chunks
        .iter()
        .find(|chunk| chunk.y == 2)
        .unwrap()
        .terminal_characters
        .iter()
        .all(|character| {
            character.character == ' '
                && character.styles.background == Some(AnsiCode::ColorIndex(2))
        }));
}

#[test]
fn csi_t_scrolls_independently_of_cursor_position() {
    for screen in ["", "\x1b[?1049h"] {
        for row in [2, 4, 6] {
            for (parameter, count) in [("", 1), ("2", 2)] {
                let mut grid = create_grid_with_size_and_raw(7, 5, screen.as_bytes());
                feed_bytes(
                    &mut grid,
                    b"\x1b[48;5;4mAAAAA\r\nBBBBB\r\nCCCCC\r\nDDDDD\r\nEEEEE\r\nFFFFF\r\nGGGGG",
                );
                feed_bytes(
                    &mut grid,
                    format!("\x1b[3;5r\x1b[{row};2H\x1b[48;5;2m").as_bytes(),
                );
                let viewport_before = grid.viewport.clone();
                grid.read_changes(0, 0);

                feed_bytes(&mut grid, format!("\x1b[{parameter}T").as_bytes());

                let mut expected = if count == 1 {
                    ["AAAAA", "BBBBB", "", "CCCCC", "DDDDD", "FFFFF", "GGGGG"]
                } else {
                    ["AAAAA", "BBBBB", "", "", "CCCCC", "FFFFF", "GGGGG"]
                };
                assert_eq!(
                    viewport_texts(&grid),
                    expected,
                    "screen={screen:?}, row={row}, parameter={parameter:?}"
                );
                assert_eq!((grid.cursor.x, grid.cursor.y), (1, row - 1));
                assert!(grid.lines_above.is_empty());
                for y in [0, 1, 5, 6] {
                    assert_eq!(grid.viewport[y].columns, viewport_before[y].columns);
                }

                let (chunks, _, _) = grid.read_changes(0, 0);
                assert_eq!(
                    chunks.iter().map(|chunk| chunk.y).collect::<Vec<_>>(),
                    [2, 3, 4]
                );
                for chunk in &chunks {
                    assert_eq!(chunk.x, 0);
                    assert_eq!(chunk.terminal_characters.len(), 5);
                    assert_eq!(
                        chunk
                            .terminal_characters
                            .iter()
                            .map(|character| character.character)
                            .collect::<String>(),
                        format!("{:<5}", expected[chunk.y])
                    );
                    let background = if chunk.y < 2 + count { 2 } else { 4 };
                    assert!(chunk.terminal_characters.iter().all(|character| {
                        character.styles.background == Some(AnsiCode::ColorIndex(background))
                    }));
                }

                // A partial redraw must land on the scrolled content, preserving its neighbors.
                feed_bytes(&mut grid, format!("\x1b[{};2HX", 3 + count).as_bytes());
                expected[2 + count] = "CXCCC";
                assert_eq!(viewport_texts(&grid), expected);
                let (chunks, _, _) = grid.read_changes(0, 0);
                assert_eq!(chunks.len(), 1);
                assert_eq!((chunks[0].x, chunks[0].y), (0, 2 + count));
                assert_eq!(
                    chunks[0]
                        .terminal_characters
                        .iter()
                        .map(|character| character.character)
                        .collect::<String>(),
                    "CXCCC"
                );
            }
        }
    }
}

#[test]
fn only_a_full_display_erase_resets_scroll_margins() {
    for erase in ["0J", "1J", "2J", "3J", "2K"] {
        let mut grid = create_grid_with_size_and_raw(7, 8, b"\x1b[3;5r\x1b[4;2H");
        assert_eq!(grid.scroll_region, (2, 4));
        feed_bytes(&mut grid, format!("\x1b[{erase}").as_bytes());
        let region = if erase == "2J" { (0, 6) } else { (2, 4) };
        assert_eq!(grid.scroll_region, region, "{erase}");
        assert_eq!((grid.cursor.x, grid.cursor.y), (1, 3), "{erase}");
    }
}

#[test]
fn invalid_scroll_margins_do_not_crash_csi_t() {
    let mut grid =
        create_grid_with_size_and_raw(7, 5, b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF\r\nGGG");

    feed_bytes(&mut grid, b"\x1b[99;5r\x1b[T");

    assert_eq!(grid.scroll_region, (0, 6));
    assert_eq!((grid.cursor.x, grid.cursor.y), (3, 6));
    assert_eq!(
        viewport_texts(&grid),
        ["", "AAA", "BBB", "CCC", "DDD", "EEE", "FFF"]
    );
    assert!(grid.lines_above.is_empty());
}

#[test]
fn invalid_scroll_margins_preserve_region_and_cursor() {
    for (origin_mode, home_y) in [("", 0), ("\x1b[?6h", 2)] {
        for margins in ["99;5", "5;3", "3;3", "99;0"] {
            let mut grid = create_grid_with_size_and_raw(
                7,
                5,
                b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF\r\nGGG",
            );
            feed_bytes(&mut grid, origin_mode.as_bytes());
            feed_bytes(&mut grid, b"\x1b[3;5r");
            assert_eq!((grid.cursor.x, grid.cursor.y), (0, home_y));
            feed_bytes(&mut grid, b"\x1b[2;2H");
            let cursor_before = (grid.cursor.x, grid.cursor.y);
            let viewport_before = viewport_texts(&grid);

            feed_bytes(&mut grid, format!("\x1b[{margins}r").as_bytes());

            assert_eq!(grid.scroll_region, (2, 4), "margins={margins}");
            assert_eq!((grid.cursor.x, grid.cursor.y), cursor_before);
            assert_eq!(viewport_texts(&grid), viewport_before);

            feed_bytes(&mut grid, b"\x1b[T");

            assert_eq!((grid.cursor.x, grid.cursor.y), cursor_before);
            assert_eq!(
                viewport_texts(&grid),
                ["AAA", "BBB", "", "CCC", "DDD", "FFF", "GGG"]
            );
            assert!(grid.lines_above.is_empty());
        }
    }
}

#[test]
fn invalid_scroll_margins_reject_out_of_bounds_bottom() {
    let mut grid = create_grid_with_size_and_raw(7, 5, b"\x1b[3;5r\x1b[4;2Htext");
    let cursor_before = (grid.cursor.x, grid.cursor.y);
    let viewport_before = viewport_texts(&grid);

    grid.set_scroll_region(0, Some(7));

    assert_eq!(grid.scroll_region, (2, 4));
    assert_eq!((grid.cursor.x, grid.cursor.y), cursor_before);
    assert_eq!(viewport_texts(&grid), viewport_before);
}

#[test]
fn partial_erase_redraws_only_changed_lines() {
    for (sequence, expected_lines, expected_text) in [
        (b"\x1b[0J", vec![2, 3, 4], ["AAA", "BBB", "C", "", ""]),
        (b"\x1b[1J", vec![0, 1, 2], ["", "", "  C", "DDD", "EEE"]),
    ] {
        let mut grid =
            create_grid_with_size_and_raw(5, 5, b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\x1b[3;2H");
        grid.read_changes(0, 0);

        feed_bytes(&mut grid, sequence);

        let (chunks, _, _) = grid.read_changes(0, 0);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.y).collect::<Vec<_>>(),
            expected_lines
        );
        assert_eq!(viewport_texts(&grid), expected_text);
    }
}

#[test]
fn partial_scroll_region_newline_transfers_to_scrollback() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\r\nIII\r\nJJJ");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(scrollback_texts(&grid), vec!["AAA", "BBB"]);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "CCC");
    assert_eq!(vp[1], "DDD");
    assert_eq!(vp[6], "III");
    assert_eq!(vp[7], "JJJ");
}

#[test]
fn partial_scroll_region_csi_s_transfers_to_scrollback() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\x1b[3S");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(scrollback_texts(&grid), vec!["AAA", "BBB", "CCC"]);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "DDD");
    assert_eq!(vp[4], "HHH");
    assert_eq!(vp[5], "");
    assert_eq!(vp[7], "");
}

#[test]
fn partial_scroll_region_csi_m_at_top_transfers_to_scrollback() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\x1b[1;1H\x1b[2M");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(scrollback_texts(&grid), vec!["AAA", "BBB"]);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "CCC");
    assert_eq!(vp[5], "HHH");
    assert_eq!(vp[6], "");
    assert_eq!(vp[7], "");
}

#[test]
fn partial_scroll_region_csi_m_mid_region_does_not_transfer() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    // Cursor to row 3, delete 2 lines
    content.extend_from_slice(b"\x1b[4;1H\x1b[2M");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(grid.lines_above.len(), 0);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "AAA");
    assert_eq!(vp[2], "CCC");
    assert_eq!(vp[3], "FFF");
    assert_eq!(vp[5], "HHH");
    assert_eq!(vp[6], "");
    assert_eq!(vp[7], "");
}

#[test]
fn partial_scroll_region_does_not_transfer_on_alternate_screen() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"\x1b[?1049h");
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\x1b[3S");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(grid.lines_above.len(), 0);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "DDD");
    assert_eq!(vp[4], "HHH");
}

#[test]
fn partial_scroll_region_nonzero_top_does_not_transfer() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF");
    // Scroll region rows 3-6 (1-based), so top is row 2, not 0
    content.extend_from_slice(b"\x1b[3;6r");
    content.extend_from_slice(b"\x1b[2S");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(grid.lines_above.len(), 0);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "AAA");
    assert_eq!(vp[1], "BBB");
    assert_eq!(vp[2], "EEE");
    assert_eq!(vp[3], "FFF");
    assert_eq!(vp[4], "");
    assert_eq!(vp[5], "");
}

#[test]
fn partial_scroll_region_selection_adjusted_on_newline() {
    let mut grid = create_grid_with_size_and_raw(10, 40, FILL_8_LINES);
    feed_bytes(&mut grid, PARTIAL_SR);

    let pos = Position::new(3, 5);
    grid.start_selection(&pos);
    grid.end_selection(&pos);
    let start_before = grid.selection.start.line.get();
    let end_before = grid.selection.end.line.get();

    feed_bytes(&mut grid, b"\x1b[8;1H\r\nnew line");

    assert_eq!(grid.selection.start.line.get(), start_before - 1);
    assert_eq!(grid.selection.end.line.get(), end_before - 1);
}

#[test]
fn partial_scroll_region_selection_adjusted_on_csi_s() {
    let mut grid = create_grid_with_size_and_raw(10, 40, FILL_8_LINES);
    feed_bytes(&mut grid, PARTIAL_SR);

    let pos = Position::new(4, 2);
    grid.start_selection(&pos);
    grid.end_selection(&pos);
    let start_before = grid.selection.start.line.get();
    let end_before = grid.selection.end.line.get();

    feed_bytes(&mut grid, b"\x1b[2S");

    assert_eq!(grid.selection.start.line.get(), start_before - 2);
    assert_eq!(grid.selection.end.line.get(), end_before - 2);
}

#[test]
fn partial_scroll_region_selection_adjusted_on_csi_m() {
    let mut grid = create_grid_with_size_and_raw(10, 40, FILL_8_LINES);
    feed_bytes(&mut grid, PARTIAL_SR);

    let pos = Position::new(5, 2);
    grid.start_selection(&pos);
    grid.end_selection(&pos);
    let start_before = grid.selection.start.line.get();
    let end_before = grid.selection.end.line.get();

    feed_bytes(&mut grid, b"\x1b[3M");

    assert_eq!(grid.selection.start.line.get(), start_before - 3);
    assert_eq!(grid.selection.end.line.get(), end_before - 3);
}

#[test]
fn partial_scroll_region_repaints_moved_selection_rows() {
    for (sequence, count) in [
        (b"\x1b[1S", 1),
        (b"\x1b[1M", 1),
        (b"\x1b[2S", 2),
        (b"\x1b[2M", 2),
    ] {
        for active in [false, true] {
            let mut grid = create_grid_with_size_and_raw(10, 40, FILL_8_LINES);
            feed_bytes(&mut grid, b"\x1b[1;3r");
            grid.start_selection(&Position::new(7, 1));
            grid.update_selection(&Position::new(7, 3));
            if !active {
                grid.end_selection(&Position::new(7, 3));
            }
            grid.read_changes(0, 0);

            feed_bytes(&mut grid, sequence);

            assert_eq!(grid.selection.start, Position::new(7 - count, 1));
            assert_eq!(
                grid.selection.end,
                Position::new(if active { 7 } else { 7 - count }, 3)
            );
            assert_eq!(grid.selection.is_active(), active);
            let (chunks, _, _) = grid.read_changes(0, 0);
            let expected_rows: Vec<_> = (0..=2).chain((7 - count as usize)..=7).collect();
            assert_eq!(
                chunks.iter().map(|chunk| chunk.y).collect::<Vec<_>>(),
                expected_rows,
                "sequence={sequence:?}, active={active}"
            );
        }
    }
}

#[test]
fn partial_scroll_region_repaints_moved_command_output_flash_rows() {
    for (sequence, count) in [
        (b"\x1b[1S", 1),
        (b"\x1b[1M", 1),
        (b"\x1b[2S", 2),
        (b"\x1b[2M", 2),
    ] {
        let mut grid = create_grid_with_size_and_raw(10, 40, FILL_8_LINES);
        feed_bytes(&mut grid, b"\x1b[1;3r");
        grid.set_command_output_flash(Position::new(7, 1), Position::new(7, 3));
        grid.read_changes(0, 0);

        feed_bytes(&mut grid, sequence);

        let flash = grid.command_output_flash.unwrap();
        assert_eq!(flash.start, Position::new(7 - count, 1));
        assert_eq!(flash.end, Position::new(7 - count, 3));
        let (chunks, _, _) = grid.read_changes(0, 0);
        let expected_rows: Vec<_> = (0..=2).chain((7 - count as usize)..=7).collect();
        assert_eq!(
            chunks.iter().map(|chunk| chunk.y).collect::<Vec<_>>(),
            expected_rows,
            "sequence={sequence:?}"
        );
    }
}

#[test]
fn partial_scroll_region_without_highlights_repaints_only_the_region() {
    for sequence in [
        b"\x1b[1S", b"\x1b[1T", b"\x1b[1L", b"\x1b[1M", b"\x1b[2S", b"\x1b[2T", b"\x1b[2L",
        b"\x1b[2M",
    ] {
        let mut grid = create_grid_with_size_and_raw(10, 40, FILL_8_LINES);
        feed_bytes(&mut grid, b"\x1b[1;3r");
        // An empty selection below the region must not add damage when it moves.
        grid.start_selection(&Position::new(7, 1));
        grid.end_selection(&Position::new(7, 1));
        grid.read_changes(0, 0);

        feed_bytes(&mut grid, sequence);

        assert!(grid.selection.is_empty());
        let (chunks, _, _) = grid.read_changes(0, 0);
        assert_eq!(
            chunks.iter().map(|chunk| chunk.y).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "sequence={sequence:?}"
        );
    }
}

#[test]
fn partial_scroll_region_all_three_mechanisms_transfer_in_order() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    // Newline scrolls AAA off, CSI S scrolls BBB off, CSI M scrolls CCC off
    content.extend_from_slice(b"\r\nIII");
    content.extend_from_slice(b"\x1b[1S");
    content.extend_from_slice(b"\x1b[1;1H\x1b[1M");

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(scrollback_texts(&grid), vec!["AAA", "BBB", "CCC"]);
}

#[test]
fn wrap_at_bottom_of_partial_scroll_region_transfers_to_scrollback() {
    // A long line that soft-wraps while the cursor is on the scroll region's
    // bottom row must scroll the region, exactly like a newline there would
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\r\n");
    content.extend_from_slice(&[b'I'; 90]); // 90 cols on a 40-col grid: wraps twice

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    // the newline scrolls AAA off, the two wraps scroll BBB and CCC off
    assert_eq!(scrollback_texts(&grid), vec!["AAA", "BBB", "CCC"]);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "DDD");
    assert_eq!(vp[4], "HHH");
    assert_eq!(vp[5], "I".repeat(40));
    assert_eq!(vp[6], "I".repeat(40));
    assert_eq!(vp[7], "I".repeat(10));
    assert_eq!(vp.len(), 8, "rows below the region must be untouched");
    // the continuation rows are wrapped rows, so resize re-wraps them correctly
    assert!(grid.viewport[5].is_canonical);
    assert!(!grid.viewport[6].is_canonical);
    assert!(!grid.viewport[7].is_canonical);
}

#[test]
fn wrap_at_bottom_of_partial_scroll_region_keeps_cursor_inside_region() {
    // Before the fix, the cursor would escape below the region's bottom margin
    // on wrap, and no subsequent line could ever scroll into scrollback again
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\r\n");
    content.extend_from_slice(&[b'I'; 90]);

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    // region is rows 0-7; after two wraps the cursor must still be on row 7
    assert_eq!(
        grid.cursor_coordinates().map(|(x, y, _)| (x, y)),
        Some((10, 7))
    );
}

#[test]
fn wrap_at_bottom_of_nonzero_top_scroll_region_does_not_transfer() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF");
    // Scroll region rows 3-6 (1-based), so top is row 2, not 0
    content.extend_from_slice(b"\x1b[3;6r");
    content.extend_from_slice(b"\x1b[6;1H");
    content.extend_from_slice(&[b'X'; 50]); // wraps once at the region's bottom

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    // regions not anchored at the top do not preserve scrolled-off lines
    assert_eq!(grid.lines_above.len(), 0);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[0], "AAA", "rows above the region must be untouched");
    assert_eq!(vp[1], "BBB", "rows above the region must be untouched");
    assert_eq!(vp[2], "DDD", "the region's top row (CCC) is discarded");
    assert_eq!(vp[4], "X".repeat(40));
    assert_eq!(vp[5], "X".repeat(10));
}

#[test]
fn wrap_at_bottom_of_partial_scroll_region_does_not_transfer_on_alternate_screen() {
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"\x1b[?1049h");
    content.extend_from_slice(PARTIAL_SR);
    content.extend_from_slice(FILL_8_LINES);
    content.extend_from_slice(b"\r\n");
    content.extend_from_slice(&[b'I'; 90]);

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    assert_eq!(grid.lines_above.len(), 0);
    let vp = viewport_texts(&grid);
    assert_eq!(vp[5], "I".repeat(40));
    assert_eq!(vp[6], "I".repeat(40));
    assert_eq!(vp[7], "I".repeat(10));
}

#[test]
fn wrap_at_bottom_of_explicit_full_screen_scroll_region_keeps_wrap_flag() {
    // CSI 1;10r on a 10-row grid covers the whole screen; wrap behavior must
    // be identical to having no region set at all (scroll + wrapped row)
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"\x1b[1;10r");
    for i in 1..=10u8 {
        if i > 1 {
            content.extend_from_slice(b"\r\n");
        }
        content.extend_from_slice(b"EARLY-");
        content.push(b'0' + i / 10);
        content.push(b'0' + i % 10);
    }
    content.extend_from_slice(b"\r\n");
    content.extend_from_slice(&[b'I'; 90]); // wraps twice on a 40-col grid

    let grid = create_grid_with_size_and_raw(10, 40, &content);

    // the newline and the two wraps each scrolled one line into scrollback
    assert_eq!(
        scrollback_texts(&grid),
        vec!["EARLY-01", "EARLY-02", "EARLY-03"]
    );
    let vp = viewport_texts(&grid);
    assert_eq!(vp[6], "EARLY-10");
    assert_eq!(vp[7], "I".repeat(40));
    assert_eq!(vp[8], "I".repeat(40));
    assert_eq!(vp[9], "I".repeat(10));
    assert!(grid.viewport[7].is_canonical);
    assert!(
        !grid.viewport[8].is_canonical,
        "continuation must stay a wrapped row"
    );
    assert!(
        !grid.viewport[9].is_canonical,
        "continuation must stay a wrapped row"
    );
}

#[test]
fn wrap_at_bottom_of_nonzero_top_scroll_region_keeps_the_whole_url_linked() {
    // A plain-text URL that wraps at the bottom of a region not anchored at
    // the top: its rows stay one line as the region scrolls, so both are linked
    let mut content: Vec<u8> = Vec::new();
    content.extend_from_slice(b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF");
    content.extend_from_slice(b"\x1b[3;6r\x1b[6;1H");
    content.extend_from_slice(b"https://example.com/");
    content.extend_from_slice(&[b'a'; 30]); // 50 chars: wraps at the region bottom
    content.extend_from_slice(b" ");

    let mut grid = create_grid_with_size_and_raw(10, 40, &content);
    grid.read_changes(0, 0);

    let start_anchors_per_row: Vec<usize> = grid
        .viewport
        .iter()
        .map(|row| {
            row.columns
                .iter()
                .filter(|c| {
                    matches!(
                        c.styles.link_anchor,
                        Some(crate::panes::terminal_character::LinkAnchor::Start(_))
                    )
                })
                .count()
        })
        .collect();

    // rows 0-3: AAA, BBB, DDD, EEE (CCC scrolled off and discarded) - no anchors;
    // row 4 holds the URL's first 40 columns, row 5 the wrapped remainder
    assert_eq!(start_anchors_per_row, vec![0, 0, 0, 0, 40, 10]);
}

#[test]
fn scroll_region_newline_sets_bg_color_on_new_row() {
    // Set bg color, set scroll region 1-5, fill 5 lines, then newline to scroll
    let content = b"\x1b[48;2;26;26;26m\x1b[1;5r\
        AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF";
    let grid = create_grid_with_size_and_raw(10, 40, content);
    // The new row at the bottom of the scroll region (row index 4) should have bg_color
    let new_row = &grid.viewport[4];
    assert_eq!(
        new_row.bg_color,
        Some(AnsiCode::RgbCode((26, 26, 26))),
        "scroll-created row should carry the cursor background color"
    );
}

#[test]
fn scroll_region_newline_bg_color_used_for_trailing_padding() {
    // Set bg, scroll region 1-5, fill lines, scroll, then write short text on new row
    let content = b"\x1b[48;2;26;26;26m\x1b[1;5rAAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nhi";
    let mut grid = create_grid_with_size_and_raw(10, 40, content);
    // read_changes returns character chunks with padding applied
    let (chunks, _, _) = grid.read_changes(0, 0);
    // Find the chunk for row 4 (the scroll-created row with "hi")
    let row_4_chunk = chunks.iter().find(|c| c.y == 4).expect("row 4 chunk");
    // The trailing padding character (last column) should have the row's bg_color
    let pad_char = &row_4_chunk.terminal_characters[39];
    assert_eq!(
        pad_char.styles.background,
        Some(AnsiCode::RgbCode((26, 26, 26))),
        "trailing padding should use the row's background color"
    );
}

#[test]
fn scroll_region_newline_bg_color_used_for_cursor_forward_gaps() {
    // Set bg, scroll region 1-5, fill lines, scroll, then cursor-forward and write
    // This simulates vim's [12C behavior on a scroll-created row
    let content = b"\x1b[48;2;26;26;26m\x1b[1;5rAAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\
        \r\n\x1b[0m\x1b[10Cx";
    let grid = create_grid_with_size_and_raw(10, 40, content);
    let new_row = &grid.viewport[4];
    // Position 5 (within the gap created by cursor forward) should have the bg_color
    let gap_char = &new_row.columns[5];
    assert_eq!(
        gap_char.styles.background,
        Some(AnsiCode::RgbCode((26, 26, 26))),
        "cursor-forward gap should use the row's background color"
    );
}

#[test]
fn scroll_region_bg_color_does_not_override_explicit_background() {
    // Set bg, scroll region 1-5, fill lines, scroll, then write with different bg
    let content = b"\x1b[48;2;26;26;26m\x1b[1;5rAAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\
        \r\n\x1b[48;2;255;0;0mRED";
    let grid = create_grid_with_size_and_raw(10, 40, content);
    let new_row = &grid.viewport[4];
    // The 'R' character should have the explicitly set red background, not the row bg
    let r_char = &new_row.columns[0];
    assert_eq!(
        r_char.styles.background,
        Some(AnsiCode::RgbCode((255, 0, 0))),
        "explicitly set background should not be overridden by row bg_color"
    );
}

#[test]
fn full_scroll_region_newline_sets_bg_color_on_new_row() {
    // Full scroll region (entire viewport), set bg, fill, then scroll
    let content = b"\x1b[48;2;26;26;26m\x1b[1;10r\
        L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6\r\nL7\r\nL8\r\nL9\r\nL10\r\nL11";
    let grid = create_grid_with_size_and_raw(10, 40, content);
    // The new row at the bottom (row 9) should have bg_color
    let new_row = &grid.viewport[9];
    assert_eq!(
        new_row.bg_color,
        Some(AnsiCode::RgbCode((26, 26, 26))),
        "full scroll region: new row should carry the cursor background color"
    );
}

#[test]
fn row_without_scroll_has_no_bg_color() {
    // Normal content without scroll should not set bg_color on rows
    let content = b"\x1b[48;2;26;26;26mHello";
    let grid = create_grid_with_size_and_raw(10, 40, content);
    let row = &grid.viewport[0];
    assert_eq!(
        row.bg_color, None,
        "rows not created by scroll should have no bg_color"
    );
}

#[test]
fn csi_14t_forwards_to_host_not_local() {
    // CSI 14t used to synthesize a local "\x1b[4;H;Wt" reply; after the
    // refactor it must be forwarded to the host instead so apps observe
    // the terminal's real window pixel dimensions.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[14t");
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "local reply path must not fire for 14t"
    );
    assert_eq!(grid.pending_forwarded_queries.len(), 1);
    assert_eq!(
        grid.pending_forwarded_queries[0],
        crate::host_query::HostQuery::TextAreaPixelSize,
        "forwarded classification must be TextAreaPixelSize"
    );
}

#[test]
fn csi_16t_forwards_to_host_not_local() {
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[16t");
    assert!(grid.pending_messages_to_pty.is_empty());
    assert_eq!(grid.pending_forwarded_queries.len(), 1);
    assert_eq!(
        grid.pending_forwarded_queries[0],
        crate::host_query::HostQuery::CharacterCellPixelSize,
    );
}

#[test]
fn csi_18t_still_answered_locally() {
    // 18 reports Yinz's own text-area size in cells — Yinz is
    // authoritative for this, do NOT forward.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[18t");
    assert_eq!(grid.pending_messages_to_pty.len(), 1);
    assert!(grid.pending_forwarded_queries.is_empty());
}

#[test]
fn osc_11_set_stays_local() {
    // OSC 11;<rgb> (set pane default bg) must stay local — Yinz needs
    // to track it for its own rendering.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b]11;rgb:ffff/ffff/ffff\x07");
    assert!(grid.pending_messages_to_pty.is_empty());
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "set (not query) must not forward"
    );
    assert!(grid.effective_background().is_some());
}

#[test]
fn osc_11_query_without_override_answers_from_the_application_baseline() {
    // With no application or pane override the query is answered from the server
    // baseline, never forwarded to whichever viewer is attached.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    assert!(grid.effective_background().is_none());
    parser.advance(&mut grid, b"\x1b]11;?\x07");
    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![b"\x1b]11;rgb:0000/0000/0000\x07".to_vec()]
    );
}

#[test]
fn osc_10_query_without_override_answers_from_the_application_baseline() {
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    let mut baseline = yinz_types::style::ApplicationBaseline::fallback(
        yinz_types::style::HostTerminalThemeMode::Light,
    );
    baseline.theme.foreground = (0x12, 0x34, 0x56);
    grid.set_application_baseline(baseline);
    parser.advance(&mut grid, b"\x1b]10;?\x1b\\");
    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![b"\x1b]10;rgb:1212/3434/5656\x1b\\".to_vec()]
    );
}

#[test]
fn set_pane_default_colors_short_circuits_osc_queries() {
    // The CLI path (`yinz action set-pane-color`) lands on
    // `Grid::set_pane_default_colors`. A later OSC 10/11 query must
    // read that override, not be forwarded — the entire point of the
    // CLI override is that apps see the color Yinz is painting, not
    // the underlying host's.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    grid.set_pane_default_colors(Some("#ff8040".to_string()), Some("#102030".to_string()));

    parser.advance(&mut grid, b"\x1b]10;?\x07");
    parser.advance(&mut grid, b"\x1b]11;?\x07");

    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(grid.pending_messages_to_pty.len(), 2);
    let fg_reply = String::from_utf8(grid.pending_messages_to_pty[0].clone()).unwrap();
    let bg_reply = String::from_utf8(grid.pending_messages_to_pty[1].clone()).unwrap();
    assert_eq!(fg_reply, "\u{1b}]10;rgb:ffff/8080/4040\u{7}");
    assert_eq!(bg_reply, "\u{1b}]11;rgb:1010/2020/3030\u{7}");
}

#[test]
fn osc_11_override_short_circuits_only_the_overridden_channel() {
    // Setting only the bg must not change fg answers — each channel's override is
    // independent, and the other channel falls back to the baseline.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b]11;rgb:1010/2020/3030\x07");
    assert!(grid.effective_background().is_some());
    assert!(grid.effective_foreground().is_none());

    parser.advance(&mut grid, b"\x1b]10;?\x07\x1b]11;?\x07");
    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![
            b"\x1b]10;rgb:e5e5/e5e5/e5e5\x07".to_vec(),
            b"\x1b]11;rgb:1010/2020/3030\x07".to_vec(),
        ]
    );
}

#[test]
fn private_mode_queries_report_each_stored_mode_after_set_and_reset() {
    for mode in [
        1, 6, 7, 25, 80, 1000, 1002, 1003, 1004, 1005, 1006, 1016, 1049, 2004, 2031,
    ] {
        let mut grid = new_grid_for_forwarding_test();
        for (action, value) in [('h', 1), ('l', 2)] {
            let input = format!("\x1b[?{mode}{action}\x1b[?{mode}$p");
            feed_bytes(&mut grid, input.as_bytes());
            assert!(grid.pending_forwarded_queries.is_empty());
            assert_eq!(
                grid.pending_messages_to_pty,
                [format!("\x1b[?{mode};{value}$y").into_bytes()],
                "{input:?}"
            );
            grid.pending_messages_to_pty.clear();
        }
    }
}

/// The modes of 1005, 1006 and 1016 that DECRQM calls set.
fn mouse_encodings(grid: &mut Grid) -> Vec<u16> {
    feed_bytes(grid, b"\x1b[?1005;1006;1016$p");
    let replies = std::mem::take(&mut grid.pending_messages_to_pty);
    let modes = [1005, 1006, 1016];
    assert_eq!(replies.len(), modes.len());
    modes
        .into_iter()
        .zip(replies)
        .filter_map(|(mode, reply)| {
            let set = reply == format!("\x1b[?{mode};1$y").into_bytes();
            assert!(set || reply == format!("\x1b[?{mode};2$y").into_bytes());
            set.then_some(mode)
        })
        .collect()
}

/// xterm and kitty agree that the last encoding set is the only one. xterm ignores the reset of
/// another one, and Yinz does too. kitty ends the current one.
#[test]
fn mouse_encodings_replace_each_other_and_end_by_their_own_reset() {
    for (input, expected) in [
        ("\x1b[?1006;1016h", vec![1016]),
        ("\x1b[?1016;1006h", vec![1006]),
        ("\x1b[?1016;1005h", vec![1005]),
        ("\x1b[?1006;1016h\x1b[?1016l", vec![]),
        ("\x1b[?1006;1016h\x1b[?1006l", vec![1016]),
        ("\x1b[?1006;1016h\x1b[?1005l", vec![1016]),
        ("\x1b[?1016;1006h\x1b[?1016l", vec![1006]),
        ("\x1b[?1006h\x1b[?1005l", vec![1006]),
        ("\x1b[?1006;1016h\x1b[?1006;1016l", vec![]),
        ("\x1b[?1016h\x1bc", vec![]),
    ] {
        let mut grid = new_grid_for_forwarding_test();
        feed_bytes(&mut grid, input.as_bytes());
        assert_eq!(mouse_encodings(&mut grid), expected, "{input:?}");
        feed_bytes(&mut grid, b"\x1b[?1003h");
        assert_eq!(grid.wants_pixel_motion(), expected == [1016], "{input:?}");
    }
}

#[test]
fn pixel_mouse_motion_is_wanted_only_by_modes_that_report_motion() {
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(&mut grid, b"\x1b[?1016h");
    assert!(!grid.wants_pixel_motion(), "nothing tracks the mouse yet");
    for (mode, wanted) in [(1000, false), (1002, true), (1003, true)] {
        feed_bytes(&mut grid, format!("\x1b[?{mode}h").as_bytes());
        assert_eq!(grid.wants_pixel_motion(), wanted, "{mode}");
    }
    feed_bytes(&mut grid, b"\x1b[?1003l");
    assert!(!grid.wants_pixel_motion());
}

#[test]
fn pixel_mouse_reports_of_a_web_terminal_are_converted_from_cells() {
    let mut grid = new_grid_for_forwarding_test();
    // Press, drag, release and a wheel step with Ctrl, around a report in the legacy encoding.
    let cells = b"\x1b[<0;4;3M\x1b[<32;20;10M\x1b[M !!\x1b[<0;99;0m\x1b[<80;1;1M";
    for modes in ["\x1b[?1003h", "\x1b[?1006h"] {
        feed_bytes(&mut grid, modes.as_bytes());
        assert_eq!(grid.web_mouse_reports(cells.to_vec()), cells);
    }
    feed_bytes(&mut grid, b"\x1b[?1016h");
    // The middle of each 8x16 cell, in the 20x10 cells of the grid.
    assert_eq!(
        String::from_utf8(grid.web_mouse_reports(cells.to_vec())).unwrap(),
        "\x1b[<0;29;41M\x1b[<32;157;153M\x1b[M !!\x1b[<0;160;9m\x1b[<80;5;9M"
    );
}

#[test]
fn pixel_mouse_reports_count_from_one_at_the_top_left_of_the_grid() {
    use yinz_types::mouse::MouseEvent;
    use yinz_types::pointer::PointerOffset;
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(&mut grid, b"\x1b[?1003;1016h");
    let in_cell = |at, cell| Some(PointerOffset::new(at, cell).unwrap());
    // The cells of this grid are 8x16, and it has 20x10 of them.
    let press = MouseEvent::new_left_press_event;
    for (cell, offset, expected) in [
        // kitty calls this pixel 0;0.
        ((0, 0), in_cell((0, 0), (8, 16)), "1;1"),
        ((3, 2), in_cell((5, 9), (8, 16)), "30;42"),
        ((19, 9), in_cell((7, 15), (8, 16)), "160;160"),
        // Scaled from the cell it was measured in.
        ((3, 2), in_cell((5, 9), (16, 32)), "27;37"),
        ((3, 2), in_cell((3, 7), (4, 8)), "31;47"),
        // The middle of the cell.
        ((3, 2), None, "29;41"),
        // The nearest pixel of the grid.
        ((25, 12), in_cell((1, 1), (8, 16)), "160;160"),
        ((3, -1), in_cell((5, 9), (8, 16)), "30;1"),
    ] {
        let position = Position::new(cell.1, cell.0);
        assert_eq!(
            grid.mouse_event_signal(&press(position), offset),
            Some(format!("\x1b[<0;{expected}M")),
            "{cell:?} {offset:?}"
        );
    }

    let at = Position::new(2, 3);
    let mut modified = MouseEvent::new_right_press_event(at);
    (modified.shift, modified.alt, modified.ctrl) = (true, true, true);
    for (event, button, end) in [
        (MouseEvent::new_left_release_event(at), 0, 'm'),
        (MouseEvent::new_left_motion_event(at), 32, 'M'),
        (MouseEvent::new_buttonless_motion(at), 35, 'M'),
        (MouseEvent::new_scroll_up_event(at), 64, 'M'),
        (MouseEvent::new_scroll_down_event(at), 65, 'M'),
        (modified, 30, 'M'),
    ] {
        assert_eq!(
            grid.mouse_event_signal(&event, in_cell((5, 9), (8, 16))),
            Some(format!("\x1b[<{button};30;42{end}")),
            "{event:?}"
        );
    }

    // Without a cell size each cell is one pixel, as in mode 1006.
    for size in [
        None,
        Some(SizeInPixels {
            width: 0,
            height: 0,
        }),
    ] {
        grid.set_character_cell_size(Rc::new(RefCell::new(size)));
        for offset in [None, in_cell((5, 9), (8, 16))] {
            assert_eq!(
                grid.mouse_event_signal(&press(at), offset).as_deref(),
                Some("\x1b[<0;4;3M")
            );
        }
    }
}

#[test]
fn private_mode_queries_reply_locally_in_parameter_order() {
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(
        &mut grid,
        b"\x1b[?3;1002;1006;2026h\x1b[?3;1000;1002;9999;1005;1006;2026$p",
    );
    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(
        grid.pending_messages_to_pty,
        [
            b"\x1b[?3;0$y".to_vec(),
            b"\x1b[?1000;2$y".to_vec(),
            b"\x1b[?1002;1$y".to_vec(),
            b"\x1b[?9999;0$y".to_vec(),
            b"\x1b[?1005;2$y".to_vec(),
            b"\x1b[?1006;1$y".to_vec(),
            b"\x1b[?2026;2$y".to_vec(),
        ]
    );
}

#[test]
fn only_private_dollar_p_queries_get_mode_replies() {
    let mut grid = new_grid_for_forwarding_test();
    feed_bytes(
        &mut grid,
        b"\x1b[4$p\x1b[?2031p\x1b[?2026!p\x1b[?25$$p\x1b[?7:1$p",
    );
    assert!(grid.pending_messages_to_pty.is_empty());
    assert!(grid.pending_forwarded_queries.is_empty());
}

#[test]
fn csi_2026_dollar_p_stays_local() {
    // DECRQM mode 2026 (synchronised output) is emulated by Yinz
    // itself — never forwarded. The response is the DECRPM form
    // `\x1b[?2026;2$y` (2 = "reset but recognised"; Yinz brackets its
    // own frames, so individual panes are treated as "not enabled").
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[?2026$p");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "CSI ?2026$p is emulated locally, must not forward"
    );
    assert_eq!(grid.pending_messages_to_pty.len(), 1);
    assert_eq!(
        grid.pending_messages_to_pty[0], b"\x1b[?2026;2$y",
        "DECRPM reply must use the `$y` suffix per spec"
    );
}

#[test]
fn csi_2031_dollar_p_when_disabled_replies_reset() {
    // DECRQM mode 2031 (Application Theme Reporting) is per-pane state
    // tracked locally by Yinz. With no prior `CSI ? 2031 h`, the mode
    // is reset, so the DECRPM reply must report value=2.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[?2031$p");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "CSI ?2031$p is answered locally, must not forward"
    );
    assert_eq!(grid.pending_messages_to_pty.len(), 1);
    assert_eq!(
        grid.pending_messages_to_pty[0], b"\x1b[?2031;2$y",
        "DECRPM reply must report value=2 (reset) when 2031 is disabled"
    );
}

#[test]
fn csi_2031_dollar_p_when_enabled_replies_set() {
    // After `CSI ? 2031 h` enables theme-change notifications on this
    // pane, a DECRQM probe must report value=1 (set).
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[?2031h\x1b[?2031$p");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "CSI ?2031$p is answered locally, must not forward"
    );
    assert_eq!(grid.pending_messages_to_pty.len(), 1);
    assert_eq!(
        grid.pending_messages_to_pty[0], b"\x1b[?2031;1$y",
        "DECRPM reply must report value=1 (set) when 2031 is enabled"
    );
}

#[test]
fn title_stack_keeps_the_newest_64_bounded_titles_until_reset() {
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    let prefix = "x".repeat(4095);
    let title = format!("{prefix}界{}", "y".repeat(64 * 1024));
    parser.advance(&mut grid, format!("\x1b]2;{title}\x07\x1b[22t").as_bytes());
    assert_eq!(grid.title(), Some(prefix.as_str()));
    assert!(grid.title.as_ref().unwrap().capacity() <= 4096);
    assert_eq!(grid.title_stack, [prefix]);

    for n in 0..100 {
        parser.advance(&mut grid, format!("\x1b]0;{n}\x07\x1b[22t").as_bytes());
    }
    assert_eq!(grid.title_stack.len(), 64);
    assert_eq!(grid.title_stack[0], "36");
    assert_eq!(grid.title_stack[63], "99");
    parser.advance(&mut grid, b"\x1bc\x1b]2;new\x07\x1b[23t");
    assert!(grid.title_stack.is_empty());
    assert_eq!(grid.title(), Some("new"));
}

#[test]
fn csi_22t_and_23t_stay_local() {
    // CSI 22t / 23t manipulate the pane's title stack — Yinz owns
    // that state, so forwarding would route an app's push/pop to the
    // host's unrelated title stack instead of the visible pane title.
    // They produce no reply; both queues must stay empty after each.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    grid.set_title("hello");

    parser.advance(&mut grid, b"\x1b[22;0t");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "22t is a stack op, not a query"
    );
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "22t produces no reply"
    );

    // The push actually landed on Yinz's per-pane stack: restore it.
    grid.set_title("different");
    parser.advance(&mut grid, b"\x1b[23;0t");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "23t is a stack op, not a query"
    );
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "23t produces no reply"
    );
    assert_eq!(
        grid.title.as_deref(),
        Some("hello"),
        "pop should restore the previously-pushed title"
    );
}

#[test]
fn osc_4_set_stays_local() {
    // OSC 4;<index>;<rgb> writes to Yinz's in-memory palette; only
    // the query form (`OSC 4;N;?`) ever forwards to the host.
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b]4;5;rgb:ffff/0000/0000\x07");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "OSC 4 set must not forward"
    );
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "OSC 4 set produces no reply"
    );
    let changed = grid
        .changed_colors
        .expect("changed_colors should be populated by OSC 4 set");
    assert!(changed[5].is_some(), "index 5 should have been written");
}

#[test]
fn resetting_the_last_palette_override_stops_carrying_it_on_every_row() {
    let mut grid = create_grid_with_size_and_raw(3, 8, b"plain");
    assert!(grid.changed_colors.is_none());
    feed_bytes(&mut grid, b"\x1b]4;1;#ff0000;2;#00ff00\x07");
    feed_bytes(&mut grid, b"\x1b]104;1\x07");
    let colors = grid.changed_colors.as_ref().unwrap();
    assert!(colors[1].is_none());
    assert_eq!(colors[2], Some(AnsiCode::RgbCode((0, 255, 0))));
    feed_bytes(&mut grid, b"\x1b]104;2\x07");
    assert!(grid.changed_colors.is_none());
    grid.read_changes(0, 0);
    feed_bytes(&mut grid, b"\x1b]104;2\x07");
    assert!(grid.read_changes(0, 0).0.is_empty());
}

#[test]
fn osc_4_processes_every_palette_update_and_query() {
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(
        &mut grid,
        b"\x1b]4;5;rgb:ffff/0000/0000;6;rgb:0000/ffff/0000;7;?\x07",
    );
    let changed = grid.changed_colors.unwrap();
    assert_eq!(changed[5], Some(AnsiCode::RgbCode((255, 0, 0))));
    assert_eq!(changed[6], Some(AnsiCode::RgbCode((0, 255, 0))));
    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![b"\x1b]4;7;rgb:e5e5/e5e5/e5e5\x07".to_vec()]
    );
    parser.advance(&mut grid, b"\x1b]4;5;?\x07");
    assert_eq!(
        grid.pending_messages_to_pty[1],
        b"\x1b]4;5;rgb:ffff/0000/0000\x07".to_vec()
    );
}

#[test]
fn decset_2031_enables_color_palette_notification() {
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    assert!(
        !grid.color_palette_notification_enabled,
        "default state must be disabled"
    );
    parser.advance(&mut grid, b"\x1b[?2031h");
    assert!(
        grid.color_palette_notification_enabled,
        "DECSET 2031 must enable the flag"
    );
    parser.advance(&mut grid, b"\x1b[?2031l");
    assert!(
        !grid.color_palette_notification_enabled,
        "DECRST 2031 must disable the flag"
    );
}

#[test]
fn push_color_palette_dsr_emits_when_enabled() {
    let mut grid = new_grid_for_forwarding_test();
    grid.color_palette_notification_enabled = true;
    grid.push_color_palette_dsr(yinz_types::style::HostTerminalThemeMode::Dark);
    assert_eq!(grid.pending_messages_to_pty.len(), 1);
    assert_eq!(
        grid.pending_messages_to_pty[0],
        b"\x1b[?997;1n".to_vec(),
        "Dark mode emits ?997;1n"
    );
    grid.push_color_palette_dsr(yinz_types::style::HostTerminalThemeMode::Light);
    assert_eq!(grid.pending_messages_to_pty.len(), 2);
    assert_eq!(
        grid.pending_messages_to_pty[1],
        b"\x1b[?997;2n".to_vec(),
        "Light mode emits ?997;2n"
    );
}

#[test]
fn push_color_palette_dsr_noop_when_disabled() {
    let mut grid = new_grid_for_forwarding_test();
    assert!(!grid.color_palette_notification_enabled);
    grid.push_color_palette_dsr(yinz_types::style::HostTerminalThemeMode::Dark);
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "no DSR is queued when the app has not opted in via CSI ?2031h"
    );
}

#[test]
fn csi_996n_pushes_color_palette_mode_query_to_forwarded_queries() {
    use crate::host_query::HostQuery;
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    parser.advance(&mut grid, b"\x1b[?996n");
    assert_eq!(
        grid.pending_forwarded_queries,
        vec![HostQuery::ColorPaletteMode],
        "CSI ?996n must push HostQuery::ColorPaletteMode for Screen to short-circuit"
    );
    assert!(
        grid.pending_messages_to_pty.is_empty(),
        "Grid must NOT answer locally — Screen owns the host_terminal_theme_mode cache"
    );
}

#[test]
fn csi_5n_status_query_still_handled_locally() {
    let mut parser = vte::Parser::new();
    let mut grid = new_grid_for_forwarding_test();
    // Plain DSR 5 (no `?` intermediate) is not the new theme query and
    // must continue to receive its `\e[0n` "all good" reply locally.
    parser.advance(&mut grid, b"\x1b[5n");
    assert!(
        grid.pending_forwarded_queries.is_empty(),
        "DSR 5 is not a forwarded query"
    );
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![b"\x1b[0n".to_vec()],
        "DSR 5 must still produce its local 'all good' reply"
    );
}

#[test]
fn nested_session_frame_is_staged_for_dispatch() {
    let mut vte_parser = vte::Parser::new();
    let mut grid = new_grid_for_nested_frames();
    let message = nested_announce_message();
    vte_parser.advance(
        &mut grid,
        &yinz_host_protocol::nested_session::encode_frame(&message),
    );
    assert_eq!(grid.pending_nested_session_messages, vec![message]);
}

#[test]
fn nested_session_frame_split_across_feeds_is_staged() {
    let mut vte_parser = vte::Parser::new();
    let mut grid = new_grid_for_nested_frames();
    let message = nested_announce_message();
    let frame = yinz_host_protocol::nested_session::encode_frame(&message);
    let (first_half, second_half) = frame.split_at(frame.len() / 2);
    vte_parser.advance(&mut grid, first_half);
    assert!(grid.pending_nested_session_messages.is_empty());
    vte_parser.advance(&mut grid, second_half);
    assert_eq!(grid.pending_nested_session_messages, vec![message]);
}

#[test]
fn dcs_with_wrong_magic_param_is_not_staged() {
    let mut vte_parser = vte::Parser::new();
    let mut grid = new_grid_for_nested_frames();
    vte_parser.advance(&mut grid, b"\x1bP26662nAAAA\x1b\\");
    assert!(grid.pending_nested_session_messages.is_empty());
}

#[test]
fn dcs_with_intermediates_is_not_staged() {
    let mut vte_parser = vte::Parser::new();
    let mut grid = new_grid_for_nested_frames();
    vte_parser.advance(&mut grid, b"\x1bP26661$nAAAA\x1b\\");
    assert!(grid.pending_nested_session_messages.is_empty());
}

#[test]
fn dcs_n_without_params_is_not_staged() {
    let mut vte_parser = vte::Parser::new();
    let mut grid = new_grid_for_nested_frames();
    vte_parser.advance(&mut grid, b"\x1bPnAAAA\x1b\\");
    assert!(grid.pending_nested_session_messages.is_empty());
}

#[test]
fn nested_session_frame_with_garbage_payload_is_dropped() {
    let mut vte_parser = vte::Parser::new();
    let mut grid = new_grid_for_nested_frames();
    vte_parser.advance(&mut grid, b"\x1bP26661n!!!not-base64!!!\x1b\\");
    assert!(grid.pending_nested_session_messages.is_empty());
}

#[test]
fn disabled_ribbon_renders_italic_non_bold_unselected() {
    use crate::panes::terminal_character::AnsiCode;
    let grid = render_ui_component("ribbon", &format!("d{}", serialize_text_bytes("RES")));
    let letter_styles = styled_cells_of(&grid, 'R');
    assert!(!letter_styles.is_empty());
    for style in letter_styles {
        assert_eq!(style.italic, Some(AnsiCode::On));
        assert_ne!(style.bold, Some(AnsiCode::On));
    }
}

#[test]
fn disabled_nested_list_item_renders_italic_non_bold() {
    use crate::panes::terminal_character::AnsiCode;
    let grid = render_ui_component("nested_list", &format!("d{}", serialize_text_bytes("RES")));
    let letter_styles = styled_cells_of(&grid, 'R');
    assert!(!letter_styles.is_empty());
    for style in letter_styles {
        assert_eq!(style.italic, Some(AnsiCode::On));
        assert_ne!(style.bold, Some(AnsiCode::On));
    }
}

#[test]
fn disabled_text_with_opaque_flag_keeps_a_background() {
    use crate::panes::terminal_character::AnsiCode;
    let grid = render_ui_component("text", &format!("zd{}", serialize_text_bytes("RES")));
    let letter_styles = styled_cells_of(&grid, 'R');
    assert!(!letter_styles.is_empty());
    for style in letter_styles {
        assert_eq!(style.italic, Some(AnsiCode::On));
        assert_ne!(style.bold, Some(AnsiCode::On));
        assert!(style.background.is_some());
    }
}

#[test]
fn disabled_text_renders_italic_non_bold() {
    use crate::panes::terminal_character::AnsiCode;
    let grid = render_ui_component("text", &format!("d{}", serialize_text_bytes("RES")));
    let letter_styles = styled_cells_of(&grid, 'R');
    assert!(!letter_styles.is_empty());
    for style in letter_styles {
        assert_eq!(style.italic, Some(AnsiCode::On));
        assert_ne!(style.bold, Some(AnsiCode::On));
    }
}

#[test]
fn ui_component_flag_prefixes_parse_order_independently() {
    let baseline = render_ui_component("text", &format!("xzd{}", serialize_text_bytes("RES")));
    let baseline_styles = styled_cells_of(&baseline, 'R');
    for prefix in ["xdz", "zxd", "zdx", "dxz", "dzx"] {
        let grid = render_ui_component(
            "text",
            &format!("{}{}", prefix, serialize_text_bytes("RES")),
        );
        assert_eq!(
            styled_cells_of(&grid, 'R'),
            baseline_styles,
            "prefix {prefix} should parse the same flags as xzd"
        );
    }
}

/// A fresh pane's viewport is shorter than the screen, so each newline materialises a row.
/// Nothing scrolls, so those rows are plain cursor moves and take no background: xterm leaves
/// them default after `printf '\e[44m\n\n\n'`. BCE is for erases and for scrolled-in lines.
#[test]
fn newline_past_the_viewport_takes_no_background() {
    let mut grid = create_grid_with_size_and_raw(5, 4, b"");
    grid.read_changes(0, 0);

    feed_bytes(&mut grid, b"\x1b[48;5;4m\n\n\n");

    for (offset, row) in grid.viewport.range(1..=3).enumerate() {
        let y = offset + 1;
        assert_eq!(row.bg_color, None, "row {y}");
    }
    let (chunks, _, _) = grid.read_changes(0, 0);
    for y in 1..=3 {
        let chunk = chunks
            .iter()
            .find(|chunk| chunk.y == y)
            .unwrap_or_else(|| panic!("row {y} was not rendered"));
        assert!(
            chunk.terminal_characters.iter().all(|character| {
                character.character == ' '
                    && matches!(character.styles.background, None | Some(AnsiCode::Reset))
            }),
            "row {y}"
        );
    }
}

#[test]
fn a_tab_past_the_text_takes_no_styles() {
    let blue = Some(AnsiCode::ColorIndex(4));
    for tab in ["\t", "\x1b[I"] {
        // The columns that an erase colored keep that color.
        for (erase, gap) in [("", Some(AnsiCode::Reset)), ("\x1b[2K", blue)] {
            let text = format!("\x1b[48;5;4m{erase}\x1b[4mA{tab}B");
            let grid = create_grid_with_size_and_raw(2, 16, text.as_bytes());
            for (x, cell) in grid.viewport[0].columns.iter().take(9).enumerate() {
                let printed = x == 0 || x == 8;
                let background = if printed { blue } else { gap };
                assert_eq!(cell.styles.background, background, "{text:?} at {x}");
                let underlined = matches!(cell.styles.underline, Some(AnsiCode::Underline(_)));
                assert_eq!(underlined, printed, "{text:?} at {x}");
            }
        }
    }
}

#[test]
fn a_line_wrapped_past_the_viewport_takes_no_background() {
    let mut grid = create_grid_with_size_and_raw(5, 3, b"");

    feed_bytes(&mut grid, b"\x1b[48;5;4mABCD");

    assert_eq!(grid.viewport.len(), 2);
    assert_eq!(grid.viewport[1].bg_color, None);
    assert_eq!(viewport_texts(&grid), ["ABC", "D"]);
}

/// The wrap that *does* scroll is the one BCE reaches: the line it inserts at the bottom
/// margin takes the pending background, like the scrolling newline does.
#[test]
fn a_line_wrapped_at_the_scroll_region_bottom_takes_the_pending_background() {
    let mut grid = create_grid_with_size_and_raw(2, 3, b"");

    feed_bytes(&mut grid, b"\x1b[48;5;4mABCDEFG");

    assert_eq!(viewport_texts(&grid), ["DEF", "G"]);
    assert_eq!(
        grid.viewport[1].bg_color,
        Some(AnsiCode::ColorIndex(4)),
        "the row the wrap scrolled in"
    );
}

/// `ESC[J` erases to the end of the screen, rows the sparse viewport does not hold included.
/// `ESC[2J` materialises them through `fill_viewport`; erase-below has to as well, or a
/// coloured erase paints only the rows that happen to exist.
#[test]
fn erase_below_with_a_background_paints_rows_the_viewport_does_not_hold() {
    let mut grid = create_grid_with_size_and_raw(5, 4, b"x");
    grid.read_changes(0, 0);

    feed_bytes(&mut grid, b"\x1b[48;5;4m\x1b[J");

    assert_eq!(grid.viewport.len(), 5);
    for (offset, row) in grid.viewport.range(1..=4).enumerate() {
        let y = offset + 1;
        assert_eq!(row.bg_color, Some(AnsiCode::ColorIndex(4)), "row {y}");
    }
    let (chunks, _, _) = grid.read_changes(0, 0);
    for y in 1..=4 {
        let chunk = chunks
            .iter()
            .find(|chunk| chunk.y == y)
            .unwrap_or_else(|| panic!("row {y} was not rendered"));
        assert!(
            chunk.terminal_characters.iter().all(|character| {
                character.character == ' '
                    && character.styles.background == Some(AnsiCode::ColorIndex(4))
            }),
            "row {y}"
        );
    }
}

/// The colourless erase a shell emits on every redraw has nothing to paint below the
/// viewport, so it leaves the viewport as sparse as it found it.
#[test]
fn a_new_screen_and_an_explicit_style_reset_start_with_the_same_colors() {
    for prefix in ["", "\x1b[?1049h", "\x1bc"] {
        let grid = create_grid_with_content(&format!("{prefix}x\x1b[0mx"));
        let cells = &grid.viewport[0].columns;
        for cell in [&cells[0], &cells[1]] {
            assert_eq!(cell.styles.foreground, Some(AnsiCode::Reset));
            assert_eq!(cell.styles.background, Some(AnsiCode::Reset));
        }
    }
}

#[test]
fn display_erasure_preserves_only_the_active_background() {
    for direction in [0, 1, 2] {
        let mut grid = create_grid_with_size_and_raw(3, 5, b"old\r\ntext\r\nhere");
        feed_bytes(
            &mut grid,
            format!("\x1b[2;2H\x1b[1;4;31;42m\x1b[{direction}J").as_bytes(),
        );
        let cell = &grid.viewport[1].columns[1];
        assert_eq!(cell.character, ' ');
        assert_eq!(
            cell.styles.background,
            Some(AnsiCode::NamedColor(NamedColor::Green))
        );
        assert_eq!(cell.styles.foreground, Some(AnsiCode::Reset));
        assert_eq!(cell.styles.bold, Some(AnsiCode::Reset));
        assert_eq!(cell.styles.underline, Some(AnsiCode::Reset));
    }
}

#[test]
fn erase_below_without_a_background_leaves_the_viewport_sparse() {
    let mut grid = create_grid_with_size_and_raw(5, 4, b"x");

    feed_bytes(&mut grid, b"\x1b[J");

    assert_eq!(grid.viewport.len(), 1);
    assert_eq!(grid.viewport[0].bg_color, None);
}

/// A coloured erase-below makes its background the padding colour of every row from the
/// cursor down; the colourless erase that follows has to take it away again, or a later
/// widening pads those rows in a colour the application reset long ago.
#[test]
fn a_colourless_erase_below_takes_an_earlier_background_away() {
    let mut grid = create_grid_with_size_and_raw(5, 4, b"x");
    grid.read_changes(0, 0);

    feed_bytes(&mut grid, b"\x1b[48;5;4m\x1b[J");
    for (offset, row) in grid.viewport.range(1..=4).enumerate() {
        let y = offset + 1;
        assert_eq!(
            row.bg_color,
            Some(AnsiCode::ColorIndex(4)),
            "row {y} after the coloured erase"
        );
    }

    feed_bytes(&mut grid, b"\x1b[0m\x1b[J");
    for (y, row) in grid.viewport.range(..=4).enumerate() {
        assert_eq!(row.bg_color, None, "row {y} after the colourless erase");
    }

    // The cursor row takes the colour too: its padding beyond the erase is the erase's.
    feed_bytes(&mut grid, b"\x1b[48;5;4m\x1b[J");
    assert_eq!(grid.viewport[0].bg_color, Some(AnsiCode::ColorIndex(4)));
    feed_bytes(&mut grid, b"\x1b[0m\x1b[J");
    assert_eq!(grid.viewport[0].bg_color, None);

    grid.change_size(5, 8);
    let (chunks, _, _) = grid.read_changes(0, 0);
    let rows_rendered: Vec<usize> = chunks
        .iter()
        .filter(|chunk| (1..=4).contains(&chunk.y))
        .map(|chunk| chunk.y)
        .collect();
    assert!(!rows_rendered.is_empty(), "widening re-renders the rows");
    for chunk in chunks.iter().filter(|chunk| (1..=4).contains(&chunk.y)) {
        assert!(
            chunk
                .terminal_characters
                .iter()
                .all(|character| { character.styles.background != Some(AnsiCode::ColorIndex(4)) }),
            "row {} still pads in the erased colour",
            chunk.y
        );
    }
}

#[test]
fn deleting_characters_in_a_short_line_fills_from_the_right_margin() {
    for text in ["ab", "abc", "abcdef"] {
        let grid =
            create_grid_with_size_and_raw(2, 6, format!("{text}\x1b[2G\x1b[44m\x1b[2P").as_bytes());
        let line = &grid.as_character_lines()[0];
        let expected = if text == "abcdef" { "adef  " } else { "a     " };
        assert_eq!(
            line.iter().map(|c| c.character).collect::<String>(),
            expected
        );
        for (column, cell) in line.iter().enumerate() {
            let fill = (column >= 4).then_some(AnsiCode::NamedColor(NamedColor::Blue));
            let background = cell.styles.background.filter(|bg| *bg != AnsiCode::Reset);
            assert_eq!(background, fill, "{text:?} column {column}");
        }
    }
}

#[test]
fn full_line_erases_replace_the_padding_background_even_after_widening() {
    for erase in ["\x1b[K", "\x1b[2K", "\x1b[4G\x1b[1K", "\x1b[2J"] {
        for (style, background) in [
            ("\x1b[0m", None),
            ("\x1b[49m", None),
            ("\x1b[42m", Some(AnsiCode::NamedColor(NamedColor::Green))),
            (
                "\x1b[1;4;31;42m",
                Some(AnsiCode::NamedColor(NamedColor::Green)),
            ),
            ("\x1b[48;5;2m", Some(AnsiCode::ColorIndex(2))),
        ] {
            // Includes the reported blue ED, reset, EL2 sequence.
            let mut grid = create_grid_with_size_and_raw(5, 4, b"\x1b[44m\x1b[J");
            feed_bytes(&mut grid, format!("{style}{erase}").as_bytes());

            assert_eq!(grid.viewport[0].bg_color, background, "{style:?}{erase:?}");
            for width in [4, 8] {
                grid.change_size(5, width);
                let (chunks, _, _) = grid.read_changes(0, 0);
                let row = chunks.iter().find(|chunk| chunk.y == 0).unwrap();
                assert!(
                    row.terminal_characters.iter().all(|character| {
                        character.character == ' '
                            && character.styles.foreground
                                != Some(AnsiCode::NamedColor(NamedColor::Red))
                            && character.styles.bold != Some(AnsiCode::On)
                            && matches!(character.styles.underline, None | Some(AnsiCode::Reset))
                            && character
                                .styles
                                .background
                                .filter(|bg| *bg != AnsiCode::Reset)
                                == background
                    }),
                    "{style:?}{erase:?}, width={width}"
                );
            }
        }
    }
}

#[test]
fn reflow_preserves_a_default_background_at_the_end_of_a_coloured_row() {
    for reset in ["\x1b[0m", "\x1b[49m"] {
        let mut grid = create_grid_with_size_and_raw(5, 4, b"\x1b[44m\x1b[2J");
        feed_bytes(&mut grid, format!("{reset}\x1b[4G\x1b[X").as_bytes());

        for width in [4, 8, 4] {
            grid.change_size(5, width);
            let (chunks, _, _) = grid.read_changes(0, 0);
            let row = chunks.iter().find(|chunk| chunk.y == 0).unwrap();
            assert_eq!(row.terminal_characters.len(), width);
            for (x, character) in row.terminal_characters.iter().enumerate() {
                assert_eq!(
                    character
                        .styles
                        .background
                        .filter(|bg| *bg != AnsiCode::Reset),
                    if x == 3 {
                        None
                    } else {
                        Some(AnsiCode::NamedColor(NamedColor::Blue))
                    },
                    "{reset:?}, width={width}, x={x}"
                );
            }
        }
    }
}

#[test]
fn prefix_erases_preserve_the_tail_background_but_replace_whole_rows_above() {
    for erase in ["\x1b[1K", "\x1b[1J"] {
        for (style, background) in [
            ("\x1b[0m", None),
            ("\x1b[42m", Some(AnsiCode::NamedColor(NamedColor::Green))),
        ] {
            let blue = Some(AnsiCode::NamedColor(NamedColor::Blue));
            let mut grid =
                create_grid_with_size_and_raw(5, 4, b"\x1b[44m\x1b[J\x1b[2;3Hxy\x1b[2;2H");
            feed_bytes(&mut grid, format!("{style}{erase}").as_bytes());

            assert_eq!(
                grid.viewport[0].bg_color,
                if erase == "\x1b[1J" { background } else { blue }
            );
            assert_eq!(grid.viewport[1].bg_color, blue);
            for width in [4, 8] {
                grid.change_size(5, width);
                let (chunks, _, _) = grid.read_changes(0, 0);
                let row = chunks.iter().find(|chunk| chunk.y == 1).unwrap();
                for (x, character) in row.terminal_characters.iter().enumerate() {
                    assert_eq!(
                        character
                            .styles
                            .background
                            .filter(|bg| *bg != AnsiCode::Reset),
                        if x < 2 { background } else { blue },
                        "{style:?}{erase:?}, x={x}"
                    );
                }
                assert_eq!(row.terminal_characters[2].character, 'x');
                assert_eq!(row.terminal_characters[3].character, 'y');
                let row_above = chunks.iter().find(|chunk| chunk.y == 0).unwrap();
                assert!(row_above.terminal_characters.iter().all(|character| {
                    character
                        .styles
                        .background
                        .filter(|bg| *bg != AnsiCode::Reset)
                        == if erase == "\x1b[1J" { background } else { blue }
                }));
            }
        }
    }
}

#[test]
fn internal_full_clears_reset_the_padding_background() {
    for sequence in [b"\x1b[?3h", b"\x1b[?3l"] {
        let mut grid = create_grid_with_size_and_raw(5, 4, b"\x1b[44m\x1b[J");
        feed_bytes(&mut grid, sequence);

        assert!(grid.viewport.iter().all(|row| row.bg_color.is_none()));
        grid.change_size(5, 8);
        let (chunks, _, _) = grid.read_changes(0, 0);
        assert!(chunks
            .iter()
            .flat_map(|chunk| &chunk.terminal_characters)
            .all(|character| {
                character.character == ' '
                    && matches!(character.styles.background, None | Some(AnsiCode::Reset))
            }));
    }
}

#[test]
fn terminal_theme_colors_overrides_resets_and_queries() {
    use crate::panes::terminal_character::AnsiCode;
    use yinz_types::style::TerminalTheme;
    let mut grid = new_grid_for_forwarding_test();
    let mut parser = vte::Parser::new();
    let theme = TerminalTheme {
        foreground: (1, 2, 3),
        background: (4, 5, 6),
        ansi: std::array::from_fn(|i| (i as u8, 20, 30)),
    };
    // Screen keeps the render theme and the application baseline on the same block.
    let baseline = |theme: Option<TerminalTheme>| {
        let mut baseline = yinz_types::style::ApplicationBaseline::default();
        if let Some(theme) = theme {
            baseline.theme = theme;
        }
        baseline
    };
    grid.update_terminal_theme(Some(theme));
    grid.set_application_baseline(baseline(Some(theme)));
    parser.advance(&mut grid, b"\x1b]10;?\x07\x1b]11;?\x1b\\");
    assert_eq!(
        grid.pending_messages_to_pty.remove(0),
        b"\x1b]10;rgb:0101/0202/0303\x07"
    );
    assert_eq!(
        grid.pending_messages_to_pty.remove(0),
        b"\x1b]11;rgb:0404/0505/0606\x1b\\"
    );
    for (i, color) in theme.ansi.iter().enumerate() {
        parser.advance(&mut grid, format!("\x1b]4;{i};?\x07").as_bytes());
        assert_eq!(
            grid.pending_messages_to_pty.remove(0),
            format!("\x1b]4;{i};rgb:{i:02x}{i:02x}/1414/1e1e\x07").as_bytes()
        );
        assert_eq!(
            grid.effective_colors().unwrap()[i],
            Some(AnsiCode::RgbCode(*color))
        );
    }
    assert!(grid.pending_forwarded_queries.is_empty());
    parser.advance(&mut grid, b"\x1b]4;16;?\x07");
    assert_eq!(
        grid.pending_messages_to_pty.remove(0),
        b"\x1b]4;16;rgb:0000/0000/0000\x07"
    );

    grid.set_pane_default_colors(Some("#112233".into()), Some("#445566".into()));
    parser.advance(
        &mut grid,
        b"\x1b]10;#abcdef\x07\x1b]11;#fedcba\x07\x1b]4;1;#123456\x07",
    );
    grid.update_terminal_theme(None);
    grid.update_terminal_theme(Some(theme));
    assert_eq!(grid.effective_foreground(), Some((0xab, 0xcd, 0xef)));
    assert_eq!(grid.effective_background(), Some((0xfe, 0xdc, 0xba)));
    assert_eq!(
        grid.effective_colors().unwrap()[1],
        Some(AnsiCode::RgbCode((0x12, 0x34, 0x56)))
    );
    parser.advance(&mut grid, b"\x1b]110\x07\x1b]111\x07\x1b]104;1\x07");
    assert_eq!(grid.effective_foreground(), Some((0x11, 0x22, 0x33)));
    assert_eq!(grid.effective_background(), Some((0x44, 0x55, 0x66)));
    assert_eq!(
        grid.effective_colors().unwrap()[1],
        Some(AnsiCode::RgbCode(theme.ansi[1]))
    );
    grid.set_pane_default_colors(None, None);
    assert_eq!(grid.effective_foreground(), Some(theme.foreground));
    assert_eq!(grid.effective_background(), Some(theme.background));
    parser.advance(&mut grid, b"\x1b]4;200;#abcdef\x07\x1b]104\x07\x1bc");
    assert_eq!(grid.effective_foreground(), Some(theme.foreground));
    assert_eq!(grid.effective_colors().unwrap()[200], None);
    grid.update_terminal_theme(None);
    grid.set_application_baseline(baseline(None));
    parser.advance(&mut grid, b"\x1b]10;?\x07\x1b]11;?\x07\x1b]4;1;?\x07");
    assert!(grid.pending_forwarded_queries.is_empty());
    assert_eq!(
        grid.pending_messages_to_pty,
        vec![
            b"\x1b]10;rgb:e5e5/e5e5/e5e5\x07".to_vec(),
            b"\x1b]11;rgb:0000/0000/0000\x07".to_vec(),
            b"\x1b]4;1;rgb:cdcd/0000/0000\x07".to_vec(),
        ]
    );
}

#[test]
fn terminal_theme_repaints_existing_cells_and_blank_backgrounds() {
    use crate::panes::terminal_character::AnsiCode;
    use yinz_types::style::TerminalTheme;
    let mut grid = new_grid_for_forwarding_test();
    let mut parser = vte::Parser::new();
    for i in 0..16 {
        parser.advance(&mut grid, format!("\x1b[38;5;{i};48;5;{i}mX").as_bytes());
    }
    parser.advance(&mut grid, b"\x1b[38;5;200;48;2;11;22;33mY\x1b[0mZ");
    let style = Style::default();
    grid.render(0, 0, &style).unwrap();
    let theme = TerminalTheme {
        foreground: (1, 2, 3),
        background: (4, 5, 6),
        ansi: [(7, 8, 9); 16],
    };
    grid.update_terminal_theme(Some(theme));
    let (chunks, _, _, _) = grid.render(0, 0, &style).unwrap().unwrap();
    assert_eq!(chunks.len(), grid.height);
    for chunk in &chunks {
        assert_eq!(
            chunk.pane_default_fg,
            Some(AnsiCode::RgbCode(theme.foreground))
        );
        assert_eq!(
            chunk.pane_default_bg,
            Some(AnsiCode::RgbCode(theme.background))
        );
        assert_eq!(chunk.changed_colors.unwrap()[200], None);
    }
    let cells: Vec<_> = chunks.iter().flat_map(|c| &c.terminal_characters).collect();
    for (i, cell) in cells.iter().take(16).enumerate() {
        assert_eq!(cell.styles.foreground, Some(AnsiCode::ColorIndex(i as u8)));
        assert_eq!(cell.styles.background, Some(AnsiCode::ColorIndex(i as u8)));
    }
    assert_eq!(cells[16].styles.foreground, Some(AnsiCode::ColorIndex(200)));
    assert_eq!(
        cells[16].styles.background,
        Some(AnsiCode::RgbCode((11, 22, 33)))
    );
    grid.update_terminal_theme(None);
    let (chunks, _, _, _) = grid.render(0, 0, &style).unwrap().unwrap();
    assert!(chunks.iter().all(|c| c.pane_default_fg.is_none()
        && c.pane_default_bg.is_none()
        && c.changed_colors.is_none()));
}

#[test]
fn disabled_autowrap_erases_at_the_visible_margin() {
    for edit in ["X", "P", "@", "K", "J"] {
        let mut grid = create_grid_with_size_and_raw(3, 4, b"\x1b[?7labcde");
        assert_eq!(grid.cursor_coordinates(), Some((3, 0, true)));
        feed_bytes(&mut grid, format!("\x1b[{edit}").as_bytes());
        assert_eq!(grid.dump_screen(false).trim_end(), "abc", "{edit}");
        assert_eq!(grid.cursor_coordinates(), Some((3, 0, true)));
    }
}

#[test]
fn erase_to_end_of_full_row_preserves_pending_wrap() {
    for erase in ["K", "0K", "99K", "99J", "3J"] {
        let mut grid = create_grid_with_size_and_raw(3, 4, b"abcd");
        feed_bytes(&mut grid, format!("\x1b[{erase}Z").as_bytes());
        assert_eq!(viewport_texts(&grid), ["abcd", "Z"], "{erase}");
    }
}

#[test]
fn right_margin_edits_use_the_visible_cell_during_pending_wrap() {
    for edit in ["X", "P", "@", "J"] {
        let mut grid = create_grid_with_size_and_raw(3, 4, b"abcd\x1b[6n");
        assert_eq!(grid.pending_messages_to_pty, [b"\x1b[1;4R".to_vec()]);
        feed_bytes(&mut grid, "\u{0301}".as_bytes());
        assert_eq!(grid.dump_screen(false), "abcd\u{0301}");
        feed_bytes(&mut grid, format!("\x1b[{edit}").as_bytes());
        assert_eq!(grid.dump_screen(false).trim_end(), "abc", "{edit}");
        feed_bytes(&mut grid, b"Z");
        assert_eq!(grid.dump_screen(false), "abcZ", "{edit}");
    }
}
