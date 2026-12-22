//! The part of a grid that a panned view shows, moved to the view's own rectangle.
use super::output_tests::kitty_chunk;
use crate::output::{
    pad_to_rect, pan_to_rect, CharacterChunk, HighlightSelection, RowShift, SixelImageChunk,
};
use crate::panes::terminal_character::{AnsiCode, TerminalCharacter};
use crate::panes::Selection;
use crate::ui::damage::CellRect;
use yinz_types::{data::HighlightLayer, pane_size::SizeInPixels, position::Position};

const CELL: SizeInPixels = SizeInPixels {
    width: 4,
    height: 6,
};

/// The pane's content rect. The grid behind it is larger, with its first cell at (2, 1).
const VIEW: CellRect = CellRect {
    x: 2,
    y: 1,
    cols: 4,
    rows: 2,
};

fn row(text: &str, y: usize) -> CharacterChunk {
    let characters = text.chars().enumerate().map(|(index, character)| {
        let mut character = TerminalCharacter::new(character);
        character
            .styles
            .update(|styles| styles.background = Some(AnsiCode::ColorIndex(index as u8)));
        character
    });
    CharacterChunk::new(characters.collect(), VIEW.x, VIEW.y + y)
}

fn shown(text: &[CharacterChunk]) -> Vec<(usize, usize, String)> {
    text.iter()
        .map(|chunk| {
            let line = chunk.terminal_characters.iter().map(|c| c.character);
            (chunk.x, chunk.y, line.collect())
        })
        .collect()
}

fn pan(text: Vec<CharacterChunk>, offset: (usize, usize)) -> Vec<CharacterChunk> {
    let mut text = text;
    pan_to_rect(&mut text, &mut vec![], &mut vec![], VIEW, offset, None);
    text
}

#[test]
fn pan_crop_moves_the_shown_cells_to_the_view() {
    let rows = || (0..5).map(|y| row(&format!("{y}bcdefgh"), y)).collect();
    let line = |y, text: &str| (VIEW.x, VIEW.y + y, text.to_owned());
    assert_eq!(
        shown(&pan(rows(), (0, 0))),
        [line(0, "0bcd"), line(1, "1bcd")]
    );
    assert_eq!(
        shown(&pan(rows(), (4, 3))),
        [line(0, "efgh"), line(1, "efgh")]
    );
    // A changed run that starts inside the view stays where it was relative to it.
    let mut run = row("xy", 3);
    run.x += 5;
    assert_eq!(
        shown(&pan(vec![run.clone()], (4, 3))),
        [(VIEW.x + 1, VIEW.y, "xy".to_owned())]
    );
    // One that ends before the view, or at its edge, is gone.
    assert!(pan(vec![run], (7, 3)).is_empty());
}

#[test]
fn pan_crop_blanks_cut_glyphs_with_their_background() {
    // Columns: a, 界 on 1 and 2, b, c, 界 on 5 and 6, d.
    let cut = |x| {
        let text = pan(vec![row("a界bc界d", 0)], (x, 0));
        let [chunk] = &text[..] else {
            panic!("one row")
        };
        assert_eq!(chunk.width(), VIEW.cols);
        chunk
            .terminal_characters
            .iter()
            .map(|c| (c.character, c.styles.background))
            .collect::<Vec<_>>()
    };
    let color = |index| Some(AnsiCode::ColorIndex(index));
    // The left edge cuts the first glyph and the right edge the second.
    assert_eq!(
        cut(2),
        [
            (' ', color(1)),
            ('b', color(2)),
            ('c', color(3)),
            (' ', color(4))
        ]
    );
    assert_eq!(cut(3), [('b', color(2)), ('c', color(3)), ('界', color(4))]);
}

#[test]
fn pan_crop_moves_highlights_with_their_cells() {
    let highlight = |from: (usize, usize), to: (usize, usize)| {
        let at = |(x, y): (usize, usize)| Position::new((VIEW.y + y) as i32, (VIEW.x + x) as u16);
        let mut selection = Selection::default();
        selection.start(at(from));
        selection.end(at(to));
        selection
    };
    let highlighted = |selection: Selection, offset| {
        let mut rows: Vec<_> = (0..5).map(|y| row("abcdefgh", y)).collect();
        for row in &mut rows {
            let highlight = HighlightSelection {
                selection,
                bg: Some(AnsiCode::ColorIndex(9)),
                fg: None,
                bold: false,
                italic: false,
                underline: false,
                layer: HighlightLayer::Tool,
            };
            row.add_selection_and_colors(highlight, 0, 0);
        }
        let text = pan(rows, offset);
        text.iter()
            .map(|chunk| {
                (0..chunk.width())
                    .map(|x| {
                        let lit = chunk
                            .selection_and_colors()
                            .iter()
                            .any(|h| h.selection.contains(chunk.y, chunk.x + x));
                        if lit {
                            'x'
                        } else {
                            '.'
                        }
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    // Rows 2 to 4, from column 5 to column 2: the ends are on either side of the view.
    let selection = highlight((5, 2), (2, 4));
    assert_eq!(highlighted(selection, (4, 1)), ["....", ".xxx"]);
    assert_eq!(highlighted(selection, (4, 2)), [".xxx", "xxxx"]);
    // The last row's part ends left of the view.
    assert_eq!(highlighted(selection, (4, 3)), ["xxxx", "...."]);
    assert_eq!(highlighted(selection, (1, 3)), ["xxxx", "x..."]);
    // Drawn upwards, it is the same selection.
    let upwards = highlight((2, 4), (5, 2));
    assert_eq!(highlighted(upwards, (4, 2)), [".xxx", "xxxx"]);
}

#[test]
fn pan_crop_moves_and_cuts_images() {
    let sixel = |cell_x, cell_y| SixelImageChunk {
        drawn_size: None,
        cell_x,
        cell_y,
        sixel_image_pixel_x: 0,
        sixel_image_pixel_y: 0,
        sixel_image_pixel_width: 3 * CELL.width,
        sixel_image_pixel_height: 2 * CELL.height,
        sixel_image_id: 1,
    };
    // The view shows columns 5 to 8 and rows 3 to 4: one image is cut at its top left, one at
    // its bottom right, and one lies left of the view.
    let mut sixels = vec![sixel(4, 2), sixel(7, 4), sixel(2, 3)];
    let mut kitty = vec![kitty_chunk(1, 1, 4, 2), kitty_chunk(1, 2, 7, 4)];
    pan_to_rect(
        &mut vec![],
        &mut sixels,
        &mut kitty,
        VIEW,
        (3, 2),
        Some(CELL),
    );
    let part = |c: &SixelImageChunk| {
        (
            (c.cell_x, c.cell_y),
            (
                c.sixel_image_pixel_x / CELL.width,
                c.sixel_image_pixel_y / CELL.height,
            ),
            (
                c.sixel_image_pixel_width / CELL.width,
                c.sixel_image_pixel_height / CELL.height,
            ),
        )
    };
    assert_eq!(
        sixels.iter().map(part).collect::<Vec<_>>(),
        [((2, 1), (1, 1), (2, 1)), ((4, 2), (0, 0), (2, 1))]
    );
    let at: Vec<_> = kitty.iter().map(|c| (c.cell_x, c.cell_y)).collect();
    assert_eq!(at, [(2, 1), (4, 2)]);
    assert!(kitty[0].source_px_x > 0 && kitty[0].source_px_y > 0);
    assert_eq!((kitty[1].source_px_x, kitty[1].source_px_y), (0, 0));
}

#[test]
fn pan_crop_pads_what_the_grid_does_not_reach() {
    let grid = || {
        let mut text = vec![row("ab", 0)];
        text[0].row_shift = Some(RowShift {
            x: 2,
            top: 1,
            width: 2,
            height: 1,
            lines: 1,
            moved: true,
        });
        text
    };
    let line = |x, y, text: &str| (VIEW.x + x, VIEW.y + y, text.to_owned());
    let mut whole = grid();
    pad_to_rect(&mut whole, VIEW, (2, 1), true);
    let expected = [line(0, 0, "ab"), line(2, 0, "  "), line(0, 1, "    ")];
    assert_eq!(shown(&whole), expected);
    assert!(whole[1..].iter().all(|blank| blank.row_shift.is_none()));
    // A partial render holds only changed rows, and no row below the grid ever changes.
    let mut partial = grid();
    pad_to_rect(&mut partial, VIEW, (2, 1), false);
    assert_eq!(shown(&partial), expected[..2]);
    // A grid at least as large as the view needs none.
    let mut full = grid();
    pad_to_rect(&mut full, VIEW, (9, 9), true);
    assert_eq!(full.len(), 1);
}
