use super::images::clip_to_owning_pane;
use super::test_helpers::*;
use super::*;
use crate::emulation::color::{DEFAULT_BACKGROUND, DEFAULT_FOREGROUND};
use crate::render::atlas::Lookup;
use crate::testing::painter::{self, Painter, Place};
use crate::text::font::{FontOptions, FontStack, DEFAULT_FONT_SIZE};
use yinz_types::structured_render::ATTR_STRIKE;
use yinz_types::structured_render::UNDERLINE_CURLY;
use yinz_types::structured_render::UNDERLINE_DASHED;
use yinz_types::structured_render::UNDERLINE_DOTTED;
use yinz_types::structured_render::UNDERLINE_DOUBLE;
use yinz_types::structured_render::{GraphicsRecord, PaneRect, WireColor, PANE_SELECTABLE};

pub(super) fn cache() -> GlyphCache {
    GlyphCache::new(FontStack::embedded(DEFAULT_FONT_SIZE).unwrap())
}

fn scene_of(rows: usize, cols: usize, paint: impl FnOnce(&mut Painter)) -> Scene {
    scene_at(rows, cols, paint, BlinkPhase::On)
}

fn scene_at(
    rows: usize,
    cols: usize,
    paint: impl FnOnce(&mut Painter),
    phase: BlinkPhase,
) -> Scene {
    let state = Painter::state(rows, cols, paint);
    build_at(
        &state,
        &mut cache(),
        phase,
        &Paints::default(),
        CursorOptions::default(),
        None,
        None,
    )
}

fn scene_painted_with(
    rows: usize,
    cols: usize,
    paint: impl FnOnce(&mut Painter),
    paints: &Paints,
) -> Scene {
    let state = Painter::state(rows, cols, paint);
    build_at(
        &state,
        &mut cache(),
        BlinkPhase::On,
        paints,
        CursorOptions::default(),
        None,
        None,
    )
}

fn scene_with_cursor(
    rows: usize,
    cols: usize,
    paint: impl FnOnce(&mut Painter),
    cursor: CursorOptions,
    phase: BlinkPhase,
) -> Scene {
    let state = Painter::state(rows, cols, paint);
    build_at(
        &state,
        &mut cache(),
        phase,
        &Paints::default(),
        cursor,
        None,
        None,
    )
}

fn cursor_block(scene: &Scene) -> Option<&Rect> {
    scene
        .rects
        .iter()
        .find(|rect| rect.width == 8 && rect.height == 20)
}

fn hollow(shape: CursorShape, phase: BlinkPhase) -> Scene {
    scene_with_cursor(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.blinking_cursor(0, 0, shape);
        },
        CursorOptions {
            shape: None,
            blink: None,
            hollow: true,
        },
        phase,
    )
}

#[test]
fn an_unfocused_cursor_is_an_outline_that_leaves_the_cell_colours_alone() {
    for shape in [
        CursorShape::Block,
        CursorShape::Beam,
        CursorShape::Underline,
    ] {
        let scene = hollow(shape, BlinkPhase::On);
        assert!(
            cursor_block(&scene).is_none(),
            "{:?}: the cell was filled",
            shape
        );
        let outline: Vec<&Rect> = scene
            .rects
            .iter()
            .filter(|rect| rect.x < 8 && rect.y < 20)
            .collect();
        assert_eq!(outline.len(), 4, "{:?}: {:?}", shape, scene.rects);
        assert!(outline.iter().all(|rect| rect.color == DEFAULT_FOREGROUND));
        assert!(outline
            .iter()
            .any(|rect| (rect.x, rect.y, rect.width, rect.height) == (0, 0, 8, 1)));
        assert!(outline
            .iter()
            .any(|rect| (rect.x, rect.y, rect.width, rect.height) == (0, 19, 8, 1)));
        assert!(outline
            .iter()
            .any(|rect| (rect.x, rect.y, rect.width, rect.height) == (0, 0, 1, 20)));
        assert!(outline
            .iter()
            .any(|rect| (rect.x, rect.y, rect.width, rect.height) == (7, 0, 1, 20)));
        assert_eq!(
            scene.glyphs[0].color, DEFAULT_FOREGROUND,
            "{:?}: the glyph was recoloured",
            shape
        );
    }
}

#[test]
fn an_unfocused_cursor_does_not_blink() {
    let off = hollow(CursorShape::Block, BlinkPhase::Off);
    assert_eq!(
        off.rects.iter().filter(|rect| rect.x < 8).count(),
        4,
        "{:?}",
        off.rects
    );
}

#[test]
fn a_focused_cursor_is_drawn_as_before() {
    let focused = scene_with_cursor(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.cursor(0, 0, CursorShape::Block);
        },
        CursorOptions::default(),
        BlinkPhase::On,
    );
    let block = cursor_block(&focused).expect("a focused block cursor fills the cell");
    assert_eq!(block.color, DEFAULT_FOREGROUND);
    assert_eq!(focused.glyphs[0].color, DEFAULT_BACKGROUND);
}

fn contrasted(minimum: f32, paint: impl FnOnce(&mut Painter)) -> Scene {
    contrasted_with(minimum, &Paints::default(), None, paint)
}

fn contrasted_with(
    minimum: f32,
    paints: &Paints,
    selection: Option<&crate::emulation::selection::Selection>,
    paint: impl FnOnce(&mut Painter),
) -> Scene {
    let state = Painter::state(1, 4, paint);
    let mut cache = cache();
    let contrast = Contrast::new(minimum);
    let context = RowContext::new(
        SceneInputs {
            state: &state,
            phase: BlinkPhase::On,
            paints,
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        &cache,
    )
    .with_contrast(&contrast)
    .with_selection(selection);
    let mut scratch = RowScratch::default();
    let mut row = RowScene::default();
    build_row(&context, &mut cache, 0, &mut scratch, &mut row);
    Scene {
        width: 0,
        height: 0,
        clear: paints.background,
        rects: row.rects,
        glyphs: row.glyphs,
        color_glyphs: row.color_glyphs,
        images: Vec::new(),
        resident_images: Vec::new(),
    }
}

fn dark_on_dark(painter: &mut Painter) {
    painter.styled(0, 0, "A", |cell| {
        cell.fg = WireColor::Rgb(40, 40, 40).pack();
        cell.bg = WireColor::Rgb(20, 20, 20).pack();
    });
}

#[test]
fn low_contrast_text_is_lifted_to_the_minimum() {
    let scene = contrasted(4.5, dark_on_dark);
    let glyph = scene.glyphs[0].color;
    assert!(
        color::contrast_ratio(glyph, [20, 20, 20]) >= 4.5,
        "{:?}",
        glyph
    );
    assert_eq!(
        scene.rects[0].color,
        [20, 20, 20],
        "the background must not move"
    );
}

#[test]
fn indexed_and_named_foregrounds_are_contrasted_after_palette_resolution() {
    let mut ansi = color::ANSI_16;
    ansi[4] = [25, 25, 25];
    let paints = Paints {
        background: [20, 20, 20],
        ansi,
        ..Paints::default()
    };
    // 16 resolves to black from the extended palette, not from Paints.
    for (wire, resolved) in [
        (WireColor::Indexed(4), [25, 25, 25]),
        (WireColor::Named(4), [25, 25, 25]),
        (WireColor::Indexed(16), [0, 0, 0]),
    ] {
        let plain = contrasted_with(1.0, &paints, None, |painter| {
            painter.styled(0, 0, "A", |cell| cell.fg = wire.pack());
        });
        assert_eq!(plain.glyphs[0].color, resolved, "{wire:?}");
        let scene = contrasted_with(4.5, &paints, None, |painter| {
            painter.styled(0, 0, "A", |cell| cell.fg = wire.pack());
        });
        let glyph = scene.glyphs[0].color;
        assert_eq!(glyph, Contrast::new(4.5).apply(resolved, [20, 20, 20]));
        assert!(
            color::contrast_ratio(glyph, [20, 20, 20]) >= 4.5,
            "{wire:?}: {glyph:?}"
        );
    }
    assert_eq!(paints.ansi[4], [25, 25, 25], "the palette is not modified");
}

#[test]
fn reverse_video_is_contrasted_after_the_swap() {
    let scene = contrasted(4.5, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Rgb(40, 40, 40).pack();
            cell.bg = WireColor::Rgb(20, 20, 20).pack();
            cell.attrs |= ATTR_REVERSE;
        });
    });
    // The former foreground is the background; the former background is the
    // glyph, lifted against it.
    assert!(scene.rects.iter().any(|rect| rect.color == [40, 40, 40]));
    let glyph = scene.glyphs[0].color;
    assert_eq!(glyph, Contrast::new(4.5).apply([20, 20, 20], [40, 40, 40]));
    assert!(color::contrast_ratio(glyph, [40, 40, 40]) >= 4.5);
}

#[test]
fn dim_is_applied_before_contrast() {
    let (foreground, background) = ([120, 120, 120], [0, 0, 0]);
    assert!(color::contrast_ratio(foreground, background) >= 4.5);
    assert!(color::contrast_ratio(color::dim(foreground), background) < 4.5);
    let scene = contrasted(4.5, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Rgb(120, 120, 120).pack();
            cell.bg = WireColor::Rgb(0, 0, 0).pack();
            cell.attrs |= ATTR_DIM;
        });
    });
    let glyph = scene.glyphs[0].color;
    assert_ne!(glyph, color::dim(foreground));
    assert_eq!(
        glyph,
        Contrast::new(4.5).apply(color::dim(foreground), background)
    );
    assert!(color::contrast_ratio(glyph, background) >= 4.5);
}

#[test]
fn selected_text_swaps_the_contrasted_pair_and_keeps_the_ratio() {
    use crate::emulation::selection::Selection;
    let unselected = contrasted(4.5, dark_on_dark);
    let lifted = unselected.glyphs[0].color;
    let selection = Selection::at(0, 0).extended_to(0, 1);
    let selected = contrasted_with(4.5, &Paints::default(), Some(&selection), dark_on_dark);
    assert_eq!(selected.glyphs[0].color, [20, 20, 20]);
    assert!(selected.rects.iter().any(|rect| rect.color == lifted));
    assert!(color::contrast_ratio(lifted, [20, 20, 20]) >= 4.5);
}

#[test]
fn a_minimum_of_one_changes_nothing() {
    let scene = contrasted(1.0, dark_on_dark);
    assert_eq!(scene.glyphs[0].color, [40, 40, 40]);
}

#[test]
fn readable_and_hidden_text_are_left_alone() {
    let readable = contrasted(4.5, |painter| painter.text(0, 0, "A"));
    assert_eq!(readable.glyphs[0].color, DEFAULT_FOREGROUND);
    let hidden = contrasted(4.5, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Rgb(40, 40, 40).pack();
            cell.bg = WireColor::Rgb(20, 20, 20).pack();
            cell.attrs |= ATTR_HIDDEN;
        });
    });
    assert!(hidden
        .glyphs
        .iter()
        .all(|glyph| glyph.color == [20, 20, 20]));
}

#[test]
fn an_underline_colour_is_held_to_the_minimum_too() {
    let scene = contrasted(4.5, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.attrs |= UNDERLINE_STRAIGHT << yinz_types::structured_render::UNDERLINE_SHIFT;
            cell.underline_color = WireColor::Rgb(10, 10, 10).pack();
        });
    });
    let metrics = cache().metrics();
    let underline = scene
        .rects
        .iter()
        .find(|rect| rect.y == metrics.underline_top as i32)
        .expect("the underline is drawn");
    assert!(color::contrast_ratio(underline.color, DEFAULT_BACKGROUND) >= 4.5);
}

#[test]
fn text_under_a_block_cursor_is_held_to_the_minimum() {
    let state = Painter::state(1, 4, |painter| {
        painter.text(0, 0, "A");
        painter.cursor(0, 0, CursorShape::Block);
    });
    let mut cache = cache();
    let contrast = Contrast::new(4.5);
    let paints = Paints {
        cursor: Some([30, 30, 30]),
        ..Paints::default()
    };
    let context = RowContext::new(
        SceneInputs {
            state: &state,
            phase: BlinkPhase::On,
            paints: &paints,
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        &cache,
    )
    .with_contrast(&contrast);
    let mut scratch = RowScratch::default();
    let mut row = RowScene::default();
    build_row(&context, &mut cache, 0, &mut scratch, &mut row);
    assert!(color::contrast_ratio(row.glyphs[0].color, [30, 30, 30]) >= 4.5);
}

#[test]
fn a_configured_shape_replaces_the_one_the_session_did_not_ask_for() {
    let scene = scene_with_cursor(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.cursor(0, 0, CursorShape::Default);
        },
        CursorOptions {
            shape: Some(CursorShape::Beam),
            blink: None,
            hollow: false,
        },
        BlinkPhase::On,
    );
    assert!(cursor_block(&scene).is_none(), "{:?}", scene.rects);
    assert!(
        scene
            .rects
            .iter()
            .any(|rect| rect.width == 1 && rect.height == 20),
        "no beam was drawn: {:?}",
        scene.rects
    );
}

#[test]
fn a_shape_the_session_asked_for_is_not_overridden() {
    let scene = scene_with_cursor(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.cursor(0, 0, CursorShape::Block);
        },
        CursorOptions {
            shape: Some(CursorShape::Beam),
            blink: None,
            hollow: false,
        },
        BlinkPhase::On,
    );
    assert!(
        cursor_block(&scene).is_some(),
        "an application asking for a block was overruled: {:?}",
        scene.rects
    );
}

#[test]
fn a_blinking_cursor_is_absent_from_the_off_phase_and_present_in_the_on_phase() {
    let blinking = |phase| {
        scene_with_cursor(
            1,
            4,
            |painter| {
                painter.text(0, 0, "A");
                painter.cursor(0, 0, CursorShape::Block);
            },
            CursorOptions {
                shape: None,
                blink: Some(true),
                hollow: false,
            },
            phase,
        )
    };
    assert!(cursor_block(&blinking(BlinkPhase::On)).is_some());
    assert!(cursor_block(&blinking(BlinkPhase::Off)).is_none());
}

#[test]
fn a_cursor_told_not_to_blink_stays_through_both_phases() {
    let steady = |phase| {
        scene_with_cursor(
            1,
            4,
            |painter| {
                painter.text(0, 0, "A");
                painter.blinking_cursor(0, 0, CursorShape::Block);
            },
            CursorOptions {
                shape: None,
                blink: Some(false),
                hollow: false,
            },
            phase,
        )
    };
    assert!(cursor_block(&steady(BlinkPhase::On)).is_some());
    assert!(
        cursor_block(&steady(BlinkPhase::Off)).is_some(),
        "a cursor the configuration steadied still blinked"
    );
}

#[test]
fn a_cursor_the_session_blinks_blinks_when_nothing_is_configured() {
    let asked = |phase| {
        scene_with_cursor(
            1,
            4,
            |painter| {
                painter.text(0, 0, "A");
                painter.blinking_cursor(0, 0, CursorShape::Block);
            },
            CursorOptions::default(),
            phase,
        )
    };
    assert!(cursor_block(&asked(BlinkPhase::On)).is_some());
    assert!(cursor_block(&asked(BlinkPhase::Off)).is_none());
}

#[test]
fn the_scene_is_the_grid_scaled_by_the_cell_size() {
    let scene = scene_of(4, 10, |_| {});
    assert_eq!((scene.width, scene.height), (80, 80));
    assert_eq!(scene.clear, color::DEFAULT_BACKGROUND);
}

#[test]
fn configured_paints_reach_the_clear_the_glyphs_and_the_table() {
    let paints = Paints {
        foreground: [11, 12, 13],
        background: [21, 22, 23],
        cursor: Some([31, 32, 33]),
        ansi: {
            let mut ansi = color::ANSI_16;
            ansi[1] = [41, 42, 43];
            ansi
        },
    };
    let scene = scene_painted_with(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.styled(0, 1, "B", |cell| cell.fg = WireColor::Named(1).pack());
        },
        &paints,
    );
    assert_eq!(scene.clear, [21, 22, 23]);
    assert_eq!(scene.glyphs[0].color, [11, 12, 13]);
    assert_eq!(scene.glyphs[1].color, [41, 42, 43]);
}

#[test]
fn a_configured_cursor_paints_the_beam() {
    let paints = Paints {
        cursor: Some([31, 32, 33]),
        ..Paints::default()
    };
    let scene = scene_painted_with(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.cursor(0, 0, CursorShape::Beam);
        },
        &paints,
    );
    assert!(
        scene.rects.iter().any(|rect| rect.color == [31, 32, 33]),
        "{:?}",
        scene.rects
    );
}

#[test]
fn a_configured_cursor_paints_the_block_the_default_shape_draws() {
    let paints = Paints {
        cursor: Some([31, 32, 33]),
        ..Paints::default()
    };
    let scene = scene_painted_with(
        1,
        4,
        |painter| {
            painter.text(0, 0, "A");
            painter.cursor(0, 0, CursorShape::Block);
        },
        &paints,
    );
    let block = scene
        .rects
        .iter()
        .find(|rect| rect.width == 8 && rect.height == 20)
        .expect("no cursor block");
    assert_eq!(block.color, [31, 32, 33]);
    assert_eq!(
        scene.glyphs[0].color,
        color::DEFAULT_BACKGROUND,
        "the character under the block keeps the cell's background"
    );
}

#[test]
fn an_unconfigured_block_cursor_still_inverts_the_cell() {
    let scene = scene_of(1, 4, |painter| {
        painter.styled(0, 0, "A", |cell| cell.fg = WireColor::Named(1).pack());
        painter.cursor(0, 0, CursorShape::Block);
    });
    let block = scene
        .rects
        .iter()
        .find(|rect| rect.width == 8 && rect.height == 20)
        .expect("no cursor block");
    assert_eq!(block.color, color::ANSI_16[1]);
    assert_eq!(scene.glyphs[0].color, color::DEFAULT_BACKGROUND);
}

#[test]
fn default_background_cells_emit_no_rectangles() {
    let scene = scene_of(2, 4, |painter| painter.text(0, 0, "ab"));
    assert!(
        scene
            .rects
            .iter()
            .all(|rect| rect.width < 8 || rect.color != color::DEFAULT_BACKGROUND),
        "{:?}",
        scene.rects
    );
}

#[test]
fn a_colored_cell_emits_a_background_rectangle_at_its_origin() {
    let scene = scene_of(2, 4, |painter| {
        painter.styled(0, 0, "X", |cell| cell.bg = WireColor::Named(1).pack());
    });
    let rect = scene
        .rects
        .iter()
        .find(|rect| rect.color == color::ANSI_16[1])
        .expect("no red rectangle");
    assert_eq!((rect.x, rect.y), (0, 0));
    assert_eq!((rect.width, rect.height), (8, 20));
}

#[test]
fn glyphs_are_emitted_for_printable_cells_only() {
    let scene = scene_of(1, 6, |painter| painter.text(0, 0, "a b"));
    assert_eq!(scene.glyphs.len(), 2);
    assert!(scene.glyphs[0].x < scene.glyphs[1].x);
}

#[test]
fn inverse_swaps_foreground_and_background() {
    let plain = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| cell.fg = WireColor::Named(1).pack());
    });
    let inverse = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Named(1).pack();
            cell.attrs |= ATTR_REVERSE;
        });
    });
    assert_eq!(plain.glyphs[0].color, color::ANSI_16[1]);
    assert_eq!(inverse.glyphs[0].color, color::DEFAULT_BACKGROUND);
    assert!(inverse
        .rects
        .iter()
        .any(|rect| rect.color == color::ANSI_16[1]));
}

#[test]
fn dim_darkens_the_foreground() {
    let scene = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Named(1).pack();
            cell.attrs |= ATTR_DIM;
        });
    });
    assert_eq!(scene.glyphs[0].color, color::dim(color::ANSI_16[1]));
}

#[test]
fn hidden_paints_the_glyph_in_the_background_color() {
    let scene = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Named(1).pack();
            cell.attrs |= ATTR_HIDDEN;
        });
    });
    assert_eq!(scene.glyphs[0].color, color::DEFAULT_BACKGROUND);
}

#[test]
fn a_blinking_cell_is_painted_out_on_the_off_phase_and_drawn_on_the_on_phase() {
    let blinking = |painter: &mut Painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Named(1).pack();
            cell.attrs |= yinz_types::structured_render::ATTR_SLOW_BLINK;
        });
    };
    let on = scene_at(1, 2, blinking, BlinkPhase::On);
    let off = scene_at(1, 2, blinking, BlinkPhase::Off);
    assert_eq!(on.glyphs[0].color, color::ANSI_16[1]);
    assert_eq!(off.glyphs[0].color, color::DEFAULT_BACKGROUND);
}

#[test]
fn a_cell_that_does_not_blink_is_unaffected_by_the_phase() {
    let plain = |painter: &mut Painter| {
        painter.styled(0, 0, "A", |cell| cell.fg = WireColor::Named(1).pack());
    };
    let on = scene_at(1, 2, plain, BlinkPhase::On);
    let off = scene_at(1, 2, plain, BlinkPhase::Off);
    assert_eq!(on.glyphs[0].color, off.glyphs[0].color);
}

#[test]
fn the_cursor_cell_keeps_its_inversion_through_the_off_phase() {
    let off = scene_at(
        1,
        2,
        |painter| {
            painter.styled(0, 0, "A", |cell| {
                cell.fg = WireColor::Named(1).pack();
                cell.attrs |= yinz_types::structured_render::ATTR_SLOW_BLINK;
            });
            painter.cursor(0, 0, CursorShape::Block);
        },
        BlinkPhase::Off,
    );
    assert_eq!(off.glyphs[0].color, color::DEFAULT_BACKGROUND);
    assert!(off.rects.iter().any(|rect| rect.color == color::ANSI_16[1]));
}

#[test]
fn build_renders_the_on_phase() {
    let blinking = |painter: &mut Painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.fg = WireColor::Named(1).pack();
            cell.attrs |= yinz_types::structured_render::ATTR_SLOW_BLINK;
        });
    };
    let state = Painter::state(1, 2, blinking);
    assert_eq!(
        build(&state, &mut cache()).glyphs[0].color,
        scene_at(1, 2, blinking, BlinkPhase::On).glyphs[0].color
    );
}

pub(super) fn entry_of(cache: &mut GlyphCache, style: FaceStyle, character: char) -> AtlasEntry {
    match cache.glyph(style, character, 1) {
        Lookup::Rendered(rendered) => rendered.entry,
        other => panic!("expected a rendered glyph, got {:?}", other),
    }
}

#[test]
fn bold_and_italic_select_different_faces() {
    let mut cache = cache();
    let regular = entry_of(&mut cache, FaceStyle::Regular, 'A');
    let bold = entry_of(&mut cache, FaceStyle::Bold, 'A');
    let state = Painter::state(1, 4, |painter| {
        painter.text(0, 0, "A");
        painter.styled(0, 1, "A", |cell| cell.attrs |= ATTR_BOLD);
    });
    let scene = build(&state, &mut cache);
    assert_eq!(scene.glyphs[0].entry, regular);
    assert_eq!(scene.glyphs[1].entry, bold);
}

fn underlined(style: u16) -> impl Fn(&mut Painter) {
    move |painter: &mut Painter| {
        painter.styled(0, 0, "abcd", |cell| {
            cell.attrs |= style << yinz_types::structured_render::UNDERLINE_SHIFT;
        });
    }
}

fn hovered_scene(rows: usize, cols: usize, run: Option<&LinkRun>) -> Scene {
    let state = Painter::state(rows, cols, |painter| {
        painter.links(&[(1, "https://example.com")]);
        painter.linked(0, 0, "ab", 1);
        painter.text(0, 2, "cd");
    });
    build_at(
        &state,
        &mut cache(),
        BlinkPhase::On,
        &Paints::default(),
        CursorOptions::default(),
        run,
        None,
    )
}

#[test]
fn a_link_is_undecorated_until_it_is_hovered() {
    let metrics = cache().metrics();
    let plain = hovered_scene(1, 4, None);
    assert!(!plain
        .rects
        .iter()
        .any(|rect| rect.y == metrics.underline_top as i32));

    let run = LinkRun {
        id: 1,
        uri: "https://example.com".to_owned(),
        spans: vec![(0, 0, 1)],
    };
    let hovered = hovered_scene(1, 4, Some(&run));
    let strokes: Vec<_> = hovered
        .rects
        .iter()
        .filter(|rect| {
            rect.y == metrics.underline_top as i32
                && rect.width == metrics.width
                && rect.height == metrics.stroke.max(1)
        })
        .collect();
    assert_eq!(strokes.len(), 2, "{:?}", hovered.rects);
    assert_eq!(strokes[0].x, 0);
    assert_eq!(strokes[1].x, metrics.width as i32);
}

#[test]
fn a_hovered_run_that_wrapped_is_underlined_on_both_of_its_rows() {
    let state = Painter::state(2, 4, |painter| {
        painter.links(&[(1, "https://example.com")]);
        painter.linked(0, 2, "ab", 1);
        painter.linked(1, 0, "cd", 1);
    });
    let run = LinkRun {
        id: 1,
        uri: "https://example.com".to_owned(),
        spans: vec![(0, 2, 3), (1, 0, 1)],
    };
    let scene = build_at(
        &state,
        &mut cache(),
        BlinkPhase::On,
        &Paints::default(),
        CursorOptions::default(),
        Some(&run),
        None,
    );
    let metrics = cache().metrics();
    let strokes: Vec<(i32, i32)> = scene
        .rects
        .iter()
        .filter(|rect| rect.width == metrics.width && rect.height == metrics.stroke.max(1))
        .map(|rect| (rect.x, rect.y))
        .collect();
    let first = metrics.underline_top as i32;
    let second = metrics.height as i32 + first;
    assert_eq!(
        strokes,
        vec![
            (2 * metrics.width as i32, first),
            (3 * metrics.width as i32, first),
            (0, second),
            (metrics.width as i32, second),
        ],
        "only the four cells of the wrapped run, on both rows"
    );
}

pub(super) fn composing(
    state: &TerminalState,
    cache: &mut GlyphCache,
    preedit: Option<&Preedit>,
) -> Scene {
    build_at(
        state,
        cache,
        BlinkPhase::On,
        &Paints::default(),
        CursorOptions::default(),
        None,
        preedit,
    )
}

pub(super) fn composing_state() -> TerminalState {
    Painter::state(2, 8, |painter| {
        painter.text(0, 0, "ab");
        painter.text(1, 0, "second");
        painter.cursor(0, 2, CursorShape::Block);
    })
}

#[test]
fn a_preedit_is_drawn_at_the_cursor_and_underlined() {
    let state = composing_state();
    let mut cache = cache();
    let metrics = cache.metrics();
    let preedit = Preedit::new("ni", Some((2, 2)));
    let scene = composing(&state, &mut cache, Some(&preedit));

    for (offset, character) in [(0, 'n'), (1, 'i')] {
        let entry = entry_of(&mut cache, FaceStyle::Regular, character);
        let x = ((2 + offset) * metrics.width) as i32;
        assert!(
            scene.glyphs.iter().any(|quad| quad.entry == entry
                && quad.x >= x
                && quad.x < x + metrics.width as i32),
            "{} is not drawn in the cell the composition occupies",
            character
        );
        assert!(
            scene.rects.iter().any(|rect| rect.x == x
                && rect.y == metrics.underline_top as i32
                && rect.width == metrics.width
                && rect.height == metrics.stroke.max(1)),
            "{} is not underlined as composing text",
            character
        );
    }
}

#[test]
fn the_cells_under_a_preedit_are_untouched() {
    let state = composing_state();
    let mut cache = cache();
    let preedit = Preedit::new("ni", Some((2, 2)));
    let scene = composing(&state, &mut cache, Some(&preedit));
    let plain = composing(&state, &mut cache, None);

    assert_eq!(
        state.screen().cell(0, 2).character(),
        ' ',
        "the pane's own cells must not learn about a composition"
    );
    let metrics = cache.metrics();
    let untouched = |scene: &Scene| -> Vec<i32> {
        scene
            .glyphs
            .iter()
            .filter(|quad| quad.y >= metrics.height as i32)
            .map(|quad| quad.x)
            .collect()
    };
    assert_eq!(
        untouched(&scene),
        untouched(&plain),
        "a composition changed a row it does not sit on"
    );
    let entry = entry_of(&mut cache, FaceStyle::Regular, 'a');
    assert!(
        scene.glyphs.iter().any(|quad| quad.entry == entry),
        "the text the pane painted is still drawn beneath the composition"
    );
}

#[test]
fn the_cursor_follows_the_composition_rather_than_the_pane() {
    let state = composing_state();
    let mut cache = cache();
    let metrics = cache.metrics();
    let preedit = Preedit::new("ni", Some((2, 2)));
    let scene = composing(&state, &mut cache, Some(&preedit));
    let block = |scene: &Scene| -> Vec<i32> {
        scene
            .rects
            .iter()
            .filter(|rect| rect.height == metrics.height && rect.color == color::DEFAULT_FOREGROUND)
            .map(|rect| rect.x)
            .collect()
    };
    assert_eq!(
        block(&scene),
        vec![(4 * metrics.width) as i32],
        "the cursor sits after the composed text, not under it"
    );
}

#[test]
fn a_preedit_without_a_cursor_range_hides_the_cursor() {
    let state = composing_state();
    let mut cache = cache();
    let metrics = cache.metrics();
    let preedit = Preedit::new("ni", None);
    let scene = composing(&state, &mut cache, Some(&preedit));
    assert!(
        !scene
            .rects
            .iter()
            .any(|rect| rect.height == metrics.height && rect.color == color::DEFAULT_FOREGROUND),
        "winit asks for the cursor to be hidden when it reports no range"
    );
}

#[test]
fn a_wide_composed_character_takes_two_cells() {
    let state = composing_state();
    let mut cache = cache();
    let metrics = cache.metrics();
    let preedit = Preedit::new("你", Some((3, 3)));
    let scene = composing(&state, &mut cache, Some(&preedit));
    let strokes: Vec<i32> = scene
        .rects
        .iter()
        .filter(|rect| {
            rect.y == metrics.underline_top as i32 && rect.height == metrics.stroke.max(1)
        })
        .map(|rect| rect.x)
        .collect();
    assert_eq!(
        strokes,
        vec![(2 * metrics.width) as i32, (3 * metrics.width) as i32],
        "a wide character underlines both of the cells it occupies"
    );
}

#[test]
fn a_preedit_is_clipped_at_the_end_of_its_row() {
    let state = Painter::state(1, 4, |painter| {
        painter.cursor(0, 2, CursorShape::Block);
    });
    let mut cache = cache();
    let metrics = cache.metrics();
    let preedit = Preedit::new("abcd", Some((4, 4)));
    let scene = composing(&state, &mut cache, Some(&preedit));
    let strokes: Vec<i32> = scene
        .rects
        .iter()
        .filter(|rect| {
            rect.y == metrics.underline_top as i32 && rect.height == metrics.stroke.max(1)
        })
        .map(|rect| rect.x)
        .collect();
    assert_eq!(
        strokes,
        vec![(2 * metrics.width) as i32, (3 * metrics.width) as i32],
        "composing text never wraps onto the next row"
    );
}

/// Predicted `text` after covering `cover` cells of `state`, with the cursor behind it.
fn predicted(state: &TerminalState, cover: usize, text: &str, underline: bool) -> Preedit {
    let (row, column) = state.cursor_position();
    Preedit::predicted(&crate::input::prediction::Prediction {
        row,
        column,
        cover,
        text: text.into(),
        clear: 0,
        cursor_column: column - cover + text.chars().count(),
        underline,
    })
}

fn with_context<T>(
    state: &TerminalState,
    preedit: &Preedit,
    read: impl FnOnce(&RowContext<'_>) -> T,
) -> T {
    let paints = Paints::default();
    let inputs = SceneInputs {
        state,
        phase: BlinkPhase::On,
        paints: &paints,
        cursor: CursorOptions::default(),
        hovered_link: None,
        preedit: Some(preedit),
    };
    read(&RowContext::new(inputs, &cache()))
}

#[test]
fn predicted_text_covers_cells_and_blanks_the_rest() {
    let state = Painter::state(1, 8, |painter| {
        painter.text(0, 0, "abcdef");
        painter.cursor(0, 6, CursorShape::Block);
    });
    for (cover, text, row, cursor) in [
        (0, "gh", "abcdefgh", 7),
        (0, "ghi", "abcdefgh", 7),
        (2, "", "abcd    ", 4),
        (3, "x", "abcx    ", 4),
        (1, "xy", "abcdexy ", 7),
        (6, "", "        ", 0),
    ] {
        let preedit = predicted(&state, cover, text, false);
        with_context(&state, &preedit, |context| {
            assert_eq!(context.text_rows(), [row], "{cover} {text:?}");
            assert_eq!(
                context.cursor_trail_state().0.col,
                cursor,
                "{cover} {text:?}"
            );
        });
    }
}

/// The first character replaces the whole placeholder, as the program does.
#[test]
fn predicted_text_blanks_a_placeholder() {
    let bg = WireColor::Rgb(4, 5, 6).pack();
    let state = Painter::state(1, 12, |painter| {
        painter.styled(0, 0, "> hint", |cell| {
            cell.bg = bg;
            if !matches!(cell.character(), '>' | ' ') {
                cell.attrs |= ATTR_DIM;
            }
        });
        // Another pane, behind the end of this one.
        painter.text(0, 8, "next");
        painter.cursor(0, 2, CursorShape::Block);
    });
    for (text, clear, row) in [
        ("a", 4, "> a     next"),
        ("abcdef", 4, "> abcdefnext"),
        ("a", 1, "> aint  next"),
        // More than the row has.
        ("a", 40, "> a         "),
    ] {
        let (row_index, column) = state.cursor_position();
        let preedit = Preedit::predicted(&crate::input::prediction::Prediction {
            row: row_index,
            column,
            cover: 0,
            text: text.into(),
            clear,
            cursor_column: column + text.len(),
            underline: false,
        });
        with_context(&state, &preedit, |context| {
            assert_eq!(context.text_rows(), [row], "{text:?} {clear}");
            assert_eq!(context.cursor_trail_state().0.col, column + text.len());
            for column in 2..2 + text.len().max(clear).min(10) {
                let cell = context.drawn_cell(0, column);
                assert_eq!((cell.bg, cell.attrs & ATTR_DIM), (bg, 0), "{column}");
            }
        });
    }
}

#[test]
fn predicted_text_takes_the_look_of_the_text_before_it() {
    use yinz_types::structured_render::UNDERLINE_SHIFT;
    let kept = ATTR_BOLD | ATTR_REVERSE | ATTR_HIDDEN;
    let fg = WireColor::Rgb(1, 2, 3).pack();
    let bg = WireColor::Rgb(4, 5, 6).pack();
    let state = Painter::state(1, 8, |painter| {
        painter.styled(0, 0, "abc", |cell| {
            cell.fg = fg;
            cell.bg = bg;
            cell.underline_color = fg;
            cell.link = 1;
            cell.attrs = kept | ATTR_STRIKE | UNDERLINE_CURLY << UNDERLINE_SHIFT;
        });
        painter.links(&[(1, "https://example.com")]);
        painter.cursor(0, 3, CursorShape::Block);
    });
    for (underline, style) in [(true, UNDERLINE_DOTTED), (false, UNDERLINE_NONE)] {
        // One letter over the last two cells, then a blank.
        let preedit = predicted(&state, 2, "x", underline);
        with_context(&state, &preedit, |context| {
            for (column, character, style) in [(1, 'x', style), (2, ' ', UNDERLINE_NONE)] {
                let cell = context.drawn_cell(0, column);
                assert_eq!(cell.character(), character);
                assert_eq!((cell.fg, cell.bg), (fg, bg));
                assert_eq!(cell.attrs, kept | style << UNDERLINE_SHIFT);
                assert_eq!((cell.link, cell.underline_color), (LINK_NONE, 0));
            }
            assert_eq!(context.drawn_cell(0, 0).link, 1);
        });
    }
}

/// Predicted text blinks with the text before it. Input-method text never does.
#[test]
fn predicted_text_blinks_with_the_text_before_it() {
    let state = Painter::state(1, 4, |painter| {
        painter.styled(0, 0, "a", |cell| cell.attrs |= ATTR_SLOW_BLINK);
        painter.cursor(0, 1, CursorShape::Block);
    });
    let mut cache = cache();
    let entry = entry_of(&mut cache, FaceStyle::Regular, 'x');
    let mut drawn = |phase, preedit: &Preedit| {
        let scene = build_at(
            &state,
            &mut cache,
            phase,
            &Paints::default(),
            CursorOptions::default(),
            None,
            Some(preedit),
        );
        // A blinked-out glyph has the color of the background.
        let mut glyphs = scene.glyphs.iter();
        glyphs.any(|quad| quad.entry == entry && quad.color != DEFAULT_BACKGROUND)
    };
    let typed = predicted(&state, 0, "x", false);
    assert!(drawn(BlinkPhase::On, &typed));
    assert!(!drawn(BlinkPhase::Off, &typed));
    assert!(drawn(BlinkPhase::Off, &Preedit::new("x", Some((1, 1)))));
}

#[test]
fn underline_emits_a_stroke_at_the_underline_position() {
    let scene = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.attrs |= UNDERLINE_STRAIGHT << yinz_types::structured_render::UNDERLINE_SHIFT;
        });
    });
    let metrics = cache().metrics();
    assert!(scene
        .rects
        .iter()
        .any(|rect| rect.y == metrics.underline_top as i32
            && rect.width == metrics.width
            && rect.height == metrics.stroke));
}

#[test]
fn a_double_underline_emits_two_strokes() {
    let scene = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.attrs |= UNDERLINE_DOUBLE << yinz_types::structured_render::UNDERLINE_SHIFT;
        });
    });
    let strokes: Vec<_> = scene
        .rects
        .iter()
        .filter(|rect| rect.width == 8 && rect.height == 1)
        .collect();
    assert_eq!(strokes.len(), 2, "{:?}", scene.rects);
}

#[test]
fn an_underline_color_overrides_the_foreground() {
    let scene = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.attrs |= UNDERLINE_STRAIGHT << yinz_types::structured_render::UNDERLINE_SHIFT;
            cell.underline_color = WireColor::Indexed(208).pack();
        });
    });
    assert!(scene
        .rects
        .iter()
        .any(|rect| rect.color == color::test_helpers::indexed(208)));
}

fn thick_underline_cache() -> GlyphCache {
    GlyphCache::new(
        FontStack::build(&FontOptions {
            system_fonts: false,
            cell: crate::text::font::CellAdjust {
                underline_thickness: 2.0,
                ..crate::text::font::CellAdjust::default()
            },
            ..FontOptions::default()
        })
        .unwrap(),
    )
}

#[test]
fn a_thicker_underline_is_drawn_thicker_and_leaves_the_strikeout_alone() {
    let mut cache = thick_underline_cache();
    let metrics = cache.metrics();
    let thick = metrics.stroke + 2;
    let state = Painter::state(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| {
            cell.attrs |= (UNDERLINE_STRAIGHT << yinz_types::structured_render::UNDERLINE_SHIFT)
                | ATTR_STRIKE;
        });
    });
    let scene = build(&state, &mut cache);
    assert!(
        scene
            .rects
            .iter()
            .any(|rect| rect.y == metrics.underline_top as i32
                && rect.height == thick
                && rect.width == metrics.width),
        "{:?}",
        scene.rects
    );
    assert!(
        scene
            .rects
            .iter()
            .any(|rect| rect.y == metrics.strikeout_top as i32 && rect.height == metrics.stroke),
        "{:?}",
        scene.rects
    );
    assert!(scene
        .rects
        .iter()
        .all(|rect| rect.y + rect.height as i32 <= metrics.height as i32));
}

#[test]
fn a_hovered_link_is_underlined_at_the_adjusted_thickness() {
    let mut cache = thick_underline_cache();
    let metrics = cache.metrics();
    let state = Painter::state(1, 4, |painter| {
        painter.links(&[(1, "https://example.com")]);
        painter.linked(0, 0, "ab", 1);
    });
    let run = LinkRun {
        id: 1,
        uri: "https://example.com".to_owned(),
        spans: vec![(0, 0, 1)],
    };
    let scene = build_at(
        &state,
        &mut cache,
        BlinkPhase::On,
        &Paints::default(),
        CursorOptions::default(),
        Some(&run),
        None,
    );
    let strokes = scene
        .rects
        .iter()
        .filter(|rect| rect.height == metrics.stroke + 2 && rect.width == metrics.width)
        .count();
    assert_eq!(strokes, 2, "{:?}", scene.rects);
}

fn edge_state() -> TerminalState {
    Painter::state(2, 3, |painter| {
        painter.styled(0, 0, "a", |cell| {
            cell.bg = WireColor::Indexed(1).pack();
        });
        painter.text(0, 1, "b");
        painter.styled(1, 2, "c", |cell| {
            cell.bg = WireColor::Indexed(4).pack();
        });
    })
}

fn margins() -> Margins {
    Margins {
        left: 5,
        top: 3,
        right: 7,
        bottom: 2,
    }
}

fn painted(rects: &[Rect], x: i32, y: i32) -> Option<Srgb> {
    rects
        .iter()
        .rev()
        .find(|rect| {
            x >= rect.x
                && x < rect.x + rect.width as i32
                && y >= rect.y
                && y < rect.y + rect.height as i32
        })
        .map(|rect| rect.color)
}

#[test]
fn extended_padding_continues_the_colour_of_the_nearest_edge_cell() {
    let state = edge_state();
    let metrics = cache().metrics();
    let rects = padding_rects(
        &state,
        &Paints::default(),
        metrics,
        Transparency::OPAQUE,
        margins(),
    );
    let (w, h) = (metrics.width as i32, metrics.height as i32);
    let red = color::test_helpers::indexed(1);
    let blue = color::test_helpers::indexed(4);
    assert_eq!(painted(&rects, -1, 0), Some(red), "left of the red cell");
    assert_eq!(painted(&rects, -5, -3), Some(red), "top-left corner");
    assert_eq!(painted(&rects, 0, -1), Some(red), "above the red cell");
    assert_eq!(painted(&rects, w, -1), None, "above a default cell");
    assert_eq!(
        painted(&rects, 3 * w, h),
        Some(blue),
        "right of the blue cell"
    );
    assert_eq!(
        painted(&rects, 2 * w, 2 * h),
        Some(blue),
        "below the blue cell"
    );
    assert_eq!(
        painted(&rects, 3 * w + 6, 2 * h + 1),
        Some(blue),
        "bottom-right corner"
    );
    assert_eq!(painted(&rects, -1, h), None, "left of a default cell");
    assert!(rects.iter().all(|rect| {
        let inside_x = rect.x >= 0 && rect.x + rect.width as i32 <= 3 * w;
        let inside_y = rect.y >= 0 && rect.y + rect.height as i32 <= 2 * h;
        !(inside_x && inside_y)
    }));
}

/// Notch mode fills the band, from the window top down to the bottom of the first row's
/// slot at the origin, with each first-row cell's own background, whatever the padding mode.
#[test]
fn notch_band_continues_the_first_row_across_the_band() {
    let state = edge_state();
    let metrics = cache().metrics();
    let (w, h) = (metrics.width as i32, metrics.height as i32);
    let rects = band_rects(
        &state,
        &Paints::default(),
        metrics,
        Transparency::OPAQUE,
        0..1,
        -1,
        metrics.height,
        -3..h,
        (5, 7),
        false,
    );
    let red = color::test_helpers::indexed(1);
    assert_eq!(
        painted(&rects, 0, -3),
        Some(red),
        "band top above the red cell"
    );
    assert_eq!(
        painted(&rects, 0, h - 1),
        Some(red),
        "bottom of the red cell's slot"
    );
    assert_eq!(painted(&rects, -5, -3), Some(red), "left edge of the band");
    assert_eq!(
        painted(&rects, 0, h),
        None,
        "the second row is not part of the band"
    );
    assert_eq!(painted(&rects, w, 0), None, "a default cell needs no fill");
    assert_eq!(painted(&rects, 3 * w, 0), None, "right of a default cell");

    // Of two rows, the first continues up and the second down, each to its own side edges.
    let first_row = -2;
    let rects = band_rects(
        &state,
        &Paints::default(),
        metrics,
        Transparency::OPAQUE,
        0..2,
        first_row,
        metrics.height,
        -3..2 * h,
        (5, 7),
        false,
    );
    let blue = color::test_helpers::indexed(4);
    let boundary = first_row + h;
    assert_eq!(painted(&rects, -5, -3), Some(red));
    assert_eq!(painted(&rects, 0, boundary - 1), Some(red));
    assert_eq!(painted(&rects, 0, boundary), None, "the second row's cell");
    assert_eq!(painted(&rects, 2 * w, boundary - 1), None);
    assert_eq!(painted(&rects, 2 * w, boundary), Some(blue));
    assert_eq!(painted(&rects, 3 * w + 6, 2 * h - 1), Some(blue));
    assert_eq!(painted(&rects, 2 * w, 2 * h), None, "below the band");

    // Rows closer together than cells meet at their pitch. The origin is above the window then.
    let pitch = h - 4;
    let (top, bottom) = (5, 2 * h);
    let first_row = top + 1;
    let rects = band_rects(
        &state,
        &Paints::default(),
        metrics,
        Transparency::OPAQUE,
        0..2,
        first_row,
        pitch as u32,
        top..bottom,
        (5, 7),
        false,
    );
    let boundary = first_row + pitch;
    assert_eq!(painted(&rects, 0, top - 1), None, "above the window");
    assert_eq!(painted(&rects, 0, top), Some(red));
    assert_eq!(painted(&rects, 0, boundary - 1), Some(red));
    assert_eq!(painted(&rects, 0, boundary), None);
    assert_eq!(painted(&rects, 2 * w, boundary - 1), None);
    assert_eq!(painted(&rects, 2 * w, boundary), Some(blue));
    assert_eq!(painted(&rects, 2 * w, bottom - 1), Some(blue));
    assert_eq!(painted(&rects, 2 * w, bottom), None);
}

/// The padding beside a band's rows is the band's: extended padding has them a cell apart.
#[test]
fn extended_padding_stops_below_a_notch_band() {
    let state = edge_state();
    let metrics = cache().metrics();
    let (w, h) = (metrics.width as i32, metrics.height as i32);
    let whole = padding_rects(
        &state,
        &Paints::default(),
        metrics,
        Transparency::OPAQUE,
        margins(),
    );
    let red = color::test_helpers::indexed(1);
    let blue = color::test_helpers::indexed(4);
    let grid_right = state.size().cols as i32 * w;
    assert_eq!(painted(&whole, -1, 0), Some(red));
    assert_eq!(painted(&whole, grid_right, h), Some(blue));
    let mut rects = whole.clone();
    let top = h + 2;
    keep_below(&mut rects, top);
    assert!(rects.iter().all(|rect| rect.y >= top && rect.height > 0));
    for y in top..whole
        .iter()
        .map(|rect| rect.y + rect.height as i32)
        .max()
        .unwrap()
    {
        for x in [-1, 0, grid_right] {
            assert_eq!(painted(&rects, x, y), painted(&whole, x, y), "{x}, {y}");
        }
    }
}

#[test]
fn see_through_padding_paints_only_cells_with_their_own_background() {
    let state = Painter::state(1, 2, |painter| {
        painter.styled(0, 0, "a", |cell| {
            cell.bg = WireColor::Indexed(1).pack();
        });
        painter.text(0, 1, "b");
    });
    let paints = Paints {
        background: color::test_helpers::indexed(1),
        ..Default::default()
    };
    let metrics = cache().metrics();
    let see_through = Transparency {
        opacity: 0.5,
        mode: OpacityMode::Background,
    };
    let rects = padding_rects(&state, &paints, metrics, see_through, margins());
    assert_eq!(
        painted(&rects, -1, 0),
        Some(color::test_helpers::indexed(1))
    );
    assert_eq!(
        painted(&rects, 2 * metrics.width as i32, 0),
        None,
        "a default-background edge must stay see-through like the grid"
    );

    let opaque = padding_rects(&state, &paints, metrics, Transparency::OPAQUE, margins());
    assert_eq!(
        painted(&opaque, -1, 0),
        None,
        "an opaque window leaves a cell matching the clear colour to the clear"
    );
}

#[test]
fn see_through_padding_lets_a_theme_default_edge_through() {
    use yinz_types::structured_render::ATTR_THEME_BACKGROUND;
    let theme = WireColor::Rgb(30, 20, 40);
    let state = Painter::state(1, 2, |painter| {
        painter.styled(0, 0, "a", |cell| {
            cell.bg = theme.pack();
            cell.attrs |= ATTR_THEME_BACKGROUND;
        });
        painter.styled(0, 1, "b", |cell| cell.bg = theme.pack());
    });
    let paints = Paints {
        background: [30, 20, 40],
        ..Paints::default()
    };
    let metrics = cache().metrics();
    let see_through = Transparency {
        opacity: 0.5,
        mode: OpacityMode::Background,
    };
    let rects = padding_rects(&state, &paints, metrics, see_through, margins());
    assert_eq!(painted(&rects, -1, 0), None, "a theme default edge");
    assert_eq!(
        painted(&rects, 2 * metrics.width as i32, 0),
        Some([30, 20, 40]),
        "the same color chosen by a program extends solid"
    );
    // A pane theme the window's `theme` does not name keeps its own color.
    let other = Paints::default();
    let rects = padding_rects(&state, &other, metrics, see_through, margins());
    assert_eq!(
        painted(&rects, -1, 0),
        Some([30, 20, 40]),
        "a theme default edge unlike the window's clear extends solid"
    );
    let opaque = padding_rects(&state, &other, metrics, Transparency::OPAQUE, margins());
    assert_eq!(
        painted(&opaque, -1, 0),
        Some([30, 20, 40]),
        "an opaque window extends the theme background"
    );
}

#[test]
fn everything_mode_and_full_opacity_pad_like_an_opaque_window() {
    let state = Painter::state(1, 2, |painter| {
        painter.styled(0, 0, "a", |cell| {
            cell.bg = WireColor::Indexed(1).pack();
        });
        painter.text(0, 1, "b");
    });
    let paints = Paints {
        background: color::test_helpers::indexed(1),
        ..Default::default()
    };
    let metrics = cache().metrics();
    let opaque = padding_rects(&state, &paints, metrics, Transparency::OPAQUE, margins());
    for transparency in [
        Transparency {
            opacity: 0.5,
            mode: OpacityMode::Everything,
        },
        Transparency {
            opacity: 1.0,
            mode: OpacityMode::Everything,
        },
        Transparency {
            opacity: 1.0,
            mode: OpacityMode::Background,
        },
    ] {
        assert!(!transparency.see_through_background(), "{transparency:?}");
        assert_eq!(transparency.clear_alpha(), 1.0, "{transparency:?}");
        assert_eq!(
            padding_rects(&state, &paints, metrics, transparency, margins()),
            opaque,
            "{transparency:?}"
        );
    }
    // Only everything mode below 1 fades, and background mode below 1 alone
    // makes the clear see-through.
    let fade = |opacity, mode| Transparency { opacity, mode }.fade();
    assert_eq!(fade(0.5, OpacityMode::Everything), Some(0.5));
    assert_eq!(fade(0.0, OpacityMode::Everything), Some(0.0));
    assert_eq!(fade(1.0, OpacityMode::Everything), None);
    assert_eq!(fade(0.5, OpacityMode::Background), None);
    let background = Transparency {
        opacity: 0.5,
        mode: OpacityMode::Background,
    };
    assert!(background.see_through_background());
    assert_eq!(background.clear_alpha(), 0.5);
}

#[test]
fn padding_with_no_margins_draws_nothing() {
    let rects = padding_rects(
        &edge_state(),
        &Paints::default(),
        cache().metrics(),
        Transparency::OPAQUE,
        Margins::default(),
    );
    assert!(rects.is_empty(), "{:?}", rects);
}

fn decoration_rows(scene: &Scene) -> Vec<i32> {
    let mut rows: Vec<i32> = scene.rects.iter().map(|rect| rect.y).collect();
    rows.sort_unstable();
    rows.dedup();
    rows
}

#[test]
fn a_dotted_underline_is_one_stroke_on_and_two_off() {
    let scene = scene_of(1, 8, underlined(UNDERLINE_DOTTED));
    let metrics = cache().metrics();
    assert!(!scene.rects.is_empty());
    for rect in &scene.rects {
        assert_eq!(rect.width, 1, "{:?}", rect);
        assert_eq!(rect.x % 3, 0, "the dots left their period: {:?}", rect);
        assert_eq!(rect.y, metrics.underline_top as i32);
    }
}

#[test]
fn a_dotted_pattern_runs_on_across_a_cell_boundary() {
    let scene = scene_of(1, 8, underlined(UNDERLINE_DOTTED));
    let metrics = cache().metrics();
    let columns: Vec<u32> = scene.rects.iter().map(|rect| rect.x as u32).collect();
    let spans: Vec<u32> = columns.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        spans.iter().all(|span| *span == 3),
        "the pattern restarted at a cell boundary: {:?}",
        columns
    );
    assert!(columns.iter().any(|x| *x >= metrics.width));
}

#[test]
fn a_dashed_underline_is_half_a_cell_on_and_half_off() {
    let scene = scene_of(1, 8, underlined(UNDERLINE_DASHED));
    let metrics = cache().metrics();
    let dash = metrics.width / 2;
    for rect in &scene.rects {
        assert!(
            rect.x as u32 % metrics.width < dash,
            "a dash landed in the gap: {:?}",
            rect
        );
    }
    assert_eq!(scene.rects.len() as u32, dash * 4);
}

#[test]
fn an_undercurl_swings_evenly_around_the_underline_position() {
    let scene = scene_of(1, 8, underlined(UNDERLINE_CURLY));
    let metrics = cache().metrics();
    let rows = decoration_rows(&scene);
    let centre = metrics.underline_top as i32;
    let amplitude = (metrics.height / 10).max(2 * metrics.stroke) as i32;
    assert_eq!(rows.first().copied(), Some(centre - amplitude));
    assert_eq!(rows.last().copied(), Some(centre + amplitude));
    assert!(rows.contains(&centre));
}

#[test]
fn an_undercurl_completes_one_cycle_per_cell() {
    let scene = scene_of(1, 8, |painter| {
        painter.styled(0, 0, "ab", |cell| {
            cell.attrs |= UNDERLINE_CURLY << yinz_types::structured_render::UNDERLINE_SHIFT;
        });
    });
    let metrics = cache().metrics();
    let trough = scene
        .rects
        .iter()
        .filter(|rect| rect.y == (metrics.underline_top + 2) as i32)
        .count();
    assert_eq!(trough, 2, "expected one trough per cell");
}

#[test]
fn every_underline_style_stays_inside_its_own_row() {
    let metrics = cache().metrics();
    for style in [
        UNDERLINE_STRAIGHT,
        UNDERLINE_DOUBLE,
        UNDERLINE_CURLY,
        UNDERLINE_DOTTED,
        UNDERLINE_DASHED,
    ] {
        let scene = scene_of(2, 8, underlined(style));
        for rect in &scene.rects {
            assert!(rect.y >= 0, "{} left the frame: {:?}", style, rect);
            assert!(
                rect.y + rect.height as i32 <= metrics.height as i32,
                "{} bled into the row below: {:?}",
                style,
                rect
            );
        }
    }
    let struck = scene_of(2, 8, |painter| {
        painter.styled(0, 0, "abcd", |cell| cell.attrs |= ATTR_STRIKE);
    });
    for rect in &struck.rects {
        assert!(rect.y >= 0 && rect.y + rect.height as i32 <= metrics.height as i32);
    }
}

#[test]
fn a_doubled_font_size_doubles_the_decoration_geometry() {
    let mut cache = GlyphCache::new(FontStack::embedded(DEFAULT_FONT_SIZE * 2.0).unwrap());
    let metrics = cache.metrics();
    let state = Painter::state(1, 8, underlined(UNDERLINE_CURLY));
    let scene = build(&state, &mut cache);
    let rows = decoration_rows(&scene);
    let amplitude = (metrics.height / 10).max(2 * metrics.stroke) as i32;
    assert_eq!(amplitude, 4);
    assert_eq!(
        rows.last().copied().unwrap() - rows.first().copied().unwrap(),
        amplitude * 2
    );
}

#[test]
fn strikeout_sits_above_the_underline() {
    let scene = scene_of(1, 2, |painter| {
        painter.styled(0, 0, "A", |cell| cell.attrs |= ATTR_STRIKE);
    });
    let metrics = cache().metrics();
    let stroke = scene
        .rects
        .iter()
        .find(|rect| rect.height == metrics.stroke)
        .unwrap();
    assert_eq!(stroke.y, metrics.strikeout_top as i32);
    assert!(stroke.y < metrics.underline_top as i32);
}

#[test]
fn a_block_cursor_inverts_its_cell() {
    let scene = scene_of(1, 4, |painter| {
        painter.text(0, 0, "A");
        painter.cursor(0, 0, CursorShape::Block);
    });
    let metrics = cache().metrics();
    assert!(scene.rects.iter().any(|rect| rect.x == 0
        && rect.width == metrics.width
        && rect.height == metrics.height
        && rect.color == color::DEFAULT_FOREGROUND));
    assert_eq!(scene.glyphs[0].color, color::DEFAULT_BACKGROUND);
}

/// The color last filled over each of the first `cells` cells of a row.
fn fills(scene: &Scene, cells: i32) -> Vec<Option<Srgb>> {
    let filled = |cell: i32| {
        let over = |rect: &&Rect| {
            rect.height == 20 && rect.x <= cell * 8 && (cell + 1) * 8 <= rect.x + rect.width as i32
        };
        scene.rects.iter().rev().find(over).map(|rect| rect.color)
    };
    (0..cells).map(filled).collect()
}

/// The colors of the glyphs in each of the first `cells` cells of a row.
fn inks(scene: &Scene, cells: i32) -> Vec<Vec<Srgb>> {
    let drawn = |cell: i32| {
        let over = |quad: &&GlyphQuad| {
            quad.x < (cell + 1) * 8 && cell * 8 < quad.x + quad.entry.width as i32
        };
        let glyphs = scene.glyphs.iter().filter(over);
        glyphs.map(|quad| quad.color).collect()
    };
    (0..cells).map(drawn).collect()
}

const ICON_COLOR: Srgb = [200, 100, 50];

fn paint_icon(painter: &mut Painter, hidden: bool) {
    painter.styled(0, 0, "\u{3012}", |cell| {
        cell.fg = WireColor::Rgb(200, 100, 50).pack();
        if hidden {
            cell.attrs |= ATTR_HIDDEN;
        }
    });
    painter.text(0, 1, " ");
}

#[test]
fn a_block_cursor_inverts_both_cells_of_a_wide_character() {
    for col in [0, 1] {
        let scene = scene_of(1, 4, |painter| {
            painter.wide(0, 0, '\u{4f60}');
            painter.cursor(0, col, CursorShape::Block);
        });
        let cursor = Some(DEFAULT_FOREGROUND);
        assert_eq!(fills(&scene, 3), [cursor, cursor, None], "{col}");
        assert_eq!(scene.glyphs.len(), 1, "{col}");
        assert_eq!(scene.glyphs[0].color, DEFAULT_BACKGROUND, "{col}");
    }
}

#[test]
fn a_block_cursor_inverts_both_cells_of_composed_wide_text() {
    let state = Painter::state(1, 6, |painter| painter.cursor(0, 1, CursorShape::Block));
    let preedit = Preedit::new("\u{4f60}", Some((0, 0)));
    let scene = composing(&state, &mut cache(), Some(&preedit));
    let cursor = Some(DEFAULT_FOREGROUND);
    assert_eq!(fills(&scene, 4), [None, cursor, cursor, None]);
    assert_eq!(scene.glyphs[0].color, DEFAULT_BACKGROUND);
}

#[test]
fn an_outlined_or_underline_cursor_is_as_wide_as_its_character() {
    let background = [12, 34, 56];
    for col in [0, 1] {
        for (shape, hollow) in [
            (CursorShape::Block, true),
            (CursorShape::Underline, false),
            (CursorShape::Beam, false),
        ] {
            let scene = scene_with_cursor(
                1,
                4,
                |painter| {
                    painter.wide_styled(0, 0, '\u{4f60}', |cell| {
                        cell.bg = WireColor::Rgb(12, 34, 56).pack();
                    });
                    painter.cursor(0, col, shape);
                },
                CursorOptions {
                    shape: None,
                    blink: None,
                    hollow,
                },
                BlinkPhase::On,
            );
            let drawn: Vec<_> = scene
                .rects
                .iter()
                .skip_while(|rect| rect.color == background)
                .map(|rect| (rect.x, rect.y, rect.width, rect.height))
                .collect();
            let expected = match shape {
                CursorShape::Underline => vec![(0, 19, 16, 1)],
                CursorShape::Beam => vec![(0, 0, 1, 20)],
                _ => vec![(0, 0, 16, 1), (0, 19, 16, 1), (0, 0, 1, 20), (15, 0, 1, 20)],
            };
            assert_eq!(drawn, expected, "{shape:?} at {col}: nothing may cover it");
        }
    }
}

#[test]
fn an_outlined_cursor_on_a_half_selected_character_has_the_color_of_its_first_cell() {
    use crate::emulation::selection::Selection;
    let state = Painter::state(1, 4, |painter| {
        painter.wide(0, 1, '\u{4f60}');
        painter.cursor(0, 1, CursorShape::Block);
    });
    let paints = Paints::default();
    let mut cache = cache();
    for (selection, expected) in [
        (Selection::at(0, 2).extended_to(0, 3), DEFAULT_FOREGROUND),
        (Selection::at(0, 0).extended_to(0, 1), DEFAULT_BACKGROUND),
    ] {
        let inputs = SceneInputs {
            state: &state,
            phase: BlinkPhase::On,
            paints: &paints,
            cursor: CursorOptions {
                shape: None,
                blink: None,
                hollow: true,
            },
            hovered_link: None,
            preedit: None,
        };
        let context = RowContext::new(inputs, &cache).with_selection(Some(&selection));
        let mut row = RowScene::default();
        build_row(
            &context,
            &mut cache,
            0,
            &mut RowScratch::default(),
            &mut row,
        );
        let outline = row
            .rects
            .iter()
            .filter(|rect| rect.height == 1 || rect.width == 1);
        let colors: Vec<_> = outline.map(|rect| rect.color).collect();
        assert_eq!(colors, [expected; 4], "{selection:?}");
        assert_eq!(context.cursor_trail_state().0.color, expected);
    }
}

#[test]
fn a_block_cursor_recolors_only_its_cell_of_an_icon_that_spreads() {
    let (ink, cursor) = (DEFAULT_BACKGROUND, Some(DEFAULT_FOREGROUND));
    let icon = |col: Option<usize>| {
        scene_of(1, 4, |painter| {
            paint_icon(painter, false);
            if let Some(col) = col {
                painter.cursor(0, col, CursorShape::Block);
            }
        })
    };
    let plain = icon(None);
    assert_eq!(
        plain.glyphs.len(),
        1,
        "the blank's own color does not count"
    );
    assert_eq!(inks(&plain, 2), [[ICON_COLOR], [ICON_COLOR]]);

    let on_icon = icon(Some(0));
    assert_eq!(fills(&on_icon, 2), [Some(ICON_COLOR), None]);
    assert_eq!(inks(&on_icon, 2), [[ink], [ICON_COLOR]]);

    let on_blank = icon(Some(1));
    assert_eq!(fills(&on_blank, 2), [None, cursor]);
    assert_eq!(inks(&on_blank, 2), [[ICON_COLOR], [ink]]);

    // Both halves together are the glyph as it is without a cursor.
    let whole = plain.glyphs[0];
    for scene in [on_icon, on_blank] {
        let [left, right] = scene.glyphs[..] else {
            panic!("{:?}", scene.glyphs);
        };
        assert_eq!((left.x, left.y), (whole.x, whole.y));
        assert_eq!((right.x, right.y), (8, whole.y));
        assert_eq!(left.entry.width + right.entry.width, whole.entry.width);
        assert_eq!(right.entry.x, left.entry.x + left.entry.width);
    }
}

#[test]
fn a_selection_recolors_only_its_cell_of_an_icon_that_spreads() {
    use crate::emulation::selection::Selection;
    // Cells 0 and 1, or cells 1 and 2.
    for (first, text, expected) in [
        (
            1,
            "x\u{3012} ",
            [[DEFAULT_BACKGROUND], [DEFAULT_FOREGROUND]],
        ),
        (
            0,
            "\u{3012} y",
            [[DEFAULT_FOREGROUND], [DEFAULT_BACKGROUND]],
        ),
    ] {
        let selection = match first {
            1 => Selection::at(0, 0).extended_to(0, 1),
            _ => Selection::at(0, 1).extended_to(0, 2),
        };
        let scene = contrasted_with(1.0, &Paints::default(), Some(&selection), |painter| {
            painter.text(0, 0, text);
        });
        assert_eq!(inks(&scene, 4)[first..first + 2], expected, "{text:?}");
    }
}

#[test]
fn a_cursor_beside_a_concealed_icon_does_not_reveal_half_of_it() {
    let scene = scene_of(1, 4, |painter| {
        paint_icon(painter, true);
        painter.cursor(0, 1, CursorShape::Block);
    });
    assert_eq!(fills(&scene, 2), [None, Some(DEFAULT_FOREGROUND)]);
    assert!(inks(&scene, 2)[1].is_empty(), "{:?}", scene.glyphs);
}

#[test]
fn a_cursor_trail_ends_as_wide_as_the_character_under_the_cursor() {
    use crate::render::cursor_trail::{CursorTrail, TrailMesh};
    let cache = cache();
    let metrics = cache.metrics();
    let paints = Paints::default();
    for (col, shape, end) in [
        (10, CursorShape::Block, 96.0),
        (11, CursorShape::Block, 96.0),
        (10, CursorShape::Underline, 96.0),
        (11, CursorShape::Beam, 81.0),
    ] {
        let mut trail = CursorTrail::default();
        let now = std::time::Instant::now();
        for cursor in [0, col] {
            let state = Painter::state(1, 16, |painter| {
                painter.wide(0, 10, '\u{4f60}');
                painter.cursor(0, cursor, shape);
            });
            let inputs = SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            };
            let (snapshot, _) = RowContext::new(inputs, &cache).cursor_trail_state();
            trail.observe(snapshot, state.size(), metrics, true, now);
        }
        let mut mesh = TrailMesh::default();
        assert!(trail.sample(now, &mut mesh));
        let right = mesh.vertices.iter().map(|vertex| vertex.x);
        assert_eq!(right.fold(0.0, f32::max), end, "{shape:?} at {col}");
    }
}

#[test]
fn cursor_trail_matches_the_rendered_block_fill_on_concealed_cells() {
    let mut cache = cache();
    let metrics = cache.metrics();
    let cell_background = [12, 34, 56];
    for (shape, concealed) in [(CursorShape::Default, false), (CursorShape::Block, true)] {
        let state = Painter::state(1, 4, |painter| {
            painter.styled(0, 2, "x", |cell| {
                cell.bg = WireColor::Rgb(12, 34, 56).pack();
                if concealed {
                    cell.attrs |= ATTR_HIDDEN;
                }
            });
            painter.cursor(0, 2, shape);
        });
        for override_color in [None, Some([45, 67, 89])] {
            let paints = Paints {
                cursor: override_color,
                ..Paints::default()
            };
            let inputs = SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            };
            let (snapshot, visible) = RowContext::new(inputs, &cache).cursor_trail_state();
            assert!(visible);
            assert_eq!(snapshot.shape, CursorShape::Block);
            let expected = override_color.unwrap_or(if concealed {
                cell_background
            } else {
                paints.foreground
            });
            assert_eq!(snapshot.color, expected);
            let scene = build_once(inputs, &mut cache);
            assert!(scene
                .rects
                .iter()
                .any(|rect| rect.x == (2 * metrics.width) as i32
                    && rect.width == metrics.width
                    && rect.height == metrics.height
                    && rect.color == snapshot.color));
        }
    }
}

#[test]
fn a_beam_cursor_is_a_narrow_full_height_stroke() {
    let scene = scene_of(1, 4, |painter| painter.cursor(0, 0, CursorShape::Beam));
    let metrics = cache().metrics();
    let beam = scene
        .rects
        .iter()
        .find(|rect| rect.height == metrics.height)
        .unwrap();
    assert_eq!(beam.width, metrics.stroke);
    assert_eq!(beam.x, 0);
}

#[test]
fn an_underline_cursor_is_a_stroke_along_the_bottom_of_its_cell() {
    let scene = scene_of(1, 4, |painter| painter.cursor(0, 0, CursorShape::Underline));
    let metrics = cache().metrics();
    let rect = scene.rects.first().expect("no cursor rectangle");
    assert_eq!(rect.width, metrics.width);
    assert_eq!(rect.height, metrics.stroke);
    assert_eq!(rect.y, (metrics.height - metrics.stroke) as i32);
}

#[test]
fn a_hidden_cursor_emits_nothing() {
    let scene = scene_of(1, 4, |_| {});
    assert!(scene.rects.is_empty(), "{:?}", scene.rects);
}

#[test]
fn a_wide_fallback_symbol_spreads_into_a_blank_neighbour_instead_of_shrinking() {
    let glyph_of = |text: &str| {
        let scene = scene_of(1, 4, |painter| painter.text(0, 0, text));
        scene
            .glyphs
            .iter()
            .find(|quad| quad.x < 8)
            .copied()
            .expect("the symbol drew nothing")
    };
    let spread = glyph_of("\u{3012} ");
    let crowded = glyph_of("\u{3012}x");
    assert!(
        spread.entry.height > crowded.entry.height,
        "{:?} vs {:?}",
        spread.entry,
        crowded.entry
    );
    assert!(spread.x >= 0 && spread.x + spread.entry.width as i32 <= 16);
    assert!(crowded.entry.width <= 10, "{:?}", crowded.entry);
}

#[test]
fn nothing_spreads_past_the_last_column_or_into_a_neighbour_with_text() {
    let spill = |text: &str, col: usize| {
        let state = Painter::state(1, 3, |painter| painter.text(0, 0, text));
        let paints = Paints::default();
        let cells: Vec<RowCell> = (0..3)
            .map(|col| {
                let cell = state.screen().cell(0, col);
                let occupancy = state.occupancy(0, col);
                RowCell {
                    cell,
                    occupancy,
                    paint: paint_of(cell, occupancy, &paints, None),
                    ink: [0; 3],
                    highlighted: false,
                    explicit_background: false,
                    distinct: false,
                    on_cursor: false,
                    inverted_by_cursor: false,
                    composing: false,
                    held: false,
                    cluster: false,
                    continuation: false,
                    complex: false,
                    unit_end: col + 1,
                    down: 0,
                    moved: None,
                }
            })
            .collect();
        spill_room(&cells, state.geometry(), 0, col)
    };
    assert_eq!(spill("ab ", 0), 0);
    assert_eq!(spill("a  ", 0), 1);
    assert_eq!(spill("ab ", 2), 0);
}

#[test]
fn a_wide_character_spacer_draws_no_glyph_of_its_own() {
    let scene = scene_of(1, 6, |painter| painter.wide(0, 0, '\u{2500}'));
    assert_eq!(scene.glyphs.len(), 1);
}

#[test]
fn a_cjk_character_is_drawn_once_across_two_cells() {
    let scene = scene_of(1, 6, |painter| painter.wide(0, 0, '\u{4f60}'));
    assert_eq!(scene.glyphs.len(), 1);
    let quad = scene.glyphs[0];
    assert!(quad.entry.width > 8, "{:?}", quad.entry);
    assert!(quad.entry.width <= 16, "{:?}", quad.entry);
    assert!(quad.x >= 0 && quad.x + quad.entry.width as i32 <= 16);
}

#[test]
fn an_emoji_lands_in_the_color_list_rather_than_the_mask_list() {
    let scene = scene_of(1, 6, |painter| painter.wide(0, 0, '\u{1f600}'));
    assert!(scene.glyphs.is_empty(), "{:?}", scene.glyphs);
    assert_eq!(scene.color_glyphs.len(), 1);
    assert_eq!(scene.color_glyphs[0].color, OPAQUE);
}

#[test]
fn a_dimmed_emoji_is_tinted_rather_than_recolored() {
    let scene = scene_of(1, 6, |painter| {
        painter.wide_styled(0, 0, '\u{1f600}', |cell| cell.attrs |= ATTR_DIM);
    });
    assert_eq!(scene.color_glyphs[0].color, color::dim(OPAQUE));
}

#[test]
fn a_hidden_emoji_is_not_drawn_at_all() {
    let scene = scene_of(1, 6, |painter| {
        painter.wide_styled(0, 0, '\u{1f600}', |cell| cell.attrs |= ATTR_HIDDEN);
    });
    assert!(scene.color_glyphs.is_empty(), "{:?}", scene.color_glyphs);
}

#[test]
fn a_codepoint_no_face_carries_is_drawn_as_a_box() {
    let scene = scene_of(1, 6, |painter| painter.text(0, 0, "\u{10fffd}"));
    assert!(scene.glyphs.is_empty(), "{:?}", scene.glyphs);
    assert_eq!(scene.rects.len(), 4, "{:?}", scene.rects);
    assert!(scene
        .rects
        .iter()
        .all(|rect| rect.color == color::DEFAULT_FOREGROUND));
}

#[test]
fn a_variation_selector_is_not_drawn() {
    let scene = scene_of(1, 6, |painter| painter.text(0, 0, "A\u{fe0f}"));
    assert_eq!(scene.glyphs.len(), 1);
    assert!(scene.rects.is_empty(), "{:?}", scene.rects);
}

fn image(id: u64, width: u32, height: u32) -> GraphicsRecord {
    painter::residency(id, width, height, [255, 128, 0, 255])
}

fn scene_with_graphics(rows: usize, cols: usize, records: &[GraphicsRecord]) -> Scene {
    let state = Painter::state(rows, cols, |painter| painter.graphics(records));
    build(&state, &mut cache())
}

#[test]
fn a_placement_becomes_a_quad_at_the_cell_it_names() {
    let scene = scene_with_graphics(
        4,
        8,
        &[
            image(1, 16, 40),
            Place::of(1, 16, 40).at(1, 2).offset(2, 3).record(),
        ],
    );
    assert_eq!(scene.images.len(), 1);
    let quad = &scene.images[0];
    assert_eq!((quad.x, quad.y), (2 * 8 + 2, 20 + 3));
    assert_eq!((quad.width, quad.height), (16, 40));
    assert_eq!((quad.source_x, quad.source_y), (0, 0));
    assert_eq!(scene.resident_images, vec![ImageKey::Kitty(1)]);
}

#[test]
fn a_cropped_placement_carries_the_source_offset_and_extent() {
    let scene = scene_with_graphics(
        4,
        8,
        &[
            image(1, 16, 40),
            Place::of(1, 16, 40).cropped(4, 6, 8, 10).record(),
        ],
    );
    let quad = &scene.images[0];
    assert_eq!((quad.source_x, quad.source_y), (4, 6));
    assert_eq!((quad.width, quad.height), (8, 10));
}

fn clipping_pane(x: u16, y: u16, cols: u16, rows: u16) -> PaneRect {
    PaneRect {
        x,
        y,
        cols,
        rows,
        top: 0,
        bottom: 0,
        left: 0,
        right: 0,
        flags: PANE_SELECTABLE,
    }
}

fn quad_at(x: i32, y: i32, width: u32, height: u32) -> ImageQuad {
    ImageQuad {
        key: ImageKey::Kitty(1),
        revision: 0,
        x,
        y,
        width,
        height,
        source_x: 0,
        source_y: 0,
        z: 0,
        image: Rc::new(Image {
            width,
            height,
            pixels: vec![0; (width * height * 4) as usize],
        }),
    }
}

fn metrics_of(width: u32, height: u32) -> CellMetrics {
    CellMetrics {
        width,
        height,
        ..cache().metrics()
    }
}

#[test]
fn an_image_inside_its_pane_is_left_alone() {
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 8, 4)],
    };
    let quad = quad_at(16, 20, 16, 20);
    let clipped =
        clip_to_owning_pane(quad.clone(), 2, 1, &geometry, metrics_of(8, 20)).expect("kept");
    assert_eq!(clipped, quad);
}

#[test]
fn an_image_beneath_a_popup_is_clipped_to_its_pane_not_to_the_popup() {
    let popup = PaneRect {
        x: 1,
        y: 0,
        cols: 3,
        rows: 2,
        flags: yinz_types::structured_render::PANE_POPUP,
        ..Default::default()
    };
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 8, 4), popup],
    };
    let metrics = metrics_of(8, 20);
    // Anchored at column 2, row 1: inside the popup, which is the topmost rect there.
    let quad = quad_at(16, 20, 48, 40);
    let clipped = clip_to_owning_pane(quad.clone(), 2, 1, &geometry, metrics).expect("kept");
    assert_eq!(
        clipped, quad,
        "the popup's three columns do not cut an image its pane holds whole"
    );
    let clipped = clip_to_owning_pane(quad_at(16, 20, 64, 20), 2, 1, &geometry, metrics)
        .expect("the part inside the pane survives");
    assert_eq!(
        (clipped.x, clipped.width),
        (16, 48),
        "the pane's edge cuts it"
    );
}

#[test]
fn an_image_straddling_a_pane_edge_is_cut_at_the_edge() {
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 4, 4), clipping_pane(4, 0, 4, 4)],
    };
    let metrics = metrics_of(8, 20);
    let clipped = clip_to_owning_pane(quad_at(16, 0, 32, 20), 2, 0, &geometry, metrics)
        .expect("the part inside the pane survives");
    assert_eq!(
        (clipped.x, clipped.width),
        (16, 16),
        "an image starting at column 2 of a four-column pane keeps two columns"
    );
    assert_eq!(
        (clipped.source_x, clipped.source_y),
        (0, 0),
        "cutting the right edge does not move the source origin"
    );
    assert_eq!((clipped.y, clipped.height), (0, 20));
}

#[test]
fn an_image_cut_on_its_left_and_top_carries_the_source_origin_with_it() {
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(2, 1, 6, 3)],
    };
    let metrics = metrics_of(8, 20);
    let clipped = clip_to_owning_pane(quad_at(0, 0, 64, 80), 3, 1, &geometry, metrics)
        .expect("the part inside the pane survives");
    assert_eq!((clipped.x, clipped.y), (16, 20));
    assert_eq!((clipped.source_x, clipped.source_y), (16, 20));
    assert_eq!((clipped.width, clipped.height), (48, 60));
}

#[test]
fn an_image_wholly_outside_its_pane_is_dropped() {
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 4, 4)],
    };
    assert_eq!(
        clip_to_owning_pane(quad_at(64, 0, 32, 20), 0, 0, &geometry, metrics_of(8, 20)),
        None
    );
}

#[test]
fn an_image_whose_cell_belongs_to_no_pane_is_left_unclipped() {
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 4, 4)],
    };
    let quad = quad_at(64, 0, 32, 20);
    assert_eq!(
        clip_to_owning_pane(quad.clone(), 8, 0, &geometry, metrics_of(8, 20)),
        Some(quad),
        "a placement the layout does not describe keeps the behaviour it had"
    );
}

#[test]
fn an_image_under_a_floating_pane_is_clipped_to_the_pane_its_origin_falls_in() {
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 8, 4), clipping_pane(4, 0, 4, 4)],
    };
    let metrics = metrics_of(8, 20);
    let under = clip_to_owning_pane(quad_at(0, 0, 64, 20), 0, 0, &geometry, metrics)
        .expect("the tiled pane still owns the image");
    assert_eq!(
        (under.x, under.width),
        (0, 64),
        "the floating pane above does not clip an image the pane below owns"
    );
    let over = clip_to_owning_pane(quad_at(32, 0, 64, 20), 4, 0, &geometry, metrics)
        .expect("the floating pane owns an image placed inside it");
    assert_eq!(
        (over.x, over.width),
        (32, 32),
        "an image placed in the floating pane is cut at the floating pane's edge"
    );
}

#[test]
fn an_image_at_a_pane_edge_is_clipped_on_the_way_into_the_scene() {
    let state = Painter::state(4, 8, |painter| {
        painter.geometry(&GeometryRecord {
            panes: vec![clipping_pane(0, 0, 4, 4), clipping_pane(4, 0, 4, 4)],
        });
        painter.graphics(&[image(1, 64, 20), Place::of(1, 64, 20).at(0, 2).record()]);
    });
    let scene = build(&state, &mut cache());
    assert_eq!(scene.images.len(), 1);
    let quad = &scene.images[0];
    assert_eq!(
        (quad.x, quad.width),
        (2 * 8, 2 * 8),
        "the image is cut at the right edge of the pane it was placed in"
    );
}

#[test]
fn render_negotiation_clips_live_kitty_and_sixel_on_layout_change() {
    use yinz_types::{render_negotiation as caps, structured_render::FrameBuilder};
    let mut state = TerminalState::new(4, 8);
    state.negotiate(caps::Agreement::default(), None);
    for (seq, split) in [(1, 5), (2, 4)] {
        let mut frame = FrameBuilder::new(8, 4, seq);
        frame.set_full_repaint(seq == 1);
        frame.push_geometry(&GeometryRecord {
            panes: vec![
                clipping_pane(0, 0, split, 4),
                clipping_pane(split, 0, 8 - split, 4),
            ],
        });
        if seq == 1 {
            frame.extend_graphics(&[
                image(1, 64, 20),
                Place::of(1, 64, 20).at(0, 2).record(),
                painter::sixel_chunk(1, 2, 64, 6, &sixel(64, 6)),
            ]);
        }
        state.apply_frame(&frame.finish()).unwrap();
        let quads = images_of(&state, metrics_of(8, 20));
        assert_eq!(quads.len(), 2);
        for quad in quads {
            assert_eq!(
                (quad.x, quad.width, quad.source_x),
                (16, u32::from(split - 2) * 8, 0)
            );
            assert_eq!(quad.image.width, 64);
        }
    }
    let mut closed = FrameBuilder::new(8, 4, 3);
    closed.push_geometry(&GeometryRecord::default());
    state.apply_frame(&closed.finish()).unwrap();
    assert!(images_of(&state, metrics_of(8, 20)).is_empty());
    assert_eq!(state.sixels().chunks().count(), 0);
    assert_eq!(state.graphics().placements().count(), 0);
}

#[test]
fn render_negotiation_repeated_geometry_erases_sixel_pixels_in_place() {
    use yinz_types::{
        render_negotiation as caps,
        structured_render::{FrameBuilder, WireCell},
    };
    let mut state = TerminalState::new(2, 4);
    state.set_cell_size(8, 16);
    state.negotiate(caps::Agreement::default(), None);
    let geometry = GeometryRecord {
        panes: vec![clipping_pane(0, 0, 4, 2)],
    };
    let mut first = FrameBuilder::new(4, 2, 1);
    first.set_full_repaint(true);
    first.push_geometry(&geometry);
    first.extend_graphics(&[painter::sixel_chunk(0, 0, 16, 6, &sixel(16, 6))]);
    state.apply_frame(&first.finish()).unwrap();
    let pixels = state
        .sixels()
        .chunks()
        .next()
        .unwrap()
        .image
        .pixels
        .as_ptr();
    let mut delta = FrameBuilder::new(4, 2, 2);
    delta.push_geometry(&geometry);
    delta.push_row(0, 0, &[WireCell::BLANK]);
    state.apply_frame(&delta.finish()).unwrap();
    let remaining = &state.sixels().chunks().next().unwrap().image.pixels;
    assert_eq!(remaining.as_ptr(), pixels);
    assert_eq!(remaining[3], 0);
    assert_eq!(remaining[8 * 4 + 3], 255);
}

#[test]
fn render_negotiation_layout_delta_prunes_sixels_only_after_the_frame_applies() {
    use yinz_types::{
        render_negotiation as caps,
        structured_render::{FrameBuilder, WireCell},
    };
    let mut state = TerminalState::new(2, 4);
    state.set_cell_size(8, 16);
    state.negotiate(caps::Agreement::default(), None);
    let pane = clipping_pane(0, 0, 4, 2);
    let mut first = FrameBuilder::new(4, 2, 1);
    first.set_full_repaint(true);
    first.push_geometry(&GeometryRecord { panes: vec![pane] });
    first.extend_graphics(&[painter::sixel_chunk(0, 0, 16, 6, &sixel(16, 6))]);
    state.apply_frame(&first.finish()).unwrap();
    let geometry = GeometryRecord {
        panes: vec![PaneRect { left: 1, ..pane }],
    };
    let replacement = |cols| {
        let mut delta = FrameBuilder::new(cols, 2, 2);
        delta.push_geometry(&geometry);
        delta.push_row(0, 0, &[WireCell::BLANK]);
        delta.extend_graphics(&[painter::sixel_chunk(1, 1, 8, 6, &sixel(8, 6))]);
        delta.finish()
    };
    // A delta cannot resize the screen. Keep the previous layout and painted pixels.
    let stamp = state.graphics_stamp();
    assert!(state.apply_frame(&replacement(5)).is_err());
    assert_eq!(state.graphics_stamp(), stamp);
    assert_eq!(state.geometry().panes, [pane]);
    assert_eq!(state.sixels().chunks().next().unwrap().image.pixels[3], 255);

    assert_eq!(state.apply_frame(&replacement(4)).unwrap().seq, 2);
    assert_eq!(state.geometry(), &geometry);
    let chunks: Vec<_> = state
        .sixels()
        .chunks()
        .map(|c| (c.cell_x, c.cell_y))
        .collect();
    assert_eq!(chunks, [(1, 1)]);
}

#[test]
fn quads_are_ordered_by_z_index() {
    let scene = scene_with_graphics(
        4,
        8,
        &[
            image(1, 8, 20),
            image(2, 8, 20),
            Place::of(1, 8, 20).depth(5).record(),
            Place::of(2, 8, 20).depth(-3).record(),
        ],
    );
    assert_eq!(
        scene.images.iter().map(|quad| quad.z).collect::<Vec<_>>(),
        vec![-3, 5]
    );
    assert_eq!(
        scene.resident_images,
        vec![ImageKey::Kitty(1), ImageKey::Kitty(2)]
    );
}

#[test]
fn a_resident_image_with_no_placement_emits_no_quad() {
    let scene = scene_with_graphics(2, 4, &[image(1, 8, 20)]);
    assert!(scene.images.is_empty());
    assert_eq!(scene.resident_images, vec![ImageKey::Kitty(1)]);
}

#[test]
fn a_deleted_image_leaves_neither_quad_nor_residency() {
    let scene = scene_with_graphics(
        2,
        4,
        &[
            image(1, 8, 20),
            Place::of(1, 8, 20).record(),
            GraphicsRecord::DeleteImage { id: 1 },
        ],
    );
    assert!(scene.images.is_empty());
    assert!(scene.resident_images.is_empty());
}

fn sixel(width: usize, height: usize) -> String {
    format!(
        "\u{1b}P0;1;0q\"1;1;{};{}#0;2;100;0;0!{}~\u{1b}\\",
        width, height, width
    )
}

#[test]
fn a_sixel_chunk_becomes_a_quad_at_the_cell_its_record_names() {
    let scene = scene_with_graphics(4, 8, &[painter::sixel_chunk(1, 2, 24, 6, &sixel(24, 6))]);
    assert_eq!(scene.images.len(), 1);
    let quad = &scene.images[0];
    assert_eq!((quad.x, quad.y), (2 * 8, 20));
    assert_eq!((quad.width, quad.height), (24, 6));
    assert_eq!((quad.source_x, quad.source_y), (0, 0));
    assert_eq!(quad.z, 0);
    assert_eq!(scene.resident_images, vec![ImageKey::Sixel(1)]);
}

#[test]
fn a_sixel_chunk_is_drawn_under_the_kitty_images_that_share_its_z_index() {
    let scene = scene_with_graphics(
        4,
        16,
        &[
            image(1, 8, 20),
            Place::of(1, 8, 20).record(),
            painter::sixel_chunk(2, 0, 8, 6, &sixel(8, 6)),
        ],
    );
    assert_eq!(
        scene.images.iter().map(|quad| quad.key).collect::<Vec<_>>(),
        vec![ImageKey::Sixel(1), ImageKey::Kitty(1)]
    );
    assert_eq!(
        scene.resident_images,
        vec![ImageKey::Sixel(1), ImageKey::Kitty(1)]
    );
}

#[test]
fn the_scene_is_deterministic_for_one_frame() {
    let paint = |painter: &mut Painter| {
        painter.styled(0, 0, "heading", |cell| {
            cell.fg = WireColor::Named(3).pack();
            cell.attrs |= ATTR_BOLD;
        });
        painter.styled(1, 0, "body", |cell| {
            cell.attrs |= UNDERLINE_STRAIGHT << yinz_types::structured_render::UNDERLINE_SHIFT;
        });
    };
    assert_eq!(scene_of(4, 20, paint), scene_of(4, 20, paint));
}

#[test]
fn an_overlay_image_crosses_the_underlying_tiled_split() {
    let mut overlay = clipping_pane(2, 1, 4, 2);
    overlay.flags |= yinz_types::structured_render::PANE_FLOATING;
    let geometry = GeometryRecord {
        panes: vec![
            clipping_pane(0, 0, 4, 4),
            clipping_pane(4, 0, 4, 4),
            clipping_pane(2, 0, 2, 4),
            overlay,
        ],
    };
    let quad = quad_at(16, 20, 32, 20);
    assert_eq!(
        clip_to_owning_pane(quad.clone(), 2, 1, &geometry, metrics_of(8, 20)),
        Some(quad),
        "the overlay owns the full image above the tiled split and the narrower float"
    );
}

#[test]
fn cell_metrics_share_physical_origins_for_background_glyphs_cursor_and_decorations() {
    use crate::text::font::CellAdjust;
    for (width, height, w, h) in [(0.5, 0.5, 4, 10), (1.5, 1.25, 12, 25), (3.0, 3.0, 24, 60)] {
        for shape in [
            CursorShape::Block,
            CursorShape::Beam,
            CursorShape::Underline,
        ] {
            let mut cache = GlyphCache::new(
                FontOptions {
                    system_fonts: false,
                    ligatures: false,
                    cell: CellAdjust {
                        cell_width: width,
                        line_height: height,
                        ..Default::default()
                    },
                    ..Default::default()
                }
                .stack(1.0)
                .unwrap(),
            );
            let state = Painter::state(3, 12, |p| {
                p.styled(1, 1, "M", |cell| {
                    cell.bg = WireColor::Rgb(10, 20, 30).pack();
                    cell.attrs |= ATTR_STRIKE | (UNDERLINE_STRAIGHT << UNDERLINE_SHIFT);
                });
                p.wide(0, 2, '中');
                p.wide(0, 5, '😀');
                p.cluster(0, 8, "👩‍💻", 2);
                p.cluster(2, 0, "e\u{301}", 1);
                p.text(2, 2, "─");
                p.cursor(1, 10, shape);
            });
            let metrics = cache.metrics();
            assert_eq!((metrics.width, metrics.height), (w, h));
            let scene = build(&state, &mut cache);
            assert_eq!((scene.width, scene.height), (12 * w, 3 * h));
            assert!(scene.rects.contains(&Rect {
                x: w as i32,
                y: h as i32,
                width: w,
                height: h,
                color: [10, 20, 30]
            }));
            for top in [metrics.underline_top, metrics.strikeout_top] {
                assert!(scene.rects.iter().any(|r| r.x == w as i32
                    && r.y == (h + top) as i32
                    && r.width == w
                    && r.height == 1));
            }
            let glyph = match cache.glyph(FaceStyle::Regular, 'M', 1) {
                Lookup::Rendered(glyph) => glyph,
                _ => panic!("M raster"),
            };
            assert!(scene
                .glyphs
                .iter()
                .any(|q| q.x == w as i32 + glyph.entry.left
                    && q.y == (h + metrics.baseline) as i32 - glyph.entry.top
                    && q.entry == glyph.entry));
            let (x, y, cw, ch) = match shape {
                CursorShape::Beam => (10 * w, h, 1, h),
                CursorShape::Underline => (10 * w, 2 * h - 1, w, 1),
                _ => (10 * w, h, w, h),
            };
            assert!(scene
                .rects
                .iter()
                .any(|r| (r.x, r.y, r.width, r.height) == (x as i32, y as i32, cw, ch)));
            // CJK owns two logical columns. Pinned fallback fitting allows 25%
            // ink overhang for masks; its origin still uses those physical cells.
            let cjk = match cache.glyph(FaceStyle::Regular, '中', 2) {
                Lookup::Rendered(glyph) => glyph,
                _ => panic!("CJK raster"),
            };
            let quads: Vec<_> = scene
                .glyphs
                .iter()
                .filter(|q| {
                    q.entry == cjk.entry
                        && q.x == (2 * w) as i32 + cjk.entry.left
                        && q.y == metrics.baseline as i32 - cjk.entry.top
                })
                .collect();
            assert_eq!(quads.len(), 1);
            assert!(cjk.entry.width <= (2 * w) + w / 2);
            assert!(!scene.color_glyphs.is_empty());
            assert_eq!(state.screen().text_at(0, 2), "中");
        }
    }
}

#[test]
fn cell_metrics_structured_clusters_keep_logical_ownership_and_copy() {
    use crate::emulation::selection::Selection;
    for (text, budget) in [("e\u{301}", 1), ("👩‍💻", 2), ("👍🏽", 2)] {
        let state = Painter::state(3, 8, |p| p.cluster(1, 2, text, budget));
        assert_eq!(state.screen().text_at(1, 2), text);
        assert_eq!(state.screen().cell(1, 2).width as usize, budget);
        let selection = Selection::at(1, 2).extended_to(1, 2 + budget);
        assert_eq!(selection.text(state.screen()), text);
        for width in [0.5, 0.75, 1.0] {
            let options = FontOptions {
                system_fonts: false,
                cell: crate::text::font::CellAdjust {
                    cell_width: width,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut cache = GlyphCache::new(options.stack(1.0).unwrap());
            let scene = build(&state, &mut cache);
            let crate::render::atlas::ClusterLookup::Sprite(sprite) = cache.cluster_glyph(
                crate::text::font::FaceStyle::Regular,
                &crate::render::atlas::GlyphKey::of(text),
                budget as u32,
            ) else {
                panic!("lost {text} at {width}");
            };
            let left = (2 * cache.metrics().width) as i32;
            let right = left + budget as i32 * cache.metrics().width as i32;
            let (_, clipped) = runs::clipped(sprite.entry, left + sprite.entry.left, left, right)
                .expect("the cluster must have ink inside its logical columns");
            assert!(scene
                .glyphs
                .iter()
                .chain(&scene.color_glyphs)
                .any(|q| q.entry == clipped));
        }
    }
}
