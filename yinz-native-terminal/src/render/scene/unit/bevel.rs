use super::*;
use crate::render::atlas::GlyphCache;
use crate::render::retained::RetainedScene;
use crate::render::scene::test_helpers::build;
use crate::render::scene::tests::cache;
use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
use crate::testing::painter::Painter;
use yinz_types::input::native_terminal::ButtonDepth;
use yinz_types::structured_render::{ButtonCell, WireCell, WireColor};

const FACE: Srgb = [100, 120, 140];
const RAISED: ButtonCell = ButtonCell {
    pressed: false,
    alternate: false,
    joined: false,
};
const PRESSED: ButtonCell = ButtonCell {
    pressed: true,
    ..RAISED
};
const NEXT: ButtonCell = ButtonCell {
    alternate: true,
    ..RAISED
};
const JOINED: ButtonCell = ButtonCell {
    joined: true,
    ..RAISED
};

fn face(mark: ButtonCell) -> impl Fn(&mut WireCell) {
    move |cell| {
        cell.bg = WireColor::Rgb(FACE[0], FACE[1], FACE[2]).pack();
        cell.attrs |= mark.attrs();
    }
}

fn metrics() -> CellMetrics {
    cache().metrics()
}

/// The default edges of placed rows, or of whole cells without places.
fn edges(state: &TerminalState, places: Option<Vec<RowPlace>>) -> Vec<Rect> {
    edges_of(state, ButtonEdges::default(), places)
}

fn edges_of(state: &TerminalState, edges: ButtonEdges, places: Option<Vec<RowPlace>>) -> Vec<Rect> {
    let metrics = metrics();
    let whole = || {
        let height = metrics.height as i32;
        let rows = state.size().rows;
        row_places(
            0..rows,
            0,
            (metrics.height, 0),
            0..rows as i32 * height,
            (0, 0),
        )
    };
    placed_edges(
        state,
        &Paints::default(),
        metrics,
        edges,
        &places.unwrap_or_else(whole),
    )
}

fn rect(x: i32, y: i32, width: u32, height: u32, color: Srgb) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
        color,
    }
}

/// The four edges of a button over these pixels: top, left, bottom and right.
fn frame(x: i32, y: i32, width: u32, height: u32, (upper, lower): (Srgb, Srgb)) -> [Rect; 4] {
    let stroke = metrics().stroke;
    let (right, bottom) = (x + (width - stroke) as i32, y + (height - stroke) as i32);
    [
        rect(x, y, width, stroke, upper),
        rect(x, y, stroke, height, upper),
        rect(x, bottom, width, stroke, lower),
        rect(right, y, stroke, height, lower),
    ]
}

fn assert_same(mut actual: Vec<Rect>, mut expected: Vec<Rect>) {
    let key = |rect: &Rect| (rect.y, rect.x, rect.width, rect.height);
    actual.sort_by_key(key);
    expected.sort_by_key(key);
    assert_eq!(actual, expected);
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
fn shades_stand_out_from_every_face() {
    assert_eq!(shades(FACE), ([177, 187, 197], [60, 72, 84]));
    // Both shades of black are lighter, and both of white darker.
    assert_eq!(shades([0; 3]), ([127; 3], [63; 3]));
    assert_eq!(shades([255; 3]), ([229; 3], [153; 3]));
    for level in 0..=255u8 {
        let (light, dark) = shades([level; 3]);
        assert!(light[0] > dark[0], "{level}");
        assert!(light[0].abs_diff(level) >= 10, "{level}: {light:?}");
        assert!(dark[0].abs_diff(level) >= 10, "{level}: {dark:?}");
    }
}

#[test]
fn raised_and_pressed_buttons_have_opposite_edges() {
    let CellMetrics { width, height, .. } = metrics();
    let (light, dark) = shades(FACE);
    for (mark, colors) in [(RAISED, (light, dark)), (PRESSED, (dark, light))] {
        let state = Painter::state(1, 8, |painter| painter.styled(0, 2, " ab ", face(mark)));
        let button = frame(2 * width as i32, 0, 4 * width, height, colors);
        assert_same(edges(&state, None), button.to_vec());
    }
}

#[test]
fn touching_buttons_keep_their_own_edges() {
    let CellMetrics { width, height, .. } = metrics();
    let state = Painter::state(1, 6, |painter| {
        painter.styled(0, 0, "abc", face(RAISED));
        painter.styled(0, 3, "def", face(NEXT));
    });
    let edges = edges(&state, None);
    let stroke = metrics().stroke;
    let (light, dark) = shades(FACE);
    let between = 3 * width as i32;
    assert!(edges.contains(&rect(between - stroke as i32, 0, stroke, height, dark)));
    assert!(edges.contains(&rect(between, 0, stroke, height, light)));
}

#[test]
fn an_arrow_replaces_the_edge_on_its_side() {
    let CellMetrics {
        width,
        height,
        stroke,
        ..
    } = metrics();
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 1, "\u{e0b0} a ", face(RAISED));
        painter.text(0, 5, "\u{e0b0}");
    });
    let (light, dark) = shades(FACE);
    let (x, bottom) = (width as i32, (height - stroke) as i32);
    assert_same(
        edges(&state, None),
        vec![
            rect(x, 0, 4 * width, stroke, light),
            rect(x, bottom, 4 * width, stroke, dark),
        ],
    );
}

#[test]
fn an_arrow_that_does_not_end_the_button_leaves_the_edge() {
    let CellMetrics { width, height, .. } = metrics();
    let (light, dark) = shades(FACE);
    // A tab below its group hides its first arrow.
    let hidden = Painter::state(1, 4, |painter| {
        painter.styled(0, 0, "\u{e0b0}a", |cell| {
            face(RAISED)(cell);
            cell.fg = cell.bg;
        });
    });
    let button = frame(0, 0, 2 * width, height, (light, dark));
    assert_same(edges(&hidden, None), button.to_vec());

    // The arrow of the next button is on that button's face.
    let touching = Painter::state(1, 6, |painter| {
        painter.styled(0, 0, "ab", face(PRESSED));
        painter.styled(0, 2, "\u{e0b0}c", face(NEXT));
    });
    let edges = edges(&touching, None);
    let stroke = metrics().stroke;
    let between = 2 * width as i32;
    assert!(edges.contains(&rect(between - stroke as i32, 0, stroke, height, light)));
    assert!(!edges.contains(&rect(between, 0, stroke, height, light)));
}

#[test]
fn only_rows_that_continue_into_margins_are_placed() {
    let metrics = metrics();
    let height = metrics.height as i32;
    let size = TermSize { rows: 4, cols: 3 };
    let spans = |first, (left, top, right, bottom)| -> Vec<_> {
        let margins = Margins {
            left,
            top,
            right,
            bottom,
        };
        margin_places(size, first, metrics, margins)
            .into_iter()
            .map(|place| {
                assert_eq!(place.cell, place.row as i32 * height);
                assert_eq!((place.left, place.right), (left, right as i32));
                (place.row, place.span)
            })
            .collect()
    };
    let end = 4 * height;
    assert_eq!(spans(0, (0, 0, 0, 0)), []);
    assert_eq!(
        spans(0, (0, 5, 0, 7)),
        [(0, -5..height), (3, 3 * height..end + 7)]
    );
    assert_eq!(spans(1, (0, 5, 0, 7)), [(3, 3 * height..end + 7)]);
    assert_eq!(spans(1, (2, 5, 0, 0)).len(), 3);
    assert_eq!(spans(4, (2, 5, 3, 7)), []);
}

#[test]
fn joined_rows_are_one_button_where_the_window_places_them() {
    let CellMetrics {
        width,
        height,
        stroke,
        ..
    } = metrics();
    let state = Painter::state(3, 4, |painter| {
        painter.styled(0, 0, "ab", face(RAISED));
        painter.styled(1, 0, "cd", face(JOINED));
        // A button right below is another one.
        painter.styled(2, 0, "ef", face(RAISED));
    });
    let (light, dark) = shades(FACE);
    // Rows 4 pixels closer than cells, in a strip that is 3 pixels higher on both sides.
    let pitch = height - 4;
    let end = 3 + 2 * pitch as i32 + 3;
    let places = row_places(0..2, 3, (pitch, 2), 0..end, (5, 7));
    assert_eq!(
        (places[0].cell, places[0].span.clone()),
        (1, 0..3 + pitch as i32)
    );
    assert_eq!(
        (places[1].cell, places[1].span.clone()),
        (1 + pitch as i32, 3 + pitch as i32..end)
    );
    let middle = 3 + pitch;
    let right = (2 * width - stroke) as i32;
    assert_same(
        edges(&state, Some(places)),
        vec![
            rect(-5, 0, 2 * width + 5, stroke, light),
            rect(-5, 0, stroke, middle, light),
            rect(right, 0, stroke, middle, dark),
            rect(-5, middle as i32, stroke, end as u32 - middle, light),
            rect(right, middle as i32, stroke, end as u32 - middle, dark),
            rect(-5, end - stroke as i32, 2 * width + 5, stroke, dark),
        ],
    );
}

#[test]
fn a_scene_draws_edges_only_if_asked_and_where_its_rows_are_placed() {
    let mut cache = cache();
    let state = Painter::state(2, 6, |painter| {
        painter.styled(0, 0, " tab ", face(RAISED));
    });
    let mut scene = RetainedScene::new();
    refresh(&mut scene, &state, &mut cache);
    let flat = build(&state, &mut cache);
    assert_eq!(scene.flatten(), flat);

    scene.set_buttons(Some(ButtonEdges::default()), vec![]);
    refresh(&mut scene, &state, &mut cache);
    let bevelled = scene.flatten();
    assert_eq!(bevelled.glyphs, flat.glyphs);
    assert_eq!(bevelled.rects[..flat.rects.len()], flat.rects);
    assert_same(
        bevelled.rects[flat.rects.len()..].to_vec(),
        edges(&state, None),
    );

    // Edges that the window crops cells to are inside them, relative to the row's own cells.
    let CellMetrics {
        width,
        height,
        stroke,
        ..
    } = metrics();
    let colors = shades(FACE);
    let cropped = row_places(0..1, 10, (height - 4, 2), 10..6 + height as i32, (0, 0));
    scene.set_buttons(Some(ButtonEdges::default()), cropped);
    refresh(&mut scene, &state, &mut cache);
    assert!(!scene.rebuilt_everything());
    assert_eq!(scene.rebuilt_rows(), [0]);
    assert_same(
        scene.flatten().rects[flat.rects.len()..].to_vec(),
        frame(0, 2, 5 * width, height - 4, colors).to_vec(),
    );

    // Edges beyond the cells are not the row's to draw, because no title moves there.
    let stretched = row_places(0..1, 10, (height, 0), 4..height as i32 + 20, (3, 3));
    scene.set_buttons(Some(ButtonEdges::default()), stretched);
    refresh(&mut scene, &state, &mut cache);
    let right = (5 * width - stroke) as i32;
    assert_same(
        scene.flatten().rects[flat.rects.len()..].to_vec(),
        vec![rect(right, 0, stroke, height, colors.1)],
    );

    scene.set_buttons(None, vec![]);
    refresh(&mut scene, &state, &mut cache);
    assert_eq!(scene.flatten(), flat);
}

/// What a centred title has in another color moves with it, so the edges keep the shades of the
/// face.
#[test]
fn a_marker_does_not_color_the_edges_of_a_centred_title() {
    let CellMetrics { width, height, .. } = metrics();
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 2, " ab ", face(RAISED));
        painter.styled(0, 4, "b", |cell| {
            face(RAISED)(cell);
            cell.bg = WireColor::Rgb(0, 250, 0).pack();
        });
    });
    let crop = (height, 0);
    let places = || row_places(0..1, 0, crop, -3..height as i32 + 3, (0, 0));
    let button = frame(2 * width as i32, -3, 4 * width, height + 6, shades(FACE));
    let whole = edges(&state, Some(centred(places(), crop, height)));
    assert_same(whole, button.to_vec());
    // Without that, each cell has the edges of its own color.
    assert!(edges(&state, Some(places())).len() > button.len());
}

#[test]
fn a_changed_row_updates_the_bottom_edge_above_it() {
    let mut cache = cache();
    let mut state = Painter::state(4, 4, |painter| {
        painter.styled(1, 0, "ab", face(RAISED));
    });
    let mut scene = RetainedScene::new();
    scene.set_buttons(Some(ButtonEdges::default()), vec![]);
    refresh(&mut scene, &state, &mut cache);
    Painter::apply(&mut state, |painter| {
        painter.styled(2, 0, "cd", face(JOINED));
    });
    scene.mark_row(2);
    refresh(&mut scene, &state, &mut cache);
    assert_eq!(scene.rebuilt_rows(), [1, 2]);
    let mut whole = RetainedScene::new();
    whole.set_buttons(Some(ButtonEdges::default()), vec![]);
    refresh(&mut whole, &state, &mut cache);
    assert_eq!(scene.flatten(), whole.flatten());

    // Rows without buttons above stay as they are.
    scene.mark_row(1);
    refresh(&mut scene, &state, &mut cache);
    assert_eq!(scene.rebuilt_rows(), [1]);
}

fn edges_set(settings: TerminalConfig, scale: f64) -> Option<ButtonEdges> {
    ButtonEdges::new(&settings, scale)
}

fn depths(depth: i32, pressed: Option<i32>, edge: Option<ButtonEdge>) -> TerminalConfig {
    TerminalConfig {
        button_depth: Some(ButtonDepth::Pixels(depth)),
        button_pressed_depth: pressed.map(ButtonDepth::Pixels),
        button_edge: edge,
        ..TerminalConfig::default()
    }
}

/// The colour of a pixel after these edges are drawn in order.
fn pixel(edges: &[Rect], x: i32, y: i32) -> Option<Srgb> {
    edges
        .iter()
        .rev()
        .find(|rect| {
            (rect.x..rect.x + rect.width as i32).contains(&x)
                && (rect.y..rect.y + rect.height as i32).contains(&y)
        })
        .map(|rect| rect.color)
}

#[test]
fn settings_choose_the_edges_and_none_are_the_default() {
    assert_eq!(
        edges_set(TerminalConfig::default(), 2.0),
        Some(ButtonEdges::default())
    );
    let lines = |lines| TerminalConfig {
        button_depth: Some(ButtonDepth::Lines(lines)),
        ..TerminalConfig::default()
    };
    assert_eq!(edges_set(lines(true), 1.0), Some(ButtonEdges::default()));
    assert_eq!(edges_set(lines(false), 1.0), None);
    assert_eq!(edges_set(depths(0, None, None), 1.0), None);
    assert_eq!(edges_set(depths(0, Some(0), None), 1.0), None);
    let pressed_only = edges_set(depths(0, Some(-2), None), 1.5).unwrap();
    assert_eq!(pressed_only.raised, ButtonRelief::Flat);
    assert_eq!(
        pressed_only.pressed,
        ButtonRelief::Pixels {
            depth: 3,
            sunken: true
        }
    );
    // A small scale does not flatten a button.
    let thin = edges_set(depths(1, None, None), 0.25).unwrap();
    assert_eq!(
        thin.raised,
        ButtonRelief::Pixels {
            depth: 1,
            sunken: false
        }
    );
}

#[test]
fn deep_edges_are_as_thick_as_set_and_meet_in_diagonals() {
    let (light, dark) = shades(FACE);
    let state = |mark| {
        Painter::state(1, 8, |painter| {
            painter.styled(0, 1, "    ", face(mark));
        })
    };
    let CellMetrics { width, height, .. } = metrics();
    let (left, right) = (width as i32, 5 * width as i32 - 1);
    let bottom = height as i32 - 1;
    let settings = depths(3, Some(-2), None);
    let set = edges_set(settings, 1.0).unwrap();
    for (mark, depth, upper, lower) in [(RAISED, 3, light, dark), (PRESSED, 2, dark, light)] {
        let edges = edges_of(&state(mark), set, None);
        let middle = (left + right) / 2;
        for inset in 0..depth {
            assert_eq!(pixel(&edges, middle, inset), Some(upper));
            assert_eq!(pixel(&edges, middle, bottom - inset), Some(lower));
            assert_eq!(pixel(&edges, left + inset, height as i32 / 2), Some(upper));
            assert_eq!(pixel(&edges, right - inset, height as i32 / 2), Some(lower));
        }
        assert_eq!(pixel(&edges, middle, depth), None);
        assert_eq!(pixel(&edges, middle, bottom - depth), None);
        assert_eq!(pixel(&edges, left + depth, height as i32 / 2), None);
        // Beside the diagonals from the top right and the bottom left corner.
        assert_eq!(pixel(&edges, right - 1, 0), Some(upper));
        assert_eq!(pixel(&edges, right, 1), Some(lower));
        assert_eq!(pixel(&edges, left, bottom - 1), Some(upper));
        assert_eq!(pixel(&edges, left + 1, bottom), Some(lower));
    }

    // The sign decides how a button looks, also for a selected one.
    let set = edges_set(depths(-2, Some(2), None), 1.0).unwrap();
    assert_eq!(
        pixel(&edges_of(&state(RAISED), set, None), left, 5),
        Some(dark)
    );
    assert_eq!(
        pixel(&edges_of(&state(PRESSED), set, None), left, 5),
        Some(light)
    );
    let set = edges_set(depths(2, Some(0), None), 1.0).unwrap();
    assert_eq!(edges_of(&state(PRESSED), set, None), []);
}

#[test]
fn soft_edges_fade_into_the_button() {
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 1, "    ", face(RAISED));
    });
    let set = edges_set(depths(4, None, Some(ButtonEdge::Soft)), 1.0).unwrap();
    let edges = edges_of(&state, set, None);
    let x = 3 * metrics().width as i32;
    let green: Vec<u8> = (0..4).map(|y| pixel(&edges, x, y).unwrap()[1]).collect();
    let (light, dark) = shades(FACE);
    assert_eq!(green[0], light[1]);
    assert!(green.windows(2).all(|pair| pair[0] > pair[1]), "{green:?}");
    assert!(green[3] > FACE[1]);
    let bottom = metrics().height as i32 - 1;
    assert_eq!(pixel(&edges, x, bottom), Some(dark));
    let inner = pixel(&edges, x, bottom - 3).unwrap();
    assert!(inner[1] > dark[1] && inner[1] < FACE[1]);
}

#[test]
fn an_edge_leaves_room_for_the_label() {
    let CellMetrics { width, height, .. } = metrics();
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 1, "    ", face(RAISED));
        painter.styled(0, 6, " ", face(RAISED));
    });
    let set = edges_set(depths(16, None, None), 4.0).unwrap();
    let edges = edges_of(&state, set, None);
    let depth = (height / 3).min(width) as i32;
    let x = 3 * width as i32;
    assert!(pixel(&edges, x, depth - 1).is_some());
    for y in depth..height as i32 - depth {
        assert_eq!(pixel(&edges, x, y), None, "{y}");
    }
    // A button of one cell has its edges inside that cell.
    let cell = 6 * width as i32..7 * width as i32;
    for rect in &edges {
        let end = rect.x + rect.width as i32;
        assert!(rect.width > 0 && rect.height > 0 && rect.y >= 0);
        assert!(rect.y + rect.height as i32 <= height as i32);
        assert!(end <= 5 * width as i32 || (rect.x >= cell.start && end <= cell.end));
    }
}

#[test]
fn deep_edges_go_around_a_button_of_two_rows() {
    let state = Painter::state(2, 8, |painter| {
        painter.styled(0, 1, "    ", face(RAISED));
        painter.styled(1, 1, "    ", face(JOINED));
    });
    let CellMetrics { width, height, .. } = metrics();
    let height = height as i32;
    let set = edges_set(depths(3, None, None), 1.0).unwrap();
    let edges = edges_of(&state, set, None);
    let (light, dark) = shades(FACE);
    let x = 3 * width as i32;
    for y in 3..2 * height - 3 {
        assert_eq!(pixel(&edges, x, y), None, "{y}");
        assert_eq!(pixel(&edges, width as i32 + 2, y), Some(light), "{y}");
        assert_eq!(pixel(&edges, 5 * width as i32 - 3, y), Some(dark), "{y}");
    }
    assert_eq!(pixel(&edges, x, 2), Some(light));
    assert_eq!(pixel(&edges, x, 2 * height - 3), Some(dark));
}

/// A pane title can end within its last cell, of which then less shows than its edge is deep.
#[test]
fn deep_edges_are_whole_beside_a_last_cell_that_is_cut_off() {
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 0, "        ", face(RAISED));
    });
    let CellMetrics { width, height, .. } = metrics();
    let (width, height) = (width as i32, height as i32);
    for shading in [ButtonEdge::Solid, ButtonEdge::Soft] {
        for depth in [1, 3, 16] {
            let set = edges_set(depths(depth, None, Some(shading)), 1.0).unwrap();
            let cut_by = |cut: i32| {
                let places = row_places(0..1, 0, (height as u32, 0), 0..height, (0, -cut));
                edges_of(&state, set, Some(places))
            };
            let whole = cut_by(0);
            for cut in 1..width {
                let edges = cut_by(cut);
                let end = 8 * width - cut;
                assert!(edges.iter().all(|rect| rect.width > 0 && rect.height > 0));
                assert!(edges.iter().all(|rect| rect.x + rect.width as i32 <= end));
                for (x, y) in (0..3 * width).flat_map(|x| (0..height).map(move |y| (x, y))) {
                    assert_eq!(
                        pixel(&edges, end - 1 - x, y),
                        pixel(&whole, 8 * width - 1 - x, y),
                        "{shading:?} {depth} {cut}: {x} {y}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_change_of_edges_rebuilds_the_scene() {
    let mut cache = cache();
    let state = Painter::state(2, 6, |painter| {
        painter.styled(0, 0, " tab ", face(RAISED));
    });
    let mut scene = RetainedScene::new();
    scene.set_buttons(Some(ButtonEdges::default()), vec![]);
    refresh(&mut scene, &state, &mut cache);
    let deep = edges_set(depths(3, None, None), 1.0);
    scene.set_buttons(deep, vec![]);
    refresh(&mut scene, &state, &mut cache);
    assert!(scene.rebuilt_everything());
    scene.set_buttons(deep, vec![]);
    refresh(&mut scene, &state, &mut cache);
    assert!(!scene.rebuilt_everything() && scene.rebuilt_rows().is_empty());
}

/// The first row's colours can continue into the window's padding, which makes it higher.
#[test]
fn deep_edges_are_as_thick_in_every_row_of_a_button() {
    let state = Painter::state(2, 8, |painter| {
        painter.styled(0, 1, "    ", face(RAISED));
        painter.styled(1, 1, "    ", face(JOINED));
    });
    let metrics = metrics();
    let height = metrics.height as i32;
    let set = edges_set(depths(16, None, None), 1.0).unwrap();
    let places = row_places(0..2, 0, (metrics.height, 0), -30..2 * height, (0, 0));
    let edges = edges_of(&state, set, Some(places));
    let left = metrics.width as i32;
    let thickness = |y: i32| {
        (left..left + 4 * metrics.width as i32)
            .take_while(|x| pixel(&edges, *x, y).is_some())
            .count()
    };
    assert_eq!(thickness(height / 2), thickness(height + height / 2));
}

/// Rows beside a notch can be closer together than cells, and the first and last one also cover the
/// rest of the notch's band.
#[test]
fn deep_edges_are_as_thick_in_every_row_beside_a_notch() {
    let state = Painter::state(3, 8, |painter| {
        painter.styled(0, 1, "    ", face(RAISED));
        painter.styled(1, 1, "    ", face(JOINED));
        painter.styled(2, 1, "    ", face(JOINED));
    });
    let metrics = metrics();
    let set = edges_set(depths(16, None, None), 1.0).unwrap();
    let (pitch, crop) = (metrics.height - 6, 3);
    let pixels = pitch as i32;
    let places = row_places(0..3, 0, (pitch, crop), -6..3 * pixels + 6, (0, 0));
    let places = centred(places, (pitch, crop), metrics.height);
    let edges = edges_of(&state, set, Some(places));
    let left = metrics.width as i32;
    let thickness = |row: i32| {
        (left..left + 4 * metrics.width as i32)
            .take_while(|x| pixel(&edges, *x, row * pixels + pixels / 2).is_some())
            .count()
    };
    assert_eq!([0, 1, 2].map(thickness), [pitch as usize / 3; 3]);
}

#[test]
fn touching_buttons_with_edges_of_different_depth_keep_them() {
    // The first has the default edge, two pixels thick, and the second one pixel of the same shade.
    let settings = TerminalConfig {
        button_depth: Some(ButtonDepth::Lines(true)),
        ..depths(1, Some(1), None)
    };
    let set = edges_set(settings, 1.0).unwrap();
    let state = Painter::state(1, 6, |painter| {
        painter.styled(0, 0, "abc", face(RAISED));
        painter.styled(0, 3, "def", face(PRESSED));
    });
    let cells = CellMetrics {
        stroke: 2,
        ..metrics()
    };
    let height = cells.height as i32;
    let places = row_places(0..1, 0, (cells.height, 0), 0..height, (0, 0));
    let edges = placed_edges(&state, &Paints::default(), cells, set, &places);
    let light = shades(FACE).0;
    let middle = |button: i32| (3 * button + 1) * cells.width as i32;
    assert_eq!(pixel(&edges, middle(0), 1), Some(light));
    assert_eq!(pixel(&edges, middle(1), 0), Some(light));
    assert_eq!(pixel(&edges, middle(1), 1), None);
}
