use super::*;

#[test]
fn whole_word_search_respects_soft_wraps_and_hard_breaks() {
    for (content, needle) in [("catkin", "cat"), ("tomcat", "cat"), ("a catkin", "catk")] {
        let mut grid = create_grid_with_size_and_raw(4, 3, content.as_bytes());
        grid.toggle_search_whole_words();
        grid.set_search_string(needle);
        assert!(
            grid.search_results.selections.is_empty(),
            "{needle} in {content}"
        );
    }
    let mut grid = create_grid_with_size_and_raw(4, 3, b"tom\r\ncat\r\nkin");
    grid.toggle_search_whole_words();
    grid.set_search_string("cat");
    assert_eq!(grid.search_results.selections.len(), 1);
}

#[test]
fn whole_word_search_checks_neighbors_outside_the_viewport_in_both_directions() {
    for content in [b"tomcat", b"catkin"] {
        let mut grid = create_grid_with_size_and_raw(1, 3, content);
        grid.toggle_search_whole_words();
        for visible in [&content[3..], &content[..3]] {
            assert_eq!(row_text(&grid.viewport[0]).as_bytes(), visible);
            grid.set_search_string("cat");
            assert!(
                grid.search_results.selections.is_empty(),
                "{content:?}, visible={visible:?}"
            );
            grid.clear_search();
            grid.toggle_search_whole_words();
            grid.scroll_up_one_line();
        }
    }
}

#[test]
fn search_reveals_a_match_that_starts_in_the_last_visible_row() {
    let mut grid = create_grid_with_size_and_raw(2, 4, b"old\r\nabcdef");
    grid.scroll_up_one_line();
    assert_eq!(viewport_texts(&grid), ["old", "abcd"]);
    grid.set_search_string("cdef");
    grid.search_down();
    let active = grid
        .search_results
        .active
        .expect("match across viewport edge");
    assert_eq!(grid.text_for_selection(&active).as_deref(), Some("cdef"));
    assert_eq!(active.end, Position::new(1, 2));
}

#[test]
fn search_recomputes_the_highlight_when_revealing_a_rewrapped_line() {
    // Overwriting the wide glyph leaves room for 'x' on the preceding row at reflow.
    for (height, text, needle, start, end) in [
        (3, "abc界ef\rxy", "cxy", (1, 2), (2, 1)),
        (4, "abc界efg\x1b[A\rxy", "yefg", (2, 0), (2, 4)),
    ] {
        let content = format!("old1\r\nold2\r\n{text}");
        let mut grid = create_grid_with_size_and_raw(height, 4, content.as_bytes());
        grid.set_search_string(needle);
        grid.scroll_up_one_line();
        grid.search_down();

        let active = grid.search_results.active.expect("revealed match");
        assert_eq!(grid.text_for_selection(&active).as_deref(), Some(needle));
        assert_eq!(active.start, Position::new(start.0, start.1));
        assert_eq!(active.end, Position::new(end.0, end.1));
        assert_eq!(grid.search_results.selections, [active]);
    }
}

#[test]
fn search_tracks_a_rewrapped_match_through_manual_scrolling() {
    for activate_first in [false, true] {
        let mut grid =
            create_grid_with_size_and_raw(3, 4, "old1\r\nold2\r\nabc界ef\rxy".as_bytes());
        if activate_first {
            grid.set_search_string("cxy");
            grid.search_down();
        }
        grid.scroll_up_one_line();
        if !activate_first {
            grid.set_search_string("cxy");
        }
        assert_eq!(grid.search_results.selections[0].end, Position::new(3, 2));
        assert!(!grid.scroll_down_one_line(), "the hit was already visible");
        assert_eq!(viewport_texts(&grid), ["old2", "abcx", "yef"]);
        if !activate_first {
            assert!(grid.search_results.active.is_none());
            grid.search_down();
        }
        let hit = grid.search_results.active.expect("retained hit");
        assert_eq!(grid.search_results.selections, [hit]);
        assert_eq!(hit.start, Position::new(1, 2));
        assert_eq!(hit.end, Position::new(2, 1));
        assert_eq!(grid.text_for_selection(&hit).as_deref(), Some("cxy"));
    }
}

#[test]
fn search_finds_a_new_start_in_a_retained_row_after_reflow() {
    let mut grid = create_grid_with_size_and_raw(3, 4, "old1\r\nold2\r\nabc界ef\rxy".as_bytes());
    grid.scroll_up_one_line();
    grid.set_search_string("xy");
    assert_eq!(grid.search_results.selections.len(), 1);
    grid.search_down();
    let hit = grid.search_results.active.expect("newly visible x");
    assert_eq!(hit.start, Position::new(1, 3));
    assert_eq!(hit.end, Position::new(2, 1));
    assert_eq!(grid.text_for_selection(&hit).as_deref(), Some("xy"));
}

#[test]
fn search_keeps_the_same_occurrence_when_scrolling_up_rewraps_its_start() {
    let mut grid = create_grid_with_size_and_raw(3, 4, "xyc界ef\rxy\r\nold1\r\nold2".as_bytes());
    assert_eq!(viewport_texts(&grid), ["xyef", "old1", "old2"]);
    grid.set_search_string("xy");
    grid.search_down();
    assert!(grid.scroll_up_one_line(), "another xy became visible");
    assert_eq!(viewport_texts(&grid), ["xycx", "yef", "old1"]);
    let hit = grid.search_results.active.expect("second xy");
    assert_eq!(hit.start, Position::new(0, 3));
    assert_eq!(hit.end, Position::new(1, 1));
    assert_eq!(grid.search_results.selections.len(), 2);
    grid.search_up();
    assert_eq!(
        grid.search_results.active.expect("first xy").start,
        Position::new(0, 0)
    );
}

#[test]
fn search_miss_restores_the_active_match_after_reflow() {
    let mut grid = create_grid_with_size_and_raw(3, 4, "old1\r\nold2\r\nabc界ef\rxy".as_bytes());
    grid.set_search_string("cxy");
    grid.search_down();
    grid.scroll_up_one_line();
    grid.search_down();

    let active = grid.search_results.active.expect("original match");
    assert_eq!(active.start, Position::new(2, 2));
    assert_eq!(grid.text_for_selection(&active).as_deref(), Some("cxy"));
    assert_eq!(grid.search_results.selections, [active]);
}

#[test]
fn search_miss_keeps_the_active_hit_when_reflow_moves_the_viewport_origin() {
    for (needle, before, after) in [
        ("old", Position::new(1, 0), Position::new(1, 0)),
        ("yef", Position::new(0, 1), Position::new(0, 0)),
    ] {
        let mut grid =
            create_grid_with_size_and_raw(3, 4, "abc界ef\rxy\r\nold1\r\nold2".as_bytes());
        assert_eq!(viewport_texts(&grid), ["xyef", "old1", "old2"]);
        grid.set_search_string(needle);
        grid.search_down();
        assert_eq!(grid.search_results.active.unwrap().start, before);
        grid.search_up();
        assert_eq!(viewport_texts(&grid), ["yef", "old1", "old2"]);
        assert_eq!(
            grid.search_results.active.expect("original hit").start,
            after
        );
        if needle == "old" {
            grid.search_down();
            assert_eq!(
                grid.search_results.active.unwrap().start,
                Position::new(2, 0)
            );
        }
    }
}

#[test]
fn search_misses_a_long_repeated_prefix_and_restores_the_viewport() {
    let mut grid = create_grid_with_size_and_raw(24, 80, &vec![b'x'; 30_000]);
    let original = viewport_texts(&grid);
    let needle = format!("{}y", "x".repeat(7_000));
    grid.set_search_string(&needle);
    assert!(grid.search_results.selections.is_empty());
    assert_eq!(viewport_texts(&grid), original);
    assert!(grid.lines_below.is_empty());
}

#[test]
fn search_reads_each_offscreen_row_once_when_retrying_a_prefix() {
    let mut grid = create_grid_with_size_and_raw(1, 4, b"xxxxxxxxxxyxmore");
    grid.move_viewport_up(usize::MAX);
    grid.search_results.needle = "xxxxxxxy".to_owned();
    // The first three starts fail. The fourth reaches the 'y' in the second row below.
    let visits = std::cell::Cell::new(0);
    let below = grid
        .lines_below
        .iter()
        .inspect(|_| visits.set(visits.get() + 1));
    let hits = crate::panes::search::RowSearch::new(&grid).search_row(
        0,
        &grid.viewport,
        std::iter::empty(),
        below,
        1,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].start, Position::new(0, 3));
    assert_eq!(hits[0].end, Position::new(2, 3));
    assert_eq!(visits.get(), 2);
}

#[test]
fn wrapped_search_highlight_does_not_redraw_an_offscreen_sixel() {
    let mut grid = create_grid_with_size_and_raw(3, 4, b"one\r\ntwo\r\nabcdef");
    *grid.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 8,
        height: 6,
    });
    // Put the image beside "ef", then scroll that row just below the viewport.
    feed_bytes(&mut grid, b"\x1bPq~\x1b\\");
    assert_eq!(grid.read_changes(0, 0).1.len(), 1);
    grid.move_viewport_up(2);
    assert_eq!(viewport_texts(&grid), ["one", "two", "abcd"]);
    assert!(grid.read_changes(0, 0).1.is_empty());

    grid.set_search_string("cdef");
    assert_eq!(grid.search_results.selections.len(), 1);
    let hit = grid.search_results.selections[0];
    assert_eq!(hit.start, Position::new(2, 2));
    assert_eq!(hit.end, Position::new(3, 2));
    let (text, sixels, _) = grid.read_changes(0, 0);
    assert_eq!(text.iter().map(|chunk| chunk.y).collect::<Vec<_>>(), [2]);
    assert!(sixels.is_empty());

    grid.clear_search();
    let (text, sixels, _) = grid.read_changes(0, 0);
    assert_eq!(text.iter().map(|chunk| chunk.y).collect::<Vec<_>>(), [2]);
    assert!(sixels.is_empty());
}

#[test]
fn active_search_highlight_only_invalidates_rows_still_in_the_viewport() {
    let mut grid = create_grid_with_size_and_raw(2, 4, b"abcdefghi");
    grid.scroll_up_one_line();
    grid.set_search_string("abcdefghi");
    grid.read_changes(0, 0);

    grid.search_down();
    let active = grid.search_results.active.expect("three-row match");
    assert_eq!(active.end, Position::new(2, 1));
    assert_eq!(
        grid.output_buffer.changed_lines.iter().collect::<Vec<_>>(),
        [0, 1]
    );
    grid.read_changes(0, 0);

    grid.delete_viewport_and_scroll();
    grid.clear_search();
    assert!(grid.output_buffer.changed_lines.is_empty());
}

#[test]
fn search_miss_does_not_reveal_the_previously_active_match() {
    let mut grid = create_grid_with_size_and_raw(2, 4, b"old\r\nabcdef");
    grid.set_search_string("cdef");
    grid.search_down();
    grid.scroll_up_one_line();
    let active = grid.search_results.active.expect("partially visible match");
    assert_eq!(active.start, Position::new(1, 2));
    assert_eq!(active.end, Position::new(2, 2));
    for navigate in [Grid::search_down, Grid::search_up] {
        navigate(&mut grid);
        assert_eq!(viewport_texts(&grid), ["old", "abcd"]);
        assert_eq!(grid.search_results.active, Some(active));
        assert!(grid.is_scrolled);
    }
}

#[test]
fn whole_word_search_does_not_split_at_unicode_letters_or_digits() {
    let mut grid = create_grid_with_content("café 界caf caf３ caf");
    grid.toggle_search_whole_words();
    grid.set_search_string("caf");
    assert_eq!(grid.search_results.selections.len(), 1);
    assert_eq!(
        grid.search_results.selections[0].start,
        Position::new(0, 17)
    );
}

#[test]
fn case_insensitive_search_matches_non_ascii_letters_at_cell_boundaries() {
    let mut grid = create_grid_with_content("界 ÉTÉ Привет ΟΣ");
    for (needle, start, end) in [("été", 3, 6), ("ПРИВЕТ", 7, 13), ("ος", 14, 16)] {
        grid.set_search_string(needle);
        assert!(grid.search_results.selections.is_empty());
        grid.toggle_search_case_sensitivity();
        assert_eq!(grid.search_results.selections.len(), 1);
        let hit = grid.search_results.selections[0];
        assert_eq!(hit.start, Position::new(0, start));
        assert_eq!(hit.end, Position::new(0, end));
        grid.toggle_search_case_sensitivity();
    }
}

#[test]
fn next_search_match_taller_than_the_viewport_shows_as_much_as_fits() {
    let mut grid = create_grid_with_size_and_raw(2, 4, b"abcdefghi\r\nabcdefghi");
    grid.move_viewport_up(usize::MAX);
    grid.set_search_string("abcdefghi");
    grid.search_down();
    grid.search_down();
    let active = grid.search_results.active.expect("second long match");
    assert_eq!(active.start, Position::new(0, 0));
    assert_eq!(active.end, Position::new(2, 1));
    assert_eq!(viewport_texts(&grid), ["abcd", "efgh"]);
    assert_eq!(grid.lines_below.len(), 1);
}

#[test]
fn unsuccessful_wrapping_search_keeps_the_viewport_at_each_step() {
    for offset in 0..=2 {
        let mut grid = create_grid_with_size_and_raw(2, 8, b"one\r\ntwo\r\nthree\r\nfour");
        grid.move_viewport_up(offset);
        let original = viewport_texts(&grid);
        grid.toggle_search_wrap();
        grid.set_search_string("absent");
        assert_eq!(viewport_texts(&grid), original);
        let scrolled = grid.is_scrolled;
        grid.search_up();
        assert_eq!(viewport_texts(&grid), original);
        assert_eq!(grid.is_scrolled, scrolled);
        grid.search_down();
        assert_eq!(viewport_texts(&grid), original);
        assert_eq!(grid.is_scrolled, scrolled);
    }
}

#[test]
fn search_on_a_resized_alternate_screen_ignores_the_hidden_rows_and_columns() {
    let mut grid = create_grid_with_size_and_raw(3, 12, b"\x1b[?1049habcdefghijklxyz\r\nhidden");
    grid.set_search_string("jk");
    assert_eq!(grid.search_results.selections.len(), 1);
    grid.change_size(2, 6);
    assert!(grid.search_results.selections.is_empty());
    for needle in ["jk", "hidden", "fgh", "fxy", "lxy"] {
        grid.set_search_string(needle);
        assert!(grid.search_results.selections.is_empty(), "{needle}");
    }
    grid.set_search_string("xyz");
    assert_eq!(grid.search_results.selections[0].start, Position::new(1, 0));
    grid.toggle_search_whole_words();
    for needle in ["abcdef", "xyz"] {
        grid.set_search_string(needle);
        assert_eq!(grid.search_results.selections.len(), 1, "{needle}");
    }
    grid.toggle_search_whole_words();
    grid.change_size(3, 12);
    grid.set_search_string("lxy");
    assert_eq!(grid.search_results.selections.len(), 1);
}

#[test]
fn search_follows_a_repainted_wrap_on_a_narrower_alternate_screen() {
    let mut grid = create_grid_with_size_and_raw(2, 12, b"\x1b[?1049habcdef ghij ");
    grid.change_size(2, 6);
    feed_bytes(&mut grid, b"\x1b[HfoobarXYZ");
    // The spaces beyond the new margin must not introduce word boundaries.
    assert_eq!(viewport_texts(&grid), ["foobar ghij", "XYZ"]);
    grid.set_search_string("arX");
    assert_eq!(grid.search_results.selections.len(), 1);
    let hit = grid.search_results.selections[0];
    assert_eq!(hit.start, Position::new(0, 4));
    assert_eq!(hit.end, Position::new(1, 1));

    grid.toggle_search_whole_words();
    for needle in ["foobar", "XYZ"] {
        grid.set_search_string(needle);
        assert!(grid.search_results.selections.is_empty(), "{needle}");
    }
    grid.set_search_string("foobarXYZ");
    assert_eq!(grid.search_results.selections.len(), 1);
}

#[test]
fn whole_word_search_ignores_a_wide_glyph_clipped_by_an_alternate_screen_resize() {
    let mut grid = create_grid_with_size_and_raw(2, 2, "\x1b[?1049h界x".as_bytes());
    grid.change_size(2, 1);
    grid.toggle_search_whole_words();
    grid.set_search_string("x");
    assert_eq!(grid.search_results.selections.len(), 1);
    assert_eq!(grid.search_results.selections[0].start, Position::new(1, 0));
    grid.toggle_search_whole_words();
    grid.set_search_string("界");
    assert!(grid.search_results.selections.is_empty());
}

#[test]
fn search_does_not_rewrap_a_wide_cell_already_displayed_in_a_one_column_pane() {
    let mut grid = create_grid_with_size_and_raw(3, 1, "a界b".as_bytes());
    grid.set_search_string("a界");
    assert_eq!(grid.search_results.selections[0].end, Position::new(1, 2));
}

#[test]
fn matches_on_every_row_are_highlighted_when_nothing_is_selected() {
    let mut grid = create_grid_with_size_and_raw(2, 10, b"a hit\r\nhit");
    grid.set_search_string("hit");
    let (chunks, ..) = grid.render(0, 0, &Style::default()).unwrap().unwrap();
    let mut painted = vec![];
    for chunk in &chunks {
        for highlight in chunk.selection_and_colors() {
            let columns = highlight.selection.columns_in_row(chunk.y, 10);
            painted.extend(columns.map(|columns| (chunk.y, columns)));
        }
    }
    assert_eq!(painted, [(0, 2..5), (1, 0..3)]);
}
