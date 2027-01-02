use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use yinz_types::structured_render::{
    GeometryRecord, TitleRow, WireCell, WireColor, ATTR_BOLD, ATTR_DIM, ATTR_FAST_BLINK,
    ATTR_GROUP_CONTINUE, ATTR_HIDDEN, ATTR_ITALIC, ATTR_REVERSE, ATTR_SLOW_BLINK,
    ATTR_THEME_BACKGROUND, LINK_NONE, UNDERLINE_DOTTED, UNDERLINE_NONE, UNDERLINE_SHIFT,
    UNDERLINE_STRAIGHT,
};

use crate::emulation::color::{self, Contrast, Paints, Srgb};
use crate::emulation::kitty::Image;
use crate::emulation::screen_buffer::{CursorShape, Occupancy, TermSize};
use crate::emulation::selection::Selection;
use crate::emulation::terminal::TerminalState;
use crate::input::composition::{Preedit, PreeditStyle};
use crate::input::links::LinkRun;
use crate::render::atlas::{AtlasEntry, GlyphCache};
use crate::render::cursor_trail::CursorSnapshot;
use crate::render::sprites::is_sprite;
use crate::text::font::{CellMetrics, FaceStyle, FontId, LabelKind, TextSpan};
use yinz_types::input::native_terminal::OpacityMode;

mod bevel;
mod centering;
mod decorations;
mod glyphs;
mod images;
mod labels;
mod margins;
mod runs;
mod units;

use centering::{pane_at, same_background, Centering};
use decorations::{push_cursor, push_decorations, push_hollow_cursor, Underline};
pub(crate) use decorations::{refresh_underlines, UnderlineSpan};
use glyphs::{push_glyphs, spill_room};
use runs::{next_run, push_run, run_key, ShapedRun};
use units::{mark_units, push_unit, UnitCols};

pub(crate) use bevel::has_buttons;
pub use bevel::{centred, margin_places, placed_edges, row_places, ButtonEdges, RowPlace};
pub use images::{image_area, images_of, resident_images};
pub(crate) use margins::cut_out;
use margins::row_span;
pub use margins::{band_rects, keep_below, padding_rects, title_lines, Margins};

const OPAQUE: Srgb = [255, 255, 255];
/// What predicted text takes from the text before it. `ATTR_HIDDEN` keeps concealed text concealed.
const PREDICTED_ATTRS: u16 = ATTR_BOLD
    | ATTR_DIM
    | ATTR_ITALIC
    | ATTR_REVERSE
    | ATTR_HIDDEN
    | ATTR_SLOW_BLINK
    | ATTR_FAST_BLINK
    | ATTR_THEME_BACKGROUND;
const WHOLE_GRID: usize = usize::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub color: Srgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphQuad {
    pub x: i32,
    pub y: i32,
    pub entry: AtlasEntry,
    pub color: Srgb,
}

impl GlyphQuad {
    /// Leaves out what is above or below these pixels.
    fn cut_to(&mut self, rows: &std::ops::Range<i32>) {
        let height = self.entry.height as i32;
        let above = (rows.start - self.y).clamp(0, height);
        let below = (self.y + height - rows.end).clamp(0, height - above);
        self.y += above;
        self.entry.y += above as u32;
        self.entry.height -= (above + below) as u32;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImageKey {
    Sixel(u64),
    Kitty(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageQuad {
    pub key: ImageKey,
    pub revision: u64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub z: i32,
    pub image: Rc<Image>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowScene {
    pub rects: Vec<Rect>,
    pub glyphs: Vec<GlyphQuad>,
    pub color_glyphs: Vec<GlyphQuad>,
}

impl RowScene {
    fn clear(&mut self) {
        self.rects.clear();
        self.glyphs.clear();
        self.color_glyphs.clear();
    }
}

#[derive(Default)]
pub(crate) struct NoticeScroll {
    pub(crate) first: usize,
    /// Last possible first row at the current window size.
    pub(crate) max: usize,
}

pub(crate) enum Notice<'a> {
    Text(&'a str),
    Ssh(&'a str, &'a mut bool),
    Recovery(RecoveryNotice),
    Contact(ContactNotice, Option<&'a str>),
    /// A startup failure, which may use every row the window has.
    Startup(&'a str),
    Picker(&'a mut yinz_cli::session_picker::PickerState),
    Stopped(&'a str, &'a mut NoticeScroll),
    Pending {
        destination: NamedSession<'a>,
        /// The session that gets the input; `None` before its first repaint.
        input_source: Option<NamedSession<'a>>,
    },
}

/// A session as [`Notice::Pending`] names it, with its SSH host if it is known to have one.
#[derive(Clone, Copy)]
pub(crate) struct NamedSession<'a> {
    pub(crate) host: Option<&'a str>,
    pub(crate) session: &'a str,
}

/// What a notice draws for `character` of a name, which must not break its line.
fn notice_char(character: char) -> char {
    match character {
        '\u{2028}' | '\u{2029}' => ' ',
        character if character.is_control() => ' ',
        character => character,
    }
}

fn notice_char_width(character: char) -> u32 {
    character.width().unwrap_or(1).clamp(1, 2) as u32
}

/// Physical rows in the notice grid, including empty lines and hard wraps.
fn notice_rows(text: &str, columns: u32) -> impl Iterator<Item = &str> {
    text.split('\n').flat_map(move |line| {
        let mut remaining = Some(line);
        std::iter::from_fn(move || {
            let line = remaining.take()?;
            let mut width = 0;
            for (index, character) in line.char_indices() {
                width += notice_char_width(character);
                if width > columns {
                    let (row, rest) = line.split_at(index);
                    remaining = Some(rest);
                    return Some(row);
                }
            }
            Some(line)
        })
    })
}

fn push_notice_lines(text: &mut String, label: &str, name: &str, columns: u32, mut rows: u32) {
    if rows == 0 {
        return;
    }
    let mut remaining = columns;
    if !text.is_empty() {
        text.push('\n');
    }
    for character in label.chars().chain(name.chars()).map(notice_char) {
        let width = notice_char_width(character);
        if width > remaining {
            if rows == 1 {
                break;
            }
            rows -= 1;
            remaining = columns;
            text.push('\n');
        }
        text.push(character);
        remaining -= width;
    }
}

/// Add one row that names a session, cut at its end. The host is left out of a row it does not fit
/// in, because it would hide the session behind it.
fn push_session_line(text: &mut String, label: &str, name: NamedSession<'_>, columns: u32) {
    let with_host = name
        .host
        .map(|host| format!("{host} / {}", name.session))
        .filter(|name| {
            let characters = label.chars().chain(name.chars());
            let width = characters.map(notice_char).map(notice_char_width);
            width.sum::<u32>() <= columns
        });
    let name = with_host.as_deref().unwrap_or(name.session);
    push_notice_lines(text, label, name, columns, 1);
}

/// Wrap generated status words as units so a countdown such as `12s` stays intact.
fn progress_lines(progress: &str, columns: u32, rows: usize) -> Option<Vec<String>> {
    let mut lines: Vec<String> = Vec::new();
    let mut remaining = 0;
    for word in progress.split_ascii_whitespace() {
        let width = word.chars().map(notice_char_width).sum::<u32>();
        if width > columns {
            return None;
        }
        if let Some(line) = lines.last_mut()
            && remaining > width
        {
            line.push(' ');
            line.push_str(word);
            remaining -= 1 + width;
        } else {
            if lines.len() == rows {
                return None;
            }
            lines.push(word.to_owned());
            remaining = columns - width;
        }
    }
    Some(lines)
}

const RECOVERY_LABEL: &str = "Stale · reconnecting to ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecoveryNotice {
    pub(crate) destination: String,
    pub(crate) progress: String,
    pub(crate) compact_progress: String,
    pub(crate) cancel_armed: bool,
    pub(crate) retry_available: bool,
    /// Whether this loss dropped input that was typed under a [`ContactNotice`], or that was
    /// drawn as predicted text.
    pub(crate) typing_lost: bool,
}

impl RecoveryNotice {
    /// Keep the available action and input policy visible even if the destination is long.
    pub(crate) fn text(&self, columns: u32, rows: u32) -> String {
        let full_hint = if self.cancel_armed {
            "Press Ctrl+Shift+Q or close this window to stop reconnecting. Input is discarded, not sent later."
        } else {
            "Close this window to stop reconnecting. Input is discarded, not sent later."
        };
        // The hints are ASCII. Use the full hint if it can wrap below the destination and
        // progress. On a compact surface prefer instructions that fit without wrapping.
        let wrapped_rows = |hint: &str| (hint.len() as u32).div_ceil(columns);
        let loss_hint = format!("Any unsent typing was lost. {full_hint}");
        let full_hint = if self.typing_lost
            && columns >= 32
            && self.full_context_fits(columns, rows.saturating_sub(wrapped_rows(&loss_hint)))
        {
            loss_hint.as_str()
        } else {
            full_hint
        };
        let full_rows = wrapped_rows(full_hint);
        let (hint, hint_rows) = if columns >= 32 && full_rows + 2 <= rows {
            (full_hint, full_rows)
        } else {
            let armed_hints = [
                "Ctrl+Shift+Q or close | Input discarded",
                "Ctrl+Shift+Q / close\nInput discarded",
                "Ctrl+Shift+Q\nClose to stop\nInput discarded",
                "Ctrl+Shift+Q\nClose\nKeys lost",
            ];
            let mut hints = armed_hints
                .into_iter()
                .filter(|_| self.cancel_armed)
                .chain([
                    "Close to stop | Input discarded",
                    "Close to stop\nInput discarded",
                    "Close | input lost",
                    "Close\nKeys lost",
                    "Close",
                ]);
            let hint = hints
                .find(|hint| {
                    hint.lines().count() <= rows as usize
                        && hint.lines().all(|line| line.len() <= columns as usize)
                })
                .unwrap_or("×");
            (hint, hint.lines().count() as u32)
        };
        let retry = if columns >= 20 {
            "Ctrl+Shift+R to retry"
        } else {
            "Ctrl+Shift+R"
        };
        let retry = Some(retry).filter(|hint| {
            self.retry_available && hint.len() <= columns as usize && rows >= hint_rows + 3
        });
        let context_rows = rows - hint_rows - u32::from(retry.is_some());
        let label = if columns >= 32 {
            RECOVERY_LABEL
        } else {
            "Stale "
        };
        let mut destination = String::new();
        push_notice_lines(
            &mut destination,
            label,
            &self.destination,
            columns,
            context_rows,
        );
        let context_rows = context_rows as usize;
        // Prefer the full status when it leaves room for the whole destination. With
        // fewer rows, keep a complete compact countdown and at least one destination row.
        let progress = progress_lines(
            &self.progress,
            columns,
            context_rows - destination.lines().count(),
        )
        .or_else(|| {
            progress_lines(
                &self.compact_progress,
                columns,
                context_rows.saturating_sub(1),
            )
        })
        .unwrap_or_default();
        destination
            .lines()
            .take(context_rows - progress.len())
            .chain(progress.iter().map(String::as_str))
            .chain(retry)
            .chain([hint])
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the whole destination, the full progress and any retry row fit in `rows` of at
    /// least 32 columns.
    fn full_context_fits(&self, columns: u32, rows: u32) -> bool {
        let mut destination = String::new();
        push_notice_lines(
            &mut destination,
            RECOVERY_LABEL,
            &self.destination,
            columns,
            // One more than fits, so that a cut destination counts as too long.
            rows + 1,
        );
        let used = destination.lines().count() + usize::from(self.retry_available);
        (rows as usize)
            .checked_sub(used)
            .is_some_and(|left| progress_lines(&self.progress, columns, left).is_some())
    }
}

/// Shown over the last screen while an attached tunnel hears nothing from its relay. Input still
/// goes to the tunnel, so this has no key of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContactNotice {
    pub(crate) host: String,
    /// No elapsed time while checking whether the relay survived a sleep.
    pub(crate) seconds: Option<u64>,
    /// Whether a switch is opening beside the silent session. If the window adopts it first, the
    /// input typed meanwhile is lost, so the notice does not promise to send it.
    pub(crate) switching: bool,
}

impl ContactNotice {
    /// The most rows it covers, because the screen under it stays in use.
    const ROWS: u32 = 4;

    /// The first wording that fits. The hint is shortened before the host is left out, and the
    /// time stays longest.
    pub(crate) fn text(&self, columns: u32, rows: u32) -> String {
        let rows = rows.min(Self::ROWS) as usize;
        let fits = |(status, hint): (&str, &str)| {
            let mut lines = progress_lines(status, columns, rows)?;
            lines.extend(progress_lines(hint, columns, rows - lines.len())?);
            Some(lines.join("\n").replace('\u{a0}', " "))
        };
        let Some(seconds) = self.seconds else {
            return [
                ("Checking connection…", "Typing may be lost."),
                ("Checking…", "Typing may be lost."),
                ("Typing may be lost", ""),
                ("Wait to type", ""),
                ("Wait", ""),
            ]
            .into_iter()
            .find_map(fits)
            .unwrap_or_else(|| "…".into());
        };
        let host: String = self
            .host
            .chars()
            .filter(|character| {
                !character.is_control() && !matches!(character, '\u{2028}' | '\u{2029}')
            })
            .collect();
        // `progress_lines` wraps at ASCII spaces only, so this keeps the number and its unit on
        // one row.
        let full = format!("No contact with {host} for {seconds}\u{a0}s");
        let short = format!("No contact for {seconds}\u{a0}s");
        let (hint, short_hint) = if self.switching {
            (
                "Typing may be lost: a switch is opening.",
                "Typing may be lost",
            )
        } else {
            (
                "Typing will be sent when the link returns.",
                "Typing is sent later",
            )
        };
        [
            (full.as_str(), hint),
            (&full, short_hint),
            (&short, short_hint),
            (&short, ""),
            (&format!("{seconds}s"), ""),
        ]
        .into_iter()
        .find_map(fits)
        .unwrap_or_else(|| "…".into())
    }
}

pub(crate) fn notice_scene(
    notice: Notice<'_>,
    cache: &mut GlyphCache,
    target: (u32, u32),
    origin: (i32, i32),
    margins: Margins,
) -> RowScene {
    let metrics = cache.metrics();
    let inset = metrics.stroke.max(2);
    // The notice is drawn at the grid origin and must stop before the far
    // padding, so it fits whatever balancing or asymmetric padding leaves.
    let available = |pixels: u32, origin: i32, far: u32| {
        pixels.saturating_sub(
            (origin.max(0) as u32)
                .saturating_add(far)
                .saturating_add(2 * inset),
        )
    };
    let columns = (available(target.0, origin.0, margins.right) / metrics.width.max(1)).min(100);
    let row_limit = if matches!(
        notice,
        Notice::Ssh(..) | Notice::Startup(_) | Notice::Stopped(..) | Notice::Picker(_)
    ) {
        u32::MAX
    } else {
        12
    };
    let rows =
        (available(target.1, origin.1, margins.bottom) / metrics.height.max(1)).min(row_limit);
    let mut scene = RowScene::default();
    if columns < 2 || rows == 0 {
        return scene;
    }
    let mut first_row = 0;
    let text = match notice {
        Notice::Ssh(host, fits) => {
            // The embedded fonts can map distinct letters to the same missing glyph.
            // Valid hosts contain no backslash, so the escapes are unambiguous.
            let host = host.escape_default();
            let prompt = format!("List sessions over SSH and allow switching to them?\n{host}\nCtrl+Shift+Enter allows  •  Esc refuses");
            *fits = notice_rows(&prompt, columns).count() <= rows as usize;
            if *fits {
                Cow::Owned(prompt)
            } else {
                Cow::Borrowed("Esc refuses SSH. Enlarge window to review host.")
            }
        },
        Notice::Text(text) | Notice::Startup(text) => Cow::Borrowed(text),
        Notice::Picker(state) => {
            state.set_page_size((rows as usize).saturating_sub(2));
            Cow::Owned(yinz_types::text::sanitize(
                &state.render(columns as usize, rows as usize).join("\n"),
            ))
        },
        Notice::Stopped(text, scroll) => {
            scroll.max = notice_rows(text, columns)
                .count()
                .saturating_sub(rows as usize);
            scroll.first = scroll.first.min(scroll.max);
            first_row = scroll.first;
            Cow::Borrowed(text)
        },
        Notice::Recovery(recovery) => Cow::Owned(recovery.text(columns, rows)),
        Notice::Contact(contact, bookmark) => {
            let mut text = contact.text(columns, rows);
            if let Some(result) = bookmark {
                let spare = rows.min(ContactNotice::ROWS) - text.lines().count() as u32;
                push_notice_lines(&mut text, "", result, columns, spare);
            }
            Cow::Owned(text)
        },
        Notice::Pending {
            destination,
            input_source,
        } => {
            let hint = match columns {
                2 => "⎋",
                3..=10 => "Esc",
                _ => "Esc cancels",
            };
            let mut text = hint.to_owned();
            push_session_line(&mut text, "Opening: ", destination, columns);
            let input = input_source.unwrap_or(NamedSession {
                host: None,
                session: "waiting for first repaint",
            });
            push_session_line(&mut text, "Input: ", input, columns);
            Cow::Owned(text)
        },
    };
    let background = [35, 29, 23];
    let foreground = [255, 232, 200];
    let mut used_rows = 0;
    let mut used_columns = 0;
    for line in notice_rows(&text, columns)
        .skip(first_row)
        .take(rows as usize)
    {
        let row = used_rows;
        used_rows += 1;
        let mut column = 0;
        for character in line.chars() {
            let width = notice_char_width(character);
            push_overlay_glyph(
                &mut scene,
                cache,
                character,
                width,
                (
                    (inset + column * metrics.width) as i32,
                    (inset + row * metrics.height) as i32,
                ),
                foreground,
            );
            column += width;
        }
        used_columns = used_columns.max(column);
    }
    scene.rects.insert(
        0,
        Rect {
            x: 0,
            y: 0,
            width: used_columns * metrics.width + 2 * inset,
            height: used_rows * metrics.height + 2 * inset,
            color: background,
        },
    );
    scene
}

pub(crate) fn push_overlay_glyph(
    scene: &mut RowScene,
    cache: &mut GlyphCache,
    character: char,
    width: u32,
    origin: (i32, i32),
    foreground: Srgb,
) {
    let paint = CellPaint {
        foreground,
        background: [0; 3],
        tint: OPAQUE,
        style: FaceStyle::Regular,
        draw_glyph: true,
        hidden: false,
    };
    let cell = RowCell {
        cell: WireCell {
            ch: character as u32,
            width: width as u8,
            ..WireCell::BLANK
        },
        occupancy: if width == 2 {
            Occupancy::WideHead
        } else {
            Occupancy::Single
        },
        paint,
        ink: foreground,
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
        unit_end: 0,
        down: 0,
        moved: None,
    };
    push_glyphs(scene, cache, &[cell], 0, origin, cache.metrics(), 0);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CellPaint {
    foreground: Srgb,
    background: Srgb,
    tint: Srgb,
    style: FaceStyle,
    draw_glyph: bool,
    hidden: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RunKey {
    style: FaceStyle,
    region: usize,
    font: FontId,
    down: i32,
}

struct Run {
    start: usize,
    end: usize,
    text: String,
    font: FontId,
}

impl Run {
    fn refilled(&mut self, cells: &[RowCell], start: usize, end: usize, key: RunKey) {
        self.start = start;
        self.end = end;
        self.text.clear();
        self.text.extend(
            cells[start..=end]
                .iter()
                .map(|entry| entry.cell.character()),
        );
        self.font = key.font;
    }
}

struct RowCell {
    cell: WireCell,
    occupancy: Occupancy,
    paint: CellPaint,
    /// The color of the cell's text without a block cursor or a selection.
    ink: Srgb,
    /// Whether a block cursor or a selection colors the cell.
    highlighted: bool,
    explicit_background: bool,
    /// Whether the background shows even in the window's own color. A tab bar has other colors
    /// under its cells.
    distinct: bool,
    on_cursor: bool,
    inverted_by_cursor: bool,
    composing: bool,
    held: bool,
    cluster: bool,
    continuation: bool,
    complex: bool,
    unit_end: usize,
    /// How far below its row the cell shows its text, or above it if negative.
    down: i32,
    /// The color that moves with the text, such as a client's marker or a selection. The cell
    /// itself then has the color of the button's face, or its own without a selection if it is not
    /// part of a button.
    moved: Option<Srgb>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRect {
    pub x: usize,
    pub y: usize,
    pub cols: usize,
    pub rows: usize,
}

impl CellRect {
    pub fn content_of(pane: &yinz_types::structured_render::PaneRect) -> Self {
        Self {
            x: pane.content_x() as usize,
            y: pane.content_y() as usize,
            cols: pane.content_cols() as usize,
            rows: pane.content_rows() as usize,
        }
    }

    pub fn outer_of(pane: &yinz_types::structured_render::PaneRect) -> Self {
        Self {
            x: pane.x as usize,
            y: pane.y as usize,
            cols: pane.cols as usize,
            rows: pane.rows as usize,
        }
    }

    pub fn contains(&self, row: usize, col: usize) -> bool {
        row >= self.y && row < self.y + self.rows && col >= self.x && col < self.x + self.cols
    }

    pub fn overlaps(&self, other: &CellRect) -> bool {
        self.x < other.x + other.cols
            && other.x < self.x + self.cols
            && self.y < other.y + other.rows
            && other.y < self.y + self.rows
    }

    pub fn pixels(&self, metrics: CellMetrics) -> PixelRect {
        PixelRect {
            left: (self.x as u32 * metrics.width) as i32,
            top: (self.y as u32 * metrics.height) as i32,
            right: ((self.x + self.cols) as u32 * metrics.width) as i32,
            bottom: ((self.y + self.rows) as u32 * metrics.height) as i32,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PixelRect {
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn intersection(&self, other: &PixelRect) -> Option<PixelRect> {
        let clipped = PixelRect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        (!clipped.is_empty()).then_some(clipped)
    }

    pub fn subtract(&self, cut: &PixelRect, out: &mut Vec<PixelRect>) {
        let Some(overlap) = self.intersection(cut) else {
            out.push(*self);
            return;
        };
        let pieces = [
            PixelRect {
                bottom: overlap.top,
                ..*self
            },
            PixelRect {
                top: overlap.bottom,
                ..*self
            },
            PixelRect {
                top: overlap.top,
                bottom: overlap.bottom,
                right: overlap.left,
                ..*self
            },
            PixelRect {
                top: overlap.top,
                bottom: overlap.bottom,
                left: overlap.right,
                ..*self
            },
        ];
        out.extend(pieces.into_iter().filter(|piece| !piece.is_empty()));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldOut {
    pub content: CellRect,
    pub covers: Vec<CellRect>,
}

impl HeldOut {
    pub fn of(geometry: &GeometryRecord, index: usize) -> Option<Self> {
        let pane = geometry.panes.get(index)?;
        Some(Self::over(
            CellRect::content_of(pane),
            &geometry.panes[index + 1..],
        ))
    }

    /// The pane's content below its first `header` rows, which stay in the frame.
    pub fn below_header(geometry: &GeometryRecord, index: usize, header: u8) -> Option<Self> {
        let content = geometry.panes.get(index)?.below_header(header)?;
        Some(Self::over(
            CellRect::content_of(&content),
            &geometry.panes[index + 1..],
        ))
    }

    /// A pane title in the frame, under everything painted after its pane.
    pub fn title(geometry: &GeometryRecord, title: &TitleRow) -> Option<Self> {
        let above = geometry.panes.get(usize::from(title.pane) + 1..)?;
        let place = CellRect {
            x: title.x.into(),
            y: title.y.into(),
            cols: title.cols.into(),
            rows: 1,
        };
        Some(Self::over(place, above))
    }

    fn over(content: CellRect, above: &[yinz_types::structured_render::PaneRect]) -> Self {
        let covers = above
            .iter()
            .map(CellRect::outer_of)
            .filter(|cover| cover.overlaps(&content))
            .collect();
        Self { content, covers }
    }

    pub fn holds(&self, row: usize, col: usize) -> bool {
        self.content.contains(row, col) && !self.covers.iter().any(|cover| cover.contains(row, col))
    }

    pub fn regions(&self, metrics: CellMetrics) -> Vec<PixelRect> {
        let mut regions = vec![self.content.pixels(metrics)];
        let mut next = Vec::new();
        for cover in &self.covers {
            let cut = cover.pixels(metrics);
            next.clear();
            for region in &regions {
                region.subtract(&cut, &mut next);
            }
            std::mem::swap(&mut regions, &mut next);
        }
        regions
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transparency {
    pub opacity: f32,
    pub mode: OpacityMode,
}

impl Default for Transparency {
    fn default() -> Self {
        Self::OPAQUE
    }
}

impl Transparency {
    pub const OPAQUE: Self = Self {
        opacity: 1.0,
        mode: OpacityMode::Background,
    };

    pub fn see_through_background(&self) -> bool {
        self.mode == OpacityMode::Background && self.opacity < 1.0
    }

    pub fn clear_alpha(&self) -> f32 {
        if self.see_through_background() {
            self.opacity
        } else {
            1.0
        }
    }

    pub fn fade(&self) -> Option<f32> {
        (self.mode == OpacityMode::Everything && self.opacity < 1.0).then_some(self.opacity)
    }
}

pub struct PreeditOverlay {
    row: usize,
    start: usize,
    cells: Vec<(WireCell, Occupancy, Option<Arc<str>>)>,
    cursor: Option<usize>,
}

impl PreeditOverlay {
    fn of(state: &TerminalState, preedit: &Preedit, row: usize, col: usize) -> Option<Self> {
        let size = state.size();
        if row >= size.rows || col >= size.cols {
            return None;
        }
        let start = col.checked_sub(preedit.cover())?;
        // The cell to look like, and the attributes of text and of a blank that covers a cell.
        let (base, attrs, blank_attrs) = match preedit.style() {
            PreeditStyle::Composition => {
                let underline = UNDERLINE_STRAIGHT << UNDERLINE_SHIFT;
                (state.screen().cell(row, col), underline, 0)
            },
            PreeditStyle::Predicted { underline } => {
                let before = state.screen().cell(row, col.saturating_sub(1));
                let attrs = before.attrs & PREDICTED_ATTRS;
                let underline = if underline {
                    UNDERLINE_DOTTED
                } else {
                    UNDERLINE_NONE
                };
                (before, attrs | underline << UNDERLINE_SHIFT, attrs)
            },
        };
        let mut cells: Vec<(WireCell, Occupancy, Option<Arc<str>>)> = Vec::new();
        for column in preedit.columns() {
            if start + cells.len() + column.width > size.cols {
                break;
            }
            let continues = if column.continues {
                ATTR_GROUP_CONTINUE
            } else {
                0
            };
            let head = WireCell {
                ch: column.character() as u32,
                underline_color: 0,
                attrs: attrs | continues,
                width: column.width as u8,
                link: LINK_NONE,
                ..base
            };
            let mut text = column.text.clone();
            if column.width < UnicodeWidthStr::width(text.as_str()) {
                text.retain(|character| character != '\u{fe0f}');
            }
            let cluster = (text.chars().nth(1).is_some()).then(|| Arc::from(text.as_str()));
            if column.width > 1 {
                cells.push((head, Occupancy::WideHead, cluster));
                for _ in 1..column.width {
                    cells.push((
                        WireCell {
                            ch: ' ' as u32,
                            width: 1,
                            attrs: head.attrs & !ATTR_GROUP_CONTINUE,
                            ..head
                        },
                        Occupancy::WideTail,
                        None,
                    ));
                }
            } else {
                cells.push((head, Occupancy::Single, cluster));
            }
        }
        let blank = WireCell {
            ch: ' ' as u32,
            underline_color: 0,
            attrs: blank_attrs,
            width: 1,
            link: LINK_NONE,
            ..base
        };
        let blanked = (preedit.cover() + preedit.clear()).min(size.cols - start);
        while cells.len() < blanked {
            cells.push((blank, Occupancy::Single, None));
        }
        if cells.is_empty() {
            return None;
        }
        let cursor = preedit
            .cursor_column()
            .map(|offset| (start + offset).min(size.cols - 1));
        Some(Self {
            row,
            start,
            cells,
            cursor,
        })
    }

    fn at(&self, row: usize, col: usize) -> Option<&(WireCell, Occupancy, Option<Arc<str>>)> {
        if row != self.row {
            return None;
        }
        col.checked_sub(self.start)
            .and_then(|offset| self.cells.get(offset))
    }
}

/// A cell as drawn, with the text at the cursor over it.
fn drawn_at(
    state: &TerminalState,
    preedit: Option<&PreeditOverlay>,
    row: usize,
    col: usize,
) -> (WireCell, Occupancy) {
    preedit
        .and_then(|overlay| overlay.at(row, col))
        .map_or_else(
            || (state.screen().cell(row, col), state.occupancy(row, col)),
            |(cell, occupancy, _)| (*cell, *occupancy),
        )
}

/// The columns of the character drawn at `col`, which can be any of its cells.
fn character_cols(
    state: &TerminalState,
    preedit: Option<&PreeditOverlay>,
    row: usize,
    col: usize,
) -> Range<usize> {
    let is_tail = |col| drawn_at(state, preedit, row, col).1 == Occupancy::WideTail;
    let mut start = col;
    while start > 0 && is_tail(start) {
        start -= 1;
    }
    let (head, occupancy) = drawn_at(state, preedit, row, start);
    let mut end = start + 1;
    if occupancy == Occupancy::WideHead {
        let limit = (start + head.width as usize).min(state.size().cols);
        while end < limit && is_tail(end) {
            end += 1;
        }
    }
    // Text at the cursor can cover the head of a character and leave the rest.
    if (start..end).contains(&col) {
        start..end
    } else {
        col..col + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorOptions {
    pub shape: Option<CursorShape>,
    pub blink: Option<bool>,
    pub hollow: bool,
}

impl CursorOptions {
    pub fn blinks(&self, asked_for: bool) -> bool {
        !self.hollow && self.blink.unwrap_or(asked_for)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlinkPhase {
    On,
    Off,
}

#[derive(Clone, Copy)]
pub struct SceneInputs<'a> {
    pub state: &'a TerminalState,
    pub phase: BlinkPhase,
    pub paints: &'a Paints,
    pub cursor: CursorOptions,
    pub hovered_link: Option<&'a LinkRun>,
    pub preedit: Option<&'a Preedit>,
}

pub struct RowContext<'a> {
    state: &'a TerminalState,
    paints: &'a Paints,
    hovered_link: Option<&'a LinkRun>,
    phase: BlinkPhase,
    pub metrics: CellMetrics,
    underline_stroke: u32,
    pub size: TermSize,
    pub clear: Srgb,
    cursor_row: usize,
    /// The columns of the character under the cursor.
    cursor_cols: Range<usize>,
    cursor_shape: CursorShape,
    cursor_visible: bool,
    cursor_visible_before_blink: bool,
    cursor_breaks_runs: Option<(usize, usize)>,
    shaping: bool,
    preedit: Option<PreeditOverlay>,
    transparent_background: bool,
    cursor_hollow: bool,
    contrast: Option<&'a Contrast>,
    held_out: &'a [HeldOut],
    only: Option<&'a HeldOut>,
    selection: Option<&'a Selection>,
    /// `None` if buttons have no edges.
    button_edges: Option<ButtonEdges>,
    /// The rows whose colours cover more or less than their cells.
    places: &'a [RowPlace],
    centering: Centering,
    /// The columns with border lines if the whole grid is a pane's title. Their cells are blank.
    title: Option<&'a [usize]>,
}

impl<'a> RowContext<'a> {
    pub fn with_buttons(mut self, edges: Option<ButtonEdges>, places: &'a [RowPlace]) -> Self {
        self.button_edges = edges;
        self.places = places;
        self
    }

    /// Moves the text of buttons to their middle in the rows that have a [`RowPlace::slot`].
    pub(crate) fn center_buttons(&mut self, text: TextSpan) {
        self.centering = Centering::of(self.state, self.places, text);
    }

    /// Where a row that centres its text is, and the pixels that show what it draws.
    fn centred_place(&self, row: usize) -> Option<(&'a RowPlace, &'a std::ops::Range<i32>)> {
        let mut places = self.places.iter();
        places.find_map(|place| Some((place, place.slot.as_ref().filter(|_| place.row == row)?)))
    }

    /// The pixels of its cells that a row shows if it centres its text.
    fn shown_of_cell(&self, row: usize) -> Option<std::ops::Range<i32>> {
        let (place, slot) = self.centred_place(row)?;
        let end = place.cell + self.metrics.height as i32;
        Some(slot.start.max(place.cell) - place.cell..slot.end.min(end) - place.cell)
    }

    pub fn with_title(mut self, title: Option<&'a [usize]>) -> Self {
        self.title = title;
        self
    }

    /// Whether a button here is a pane's title, which is in the pane but not in its content.
    fn label_kind(&self, row: usize, col: usize) -> LabelKind {
        let in_frame = || pane_at(self.state, row, col).is_some_and(|pane| !pane.content);
        if self.title.is_some() || in_frame() {
            LabelKind::Title
        } else {
            LabelKind::Button
        }
    }

    pub fn with_held_out(mut self, held_out: &'a [HeldOut]) -> Self {
        self.held_out = held_out;
        self
    }

    pub fn with_selection(mut self, selection: Option<&'a Selection>) -> Self {
        self.selection = selection;
        self
    }

    fn cluster_at(&self, row: usize, col: usize) -> Option<Arc<str>> {
        if let Some((_, _, cluster)) = self
            .preedit
            .as_ref()
            .and_then(|overlay| overlay.at(row, col))
        {
            return cluster.clone();
        }
        self.state.screen().cluster_at(row, col).cloned()
    }

    fn push_text_to(&self, row: usize, col: usize, out: &mut String) {
        if let Some((cell, _, cluster)) = self
            .preedit
            .as_ref()
            .and_then(|overlay| overlay.at(row, col))
        {
            match cluster {
                Some(text) => out.push_str(text),
                None => out.push(cell.character()),
            }
            return;
        }
        self.state.screen().push_text_to(row, col, out);
    }

    /// A cell as drawn, before the cursor and the selection color it.
    #[cfg(test)]
    pub(crate) fn drawn_cell(&self, row: usize, col: usize) -> WireCell {
        self.preedit
            .as_ref()
            .and_then(|overlay| overlay.at(row, col))
            .map_or_else(|| self.state.screen().cell(row, col), |(cell, ..)| *cell)
    }

    /// The text of every row as drawn, with the text at the cursor over it.
    #[cfg(any(test, feature = "attachment-test-support"))]
    pub(crate) fn text_rows(&self) -> Vec<String> {
        (0..self.size.rows)
            .map(|row| {
                let mut text = String::new();
                (0..self.size.cols).for_each(|col| self.push_text_to(row, col, &mut text));
                text
            })
            .collect()
    }

    fn selects(&self, row: usize, col: usize) -> bool {
        self.selection
            .is_some_and(|selection| selection.covers(row, col))
    }

    pub fn with_only(mut self, only: &'a HeldOut) -> Self {
        self.only = Some(only);
        self
    }

    fn holds(&self, row: usize, col: usize) -> bool {
        if let Some(only) = self.only
            && !only.holds(row, col)
        {
            return true;
        }
        !self.held_out.is_empty() && self.held_out.iter().any(|held| held.holds(row, col))
    }

    pub fn with_transparency(mut self, transparency: Transparency) -> Self {
        self.transparent_background = transparency.see_through_background();
        self
    }

    pub fn with_contrast(mut self, contrast: &'a Contrast) -> Self {
        self.contrast = contrast.is_active().then_some(contrast);
        self
    }

    pub fn new(inputs: SceneInputs<'a>, cache: &GlyphCache) -> Self {
        let SceneInputs {
            state,
            phase,
            paints,
            cursor,
            hovered_link,
            preedit,
        } = inputs;
        let (cursor_row, base_col) = state.cursor_position();
        let blinked_away = phase == BlinkPhase::Off && cursor.blinks(state.cursor_is_blinking());
        let preedit =
            preedit.and_then(|preedit| PreeditOverlay::of(state, preedit, cursor_row, base_col));
        let cursor_col = match preedit.as_ref() {
            Some(overlay) => overlay.cursor.unwrap_or(base_col),
            None => base_col,
        };
        let cursor_cols = character_cols(state, preedit.as_ref(), cursor_row, cursor_col);
        let cursor_visible_before_blink = state.cursor_is_visible()
            && preedit
                .as_ref()
                .map(|overlay| overlay.cursor.is_some())
                .unwrap_or(true);
        Self {
            state,
            paints,
            hovered_link,
            phase,
            metrics: cache.metrics(),
            underline_stroke: cache.underline_stroke(),
            size: state.size(),
            clear: paints.background,
            cursor_row,
            cursor_breaks_runs: state
                .cursor_is_visible()
                .then_some((cursor_row, cursor_cols.start)),
            cursor_cols,
            cursor_shape: state.cursor_shape().or(cursor.shape),
            cursor_visible: cursor_visible_before_blink && !blinked_away,
            cursor_visible_before_blink,
            shaping: cache.shapes_runs(),
            preedit,
            transparent_background: false,
            cursor_hollow: cursor.hollow,
            contrast: None,
            held_out: &[],
            only: None,
            selection: None,
            button_edges: None,
            places: &[],
            centering: Centering::default(),
            title: None,
        }
    }

    pub(crate) fn cursor_trail_state(&self) -> (CursorSnapshot, bool) {
        let (row, col) = (self.cursor_row, self.cursor_cols.start);
        let shape = if self.cursor_hollow {
            CursorShape::Block
        } else {
            self.cursor_shape
        };
        let color = if shape == CursorShape::Block {
            let (cell, occupancy) = drawn_at(self.state, self.preedit.as_ref(), row, col);
            let paint = paint_of(cell, occupancy, self.paints, self.contrast);
            let cell_color = if self.cursor_hollow && self.selects(row, col) {
                paint.background
            } else {
                paint.foreground
            };
            self.paints.cursor_over(cell_color)
        } else {
            self.paints.beam_cursor()
        };
        (
            CursorSnapshot {
                row,
                col,
                cols: self.cursor_cols.len(),
                // Blink-off suppresses drawing while the trail keeps tracking the cursor.
                visible: self.cursor_visible_before_blink,
                shape,
                color,
            },
            self.cursor_visible,
        )
    }

    pub fn width(&self) -> u32 {
        self.metrics.width * self.size.cols as u32
    }

    pub fn height(&self) -> u32 {
        self.metrics.height * self.size.rows as u32
    }
}

#[derive(Default)]
pub struct RowScratch {
    row_paints: Vec<RowCell>,
    /// The cells of a row beside it, whose text reaches into it.
    beside: Vec<RowCell>,
    run_keys: Vec<Option<RunKey>>,
    shaped: Vec<bool>,
    boxes: Vec<Rect>,
    text: String,
    unit_text: String,
}

pub fn build_row(
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    row: usize,
    scratch: &mut RowScratch,
    out: &mut RowScene,
) {
    build_row_with_underlines(context, cache, row, scratch, out, None);
}

pub(crate) fn build_row_with_underlines(
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    row: usize,
    scratch: &mut RowScratch,
    out: &mut RowScene,
    mut underlines: Option<&mut Vec<UnderlineSpan>>,
) {
    out.clear();
    if let Some(spans) = underlines.as_deref_mut() {
        spans.clear();
    }
    if row >= context.size.rows {
        return;
    }

    let mut cells = std::mem::take(&mut scratch.row_paints);
    collect_cells(context, row, &mut cells);
    let origin_y = (row as u32 * context.metrics.height) as i32;
    push_cells(
        context,
        cache,
        (row, row, origin_y),
        &cells,
        scratch,
        out,
        underlines.as_deref_mut(),
    );
    push_text_beside(context, cache, row, scratch, out, underlines);
    bevel::push_row_edges(out, context, &cells, row);
    scratch.row_paints = cells;
}

/// Draws the text of the other centred rows, as far as it moves into this one. Rows closer together
/// than cells are drawn one by one, each cut to its own pixels, so each needs its part of the
/// glyphs. Whole rows are drawn together: all backgrounds, then all glyphs. There the glyphs are not
/// repeated, because their edges would blend twice.
fn push_text_beside(
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    row: usize,
    scratch: &mut RowScratch,
    out: &mut RowScene,
    mut underlines: Option<&mut Vec<UnderlineSpan>>,
) {
    let Some((place, slot)) = context.centred_place(row) else {
        return;
    };
    let height = context.metrics.height;
    let whole = slot.end - slot.start >= height as i32;
    let others = context.places.iter().filter(|other| {
        let below = place.cell - other.cell;
        other.row != row && context.centering.reaches(other.row, below, height)
    });
    for other in others {
        let source = other.row;
        let origin_y = (row as u32 * height) as i32 + other.cell - place.cell;
        let (glyphs, color_glyphs) = (out.glyphs.len(), out.color_glyphs.len());
        let mut cells = std::mem::take(&mut scratch.beside);
        collect_cells(context, source, &mut cells);
        push_cells(
            context,
            cache,
            (source, row, origin_y),
            &cells,
            scratch,
            out,
            underlines.as_deref_mut(),
        );
        scratch.beside = cells;
        if whole {
            out.glyphs.truncate(glyphs);
            out.color_glyphs.truncate(color_glyphs);
        }
    }
}

/// The row whose text shows at `y` in the column of a cell, if the rows are in these places. Beside a
/// notch that is not always the cell's own row. `y` is measured as in the places.
pub(crate) fn text_row(
    state: &TerminalState,
    places: &[RowPlace],
    text: TextSpan,
    cell: (usize, usize),
    y: i32,
) -> usize {
    // Pointers ask this wherever they are, and nothing moves outside these places.
    if places.iter().all(|place| place.row != cell.0) {
        return cell.0;
    }
    Centering::of(state, places, text).text_row(places, cell, y)
}

fn collect_cells(context: &RowContext<'_>, row: usize, row_paints: &mut Vec<RowCell>) {
    let (state, paints) = (context.state, context.paints);
    row_paints.clear();
    let place = context.places.iter().find(|place| place.row == row);
    let bottom_bar = place.and_then(|place| place.bottom_bar.as_ref());
    let faces = place
        .filter(|place| place.slot.is_some())
        .map(|_| context.centering.faces(state, row));
    for col in 0..context.size.cols {
        let composed = context
            .preedit
            .as_ref()
            .and_then(|overlay| overlay.at(row, col));
        let (cell, occupancy, cluster) = match composed {
            Some((cell, occupancy, cluster)) => (*cell, *occupancy, cluster.is_some()),
            None => (
                state.screen().cell(row, col),
                state.occupancy(row, col),
                state.screen().cluster_at(row, col).is_some(),
            ),
        };
        let on_cursor = context.cursor_visible
            && context.cursor_row == row
            && context.cursor_cols.contains(&col);
        let inverted_by_cursor =
            on_cursor && context.cursor_shape == CursorShape::Block && !context.cursor_hollow;

        // Input-method text never blinks. Predicted text does if the text before it does.
        let blinks = match composed {
            Some((cell, ..)) => cell.has(ATTR_SLOW_BLINK | ATTR_FAST_BLINK),
            None => state.blink_at(row, col).is_set(),
        };
        let blinked_out = context.phase == BlinkPhase::Off && blinks && !on_cursor;
        let mut paint = paint_of(cell, occupancy, paints, context.contrast);
        if blinked_out {
            paint.foreground = paint.background;
            paint.hidden = true;
        }
        let ink = paint.foreground;
        if inverted_by_cursor {
            let glyph = paint.background;
            paint.background = paints.cursor_over(paint.foreground);
            paint.foreground = match context.contrast {
                Some(contrast) if !paint.hidden => contrast.apply(glyph, paint.background),
                _ => glyph,
            };
        }
        let selected = context.selects(row, col);
        if selected && !inverted_by_cursor {
            std::mem::swap(&mut paint.foreground, &mut paint.background);
        }
        let is_explicit =
            |cell: WireCell| cell.has(ATTR_REVERSE) || !shows_window_background(cell, paints);
        let mut explicit_background = inverted_by_cursor || selected || is_explicit(cell);
        if context.transparent_background && paint.hidden && !explicit_background {
            paint.draw_glyph = false;
        }

        let down = match bottom_bar {
            Some((bar, offset)) if bar.holds(row, col) => *offset,
            _ => context.centering.at(row, col),
        };
        let face = faces.as_ref().map(|faces| {
            let (row, col) = faces[col];
            (state.screen().cell(row, col), state.occupancy(row, col))
        });
        // Text under a selection or cursor has the color of the face, so it needs the highlight
        // behind it.
        let distinct = inverted_by_cursor
            || selected
            || face.is_some_and(|(face, _)| !same_background(cell, face));
        let mut moved = None;
        if let Some((face, occupancy)) = face.filter(|_| down != 0 && distinct) {
            let color = paint_of(face, occupancy, paints, None).background;
            moved = Some(std::mem::replace(&mut paint.background, color));
            explicit_background = is_explicit(face);
        }

        row_paints.push(RowCell {
            cell,
            occupancy,
            paint,
            ink,
            highlighted: inverted_by_cursor || selected,
            explicit_background,
            distinct: distinct && moved.is_none(),
            on_cursor,
            inverted_by_cursor,
            composing: composed.is_some(),
            held: context.holds(row, col),
            cluster,
            continuation: occupancy != Occupancy::WideTail && cell.is_group_continuation(),
            complex: false,
            unit_end: 0,
            down,
            moved,
        });
    }
    mark_units(row_paints);
}

/// Draws the cells of the row `source` into the scene of the row `target`, in which they start at
/// `origin_y`. Of another row than its own, that is only the text that moves.
fn push_cells(
    context: &RowContext<'_>,
    cache: &mut GlyphCache,
    (source, target, origin_y): (usize, usize, i32),
    row_paints: &[RowCell],
    scratch: &mut RowScratch,
    out: &mut RowScene,
    mut underlines: Option<&mut Vec<UnderlineSpan>>,
) {
    let RowScratch {
        run_keys,
        shaped,
        boxes,
        text,
        unit_text,
        ..
    } = scratch;
    let (state, paints, metrics) = (context.state, context.paints, context.metrics);
    let (row, own) = (source, source == target);

    shaped.clear();
    shaped.resize(context.size.cols, false);
    let place = (source, target, origin_y);
    let first = out.rects.len();
    labels::push_labels(out, context, cache, row_paints, place, shaped);
    // The backgrounds of the labels' cells come first.
    boxes.clear();
    boxes.extend(out.rects.drain(first..));
    if context.shaping {
        run_keys.clear();
        for (col, paint) in row_paints.iter().enumerate().take(context.size.cols) {
            let key = match shaped[col] {
                // A label drew it.
                true => None,
                false => run_key(
                    cache,
                    paint,
                    state.geometry(),
                    row,
                    col,
                    context.cursor_breaks_runs,
                ),
            };
            run_keys.push(key.filter(|key| own || key.down != 0));
        }
        let mut run = Run {
            start: 0,
            end: 0,
            text: std::mem::take(text),
            font: cache.primary_of(FaceStyle::Regular),
        };
        let mut at = 0;
        while let Some((start, end, key)) = next_run(run_keys, at) {
            run.refilled(row_paints, start, end, key);
            let glyphs = cache.shape(run.font, &run.text);
            let shaped_run = ShapedRun {
                run: &run,
                glyphs: &glyphs,
            };
            let origin_y = origin_y + key.down;
            push_run(
                out, cache, shaped_run, row_paints, origin_y, metrics, shaped,
            );
            at = end + 1;
        }
        *text = std::mem::take(&mut run.text);
    }

    for col in 0..context.size.cols {
        let RowCell {
            cell,
            paint,
            explicit_background,
            distinct,
            on_cursor,
            inverted_by_cursor,
            composing,
            held,
            complex,
            unit_end,
            down,
            moved,
            ..
        } = row_paints[col];
        if held || (!own && down == 0) {
            continue;
        }

        let origin_x = (col as u32 * metrics.width) as i32;
        let fills = if context.transparent_background {
            explicit_background
        } else {
            paint.background != context.clear || distinct
        };
        let inkless = context.transparent_background
            && paint.hidden
            && !explicit_background
            && moved.is_none();

        if fills && own {
            out.rects.push(Rect {
                x: origin_x,
                y: origin_y,
                width: metrics.width,
                height: metrics.height,
                color: paint.background,
            });
        }

        // The cell's box stays where it is, and what it shows moves.
        let origin_y = origin_y + down;
        if let Some(color) = moved {
            push_moved(out, context, (row, target), (origin_x, origin_y), color);
        }

        if paint.draw_glyph && !shaped[col] {
            if complex {
                if unit_end > col {
                    let unit = UnitCols {
                        row,
                        start: col,
                        end: unit_end,
                    };
                    push_unit(out, context, cache, row_paints, unit_text, unit, origin_y);
                }
            } else {
                let spill = spill_room(row_paints, state.geometry(), row, col);
                let first = out.glyphs.len();
                push_glyphs(
                    out,
                    cache,
                    row_paints,
                    col,
                    (origin_x, origin_y),
                    metrics,
                    spill,
                );
                // A character as high as its cell would cover the line above or below.
                if down != 0
                    && is_sprite(cell.character())
                    && let Some(shown) = context.shown_of_cell(row)
                {
                    let shown = origin_y + shown.start..origin_y + shown.end;
                    out.glyphs[first..]
                        .iter_mut()
                        .for_each(|glyph| glyph.cut_to(&shown));
                }
            }
        }

        push_decorations(
            out,
            context,
            cell,
            &CellPaint {
                background: moved.unwrap_or(paint.background),
                ..paint
            },
            (origin_x, origin_y),
            inkless,
            underlines.as_deref_mut(),
        );

        if !composing && !inkless && context.hovered_link.is_some_and(|run| run.covers(row, col)) {
            Underline {
                origin: (origin_x, origin_y),
                color: paint.foreground,
                style: UNDERLINE_STRAIGHT,
            }
            .push(out, context, underlines.as_deref_mut());
        }

        // With the last cell, or the background of a later one would cover the cursor.
        if !on_cursor || col + 1 != context.cursor_cols.end {
            continue;
        }
        let origin_x = (context.cursor_cols.start as u32 * metrics.width) as i32;
        let character = CellMetrics {
            width: metrics.width * context.cursor_cols.len() as u32,
            ..metrics
        };
        if context.cursor_hollow {
            // A selection can start or end inside the character, see `cursor_trail_state`.
            let first = row_paints[context.cursor_cols.start].paint;
            push_hollow_cursor(
                out,
                origin_x,
                origin_y,
                character,
                paints.cursor_over(first.foreground),
            );
        } else if !inverted_by_cursor {
            push_cursor(
                out,
                context.cursor_shape,
                origin_x,
                origin_y,
                character,
                paints.beam_cursor(),
            );
        }
    }
    out.rects.append(boxes);
}

/// Draws the color of a cell that moves with its text, as far as it shows in the row `target`.
fn push_moved(
    out: &mut RowScene,
    context: &RowContext<'_>,
    (source, target): (usize, usize),
    (origin_x, origin_y): (i32, i32),
    color: Srgb,
) {
    let metrics = context.metrics;
    let (Some(cell), Some((place, slot))) =
        (context.shown_of_cell(source), context.centred_place(target))
    else {
        return;
    };
    let target_y = (target as u32 * metrics.height) as i32 - place.cell;
    let top = (origin_y + cell.start).max(target_y + slot.start);
    let bottom = (origin_y + cell.end).min(target_y + slot.end);
    if top < bottom {
        out.rects.push(Rect {
            x: origin_x,
            y: top,
            width: metrics.width,
            height: (bottom - top) as u32,
            color,
        });
    }
}

/// Whether a cell's background stands for the window's own default background,
/// which a see-through clear replaces: [`WireColor::Default`], or a session theme's
/// default background ([`WireCell::has_default_background`]) in the same color as
/// the window's default. A theme background in another color, such as a
/// `theme_dark`/`theme_light` variant or a theme preview that the window's `theme`
/// does not name, stays solid so it keeps the color the session paints rather than
/// showing the window's clear. Reverse video is not considered.
fn shows_window_background(cell: WireCell, paints: &Paints) -> bool {
    cell.has_default_background()
        && (WireColor::unpack(cell.bg) == WireColor::Default
            || paints.background(cell.bg) == paints.background)
}

fn paint_of(
    cell: WireCell,
    occupancy: Occupancy,
    paints: &Paints,
    contrast: Option<&Contrast>,
) -> CellPaint {
    let mut foreground = paints.foreground(cell.fg);
    let mut background = paints.background(cell.bg);
    let mut tint = OPAQUE;

    if cell.has(ATTR_DIM) {
        foreground = color::dim(foreground);
        tint = color::dim(tint);
    }
    if cell.has(ATTR_REVERSE) {
        std::mem::swap(&mut foreground, &mut background);
    }
    let hidden = cell.has(ATTR_HIDDEN);
    if hidden {
        foreground = background;
    } else if let Some(contrast) = contrast {
        foreground = contrast.apply(foreground, background);
    }

    CellPaint {
        foreground,
        background,
        tint,
        style: FaceStyle::of(cell.has(ATTR_BOLD), cell.has(ATTR_ITALIC)),
        draw_glyph: occupancy != Occupancy::WideTail,
        hidden,
    }
}

#[cfg(test)]
pub(crate) mod test_helpers;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod ligature_tests;
