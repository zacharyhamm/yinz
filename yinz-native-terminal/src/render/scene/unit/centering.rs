use super::*;
use crate::emulation::color::Paints;
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::selection::Selection;
use crate::render::atlas::GlyphCache;
use crate::render::retained::RetainedScene;
use crate::render::scene::bevel::shades;
use crate::render::scene::tests::cache;
use crate::render::scene::{
    centred, row_places, BlinkPhase, ButtonEdges, CursorOptions, OpacityMode, SceneInputs,
    Transparency,
};
use crate::testing::painter::Painter;
use crate::text::font::{CellMetrics, FontStack};
use yinz_types::structured_render::{
    ButtonCell, GeometryRecord, PaneRect, WireCell, WireColor, ATTR_BOLD,
};

/// Letters in the middle of cells of 20 pixels.
const TEXT: TextSpan = TextSpan { top: 4, height: 12 };
const CELL: u32 = 20;

/// Rows that share a band with `above` and `below` pixels left over.
fn places(rows: usize, pitch: u32, (above, below): (i32, i32)) -> Vec<RowPlace> {
    let crop = (CELL - pitch) / 2;
    let end = rows as i32 * pitch as i32;
    let places = row_places(0..rows, 0, (pitch, crop), -above..end + below, (0, 0));
    centred(places, (pitch, crop), CELL)
}

fn mark(joined: bool, alternate: bool) -> impl Fn(&mut WireCell) {
    move |cell| {
        cell.bg = WireColor::Rgb(1, 2, 3).pack();
        cell.attrs |= ButtonCell {
            pressed: false,
            alternate,
            joined,
        }
        .attrs();
    }
}

/// A button from a row on with these lines.
fn button(painter: &mut Painter, top: usize, col: usize, alternate: bool, lines: &[&str]) {
    for (index, line) in lines.iter().enumerate() {
        painter.styled(top + index, col, line, mark(index > 0, alternate));
    }
}

/// How far each row of one button moves.
fn moves(lines: &[&str], pitch: u32, left_over: (i32, i32)) -> Vec<i32> {
    let rows = lines.len();
    let state = Painter::state(rows, 8, |painter| button(painter, 0, 1, false, lines));
    let centering = Centering::of(&state, &places(rows, pitch, left_over), TEXT);
    (0..rows)
        .map(|row| {
            let down = centering.at(row, 1);
            assert!((1..5).all(|col| centering.at(row, col) == down));
            down
        })
        .collect()
}

/// Rows from the top of a scene, each without this many pixels at the top and bottom of its cells.
fn scene_places(rows: usize, height: u32, crop: u32) -> Vec<RowPlace> {
    let pitch = height - 2 * crop;
    let end = (rows as u32 * pitch) as i32;
    let places = row_places(0..rows, 0, (pitch, crop), 0..end, (0, 0));
    centred(places, (pitch, crop), height)
}

fn refresh(scene: &mut RetainedScene, state: &TerminalState, cache: &mut GlyphCache) {
    refresh_with(scene, state, cache, CursorOptions::default());
}

fn refresh_with(
    scene: &mut RetainedScene,
    state: &TerminalState,
    cache: &mut GlyphCache,
    cursor: CursorOptions,
) {
    scene.refresh(
        SceneInputs {
            state,
            phase: BlinkPhase::On,
            paints: &Paints::default(),
            cursor,
            hovered_link: None,
            preedit: None,
        },
        cache,
    );
}

#[test]
fn lines_move_to_the_middle_of_their_rows() {
    for pitch in [20, 14] {
        let half = pitch as i32 / 2;
        assert_eq!(moves(&[" ab "], pitch, (0, 0)), [0]);
        assert_eq!(moves(&[" ab ", "    "], pitch, (0, 0)), [half; 2]);
        assert_eq!(moves(&[" ab ", " cd "], pitch, (0, 0)), [0; 2]);
        assert_eq!(moves(&["    ", " ab ", "    "], pitch, (0, 0)), [0; 3]);
        assert_eq!(moves(&[" ab ", " cd ", "    "], pitch, (0, 0)), [half; 3]);
        assert_eq!(moves(&["    ", "    "], pitch, (0, 0)), [0; 2]);
    }
}

#[test]
fn pixels_left_over_belong_to_the_button_but_cut_no_letters() {
    assert_eq!(moves(&[" ab "], 20, (6, 0)), [-3]);
    assert_eq!(moves(&[" ab "], 20, (0, 6)), [3]);
    assert_eq!(moves(&[" ab "], 20, (5, 5)), [0]);
    assert_eq!(moves(&[" ab ", "    "], 20, (0, 6)), [13; 2]);
    // Whole rows also show what moves out of them. Others are cut to their own pixels, and have
    // one above and below the letters.
    assert_eq!(moves(&[" ab "], 20, (30, 0)), [-15]);
    assert_eq!(moves(&[" ab "], 14, (30, 0)), [-1]);
    assert_eq!(moves(&[" ab "], 14, (0, 30)), [1]);
}

#[test]
fn touching_buttons_move_on_their_own() {
    let state = Painter::state(2, 8, |painter| {
        button(painter, 0, 0, false, &["ab", "cd"]);
        button(painter, 0, 2, true, &["ef", "  "]);
    });
    let centering = Centering::of(&state, &places(2, CELL, (0, 0)), TEXT);
    let row: Vec<_> = (0..4).map(|col| centering.at(0, col)).collect();
    assert_eq!(row, [0, 0, 10, 10]);
}

#[test]
fn text_beside_the_buttons_stays_in_line_with_them() {
    let state = Painter::state(2, 24, |painter| {
        painter.text(0, 0, "host");
        button(painter, 0, 5, false, &[" ab ", "    "]);
        // A button of one row keeps the text beside it.
        painter.text(0, 14, "keys");
        button(painter, 0, 18, false, &["base"]);
    });
    let centering = Centering::of(&state, &places(2, CELL, (0, 0)), TEXT);
    assert_eq!(centering.at(0, 0), 10);
    assert_eq!(centering.at(0, 6), 10);
    assert_eq!(centering.at(0, 14), 0);
    assert_eq!(centering.at(0, 18), 0);
}

#[test]
fn groups_above_tabs_are_centred_in_their_own_row() {
    let state = Painter::state(3, 16, |painter| {
        painter.text(0, 0, "host");
        button(painter, 0, 5, false, &["work"]);
        button(painter, 1, 0, false, &["tab ", "    "]);
    });
    let centering = Centering::of(&state, &places(3, CELL, (4, 4)), TEXT);
    assert_eq!([0, 5].map(|col| centering.at(0, col)), [-2; 2]);
    assert_eq!(centering.at(1, 0), 12);
}

/// The background of a layout's name, which is not a button.
fn ribbon(cell: &mut WireCell) {
    cell.bg = WireColor::Rgb(9, 8, 7).pack();
}

/// The names and the swap layout with its keys each have two lines, which stay together.
#[test]
fn two_lines_beside_groups_and_tabs_are_centred_in_both() {
    for (rows, above, below) in [(2, 0, 1), (3, 0, 1), (4, 1, 2), (5, 1, 2)] {
        let state = Painter::state(rows, 32, |painter| {
            painter.text(above, 1, "host");
            painter.text(below, 0, "(name)");
            button(painter, 0, 8, false, &["work"]);
            // The tabs are all on the right, so the names have more blank columns beside them.
            let tab: Vec<_> = (1..rows)
                .map(|row| if row == 1 { " tab " } else { "     " })
                .collect();
            button(painter, 1, 16, false, &tab);
            button(painter, 0, 16, false, &["play "]);
            painter.text(above, 24, "keys");
            painter.styled(below, 23, "\u{e0b0}base\u{e0b0}", ribbon);
        });
        let centering = Centering::of(&state, &places(rows, CELL, (4, 4)), TEXT);
        // The arrows of the name are at 23 and 28.
        let lines = [(above, 1), (below, 0), (above, 24)];
        let name = [23, 24, 28].map(|col| (below, col));
        let half = if rows % 2 == 1 { CELL as i32 / 2 } else { 0 };
        for (row, col) in lines.into_iter().chain(name) {
            assert_eq!(centering.at(row, col), half, "{rows} rows, {row}, {col}");
        }
        assert_eq!([8, 16].map(|col| centering.at(0, col)), [-2; 2]);
        let tabs = rows as i32 - 1;
        assert_eq!(centering.at(1, 17), (tabs - 1) * 10 + 2, "{rows} rows");
    }
}

/// Beside tabs alone, in whole rows and in rows closer together.
#[test]
fn a_layouts_name_moves_with_the_lines_beside_the_tabs() {
    for rows in 2..=5 {
        for (pitch, left_over) in [(CELL, (10, 10)), (CELL, (3, 4)), (14, (0, 1))] {
            let above = (rows - 2) / 2;
            let state = Painter::state(rows, 24, |painter| {
                painter.text(above, 0, "host");
                painter.text(above + 1, 0, "name");
                button(painter, 0, 6, false, &vec![" tab "; rows]);
                painter.text(above, 14, "keys");
                painter.styled(above + 1, 14, "\u{e0b0}base\u{e0b0}", ribbon);
            });
            let places = places(rows, pitch, left_over);
            let centering = Centering::of(&state, &places, TEXT);
            let down = centering.at(above, 0);
            for (row, col) in [
                (above + 1, 0),
                (above, 14),
                (above + 1, 14),
                (above + 1, 19),
            ] {
                assert_eq!(centering.at(row, col), down, "{rows} rows, {pitch}");
            }
            let first = places[above].cell + TEXT.top as i32 + down;
            let last = places[above + 1].cell + (TEXT.top + TEXT.height) as i32 + down;
            let gaps = (
                first - places[0].span.start,
                places[rows - 1].span.end - last,
            );
            assert!(
                (gaps.0 - gaps.1).abs() <= 1,
                "{rows} rows, {pitch}: {gaps:?}"
            );
        }
    }
}

/// A color of one line has the bar's around it. One that fills a column is the bar's there, such as
/// that of a lone host name under the pointer.
#[test]
fn a_color_in_one_row_beside_the_buttons_does_not_fill_the_bar() {
    let state = Painter::state(3, 24, |painter| {
        for row in 0..3 {
            painter.styled(row, 0, " host ", ribbon);
        }
        button(painter, 0, 8, false, &[" tab ", "     ", "     "]);
        painter.styled(1, 18, "base", ribbon);
    });
    let faces = faces_in(&state, 0..3);
    assert!((0..3).all(|row| (0..6).all(|col| faces[row][col] == (row, col))));
    assert!((18..22).all(|col| faces[1][col] == (0, col)));
    assert_eq!(faces[2][10], (0, 8));
    // Without buttons these are the rows of another pane, whose colors are its own.
    let state = Painter::state(2, 8, |painter| painter.styled(1, 2, "ls", ribbon));
    assert_eq!(faces_in(&state, 0..2)[1][2], (1, 2));
}

/// A lone host name has its highlight in all rows, which can be more cells than the bar has beside the
/// buttons. In most themes the name of a changed layout has the same color.
#[test]
fn a_highlighted_host_name_does_not_change_the_color_around_a_layouts_name() {
    let highlight = |cell: &mut WireCell| cell.bg = WireColor::Rgb(90, 80, 70).pack();
    let same = |cell: &mut WireCell| ribbon(cell);
    for rows in 2..=4 {
        let below = (rows - 2) / 2 + 1;
        for label in [6, 12, 14, 22, 40] {
            for color in [&highlight as &dyn Fn(&mut WireCell), &same] {
                let (tabs, slot) = (label, label + 12);
                // The slot has 15 columns, and the last one is free.
                let cols = slot + 16;
                let state = Painter::state(rows, cols, |painter| {
                    for row in 0..rows {
                        painter.styled(row, 0, &" ".repeat(label), color);
                    }
                    button(painter, 0, tabs, false, &vec![" tab    +   "; rows]);
                    painter.text(below - 1, slot + 5, "keys");
                    painter.styled(below, slot + 1, " a long name  ", ribbon);
                });
                let faces = faces_in(&state, 0..rows);
                for (row, faces) in faces.iter().enumerate() {
                    let own = |col: &usize| faces[*col] == (row, *col);
                    assert!((0..label).all(|col| own(&col)), "{rows} rows, {label}");
                    let name = slot + 1..slot + 15;
                    let around = |col: usize| {
                        if row == below && name.contains(&col) {
                            (0, col)
                        } else {
                            (row, col)
                        }
                    };
                    assert!(
                        (slot..cols).all(|col| faces[col] == around(col)),
                        "{rows} rows, {label}, {row}: {faces:?}"
                    );
                }
            }
        }
    }
}

/// Above a session name the highlight is only one line's, also if that fills all columns up to the
/// buttons.
#[test]
fn a_highlighted_host_name_above_another_line_is_in_its_own_row() {
    for rows in 2..=4 {
        let above = (rows - 2) / 2;
        let state = Painter::state(rows, 48, |painter| {
            painter.styled(above, 0, " a-long-host-name ", ribbon);
            painter.text(above + 1, 5, "(name)");
            button(painter, 0, 18, false, &vec![" tab    +   "; rows]);
            painter.styled(above + 1, 34, "base", ribbon);
        });
        let faces = faces_in(&state, 0..rows);
        let around = if above == 0 { 1 } else { 0 };
        assert!((0..18).all(|col| faces[above][col] == (around, col)));
        assert!((0..18).all(|col| faces[above + 1][col] == (above + 1, col)));
        assert!((34..38).all(|col| faces[above + 1][col] == (0, col)));
    }
}

/// Such as the second line of a plugin's bar, whose color goes on to the edges of the window.
#[test]
fn a_whole_row_in_another_color_keeps_it() {
    let state = Painter::state(3, 24, |painter| {
        button(painter, 0, 4, false, &[" tab ", "     "]);
        painter.styled(2, 0, &" ".repeat(24), ribbon);
    });
    let faces = faces_in(&state, 0..3);
    assert!((0..24).all(|col| faces[2][col] == (2, col)));
}

#[test]
fn other_panes_and_rows_without_a_slot_do_not_move() {
    let pane = |x, cols| PaneRect {
        x,
        cols,
        rows: 2,
        ..Default::default()
    };
    let state = Painter::state(2, 16, |painter| {
        painter.geometry(&GeometryRecord {
            panes: vec![pane(0, 8), pane(8, 8)],
        });
        button(painter, 0, 0, false, &["tab ", "    "]);
        painter.text(0, 5, "in");
        painter.text(0, 9, "out");
    });
    let slotted = places(2, CELL, (0, 0));
    let centering = Centering::of(&state, &slotted, TEXT);
    assert_eq!([0, 5, 9].map(|col| centering.at(0, col)), [10, 10, 0]);
    let plain = row_places(0..2, 0, (CELL, 0), 0..2 * CELL as i32, (0, 0));
    let centering = Centering::of(&state, &plain, TEXT);
    assert!((0..16).all(|col| centering.at(0, col) == 0));
}

/// The entries of a stack have a border on both sides, which goes on in the entries beside them.
#[test]
fn borders_in_a_single_row_stay() {
    let state = Painter::state(4, 12, |painter| {
        button(painter, 0, 0, false, &[" \u{2502} ab \u{2502} "]);
        button(painter, 1, 0, false, &[" \u{2502} cd \u{2502} "]);
    });
    let centering = Centering::of(&state, &places(2, CELL, (4, 4)), TEXT);
    let moves = |row| [0, 1, 3, 4, 6, 7].map(|col| centering.at(row, col));
    assert_eq!(moves(0), [-2, 0, -2, -2, 0, -2]);
    assert_eq!(moves(1), [2, 0, 2, 2, 0, 2]);
    // In a title over several rows it is a character like any other.
    let state = Painter::state(2, 8, |painter| {
        button(painter, 0, 0, false, &["a\u{2502}b", "   "]);
    });
    let centering = Centering::of(&state, &places(2, CELL, (0, 0)), TEXT);
    assert_eq!([0, 1, 2].map(|col| centering.at(0, col)), [10; 3]);
}

/// A popup or a floating pane can cover only the lower rows of the band.
#[test]
fn text_stays_out_of_a_pane_over_the_rows_below_it() {
    let bar = PaneRect {
        cols: 32,
        rows: 2,
        ..Default::default()
    };
    // The popup's title can be a button, and otherwise it is a part of the border.
    let moves = |popup: Option<usize>, marked: bool| {
        let frame = popup.map(|x| PaneRect {
            x: x as u16,
            y: 1,
            cols: 8,
            rows: 6,
            top: 1,
            bottom: 1,
            left: 1,
            right: 1,
            ..Default::default()
        });
        let state = Painter::state(2, 32, |painter| {
            painter.geometry(&GeometryRecord {
                panes: [bar].into_iter().chain(frame).collect(),
            });
            button(painter, 0, 0, false, &[" ab ", "    "]);
            button(painter, 0, 8, true, &[" title ", "       "]);
            painter.text(0, 16, "beside");
            button(painter, 0, 24, false, &[" cd ", "    "]);
            if let Some(x) = popup {
                painter.styled(1, x, "\u{250c} menu \u{2510}", |cell| {
                    if marked {
                        mark(false, false)(cell);
                    }
                });
            }
        });
        let centering = Centering::of(&state, &places(2, CELL, (0, 6)), TEXT);
        if let Some(x) = popup {
            // The second row is all that a title in it has.
            assert_eq!(centering.at(1, x + 2), if marked { 3 } else { 0 });
        }
        [0..4, 8..15, 16..22, 24..28].map(|cols| {
            let down = centering.at(0, cols.start);
            assert!(cols.into_iter().all(|col| centering.at(0, col) == down));
            down
        })
    };
    assert_eq!(moves(None, false), [13; 4]);
    for marked in [false, true] {
        // Text beside a title that stays does not move either.
        assert_eq!(moves(Some(10), marked), [13, 0, 0, 13]);
        assert_eq!(moves(Some(16), marked), [13, 13, 0, 13]);
    }
}

/// The border of a pane goes on in the rows below the band.
#[test]
fn borders_of_a_pane_stay_beside_titles_in_it() {
    let state = Painter::state(3, 16, |painter| {
        painter.geometry(&GeometryRecord {
            panes: vec![PaneRect {
                cols: 16,
                rows: 3,
                top: 1,
                left: 1,
                right: 1,
                ..Default::default()
            }],
        });
        for row in 1..3 {
            painter.text(row, 0, "\u{2502}");
            painter.text(row, 15, "\u{2502}");
        }
        button(painter, 1, 2, false, &[" ab ", "    "]);
        painter.text(1, 8, "beside");
    });
    let centering = Centering::of(&state, &places(3, CELL, (0, 0)), TEXT);
    let moves = [0, 3, 8, 15].map(|col| centering.at(1, col));
    assert_eq!(moves, [0, 10, 10, 0]);
}

/// The title of a floating stack is on its frame, so what is beside it is another pane's.
#[test]
fn text_beside_a_title_on_a_frame_stays() {
    let state = Painter::state(2, 24, |painter| {
        painter.geometry(&GeometryRecord {
            panes: vec![
                PaneRect {
                    cols: 24,
                    rows: 2,
                    ..Default::default()
                },
                PaneRect {
                    x: 8,
                    cols: 8,
                    rows: 2,
                    top: 1,
                    ..Default::default()
                },
            ],
        });
        painter.text(0, 0, "left");
        button(painter, 0, 8, false, &[" stack  "]);
        painter.text(0, 18, "right");
    });
    let centering = Centering::of(&state, &places(2, CELL, (6, 0)), TEXT);
    assert_eq!([0, 9, 18].map(|col| centering.at(0, col)), [0, -3, 0]);
}

/// Selecting and copying go by the text under the pointer.
#[test]
fn a_pixel_belongs_to_the_text_that_moved_there() {
    let state = Painter::state(3, 16, |painter| {
        button(painter, 0, 0, false, &[" ab ", " cd ", "    "]);
        button(painter, 0, 4, true, &[" ef ", "    ", "    "]);
        painter.text(0, 12, "gh");
    });
    for pitch in [20, 14] {
        let places = places(3, pitch, (0, 0));
        let centering = Centering::of(&state, &places, TEXT);
        let row = |col, y| {
            let own = (y / pitch as i32) as usize;
            centering.text_row(&places, (own, col), y)
        };
        let pitch = pitch as i32;
        // Two lines in three rows are half a row lower.
        for y in 0..3 * pitch {
            let line = ((y - pitch / 2).max(0) / pitch) as usize;
            assert_eq!(row(1, y), line, "{y} of {pitch}");
        }
        // One line is a whole row lower. Above it there is nothing else to point at.
        for y in 0..3 * pitch {
            let line = ((y - pitch).max(0) / pitch) as usize;
            assert_eq!(row(5, y), line, "{y} of {pitch}");
        }
    }
}

/// Text that does not move is where the pointer is.
#[test]
fn a_pixel_without_moved_text_is_in_its_own_row() {
    let state = Painter::state(2, 8, |painter| {
        button(painter, 0, 0, false, &[" ab ", " cd "]);
    });
    let places = places(2, CELL, (4, 4));
    let centering = Centering::of(&state, &places, TEXT);
    for row in 0..2 {
        assert_eq!(centering.text_row(&places, (row, 1), 0), row);
        assert_eq!(centering.text_row(&places, (row, 6), 0), row);
    }
    assert_eq!(centering.text_row(&places, (7, 1), 0), 7);
}

#[test]
fn the_face_of_a_button_is_its_first_cell() {
    let state = Painter::state(3, 9, |painter| {
        button(painter, 0, 0, false, &["abc", "def"]);
        button(painter, 0, 3, true, &["gh", "ij"]);
        // Two buttons that touch only in their first row.
        button(painter, 0, 6, false, &["kl", "m"]);
        button(painter, 1, 7, false, &["n", "o"]);
    });
    let faces = |row| faces_of(&state, row);
    assert_eq!(faces(0), [0, 0, 0, 3, 3, 5, 6, 6, 8].map(|col| (0, col)));
    assert_eq!(
        faces(1),
        [
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 3),
            (0, 3),
            (1, 5),
            (0, 6),
            (1, 7),
            (1, 8)
        ]
    );
    assert_eq!(faces(2)[7], (1, 7));
}

#[test]
fn a_reversed_default_background_is_another_color() {
    let plain = WireCell::BLANK;
    let reversed = WireCell {
        attrs: ATTR_REVERSE,
        ..plain
    };
    assert!(same_background(plain, plain));
    assert!(same_background(reversed, reversed));
    assert!(!same_background(plain, reversed));
    let red = WireColor::Rgb(250, 0, 0).pack();
    let back = WireCell { bg: red, ..plain };
    let front = WireCell {
        fg: red,
        ..reversed
    };
    assert!(same_background(back, front));
}

/// A line that appears moves the others, which are in rows that did not change. It does not depend
/// on whether buttons have edges.
#[test]
fn a_changed_row_moves_the_whole_title() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let places = |rows| scene_places(rows, height, 0);
    for edges in [None, Some(ButtonEdges::default())] {
        let mut state = Painter::state(4, 8, |painter| {
            button(painter, 0, 0, false, &["HE", "  "]);
        });
        let mut scene = RetainedScene::new();
        scene.set_buttons(edges, places(2));
        refresh(&mut scene, &state, &mut cache);
        let tops = |scene: &RetainedScene| -> Vec<i32> {
            scene.rows()[0].glyphs.iter().map(|glyph| glyph.y).collect()
        };
        let one_line = tops(&scene);
        Painter::apply(&mut state, |painter| {
            painter.styled(1, 0, "HE", |cell| {
                mark(true, false)(cell);
                cell.attrs |= ATTR_BOLD;
            });
        });
        scene.mark_row(1);
        refresh(&mut scene, &state, &mut cache);
        assert_eq!(scene.rebuilt_rows(), [0, 1]);
        let two_lines = tops(&scene);
        assert_eq!(one_line.len(), two_lines.len());
        for (one, two) in one_line.iter().zip(&two_lines) {
            assert!((one - two).abs_diff(height as i32 / 2) <= 1);
        }

        // More rows, as after a change of the font size.
        scene.set_buttons(edges, places(3));
        Painter::apply(&mut state, |painter| {
            painter.styled(2, 0, "  ", mark(true, false));
        });
        scene.mark_row(2);
        refresh(&mut scene, &state, &mut cache);
        let mut whole = RetainedScene::new();
        whole.set_buttons(edges, places(3));
        refresh(&mut whole, &state, &mut cache);
        assert_eq!(scene.flatten(), whole.flatten());
        assert_ne!(tops(&scene), two_lines);
    }
}

/// A band gets lower when its font gets larger.
#[test]
fn a_row_that_leaves_the_band_moves_the_title() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let state = Painter::state(4, 8, |painter| {
        button(painter, 0, 0, false, &["HE", "  ", "  "]);
    });
    for edges in [None, Some(ButtonEdges::default())] {
        let mut scene = RetainedScene::new();
        for rows in [3, 2] {
            scene.set_buttons(edges, scene_places(rows, height, 0));
            refresh(&mut scene, &state, &mut cache);
        }
        let mut whole = RetainedScene::new();
        whole.set_buttons(edges, scene_places(2, height, 0));
        refresh(&mut whole, &state, &mut cache);
        assert_eq!(scene.flatten(), whole.flatten());
    }
}

/// What the colors of a row cover beside its cells changes with every pixel of the window's width.
#[test]
fn wider_rows_are_drawn_again_only_for_their_edges() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let state = Painter::state(3, 8, |painter| button(painter, 2, 0, false, &["HE"]));
    for (edges, rebuilt) in [
        (None, vec![]),
        (Some(ButtonEdges::default()), vec![0, 1, 2]),
    ] {
        let mut scene = RetainedScene::new();
        for right in [4, 5] {
            let end = 3 * height as i32;
            scene.set_buttons(edges, row_places(0..3, 0, (height, 0), 0..end, (0, right)));
            refresh(&mut scene, &state, &mut cache);
        }
        assert!(!scene.rebuilt_everything());
        assert_eq!(scene.rebuilt_rows(), rebuilt);
    }
}

/// Rows closer together than cells are drawn on their own, so every row needs its part of a title,
/// even of one that is several rows above.
#[test]
fn every_row_draws_its_part_of_a_title() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let state = Painter::state(6, 4, |painter| {
        button(painter, 0, 0, false, &["H", " ", " ", " ", " ", " "]);
    });
    let places = scene_places(6, height, 3);
    let mut scene = RetainedScene::new();
    scene.set_buttons(None, places.clone());
    refresh(&mut scene, &state, &mut cache);
    let mut shown = vec![];
    for (place, row) in places.iter().zip(scene.rows()) {
        let slot = place.slot.clone().unwrap();
        let up = (place.row as u32 * height) as i32 - place.cell;
        for glyph in &row.glyphs {
            let top = glyph.y - up;
            shown.extend((top..top + glyph.entry.height as i32).filter(|y| slot.contains(y)));
        }
    }
    shown.sort_unstable();
    let letter = &scene.rows()[0].glyphs[0];
    let top = letter.y + places[0].cell;
    assert!(
        top > 2 * (height as i32 - 6),
        "the title is not far enough down"
    );
    let bottom = top + letter.entry.height as i32;
    assert_eq!(shown, (top..bottom).collect::<Vec<_>>());
}

/// Such rows show only a part of a character as high as its cell. All of it would cover the lines
/// beside it once it moves.
#[test]
fn a_block_that_moves_is_as_high_as_its_row() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let state = Painter::state(2, 4, |painter| {
        button(painter, 0, 0, false, &["\u{2588}", " "]);
    });
    for crop in [0, 3] {
        let places = scene_places(2, height, crop);
        let pitch = height - 2 * crop;
        let mut scene = RetainedScene::new();
        scene.set_buttons(None, places.clone());
        refresh(&mut scene, &state, &mut cache);
        let blocks: Vec<_> = places
            .iter()
            .zip(scene.rows())
            .flat_map(|(place, row)| {
                let up = (place.row as u32 * height) as i32 - place.cell;
                let glyphs = row.glyphs.iter();
                glyphs.map(move |glyph| (glyph.y - up, glyph.entry.height))
            })
            .collect();
        let down = Centering::of(&state, &places, cache.text_span()).at(0, 0);
        assert!(down > 0);
        assert!(!blocks.is_empty());
        assert!(
            blocks.iter().all(|block| *block == (down, pitch)),
            "{blocks:?}"
        );
    }
}

/// A block cursor is a color of its cell, which moves. The others are drawn over the text, and also
/// in the next row, whose background would cover them.
#[test]
fn a_cursor_moves_with_the_text() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let paints = Paints::default();
    for (shape, hollow, color) in [
        (CursorShape::Beam, false, paints.beam_cursor()),
        (CursorShape::Underline, false, paints.beam_cursor()),
        (
            CursorShape::Block,
            true,
            paints.cursor_over(paints.foreground),
        ),
    ] {
        let state = Painter::state(2, 4, |painter| {
            button(painter, 0, 0, false, &["HE", "  "]);
            painter.cursor(0, 1, shape);
        });
        let options = CursorOptions {
            hollow,
            ..Default::default()
        };
        let places = scene_places(2, height, 0);
        let down = Centering::of(&state, &places, cache.text_span()).at(0, 1);
        let mut cursors = |places, down| {
            let mut scene = RetainedScene::new();
            scene.set_buttons(None, places);
            refresh_with(&mut scene, &state, &mut cache, options);
            [0, 1].map(|row: usize| -> Vec<_> {
                let rects = scene.rows()[row].rects.iter();
                rects
                    .filter(|rect| rect.color == color)
                    .map(|rect| (rect.x, rect.y - down, rect.width, rect.height))
                    .collect()
            })
        };
        let [still, none] = cursors(vec![], 0);
        assert!(!still.is_empty() && none.is_empty());
        assert_eq!(cursors(places, down), [still.clone(), still], "{shape:?}");
    }
}

/// The window's own color is not drawn where nothing else is, but it is a color on a button.
#[test]
fn the_windows_own_color_shows_on_a_button() {
    let clear = Paints::default().background;
    let own = WireColor::Rgb(clear[0], clear[1], clear[2]).pack();
    let mut cache = cache();
    let CellMetrics { width, height, .. } = cache.metrics();
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 0, "HEHE", |cell| {
            mark(false, false)(cell);
            cell.fg = own;
        });
        // Another client's marker.
        painter.styled(0, 3, " ", |cell| {
            mark(false, false)(cell);
            cell.bg = own;
        });
    });
    // The letters are in the middle of these pixels.
    let text = cache.text_span();
    let below = height as i32 - (text.top + text.height) as i32;
    let span = (text.top as i32 - below).min(0)..height as i32 + (text.top as i32 - below).max(0);
    let places = centred(
        row_places(0..1, 0, (height, 0), span, (0, 0)),
        (height, 0),
        height,
    );
    assert_eq!(Centering::of(&state, &places, text).at(0, 0), 0);
    for (places, shown) in [(places, vec![0, 1, 3]), (vec![], vec![0, 1])] {
        let mut scene = RetainedScene::new();
        scene.set_buttons(None, places);
        scene.set_selection(Some(Selection::at(0, 0).extended_to(0, 1)));
        refresh(&mut scene, &state, &mut cache);
        let rects = scene.rows()[0].rects.iter();
        let own: Vec<_> = rects
            .filter(|rect| rect.color == clear)
            .map(|rect| (rect.x, rect.height))
            .collect();
        let shown: Vec<_> = shown
            .into_iter()
            .map(|col| (col * width as i32, height))
            .collect();
        assert_eq!(own, shown);
    }
}

/// The last of the rows is drawn again for its bottom edge when the row below it changes.
#[test]
fn a_changed_row_below_a_title_leaves_it_in_the_middle() {
    let mut cache = cache();
    let places = scene_places(2, cache.metrics().height, 2);
    let mut state = Painter::state(3, 8, |painter| {
        button(painter, 0, 0, false, &["HE", "  "]);
    });
    let mut scene = RetainedScene::new();
    scene.set_buttons(Some(ButtonEdges::default()), places.clone());
    refresh(&mut scene, &state, &mut cache);
    assert!(!scene.rows()[1].glyphs.is_empty());
    Painter::apply(&mut state, |painter| painter.text(2, 0, "ls"));
    scene.mark_row(2);
    refresh(&mut scene, &state, &mut cache);
    let mut whole = RetainedScene::new();
    whole.set_buttons(Some(ButtonEdges::default()), places);
    refresh(&mut whole, &state, &mut cache);
    assert_eq!(scene.flatten(), whole.flatten());
}

/// Selected text has the color of the button's face, so it shows only on the selection.
#[test]
fn a_selection_moves_with_the_text() {
    const TEXT_COLOR: [u8; 3] = [200, 100, 50];
    let mut cache = cache();
    let height = cache.metrics().height;
    let state = Painter::state(2, 8, |painter| {
        for (row, text) in ["HE", "  "].into_iter().enumerate() {
            painter.styled(row, 0, text, |cell| {
                mark(row > 0, false)(cell);
                cell.fg = WireColor::Rgb(TEXT_COLOR[0], TEXT_COLOR[1], TEXT_COLOR[2]).pack();
            });
        }
    });
    let mut scene = RetainedScene::new();
    scene.set_buttons(None, scene_places(2, height, 0));
    scene.set_selection(Some(Selection::at(0, 0).extended_to(0, 1)));
    refresh(&mut scene, &state, &mut cache);
    let selected: Vec<_> = scene
        .rows()
        .iter()
        .flat_map(|row| &row.rects)
        .filter(|rect| rect.color == TEXT_COLOR && rect.x == 0)
        .map(|rect| (rect.y, rect.height))
        .collect();
    let down = Centering::of(&state, &scene_places(2, height, 0), cache.text_span()).at(0, 0);
    assert!(down > 0);
    let below = height as i32;
    let upper = (down, height - down as u32);
    assert_eq!(selected, [upper, (below, down as u32)]);
}

/// A selection is as high as a cell, so in the pixels left over it can move over the edges.
#[test]
fn edges_are_drawn_over_a_selection_that_moved() {
    let (light, dark) = shades([1, 2, 3]);
    let state = Painter::state(1, 4, |painter| button(painter, 0, 0, false, &["HE"]));
    for size in 9..=20 {
        let mut cache = GlyphCache::new(FontStack::embedded(size as f32).unwrap());
        let CellMetrics { width, height, .. } = cache.metrics();
        for (above, below) in [(1, 0), (0, 1), (1, 1), (2, 2)] {
            let span = -above..height as i32 + below;
            let places = row_places(0..1, 0, (height, 0), span.clone(), (0, 0));
            let mut scene = RetainedScene::new();
            scene.set_buttons(
                Some(ButtonEdges::default()),
                centred(places, (height, 0), height),
            );
            scene.set_selection(Some(Selection::at(0, 0).extended_to(0, 1)));
            refresh(&mut scene, &state, &mut cache);
            let drawn = |y: i32| {
                let mut rects = scene.rows()[0].rects.iter().rev();
                let inside =
                    |start: i32, length: u32, at: i32| (start..start + length as i32).contains(&at);
                rects
                    .find(|rect| {
                        inside(rect.x, rect.width, width as i32 / 2)
                            && inside(rect.y, rect.height, y)
                    })
                    .map(|rect| rect.color)
            };
            if above > 0 {
                assert_eq!(drawn(span.start), Some(light), "{size} points, {span:?}");
            }
            if below > 0 {
                assert_eq!(drawn(span.end - 1), Some(dark), "{size} points, {span:?}");
            }
        }
    }
}

/// What moves away leaves the button's face, and nothing if the window's background shows there.
#[test]
fn a_marker_that_moves_leaves_a_see_through_button_see_through() {
    let marker = [0, 250, 0];
    let mut cache = cache();
    let state = Painter::state(2, 8, |painter| {
        for row in 0..2 {
            let attrs = ButtonCell {
                joined: row > 0,
                ..Default::default()
            }
            .attrs();
            painter.styled(row, 0, "    ", |cell| cell.attrs |= attrs);
            if row == 0 {
                painter.styled(row, 2, " ", |cell| {
                    cell.attrs |= attrs;
                    cell.bg = WireColor::Rgb(marker[0], marker[1], marker[2]).pack();
                });
            }
        }
    });
    let mut scene = RetainedScene::new();
    scene.set_transparency(Transparency {
        opacity: 0.5,
        mode: OpacityMode::Background,
    });
    scene.set_buttons(None, scene_places(2, cache.metrics().height, 0));
    refresh(&mut scene, &state, &mut cache);
    let mut rects = scene.rows().iter().flat_map(|row| &row.rects).peekable();
    assert!(rects.peek().is_some());
    assert!(rects.all(|rect| rect.color == marker));
}

/// They are as high as the row, so moving them would cut them off at one end.
#[test]
fn arrows_at_the_ends_of_a_button_stay() {
    let state = Painter::state(1, 12, |painter| {
        painter.styled(0, 1, "\u{e0b0} a ", mark(false, false));
        painter.text(0, 5, "\u{e0b0}key");
    });
    let centering = Centering::of(&state, &places(1, CELL, (6, 0)), TEXT);
    let row = [1, 2, 3, 4, 5, 6].map(|col| centering.at(0, col));
    assert_eq!(row, [0, -3, -3, -3, 0, -3]);
}
