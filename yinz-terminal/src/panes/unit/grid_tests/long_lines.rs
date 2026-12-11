//! One very long logical line moving through scrollback and reflow.
//!
//! Scrollback keeps a logical line as one merged `Row` and splits it into display rows only when
//! it comes back into the viewport, so scrolling and resizing merge rows with `Row::append` over
//! and over. `append` takes its column offset from the receiver's cached width, which is what
//! keeps a long line linear rather than quadratic, so these tests check that the merged line
//! keeps its cells, OSC 133 markers, placeholder marks and palette ownership in place, and that
//! no row's cached width goes stale along the way. Nothing here measures time.
use super::*;
use crate::panes::grid::Osc133MarkerKind;
use crate::panes::kitty_test_support::{diacritic, PLACEHOLDER};
use yinz_types::agent::theme::*;

const WIDE: [char; 2] = ['你', '界'];
const SHORT_LINES: [&str; 3] = ["one", "two", "three"];

/// What the long line is expected to hold, laid out in terminal columns.
struct Expected {
    /// Each cell's character and width, in order.
    cells: Vec<(char, usize)>,
    marker_column: usize,
    placeholder_column: usize,
    /// The columns written while an agent palette was active.
    palette_columns: std::ops::Range<usize>,
}

impl Expected {
    fn width(&self) -> usize {
        self.cells.iter().map(|(_, width)| width).sum()
    }

    /// The display rows the line wraps into at `columns`: a cell that would overflow the row,
    /// such as a wide character in the last column, starts the next one. Both printing and
    /// `split_to_rows_of_length` follow that rule.
    fn wrapped(&self, columns: usize) -> Vec<String> {
        let mut rows = vec![String::new()];
        let mut row_width = 0;
        for &(character, width) in &self.cells {
            if row_width + width > columns {
                rows.push(String::new());
                row_width = 0;
            }
            rows.last_mut().unwrap().push(character);
            row_width += width;
        }
        rows
    }
}

fn snapshot() -> AgentThemeSnapshot {
    AgentThemeSnapshot {
        version: SNAPSHOT_VERSION,
        provider: "claude".into(),
        provider_version: "fixture".into(),
        theme: "fixture".into(),
        provenance: vec![],
        availability: Availability::Available,
        collisions: vec![],
        definitions: vec![],
    }
}

fn theme_event(id: &str, snapshot: Option<AgentThemeSnapshot>) -> String {
    let event = AgentThemeEvent {
        version: EVENT_VERSION,
        launch_id: id.into(),
        snapshot,
    };
    let encoded = BASE64_ENCODER.encode(serde_json::to_vec(&event).unwrap());
    format!("\x1b]777;yinz-agent-theme;{encoded}\x1b\\")
}

/// About `cell_target` cells of ASCII runs of varying length broken up by wide characters, so
/// some wide characters fall on a wrap boundary at any width. An OSC 133 marker, a kitty
/// placeholder cell with a mark, and a stretch of agent-palette output sit in the middle.
fn long_line(cell_target: usize) -> (String, Expected) {
    let alphabet: Vec<char> = ('a'..='z').chain('A'..='Z').collect();
    let mut bytes = String::new();
    let mut cells = vec![];
    let mut width = 0;
    let marker_at = cell_target * 2 / 5;
    let placeholder_at = cell_target / 2;
    let palette_from = cell_target / 3;
    let palette_to = cell_target * 2 / 3;
    let (mut marker_column, mut placeholder_column) = (None, None);
    let (mut palette_start, mut palette_end) = (None, None);
    let mut run = 0;
    while cells.len() < cell_target {
        if palette_start.is_none() && cells.len() >= palette_from {
            bytes.push_str(&theme_event("long-line", Some(snapshot())));
            palette_start = Some(width);
        }
        if palette_end.is_none() && cells.len() >= palette_to {
            bytes.push_str(&theme_event("long-line", None));
            palette_end = Some(width);
        }
        if marker_column.is_none() && cells.len() >= marker_at {
            bytes.push_str("\x1b]133;B\x07");
            marker_column = Some(width);
        }
        if placeholder_column.is_none() && cells.len() >= placeholder_at {
            bytes.push(PLACEHOLDER);
            bytes.push(diacritic(3));
            cells.push((PLACEHOLDER, 1));
            placeholder_column = Some(width);
            width += 1;
            continue;
        }
        for index in 0..(run * 7 % 23) + 1 {
            let character = alphabet[(run + index) % alphabet.len()];
            bytes.push(character);
            cells.push((character, 1));
            width += 1;
        }
        let wide = WIDE[run % WIDE.len()];
        bytes.push(wide);
        cells.push((wide, 2));
        width += 2;
        run += 1;
    }
    let expected = Expected {
        cells,
        marker_column: marker_column.unwrap(),
        placeholder_column: placeholder_column.unwrap(),
        palette_columns: palette_start.unwrap()..palette_end.unwrap(),
    };
    (bytes, expected)
}

fn grid_with_long_line(rows: usize, columns: usize, cell_target: usize) -> (Grid, Expected) {
    let (line, expected) = long_line(cell_target);
    let content = format!("{line}\r\n{}", SHORT_LINES.join("\r\n"));
    let grid = create_grid_with_size_and_raw(rows, columns, content.as_bytes());
    (grid, expected)
}

/// Every row the grid holds, top to bottom: scrollback, viewport, then the rows scrolled below.
fn all_rows(grid: &Grid) -> impl Iterator<Item = &Row> {
    grid.lines_above
        .iter()
        .chain(grid.viewport.iter())
        .chain(grid.lines_below.iter())
}

/// The first logical line, rebuilt from its rows without `Row::append`: each row's cells,
/// markers, marks and palettes, offset by the freshly measured width of the rows before it.
struct Rebuilt {
    cells: Vec<(char, usize)>,
    markers: Vec<(usize, Osc133MarkerKind)>,
    placeholder_columns: Vec<usize>,
    palette_columns: Vec<usize>,
}

fn rebuild_first_logical_line(grid: &Grid) -> Rebuilt {
    let mut rebuilt = Rebuilt {
        cells: vec![],
        markers: vec![],
        placeholder_columns: vec![],
        palette_columns: vec![],
    };
    let mut offset = 0;
    for (index, row) in all_rows(grid).enumerate() {
        if index > 0 && row.is_canonical {
            break;
        }
        assert!(
            index > 0 || row.is_canonical,
            "the long line should start canonical"
        );
        rebuilt.cells.extend(
            row.columns
                .iter()
                .map(|cell| (cell.character, cell.width())),
        );
        rebuilt.markers.extend(
            row.osc133_markers
                .iter()
                .map(|marker| (marker.column + offset, marker.kind)),
        );
        rebuilt.placeholder_columns.extend(
            row.placeholder_marks
                .iter()
                .map(|mark| mark.column + offset),
        );
        let width = row.width();
        rebuilt.palette_columns.extend(
            (0..width)
                .filter(|&column| row.palettes.at(column).is_some())
                .map(|column| column + offset),
        );
        offset += width;
    }
    rebuilt
}

fn assert_long_line_intact(grid: &Grid, expected: &Expected, context: &str) {
    let rebuilt = rebuild_first_logical_line(grid);
    assert!(
        rebuilt.cells == expected.cells,
        "{context}: the long line's cells changed"
    );
    assert_eq!(
        rebuilt.markers,
        vec![(expected.marker_column, Osc133MarkerKind::Input)],
        "{context}: OSC 133 marker"
    );
    assert_eq!(
        rebuilt.placeholder_columns,
        vec![expected.placeholder_column],
        "{context}: placeholder mark"
    );
    assert!(
        rebuilt.palette_columns == expected.palette_columns.clone().collect::<Vec<_>>(),
        "{context}: palette ownership moved: got {} cols {:?}..{:?}, expected {:?}",
        rebuilt.palette_columns.len(),
        rebuilt.palette_columns.first(),
        rebuilt.palette_columns.last(),
        expected.palette_columns
    );
}

/// No row's populated cache may disagree with a fresh scan of its cells.
fn assert_width_caches_are_honest(grid: &Grid, context: &str) {
    for (index, row) in all_rows(grid).enumerate() {
        if let Some(cached) = row.width {
            assert_eq!(cached, row.width(), "{context}: row {index} width cache");
        }
        if let Some(cached) = row.all_single_width {
            assert_eq!(
                cached,
                row.columns.iter().all(|cell| cell.width() == 1),
                "{context}: row {index} all_single_width cache"
            );
        }
    }
}

/// The viewport, with `scrolled` display rows of the long line above the bottom position.
fn assert_viewport_at(grid: &Grid, display_rows: &[String], scrolled: usize, context: &str) {
    let height = grid.viewport.len();
    let bottom = display_rows.len() - height;
    let top = bottom - scrolled;
    assert_eq!(
        viewport_texts(grid),
        display_rows[top..top + height].to_vec(),
        "{context}: viewport after scrolling {scrolled} rows up"
    );
}

#[test]
fn scrolling_through_a_long_line_keeps_it_intact() {
    let (columns, height) = (20, 5);
    let (mut grid, expected) = grid_with_long_line(height, columns, 3000);
    let wrapped = expected.wrapped(columns);
    assert!(
        wrapped.iter().any(|row| row
            .chars()
            .map(|c| if WIDE.contains(&c) { 2 } else { 1 })
            .sum::<usize>()
            == columns - 1),
        "fixture should put a wide character on a wrap boundary"
    );
    assert!(expected.width() > columns * 100);
    let display_rows: Vec<String> = wrapped
        .iter()
        .cloned()
        .chain(SHORT_LINES.iter().map(|line| line.to_string()))
        .collect();
    let rows_above_at_bottom = display_rows.len() - height;

    assert_eq!(grid.scrollback_buffer_lines, rows_above_at_bottom);
    assert_viewport_at(&grid, &display_rows, 0, "printed");
    assert_long_line_intact(&grid, &expected, "printed");
    assert_width_caches_are_honest(&grid, "printed");
    assert!(
        grid.lines_above.back().unwrap().width.is_some(),
        "merging the wrapped rows into scrollback should leave the merged width cached"
    );

    for scrolled in 1..=rows_above_at_bottom {
        // The return value reports search matches, not movement.
        grid.scroll_up_one_line();
        let context = format!("scrolled up {scrolled}");
        assert_viewport_at(&grid, &display_rows, scrolled, &context);
        assert_eq!(
            grid.scrollback_buffer_lines,
            rows_above_at_bottom - scrolled,
            "{context}"
        );
        assert_width_caches_are_honest(&grid, &context);
        if scrolled % 37 == 0 || scrolled == rows_above_at_bottom {
            assert_long_line_intact(&grid, &expected, &context);
        }
    }
    assert!(grid.lines_above.is_empty());
    grid.scroll_up_one_line();
    assert_viewport_at(
        &grid,
        &display_rows,
        rows_above_at_bottom,
        "already at the top",
    );

    for scrolled in (0..rows_above_at_bottom).rev() {
        grid.scroll_down_one_line();
        let context = format!("scrolled back down to {scrolled}");
        assert_viewport_at(&grid, &display_rows, scrolled, &context);
        assert_width_caches_are_honest(&grid, &context);
        if scrolled % 37 == 0 {
            assert_long_line_intact(&grid, &expected, &context);
        }
    }
    assert!(grid.lines_below.is_empty());
    assert_eq!(grid.scrollback_buffer_lines, rows_above_at_bottom);
    assert_long_line_intact(&grid, &expected, "back at the bottom");
}

/// Resizing merges the line's viewport rows back onto it with `Row::append` directly: onto the
/// scrollback part when the line started above the viewport, or onto its first viewport row when
/// the whole line is visible. Both receivers have warm width caches by then.
#[test]
fn reflowing_a_long_line_keeps_it_intact() {
    // (rows, cells): one line that mostly sits in scrollback, and one the viewport holds whole
    for (height, cell_target) in [(5, 3000), (12, 70)] {
        let (mut grid, expected) = grid_with_long_line(height, 20, cell_target);
        let fits = cell_target < 100;
        assert_eq!(
            grid.lines_above.is_empty(),
            fits,
            "fixture: the short line should fit the viewport and the long one should not"
        );
        for columns in [13, 31, 20, 7, 20] {
            let context = format!("{cell_target} cells reflowed to {columns} columns");
            grid.change_size(height, columns);
            let display_rows: Vec<String> = expected
                .wrapped(columns)
                .into_iter()
                .chain(SHORT_LINES.iter().map(|line| line.to_string()))
                .collect();
            let shown = display_rows.len().min(height);
            assert_eq!(
                viewport_texts(&grid)[..shown],
                display_rows[display_rows.len() - shown..],
                "{context}: viewport"
            );
            assert_long_line_intact(&grid, &expected, &context);
            assert_width_caches_are_honest(&grid, &context);
        }
    }
}
