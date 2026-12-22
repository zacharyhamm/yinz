use super::*;
use crate::emulation::color::Paints;
use crate::emulation::selection::Selection;
use crate::render::atlas::GlyphCache;
use crate::render::retained::RetainedScene;
use crate::render::scene::tests::cache;
use crate::render::scene::{
    centred, row_places, BlinkPhase, CursorOptions, OpacityMode, SceneInputs, Transparency,
};
use crate::testing::painter::Painter;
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
    centred(places, (pitch, crop))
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
            assert_eq!(centering.moves_row(row), down != 0);
            down
        })
        .collect()
}

/// Rows from the top of a scene, each without this many pixels at the top and bottom of its cells.
fn scene_places(rows: usize, height: u32, crop: u32) -> Vec<RowPlace> {
    let pitch = height - 2 * crop;
    let end = (rows as u32 * pitch) as i32;
    let places = row_places(0..rows, 0, (pitch, crop), 0..end, (0, 0));
    centred(places, (pitch, crop))
}

fn refresh(scene: &mut RetainedScene, state: &TerminalState, cache: &mut GlyphCache) {
    scene.refresh(
        SceneInputs {
            state,
            phase: BlinkPhase::On,
            paints: &Paints::default(),
            cursor: CursorOptions::default(),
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
    // A row has 4 pixels above and below its letters.
    assert_eq!(moves(&[" ab "], 20, (6, 0)), [-3]);
    assert_eq!(moves(&[" ab "], 20, (0, 6)), [3]);
    assert_eq!(moves(&[" ab "], 20, (30, 0)), [-4]);
    assert_eq!(moves(&[" ab "], 20, (5, 5)), [0]);
    assert_eq!(moves(&[" ab ", "    "], 20, (0, 6)), [13; 2]);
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
    assert!((0..2).all(|row| !centering.moves_row(row)));
}

/// A line that appears moves the others, which are in rows that did not change. It does not depend
/// on whether buttons have edges.
#[test]
fn a_changed_row_moves_the_whole_title() {
    let mut cache = cache();
    let height = cache.metrics().height;
    let places = |rows| scene_places(rows, height, 0);
    for edges in [false, true] {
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

/// The last of the rows is drawn again for its bottom edge when the row below it changes.
#[test]
fn a_changed_row_below_a_title_leaves_it_in_the_middle() {
    let mut cache = cache();
    let places = scene_places(2, cache.metrics().height, 2);
    let mut state = Painter::state(3, 8, |painter| {
        button(painter, 0, 0, false, &["HE", "  "]);
    });
    let mut scene = RetainedScene::new();
    scene.set_buttons(true, places.clone());
    refresh(&mut scene, &state, &mut cache);
    assert!(!scene.rows()[1].glyphs.is_empty());
    Painter::apply(&mut state, |painter| painter.text(2, 0, "ls"));
    scene.mark_row(2);
    refresh(&mut scene, &state, &mut cache);
    let mut whole = RetainedScene::new();
    whole.set_buttons(true, places);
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
    scene.set_buttons(false, scene_places(2, height, 0));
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
    scene.set_buttons(false, scene_places(2, cache.metrics().height, 0));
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
