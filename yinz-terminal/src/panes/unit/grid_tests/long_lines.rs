//! One very long logical line moving through scrollback and reflow.
//!
//! Scrollback keeps a logical line as one merged `Row` and splits it into display rows only when
//! it comes back into the viewport, so scrolling and resizing merge rows with `Row::append` over
//! and over. `append` takes its column offset from the receiver's cached width, which is what
//! keeps a long line linear rather than quadratic, so these tests check that the merged line
//! keeps its cells, OSC 133 markers, placeholder marks and palette ownership in place, and that
//! no row's cached width goes stale along the way. Scrolls that move many rows split such a line
//! once for the whole move, so they must leave the grid exactly as single-row scrolls do. Nothing
//! here measures time.
use super::*;
use crate::panes::grid::{Osc133MarkerKind, RowsScrolled};
use crate::panes::kitty_test_support::{diacritic, PLACEHOLDER};
use crate::panes::Selection;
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
            assert_eq!(
                cached as usize,
                row.width(),
                "{context}: row {index} width cache"
            );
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

/// A needle the fixtures place across row boundaries of the plain long line, and that nothing
/// else in them spells.
const NEEDLE: &str = "qzq";

/// One plain line of `cells` letters without `q` or `z`, with [`NEEDLE`] written at each of
/// `needles_at`.
fn plain_line(cells: usize, needles_at: &[usize]) -> String {
    let letters: Vec<char> = ('a'..='y').filter(|c| *c != 'q').collect();
    let mut line: Vec<char> = (0..cells).map(|i| letters[i % letters.len()]).collect();
    for &at in needles_at {
        line.splice(at..at + NEEDLE.len(), NEEDLE.chars());
    }
    line.into_iter().collect()
}

/// Text on the short lines that carry an image, so a test can check that each image stays on
/// its line.
const PICTURED: [(u32, &str); 2] = [(1, "pictured above"), (3, "pictured below")];

/// A kitty grid holding an image on a short line, the long fixture line, a plain long line with
/// an image placed partway through it and needles that straddle wrap boundaries, another image
/// on a short line, then short lines. Two calls build identical grids.
fn scrolling_fixture(rows: usize, columns: usize) -> Grid {
    let (mut grid, _store) = new_kitty_grid(rows, columns);
    let mut vte_parser = vte::Parser::new();
    let mut interceptor = KittyApcInterceptor::new();
    let (long, _) = long_line(1200);
    let plain = plain_line(
        columns * 25,
        &[columns * 3 + columns - 1, columns * 20 + columns - 2],
    );
    let (plain_head, plain_tail) = plain.split_at(columns * 11 + 5);
    let image = |id: u32| {
        kitty_apc(
            &format!("a=T,f=24,s=20,v=20,i={id},C=1"),
            &rgb_raster(20, 20),
        )
    };
    let mut content: Vec<u8> = b"top line\r\n".to_vec();
    content.extend(image(PICTURED[0].0));
    content.extend(format!("{}\r\n", PICTURED[0].1).as_bytes());
    content.extend(long.as_bytes());
    content.extend(b"\r\n");
    content.extend(plain_head.as_bytes());
    content.extend(image(2));
    content.extend(plain_tail.as_bytes());
    content.extend(b"\r\n");
    content.extend(image(PICTURED[1].0));
    content.extend(format!("{}\r\n", PICTURED[1].1).as_bytes());
    content.extend(SHORT_LINES.join("\r\n").as_bytes());
    feed_kitty_bytes(&mut grid, &mut vte_parser, &mut interceptor, &content);
    grid
}

#[derive(Debug, PartialEq)]
struct RowState {
    text: String,
    canonical: bool,
    width: usize,
    markers: Vec<(usize, Osc133MarkerKind)>,
    placeholder_columns: Vec<usize>,
    palette_columns: Vec<usize>,
}

fn row_state(row: &Row) -> RowState {
    let width = row.width();
    RowState {
        text: row.columns.iter().map(|cell| cell.character).collect(),
        canonical: row.is_canonical,
        width,
        markers: row
            .osc133_markers
            .iter()
            .map(|marker| (marker.column, marker.kind))
            .collect(),
        placeholder_columns: row
            .placeholder_marks
            .iter()
            .map(|mark| mark.column)
            .collect(),
        palette_columns: (0..width)
            .filter(|&column| row.palettes.at(column).is_some())
            .collect(),
    }
}

/// Everything a scroll moves, for comparing two grids.
#[derive(Debug, PartialEq)]
struct ScrollState {
    lines_above: Vec<RowState>,
    viewport: Vec<RowState>,
    lines_below: Vec<RowState>,
    scrollback_buffer_lines: usize,
    is_scrolled: bool,
    selection: Selection,
    search_selections: Vec<Selection>,
    active_search_selection: Option<Selection>,
    /// Image id, placement id, pixel rectangle and vertical anchor of each kitty placement.
    placements: Vec<(u32, u32, String, String)>,
}

fn scroll_state(grid: &mut Grid) -> ScrollState {
    let placements = grid
        .kitty_placements()
        .iter()
        .map(|placement| {
            (
                placement.image_id,
                placement.placement_id,
                format!("{:?}", placement.display_rect),
                format!("{:?}", placement.vertical_anchor),
            )
        })
        .collect();
    ScrollState {
        lines_above: grid.lines_above.iter().map(row_state).collect(),
        viewport: grid.viewport.iter().map(row_state).collect(),
        lines_below: grid.lines_below.iter().map(row_state).collect(),
        scrollback_buffer_lines: grid.scrollback_buffer_lines,
        is_scrolled: grid.is_scrolled,
        selection: grid.selection,
        search_selections: grid.search_results.selections.clone(),
        active_search_selection: grid.search_results.active,
        placements,
    }
}

/// Each image placed on a short line must sit on the row holding that line's text, wherever
/// the rows are: scrollback, viewport or below it.
fn assert_images_stay_on_their_lines(grid: &mut Grid, context: &str) {
    let cell_height = 20;
    for (image_id, text) in PICTURED {
        let text_row = all_rows(grid)
            .position(|row| row_text(row) == text)
            .unwrap_or_else(|| panic!("{context}: the line {text:?} is gone"));
        let image_row = grid
            .kitty_placements()
            .iter()
            .find(|placement| placement.image_id == image_id)
            .unwrap_or_else(|| panic!("{context}: image {image_id} is gone"))
            .display_rect
            .y
            .div_euclid(cell_height);
        assert_eq!(
            image_row, text_row as isize,
            "{context}: image {image_id} left its line {text:?}"
        );
    }
}

fn assert_same_scroll_state(batched: &mut Grid, stepped: &mut Grid, context: &str) {
    assert_images_stay_on_their_lines(batched, context);
    let (batched, stepped) = (scroll_state(batched), scroll_state(stepped));
    assert!(
        batched == stepped,
        "{context}: a multi-row scroll left the grid unlike single-row scrolls\n\
         batched: {batched:#?}\nstepped: {stepped:#?}"
    );
}

/// Twin grids, each with `needle` set and a finished text selection.
fn scrolling_twins(needle: &str) -> (Grid, Grid) {
    let (rows, columns) = (6, 20);
    let mut twins = [
        scrolling_fixture(rows, columns),
        scrolling_fixture(rows, columns),
    ];
    for grid in &mut twins {
        grid.search_results.needle = needle.to_string();
        grid.selection.start(Position::new(1, 2));
        grid.selection.end(Position::new(3, 4));
    }
    let [batched, stepped] = twins;
    (batched, stepped)
}

/// Page, half-page, prompt and auto-scroll moves and scrolling to the bottom move many rows in
/// one call, which splits each logical line once. They must leave the rows, scrollback count,
/// selections, search results and kitty placements exactly as that many single-row scrolls do.
#[test]
fn multi_row_scrolls_leave_the_grid_as_single_row_scrolls_do() {
    const COUNTS: [usize; 9] = [1, 2, 3, 5, 8, 13, 21, 34, 55];
    for needle in ["", NEEDLE] {
        let (mut batched, mut stepped) = scrolling_twins(needle);
        assert!(
            batched.lines_above.len() >= 3,
            "fixture: lines in scrollback"
        );
        assert_eq!(
            batched.kitty_placement_count(),
            3,
            "fixture: every image placed"
        );
        assert_same_scroll_state(&mut batched, &mut stepped, "printed");

        let mut moves = 0;
        for count in COUNTS.iter().cycle().copied() {
            if batched.lines_above.is_empty() {
                break;
            }
            batched.move_viewport_up(count);
            for _ in 0..count {
                stepped.scroll_up_one_line();
            }
            moves += 1;
            let context = format!("needle {needle:?}, up move {moves} of {count} rows");
            assert_same_scroll_state(&mut batched, &mut stepped, &context);
        }
        assert!(
            moves >= 5,
            "fixture: the scroll up should take several moves"
        );
        assert!(
            stepped.lines_above.is_empty(),
            "needle {needle:?}: both at the top"
        );

        let mut moves = 0;
        for count in COUNTS.iter().rev().cycle().copied() {
            if batched.lines_below.is_empty() {
                break;
            }
            batched.move_viewport_down(count);
            for _ in 0..count {
                stepped.scroll_down_one_line();
            }
            moves += 1;
            let context = format!("needle {needle:?}, down move {moves} of {count} rows");
            assert_same_scroll_state(&mut batched, &mut stepped, &context);
        }
        assert!(
            !batched.is_scrolled,
            "needle {needle:?}: back at the bottom"
        );

        // Scrolling the whole scrollback in one call each way, as scroll-to-top and
        // reset_viewport do.
        let rows_above = batched.scrollback_buffer_lines;
        batched.move_viewport_up(rows_above + 10);
        for _ in 0..rows_above + 10 {
            stepped.scroll_up_one_line();
        }
        assert_same_scroll_state(&mut batched, &mut stepped, "scrolled to the top at once");
        batched.reset_viewport();
        while stepped.is_scrolled {
            stepped.scroll_down_one_line();
        }
        assert_same_scroll_state(&mut batched, &mut stepped, "reset to the bottom at once");
    }
}

/// The scroll a search makes in one call, stopping at the first row that brings a match, the
/// way search used to step a row at a time.
fn step_until_match(grid: &mut Grid, up: bool) -> RowsScrolled {
    let mut scrolled = RowsScrolled::default();
    while !scrolled.found_search_match
        && !(if up {
            grid.lines_above.is_empty()
        } else {
            grid.lines_below.is_empty()
        })
    {
        scrolled.steps += 1;
        scrolled.found_search_match = if up {
            grid.scroll_up_one_line()
        } else {
            grid.scroll_down_one_line()
        };
    }
    scrolled
}

/// A search scrolls row by row until a row brings a match, and back again on a miss. Doing that
/// in one call must stop on the same row, find the same matches, including ones that run on past
/// a wrap boundary into rows still split below the viewport, and leave the same grid.
#[test]
fn searching_through_a_long_line_stops_where_single_row_steps_stop() {
    let (mut batched, mut stepped) = scrolling_twins(NEEDLE);
    for (up, find) in [(true, "first match up"), (true, "second match up")] {
        let scrolled = batched.scroll_up_rows(usize::MAX, true);
        assert_eq!(scrolled, step_until_match(&mut stepped, up), "{find}");
        assert!(scrolled.found_search_match, "{find}: the needle is there");
        let top = row_text(&batched.viewport[0]);
        assert!(
            top.ends_with('q') || top.ends_with("qz"),
            "{find}: the match starts at the end of the top row: {:?}",
            viewport_texts(&batched)
        );
        assert_same_scroll_state(&mut batched, &mut stepped, find);
    }

    let scrolled = batched.scroll_up_rows(usize::MAX, true);
    assert_eq!(scrolled, step_until_match(&mut stepped, true), "miss");
    assert!(!scrolled.found_search_match && batched.lines_above.is_empty());
    assert_same_scroll_state(&mut batched, &mut stepped, "missed up to the top");
    let back = batched.scroll_down_rows(scrolled.steps, false);
    assert_eq!(back.steps, scrolled.steps, "scrolled back as far");
    for _ in 0..scrolled.steps {
        stepped.scroll_down_one_line();
    }
    assert_same_scroll_state(&mut batched, &mut stepped, "scrolled back after the miss");

    batched.move_viewport_up(usize::MAX);
    stepped.move_viewport_up(usize::MAX);
    for find in ["first match down", "second match down"] {
        let scrolled = batched.scroll_down_rows(usize::MAX, true);
        assert_eq!(scrolled, step_until_match(&mut stepped, false), "{find}");
        assert!(scrolled.found_search_match, "{find}: the needle is there");
        let bottom = row_text(batched.viewport.back().unwrap());
        assert!(
            bottom.ends_with('q') || bottom.ends_with("qz"),
            "{find}: the match starts at the end of the bottom row and runs on below it: {:?}",
            viewport_texts(&batched)
        );
        assert_same_scroll_state(&mut batched, &mut stepped, find);
    }
}

/// Search, end to end: searching up from the bottom lands on the last match in one call.
#[test]
fn search_up_finds_a_match_inside_a_long_line() {
    let mut grid = scrolling_fixture(6, 20);
    grid.set_search_string(NEEDLE);
    grid.search_up();
    let active = grid
        .search_results
        .active
        .expect("searching up should find the needle in the plain long line");
    assert!(grid.is_scrolled);
    let top = row_text(&grid.viewport[active.start.line() as usize]);
    assert!(
        top.ends_with("qz"),
        "the active match should start where the needle was written: {:?}",
        viewport_texts(&grid)
    );
}
