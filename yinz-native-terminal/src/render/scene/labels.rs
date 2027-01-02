//! Button labels and pane titles in a font of their own. The session sizes a button in cells, so a
//! label keeps to the button's cells, but its letters have their font's own widths.
use crate::emulation::screen_buffer::Occupancy;
use crate::render::atlas::{GlyphCache, LabelKey, Lookup};
use crate::render::scene::centering::{pane_at, same_background};
use crate::render::scene::glyphs::{is_invisible, push_glyphs, spill_room};
use crate::render::scene::runs::{clipped, push_run_glyph};
use crate::render::scene::units::{push_unit, UnitCols};
use crate::render::scene::{GlyphQuad, RowCell, RowContext, RowScene};
use crate::render::sprites::is_sprite;
use crate::text::font::{FaceStyle, LabelFace, LabelGlyph, LabelKind, ShapedLabel, LABEL_STEPS};
use std::ops::Range;
use std::rc::Rc;
use swash::text::{BidiClass, Codepoint};
use yinz_types::structured_render::{
    WireCell, ATTR_DIM, ATTR_FAST_BLINK, ATTR_HIDDEN, ATTR_REVERSE, ATTR_SLOW_BLINK, ATTR_STRIKE,
    LINK_NONE,
};

/// The least part of its size a label is drawn at. Below that it ends in an ellipsis.
const SMALLEST: f32 = 0.7;
const ELLIPSIS: &str = "…";

/// Text in a button without a wider gap in it, and the blank cells on both sides.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Segment {
    cells: Range<usize>,
    before: usize,
    after: usize,
    /// Whether an icon at its end fills the first blank cell after it too.
    spills: bool,
}

enum Piece {
    /// Text of one ink in the label's font, and the cell of each of its characters.
    Text {
        style: FaceStyle,
        ink: Ink,
        text: String,
        cells: Vec<usize>,
    },
    /// Cells whose text that font lacks, such as an emoji. They look as in any other text.
    Cells(Range<usize>),
}

enum Laid {
    Text {
        face: LabelFace,
        shaped: Rc<ShapedLabel>,
        cells: Vec<usize>,
    },
    Cells(Range<usize>),
}

/// What the paint of a cell's text depends on, in both phases of a blink so that a label does not
/// move with it.
type Ink = (u32, u32, u16);

fn ink(cell: &WireCell) -> Ink {
    let paint = ATTR_DIM | ATTR_REVERSE | ATTR_HIDDEN | ATTR_SLOW_BLINK | ATTR_FAST_BLINK;
    (cell.fg, cell.bg, cell.attrs & paint)
}

/// Whether cells have something that stays in them when their letters move: a link, which opens
/// where its cells are, or a line under or through only some of them.
fn has_fixed_parts(cells: &[RowCell]) -> bool {
    let mut heads = cells
        .iter()
        .filter(|entry| entry.occupancy != Occupancy::WideTail)
        .map(|entry| &entry.cell);
    let lines = |cell: &WireCell| {
        let (under, through) = (cell.underline_style(), cell.has(ATTR_STRIKE));
        (under, through, cell.underline_color)
    };
    let first = heads.clone().next().map(lines);
    heads.any(|cell| cell.link != LINK_NONE || Some(lines(cell)) != first)
}

fn is_blank(entry: &RowCell) -> bool {
    !entry.cluster && is_invisible(entry.cell.character())
}

/// Whether text from right to left needs its cells, which the session put in reading order. Arabic
/// numbers count too: what stands between two of them runs leftwards.
fn runs_leftwards(character: char) -> bool {
    matches!(
        character.bidi_class(),
        BidiClass::R
            | BidiClass::AL
            | BidiClass::AN
            | BidiClass::RLE
            | BidiClass::RLO
            | BidiClass::RLI
    )
}

/// The segments of the button whose face is `face`. The columns `lines` have blank cells over which
/// the window draws a line, which text beside it must not reach.
fn segments(cells: &[RowCell], face: Range<usize>, lines: &[usize]) -> Vec<Segment> {
    let mut found: Vec<Segment> = Vec::new();
    // The blank cells since the last other cell.
    let mut blank = 0;
    // Whether the last segment may continue.
    let mut open = false;
    for col in face.clone() {
        let entry = &cells[col];
        if entry.occupancy == Occupancy::WideTail {
            // That of a blank character is as blank.
            if let Some(last) = found.last_mut().filter(|_| open && blank == 0) {
                last.cells.end = col + 1;
            }
            continue;
        }
        // The cells' own colours, which a selection does not change.
        let other = col > face.start
            && (!same_background(entry.cell, cells[col - 1].cell)
                || entry.down != cells[col - 1].down);
        if is_sprite(entry.cell.character()) || other {
            open = false;
            blank = 0;
        }
        if is_sprite(entry.cell.character()) {
            continue;
        }
        if is_blank(entry) {
            if blank == 0 && lines.contains(&col) {
                open = false;
            }
            blank += 1;
            if let Some(last) = found.last_mut().filter(|_| open) {
                last.after = blank;
            }
            continue;
        }
        match found.last_mut().filter(|_| open && blank <= 1) {
            Some(last) => {
                last.cells.end = col + 1;
                last.after = 0;
            },
            None => found.push(Segment {
                cells: col..col + 1,
                before: match col.checked_sub(1) {
                    Some(line) if lines.contains(&line) => 0,
                    _ => blank,
                },
                after: 0,
                spills: false,
            }),
        }
        open = true;
        blank = 0;
    }
    found
}

/// The x of a label this wide. It keeps the side of its own cells that has less room beside it, and
/// is centred in them if both have the same. The label can use half of a blank cell on each side, up
/// to `shown_end`.
fn place(segment: &Segment, cell: u32, width: f32, shown_end: f32) -> f32 {
    let cell = cell as f32;
    let (start, end) = (
        segment.cells.start as f32 * cell,
        (segment.cells.end + usize::from(segment.spills)) as f32 * cell,
    );
    let (before, after) = (segment.before, segment.after);
    let x = if before == 0 || after == 0 {
        // Something covers the rest of the label, which must not move with it.
        start
    } else if before.abs_diff(after) <= 1 {
        (start + end - width) / 2.0
    } else if before < after {
        start
    } else {
        end - width
    };
    let (left, right) = room(segment, cell, shown_end);
    x.min(right - width).max(left)
}

/// The pixels a label can use, of which none are past `shown_end`.
fn room(segment: &Segment, cell: f32, shown_end: f32) -> (f32, f32) {
    let half = |blank: usize| if blank > 0 { cell / 2.0 } else { 0.0 };
    let after = if segment.spills {
        cell
    } else {
        half(segment.after)
    };
    (
        segment.cells.start as f32 * cell - half(segment.before),
        (segment.cells.end as f32 * cell + after).min(shown_end),
    )
}

/// The x where the window stops showing a row's cells. The last cell of a pane title can be cut off.
fn shown_end(context: &RowContext<'_>, row: usize) -> f32 {
    let place = context.places.iter().find(|place| place.row == row);
    let cut = place.map_or(0, |place| place.right.min(0));
    ((context.size.cols as u32 * context.metrics.width) as i32 + cut) as f32
}

/// Splits a segment into text in the label's font and cells that it lacks, and notes in the segment
/// whether the last of them spills out of it.
fn pieces(
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    cells: &[RowCell],
    row: usize,
    segment: &mut Segment,
    kind: LabelKind,
) -> Option<Vec<Piece>> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut unit = String::new();
    let mut col = segment.cells.start;
    while col < segment.cells.end {
        let entry = &cells[col];
        let end = entry.unit_end.clamp(col + 1, segment.cells.end);
        unit.clear();
        for (at, part) in cells.iter().enumerate().take(end).skip(col) {
            if part.occupancy != Occupancy::WideTail {
                context.push_text_to(row, at, &mut unit);
            }
        }
        if unit.chars().any(runs_leftwards) {
            return None;
        }
        let style = entry.paint.style;
        let face = cache.label_face(kind, style)?;
        // One glyph can stand for several characters but has one paint.
        let own = ink(&entry.cell);
        let one_ink = cells[col..end]
            .iter()
            .all(|part| part.occupancy == Occupancy::WideTail || ink(&part.cell) == own);
        if one_ink && cache.draws(face.font, &unit) {
            let same = match pieces.last_mut() {
                Some(Piece::Text {
                    style: last,
                    ink,
                    text,
                    cells,
                }) if (*last, *ink) == (style, own) => Some((text, cells)),
                _ => None,
            };
            let characters = std::iter::repeat_n(col, unit.chars().count());
            match same {
                Some((text, cells)) => {
                    text.push_str(&unit);
                    cells.extend(characters);
                },
                None => pieces.push(Piece::Text {
                    style,
                    ink: own,
                    text: unit.clone(),
                    cells: characters.collect(),
                }),
            }
            col = end;
            continue;
        }
        // An icon can fill the blank cell after it too.
        let last = end == segment.cells.end;
        let spills = !entry.complex
            && (!last || segment.after > 0)
            && spill_room(cells, context.state.geometry(), row, col) > 0
            && !cache.fills_cell(style, entry.cell.character());
        segment.spills = last && spills;
        let end = end + usize::from(spills);
        match pieces.last_mut() {
            Some(Piece::Cells(last)) => last.end = end,
            _ => pieces.push(Piece::Cells(col..end)),
        }
        col = end;
    }
    Some(pieces)
}

fn width_of(piece: &Laid, cell: u32, scale: f32) -> f32 {
    match piece {
        Laid::Text { shaped, .. } => shaped.width * scale,
        Laid::Cells(cells) => cells.len() as f32 * cell as f32,
    }
}

/// The text up to the last glyph that `keeps` holds for.
fn up_to_last(shaped: &ShapedLabel, keeps: impl Fn(&LabelGlyph) -> bool) -> Rc<ShapedLabel> {
    let last = shaped.glyphs.iter().rposition(keeps);
    let glyphs = shaped.glyphs[..last.map_or(0, |last| last + 1)].to_vec();
    let width = glyphs.last().map_or(0.0, |glyph| glyph.end);
    Rc::new(ShapedLabel { glyphs, width })
}

/// Keeps what fits in `room` with an ellipsis after it, or nothing if only that would be left.
fn shorten(
    laid: Vec<Laid>,
    cache: &mut GlyphCache,
    row: &[RowCell],
    (cell, scale, room): (u32, f32, f32),
) -> Option<Vec<Laid>> {
    let face = laid.iter().rev().find_map(|piece| match piece {
        Laid::Text { face, .. } => Some(*face),
        Laid::Cells(_) => None,
    })?;
    let mark = if cache.draws(face.font, ELLIPSIS) {
        ELLIPSIS
    } else {
        "..."
    };
    let shaped = cache.shape_label(face.font, face.size, mark);
    let mut left = room - shaped.width * scale;
    let mut kept = Vec::new();
    for piece in laid {
        let width = width_of(&piece, cell, scale);
        let whole = width <= left;
        left -= width;
        kept.push(match piece {
            piece if whole => piece,
            Laid::Text {
                face,
                shaped,
                cells,
            } => {
                let fits = |glyph: &LabelGlyph| glyph.end * scale <= left + width;
                Laid::Text {
                    face,
                    shaped: up_to_last(&shaped, fits),
                    cells,
                }
            },
            Laid::Cells(cells) => {
                let mut fits = cells.start;
                while fits < cells.end {
                    let next = row[fits].unit_end.max(fits + 1);
                    if (next - cells.start) as f32 * cell as f32 > left + width {
                        break;
                    }
                    fits = next;
                }
                Laid::Cells(cells.start..fits)
            },
        });
        if !whole {
            break;
        }
    }
    // The cell whose colour the ellipsis has. There is no gap before it.
    let end = loop {
        let last = match kept.last_mut()? {
            Laid::Text { shaped, cells, .. } => {
                let shows = |glyph: &LabelGlyph| {
                    let col = cells.get(glyph.source);
                    col.is_some_and(|col| !is_blank(&row[*col]))
                };
                *shaped = up_to_last(shaped, shows);
                let last = shaped.glyphs.last();
                last.and_then(|glyph| cells.get(glyph.source).copied())
            },
            Laid::Cells(cells) => cells.clone().next(),
        };
        match last {
            Some(col) => break col,
            None => kept.pop(),
        };
    };
    kept.push(Laid::Text {
        face,
        shaped,
        cells: vec![end; mark.chars().count()],
    });
    Some(kept)
}

/// Moves what was drawn since `from` to the right by `dx`.
fn shift(out: &mut RowScene, (rects, glyphs, colors): (usize, usize, usize), dx: i32) {
    for rect in &mut out.rects[rects..] {
        rect.x += dx;
    }
    for quad in out.glyphs[glyphs..]
        .iter_mut()
        .chain(&mut out.color_glyphs[colors..])
    {
        quad.x += dx;
    }
}

/// Draws the labels in the row `source` that have a font of their own, and marks their cells in
/// `drawn`. The cells start at `origin_y` in the scene of the row `target`. Of another row than its
/// own, that is only the labels that move. Its rects are boxes for
/// characters that no font has, which go over the backgrounds.
pub(super) fn push_labels(
    out: &mut RowScene,
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    cells: &[RowCell],
    (source, target, origin_y): (usize, usize, i32),
    drawn: &mut [bool],
) {
    if !cache.has_labels() {
        return;
    }
    let mut col = 0;
    while col < cells.len() {
        let Some(mark) = cells[col].cell.button() else {
            col += 1;
            continue;
        };
        let kind = context.label_kind(source, col);
        // Panes side by side can each have a button with the same mark, one right after the other.
        let pane = pane_at(context.state, source, col);
        let end = (col + 1..cells.len())
            .find(|at| {
                cells[*at].cell.button() != Some(mark)
                    || pane_at(context.state, source, *at) != pane
            })
            .unwrap_or(cells.len());
        if cache.label_face(kind, FaceStyle::Regular).is_some() {
            for segment in segments(cells, col..end, context.title.unwrap_or_default()) {
                let down = cells[segment.cells.start].down;
                if source != target && down == 0 {
                    continue;
                }
                let place = (source, origin_y + down);
                let own = segment.cells.clone();
                if push_segment(out, context, cache, cells, place, segment, kind) {
                    drawn[own].fill(true);
                }
            }
        }
        col = end;
    }
}

fn push_segment(
    out: &mut RowScene,
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    cells: &[RowCell],
    (row, origin_y): (usize, i32),
    mut segment: Segment,
    kind: LabelKind,
) -> bool {
    // A selection, the cursor and an input method show cells, which then have to be where the
    // letters are.
    let shows_cell = |col: usize| {
        let entry = &cells[col];
        entry.held
            || entry.composing
            || context.selects(row, col)
            || context.cursor_breaks_runs == Some((row, col))
    };
    let in_cells = segment.cells.clone().any(shows_cell);
    // The cells of one character can have different backgrounds or be in different panes.
    let splits_character = cells[segment.cells.start].continuation
        || cells[segment.cells.clone()]
            .iter()
            .any(|entry| entry.unit_end > segment.cells.end);
    if in_cells || splits_character || has_fixed_parts(&cells[segment.cells.clone()]) {
        return false;
    }
    let Some(pieces) = pieces(context, cache, cells, row, &mut segment, kind) else {
        return false;
    };
    let metrics = context.metrics;
    let mut laid: Vec<Laid> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        laid.push(match piece {
            Piece::Text {
                style, text, cells, ..
            } => {
                let Some(face) = cache.label_face(kind, style) else {
                    return false;
                };
                Laid::Text {
                    face,
                    shaped: cache.shape_label(face.font, face.size, &text),
                    cells,
                }
            },
            Piece::Cells(cells) => Laid::Cells(cells),
        });
    }

    let steps = |size: f32| (size * LABEL_STEPS as f32) as u32;
    let size_of = |laid: &[Laid]| {
        laid.iter().find_map(|piece| match piece {
            Laid::Text { face, .. } => Some(face.size),
            Laid::Cells(_) => None,
        })
    };
    let Some(size) = size_of(&laid) else {
        // Nothing here is in the label's font.
        return false;
    };
    let shown_end = shown_end(context, row);
    let (left, right) = room(&segment, metrics.width as f32, shown_end);
    let fixed: f32 = laid
        .iter()
        .filter(|piece| matches!(piece, Laid::Cells(_)))
        .map(|piece| width_of(piece, metrics.width, 1.0))
        .sum();
    let text: f32 = laid
        .iter()
        .map(|piece| width_of(piece, metrics.width, 1.0))
        .sum::<f32>()
        - fixed;
    let fit = ((right - left - fixed) / text.max(1.0)).min(1.0);
    // Glyphs have only some sizes, and their places follow the one they get.
    let scale_of = |raster: u32| raster as f32 / LABEL_STEPS as f32 / size;
    let nearest = (size * LABEL_STEPS as f32).round() as u32;
    let raster = if fixed + text * scale_of(nearest) <= right - left {
        nearest
    } else {
        steps(size * fit.max(SMALLEST))
    }
    .max(1);
    let scale = scale_of(raster);
    if fixed + text * scale > right - left && fit < SMALLEST {
        let Some(short) = shorten(laid, cache, cells, (metrics.width, scale, right - left)) else {
            return false;
        };
        laid = short;
    }
    let width: f32 = laid
        .iter()
        .map(|piece| width_of(piece, metrics.width, scale))
        .sum();

    let mut pen = place(&segment, metrics.width, width, shown_end);
    // The letters can reach into a blank cell on each side, which then must not show either.
    let own = segment.cells.start as f32 * metrics.width as f32
        ..segment.cells.end as f32 * metrics.width as f32;
    if (segment.before > 0 && pen < own.start && shows_cell(segment.cells.start - 1))
        || (segment.after > 0 && pen + width > own.end && shows_cell(segment.cells.end))
    {
        return false;
    }

    let height = origin_y..origin_y + metrics.height as i32;
    let limits = (left.floor() as i32, right.ceil() as i32);
    for piece in &laid {
        match piece {
            Laid::Cells(range) => {
                let from = (out.rects.len(), out.glyphs.len(), out.color_glyphs.len());
                push_cells(out, context, cache, cells, (row, origin_y), range.clone());
                let own = (range.start as u32 * metrics.width) as i32;
                shift(out, from, pen.round() as i32 - own);
            },
            Laid::Text {
                face,
                shaped,
                cells: sources,
            } => {
                let baseline = origin_y + metrics.baseline as i32 - face.rise;
                for glyph in &shaped.glyphs {
                    let Some(source) = sources.get(glyph.source).map(|col| &cells[*col]) else {
                        continue;
                    };
                    if !source.paint.draw_glyph {
                        continue;
                    }
                    let at = ((pen + glyph.x * scale) * LABEL_STEPS as f32).round() as i32;
                    let key = LabelKey {
                        font: face.font,
                        glyph: glyph.glyph,
                        size: raster,
                        shift: at.rem_euclid(LABEL_STEPS as i32) as u32,
                    };
                    let Lookup::Rendered(rendered) = cache.label_glyph(key) else {
                        continue;
                    };
                    let x = at.div_euclid(LABEL_STEPS as i32) + rendered.entry.left;
                    let y = baseline - (glyph.y * scale).round() as i32 - rendered.entry.top;
                    let Some((x, entry)) = clipped(rendered.entry, x, limits.0, limits.1) else {
                        continue;
                    };
                    let mut quad = GlyphQuad {
                        x,
                        y,
                        entry,
                        color: source.paint.foreground,
                    };
                    // The accent of a letter can reach over the cell as in other text, but not a
                    // stack of marks, or a symbol higher than the letters, such as a bar.
                    if source.cluster || !source.cell.character().is_alphabetic() {
                        quad.cut_to(&height);
                    }
                    if quad.entry.height > 0 {
                        push_run_glyph(
                            out,
                            quad.x,
                            quad.y,
                            quad.entry,
                            rendered.content,
                            &source.paint,
                        );
                    }
                }
            },
        }
        pen += width_of(piece, metrics.width, scale);
    }
    true
}

/// Draws cells of a label as in any other text, at their own place.
fn push_cells(
    out: &mut RowScene,
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    cells: &[RowCell],
    (row, origin_y): (usize, i32),
    range: Range<usize>,
) {
    let metrics = context.metrics;
    let mut text = String::new();
    for col in range.clone() {
        let entry = &cells[col];
        if !entry.paint.draw_glyph {
            continue;
        }
        if entry.complex {
            if entry.unit_end > col {
                let unit = UnitCols {
                    row,
                    start: col,
                    end: entry.unit_end,
                };
                push_unit(out, context, cache, cells, &mut text, unit, origin_y);
            }
            continue;
        }
        // Something else can be drawn right after these cells, such as an ellipsis.
        let spill = if col + 1 < range.end {
            spill_room(cells, context.state.geometry(), row, col)
        } else {
            0
        };
        let origin = ((col as u32 * metrics.width) as i32, origin_y);
        push_glyphs(out, cache, cells, col, origin, metrics, spill);
    }
}

#[cfg(test)]
#[path = "unit/labels.rs"]
mod tests;
