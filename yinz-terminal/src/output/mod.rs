mod native;
pub use native::{
    native_clip, provisional_agreement, serialize_provisional_snapshot, NativePaneScroll,
    NativeRenderState, NavigationFrame, PaneGridInputs, PaneHit, PaneTitle, SkippedFrames, Staging,
    TransferImage, INPUT_ACK_DELAY,
};
mod presentation;
pub use presentation::Presentation;
mod translucency;
pub use translucency::TranslucentOverlayBacking;

use crate::panes::Row;
use crate::ui::damage::CellRect;

use crate::panes::Selection;
use crate::{
    panes::kitty_graphics::store::{InternalImageId, KittyImageStore, ScaledImageKey},
    panes::sixel::SixelImageStore,
    panes::terminal_character::{AnsiCode, CharacterStyles, RcCharacterStyles},
    panes::{grapheme_join, RESET_STYLES},
    panes::{
        LinkAnchor, LinkHandler, PaneId, TerminalCharacter, DEFAULT_STYLES,
        EMPTY_TERMINAL_CHARACTER,
    },
    ClientId,
};
use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write;
use std::rc::Rc;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    str,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::kitty_placeholders::PLACEHOLDER;
use yinz_types::pane_size::SizeInPixels;
use yinz_types::pane_size::{PaneGeom, Size};
use {
    yinz_types::data::HighlightLayer, yinz_types::data::PaneContents,
    yinz_types::data::PaneRenderReport,
};

// Cursor and style updates can run once per span. Give them only a writer so
// they cannot read and copy the accumulated frame on each append.
fn vte_goto_instruction(
    x_coords: usize,
    y_coords: usize,
    vte_output: &mut impl Write,
) -> Result<()> {
    write!(
        vte_output,
        "\u{1b}[{};{}H\u{1b}[m",
        y_coords + 1, // + 1 because VTE is 1 indexed
        x_coords + 1,
    )
    .with_context(|| {
        format!(
            "failed to execute VTE instruction to go to ({}, {})",
            x_coords, y_coords
        )
    })
}

fn vte_hide_cursor_instruction(vte_output: &mut impl Write) -> Result<()> {
    write!(vte_output, "\u{1b}[?25l").context("failed to execute VTE instruction to hide cursor")
}

/// How a chunk's cells are laid out before serializing: the cells, with any width-0 entries
/// folded into the glyph before them, and whether they might form units other than one cell
/// each.
///
/// UI text (pane tabs, notifications, modals) and the translucency compositor build chunks with
/// one cell per `char`, so a combining mark or joiner arrives as its own width-0 cell, while the
/// grid attaches such code points to their cell. Both serializers lay out units over the folded
/// form, so both sources group and cluster the same way. A width-0 entry with no glyph before it
/// in the chunk is kept as it is. One pass decides both things for plain text, which is
/// borrowed unchanged.
pub(crate) fn chunk_units(cells: &[TerminalCharacter]) -> (Cow<'_, [TerminalCharacter]>, bool) {
    let mut zero_width = false;
    let mut may_group = false;
    for cell in cells {
        zero_width |= cell.width() == 0;
        may_group |=
            cell.has_attached() || grapheme_join::new_cell_may_join_a_neighbour(cell.character);
    }
    if !zero_width {
        return (Cow::Borrowed(cells), may_group);
    }
    let mut folded: Vec<TerminalCharacter> = Vec::with_capacity(cells.len());
    for cell in cells {
        if cell.width() == 0
            && let Some(glyph) = folded.last_mut().filter(|glyph| glyph.width() > 0)
        {
            let mut text = String::new();
            cell.push_text_to(&mut text);
            for c in text.chars() {
                if !glyph.attach(c) {
                    break;
                }
            }
            continue;
        }
        folded.push(cell.clone());
    }
    (Cow::Owned(folded), true)
}

fn push_decimal(out: &mut String, value: usize) {
    let _ = write!(out, "{value}");
}

/// Writes one unit (a cell, or a group of cells forming one cluster) to a host terminal.
///
/// We know how many columns the unit occupies in our grid (`unit_columns`), but not how many
/// the host terminal will use to draw its text: hosts disagree on emoji sequences, flags,
/// skin tones, VS16 and combining marks, and a host without mode 2027 may draw a family emoji
/// six columns wide where our grid has two. If the host's idea of the width differs from ours,
/// its cursor ends up somewhere else and everything after the unit on that row is shifted.
///
/// So for units where that can happen (`prepared.complex`, decided in `prepare_unit`), and for
/// every piece of a cluster that a style, selection or group cap split (`split`), which a host
/// joining graphemes draws as one narrower glyph:
///
/// - `ESC[nX` erases our n columns first, so nothing old is left showing in them even if the
///   host draws the text narrower than we think;
/// - the text draws the cluster, at whatever width the host chooses;
/// - `ESC[<row>;<col>H` moves the cursor to the column right after the unit by absolute
///   position, so the rest of the row lands where our grid says regardless of how far the
///   host's cursor actually moved. Zellij uses CHA here; a CUP is what
///   [`Presentation::present`] translates for centered clients. It carries no SGR reset, so the
///   style state the serializer tracks stays valid.
///
/// Plain text, where every width agrees, is written as is so ordinary output costs nothing
/// extra.
fn write_unit_text(
    vte_output: &mut String,
    text: &mut String,
    unit: &[TerminalCharacter],
    unit_columns: usize,
    column: usize,
    row: usize,
    split: bool,
) {
    let (_, complex) = grapheme_join::prepare_unit_into(unit, unit_columns, text);
    if complex || split {
        vte_output.push_str("\u{1b}[");
        push_decimal(vte_output, unit_columns);
        vte_output.push('X');
        vte_output.push_str(text);
        vte_output.push_str("\u{1b}[");
        push_decimal(vte_output, row + 1);
        vte_output.push(';');
        push_decimal(vte_output, column + unit_columns + 1);
        vte_output.push('H');
    } else {
        vte_output.push_str(text);
    }
}

/// The style of the blanks written where a unit does not fit before a client's right edge: the
/// clipped unit's background and nothing else. Built from [`RESET_STYLES`] so that the diff
/// against the previous cell resets its attributes and closes its hyperlink.
fn edge_fill_styles(clipped: &CharacterStyles, styled_underlines: bool) -> CharacterStyles {
    RESET_STYLES
        .background(clipped.background.or(Some(AnsiCode::Reset)))
        .enable_styled_underlines(styled_underlines)
}

/// A selection region with associated styling for highlights and text selection.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct HighlightSelection {
    pub selection: Selection,
    pub bg: Option<AnsiCode>,
    pub fg: Option<AnsiCode>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub layer: HighlightLayer,
}

fn adjust_styles_for_possible_selection(
    chunk_selection_and_colors: &[HighlightSelection],
    character_styles: CharacterStyles,
    chunk_y: usize,
    chunk_width: usize,
) -> CharacterStyles {
    chunk_selection_and_colors
        .iter()
        .find(|hs| hs.selection.contains(chunk_y, chunk_width))
        .map(|hs| {
            let mut styles = character_styles;
            if let Some(bg) = hs.bg {
                styles = styles.background(Some(bg));
            }
            if let Some(fg) = hs.fg {
                styles = styles.foreground(Some(fg));
            }
            if hs.bold {
                styles = styles.bold(Some(AnsiCode::On));
            }
            if hs.italic {
                styles = styles.italic(Some(AnsiCode::On));
            }
            if hs.underline {
                styles = styles.underline(Some(AnsiCode::Underline(None)));
            }
            styles
        })
        .unwrap_or(character_styles)
}

/// Whether a cell's background, after selection highlights (`styles`), stands for
/// the pane's default background: the application left it unset (or an agent theme
/// mapped it to the theme background), it is not reverse video, and any pane default
/// background comes from the session theme rather than a pane-specific color.
fn uses_default_background(
    chunk: &CharacterChunk,
    character: &TerminalCharacter,
    styles: &CharacterStyles,
    x: usize,
) -> bool {
    let selected_background = chunk
        .selection_and_colors()
        .iter()
        .find(|highlight| highlight.selection.contains(chunk.y, x))
        .is_some_and(|highlight| highlight.bg.is_some());
    let mapped_theme_background = !selected_background
        && chunk
            .agent_theme
            .as_ref()
            .is_some_and(|palette| palette.theme_background(*character.styles));
    (matches!(styles.background, None | Some(AnsiCode::Reset)) || mapped_theme_background)
        && styles.reverse != Some(AnsiCode::On)
        && (chunk.pane_default_bg.is_none() || chunk.theme_background)
}

fn adjust_styles_for_custom_bg_fg(
    character_styles: CharacterStyles,
    pane_default_fg: Option<AnsiCode>,
    pane_default_bg: Option<AnsiCode>,
) -> CharacterStyles {
    let mut character_styles = character_styles;
    if (character_styles.foreground.is_none()
        || character_styles.foreground == Some(AnsiCode::Reset))
        && let Some(fg) = pane_default_fg
    {
        character_styles.foreground = Some(fg);
    }
    if (character_styles.background.is_none()
        || character_styles.background == Some(AnsiCode::Reset))
        && let Some(bg) = pane_default_bg
    {
        character_styles.background = Some(bg);
    }
    character_styles
}

fn write_changed_styles(
    character_styles: &mut CharacterStyles,
    current_character_styles: CharacterStyles,
    chunk_changed_colors: Option<[Option<AnsiCode>; 256]>,
    link_handler: Option<&std::cell::Ref<LinkHandler>>,
    osc8_hyperlinks: bool,
    vte_output: &mut impl Write,
) -> Result<()> {
    let err_context = "failed to format changed styles to VTE string";
    // An ANSI terminal has no use for buttons, and a change of them alone must write nothing.
    let current_character_styles = CharacterStyles {
        button: None,
        ..current_character_styles
    };

    if let Some(new_styles) =
        character_styles.update_and_return_diff(&current_character_styles, chunk_changed_colors)
    {
        if osc8_hyperlinks {
            if let Some(osc8_link) =
                link_handler.and_then(|l_h| l_h.output_osc8(new_styles.link_anchor))
            {
                write!(vte_output, "{}{}", new_styles, osc8_link).context(err_context)?;
            } else {
                write!(vte_output, "{}", new_styles).context(err_context)?;
            }
        } else {
            write!(vte_output, "{}", new_styles).context(err_context)?;
        }
    }
    Ok(())
}

/// End a link still open after a chunk. What is written next may be anywhere on the terminal, and
/// its first cell is not compared with the chunk's last one.
fn end_link(last_styles: &CharacterStyles, osc8_hyperlinks: bool, vte_output: &mut String) {
    if osc8_hyperlinks && matches!(last_styles.link_anchor, Some(LinkAnchor::Start(_))) {
        vte_output.push_str("\u{1b}]8;;\u{1b}\\");
    }
}

struct HandoffWriter<'a> {
    metadata: &'a mut yinz_types::agent::theme::AgentThemeHandoff,
    live: &'a [Rc<crate::agent_theme::SourcePalette>],
}

fn serialize_chunks_with_newlines(
    character_chunks: Vec<(CharacterChunk, bool, Option<usize>)>,
    link_handler: Option<&mut Rc<RefCell<LinkHandler>>>,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    max_size: Option<Size>,
    mut handoff: Option<HandoffWriter<'_>>,
) -> Result<String> {
    let err_context = || "failed to serialize input chunks".to_string();

    let mut vte_output = String::new();
    let link_handler = link_handler.map(|l_h| l_h.borrow());
    let mut character_styles = DEFAULT_STYLES.enable_styled_underlines(styled_underlines);
    let mut padding_cursor = None;
    for (character_chunk, is_canonical, padding_start) in character_chunks {
        if let Some((_, styles)) = padding_cursor.take_if(|(y, _)| *y != character_chunk.y) {
            vte_output.push_str("\x1b8");
            character_styles = styles;
        }
        // Skip chunks that are completely outside the size bounds
        if let Some(size) = max_size {
            if character_chunk.y >= size.rows {
                continue; // Chunk is below visible area
            }
            if character_chunk.x >= size.cols {
                continue; // Chunk starts outside visible area
            }
        }

        let chunk_changed_colors = character_chunk.changed_colors();
        let pane_default_fg = character_chunk.pane_default_fg;
        let pane_default_bg = character_chunk.pane_default_bg;
        if let Some(writer) = &mut handoff {
            let index = character_chunk.agent_theme.as_ref().and_then(|palette| {
                if let Some(index) = writer.live.iter().position(|p| Rc::ptr_eq(palette, p)) {
                    return Some(index);
                }
                // An ended pending run must stay unmapped, even if its value
                // matches the snapshot of a live run.
                palette
                    .snapshot()
                    .filter(|s| !s.is_detection_pending())
                    .map(|s| writer.metadata.intern(&s))
            });
            writer.metadata.associate_palette(vte_output.len(), index);
        }
        if is_canonical || vte_output.is_empty() {
            vte_output.push_str("\n\r");
            if handoff.is_some() {
                // A budget cut starts at a canonical row. Make its styles independent
                // of the discarded prefix, just as its palette association is.
                vte_output.push_str("\x1b[0m");
                character_styles = DEFAULT_STYLES.enable_styled_underlines(styled_underlines);
            }
        }
        let mut chunk_width = character_chunk.x;
        for t_character in character_chunk.terminal_characters.iter() {
            // Stop rendering if the next character would exceed max_size.cols
            if let Some(size) = max_size
                && chunk_width + t_character.width() > size.cols
            {
                break; // Stop rendering this chunk
            }

            if padding_start == Some(chunk_width) {
                // Paint implicit cells without advancing the continuation cursor or
                // changing its styles. DECSC/DECRC also preserve pending wrap.
                vte_output.push_str("\x1b7");
                padding_cursor = Some((character_chunk.y, character_styles));
            }

            let current_character_styles = adjust_styles_for_custom_bg_fg(
                adjust_styles_for_possible_selection(
                    character_chunk.selection_and_colors(),
                    if handoff.is_some() {
                        *t_character.styles
                    } else {
                        character_chunk.application_styles(*t_character.styles)
                    },
                    character_chunk.y,
                    chunk_width,
                ),
                pane_default_fg,
                pane_default_bg,
            );
            write_changed_styles(
                &mut character_styles,
                current_character_styles,
                chunk_changed_colors,
                link_handler.as_ref(),
                osc8_hyperlinks,
                &mut vte_output,
            )
            .with_context(err_context)?;
            chunk_width += t_character.width();
            // The destination grid re-attaches the marks, so no erase or cursor move.
            t_character.push_text_to(&mut vte_output);
            if t_character.is_implicit_blank() {
                // Printing handles wrapping at the replay width; the marker only restores
                // provenance, leaving the cursor and styles untouched.
                vte_output.push_str("\x1b]777;yinz;implicit-blank\x1b\\");
            }
        }
    }
    if padding_cursor.is_some() {
        vte_output.push_str("\x1b8");
    }
    Ok(vte_output)
}
#[allow(clippy::too_many_arguments)]
fn serialize_chunks(
    vte_output: &mut String,
    character_chunks: Vec<CharacterChunk>,
    sixel_chunks: Option<&[PaneSixels]>,
    link_handler: Option<&Rc<RefCell<LinkHandler>>>,
    sixel_image_store: Option<&mut SixelImageStore>,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    max_size: Option<Size>,
    kitty_input: Option<KittyFrameInput>,
) -> Result<()> {
    let err_context = || "failed to serialize input chunks".to_string();

    let mut sixel_vte: Option<String> = None;
    // A unicode placeholder is grid text that only means anything beside the image bytes that
    // accompany it. `kitty_input` is `None` in exactly the cases where those bytes are being
    // withheld - the client's host terminal cannot show them, or the client is a watcher - so the
    // cells would land on a terminal that renders U+10EEEE as garbage, which is what a mosh
    // client sees. Blank them instead; the placeholder is width 1, so the row still lines up.
    let suppress_kitty_placeholders = kitty_input.is_none();
    let mut unit_text = String::new();
    for character_chunk in character_chunks {
        let link_handler = character_chunk
            .links
            .as_ref()
            .or(link_handler)
            .map(|handler| handler.borrow());
        // Skip chunks that are completely outside the size bounds
        if let Some(size) = max_size {
            if character_chunk.y >= size.rows {
                continue; // Chunk is below visible area
            }
            if character_chunk.x >= size.cols {
                continue; // Chunk starts outside visible area
            }
        }

        let chunk_changed_colors = character_chunk.changed_colors();
        let pane_default_fg = character_chunk.pane_default_fg;
        let pane_default_bg = character_chunk.pane_default_bg;
        let mut character_styles = DEFAULT_STYLES.enable_styled_underlines(styled_underlines);
        vte_goto_instruction(character_chunk.x, character_chunk.y, vte_output)
            .with_context(err_context)?;
        let (folded, grouped) = chunk_units(&character_chunk.terminal_characters);
        let cells: &[TerminalCharacter] = &folded;
        let styles_at = |cell: &TerminalCharacter, column: usize| {
            adjust_styles_for_custom_bg_fg(
                adjust_styles_for_possible_selection(
                    character_chunk.selection_and_colors(),
                    character_chunk.application_styles(*cell.styles),
                    character_chunk.y,
                    column,
                ),
                pane_default_fg,
                pane_default_bg,
            )
        };
        // Blank the visible columns a unit that does not fit would have started in, so the
        // client's edge does not keep stale text.
        let fill_edge = |vte_output: &mut String,
                         character_styles: &mut CharacterStyles,
                         clipped: &TerminalCharacter,
                         column: usize,
                         cols: usize|
         -> Result<()> {
            if column >= cols {
                return Ok(());
            }
            write_changed_styles(
                character_styles,
                edge_fill_styles(&styles_at(clipped, column), styled_underlines),
                chunk_changed_colors,
                link_handler.as_ref(),
                osc8_hyperlinks,
                vte_output,
            )?;
            vte_output.extend(std::iter::repeat_n(' ', cols - column));
            Ok(())
        };
        let mut chunk_width = character_chunk.x;
        if !grouped {
            // Selections vary by column; everything else that adjusts a cell's style is fixed
            // for the chunk. Without them, a cell sharing the previous cell's styles needs no
            // SGR.
            let has_selections = !character_chunk.selection_and_colors().is_empty();
            let mut previous_styles: Option<&RcCharacterStyles> = None;
            for t_character in cells.iter() {
                // Stop rendering if the next character would exceed max_size.cols
                if let Some(size) = max_size
                    && chunk_width + t_character.width() > size.cols
                {
                    fill_edge(
                        vte_output,
                        &mut character_styles,
                        t_character,
                        chunk_width,
                        size.cols,
                    )
                    .with_context(err_context)?;
                    break; // Stop rendering this chunk
                }

                let styles_unchanged = !has_selections
                    && previous_styles.is_some_and(|previous| previous.ptr_eq(&t_character.styles));
                if !styles_unchanged {
                    write_changed_styles(
                        &mut character_styles,
                        styles_at(t_character, chunk_width),
                        chunk_changed_colors,
                        link_handler.as_ref(),
                        osc8_hyperlinks,
                        vte_output,
                    )
                    .with_context(err_context)?;
                }
                previous_styles = Some(&t_character.styles);
                chunk_width += t_character.width();
                if suppress_kitty_placeholders && t_character.character == PLACEHOLDER {
                    vte_output.push(' ');
                } else {
                    vte_output.push(t_character.character);
                }
            }
            end_link(&character_styles, osc8_hyperlinks, vte_output);
            continue;
        }
        let column_starts: Vec<usize> = cells
            .iter()
            .scan(character_chunk.x, |column, cell| {
                let start = *column;
                *column += cell.width();
                Some(start)
            })
            .collect();
        // As in the plain loop: without selections, a unit whose first cell shares the
        // previous unit's styles allocation needs no SGR. Members of one unit have equal
        // adjusted styles, so the last member stands for the unit.
        let has_selections = !character_chunk.selection_and_colors().is_empty();
        let mut previous_styles: Option<&RcCharacterStyles> = None;
        let mut index = 0;
        let mut previous_cut = false;
        while index < cells.len() {
            let t_character = &cells[index];
            if t_character.width() == 0 {
                previous_styles = None;
                // A width-0 entry with no glyph before it in the chunk, written as before.
                write_changed_styles(
                    &mut character_styles,
                    styles_at(t_character, chunk_width),
                    chunk_changed_colors,
                    link_handler.as_ref(),
                    osc8_hyperlinks,
                    vte_output,
                )
                .with_context(err_context)?;
                t_character.push_text_to(vte_output);
                index += 1;
                continue;
            }
            let group = grapheme_join::group_end(cells, index, |previous, next| {
                (!has_selections && cells[previous].styles.ptr_eq(&cells[next].styles))
                    || styles_at(&cells[previous], column_starts[previous])
                        == styles_at(&cells[next], column_starts[next])
            });
            let unit = &cells[index..group.end];
            let unit_columns: usize = unit.iter().map(|c| c.width()).sum();
            // Clipping breaks per whole unit: a cluster is never cut at the edge.
            if let Some(size) = max_size
                && chunk_width + unit_columns > size.cols
            {
                fill_edge(
                    vte_output,
                    &mut character_styles,
                    t_character,
                    chunk_width,
                    size.cols,
                )
                .with_context(err_context)?;
                break;
            }
            let styles_unchanged = !has_selections
                && previous_styles.is_some_and(|previous| previous.ptr_eq(&t_character.styles));
            if !styles_unchanged {
                write_changed_styles(
                    &mut character_styles,
                    styles_at(t_character, chunk_width),
                    chunk_changed_colors,
                    link_handler.as_ref(),
                    osc8_hyperlinks,
                    vte_output,
                )
                .with_context(err_context)?;
            }
            previous_styles = unit.last().map(|member| &member.styles);
            // A piece next to a cut inside a cluster is written as a complex unit, so a host
            // that joins the pieces into one glyph still puts later cells on their columns.
            let split = group.cut_inside_cluster || previous_cut;
            if suppress_kitty_placeholders && t_character.character == PLACEHOLDER {
                vte_output.push(' ');
            } else if unit.len() == 1 && !t_character.has_attached() && !split {
                vte_output.push(t_character.character);
            } else {
                write_unit_text(
                    vte_output,
                    &mut unit_text,
                    unit,
                    unit_columns,
                    chunk_width,
                    character_chunk.y,
                    split,
                );
            }
            previous_cut = group.cut_inside_cluster;
            chunk_width += unit_columns;
            index = group.end;
        }
        end_link(&character_styles, osc8_hyperlinks, vte_output);
    }
    if let Some(sixel_image_store) = sixel_image_store
        && let Some(sixel_chunks) = sixel_chunks
    {
        for sixel_chunk in sixel_chunks.iter().flat_map(|group| &group.chunks) {
            // Skip sixel chunks that are completely outside the size bounds
            if let Some(size) = max_size {
                if sixel_chunk.cell_y >= size.rows {
                    continue; // Sixel chunk is below visible area
                }
                if sixel_chunk.cell_x >= size.cols {
                    continue; // Sixel chunk starts outside visible area
                }
            }

            let serialized_sixel_image = sixel_image_store.serialize_chunk(sixel_chunk);
            if let Some(serialized_sixel_image) = serialized_sixel_image {
                let sixel_vte = sixel_vte.get_or_insert_with(Default::default);
                vte_goto_instruction(sixel_chunk.cell_x, sixel_chunk.cell_y, sixel_vte)
                    .with_context(err_context)?;
                sixel_vte.push_str(&serialized_sixel_image);
            }
        }
    }
    if let Some(ref sixel_vte) = sixel_vte {
        // we do this at the end because of the implied z-index,
        // images should be above text unless the text was explicitly inserted after them (the
        // latter being a case we handle in our own internal state and not in the output)
        let save_cursor_position = "\u{1b}[s";
        let restore_cursor_position = "\u{1b}[u";
        vte_output.push_str(save_cursor_position);
        vte_output.push_str(sixel_vte);
        vte_output.push_str(restore_cursor_position);
    }
    if let Some(kitty_input) = kitty_input {
        // Written in place, since a transmission is megabytes; withdrawn if there was nothing.
        let before = vte_output.len();
        vte_output.push_str("\u{1b}[s");
        let commands_start = vte_output.len();
        serialize_kitty_frame(kitty_input, vte_output).with_context(err_context)?;
        if vte_output.len() == commands_start {
            vte_output.truncate(before);
        } else {
            vte_output.push_str("\u{1b}[u");
        }
    }
    Ok(())
}

type AbsoluteMiddleStart = usize;
type AbsoluteMiddleEnd = usize;
type PadLeftEndBy = usize;
type PadRightStartBy = usize;
fn adjust_middle_segment_for_wide_chars(
    middle_start: usize,
    middle_end: usize,
    terminal_characters: &[TerminalCharacter],
) -> Result<(
    AbsoluteMiddleStart,
    AbsoluteMiddleEnd,
    PadLeftEndBy,
    PadRightStartBy,
)> {
    let err_context = || {
        format!(
            "failed to adjust middle segment (from {} to {}) for wide chars: '{:?}'",
            middle_start, middle_end, terminal_characters
        )
    };

    // a boundary at column 0 is already reached before the first character - without
    // this the loop treats the first character as straddling it and pads over the cut
    let mut absolute_middle_start_index = if middle_start == 0 { Some(0) } else { None };
    let mut absolute_middle_end_index = if middle_end == 0 { Some(0) } else { None };
    let mut current_x = 0;
    let mut pad_left_end_by = 0;
    let mut pad_right_start_by = 0;
    for (absolute_index, t_character) in terminal_characters.iter().enumerate() {
        current_x += t_character.width();
        if current_x >= middle_start && absolute_middle_start_index.is_none() {
            if current_x > middle_start {
                pad_left_end_by = current_x - middle_start;
                absolute_middle_start_index = Some(absolute_index);
            } else {
                absolute_middle_start_index = Some(absolute_index + 1);
            }
        }
        if current_x >= middle_end && absolute_middle_end_index.is_none() {
            absolute_middle_end_index = Some(absolute_index + 1);
            if current_x > middle_end {
                pad_right_start_by = current_x - middle_end;
            }
        }
    }
    Ok((
        absolute_middle_start_index.with_context(err_context)?,
        absolute_middle_end_index.with_context(err_context)?,
        pad_left_end_by,
        pad_right_start_by,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KittyChunkKey {
    pub pane_id: PaneId,
    pub placement_uid: u64,
    pub sub_index: u32,
}

/// An image as the host holds it: the internal image and the crop/size variant it was transmitted as.
pub type HostImageKey = (InternalImageId, Option<ScaledImageKey>);

fn host_image_key(chunk: &KittyImageChunk) -> HostImageKey {
    (
        chunk.internal_image_id,
        chunk.scaled_px.map(|_| chunk.variant_key),
    )
}

#[derive(Debug, Clone)]
pub struct HostPlacementRecord {
    pub host_image_id: u32,
    pub host_placement_id: u32,
    pub image_key: HostImageKey,
    pub geometry: KittyImageChunk,
}

#[derive(Debug, Clone)]
pub struct HostImageRecord {
    pub host_image_id: u32,
    pub raster_revision: u64,
}

#[derive(Debug, Clone)]
struct HeldPlacement {
    shown: HostPlacementRecord,
    /// A replacement waiting for a budget slot has no transfer to track yet.
    deferred: Option<InternalImageId>,
}

#[derive(Debug, Clone)]
pub struct HostKittyState {
    pub transmitted: HashMap<HostImageKey, HostImageRecord>,
    pub live_placements: HashMap<KittyChunkKey, HostPlacementRecord>,
    /// The picture a native client still shows, keyed by the placement that will replace it
    /// when there is room to send its pixels or its last chunk arrives.
    held: HashMap<KittyChunkKey, HeldPlacement>,
    /// Host images that are no longer `transmitted`, whose delete waits for `held` placements.
    freed: BTreeSet<u32>,
    next_host_image_id: u32,
    next_host_placement_id: u32,
}

impl Default for HostKittyState {
    fn default() -> Self {
        HostKittyState {
            transmitted: HashMap::new(),
            live_placements: HashMap::new(),
            held: HashMap::new(),
            freed: BTreeSet::new(),
            next_host_image_id: 2_000_000_000,
            next_host_placement_id: 1,
        }
    }
}

pub struct KittyFrameInput<'a> {
    pub chunks_by_pane: HashMap<PaneId, Vec<KittyImageChunk>>,
    pub rendered_panes: HashSet<PaneId>,
    pub updated_placements: HashSet<(PaneId, u64)>,
    pub visible_panes: Option<&'a HashSet<PaneId>>,
    pub kitty_image_store: &'a mut KittyImageStore,
    pub host_state: &'a mut HostKittyState,
    pub host_display_cleared: bool,
}

fn pane_sort_key(pane_id: PaneId) -> (u8, u32) {
    match pane_id {
        PaneId::Terminal(id) => (0, id.get()),
        PaneId::Plugin(id) => (1, id.get()),
    }
}

fn emit_kitty_transmit(
    out: &mut String,
    host_image_id: u32,
    width: usize,
    height: usize,
    b64: &str,
) -> Result<()> {
    let err_context = "failed to serialize kitty transmit";
    // An image is megabytes of base64: size the buffer once and copy the payload in directly,
    // rather than growing it chunk by chunk through the formatter.
    const CHUNK: usize = 4096;
    const CHUNK_OVERHEAD: usize = 64;
    let chunk_count = b64.len().div_ceil(CHUNK).max(1);
    out.reserve(b64.len() + chunk_count * CHUNK_OVERHEAD);
    let last = chunk_count - 1;
    for part_index in 0..chunk_count {
        let start = part_index * CHUNK;
        let part = &b64[start..b64.len().min(start + CHUNK)];
        let more = if part_index == last { 0 } else { 1 };
        if part_index == 0 {
            write!(
                out,
                "\u{1b}_Ga=t,q=2,f=32,o=z,t=d,i={},s={},v={},m={};",
                host_image_id, width, height, more
            )
            .context(err_context)?;
        } else {
            write!(out, "\u{1b}_Gq=2,m={};", more).context(err_context)?;
        }
        out.push_str(part);
        out.push_str("\u{1b}\\");
    }
    Ok(())
}

/// Appends the frame's Kitty commands to `out`.
fn serialize_kitty_frame(kitty_input: KittyFrameInput, out: &mut String) -> Result<()> {
    let err_context = "failed to serialize kitty frame";
    let KittyFrameInput {
        mut chunks_by_pane,
        rendered_panes,
        updated_placements,
        visible_panes,
        kitty_image_store,
        host_state,
        host_display_cleared,
    } = kitty_input;
    if host_display_cleared {
        host_state.live_placements.clear();
    }
    let mut freed: Vec<(HostImageKey, u32)> = host_state
        .transmitted
        .iter()
        // A full repaint may erase placements without freeing host image data. Delete our
        // old host IDs before forgetting them and transmitting replacement IDs.
        .filter(|(image_key, record)| {
            host_display_cleared
                || kitty_image_store.raster_revision(image_key.0) != Some(record.raster_revision)
                || image_key.1.is_some_and(|variant| {
                    !kitty_image_store.has_scaled_variant(image_key.0, variant)
                })
        })
        .map(|(image_key, record)| (*image_key, record.host_image_id))
        .collect();
    freed.sort_by_key(|(_, host_id)| *host_id);
    for (image_key, host_id) in freed {
        write!(out, "\u{1b}_Ga=d,q=2,d=I,i={}\u{1b}\\", host_id).context(err_context)?;
        host_state.transmitted.remove(&image_key);
    }
    host_state
        .live_placements
        .retain(|_, record| host_state.transmitted.contains_key(&record.image_key));
    if let Some(visible_panes) = visible_panes {
        let mut to_delete: Vec<(KittyChunkKey, u32, u32)> = host_state
            .live_placements
            .iter()
            .filter(|(key, _)| !visible_panes.contains(&key.pane_id))
            .map(|(key, record)| (key.clone(), record.host_image_id, record.host_placement_id))
            .collect();
        to_delete.sort_by_key(|(key, _, _)| {
            (pane_sort_key(key.pane_id), key.placement_uid, key.sub_index)
        });
        for (key, host_image_id, host_placement_id) in to_delete {
            write!(
                out,
                "\u{1b}_Ga=d,q=2,d=i,i={},p={}\u{1b}\\",
                host_image_id, host_placement_id
            )
            .context(err_context)?;
            host_state.live_placements.remove(&key);
        }
    }
    // Overlay placements update independently of their owning pane, even when fully covered.
    let mut rendered: Vec<PaneId> = rendered_panes
        .iter()
        .copied()
        .chain(chunks_by_pane.keys().copied())
        .chain(updated_placements.iter().map(|(pane, _)| *pane))
        .collect();
    rendered.sort_unstable();
    rendered.dedup();
    rendered.sort_by_key(|pane_id| pane_sort_key(*pane_id));
    for pane_id in rendered {
        let chunks = chunks_by_pane.remove(&pane_id).unwrap_or_default();
        let mut by_uid: BTreeMap<u64, Vec<KittyImageChunk>> = BTreeMap::new();
        for chunk in chunks {
            by_uid.entry(chunk.placement_uid).or_default().push(chunk);
        }
        let mut current: BTreeMap<KittyChunkKey, KittyImageChunk> = BTreeMap::new();
        for (placement_uid, mut group) in by_uid {
            group.sort_by_key(|chunk| (chunk.cell_y, chunk.cell_x));
            for (sub_index, chunk) in group.into_iter().enumerate() {
                current.insert(
                    KittyChunkKey {
                        pane_id,
                        placement_uid,
                        sub_index: sub_index as u32,
                    },
                    chunk,
                );
            }
        }
        let mut stale: Vec<(KittyChunkKey, u32, u32)> = host_state
            .live_placements
            .iter()
            .filter(|(key, _)| {
                key.pane_id == pane_id
                    && (rendered_panes.contains(&pane_id)
                        || updated_placements.contains(&(pane_id, key.placement_uid)))
                    && !current.contains_key(key)
            })
            .map(|(key, record)| (key.clone(), record.host_image_id, record.host_placement_id))
            .collect();
        stale.sort_by_key(|(key, _, _)| (key.placement_uid, key.sub_index));
        for (key, host_image_id, host_placement_id) in stale {
            write!(
                out,
                "\u{1b}_Ga=d,q=2,d=i,i={},p={}\u{1b}\\",
                host_image_id, host_placement_id
            )
            .context(err_context)?;
            host_state.live_placements.remove(&key);
        }
        if current.len() > 1 {
            let missing = current
                .values()
                .map(host_image_key)
                .filter(|key| !host_state.transmitted.contains_key(key));
            kitty_image_store
                .prepare_encodings(missing)
                .context("failed to compress kitty images")?;
        }
        for (key, chunk) in current {
            let image_key @ (_, variant) = host_image_key(&chunk);
            let host_image_id = match host_state.transmitted.get(&image_key) {
                Some(record) => record.host_image_id,
                None => {
                    let raster_dims = match variant {
                        Some(variant) => kitty_image_store
                            .ensure_scaled_variant(chunk.internal_image_id, variant)
                            .then_some(variant.size),
                        None => kitty_image_store
                            .raster_for_output(chunk.internal_image_id, None, false)
                            .map(|(width, height, _)| (width as usize, height as usize)),
                    };
                    let (width, height) = match raster_dims {
                        Some(dims) => dims,
                        None => continue,
                    };
                    let b64 = match kitty_image_store
                        .zlib_base64_for(chunk.internal_image_id, variant)
                        .context("failed to compress kitty image")?
                    {
                        Some(b64) => b64,
                        None => continue,
                    };
                    let host_image_id = host_state.next_host_image_id;
                    host_state.next_host_image_id += 1;
                    emit_kitty_transmit(out, host_image_id, width, height, &b64)?;
                    host_state.transmitted.insert(
                        image_key,
                        HostImageRecord {
                            host_image_id,
                            raster_revision: kitty_image_store
                                .raster_revision(chunk.internal_image_id)
                                .context("transmitted kitty image is missing")?,
                        },
                    );
                    host_image_id
                },
            };
            let existing = host_state.live_placements.get(&key).map(|record| {
                (
                    record.host_placement_id,
                    record.geometry,
                    record.host_image_id,
                )
            });
            let host_placement_id = match existing {
                Some((_, geometry, existing_host_image_id))
                    if geometry == chunk && existing_host_image_id == host_image_id =>
                {
                    continue;
                },
                Some((host_placement_id, _, existing_host_image_id)) => {
                    if existing_host_image_id != host_image_id {
                        write!(
                            out,
                            "\u{1b}_Ga=d,q=2,d=i,i={},p={}\u{1b}\\",
                            existing_host_image_id, host_placement_id
                        )
                        .context(err_context)?;
                    }
                    host_placement_id
                },
                None => {
                    let host_placement_id = host_state.next_host_placement_id;
                    host_state.next_host_placement_id += 1;
                    host_placement_id
                },
            };
            vte_goto_instruction(chunk.cell_x, chunk.cell_y, out).context(err_context)?;
            write!(
                out,
                "\u{1b}_Ga=p,q=2,i={},p={},x={},y={},w={},h={},X={},Y={},z={},C=1\u{1b}\\",
                host_image_id,
                host_placement_id,
                chunk.source_px_x,
                chunk.source_px_y,
                chunk.source_px_width,
                chunk.source_px_height,
                chunk.cell_offset_x,
                chunk.cell_offset_y,
                chunk.z_index
            )
            .context(err_context)?;
            host_state.live_placements.insert(
                key,
                HostPlacementRecord {
                    host_image_id,
                    host_placement_id,
                    image_key,
                    geometry: chunk,
                },
            );
        }
    }
    Ok(())
}

/// Shared by `Output::serialize_with_size`, which acts on the answer, and
/// `Output::cursor_is_cropped_for`, which is how the caller asks for it - one expression, so the
/// two cannot drift.
fn cursor_is_cropped(cursor_coordinates: Option<(usize, usize)>, max_size: Size) -> bool {
    cursor_coordinates
        .is_some_and(|(cursor_x, cursor_y)| cursor_y >= max_size.rows || cursor_x >= max_size.cols)
}

/// Sixel slices from one pane render, kept in paint order across panes.
#[derive(Clone, Debug)]
struct PaneSixels {
    pane: PaneId,
    chunks: Vec<SixelImageChunk>,
}

#[derive(Clone, Debug, Default)]
pub struct Output {
    pre_vte_instructions: HashMap<ClientId, Vec<String>>,
    post_vte_instructions: HashMap<ClientId, Vec<String>>,
    client_character_chunks: HashMap<ClientId, Vec<CharacterChunk>>,
    compositions: HashMap<ClientId, translucency::Composition>,
    native_geometry: HashMap<ClientId, yinz_types::structured_render::GeometryRecord>,
    /// Screen overlays each native client sees this frame, in paint order, appended to its
    /// geometry as `PANE_POPUP` rects.
    native_popups: HashMap<ClientId, Vec<yinz_types::structured_render::PaneRect>>,
    /// Each client's overlay images this frame, so native frames cut them only by the popups
    /// painted after them and with the cell size they were built with. ANSI output ignores
    /// these: the images themselves stay in `client_kitty_chunks`.
    overlay_kitty_tags: HashMap<ClientId, Vec<OverlayKittyTag>>,
    native_scroll: HashMap<ClientId, Vec<NativePaneScroll>>,
    /// Windows that reserve Ctrl+wheel for text sizing, including those without pane grids.
    pub ctrl_wheel_text_clients: HashSet<ClientId>,
    /// What decides each native client's pane grid sizes this frame. The regular and watcher
    /// outputs carry the same inputs, so both passes size a pane alike.
    pane_grid_inputs: HashMap<ClientId, PaneGridInputs>,
    /// Whether this output collects the panes' own grids; the watchers' output does not.
    collect_pane_local: bool,
    pane_local: HashMap<ClientId, native::PaneLocalPass>,
    /// Panes whose text size each client can change.
    changeable_panes: HashMap<ClientId, HashSet<PaneId>>,
    /// The clients whose window is told that there are several tab groups.
    tab_groups_shown: HashSet<ClientId>,
    /// Clients for which a pane's grid changed size this frame.
    resized_pane_grids: HashSet<ClientId>,
    sixel_chunks: HashMap<ClientId, Vec<PaneSixels>>,
    client_kitty_chunks: HashMap<ClientId, HashMap<PaneId, Vec<KittyImageChunk>>>,
    client_rendered_kitty_panes: HashMap<ClientId, HashSet<PaneId>>,
    client_updated_kitty_placements: HashMap<ClientId, HashSet<(PaneId, u64)>>,
    client_kitty_visible_panes: HashMap<ClientId, HashSet<PaneId>>,
    clients_with_cleared_host_display: HashSet<ClientId>,
    client_link_handlers: HashMap<ClientId, Rc<RefCell<LinkHandler>>>,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
    kitty_image_store: Rc<RefCell<KittyImageStore>>,
    kitty_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    kitty_host_state: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
    sixel_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    floating_panes_stack: Option<FloatingPanesStack>,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    pane_render_report: PaneRenderReport,
    /// Whether `add_pane_contents` builds the plugin pane render report. Off by default: the
    /// report is built only while a plugin subscribes to it.
    collect_pane_render_report: bool,
    /// Record consumed output only for the client the watchers follow.
    pub pane_change_client: Option<ClientId>,
    /// Who the pass that draws into this output is for.
    pub pane_pass: PanePass,
    pub rendered_pane_contents: HashSet<PaneId>,
    pub rendered_pane_frames: HashSet<PaneId>,
    pub rendered_pane_boundaries: bool,
    pub rendered_margin_damage: Vec<CellRect>,
    // per client: a smaller client (eg. a watcher) must be cropped against its own cursor, not
    // against whichever client happened to render last
    cursor_coordinates: HashMap<ClientId, (usize, usize)>,
    clients_with_hidden_cursor: HashSet<ClientId>,
    /// Whether each client's host terminal presents this frame atomically (DECSET 2026). Such a
    /// host never displays anything between the frame's first and last byte, so the cursor cannot
    /// be seen following the chunks as they paint and does not have to be hidden while they do.
    /// A client absent from the map has not said, and is hidden the old way.
    synchronized_output_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    /// One answer for every client in this output, when the map above cannot give the right one.
    /// The watchers' frame is keyed by the *followed* client's id but is delivered to the
    /// watchers' terminals, so what that client's host can do says nothing about whether these
    /// bytes may leave the cursor up while they paint.
    atomic_frames_override: Option<bool>,
    // what the session's toasts paint over this frame. they are not panes and so are not in
    // `floating_panes_stack`, but they are drawn above everything and must occlude the cursor the
    // same way a floating pane does
    notification_rects: HashMap<ClientId, Vec<CellRect>>,
    // What each client's own context menu paints over this frame.
    context_menu_rects: HashMap<ClientId, Vec<CellRect>>,
    // A native input overlay owns the cursor even outside its painted rectangle.
    input_overlay_clients: HashSet<ClientId>,
}

impl Output {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sixel_image_store: Rc<RefCell<SixelImageStore>>,
        character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
        styled_underlines: bool,
        osc8_hyperlinks: bool,
        kitty_image_store: Rc<RefCell<KittyImageStore>>,
        kitty_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
        kitty_host_state: Rc<RefCell<HashMap<ClientId, HostKittyState>>>,
        sixel_host_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
        synchronized_output_capabilities: Rc<RefCell<HashMap<ClientId, bool>>>,
    ) -> Self {
        Output {
            sixel_image_store,
            character_cell_size,
            styled_underlines,
            osc8_hyperlinks,
            kitty_image_store,
            kitty_host_capabilities,
            kitty_host_state,
            sixel_host_capabilities,
            synchronized_output_capabilities,
            ..Default::default()
        }
    }

    pub fn add_clients(
        &mut self,
        client_ids: &HashSet<ClientId>,
        link_handler: Rc<RefCell<LinkHandler>>,
        floating_panes_stack: Option<FloatingPanesStack>,
    ) {
        self.floating_panes_stack = floating_panes_stack;
        for client_id in client_ids {
            self.client_link_handlers
                .insert(*client_id, link_handler.clone());
            self.client_character_chunks.insert(*client_id, vec![]);
        }
    }
    /// Leave every other client out of a pass that has nothing for them. `add_clients` gives each
    /// viewer of a rendered tab an entry, and each entry becomes a native frame.
    pub fn keep_only_clients(&mut self, clients: &[ClientId]) {
        self.client_character_chunks
            .retain(|client, _| clients.contains(client));
    }
    /// The cursor is only positioned once all panes contributed to the frame, so this can be
    /// reached from more than one place - hide each client's cursor at most once per frame.
    ///
    /// A client whose host presents the frame atomically is skipped entirely: nothing between the
    /// frame's first and last byte is ever displayed there, so the cursor is never seen trailing
    /// the chunks, and the hide/show pair it would need to undo costs a `?25h` and a cursor-shape
    /// CSI on every frame - which restarts the host's blink phase. It is deliberately *not*
    /// recorded in `clients_with_hidden_cursor`, because that set is what tells the cursor pass
    /// whether it has a hide to undo.
    pub fn hide_cursor_for_clients(&mut self, client_ids: impl Iterator<Item = ClientId>) {
        let needing_a_hide: Vec<ClientId> = client_ids
            .filter(|client_id| !self.host_presents_frames_atomically(*client_id))
            .collect();
        let client_ids: Vec<ClientId> = needing_a_hide
            .into_iter()
            .filter(|client_id| self.clients_with_hidden_cursor.insert(*client_id))
            .collect();
        for client_id in client_ids {
            self.add_pre_vte_instruction_to_client(client_id, "\u{1b}[?25l");
        }
    }

    /// Whether this client's host terminal shows a whole frame at once (DECSET 2026). Unknown
    /// clients answer `false`, so a client that has not reported keeps the old behaviour.
    pub fn host_presents_frames_atomically(&self, client_id: ClientId) -> bool {
        if let Some(atomic_frames_override) = self.atomic_frames_override {
            return atomic_frames_override;
        }
        self.synchronized_output_capabilities
            .borrow()
            .get(&client_id)
            .copied()
            .unwrap_or(false)
    }

    /// Answer `host_presents_frames_atomically` with this, for every client, whatever the shared
    /// map says. For an output whose client ids are not the ids of the terminals it is going to -
    /// the watchers' frame, which carries the followed client's id.
    pub fn set_host_presents_frames_atomically(&mut self, atomic: bool) {
        self.atomic_frames_override = Some(atomic);
    }

    /// Whether this frame hid `client_id`'s cursor, and so owes it a `?25h`.
    pub fn cursor_was_hidden_for(&self, client_id: ClientId) -> bool {
        self.clients_with_hidden_cursor.contains(&client_id)
    }

    /// Whether anything in this frame moved `client_id`'s hardware cursor, and so obliges the
    /// cursor pass to put it back.
    ///
    /// Chunks do, obviously. So do the post-VTE instructions, which are full of absolute gotos -
    /// a pane's raw VTE passthrough, another client's fake cursor, a repainted frame, a terminal
    /// title. `pre_vte_instructions` is deliberately excluded: the only thing in there is this
    /// pass's own cursor hide and the display clear, and counting the hide is what made
    /// `is_dirty()` unconditionally true here and the cursor memo dead.
    pub fn frame_moved_cursor_for(&self, client_id: ClientId) -> bool {
        self.post_vte_instructions
            .get(&client_id)
            .is_some_and(|instructions| !instructions.is_empty())
            || self
                .client_character_chunks
                .get(&client_id)
                .is_some_and(|chunks| !chunks.is_empty())
            || self
                .sixel_chunks
                .get(&client_id)
                .is_some_and(|chunks| !chunks.is_empty())
            || self
                .client_kitty_chunks
                .get(&client_id)
                .is_some_and(|by_pane| by_pane.values().any(|chunks| !chunks.is_empty()))
    }
    /// `add_clients` sets the stack of whichever tab is rendering, so a later pass over the tabs
    /// (eg. positioning the cursor) needs to point the output back at its own tab's stack.
    /// Swap in a new occlusion stack, returning the one it replaced so callers that need to emit
    /// unclipped chunks (eg. notifications) can put it back afterwards.
    pub fn set_floating_panes_stack(
        &mut self,
        floating_panes_stack: Option<FloatingPanesStack>,
    ) -> Option<FloatingPanesStack> {
        std::mem::replace(&mut self.floating_panes_stack, floating_panes_stack)
    }
    /// Start a frame's rectangle-limited text compositor for these clients. The ordinary
    /// occlusion stack remains responsible for cursor and graphics clipping.
    pub fn begin_translucent_composition(
        &mut self,
        clients: &HashSet<ClientId>,
        overlays: Vec<(usize, CellRect, u8)>,
        foreground: yinz_types::colors::PaletteColor,
        background: yinz_types::colors::PaletteColor,
        tint: yinz_types::colors::PaletteColor,
        terminal_emulator_color_codes: &HashMap<usize, String>,
    ) {
        if overlays.is_empty() {
            return;
        }
        let host_colors = translucency::host_colors(terminal_emulator_color_codes);
        let composition =
            translucency::Composition::new(overlays, foreground, background, tint, host_colors);
        for client in clients {
            self.compositions.insert(*client, composition.clone());
        }
    }
    /// Keep background text out of the visible cursor's cell in a translucent pane.
    pub fn protect_translucent_cursor_cell(
        &mut self,
        client: ClientId,
        x: usize,
        y: usize,
        z_index: Option<usize>,
    ) {
        if let Some(composition) = self.compositions.get_mut(&client) {
            // Cursor indices address the occlusion stack; text layer zero is the tiled panes.
            composition.protect_cursor_cell(x, y, z_index.map(|z| z + 1).unwrap_or(0));
        }
    }

    /// Flush before screen menus and notifications contribute their opaque cells.
    pub fn finish_translucent_composition(&mut self) {
        for (client, composition) in self.compositions.drain() {
            if let Some(chunks) = self.client_character_chunks.get_mut(&client) {
                chunks.extend(composition.finish());
            }
        }
    }

    /// Compose a screen overlay over this client's already-composed panes and notifications.
    /// The caller repaints intersecting panes when `backing.prepare()` requests it.
    pub fn add_translucent_overlay(
        &mut self,
        client_id: ClientId,
        rect: CellRect,
        opacity: u8,
        overlay_chunks: Vec<CharacterChunk>,
        cursor: Option<(usize, usize)>,
        palette: yinz_types::style::Palette,
        tint: yinz_types::colors::PaletteColor,
        terminal_emulator_color_codes: &HashMap<usize, String>,
        backing: &mut TranslucentOverlayBacking,
    ) -> Result<()> {
        let display_cleared = self.host_display_cleared_for_client(client_id);
        let Some(chunks) = self.client_character_chunks.get_mut(&client_id) else {
            return Ok(());
        };
        backing.prepare(rect, opacity, palette, tint, terminal_emulator_color_codes);
        let mut composition = backing.update(chunks, display_cleared)?;
        composition.add(&overlay_chunks, 1);
        if let Some((x, y)) = cursor {
            composition.protect_cursor_cell(x, y, 1);
        }
        let mut outside = vec![];
        // Clip one at a time to preserve paint order where notifications overlap pane chunks.
        for chunk in std::mem::take(chunks) {
            outside.extend(
                composition
                    .outside_chunks(vec![chunk], 0)
                    .context("failed to clip text under screen overlay")?,
            );
        }
        outside.extend(composition.finish());
        *chunks = outside;

        let clip = FloatingPanesStack::occluding([rect]);
        if let Some(cell_size) = *self.character_cell_size.borrow() {
            if let Some(groups) = self.sixel_chunks.get_mut(&client_id) {
                groups.retain_mut(|group| {
                    group.chunks = clip.visible_sixel_image_chunks(
                        std::mem::take(&mut group.chunks),
                        None,
                        &cell_size,
                    );
                    !group.chunks.is_empty()
                });
            }
            if let Some(panes) = self.client_kitty_chunks.get_mut(&client_id) {
                for chunks in panes.values_mut() {
                    *chunks =
                        clip.visible_kitty_image_chunks(std::mem::take(chunks), None, &cell_size);
                }
            }
        }
        Ok(())
    }

    pub fn set_input_overlay_clients(&mut self, clients: impl Iterator<Item = ClientId>) {
        self.input_overlay_clients = clients.collect();
    }
    pub fn add_character_chunks_to_client(
        &mut self,
        client_id: ClientId,
        mut character_chunks: Vec<CharacterChunk>,
        z_index: Option<usize>,
    ) -> Result<()> {
        if let Some(composition) = self.compositions.get_mut(&client_id) {
            composition.add(&character_chunks, z_index.unwrap_or(0));
            character_chunks =
                composition.outside_chunks(character_chunks, z_index.unwrap_or(0))?;
        }
        if let Some(client_character_chunks) = self.client_character_chunks.get_mut(&client_id) {
            if let Some(floating_panes_stack) = &self.floating_panes_stack {
                let mut visible_character_chunks = floating_panes_stack
                    .visible_character_chunks(character_chunks, z_index)
                    .with_context(|| {
                        format!("failed to add character chunks for client {}", client_id)
                    })?;
                client_character_chunks.append(&mut visible_character_chunks);
            } else {
                client_character_chunks.append(&mut character_chunks);
            }
        }
        Ok(())
    }
    pub fn add_character_chunks_to_multiple_clients(
        &mut self,
        mut character_chunks: Vec<CharacterChunk>,
        client_ids: impl Iterator<Item = ClientId>,
        z_index: Option<usize>,
    ) -> Result<()> {
        // This runs for every visible pane on every frame. Only the clients before the
        // last get a copy; the last one takes the chunks themselves, so a single-client
        // session never clones a frame.
        let mut client_ids = client_ids.peekable();
        while let Some(client_id) = client_ids.next() {
            let chunks = if client_ids.peek().is_some() {
                character_chunks.clone()
            } else {
                std::mem::take(&mut character_chunks)
            };
            self.add_character_chunks_to_client(client_id, chunks, z_index)
                .context("failed to add character chunks for multiple clients")?;
        }
        Ok(())
    }
    pub fn add_post_vte_instruction_to_multiple_clients(
        &mut self,
        client_ids: impl Iterator<Item = ClientId>,
        vte_instruction: &str,
    ) {
        for client_id in client_ids {
            self.add_post_vte_instruction_to_client(client_id, vte_instruction);
        }
    }
    pub fn add_pre_vte_instruction_to_multiple_clients(
        &mut self,
        client_ids: impl Iterator<Item = ClientId>,
        vte_instruction: &str,
    ) {
        for client_id in client_ids {
            self.add_pre_vte_instruction_to_client(client_id, vte_instruction);
        }
    }
    pub fn mark_host_display_cleared_for_clients(
        &mut self,
        client_ids: impl Iterator<Item = ClientId>,
    ) {
        for client_id in client_ids {
            self.clients_with_cleared_host_display.insert(client_id);
        }
    }
    pub fn mark_host_display_cleared_for_client(&mut self, client_id: ClientId) {
        self.clients_with_cleared_host_display.insert(client_id);
    }
    pub fn host_display_cleared_for_client(&self, client_id: ClientId) -> bool {
        self.clients_with_cleared_host_display.contains(&client_id)
    }
    pub fn add_post_vte_instruction_to_client(
        &mut self,
        client_id: ClientId,
        vte_instruction: &str,
    ) {
        // Control-only output needs a client entry even when no panes rendered.
        self.client_character_chunks.entry(client_id).or_default();
        let entry = self.post_vte_instructions.entry(client_id).or_default();
        entry.push(String::from(vte_instruction));
    }
    pub fn add_pre_vte_instruction_to_client(
        &mut self,
        client_id: ClientId,
        vte_instruction: &str,
    ) {
        self.client_character_chunks.entry(client_id).or_default();
        let entry = self.pre_vte_instructions.entry(client_id).or_default();
        entry.push(String::from(vte_instruction));
    }
    pub fn add_sixel_image_chunks_to_client(
        &mut self,
        client_id: ClientId,
        pane: PaneId,
        sixel_image_chunks: Vec<SixelImageChunk>,
        z_index: Option<usize>,
    ) {
        self.add_sixel_image_chunks_to_multiple_clients(
            pane,
            sixel_image_chunks,
            std::iter::once(client_id),
            z_index,
        );
    }
    pub fn add_sixel_image_chunks_to_multiple_clients(
        &mut self,
        pane: PaneId,
        sixel_image_chunks: Vec<SixelImageChunk>,
        client_ids: impl Iterator<Item = ClientId>,
        z_index: Option<usize>,
    ) {
        let Some(cell_size) = *self.character_cell_size.borrow() else {
            return;
        };
        let mut chunks = if let Some(stack) = &self.floating_panes_stack {
            stack.visible_sixel_image_chunks(sixel_image_chunks, z_index, &cell_size)
        } else {
            sixel_image_chunks
        };
        if chunks.is_empty() {
            return;
        }
        let mut clients = client_ids.peekable();
        while let Some(client) = clients.next() {
            let group = if clients.peek().is_some() {
                chunks.clone()
            } else {
                std::mem::take(&mut chunks)
            };
            self.sixel_chunks
                .entry(client)
                .or_default()
                .push(PaneSixels {
                    pane,
                    chunks: group,
                });
        }
    }
    /// Append an overlay image beneath this client's notifications. Reconcile all fragments of
    /// this placement, including full coverage, without implying that its owning pane repainted.
    pub fn add_overlay_kitty_image(
        &mut self,
        client: ClientId,
        pane: PaneId,
        chunk: KittyImageChunk,
        cell_size: SizeInPixels,
    ) {
        self.client_updated_kitty_placements
            .entry(client)
            .or_default()
            .insert((pane, chunk.placement_uid));
        self.overlay_kitty_tags
            .entry(client)
            .or_default()
            .push(OverlayKittyTag {
                pane,
                placement_uid: chunk.placement_uid,
                popups_before: self.native_popups.get(&client).map_or(0, Vec::len),
                cell_size,
            });
        let clip = FloatingPanesStack::occluding(
            self.notification_rects
                .get(&client)
                .into_iter()
                .flatten()
                .copied(),
        );
        let mut chunks = clip.visible_kitty_image_chunks(vec![chunk], None, &cell_size);
        self.client_kitty_chunks
            .entry(client)
            .or_default()
            .entry(pane)
            .or_default()
            .append(&mut chunks);
    }
    pub fn add_kitty_image_chunks_to_client(
        &mut self,
        client_id: ClientId,
        pane_id: PaneId,
        kitty_image_chunks: Vec<KittyImageChunk>,
        z_index: Option<usize>,
    ) {
        self.client_rendered_kitty_panes
            .entry(client_id)
            .or_default()
            .insert(pane_id);
        let mut kitty_chunks = match (
            *self.character_cell_size.borrow(),
            &self.floating_panes_stack,
        ) {
            (Some(character_cell_size), Some(floating_panes_stack)) => floating_panes_stack
                .visible_kitty_image_chunks(kitty_image_chunks, z_index, &character_cell_size),
            _ => kitty_image_chunks,
        };
        self.client_kitty_chunks
            .entry(client_id)
            .or_default()
            .entry(pane_id)
            .or_default()
            .append(&mut kitty_chunks);
    }
    pub fn add_kitty_image_chunks_to_multiple_clients(
        &mut self,
        pane_id: PaneId,
        kitty_image_chunks: Vec<KittyImageChunk>,
        client_ids: impl Iterator<Item = ClientId>,
        z_index: Option<usize>,
    ) {
        let kitty_chunks = match (
            *self.character_cell_size.borrow(),
            &self.floating_panes_stack,
        ) {
            (Some(character_cell_size), Some(floating_panes_stack)) => floating_panes_stack
                .visible_kitty_image_chunks(kitty_image_chunks, z_index, &character_cell_size),
            _ => kitty_image_chunks,
        };
        let mut kitty_chunks = kitty_chunks;
        let mut client_ids = client_ids.peekable();
        while let Some(client_id) = client_ids.next() {
            let mut chunks = if client_ids.peek().is_some() {
                kitty_chunks.clone()
            } else {
                std::mem::take(&mut kitty_chunks)
            };
            self.client_rendered_kitty_panes
                .entry(client_id)
                .or_default()
                .insert(pane_id);
            self.client_kitty_chunks
                .entry(client_id)
                .or_default()
                .entry(pane_id)
                .or_default()
                .append(&mut chunks);
        }
    }
    pub fn set_kitty_visible_panes(&mut self, client_id: ClientId, pane_ids: HashSet<PaneId>) {
        self.client_kitty_visible_panes.insert(client_id, pane_ids);
    }
    pub fn serialize(&mut self) -> Result<HashMap<ClientId, String>> {
        let err_context = || "failed to serialize output to clients".to_string();

        let mut serialized_render_instructions = HashMap::new();

        for (client_id, client_character_chunks) in self.client_character_chunks.drain() {
            let mut client_serialized_render_instructions = String::new();

            // append pre-vte instructions for this client
            let host_display_cleared = self.clients_with_cleared_host_display.remove(&client_id);
            if let Some(pre_vte_instructions_for_client) =
                self.pre_vte_instructions.remove(&client_id)
            {
                for vte_instruction in pre_vte_instructions_for_client {
                    client_serialized_render_instructions.push_str(&vte_instruction);
                }
            }

            let kitty_chunks_by_pane = self.client_kitty_chunks.remove(&client_id);
            let kitty_rendered_panes = self.client_rendered_kitty_panes.remove(&client_id);
            let kitty_updated_placements = self.client_updated_kitty_placements.remove(&client_id);
            let kitty_visible_panes = self.client_kitty_visible_panes.remove(&client_id);
            // Bookkeeping for native frames only; ANSI hosts take the overlay images as is.
            self.overlay_kitty_tags.remove(&client_id);
            let client_host_is_kitty_capable = self
                .kitty_host_capabilities
                .borrow()
                .get(&client_id)
                .copied()
                .unwrap_or(false);
            let client_host_is_sixel_capable = self
                .sixel_host_capabilities
                .borrow()
                .get(&client_id)
                .copied()
                .unwrap_or(false);
            let mut kitty_image_store;
            let mut kitty_host_state_map;
            let kitty_input = if client_host_is_kitty_capable {
                kitty_image_store = self.kitty_image_store.borrow_mut();
                kitty_host_state_map = self.kitty_host_state.borrow_mut();
                Some(KittyFrameInput {
                    chunks_by_pane: kitty_chunks_by_pane.unwrap_or_default(),
                    rendered_panes: kitty_rendered_panes.unwrap_or_default(),
                    updated_placements: kitty_updated_placements.unwrap_or_default(),
                    visible_panes: kitty_visible_panes.as_ref(),
                    kitty_image_store: &mut kitty_image_store,
                    host_state: kitty_host_state_map.entry(client_id).or_default(),
                    host_display_cleared,
                })
            } else {
                None
            };

            // append the actual vte
            let sixel_chunks_for_client = if client_host_is_sixel_capable {
                self.sixel_chunks.get(&client_id).map(Vec::as_slice)
            } else {
                None
            };
            serialize_chunks(
                &mut client_serialized_render_instructions,
                client_character_chunks,
                sixel_chunks_for_client,
                self.client_link_handlers.get(&client_id),
                Some(&mut self.sixel_image_store.borrow_mut()),
                self.styled_underlines,
                self.osc8_hyperlinks,
                None, // No size constraints for regular rendering
                kitty_input,
            )
            .with_context(err_context)?;

            // append post-vte instructions for this client
            if let Some(post_vte_instructions_for_client) =
                self.post_vte_instructions.remove(&client_id)
            {
                for vte_instruction in post_vte_instructions_for_client {
                    client_serialized_render_instructions.push_str(&vte_instruction);
                }
            }
            if !client_serialized_render_instructions.is_empty() {
                serialized_render_instructions
                    .insert(client_id, client_serialized_render_instructions);
            }
        }
        Ok(serialized_render_instructions)
    }
    pub fn serialize_with_size(
        &mut self,
        max_size: Option<Size>,
    ) -> Result<HashMap<ClientId, String>> {
        self.serialize_for_watcher(max_size, None)
    }

    pub fn serialize_for_watcher(
        &mut self,
        max_size: Option<Size>,
        recipient: Option<ClientId>,
    ) -> Result<HashMap<ClientId, String>> {
        let err_context =
            || "failed to serialize output to clients with size constraints".to_string();

        let mut serialized_render_instructions = HashMap::new();

        for (client_id, client_character_chunks) in self.client_character_chunks.drain() {
            let mut client_serialized_render_instructions = String::new();
            self.overlay_kitty_tags.remove(&client_id);

            // append pre-vte instructions for this client
            if let Some(pre_vte_instructions_for_client) =
                self.pre_vte_instructions.remove(&client_id)
            {
                for vte_instruction in pre_vte_instructions_for_client {
                    client_serialized_render_instructions.push_str(&vte_instruction);
                }
            }

            // append the actual vte with size constraints
            let client_host_is_sixel_capable = self
                .sixel_host_capabilities
                .borrow()
                .get(&recipient.unwrap_or(client_id))
                .copied()
                .unwrap_or(false);
            let sixel_chunks_for_client = if client_host_is_sixel_capable {
                self.sixel_chunks.get(&client_id).map(Vec::as_slice)
            } else {
                None
            };
            serialize_chunks(
                &mut client_serialized_render_instructions,
                client_character_chunks,
                sixel_chunks_for_client,
                self.client_link_handlers.get(&client_id),
                Some(&mut self.sixel_image_store.borrow_mut()),
                self.styled_underlines,
                self.osc8_hyperlinks,
                max_size,
                None,
            )
            .with_context(err_context)?;

            // append post-vte instructions for this client
            if let Some(post_vte_instructions_for_client) =
                self.post_vte_instructions.remove(&client_id)
            {
                for vte_instruction in post_vte_instructions_for_client {
                    client_serialized_render_instructions.push_str(&vte_instruction);
                }
            }

            // Check if cursor was cropped and hide it if necessary
            if let Some(max_size) = max_size
                && cursor_is_cropped(self.cursor_coordinates.get(&client_id).copied(), max_size)
            {
                vte_hide_cursor_instruction(&mut client_serialized_render_instructions)
                    .with_context(err_context)?;
            }

            if !client_serialized_render_instructions.is_empty() {
                serialized_render_instructions
                    .insert(client_id, client_serialized_render_instructions);
            }
        }
        Ok(serialized_render_instructions)
    }
    /// Whether `client_id`'s cursor falls outside `max_size`, and so is hidden by
    /// `serialize_with_size` rather than placed.
    ///
    /// That hide reaches one watcher's byte stream only, and the memo of what the host was told
    /// lives in the tab, keyed by the *followed* client - so the caller has to ask, or the frame
    /// that brings the cursor back into range decides it has nothing to say and the watcher's
    /// cursor stays down for good.
    pub fn cursor_is_cropped_for(&self, client_id: ClientId, max_size: Size) -> bool {
        cursor_is_cropped(self.cursor_coordinates.get(&client_id).copied(), max_size)
    }
    /// The cell size viewers draw this output's images with, once one is known.
    pub fn character_cell_size(&self) -> Option<SizeInPixels> {
        *self.character_cell_size.borrow()
    }
    pub fn is_dirty(&self) -> bool {
        !self.pre_vte_instructions.is_empty()
            || !self.post_vte_instructions.is_empty()
            || !self.compositions.is_empty()
            || self.client_character_chunks.values().any(|c| !c.is_empty())
            // Rows outside the frame's crop of a pane reach a native client only in its grid.
            || self.pane_local.values().any(|local| local.has_rows())
            || self.sixel_chunks.values().any(|c| !c.is_empty())
            || self
                .client_kitty_chunks
                .values()
                .any(|chunks_by_pane| chunks_by_pane.values().any(|c| !c.is_empty()))
            || self.has_pending_kitty_host_deletes()
            || self
                .client_updated_kitty_placements
                .values()
                .any(|placements| !placements.is_empty())
    }
    /// A freed image or a pane that lost its last visible placement can need a delete
    /// even when no text changed. A client held back from this frame pays its own
    /// deletes on its next pass and must not make this one dirty for everybody else.
    pub fn has_pending_kitty_host_deletes(&self) -> bool {
        let kitty_image_store = self.kitty_image_store.borrow();
        let kitty_host_state = self.kitty_host_state.borrow();
        self.client_character_chunks
            .keys()
            .filter_map(|client| kitty_host_state.get(client).map(|state| (client, state)))
            .any(|(client, host_state)| {
                host_state.transmitted.keys().any(|(internal_id, _)| {
                    kitty_image_store.raster_revision(*internal_id).is_none()
                }) || host_state.held.values().any(|held| {
                    held.deferred
                        .is_some_and(|id| kitty_image_store.raster_revision(id).is_none())
                }) || self.client_kitty_chunks.get(client).is_some_and(|panes| {
                    host_state
                        .live_placements
                        .keys()
                        .chain(host_state.held.keys())
                        .any(|key| panes.get(&key.pane_id).is_some_and(Vec::is_empty))
                })
            })
    }
    pub fn has_rendered_assets(&self) -> bool {
        // pre_vte and post_vte are not considered rendered assets as they should not be visible
        !self.compositions.is_empty()
            || self.client_character_chunks.values().any(|c| !c.is_empty())
            || self.sixel_chunks.values().any(|c| !c.is_empty())
            || self
                .client_kitty_chunks
                .values()
                .any(|chunks_by_pane| chunks_by_pane.values().any(|c| !c.is_empty()))
    }
    /// Where `client_id`'s own cursor was placed, so `serialize_with_size` can tell whether it fell
    /// outside *this* client's size and must be hidden. Only the real cursor is recorded - a fake
    /// cursor belongs to another client and must not decide this one's crop.
    pub fn set_cursor_coordinates(
        &mut self,
        client_id: ClientId,
        cursor_x: usize,
        cursor_y: usize,
    ) {
        self.cursor_coordinates
            .insert(client_id, (cursor_x, cursor_y));
    }
    /// Where each client's notifications paint this frame, in absolute session coordinates.
    ///
    /// Set once for the whole frame, before anything renders, so both the real cursor and the fake
    /// cursors standing in for other clients are tested against the same geometry - and so a fake
    /// cursor, which is a post-VTE instruction and would otherwise be drawn *after* the toast's
    /// own cells, is not painted on top of the box.
    pub fn set_notification_rects(&mut self, notification_rects: HashMap<ClientId, Vec<CellRect>>) {
        self.notification_rects = notification_rects;
    }
    pub fn cursor_is_covered_by_notification(
        &self,
        x: usize,
        y: usize,
        client_id: ClientId,
    ) -> bool {
        self.notification_rects
            .get(&client_id)
            .into_iter()
            .flatten()
            .any(|rect| rect.contains(x, y))
    }
    /// Where each client's context menu paints this frame, in absolute session coordinates.
    ///
    /// Set before anything renders, for the reason `set_notification_rects` gives: a fake cursor is
    /// decided while the panes draw and is emitted as a post-VTE instruction, so it would otherwise
    /// be painted over a menu that had not been drawn yet when it was decided.
    pub fn set_context_menu_rects(&mut self, context_menu_rects: HashMap<ClientId, Vec<CellRect>>) {
        self.context_menu_rects = context_menu_rects;
    }
    /// Whether something this frame paints for `client` above the panes, without repainting
    /// it every frame, covers any cell of `rect` (session coordinates, the chunks' space): its
    /// toasts, its context menu, or an input overlay, which owns the whole view. Screen overlays
    /// recorded as native popups this pass count too, so any overlay the native scene lists
    /// above a pane keeps that pane's rows from moving under it.
    pub(crate) fn static_overlay_covers(&self, client: ClientId, rect: CellRect) -> bool {
        if self.input_overlay_clients.contains(&client) {
            return true;
        }
        let overlaps = |other: &CellRect| {
            !other.is_empty()
                && !rect.is_empty()
                && other.x < rect.x + rect.cols
                && rect.x < other.x + other.cols
                && other.y < rect.y + rect.rows
                && rect.y < other.y + other.rows
        };
        self.notification_rects
            .get(&client)
            .into_iter()
            .chain(self.context_menu_rects.get(&client))
            .flatten()
            .any(overlaps)
            || self
                .native_popups
                .get(&client)
                .into_iter()
                .flatten()
                .any(|popup| {
                    overlaps(&CellRect {
                        x: popup.x.into(),
                        y: popup.y.into(),
                        cols: popup.cols.into(),
                        rows: popup.rows.into(),
                    })
                })
    }
    /// Whether `client_id` may be shown a cursor at this cell - its own, or the fake one standing
    /// in for another client. `client_id` is the client doing the *looking*: a menu is drawn only
    /// for the client that opened it, so only that client's menu can hide anything from them.
    pub fn cursor_is_visible(
        &self,
        cursor_x: usize,
        cursor_y: usize,
        z_index: Option<usize>,
        client_id: ClientId,
    ) -> bool {
        if self.input_overlay_clients.contains(&client_id) {
            return false;
        }
        if self.cursor_is_covered_by_notification(cursor_x, cursor_y, client_id) {
            return false;
        }
        if self
            .context_menu_rects
            .get(&client_id)
            .is_some_and(|rects| rects.iter().any(|rect| rect.contains(cursor_x, cursor_y)))
        {
            return false;
        }
        self.floating_panes_stack
            .as_ref()
            .map(|s| s.cursor_is_visible(cursor_x, cursor_y, z_index))
            .unwrap_or(true)
    }
    /// Turn building the plugin pane render report on or off for later `add_pane_contents` calls.
    pub fn set_collect_pane_render_report(&mut self, collect: bool) {
        self.collect_pane_render_report = collect;
    }
    /// Record a pane's contents for the plugin pane render report. `pane_contents` runs only when
    /// collection is on and the pane has recipients, so callers pay nothing otherwise.
    pub fn add_pane_contents(
        &mut self,
        client_ids: &[ClientId],
        pane_id: PaneId,
        pane_contents: impl FnOnce() -> PaneContents,
    ) {
        if !self.collect_pane_render_report || client_ids.is_empty() {
            return;
        }
        self.pane_render_report
            .add_pane_contents(client_ids, pane_id, pane_contents());
    }
    pub fn drain_pane_render_report(&mut self) -> PaneRenderReport {
        let empty_pane_render_report = PaneRenderReport::default();
        std::mem::replace(&mut self.pane_render_report, empty_pane_render_report)
    }
}

// this struct represents the geometry of a group of floating panes
// we use it to filter out CharacterChunks who are behind these geometries
// and so would not be visible. If a chunk is partially covered, it is adjusted
// to include only the non-covered parts
#[derive(Debug, Clone, Default)]
pub struct FloatingPanesStack {
    pub layers: Vec<PaneGeom>,
}

#[derive(Clone, Copy)]
struct ImageChunkGeometry {
    cell_x: usize,
    cell_y: usize,
    source_px_x: usize,
    source_px_y: usize,
    source_px_width: usize,
    source_px_height: usize,
}

impl ImageChunkGeometry {
    fn remove_covered_parts<T>(
        &self,
        pane_geom: &PaneGeom,
        character_cell_size: &SizeInPixels,
        to_chunk: impl Fn(Self) -> T,
    ) -> Vec<T> {
        // Round up to the nearest cell edge. An exact multiple (including an empty image) is
        // kept as is, so a zero cell size never divides an empty source.
        let round_up = |pixels: usize, cell: usize| {
            if pixels.is_multiple_of(cell) {
                pixels
            } else {
                pixels.next_multiple_of(cell)
            }
        };
        let rounded_height = round_up(self.source_px_height, character_cell_size.height);
        let rounded_width = round_up(self.source_px_width, character_cell_size.width);

        let pane_top_edge = pane_geom.y * character_cell_size.height;
        let pane_left_edge = pane_geom.x * character_cell_size.width;
        let pane_bottom_edge = (pane_geom.y + pane_geom.rows.as_usize().saturating_sub(1))
            * character_cell_size.height;
        let pane_right_edge =
            (pane_geom.x + pane_geom.cols.as_usize().saturating_sub(1)) * character_cell_size.width;
        let image_top_edge = self.cell_y * character_cell_size.height;
        let image_bottom_edge = image_top_edge + rounded_height;
        let image_left_edge = self.cell_x * character_cell_size.width;
        let image_right_edge = image_left_edge + rounded_width;

        let mut uncovered_chunks = vec![];
        let pane_covers_chunk_completely = pane_top_edge <= image_top_edge
            && pane_bottom_edge >= image_bottom_edge
            && pane_left_edge <= image_left_edge
            && pane_right_edge >= image_right_edge;
        let pane_intersects_with_chunk_vertically = (pane_left_edge >= image_left_edge
            && pane_left_edge <= image_right_edge)
            || (pane_right_edge >= image_left_edge && pane_right_edge <= image_right_edge)
            || (pane_left_edge <= image_left_edge && pane_right_edge >= image_right_edge);
        let pane_intersects_with_chunk_horizontally = (pane_top_edge >= image_top_edge
            && pane_top_edge <= image_bottom_edge)
            || (pane_bottom_edge >= image_top_edge && pane_bottom_edge <= image_bottom_edge)
            || (pane_top_edge <= image_top_edge && pane_bottom_edge >= image_bottom_edge);
        if pane_covers_chunk_completely {
            return uncovered_chunks;
        }
        if pane_top_edge >= image_top_edge
            && pane_top_edge <= image_bottom_edge
            && pane_intersects_with_chunk_vertically
        {
            let top_image_chunk = Self {
                cell_x: self.cell_x,
                cell_y: self.cell_y,
                source_px_x: self.source_px_x,
                source_px_y: self.source_px_y,
                source_px_width: rounded_width,
                source_px_height: pane_top_edge - image_top_edge,
            };
            uncovered_chunks.push(to_chunk(top_image_chunk));
        }
        if pane_bottom_edge <= image_bottom_edge
            && pane_bottom_edge >= image_top_edge
            && pane_intersects_with_chunk_vertically
        {
            let bottom_image_chunk = Self {
                cell_x: self.cell_x,
                cell_y: (pane_bottom_edge / character_cell_size.height) + 1,
                source_px_x: self.source_px_x,
                source_px_y: self.source_px_y
                    + (pane_bottom_edge - image_top_edge)
                    + character_cell_size.height,
                source_px_width: rounded_width,
                source_px_height: (rounded_height - (pane_bottom_edge - image_top_edge))
                    .saturating_sub(character_cell_size.height),
            };
            uncovered_chunks.push(to_chunk(bottom_image_chunk));
        }
        // Side strips span the rows the pane shares with the image; the top strip, if any, has
        // already taken the rows above the pane. Built only after the horizontal intersection
        // check, which keeps the height subtraction from underflowing.
        let covered_above = pane_top_edge.saturating_sub(image_top_edge);
        let side_strip = |cell_x: usize, source_px_x: usize, source_px_width: usize| Self {
            cell_x,
            cell_y: std::cmp::max(self.cell_y, pane_top_edge / character_cell_size.height),
            source_px_x,
            source_px_y: self.source_px_y + covered_above,
            source_px_width,
            source_px_height: std::cmp::min(
                pane_bottom_edge - std::cmp::max(pane_top_edge, image_top_edge)
                    + character_cell_size.height,
                rounded_height.saturating_sub(covered_above),
            ),
        };
        if pane_left_edge >= image_left_edge
            && pane_left_edge <= image_right_edge
            && pane_intersects_with_chunk_horizontally
        {
            uncovered_chunks.push(to_chunk(side_strip(
                self.cell_x,
                self.source_px_x,
                rounded_width.saturating_sub(image_right_edge.saturating_sub(pane_left_edge)),
            )));
        }
        if pane_right_edge <= image_right_edge
            && pane_right_edge >= image_left_edge
            && pane_intersects_with_chunk_horizontally
        {
            uncovered_chunks.push(to_chunk(side_strip(
                (pane_right_edge / character_cell_size.width) + 1,
                self.source_px_x + (pane_right_edge - image_left_edge) + character_cell_size.width,
                (rounded_width.saturating_sub(pane_right_edge - image_left_edge))
                    .saturating_sub(character_cell_size.width),
            )));
        }
        if uncovered_chunks.is_empty() {
            uncovered_chunks.push(to_chunk(*self));
        }
        uncovered_chunks
    }
}

/// An overlay image in `client_kitty_chunks`, identified by its pane and placement.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OverlayKittyTag {
    pub pane: PaneId,
    pub placement_uid: u64,
    /// How many native popups this client had recorded when the image was added: only the
    /// popups after them paint above it.
    pub popups_before: usize,
    /// The cell size the image's pixel geometry was built with.
    pub cell_size: SizeInPixels,
}

impl FloatingPanesStack {
    /// Occluding layers for cell rectangles that are not panes, such as screen overlays.
    pub fn occluding(rects: impl IntoIterator<Item = CellRect>) -> Self {
        FloatingPanesStack {
            layers: rects
                .into_iter()
                .map(|rect| PaneGeom {
                    x: rect.x,
                    y: rect.y,
                    cols: yinz_types::pane_size::Dimension::fixed(rect.cols),
                    rows: yinz_types::pane_size::Dimension::fixed(rect.rows),
                    ..Default::default()
                })
                .collect(),
        }
    }

    /// Find the first cell in the region left exposed by layers above this depth.
    pub fn first_uncovered_cell(&self, region: CellRect, depth: usize) -> Option<(usize, usize)> {
        let higher = self.layers.get(depth..).unwrap_or_default();
        let right = region.x + region.cols;
        let bottom = region.y + region.rows;
        let mut y = region.y;
        while y < bottom {
            let mut next_y = bottom;
            let mut x = region.x;
            while x < right {
                let covering = higher.iter().find(|pane| {
                    pane.x <= x
                        && x < pane.x + pane.cols.as_usize()
                        && pane.y <= y
                        && y < pane.y + pane.rows.as_usize()
                });
                let Some(pane) = covering else {
                    return Some((x, y));
                };
                x = pane.x + pane.cols.as_usize();
                next_y = next_y.min(pane.y + pane.rows.as_usize());
            }
            // This span union covers every row until one of its layers ends.
            y = next_y;
        }
        None
    }

    pub fn visible_character_chunks(
        &self,
        character_chunks: Vec<CharacterChunk>,
        z_index: Option<usize>,
    ) -> Result<Vec<CharacterChunk>> {
        self.clip_character_chunks(character_chunks, z_index, None)
    }

    /// Apply the live text clipping rules within a standalone snapshot's allocation budget.
    pub fn clip_snapshot_text(
        &self,
        chunks: Vec<CharacterChunk>,
        depth: usize,
        remaining: &mut usize,
    ) -> Result<Vec<CharacterChunk>> {
        self.clip_character_chunks(chunks, Some(depth), Some(remaining))
    }

    fn clip_character_chunks(
        &self,
        mut chunks_to_check: Vec<CharacterChunk>,
        z_index: Option<usize>,
        mut remaining: Option<&mut usize>,
    ) -> Result<Vec<CharacterChunk>> {
        let err_context = || {
            format!(
                "failed to determine visible character chunks at z-index {:?}",
                z_index
            )
        };

        let z_index = z_index.unwrap_or(0);
        let mut visible_chunks = vec![];
        'chunk_loop: while let Some(mut c_chunk) = chunks_to_check.pop() {
            let panes_to_check = self.layers.iter().skip(z_index);
            for pane_geom in panes_to_check {
                let new_chunk_to_check = self
                    .remove_covered_parts(pane_geom, &mut c_chunk, remaining.as_deref_mut())
                    .with_context(err_context)?;
                if let Some(new_chunk_to_check) = new_chunk_to_check {
                    // this happens when the pane covers the middle of the chunk, and so we
                    // end up with an extra chunk we need to check (eg. against panes above
                    // this one)
                    chunks_to_check.push(new_chunk_to_check);
                }
                if c_chunk.terminal_characters.is_empty() {
                    continue 'chunk_loop;
                }
            }
            visible_chunks.push(c_chunk);
        }
        Ok(visible_chunks)
    }
    pub fn visible_sixel_image_chunks(
        &self,
        mut sixel_image_chunks: Vec<SixelImageChunk>,
        z_index: Option<usize>,
        character_cell_size: &SizeInPixels,
    ) -> Vec<SixelImageChunk> {
        let z_index = z_index.unwrap_or(0);
        let mut chunks_to_check: Vec<SixelImageChunk> = std::mem::take(&mut sixel_image_chunks);
        let panes_to_check = self.layers.iter().skip(z_index);
        for pane_geom in panes_to_check {
            let chunks_to_check_against_this_pane: Vec<SixelImageChunk> =
                std::mem::take(&mut chunks_to_check);
            for s_chunk in chunks_to_check_against_this_pane {
                let mut uncovered_chunks =
                    self.remove_covered_sixel_parts(pane_geom, &s_chunk, character_cell_size);
                chunks_to_check.append(&mut uncovered_chunks);
            }
        }
        chunks_to_check
    }
    pub fn visible_kitty_image_chunks(
        &self,
        mut kitty_image_chunks: Vec<KittyImageChunk>,
        z_index: Option<usize>,
        character_cell_size: &SizeInPixels,
    ) -> Vec<KittyImageChunk> {
        let z_index = z_index.unwrap_or(0);
        let mut chunks_to_check: Vec<KittyImageChunk> = std::mem::take(&mut kitty_image_chunks);
        let panes_to_check = self.layers.iter().skip(z_index);
        for pane_geom in panes_to_check {
            let chunks_to_check_against_this_pane: Vec<KittyImageChunk> =
                std::mem::take(&mut chunks_to_check);
            for k_chunk in chunks_to_check_against_this_pane {
                let mut uncovered_chunks =
                    self.remove_covered_kitty_parts(pane_geom, &k_chunk, character_cell_size);
                chunks_to_check.append(&mut uncovered_chunks);
            }
        }
        chunks_to_check
    }
    fn remove_covered_kitty_parts(
        &self,
        pane_geom: &PaneGeom,
        k_chunk: &KittyImageChunk,
        character_cell_size: &SizeInPixels,
    ) -> Vec<KittyImageChunk> {
        ImageChunkGeometry {
            cell_x: k_chunk.cell_x,
            cell_y: k_chunk.cell_y,
            source_px_x: k_chunk.source_px_x,
            source_px_y: k_chunk.source_px_y,
            source_px_width: k_chunk.source_px_width,
            source_px_height: k_chunk.source_px_height,
        }
        .remove_covered_parts(pane_geom, character_cell_size, |geometry| KittyImageChunk {
            cell_x: geometry.cell_x,
            cell_y: geometry.cell_y,
            source_px_x: geometry.source_px_x,
            source_px_y: geometry.source_px_y,
            source_px_width: geometry.source_px_width,
            source_px_height: geometry.source_px_height,
            ..*k_chunk
        })
        .into_iter()
        .filter(|chunk| chunk.source_px_width > 0 && chunk.source_px_height > 0)
        .collect()
    }
    fn remove_covered_parts(
        &self,
        pane_geom: &PaneGeom,
        c_chunk: &mut CharacterChunk,
        remaining: Option<&mut usize>,
    ) -> Result<Option<CharacterChunk>> {
        let err_context = || {
            format!(
                "failed to remove covered parts from floating panes: {:#?}",
                self
            )
        };

        let pane_top_edge = pane_geom.y;
        let pane_left_edge = pane_geom.x;
        let pane_bottom_edge = pane_geom.y + pane_geom.rows.as_usize().saturating_sub(1);
        let pane_right_edge = pane_geom.x + pane_geom.cols.as_usize().saturating_sub(1);
        let c_chunk_left_side = c_chunk.x;
        let c_chunk_right_side = c_chunk.x + (c_chunk.width()).saturating_sub(1);
        if pane_top_edge <= c_chunk.y && pane_bottom_edge >= c_chunk.y {
            if pane_left_edge <= c_chunk_left_side && pane_right_edge >= c_chunk_right_side {
                // pane covers chunk completely
                drop(c_chunk.terminal_characters.drain(..));
                return Ok(None);
            } else if pane_right_edge >= c_chunk_left_side
                && pane_right_edge < c_chunk_right_side
                && pane_left_edge <= c_chunk_left_side
            {
                // pane covers chunk partially to the left
                let covered_part = c_chunk.drain_by_width(pane_right_edge + 1 - c_chunk_left_side);
                drop(covered_part);
                c_chunk.x = pane_right_edge + 1;
                return Ok(None);
            } else if pane_left_edge >= c_chunk_left_side
                && pane_left_edge <= c_chunk_right_side
                && pane_right_edge >= c_chunk_right_side
            {
                // pane covers chunk partially to the right
                c_chunk.retain_by_width(pane_left_edge - c_chunk_left_side);
                return Ok(None);
            } else if pane_left_edge >= c_chunk_left_side && pane_right_edge <= c_chunk_right_side {
                // pane covers chunk middle
                if let Some(remaining) = remaining {
                    *remaining = remaining
                        .checked_sub(std::mem::size_of::<CharacterChunk>())
                        .context("clipped pane text exceeds the snapshot budget")?;
                }
                let (left_chunk_characters, right_chunk_characters) = c_chunk
                    .cut_middle_out(
                        pane_left_edge - c_chunk_left_side,
                        (pane_right_edge + 1) - c_chunk_left_side,
                    )
                    .with_context(err_context)?;
                let left_chunk_x = c_chunk_left_side;
                let right_chunk_x = pane_right_edge + 1;
                let mut left_chunk =
                    CharacterChunk::new(left_chunk_characters, left_chunk_x, c_chunk.y);
                left_chunk.pane_default_fg = c_chunk.pane_default_fg;
                left_chunk.pane_default_bg = c_chunk.pane_default_bg;
                left_chunk.theme_background = c_chunk.theme_background;
                left_chunk.changed_colors = c_chunk.changed_colors;
                left_chunk.agent_theme = c_chunk.agent_theme.clone();
                left_chunk.links = c_chunk.links.clone();
                left_chunk.row_shift = c_chunk.row_shift;
                if !c_chunk.selection_and_colors.is_empty() {
                    left_chunk.selection_and_colors = c_chunk.selection_and_colors.clone();
                }

                c_chunk.x = right_chunk_x;
                c_chunk.terminal_characters = right_chunk_characters;
                return Ok(Some(left_chunk));
            }
        };
        Ok(None)
    }
    fn remove_covered_sixel_parts(
        &self,
        pane_geom: &PaneGeom,
        s_chunk: &SixelImageChunk,
        character_cell_size: &SizeInPixels,
    ) -> Vec<SixelImageChunk> {
        ImageChunkGeometry {
            cell_x: s_chunk.cell_x,
            cell_y: s_chunk.cell_y,
            source_px_x: s_chunk.sixel_image_pixel_x,
            source_px_y: s_chunk.sixel_image_pixel_y,
            source_px_width: s_chunk.sixel_image_pixel_width,
            source_px_height: s_chunk.sixel_image_pixel_height,
        }
        .remove_covered_parts(pane_geom, character_cell_size, |geometry| SixelImageChunk {
            cell_x: geometry.cell_x,
            cell_y: geometry.cell_y,
            sixel_image_pixel_x: geometry.source_px_x,
            sixel_image_pixel_y: geometry.source_px_y,
            sixel_image_pixel_width: geometry.source_px_width,
            sixel_image_pixel_height: geometry.source_px_height,
            ..*s_chunk
        })
    }
    pub fn cursor_is_visible(
        &self,
        cursor_x: usize,
        cursor_y: usize,
        z_index: Option<usize>,
    ) -> bool {
        let z_index = z_index.map(|z| z + 1).unwrap_or(0); // +1 because we only check panes above the active pane
        let panes_to_check = self.layers.iter().skip(z_index);
        for pane_geom in panes_to_check {
            let pane_top_edge = pane_geom.y;
            let pane_left_edge = pane_geom.x;
            let pane_bottom_edge = pane_geom.y + pane_geom.rows.as_usize().saturating_sub(1);
            let pane_right_edge = pane_geom.x + pane_geom.cols.as_usize().saturating_sub(1);
            if pane_top_edge <= cursor_y
                && pane_bottom_edge >= cursor_y
                && pane_left_edge <= cursor_x
                && pane_right_edge >= cursor_x
            {
                return false;
            }
        }
        true
    }
}

/// Who one pass over a tab's panes draws for. Panes keep what each client was last shown, and
/// only a pass that reaches those clients may change it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanePass {
    /// Every client of the tab.
    #[default]
    Everyone,
    /// One client again, after the pass for everyone.
    OneClient,
    /// Watchers, who see what an attached client's own pass just drew.
    Replay,
}

#[derive(Debug, Clone, Default)]
pub struct CharacterChunk {
    pub terminal_characters: Vec<TerminalCharacter>,
    pub x: usize,
    pub y: usize,
    pub changed_colors: Option<[Option<AnsiCode>; 256]>,
    pub pane_default_fg: Option<AnsiCode>,
    pub pane_default_bg: Option<AnsiCode>,
    /// Theme backgrounds remain eligible for the pane opacity setting.
    pub theme_background: bool,
    pub agent_theme: Option<Rc<crate::agent_theme::SourcePalette>>,
    /// The table the cells' link anchors index. A pane keeps the table of the tab it was opened
    /// in when it moves to another, so the table of the tab being drawn is only a fallback.
    pub links: Option<Rc<RefCell<LinkHandler>>>,
    selection_and_colors: Vec<HighlightSelection>,
    /// The scroll this row took part in since the last render, when the grid allows native
    /// viewers to move its rows instead of receiving them again. Cuts and clones keep it, so
    /// the native serializer can tell when another layer covered part of the shifted rows.
    pub row_shift: Option<RowShift>,
}

/// A rectangle of rows that scrolled up by `lines` since the last render, in the same
/// coordinates as the chunks that carry it. `moved` rows hold what the rows `lines` below them
/// held at the previous render, so a viewer that applies the shift needs only the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowShift {
    pub x: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
    pub lines: usize,
    pub moved: bool,
}

impl RowShift {
    /// The same rectangle with the moved flag cleared, so every row of one shift compares equal.
    pub fn rect(&self) -> Self {
        Self {
            moved: false,
            ..*self
        }
    }
}

pub use crate::panes::kitty_graphics::grid_state::KittyImageChunk;
pub use crate::panes::sixel::SixelImageChunk;

impl CharacterChunk {
    pub fn application_styles(&self, styles: CharacterStyles) -> CharacterStyles {
        self.agent_theme
            .as_ref()
            .map_or(styles, |mapping| mapping.apply(styles))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(terminal_characters: Vec<TerminalCharacter>, x: usize, y: usize) -> Self {
        CharacterChunk {
            terminal_characters,
            x,
            y,
            ..Default::default()
        }
    }
    pub(crate) fn offset(&mut self, x: usize, y: usize) {
        self.x += x;
        self.y += y;
        if let Some(shift) = self.row_shift.as_mut() {
            shift.x += x;
            shift.top += y;
        }
        for highlight in &mut self.selection_and_colors {
            highlight.selection = highlight.selection.offset(x, y);
        }
    }
    /// Undo [`Self::offset`] for the chunk position and its row shift.
    pub(crate) fn unoffset(&mut self, x: usize, y: usize) {
        self.x -= x;
        self.y -= y;
        if let Some(shift) = self.row_shift.as_mut() {
            shift.x -= x;
            shift.top -= y;
        }
    }
    /// Move the chunk left and up after a crop to a panned view. Its highlights shrink to this
    /// row's columns first: a selection can end left of the view on another row, where the
    /// moved position would not exist.
    fn pan_back(&mut self, x: usize, y: usize) {
        let row = self.y;
        let end = self.x + self.width();
        self.x -= x;
        self.y -= y;
        self.selection_and_colors.retain_mut(|highlight| {
            let Some(columns) = highlight.selection.columns_in_row(row, end) else {
                return false;
            };
            for (position, column) in [
                (&mut highlight.selection.start, columns.start),
                (&mut highlight.selection.end, columns.end),
            ] {
                position.change_line((row - y) as isize);
                position.change_column(column.saturating_sub(x));
            }
            columns.end > x
        });
    }
    pub fn add_selection_and_colors(
        &mut self,
        highlight: HighlightSelection,
        offset_x: usize,
        offset_y: usize,
    ) {
        self.selection_and_colors.push(HighlightSelection {
            selection: highlight.selection.offset(offset_x, offset_y),
            ..highlight
        });
    }
    pub fn selection_and_colors(&self) -> &[HighlightSelection] {
        &self.selection_and_colors
    }
    pub fn add_changed_colors(&mut self, changed_colors: Option<[Option<AnsiCode>; 256]>) {
        self.changed_colors = changed_colors;
    }
    pub fn add_pane_defaults(&mut self, fg: Option<AnsiCode>, bg: Option<AnsiCode>) {
        self.pane_default_fg = fg;
        self.pane_default_bg = bg;
    }
    /// Paint pane content that no grid holds as a grid with this session theme would.
    pub fn add_terminal_theme(&mut self, theme: Option<yinz_types::style::TerminalTheme>) {
        self.theme_background = theme.is_some();
        self.add_pane_defaults(
            theme.map(|theme| AnsiCode::RgbCode(theme.foreground)),
            theme.map(|theme| AnsiCode::RgbCode(theme.background)),
        );
    }
    pub fn changed_colors(&self) -> Option<[Option<AnsiCode>; 256]> {
        self.changed_colors
    }
    pub fn width(&self) -> usize {
        let mut width = 0;
        for t_character in &self.terminal_characters {
            width += t_character.width()
        }
        width
    }
    pub(crate) fn prefix_by_width(&self, mut remaining_width: usize) -> (usize, usize) {
        let end = self
            .terminal_characters
            .iter()
            .take_while(|character| {
                if character.width() <= remaining_width {
                    remaining_width -= character.width();
                    true
                } else {
                    false
                }
            })
            .count();
        (end, remaining_width)
    }
    pub fn drain_by_width(&mut self, x: usize) -> impl Iterator<Item = TerminalCharacter> + use<> {
        let (end, remaining_width) = self.prefix_by_width(x);
        // Move the suffix once, rather than once per drained character.
        let mut drained_part: Vec<_> = self.terminal_characters.drain(..end).collect();
        if remaining_width > 0
            && let Some(character) = self.terminal_characters.first()
        {
            let retained_width = character.width() - remaining_width;
            self.terminal_characters.splice(
                ..1,
                std::iter::repeat_n(EMPTY_TERMINAL_CHARACTER, retained_width),
            );
            drained_part.extend(std::iter::repeat_n(
                EMPTY_TERMINAL_CHARACTER,
                remaining_width,
            ));
        }
        drained_part.into_iter()
    }
    /// Keep one cell past the requested edge so clipping can see a complete boundary.
    pub(crate) fn clone_projection_prefix(
        &self,
        width: usize,
        remaining: &mut usize,
        text: &mut String,
    ) -> Option<Self> {
        let mut cost = std::mem::size_of::<Self>();
        let mut end = 0;
        let mut count = 0;
        for cell in &self.terminal_characters {
            text.clear();
            cell.push_attached_to(text);
            cost = cost.checked_add(
                cell.width().max(1) * std::mem::size_of::<TerminalCharacter>() + text.len(),
            )?;
            end += cell.width();
            count += 1;
            if end > width {
                break;
            }
        }
        *remaining = remaining.checked_sub(cost)?;
        Some(Self {
            x: self.x,
            y: self.y,
            changed_colors: self.changed_colors,
            pane_default_fg: self.pane_default_fg,
            pane_default_bg: self.pane_default_bg,
            theme_background: self.theme_background,
            agent_theme: self.agent_theme.clone(),
            links: self.links.clone(),
            terminal_characters: self.terminal_characters[..count].to_vec(),
            ..Default::default()
        })
    }

    pub fn retain_by_width(&mut self, x: usize) {
        let (end, remaining_width) = self.prefix_by_width(x);
        if end < self.terminal_characters.len() {
            self.terminal_characters.truncate(end);
            // If the edge splits a wide character, erase its visible columns.
            self.terminal_characters.extend(std::iter::repeat_n(
                EMPTY_TERMINAL_CHARACTER,
                remaining_width,
            ));
        }
    }
    pub fn cut_middle_out(
        &mut self,
        middle_start: usize,
        middle_end: usize,
    ) -> Result<(Vec<TerminalCharacter>, Vec<TerminalCharacter>)> {
        let err_context = || "failed to cut middle out of character chunk".to_string();

        let (
            absolute_middle_start_index,
            absolute_middle_end_index,
            pad_left_end_by,
            pad_right_start_by,
        ) = adjust_middle_segment_for_wide_chars(
            middle_start,
            middle_end,
            &self.terminal_characters,
        )
        .with_context(err_context)?;
        let mut terminal_characters: Vec<TerminalCharacter> =
            std::mem::take(&mut self.terminal_characters);
        let mut characters_on_the_right: Vec<TerminalCharacter> = terminal_characters
            .drain(absolute_middle_end_index..)
            .collect();
        let mut characters_on_the_left: Vec<TerminalCharacter> = terminal_characters
            .drain(..absolute_middle_start_index)
            .collect();
        characters_on_the_left.extend(std::iter::repeat_n(
            EMPTY_TERMINAL_CHARACTER,
            pad_left_end_by,
        ));
        if pad_right_start_by > 0 {
            for _ in 0..pad_right_start_by {
                characters_on_the_right.insert(0, EMPTY_TERMINAL_CHARACTER);
            }
        }
        Ok((characters_on_the_left, characters_on_the_right))
    }
}

/// The set of viewport line indices that need re-rendering.
///
/// This is marked once per printed character, so it sits directly on the pty ingest path. The
/// indices are dense and small (`0..viewport_height`), which makes a bitset a much better fit than
/// a `HashSet` - hashing a `usize` with SipHash cost more than the render it was tracking.
/// Iteration is ascending by construction, so callers that need ordered lines no longer sort.
#[derive(Clone, Debug, Default)]
pub struct ChangedLines {
    words: Vec<u64>,
}

impl ChangedLines {
    #[inline]
    pub fn insert(&mut self, line_index: usize) {
        let word = line_index / 64;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1 << (line_index % 64);
    }
    #[inline]
    pub fn contains(&self, line_index: usize) -> bool {
        self.words
            .get(line_index / 64)
            .is_some_and(|word| word & (1 << (line_index % 64)) != 0)
    }
    pub fn clear(&mut self) {
        // keep the allocation - the same pane dirties lines again next frame
        self.words.clear();
    }
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|word| *word == 0)
    }
    pub fn union_with(&mut self, other: &ChangedLines) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (word, other) in self.words.iter_mut().zip(&other.words) {
            *word |= other;
        }
    }
    /// Ascending line indices.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words
            .iter()
            .enumerate()
            .flat_map(|(word_index, word)| {
                let mut remaining = *word;
                std::iter::from_fn(move || {
                    if remaining == 0 {
                        return None;
                    }
                    let bit = remaining.trailing_zeros() as usize;
                    remaining &= remaining - 1;
                    Some(word_index * 64 + bit)
                })
            })
    }
}

#[derive(Clone, Debug)]
pub struct OutputBuffer {
    pub changed_lines: ChangedLines, // line index
    pub should_update_all_lines: bool,
    /// What the last render read, kept so watchers can be sent the same lines.
    last_read: ChangedLines,
    last_read_all: bool,
    styled_underlines: bool,
    /// Full-height scrolls since the last render. While nonzero, `changed_lines` holds indices
    /// offset by it: index `i` names the row now at `i - shifted_up`, so rows that changed
    /// before a scroll keep following their content (and drop off once it scrolls out).
    shifted_up: usize,
}

/// Row metadata retained across a targeted pass so watchers can replay the followed client.
pub struct RenderedLines {
    lines: ChangedLines,
    all: bool,
}

impl Default for OutputBuffer {
    fn default() -> Self {
        OutputBuffer {
            changed_lines: ChangedLines::default(),
            should_update_all_lines: true, // first time we should do a full render
            last_read: ChangedLines::default(),
            last_read_all: false,
            styled_underlines: true,
            shifted_up: 0,
        }
    }
}

/// Mark every row of a wrapped logical line fresh when any of its rows is.
fn spread_to_wrapped_lines(fresh: &mut [bool], viewport: &[Row]) {
    let continues = |line: usize| viewport.get(line).is_some_and(|row| !row.starts_line());
    let mut line = 0;
    while line < fresh.len() {
        let mut end = line + 1;
        while end < fresh.len() && continues(end) {
            end += 1;
        }
        if fresh[line..end].iter().any(|slot| *slot) {
            fresh[line..end].iter_mut().for_each(|slot| *slot = true);
        }
        line = end;
    }
}

impl OutputBuffer {
    pub fn take_rendered_lines(&mut self) -> RenderedLines {
        RenderedLines {
            lines: std::mem::take(&mut self.last_read),
            all: self.last_read_all,
        }
    }

    pub fn restore_rendered_lines(&mut self, rendered: RenderedLines) {
        self.last_read = rendered.lines;
        self.last_read_all = rendered.all;
    }

    pub fn update_line(&mut self, line_index: usize) {
        if !self.should_update_all_lines {
            self.changed_lines.insert(line_index + self.shifted_up);
        }
    }
    pub fn update_lines(&mut self, start: usize, end: usize) {
        if !self.should_update_all_lines {
            for idx in start..=end {
                self.changed_lines.insert(idx + self.shifted_up);
            }
        }
    }
    /// Record that the whole `viewport_height`-row viewport scrolled up by one line. The new
    /// bottom row is changed; every other row holds what the row below it held. Falls back to
    /// [`Self::update_all_lines`] once nothing would be left to move.
    pub fn note_scroll_up(&mut self, viewport_height: usize) {
        if self.should_update_all_lines {
            return;
        }
        if self.shifted_up + 1 >= viewport_height {
            self.update_all_lines();
            return;
        }
        self.shifted_up += 1;
        self.changed_lines
            .insert(viewport_height - 1 + self.shifted_up);
    }
    /// Whether the next render emits every viewport row.
    pub fn renders_all_lines(&self) -> bool {
        self.should_update_all_lines || self.shifted_up > 0
    }
    /// Full-height scrolls since the last render.
    pub fn shifted_up(&self) -> usize {
        self.shifted_up
    }
    /// Which of the viewport's current rows the application changed since the last render. Rows
    /// that only moved with a full-height scroll are not among them.
    pub(crate) fn changed_rows(&self, viewport_height: usize) -> Vec<bool> {
        if self.should_update_all_lines {
            vec![true; viewport_height]
        } else {
            self.changed_since_shift(viewport_height)
        }
    }
    /// The current rows changed since the shift, ignoring rows whose change scrolled out.
    fn changed_since_shift(&self, viewport_height: usize) -> Vec<bool> {
        let mut changed = vec![false; viewport_height];
        for line in self.changed_lines.iter() {
            if let Some(slot) = line
                .checked_sub(self.shifted_up)
                .and_then(|line| changed.get_mut(line))
            {
                *slot = true;
            }
        }
        changed
    }
    pub fn update_all_lines(&mut self) {
        self.clear();
        self.should_update_all_lines = true;
    }
    pub fn clear(&mut self) {
        self.changed_lines.clear();
        self.should_update_all_lines = false;
        self.shifted_up = 0;
    }
    /// Clear the changed lines once a render has read them, remembering them for
    /// [`Self::replay_last_read`]. Swapping keeps both allocations. A shifted render is
    /// remembered as all lines: a replay goes to recipients that never saw the shift.
    pub fn consume(&mut self) {
        std::mem::swap(&mut self.changed_lines, &mut self.last_read);
        self.last_read_all = self.renders_all_lines();
        self.clear();
    }
    /// Mark the lines the last render read as changed again, so a second render
    /// before any new output sends exactly what the first one did.
    pub fn replay_last_read(&mut self) {
        if self.last_read_all {
            self.update_all_lines();
        } else if !self.should_update_all_lines {
            self.changed_lines.union_with(&self.last_read);
        }
    }
    pub fn serialize(
        &self,
        viewport: &[Row],
        osc8_hyperlinks: bool,
        max_size: Option<Size>,
    ) -> Result<String> {
        let mut chunks = Vec::new();
        for (line_index, line) in viewport.iter().enumerate() {
            let terminal_characters =
                self.extract_line_from_viewport(line_index, viewport, line.width());

            let x = 0;
            let y = line_index;
            chunks.push((
                CharacterChunk::new(terminal_characters, x, y),
                line.starts_line(),
                None,
            ));
        }
        serialize_chunks_with_newlines(
            chunks,
            None,
            self.styled_underlines,
            osc8_hyperlinks,
            max_size,
            None,
        )
    }
    pub fn serialize_handoff(
        &self,
        rows: &[Row],
        width: usize,
        osc8_hyperlinks: bool,
        handoff: &mut yinz_types::agent::theme::AgentThemeHandoff,
        live: &[Rc<crate::agent_theme::SourcePalette>],
    ) -> Result<String> {
        let mut chunks = Vec::new();
        for (y, row) in rows.iter().enumerate() {
            // Include implicit background cells: these also have palette ownership.
            let characters = self.extract_characters_from_row(row, row.width().max(width));
            let parts = row.split_palette_chunks(CharacterChunk::new(characters, 0, y));
            for (index, part) in parts.into_iter().enumerate() {
                chunks.push((part, index == 0 && row.starts_line(), Some(row.width())));
            }
        }
        serialize_chunks_with_newlines(
            chunks,
            None,
            self.styled_underlines,
            osc8_hyperlinks,
            None,
            Some(HandoffWriter {
                metadata: handoff,
                live,
            }),
        )
    }
    /// The rows to render. After a full-height scroll every row is returned; with `fresh_rows`
    /// (rows that must be resent whatever changed, such as a hover row) each also carries the
    /// [`RowShift`] that lets native viewers move the unchanged ones. Without `fresh_rows` the
    /// grid has state the shift cannot carry, and the rows are plain.
    pub fn changed_chunks_in_viewport(
        &self,
        viewport: &[Row],
        viewport_width: usize,
        viewport_height: usize,
        x_offset: usize,
        y_offset: usize,
        fresh_rows: Option<&[usize]>,
    ) -> Vec<CharacterChunk> {
        if self.shifted_up > 0 && !self.should_update_all_lines {
            let fresh = fresh_rows.map(|also_fresh| {
                let mut fresh = self.changed_since_shift(viewport_height);
                for line in also_fresh {
                    // The row's old content moved up too; resend where it landed.
                    for line in [Some(*line), line.checked_sub(self.shifted_up)] {
                        if let Some(slot) = line.and_then(|line| fresh.get_mut(line)) {
                            *slot = true;
                        }
                    }
                }
                spread_to_wrapped_lines(&mut fresh, viewport);
                fresh
            });
            return (0..viewport_height)
                .map(|line_index| {
                    let terminal_characters =
                        self.extract_line_from_viewport(line_index, viewport, viewport_width);
                    let mut chunk =
                        CharacterChunk::new(terminal_characters, x_offset, line_index + y_offset);
                    if let Some(fresh) = &fresh {
                        chunk.row_shift = Some(RowShift {
                            x: x_offset,
                            top: y_offset,
                            width: viewport_width,
                            height: viewport_height,
                            lines: self.shifted_up,
                            moved: !fresh[line_index],
                        });
                    }
                    chunk
                })
                .collect();
        }
        let chunk = |line_index| {
            let characters = self.extract_line_from_viewport(line_index, viewport, viewport_width);
            CharacterChunk::new(characters, x_offset, line_index + y_offset)
        };
        if self.should_update_all_lines {
            (0..viewport_height).map(chunk).collect()
        } else {
            self.visible_changes(viewport_height).map(chunk).collect()
        }
    }

    // A resize can leave marks below the new bottom edge. Text and image damage
    // must agree even when the last visible run crosses that edge.
    fn visible_changes(&self, height: usize) -> impl Iterator<Item = usize> + '_ {
        self.changed_lines
            .iter()
            .take_while(move |&line| line < height)
    }

    pub(crate) fn extract_viewport_row(
        row: Option<&Row>,
        viewport_width: usize,
        lookahead: bool,
    ) -> Vec<TerminalCharacter> {
        let mut pad = EMPTY_TERMINAL_CHARACTER;
        if let Some(row) = row {
            if let Some(bg_color) = row.bg_color {
                pad.styles
                    .update(|styles| styles.background = Some(bg_color));
            }
            row.viewport_cells(viewport_width, &pad, lookahead)
                .cloned()
                .collect()
        } else {
            vec![pad; viewport_width]
        }
    }
    fn extract_characters_from_row(
        &self,
        row: &Row,
        viewport_width: usize,
    ) -> Vec<TerminalCharacter> {
        let mut terminal_characters: Vec<TerminalCharacter> = row.columns.iter().cloned().collect();
        // pad row
        let row_width = row.width();
        if row_width < viewport_width {
            let mut pad_character = EMPTY_TERMINAL_CHARACTER;
            if let Some(bg_color) = row.bg_color {
                pad_character
                    .styles
                    .update(|styles| styles.background = Some(bg_color));
            }
            let mut padding = vec![pad_character; viewport_width - row_width];
            terminal_characters.append(&mut padding);
        } else if row_width > viewport_width {
            // A clipped wide character still occupies cells that must erase the old frame.
            let mut chunk = CharacterChunk::new(terminal_characters, 0, 0);
            chunk.retain_by_width(viewport_width);
            terminal_characters = chunk.terminal_characters;
        }
        terminal_characters
    }
    fn extract_line_from_viewport(
        &self,
        line_index: usize,
        viewport: &[Row],
        viewport_width: usize,
    ) -> Vec<TerminalCharacter> {
        match viewport.get(line_index) {
            Some(row) => self.extract_characters_from_row(row, viewport_width),
            None => vec![EMPTY_TERMINAL_CHARACTER; viewport_width],
        }
    }
    pub fn changed_rects_in_viewport(&self, viewport_height: usize) -> HashMap<usize, usize> {
        // group the changed lines into "changed_rects", which indicate where the line starts (the
        // hashmap key) and how many lines are in there (its value)
        if self.renders_all_lines() && viewport_height > 0 {
            return HashMap::from([(0, viewport_height)]);
        }
        let mut changed_rects = HashMap::new();
        let mut lines = self.visible_changes(viewport_height).peekable();
        while let Some(start) = lines.next() {
            let mut end = start + 1;
            while lines.next_if_eq(&end).is_some() {
                end += 1;
            }
            changed_rects.insert(start, end - start);
        }
        changed_rects
    }
}

/// Keep only what lies inside `bounds`, for a pane whose grid is larger than its visible
/// rectangle. A glyph cut by the left or right edge leaves blanks with its background. `cell`
/// is the size viewers draw images with; without it none can be placed.
pub fn crop_to_rect(
    text: &mut Vec<CharacterChunk>,
    sixel: &mut Vec<SixelImageChunk>,
    kitty: &mut Vec<KittyImageChunk>,
    bounds: CellRect,
    cell: Option<SizeInPixels>,
) {
    let right = bounds.x + bounds.cols;
    text.retain_mut(|chunk| {
        if chunk.y < bounds.y || chunk.y >= bounds.y + bounds.rows || chunk.x >= right {
            return false;
        }
        if chunk.x < bounds.x && chunk.x + chunk.width() <= bounds.x {
            return false;
        }
        // The rows that scroll in come from below the edge, where a viewer has nothing to move.
        chunk.row_shift = None;
        if chunk.x + chunk.width() > right {
            chunk.crop_columns(right);
        }
        if chunk.x < bounds.x {
            chunk.crop_columns_before(bounds.x);
        }
        true
    });
    *sixel = std::mem::take(sixel)
        .into_iter()
        .filter_map(|chunk| native::clip_sixel(chunk, bounds, cell?))
        .collect();
    *kitty = std::mem::take(kitty)
        .into_iter()
        .filter_map(|chunk| native::clip_kitty(chunk, bounds, cell?))
        .collect();
}

/// Show `bounds` the part of a larger grid that starts `offset` cells into it. The grid was
/// rendered with its first cell at the top left of `bounds`.
pub fn pan_to_rect(
    text: &mut Vec<CharacterChunk>,
    sixel: &mut Vec<SixelImageChunk>,
    kitty: &mut Vec<KittyImageChunk>,
    bounds: CellRect,
    (dx, dy): (usize, usize),
    cell: Option<SizeInPixels>,
) {
    let shown = CellRect {
        x: bounds.x + dx,
        y: bounds.y + dy,
        ..bounds
    };
    crop_to_rect(text, sixel, kitty, shown, cell);
    if (dx, dy) == (0, 0) {
        return;
    }
    for chunk in text {
        chunk.pan_back(dx, dy);
    }
    for chunk in sixel {
        chunk.cell_x -= dx;
        chunk.cell_y -= dy;
    }
    for chunk in kitty {
        chunk.cell_x -= dx;
        chunk.cell_y -= dy;
    }
}

/// Fill `bounds` with blanks wherever it extends past a `cols` by `rows` grid drawn at its top
/// left: beside every row that `text` holds and, when `below`, on the rows under the grid.
pub fn pad_to_rect(
    text: &mut Vec<CharacterChunk>,
    bounds: CellRect,
    (cols, rows): (usize, usize),
    below: bool,
) {
    // The blanks take the pane's own default colors from its rows.
    let Some(mut blank) = text.first().cloned() else {
        return;
    };
    blank.row_shift = None;
    blank.selection_and_colors.clear();
    blank.terminal_characters.clear();
    let blank = |x: usize, y: usize, width: usize| CharacterChunk {
        terminal_characters: vec![EMPTY_TERMINAL_CHARACTER; width],
        x,
        y,
        ..blank.clone()
    };
    let mut padding = Vec::new();
    if bounds.cols > cols {
        let mut lines: Vec<_> = text.iter().map(|chunk| chunk.y).collect();
        lines.dedup();
        for y in lines {
            padding.push(blank(bounds.x + cols, y, bounds.cols - cols));
        }
    }
    if below {
        for y in rows..bounds.rows {
            padding.push(blank(bounds.x, bounds.y + y, bounds.cols));
        }
    }
    text.extend(padding);
}

#[cfg(test)]
mod unit;

#[cfg(test)]
#[path = "unit/translucency_tests.rs"]
mod translucency_tests;
