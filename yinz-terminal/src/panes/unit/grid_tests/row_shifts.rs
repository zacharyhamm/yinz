//! Full-height scrolls let native viewers move rows instead of receiving them again; state a
//! row shift cannot carry leaves every row plain.
use super::*;
use crate::output::{CharacterChunk, RowShift};
use yinz_types::internal_ids::PluginId;

const FILLED: &[u8] = b"AAA\r\nBBB\r\nCCC\r\nDDD";

fn render(grid: &mut Grid) -> Vec<CharacterChunk> {
    grid.render(2, 5, &Style::default())
        .unwrap()
        .map(|(chunks, ..)| chunks)
        .unwrap_or_default()
}

/// Per pane row, whether it carries a shift and whether that shift says it moved.
fn tags(chunks: &[CharacterChunk]) -> Vec<(usize, Option<bool>)> {
    let mut tags: Vec<_> = chunks
        .iter()
        .map(|chunk| (chunk.y - 5, chunk.row_shift.map(|shift| shift.moved)))
        .collect();
    tags.sort_unstable();
    tags.dedup();
    tags
}

/// A rendered 4x10 grid holding four lines with the cursor on the bottom row.
fn rendered_grid(prefix: &[u8]) -> Grid {
    let mut grid = create_grid_with_size_and_raw(4, 10, prefix);
    feed_bytes(&mut grid, FILLED);
    render(&mut grid);
    grid
}

fn plain(chunks: &[CharacterChunk]) -> bool {
    !chunks.is_empty() && chunks.iter().all(|chunk| chunk.row_shift.is_none())
}

#[test]
fn row_shift_a_linefeed_at_the_bottom_tags_every_row() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE");
    let chunks = render(&mut grid);
    assert_eq!(
        tags(&chunks),
        vec![
            (0, Some(true)),
            (1, Some(true)),
            (2, Some(true)),
            (3, Some(false))
        ]
    );
    // Chunks and shift share the pane's offset in the tab.
    assert_eq!(
        chunks[0].row_shift.as_ref().map(RowShift::rect),
        Some(RowShift {
            x: 2,
            top: 5,
            width: 10,
            height: 4,
            lines: 1,
            moved: false,
        })
    );
    // The next render starts over from the new baseline.
    feed_bytes(&mut grid, b"!");
    assert_eq!(tags(&render(&mut grid)), vec![(3, None)]);
}

#[test]
fn row_shift_counts_several_scrolls_and_an_edit_above_them() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE\r\nFFF\x1b[1;1HX");
    let chunks = render(&mut grid);
    assert!(chunks
        .iter()
        .all(|chunk| chunk.row_shift.unwrap().lines == 2));
    assert_eq!(
        tags(&chunks),
        vec![
            (0, Some(false)),
            (1, Some(true)),
            (2, Some(false)),
            (3, Some(false))
        ]
    );
}

#[test]
fn row_shift_on_the_alternate_screen() {
    let mut grid = rendered_grid(b"\x1b[?1049h");
    feed_bytes(&mut grid, b"\r\nEEE");
    let chunks = render(&mut grid);
    assert_eq!(tags(&chunks)[0], (0, Some(true)));
    assert_eq!(tags(&chunks)[3], (3, Some(false)));
}

#[test]
fn row_shift_resends_the_hover_row_and_where_it_moved() {
    let mut grid = rendered_grid(b"");
    grid.hover_position = Some(Position::new(2, 1));
    feed_bytes(&mut grid, b"\r\nEEE");
    assert_eq!(
        tags(&render(&mut grid)),
        vec![
            (0, Some(true)),
            (1, Some(false)),
            (2, Some(false)),
            (3, Some(false))
        ]
    );
}

/// A match of three repeated letters, underlined always or only under the pointer.
fn highlight(grid: &mut Grid, on_hover: bool) {
    let highlight = RegexHighlight {
        pattern: r"[A-Z]{3}".into(),
        style: HighlightStyle::None,
        layer: HighlightLayer::Hint,
        context: BTreeMap::new(),
        on_hover,
        bold: false,
        italic: false,
        underline: true,
        tooltip_text: None,
    };
    grid.set_plugin_regex_highlights(PluginId::new(1), vec![highlight], &Style::default());
    render(grid);
}

/// The rows of a shifted render that are sent again instead of moved.
fn resent(chunks: &[CharacterChunk]) -> Vec<usize> {
    tags(chunks)
        .into_iter()
        .filter_map(|(row, moved)| (!moved.expect("a shifted render")).then_some(row))
        .collect()
}

#[test]
fn row_shift_moves_rows_under_hover_highlights_without_a_pointer() {
    let mut grid = rendered_grid(b"");
    highlight(&mut grid, true);
    feed_bytes(&mut grid, b"\r\nEEE");
    assert_eq!(resent(&render(&mut grid)), vec![3]);
}

#[test]
fn row_shift_resends_the_hovered_line_of_a_highlight() {
    let mut grid = rendered_grid(b"");
    highlight(&mut grid, true);
    grid.set_hover_position(Some(Position::new(2, 1)));
    render(&mut grid);
    assert_eq!(grid.hover_painted_rows, vec![2]);
    feed_bytes(&mut grid, b"\r\nEEE");
    assert_eq!(resent(&render(&mut grid)), vec![1, 2, 3]);
}

#[test]
fn row_shift_is_not_used_with_highlights_painted_wherever_they_match() {
    let mut grid = rendered_grid(b"");
    highlight(&mut grid, false);
    feed_bytes(&mut grid, b"\r\nEEE");
    assert!(plain(&render(&mut grid)));
}

#[test]
fn row_shift_resends_hover_paint_the_pointer_left_after_the_scroll() {
    for moved_to in [None, Some(Position::new(3, 1))] {
        let mut grid = create_grid_with_size_and_raw(6, 10, b"");
        feed_bytes(&mut grid, b"AAA\r\nBBB\r\nCCC\r\nDDD\r\nEEE\r\nFFF");
        highlight(&mut grid, true);
        grid.set_hover_position(Some(Position::new(1, 1)));
        render(&mut grid);
        feed_bytes(&mut grid, b"\r\nGGG");
        grid.set_hover_position(moved_to);
        let resent = resent(&render(&mut grid));
        assert!(resent.contains(&0), "{moved_to:?}: {resent:?}");
        // The paint is gone, so the next scroll may move that row again.
        feed_bytes(&mut grid, b"\r\nHHH");
        assert_eq!(tags(&render(&mut grid))[0], (0, Some(true)));
    }
}

#[test]
fn row_shift_hover_paint_is_removed_when_a_program_starts_tracking_the_mouse() {
    for output in [&b"\x1b[?1000h"[..], b"\x1b[?1000h\r\nEEE"] {
        let mut grid = rendered_grid(b"");
        highlight(&mut grid, true);
        grid.set_hover_position(Some(Position::new(1, 1)));
        render(&mut grid);
        feed_bytes(&mut grid, output);
        let chunks = render(&mut grid);
        let row = if output.ends_with(b"EEE") { 0 } else { 1 };
        let sent = chunks.iter().find(|chunk| chunk.y == row + 5).unwrap();
        assert!(!sent.row_shift.is_some_and(|shift| shift.moved));
        assert!(sent.selection_and_colors().is_empty());
        assert!(grid.hover_painted_rows.is_empty());
    }
}

#[test]
fn row_shift_hover_paint_survives_a_render_for_one_client() {
    let mut grid = rendered_grid(b"");
    highlight(&mut grid, true);
    grid.set_hover_position(Some(Position::new(1, 1)));
    render(&mut grid);
    feed_bytes(&mut grid, b"\r\nEEE");
    grid.set_hover_position(None);
    let owed = grid.unrendered_changes();
    grid.render_full_viewport();
    render(&mut grid);
    assert!(grid.hover_painted_rows.is_empty());
    assert!(!grid.restore_unrendered_changes(owed));
    assert!(resent(&render(&mut grid)).contains(&0));
}

#[test]
fn row_shift_resends_an_overpainted_row_and_where_it_moved() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE");
    grid.resend_overpainted_line(3);
    assert_eq!(
        tags(&render(&mut grid)),
        vec![
            (0, Some(true)),
            (1, Some(true)),
            (2, Some(false)),
            (3, Some(false))
        ]
    );
    // Only the render that followed the paint resends it.
    feed_bytes(&mut grid, b"\r\nFFF");
    assert_eq!(tags(&render(&mut grid))[2], (2, Some(true)));
}

#[test]
fn row_shift_is_not_used_for_a_partial_scroll_region() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\x1b[1;3r\x1b[3;1H\nEEE");
    let chunks = render(&mut grid);
    assert_eq!(chunks.len(), 4);
    assert!(plain(&chunks));
}

#[test]
fn row_shift_is_not_used_with_a_selection_or_search_results() {
    let mut grid = rendered_grid(b"");
    grid.start_selection(&Position::new(1, 0));
    grid.update_selection(&Position::new(1, 2));
    grid.end_selection(&Position::new(1, 2));
    render(&mut grid);
    feed_bytes(&mut grid, b"\r\nEEE");
    assert!(plain(&render(&mut grid)));

    let mut grid = rendered_grid(b"");
    grid.set_search_string("BBB");
    render(&mut grid);
    feed_bytes(&mut grid, b"\r\nEEE");
    assert!(plain(&render(&mut grid)));
}

#[test]
fn row_shift_is_not_used_with_images() {
    let mut grid = rendered_grid(b"");
    *grid.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 8,
        height: 6,
    });
    feed_bytes(&mut grid, b"\x1bPq~\x1b\\");
    render(&mut grid);
    feed_bytes(&mut grid, b"\r\nEEE\r\nFFF");
    assert!(plain(&render(&mut grid)));
}

#[test]
fn row_shift_is_not_used_while_scrollback_is_viewed() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE\r\nFFF");
    render(&mut grid);
    grid.move_viewport_up(1);
    render(&mut grid);
    assert!(!grid.lines_below.is_empty());
    feed_bytes(&mut grid, b"\r\nGGG");
    let chunks = render(&mut grid);
    assert!(chunks.iter().all(|chunk| chunk.row_shift.is_none()));
}

#[test]
fn row_shift_is_dropped_by_a_forced_repaint_during_synchronized_output() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE\x1b[?2026h");
    assert!(grid.is_mid_frame());
    grid.replay_last_render();
    // The forced repaint replaces every row with the completed frame.
    assert_eq!(render(&mut grid).len(), 4);
    feed_bytes(&mut grid, b"\x1b[?2026l");
    let chunks = render(&mut grid);
    assert_eq!(chunks.len(), 4);
    assert!(plain(&chunks));
}

#[test]
fn row_shift_is_not_repeated_by_a_forced_repaint_during_synchronized_output() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE");
    assert!(!plain(&render(&mut grid)));
    feed_bytes(&mut grid, b"\x1b[?2026h");
    grid.render_full_viewport();
    let chunks = render(&mut grid);
    assert_eq!(chunks.len(), 4);
    assert!(plain(&chunks));
}

#[test]
fn row_shift_is_not_used_right_after_paint_over_text_is_gone() {
    type Step = fn(&mut Grid);
    let steps: [(Step, Step); 3] = [
        (
            |grid| grid.set_search_string("CCC"),
            |grid| grid.clear_search(),
        ),
        (
            |grid| {
                grid.start_selection(&Position::new(2, 0));
                grid.end_selection(&Position::new(2, 2));
            },
            |grid| grid.reset_selection(),
        ),
        (
            |grid| highlight(grid, false),
            |grid| grid.clear_plugin_highlights(PluginId::new(1)),
        ),
    ];
    for (paint, clear) in steps {
        let mut grid = rendered_grid(b"");
        paint(&mut grid);
        render(&mut grid);
        feed_bytes(&mut grid, b"\r\nEEE");
        clear(&mut grid);
        let chunks = render(&mut grid);
        assert_eq!(chunks.len(), 4);
        assert!(plain(&chunks));
        feed_bytes(&mut grid, b"\r\nFFF");
        assert!(!plain(&render(&mut grid)));
    }
}

#[test]
fn native_scroll_state_tracks_viewing_offset_and_scrollback_epochs() {
    let mut grid = rendered_grid(b"");
    feed_bytes(&mut grid, b"\r\nEEE\r\nFFF\r\nGGG");
    let (offset, epoch) = grid.viewport_scroll_state().unwrap();
    assert_eq!(offset, 0);
    // Viewing scrollback changes the offset within one epoch.
    grid.move_viewport_up(2);
    assert_eq!(grid.viewport_scroll_state(), Some((2, epoch)));
    grid.move_viewport_down(1);
    assert_eq!(grid.viewport_scroll_state(), Some((1, epoch)));
    grid.reset_viewport();
    // Rows entering the scrollback, a resize and the alternate screen start new epochs.
    feed_bytes(&mut grid, b"\r\nHHH");
    let (_, after_scroll) = grid.viewport_scroll_state().unwrap();
    assert_ne!(after_scroll, epoch);
    grid.change_size(5, 12);
    let (_, after_resize) = grid.viewport_scroll_state().unwrap();
    assert_ne!(after_resize, after_scroll);
    feed_bytes(&mut grid, b"\x1b[?1049h");
    assert_eq!(grid.viewport_scroll_state(), None);
    feed_bytes(&mut grid, b"\x1b[?1049l");
    let (_, after_alternate) = grid.viewport_scroll_state().unwrap();
    assert_ne!(after_alternate, after_resize);
}
