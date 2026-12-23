use super::*;
use crate::emulation::color::{Paints, Srgb};
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::selection::Selection;
use crate::emulation::terminal::TerminalState;
use crate::render::retained::RetainedScene;
use crate::render::scene::tests::cache as grid_cache;
use crate::render::scene::{
    build_row, centred, row_places, BlinkPhase, ButtonEdges, CursorOptions, RowScratch, SceneInputs,
};
use crate::testing::painter::Painter;
use crate::text::font::labels_tests::{proportional, stack};
use crate::text::font::{CellMetrics, FontOptions, FontStack, LabelFont, DEFAULT_FONT_SIZE};
use yinz_types::structured_render::{
    ButtonCell, GeometryRecord, PaneRect, WireColor, ATTR_GROUP_CONTINUE, UNDERLINE_SHIFT,
    UNDERLINE_STRAIGHT,
};

const FACE: Srgb = [100, 120, 140];
const INK: Srgb = [250, 250, 250];

fn on_button(cell: &mut WireCell) {
    cell.bg = WireColor::Rgb(FACE[0], FACE[1], FACE[2]).pack();
    cell.fg = WireColor::Rgb(INK[0], INK[1], INK[2]).pack();
    cell.attrs |= ButtonCell::default().attrs();
}

fn cache() -> GlyphCache {
    GlyphCache::new(stack(Some(proportional()), None))
}

fn context<'a>(state: &'a TerminalState, paints: &'a Paints, cache: &GlyphCache) -> RowContext<'a> {
    RowContext::new(
        SceneInputs {
            state,
            phase: BlinkPhase::On,
            paints,
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        cache,
    )
}

fn row(state: &TerminalState, cache: &mut GlyphCache, selection: Option<&Selection>) -> RowScene {
    let mut out = RowScene::default();
    let paints = Paints::default();
    let context = context(state, &paints, cache).with_selection(selection);
    build_row(&context, cache, 0, &mut RowScratch::default(), &mut out);
    out
}

fn row_in(phase: BlinkPhase, state: &TerminalState, cache: &mut GlyphCache) -> RowScene {
    let mut out = RowScene::default();
    let paints = Paints::default();
    let mut context = context(state, &paints, cache);
    context.phase = phase;
    build_row(&context, cache, 0, &mut RowScratch::default(), &mut out);
    out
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

fn places(scene: &RowScene) -> Vec<(i32, i32)> {
    scene.glyphs.iter().map(|quad| (quad.x, quad.y)).collect()
}

/// The first and last pixel column of these glyphs.
fn extent(glyphs: &[GlyphQuad]) -> (i32, i32) {
    let left = glyphs.iter().map(|glyph| glyph.x).min().unwrap();
    let right = glyphs
        .iter()
        .map(|glyph| glyph.x + glyph.entry.width as i32)
        .max()
        .unwrap();
    (left, right)
}

/// Text of a button and what its cells have of their own.
type Part<'a> = (&'a str, fn(&mut WireCell));

/// A row of 24 cells with a button over these texts from the first cell.
fn styled_button(parts: &[Part<'_>]) -> TerminalState {
    Painter::state(2, 24, |painter| {
        let mut col = 0;
        for (text, style) in parts {
            painter.styled(0, col, text, |cell| {
                on_button(cell);
                style(cell);
            });
            col += text.chars().count();
        }
        painter.links(&[(1, "https://example.com")]);
        painter.hidden_cursor(1, 0);
    })
}

fn plain(_: &mut WireCell) {}

fn red(cell: &mut WireCell) {
    cell.fg = WireColor::Rgb(255, 0, 0).pack();
}

fn underlined(cell: &mut WireCell) {
    cell.attrs |= UNDERLINE_STRAIGHT << UNDERLINE_SHIFT;
}

/// A row of 24 cells with a button over `text` from the first cell.
fn button(text: &str) -> TerminalState {
    Painter::state(2, 24, |painter| {
        painter.styled(0, 0, text, on_button);
        painter.hidden_cursor(1, 0);
    })
}

fn found(text: &str) -> Vec<(Range<usize>, usize, usize)> {
    let state = button(text);
    let mut cache = cache();
    let paints = Paints::default();
    let context = context(&state, &paints, &cache);
    let mut scratch = RowScratch::default();
    build_row(
        &context,
        &mut cache,
        0,
        &mut scratch,
        &mut RowScene::default(),
    );
    segments(&scratch.row_paints, 0..text.chars().count(), &[])
        .into_iter()
        .map(|segment| (segment.cells, segment.before, segment.after))
        .collect()
}

#[test]
fn a_button_is_split_at_gaps_and_drawn_shapes() {
    assert_eq!(found(" one two "), [(1..8, 1, 1)]);
    assert_eq!(found("one  two"), [(0..3, 0, 2), (5..8, 2, 0)]);
    assert_eq!(found("\u{e0b0} ab \u{e0b0}"), [(2..4, 1, 1)]);
    assert_eq!(found("ab─cd"), [(0..2, 0, 0), (3..5, 0, 0)]);
    assert_eq!(found("    "), []);
}

#[test]
fn a_label_keeps_its_place_between_the_blanks_around_it() {
    let segment = |before, after| Segment {
        cells: 10..14,
        before,
        after,
        spills: false,
    };
    let place = |segment: &Segment, cell, width| place(segment, cell, width, f32::INFINITY);
    // Cells 10 to 14 are pixels 100 to 140.
    assert_eq!(place(&segment(1, 1), 10, 20.0), 110.0);
    assert_eq!(place(&segment(3, 2), 10, 20.0), 110.0);
    assert_eq!(place(&segment(1, 5), 10, 20.0), 100.0);
    assert_eq!(place(&segment(5, 1), 10, 20.0), 120.0);
    assert_eq!(place(&segment(0, 1), 10, 20.0), 100.0);
    assert_eq!(place(&segment(1, 0), 10, 20.0), 100.0);
    // A wider label uses half of the blanks.
    assert_eq!(place(&segment(1, 1), 10, 50.0), 95.0);
    assert_eq!(place(&segment(1, 5), 10, 48.0), 97.0);
    // An icon at the end has the blank cell after it.
    let icon = Segment {
        spills: true,
        ..segment(1, 1)
    };
    assert_eq!(place(&icon, 10, 50.0), 100.0);
    assert_eq!(place(&icon, 10, 55.0), 95.0);
}

#[test]
fn a_label_is_centred_in_its_button_with_its_own_widths() {
    let mut cache = cache();
    let width = cache.metrics().width as i32;
    let scene = row(&button(" illicit "), &mut cache, None);
    assert_eq!(scene.glyphs.len(), 7);
    let (left, right) = extent(&scene.glyphs);
    assert!(right - left < 6 * width, "narrower than its cells");
    assert!((left + right - 9 * width).abs() <= 3, "{left} {right}");
    assert!(scene.glyphs.iter().all(|glyph| glyph.color == INK));

    let grid = row(&button(" illicit "), &mut grid_cache(), None);
    assert_eq!(scene.rects, grid.rects, "the button keeps its cells");
}

#[test]
fn other_text_and_a_kind_without_a_font_keep_the_grid() {
    let plain = Painter::state(2, 24, |painter| {
        painter.text(0, 0, " illicit ");
        painter.hidden_cursor(1, 0);
    });
    let mut title_only = GlyphCache::new(stack(None, Some(proportional())));
    for (state, cache) in [
        (&plain, &mut cache()),
        (&button(" illicit "), &mut title_only),
    ] {
        let scene = row(state, cache, None);
        let grid = row(state, &mut grid_cache(), None);
        assert_eq!(places(&scene), places(&grid));
    }
}

#[test]
fn a_long_label_shrinks_and_then_ends_in_an_ellipsis() {
    let mut cache = cache();
    let metrics = cache.metrics();
    let width = metrics.width as i32;
    let ink = |cache: &mut GlyphCache, text: &str| {
        let cells = text.chars().count() as i32;
        let scene = row(&button(text), cache, None);
        let (left, right) = extent(&scene.glyphs);
        assert!(
            left >= width / 2 && right <= cells * width - width / 2 + 1,
            "{text}: {left} {right}"
        );
        let height = scene
            .glyphs
            .iter()
            .map(|glyph| glyph.entry.height)
            .max()
            .unwrap();
        (scene.glyphs.len(), height)
    };
    let (whole, full) = ink(&mut cache, " Noel ");
    assert_eq!(whole, 4);
    // Nearly as wide as its cells: all of its letters, but smaller.
    let (letters, smaller) = ink(&mut cache, " MMOON ");
    assert_eq!(letters, 5);
    assert!(smaller < full, "{smaller} {full}");
    // Far wider than its cells.
    let (letters, _) = ink(&mut cache, " WWWWWWWWWW ");
    assert!((3..10).contains(&letters), "{letters}");
}

#[test]
fn a_shortened_label_keeps_whole_characters_and_no_gap() {
    let mut cache = cache();
    let width = cache.metrics().width as i32;
    let state = |text: &str| {
        let wide = text.chars().count() * 2;
        Painter::state(2, 24, |painter| {
            for (at, character) in text.chars().enumerate() {
                painter.wide_styled(0, at * 2, character, on_button);
            }
            painter.styled(0, wide, "W", on_button);
            painter.hidden_cursor(1, 0);
        })
    };
    // Emoji keep their cells, so there is no room for the W. All but the last fit.
    let scene = row(&state("😀😀😀😀"), &mut cache, None);
    assert_eq!(scene.color_glyphs.len(), 3);
    assert_eq!(scene.glyphs.len(), 1, "the ellipsis");
    assert!(extent(&scene.color_glyphs).1 <= extent(&scene.glyphs).0);
    assert!(extent(&scene.glyphs).1 <= 9 * width);
    // One would leave only the ellipsis, so it stays in its cells.
    let one = state("😀");
    let scene = row(&one, &mut cache, None);
    let grid = row(&one, &mut grid_cache(), None);
    assert_eq!(scene.color_glyphs.len(), 1);
    assert_eq!(scene.glyphs.len(), grid.glyphs.len());

    // Some of these are cut at the blank, where the colour can change too.
    let styles: [fn(&mut WireCell); 2] = [plain, red];
    for (before, after) in (1..10).flat_map(|before| (1..5).map(move |after| (before, after))) {
        for style in styles {
            let (first, second) = (format!("{} ", "W".repeat(before)), "W".repeat(after));
            let state = styled_button(&[(&first, plain), (&second, style)]);
            let scene = row(&state, &mut cache, None);
            let last = &scene.glyphs[scene.glyphs.len() - 2..];
            if last[1].entry.height > last[0].entry.height / 2 {
                // It all fits.
                continue;
            }
            let gap = last[1].x - (last[0].x + last[0].entry.width as i32);
            assert!(gap <= 2, "{before} {after}: {gap}");
        }
    }
}

#[test]
fn letters_have_the_colours_of_their_cells() {
    let state = Painter::state(2, 24, |painter| {
        painter.styled(0, 0, " ", on_button);
        painter.styled(0, 1, "x", |cell| {
            on_button(cell);
            cell.fg = WireColor::Rgb(255, 0, 0).pack();
        });
        painter.styled(0, 2, " new ", on_button);
        painter.hidden_cursor(1, 0);
    });
    let scene = row(&state, &mut cache(), None);
    let colors: Vec<Srgb> = scene.glyphs.iter().map(|glyph| glyph.color).collect();
    assert_eq!(colors, [[255, 0, 0], INK, INK, INK]);
}

/// The terminal's font draws `->` as one arrow, which has only one paint.
#[test]
fn letters_with_another_paint_are_not_joined() {
    let cache = |ligatures| {
        let options = FontOptions {
            ligatures,
            buttons: Some(LabelFont::default()),
            ..FontOptions::default()
        };
        GlyphCache::new(FontStack::build_with(&options, None).unwrap())
    };
    let (mut joined, mut apart) = (cache(true), cache(false));
    let mut draws_alike = |state: &TerminalState, phase| {
        let [one, other] = [&mut joined, &mut apart].map(|cache| {
            let scene = row_in(phase, state, cache);
            let quads = scene.glyphs.iter();
            quads
                .map(|quad| (quad.x, quad.y, quad.entry.width, quad.color))
                .collect::<Vec<_>>()
        });
        one == other
    };
    assert!(!draws_alike(&button(" -> "), BlinkPhase::On));
    let styles: [fn(&mut WireCell); 4] = [
        red,
        |cell| cell.attrs |= ATTR_HIDDEN,
        |cell| cell.attrs |= ATTR_DIM,
        |cell| cell.attrs |= ATTR_SLOW_BLINK,
    ];
    for (at, style) in styles.into_iter().enumerate() {
        for parts in [
            [
                (" ", plain as fn(&mut WireCell)),
                ("-", style),
                ("> ", plain),
            ],
            [(" -", plain), (">", style), (" ", plain)],
        ] {
            let state = styled_button(&parts);
            for phase in [BlinkPhase::On, BlinkPhase::Off] {
                assert!(draws_alike(&state, phase), "{at} {phase:?}");
            }
        }
    }
}

#[test]
fn a_character_over_cells_with_different_paint_keeps_them() {
    let state = styled_button(&[
        (" a", plain),
        ("b", |cell| cell.attrs |= ATTR_HIDDEN | ATTR_GROUP_CONTINUE),
        (" ", plain),
    ]);
    let scene = row(&state, &mut cache(), None);
    assert_eq!(
        places(&scene),
        places(&row(&state, &mut grid_cache(), None))
    );
}

/// The default colours of text and of what is behind it have the same value in a cell.
#[test]
fn reversed_cells_in_the_default_colours_have_a_label_of_their_own() {
    let mut cache = cache();
    let width = cache.metrics().width as i32;
    let mark = |cell: &mut WireCell| cell.attrs |= ButtonCell::default().attrs();
    let state = Painter::state(2, 24, |painter| {
        painter.styled(0, 0, " iiiiii", mark);
        painter.styled(0, 7, "WWW ", |cell| {
            mark(cell);
            cell.attrs |= ATTR_REVERSE;
        });
        painter.hidden_cursor(1, 0);
    });
    let scene = row(&state, &mut cache, None);
    let (narrow, reversed): (Vec<_>, Vec<_>) = scene
        .glyphs
        .iter()
        .partition(|quad| quad.color == Paints::default().foreground);
    assert_eq!(narrow.len(), 6);
    assert!(!reversed.is_empty());
    assert!(extent(&narrow).1 <= 7 * width);
    assert!(extent(&reversed).0 >= 7 * width);
}

/// Letters have only some sizes. One above the size set would not leave room for all of them.
#[test]
fn a_label_that_just_fits_is_drawn_whole() {
    let label = LabelFont {
        size: Some(14.64),
        ..proportional()
    };
    let mut cache = GlyphCache::new(stack(Some(label), None));
    let width = cache.metrics().width as f32;
    let face = cache
        .label_face(LabelKind::Button, FaceStyle::Regular)
        .unwrap();
    assert_eq!(face.size, 14.64);
    let mut tight = 0;
    for (wide, narrow) in (0..24).flat_map(|wide| (0..24 - wide).map(move |narrow| (wide, narrow)))
    {
        let text = format!("{}{}W", "m".repeat(wide), "i".repeat(narrow));
        let shaped = cache.shape_label(face.font, face.size, &text);
        let room = text.len() as f32 * width;
        // With letters of 14.75 pixels these would be wider than their cells.
        if shaped.width > room || shaped.width * 14.75 / 14.64 <= room {
            continue;
        }
        tight += 1;
        let last = *row(&button(&text), &mut cache, None).glyphs.last().unwrap();
        let mut sizes = (0..LABEL_STEPS).flat_map(|shift| [(58, shift), (59, shift)]);
        let whole = sizes.any(|(size, shift)| {
            let key = LabelKey {
                font: face.font,
                glyph: shaped.glyphs.last().unwrap().glyph,
                size,
                shift,
            };
            matches!(cache.label_glyph(key), Lookup::Rendered(glyph) if glyph.entry == last.entry)
        });
        assert!(whole, "{text}: {last:?}");
    }
    assert!(tight > 0);
}

#[test]
fn a_wide_blank_after_a_label_is_not_a_part_of_it() {
    let state = Painter::state(2, 24, |painter| {
        painter.styled(0, 0, " WWWW", on_button);
        painter.wide_styled(0, 5, '\u{3000}', on_button);
        painter.hidden_cursor(1, 0);
    });
    let mut cache = cache();
    let paints = Paints::default();
    let context = context(&state, &paints, &cache);
    let mut scratch = RowScratch::default();
    let mut scene = RowScene::default();
    build_row(&context, &mut cache, 0, &mut scratch, &mut scene);
    let [segment] = &segments(&scratch.row_paints, 0..7, &[])[..] else {
        panic!("one label");
    };
    assert_eq!((&segment.cells, segment.before), (&(1..5), 1));
    assert!(segment.after > 0);
}

/// Several cells can be drawn as one character, also where their backgrounds differ.
#[test]
fn a_character_over_the_end_of_a_label_is_drawn_whole() {
    let other: fn(&mut WireCell) = |cell| {
        cell.bg = WireColor::Rgb(10, 20, 30).pack();
        cell.attrs |= ATTR_GROUP_CONTINUE;
    };
    for text in ["b", "\u{f013}"] {
        let state = styled_button(&[(" a", plain), (text, other), (" ", plain)]);
        let (labels, grid) = (
            row(&state, &mut cache(), None),
            row(&state, &mut grid_cache(), None),
        );
        assert!(!grid.glyphs.is_empty());
        assert_eq!(places(&labels), places(&grid), "{text:?}");
    }
}

#[test]
fn a_label_does_not_move_when_it_blinks() {
    // Without a blink's paint, both letters have the same one and are kerned.
    let state = styled_button(&[
        (" A", |cell| cell.attrs |= ATTR_SLOW_BLINK),
        ("V ", |cell| {
            red(cell);
            cell.attrs |= ATTR_SLOW_BLINK;
        }),
    ]);
    let mut cache = cache();
    let [on, off] =
        [BlinkPhase::On, BlinkPhase::Off].map(|phase| places(&row_in(phase, &state, &mut cache)));
    assert_eq!(on.len(), 2);
    assert_eq!(on, off);
    let kerned = places(&row(&button(" AV "), &mut cache, None));
    assert_ne!(on, kerned, "or the two could not be told apart");
}

#[test]
fn a_link_or_a_line_under_a_part_keeps_a_label_in_its_cells() {
    let mut cache = cache();
    let mut in_cells = |parts: &[Part<'_>]| {
        let state = styled_button(parts);
        let scene = row(&state, &mut cache, None);
        let grid = row(&state, &mut grid_cache(), None);
        assert_eq!(scene.rects, grid.rects, "lines stay in their cells");
        places(&scene) == places(&grid)
    };
    let link: fn(&mut WireCell) = |cell| cell.link = 1;
    let struck: fn(&mut WireCell) = |cell| cell.attrs |= ATTR_STRIKE;
    for style in [link, struck, underlined] {
        assert!(in_cells(&[(" iiii", plain), ("iii", style), (" ", plain)]));
        assert!(in_cells(&[(" ", plain), ("iii", style), ("iiii ", plain)]));
    }
    assert!(in_cells(&[(" ", plain), ("iiiiiii", link), (" ", plain)]));
    // The other labels of the button and a line under all of one do not need the cells.
    assert!(!in_cells(&[(" iiiiiii  ", plain), ("iii", link)]));
    assert!(!in_cells(&[
        (" ", plain),
        ("iiiiiii", underlined),
        (" ", plain)
    ]));
}

#[test]
fn a_label_ends_at_the_edge_of_its_pane() {
    let pane = |x| PaneRect {
        x,
        cols: 4,
        rows: 1,
        ..PaneRect::default()
    };
    let state = Painter::state(2, 24, |painter| {
        painter.styled(0, 0, "iiiiWWWW", on_button);
        painter.geometry(&GeometryRecord {
            panes: vec![pane(0), pane(4)],
        });
        painter.hidden_cursor(1, 0);
    });
    let mut cache = cache();
    let edge = 4 * cache.metrics().width as i32;
    let scene = row(&state, &mut cache, None);
    let (narrow, wide) = scene.glyphs.split_at(4);
    assert_eq!(narrow, row(&button("iiii"), &mut cache, None).glyphs);
    assert!(extent(narrow).1 <= edge, "{narrow:?}");
    assert!(extent(wide).0 >= edge, "{edge} {wide:?}");
}

/// The window can cut off a part of a pane title's last cell, with or without edges on buttons.
#[test]
fn a_label_ends_where_its_row_is_cut() {
    let mut cache = cache();
    let CellMetrics { width, height, .. } = cache.metrics();
    let (width, height) = (width as i32, height as i32);
    for (text, whole) in [(" NOOMM ", true), (" WWWWWWWWWW ", false)] {
        let cols = text.chars().count();
        let state = Painter::state(1, cols, |painter| {
            painter.styled(0, 0, text, on_button);
            painter.hidden_cursor(0, 0);
        });
        for edges in [None, Some(ButtonEdges::default())] {
            let mut drawn = |cut: i32| {
                let mut scene = RetainedScene::new();
                let places = row_places(0..1, 0, (height as u32, 0), 0..height, (0, -cut));
                scene.set_buttons(edges, places);
                refresh(&mut scene, &state, &mut cache);
                scene.rows()[0].glyphs.clone()
            };
            let end = cols as i32 * width;
            // The label uses the blank cell after it while that shows.
            assert!(extent(&drawn(0)).1 > end - width, "{text:?}");
            for cut in [width / 2 + 1, width - 1] {
                let glyphs = drawn(cut);
                assert!(extent(&glyphs).1 <= end - cut, "{text:?} {cut} {glyphs:?}");
                // It shrinks before it loses letters.
                assert_eq!(glyphs.len() == text.trim().len(), whole, "{text:?} {cut}");
                // Its last glyph is whole: cutting would leave it narrower than its equals.
                if whole {
                    let widths = glyphs[glyphs.len() - 2..]
                        .iter()
                        .map(|glyph| glyph.entry.width);
                    let last = glyphs.last().unwrap().entry.width;
                    assert!(widths.max().unwrap() <= last + 1, "{cut} {glyphs:?}");
                }
            }
        }
    }
}

#[test]
fn characters_the_font_lacks_keep_their_cells_within_the_label() {
    let mut cache = cache();
    let metrics = cache.metrics();
    let state = Painter::state(2, 24, |painter| {
        painter.styled(0, 0, " ill ", on_button);
        painter.wide_styled(0, 5, '😀', on_button);
        painter.styled(0, 7, " ill ", on_button);
        painter.hidden_cursor(1, 0);
    });
    let scene = row(&state, &mut cache, None);
    assert_eq!(scene.glyphs.len(), 6);
    let [emoji] = scene.color_glyphs[..] else {
        panic!("{:?}", scene.color_glyphs);
    };
    let (before, after) = (extent(&scene.glyphs[..3]), extent(&scene.glyphs[3..]));
    let end = emoji.x + emoji.entry.width as i32;
    assert!(
        before.1 < emoji.x && end < after.0,
        "{before:?} {emoji:?} {after:?}"
    );
    let middle = (before.0 + after.1) / 2;
    assert!((middle - 6 * metrics.width as i32).abs() <= 2, "{middle}");
}

#[test]
fn selected_and_right_to_left_labels_stay_in_their_cells() {
    let state = button(" illicit ");
    let selection = Selection::at(0, 2).extended_to(0, 4);
    assert_eq!(
        places(&row(&state, &mut cache(), Some(&selection))),
        places(&row(&state, &mut grid_cache(), Some(&selection)))
    );
    // This label is wider than its cells and reaches into the blanks beside them, which look
    // different while they are selected or have the cursor.
    let wide = button(" MMOON  ");
    let free = places(&row(&wide, &mut cache(), None));
    let grid = places(&row(&wide, &mut grid_cache(), None));
    assert_ne!(free, grid);
    for (start, end, expected) in [(6, 7, &grid), (7, 9, &free)] {
        let selection = Selection::at(0, start).extended_to(0, end);
        let scene = row(&wide, &mut cache(), Some(&selection));
        assert_eq!(&places(&scene), expected, "{start} {end}");
    }
    for (col, expected) in [(0, &grid), (6, &grid), (7, &free)] {
        let with_cursor = Painter::state(2, 24, |painter| {
            painter.styled(0, 0, " MMOON  ", on_button);
            painter.cursor(0, col, CursorShape::Block);
        });
        let scene = row(&with_cursor, &mut cache(), None);
        assert_eq!(&places(&scene), expected, "{col}");
    }
    // One that keeps to its cells stays in its font.
    let selection = Selection::at(0, 8).extended_to(0, 9);
    assert_eq!(
        places(&row(&state, &mut cache(), Some(&selection))),
        places(&row(&state, &mut cache(), None))
    );
    // Hebrew, Arabic, its numbers, Adlam and Samaritan.
    for text in [
        "\u{5e9}\u{5dc}",
        "\u{634}\u{644}",
        "\u{661}-\u{662}",
        "\u{1e900}\u{1e901}",
        "\u{800}\u{801}",
    ] {
        let state = button(&format!(" {text}illicit "));
        assert_eq!(
            places(&row(&state, &mut cache(), None)),
            places(&row(&state, &mut grid_cache(), None)),
            "{text:?}"
        );
    }
}

#[test]
fn a_button_in_a_panes_frame_is_a_title() {
    let state = Painter::state(4, 24, |painter| {
        painter.geometry(&GeometryRecord {
            panes: vec![
                PaneRect {
                    cols: 24,
                    rows: 3,
                    top: 1,
                    ..PaneRect::default()
                },
                PaneRect {
                    x: 12,
                    cols: 12,
                    rows: 1,
                    ..PaneRect::default()
                },
            ],
        });
    });
    let (cache, paints) = (cache(), Paints::default());
    let grid = context(&state, &paints, &cache);
    assert_eq!(grid.label_kind(0, 2), LabelKind::Title);
    assert_eq!(grid.label_kind(1, 2), LabelKind::Button, "in the content");
    assert_eq!(grid.label_kind(0, 14), LabelKind::Button, "in a pane above");
    assert_eq!(grid.label_kind(3, 2), LabelKind::Button, "in no pane");
    let title = context(&state, &paints, &cache).with_title(Some(&[]));
    assert_eq!(title.label_kind(1, 2), LabelKind::Title);
}

#[test]
fn a_larger_label_stays_in_its_row() {
    let label = LabelFont {
        size: Some(3.0 * DEFAULT_FONT_SIZE),
        ..proportional()
    };
    let mut cache = GlyphCache::new(stack(Some(label), None));
    let height = cache.metrics().height as i32;
    let scene = row(&button("      jggq|Q      "), &mut cache, None);
    assert!(!scene.glyphs.is_empty());
    for glyph in &scene.glyphs {
        assert!(glyph.y >= 0 && glyph.y + glyph.entry.height as i32 <= height);
    }
}

#[test]
fn an_accent_over_a_capital_is_not_cut_off() {
    let mut cache = GlyphCache::new(stack(Some(LabelFont::default()), None));
    for text in [" \u{c9} ", " \u{c5} "] {
        let state = button(text);
        let drawn = |scene: RowScene| {
            let quads = scene.glyphs.iter();
            quads
                .map(|quad| (quad.y, quad.entry.height))
                .collect::<Vec<_>>()
        };
        let grid = drawn(row(&state, &mut grid_cache(), None));
        assert!(grid[0].0 < 0, "{text} should reach over its cell");
        assert_eq!(drawn(row(&state, &mut cache, None)), grid, "{text}");
    }
}

/// A button of two rows with `text` in the first one.
fn tall_button(text: &str) -> TerminalState {
    Painter::state(3, 24, |painter| {
        painter.styled(0, 0, text, on_button);
        painter.styled(1, 0, &" ".repeat(text.chars().count()), |cell| {
            on_button(cell);
            cell.attrs |= ButtonCell {
                joined: true,
                ..ButtonCell::default()
            }
            .attrs();
        });
        painter.hidden_cursor(2, 0);
    })
}

/// The scene with the first two rows beside a notch, each without `crop` pixels above and below.
fn beside_a_notch(state: &TerminalState, cache: &mut GlyphCache, crop: u32) -> RetainedScene {
    let height = cache.metrics().height;
    let pitch = height - 2 * crop;
    let places = row_places(0..2, 0, (pitch, crop), 0..2 * pitch as i32, (0, 0));
    let mut scene = RetainedScene::new();
    scene.set_buttons(None, centred(places, (pitch, crop), height));
    refresh(&mut scene, state, cache);
    scene
}

/// Rows closer together than cells are drawn one by one, so each has the whole label. Whole rows are
/// drawn together and have it once.
#[test]
fn a_label_moves_to_the_middle_of_its_rows_beside_a_notch() {
    let mut cache = cache();
    let (height, text) = (cache.metrics().height, cache.text_span());
    let state = tall_button(" illicit ");
    let still = row(&state, &mut cache, None).glyphs;
    assert!(!still.is_empty());
    for crop in [0, 2] {
        let pitch = height - 2 * crop;
        let scene = beside_a_notch(&state, &mut cache, crop);
        let above = text.top as i32 - crop as i32;
        let below = 2 * pitch as i32 - above - text.height as i32;
        let moved = |down: i32| -> Vec<GlyphQuad> {
            let glyphs = still.iter().cloned();
            glyphs
                .map(|glyph| GlyphQuad {
                    y: glyph.y + down,
                    ..glyph
                })
                .collect()
        };
        let down = (below - above) / 2;
        assert!(down > 0);
        assert_eq!(scene.rows()[0].glyphs, moved(down), "{crop}");
        let second = match crop {
            0 => vec![],
            _ => moved(down + (height - pitch) as i32),
        };
        assert_eq!(scene.rows()[1].glyphs, second, "{crop}");
    }
}

#[test]
fn a_character_no_font_has_keeps_its_box_over_the_button() {
    let text = " a\u{10fffd}b ";
    let shows = |scene: &RowScene| {
        let boxes: Vec<usize> = (0..scene.rects.len())
            .filter(|at| scene.rects[*at].color == INK)
            .collect();
        assert_eq!(boxes.len(), 4);
        let covering = scene.rects.iter().rposition(|rect| rect.color == FACE);
        assert!(covering.unwrap() < boxes[0], "{:?}", scene.rects);
    };
    let mut cache = cache();
    shows(&row(&button(text), &mut cache, None));
    for crop in [0, 2] {
        let scene = beside_a_notch(&tall_button(text), &mut cache, crop);
        scene.rows()[..2].iter().for_each(shows);
    }
}

#[test]
fn an_icon_at_the_end_of_a_label_stays_in_the_button() {
    let mut cache = cache();
    let width = cache.metrics().width as i32;
    // The icon is wider than a cell, and the letters are wider than theirs.
    for text in [" WWW\u{f013} ", " WWWWWWWW\u{f013} ", " W \u{f013} "] {
        let cells = text.chars().count() as i32;
        let scene = row(&button(text), &mut cache, None);
        let (left, right) = extent(&scene.glyphs);
        assert!(
            left >= 0 && right <= cells * width,
            "{text}: {left} {right}"
        );
    }
}

#[test]
fn an_icon_cut_from_its_blank_does_not_cover_the_ellipsis() {
    let mut cache = cache();
    // An icon in one cell can reach a quarter of it beyond.
    let overhang = cache.metrics().width as i32 / 4;
    for before in 1..8 {
        for after in 1..4 {
            let text = format!("{}\u{f013} {}", "W".repeat(before), "W".repeat(after));
            let scene = row(&button(&text), &mut cache, None);
            let mut glyphs: Vec<_> = scene.glyphs.iter().collect();
            glyphs.sort_by_key(|glyph| glyph.x);
            for pair in glyphs.windows(2) {
                let end = pair[0].x + pair[0].entry.width as i32;
                assert!(end <= pair[1].x + overhang, "{text}: {glyphs:?}");
            }
        }
    }
}

/// The window draws the border lines of a title itself, and their cells here are blank.
#[test]
fn a_border_line_in_a_title_splits_its_label() {
    let lines = [3];
    let state = button("ill feature-branch");
    let mut cache = GlyphCache::new(stack(None, Some(proportional())));
    let line = 3 * cache.metrics().width as i32 + cache.metrics().width as i32 / 2;
    let paints = Paints::default();
    let mut out = RowScene::default();
    let context = context(&state, &paints, &cache).with_title(Some(&lines));
    build_row(
        &context,
        &mut cache,
        0,
        &mut RowScratch::default(),
        &mut out,
    );
    let (before, after) = out.glyphs.split_at(3);
    assert!(extent(before).1 <= line, "{before:?}");
    assert!(extent(after).0 >= line, "{line} {after:?}");
}
