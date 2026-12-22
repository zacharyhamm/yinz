//! `Grid::crop_to_size`: the top left of the viewport, exactly as a viewer cropped to it saw it.
use super::*;
use crate::output::{crop_to_rect, CharacterChunk};
use crate::panes::terminal_character::AnsiCode;
use crate::ui::damage::CellRect;
use hegel::generators;

const BLUE: Option<AnsiCode> = Some(AnsiCode::NamedColor(
    crate::panes::terminal_character::NamedColor::Blue,
));

/// The text and background of the first `columns` cells of a row, one entry per column.
fn cells(chunk: &CharacterChunk, columns: usize) -> Vec<(String, Option<AnsiCode>)> {
    let mut cells = vec![];
    for character in &chunk.terminal_characters {
        let mut text = String::new();
        character.push_text_to(&mut text);
        let background = character
            .styles
            .background
            .filter(|color| *color != AnsiCode::Reset);
        if character.width() == 0 {
            let (last, _): &mut (String, _) = cells.last_mut().unwrap();
            last.push_str(&text);
            continue;
        }
        cells.push((text, background));
        cells.extend((1..character.width()).map(|_| (String::new(), background)));
    }
    cells.resize(columns, (" ".to_owned(), None));
    cells
}

/// What the grid draws now, one entry per row.
fn drawn(grid: &mut Grid) -> Vec<Vec<(String, Option<AnsiCode>)>> {
    grid.render_full_viewport();
    let chunks = grid.read_changes(0, 0).0;
    let width = grid.width;
    rows_of(&chunks, grid.height, width)
}

fn rows_of(
    chunks: &[CharacterChunk],
    rows: usize,
    columns: usize,
) -> Vec<Vec<(String, Option<AnsiCode>)>> {
    (0..rows)
        .map(|y| {
            let chunk = chunks.iter().find(|chunk| chunk.y == y);
            chunk.map_or_else(
                || vec![(" ".to_owned(), None); columns],
                |c| cells(c, columns),
            )
        })
        .collect()
}

#[test]
fn crop_to_size_keeps_the_top_left_and_joins_nothing() {
    // A full-width line, a wrapped one, and enough rows above to fill scrollback.
    let content = "above1\r\nabove2\r\n01234567\r\nabcdefghijkl\r\nxy\r\nlast";
    let mut grid = create_grid_with_size_and_raw(5, 8, content.as_bytes());
    assert_eq!(
        viewport_texts(&grid),
        ["01234567", "abcdefgh", "ijkl", "xy", "last"]
    );
    assert_eq!(scrollback_texts(&grid), ["above1", "above2"]);
    grid.crop_to_size(3, 4);
    assert_eq!((grid.height, grid.width), (3, 4));
    assert_eq!(viewport_texts(&grid), ["0123", "abcd", "ijkl"]);
    assert!(grid.lines_above.is_empty() && grid.lines_below.is_empty());
    assert!(grid.viewport.iter().all(|row| row.is_canonical));
    assert!(grid.cursor.y < 3 && grid.cursor.x < 4);
    // Nothing is a piece of a longer line any more, so a wider grid joins nothing.
    grid.change_size(3, 8);
    assert_eq!(viewport_texts(&grid), ["0123", "abcd", "ijkl"]);
}

#[test]
fn crop_to_size_leaves_blanks_where_the_new_size_is_larger() {
    let mut grid = create_grid_with_size_and_raw(3, 4, b"up\r\nabcdef\r\ngh");
    let before = viewport_texts(&grid);
    assert_eq!(before, ["abcd", "ef", "gh"]);
    grid.crop_to_size(5, 10);
    let texts = viewport_texts(&grid);
    assert_eq!(texts[..3], before);
    assert!(texts[3..].iter().all(String::is_empty));
}

#[test]
fn crop_to_size_ends_a_scroll_and_clamps_the_cursors() {
    let lines: Vec<_> = (1..=9).map(|n| n.to_string()).collect();
    let mut grid = create_grid_with_size_and_raw(4, 8, lines.join("\r\n").as_bytes());
    feed_bytes(&mut grid, b"\x1b[4;8H\x1b7");
    grid.move_viewport_up(2);
    let shown = viewport_texts(&grid);
    grid.crop_to_size(2, 3);
    assert_eq!(viewport_texts(&grid), shown[..2]);
    assert!(!grid.is_scrolled);
    assert_eq!((grid.cursor.x, grid.cursor.y), (2, 1));
    let saved = grid.saved_cursor_position.as_ref().unwrap();
    assert_eq!((saved.x, saved.y), (2, 1));
}

#[test]
fn crop_to_size_blanks_a_glyph_across_the_edge_with_its_background() {
    // One wide character, and a cluster joined from several.
    for glyph in ["界", "👩‍👩‍👧"] {
        let content = format!("abc\x1b[44m{glyph}\x1b[mz\r\n界b\x1b[44m{glyph}");
        let mut grid = create_grid_with_size_and_raw(2, 10, content.as_bytes());
        grid.crop_to_size(2, 4);
        let rows = drawn(&mut grid);
        assert_eq!(rows[0][2], ("c".to_owned(), None), "{glyph}");
        assert_eq!(rows[0][3], (" ".to_owned(), BLUE), "{glyph}");
        assert_eq!(rows[1][0].0, "界", "{glyph}");
        assert_eq!(rows[1][3], (" ".to_owned(), BLUE), "{glyph}");
        assert!(grid.viewport.iter().all(|row| row.width() <= 4));
    }
}

#[test]
fn crop_to_size_keeps_row_backgrounds() {
    let mut grid = create_grid_with_size_and_raw(3, 8, b"\x1b[44m\x1b[2J\x1b[Hab");
    let backgrounds: Vec<_> = grid.viewport.iter().map(|row| row.bg_color).collect();
    assert!(backgrounds.contains(&BLUE));
    grid.crop_to_size(2, 4);
    let after: Vec<_> = grid.viewport.iter().map(|row| row.bg_color).collect();
    assert_eq!(after, backgrounds[..2]);
}

/// Watchers saw `crop_to_rect` of the grid before; the crop must not change one cell of it.
#[hegel::test]
fn crop_to_size_draws_what_a_cropped_viewer_was_shown(tc: hegel::TestCase) {
    let (rows, columns) = (6, 14);
    let mut content = String::from("\x1b[?7l");
    for row in 1..=rows {
        content.push_str(&format!("\x1b[{row};1H"));
        let line: Vec<u8> = tc.draw(generators::vecs(generators::integers::<u8>()).max_size(16));
        for seed in line {
            let glyph = ["a", "界", "é", "👍🏽", " ", "b", "語", "👩‍👧"][usize::from(seed % 8)];
            let color = 40 + (seed / 8) % 4;
            content.push_str(&format!("\x1b[{color}m{glyph}"));
        }
        content.push_str("\x1b[m");
    }
    let keep_rows = tc.draw(generators::integers::<usize>().min_value(1).max_value(rows));
    let keep = tc.draw(
        generators::integers::<usize>()
            .min_value(1)
            .max_value(columns),
    );
    let mut grid = create_grid_with_size_and_raw(rows, columns, content.as_bytes());
    grid.render_full_viewport();
    let mut shown = grid.read_changes(0, 0).0;
    let bounds = CellRect {
        x: 0,
        y: 0,
        cols: keep,
        rows: keep_rows,
    };
    crop_to_rect(&mut shown, &mut vec![], &mut vec![], bounds, None);
    grid.crop_to_size(keep_rows, keep);
    assert_eq!(drawn(&mut grid), rows_of(&shown, keep_rows, keep));
}
