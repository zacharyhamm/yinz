mod agent_theme;
mod csi;
mod highlights;
mod kitty;
mod lines_above;
mod links;
mod migration;
mod mouse;
mod osc;
mod read_ahead;
mod row;
mod selection;
pub mod theme_input;
mod visibility;
mod vt;
mod web_terminal;
mod xtgettcap;

use agent_theme::AgentThemeTracker;
use kitty::KittyState;
use lines_above::LinesAbove;

pub use highlights::CompiledHighlight;
pub use read_ahead::FullDump;
#[cfg(test)]
use row::Osc133Marker;
use row::Osc133MarkerKind;
pub use row::Row;
use row::RowEdge;
pub use visibility::{PaneVisibility, VisibilityReports};

use super::kitty_graphics::diacritic_value;
use super::kitty_graphics::KittyCommandParser;
use super::kitty_graphics::KittyGrid;
use super::kitty_graphics::KittyHostSupport;
use super::kitty_graphics::KittyImageChunk;
use super::kitty_graphics::KittyImageStore;
use super::kitty_graphics::PLACEHOLDER;
use super::sixel::PixelRect;
use super::sixel::SixelGrid;
use super::sixel::SixelImageStore;
use base64::alphabet::STANDARD as BASE64_STANDARD_ALPHABET;
use base64::engine::general_purpose::GeneralPurpose;
use base64::engine::general_purpose::GeneralPurposeConfig;
use base64::engine::DecodePaddingMode;
use std::borrow::Cow;
use std::cell::RefCell;

use std::collections::HashMap;
use std::rc::Rc;

use yinz_runtime::errors::prelude::*;
use yinz_types::input::actions::SearchDirection;
use yinz_types::internal_ids::PluginId;

use yinz_types::data::HighlightLayer;
use yinz_types::style::HostTerminalThemeMode;
use yinz_types::style::Style;

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::collections::VecDeque;
use std::fmt;
use std::fmt::Debug;
use std::fmt::Formatter;
use std::num::NonZeroU32;
use std::ops::Range;
use std::str;

use yinz_types::in_band_resize::InBandResize;
use yinz_types::pane_size::SizeInPixels;
use yinz_types::position::Position;
use yinz_types::style::Palette;
use yinz_types::style::Styling;

use yinz_host_protocol::nested_session::NestedSessionMessage;
use yinz_types::data::PaletteColor;
use yinz_types::input::options::DEFAULT_WORD_SEPARATORS;

/// The ECMA-48 default; HTS/TBC (`set_horizontal_tabstop`, `clear_tabstop`)
/// let an application move them.
const TABSTOP_WIDTH: usize = 8;
pub const MAX_TITLE_STACK_SIZE: usize = 64;
const MAX_TITLE_BYTES: usize = 4 * 1024;

fn bounded_title(title: &str) -> String {
    title[..title.floor_char_boundary(MAX_TITLE_BYTES)].to_owned()
}

const BASE64_DECODER: GeneralPurpose = GeneralPurpose::new(
    &BASE64_STANDARD_ALPHABET,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

const MAX_TRACKED_NOTIFICATION_IDS: usize = 256;
const MAX_NOTIFICATION_ASSEMBLY_BYTES: usize = 4096;
const MAX_DCS_PAYLOAD_BYTES: usize = 1024 * 1024;
/// How long synchronized output (DECSET 2026) may hold a frame back. An application killed
/// between the begin and end markers, or `cat` of a file that contains the begin marker, never
/// sends the end marker, so the lock has to lapse on its own. One second is the long end of what
/// other terminals use (roughly 150 ms to 1 s): a real frame finishes far sooner, even when it
/// arrives over several reads from a slow remote link, while a stuck pane recovers in a moment.
pub const SYNCHRONIZED_OUTPUT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The effect of a Kitty APC on the text grid and cursor.
pub enum KittyApcEffect {
    Unchanged,
    CursorOrTextChanged,
}

// The notification wire types live with the rest of the pane/host protocol. The pub re-exports
// keep `panes::grid::{namespace_notification_id, PendingNotification}` working for the pane layer,
// the screen and the tab tests; the rest is only used here, by the OSC 99 dispatch and the `NotificationTracker`.
use yinz_host_protocol::notifications::action_wants_report;
use yinz_host_protocol::notifications::Osc99PayloadType;
pub use yinz_host_protocol::notifications::{namespace_notification_id, PendingNotification};

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct NotificationAssembly {
    title: String,
    body: String,
}

/// Appends `payload` to `destination` without letting it grow past
/// `MAX_NOTIFICATION_ASSEMBLY_BYTES`, truncating on a character boundary.
fn append_bounded(destination: &mut String, payload: &str) {
    let remaining = MAX_NOTIFICATION_ASSEMBLY_BYTES.saturating_sub(destination.len());
    if remaining == 0 {
        return;
    }
    if payload.len() <= remaining {
        destination.push_str(payload);
        return;
    }
    let mut truncate_at = remaining;
    while truncate_at > 0 && !payload.is_char_boundary(truncate_at) {
        truncate_at -= 1;
    }
    destination.push_str(&payload[..truncate_at]);
}

fn append_dcs_payload(payload: &mut Option<Vec<u8>>, byte: u8) {
    match payload {
        Some(bytes) if bytes.len() < MAX_DCS_PAYLOAD_BYTES => bytes.push(byte),
        Some(_) => *payload = None,
        None => {},
    }
}

/// What one pane's application said about its OSC 99 notifications: whether each id asked for
/// an activation report, and the title/body of notifications still being sent in chunks
/// (`d=0`). Bounded to the last `MAX_TRACKED_NOTIFICATION_IDS` ids.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct NotificationTracker {
    wants_report: HashMap<String, bool>,
    assemblies: HashMap<String, NotificationAssembly>,
    known_ids: VecDeque<String>,
}

impl NotificationTracker {
    fn remember(&mut self, id: &str) {
        if self.known_ids.iter().any(|known| known == id) {
            return;
        }
        self.known_ids.push_back(id.to_owned());
        while self.known_ids.len() > MAX_TRACKED_NOTIFICATION_IDS {
            if let Some(evicted) = self.known_ids.pop_front() {
                self.wants_report.remove(&evicted);
                self.assemblies.remove(&evicted);
            }
        }
    }
    /// Whether the escape wants an activation report: its own `a=` when it states one
    /// (remembered from then on), otherwise what the notification with this id asked for.
    fn wants_report(&mut self, id: &str, action: Option<&str>) -> bool {
        match action {
            Some(action_value) => {
                let wants_report = action_wants_report(action_value);
                if !id.is_empty() {
                    self.remember(id);
                    self.wants_report.insert(id.to_owned(), wants_report);
                }
                wants_report
            },
            None => self.wants_report.get(id).copied().unwrap_or(false),
        }
    }
    /// Adds a chunk to the notification with this id and returns the assembled title and body
    /// once it is complete. Control requests show nothing; a close drops the assembly.
    fn assemble(
        &mut self,
        id: &str,
        payload_type: Osc99PayloadType,
        is_done: bool,
        payload: String,
    ) -> Option<(String, String)> {
        if payload_type == Osc99PayloadType::Close {
            self.assemblies.remove(id);
            return None;
        }
        if payload_type.is_control_request() {
            return None;
        }
        if !payload.is_empty() {
            self.remember(id);
            let assembly = self.assemblies.entry(id.to_owned()).or_default();
            match payload_type {
                Osc99PayloadType::Title => append_bounded(&mut assembly.title, &payload),
                Osc99PayloadType::Body => append_bounded(&mut assembly.body, &payload),
                _ => {},
            }
        }
        if !is_done {
            return None;
        }
        let assembly = self.assemblies.remove(id)?;
        if assembly.title.is_empty() && assembly.body.is_empty() {
            None
        } else {
            Some((assembly.title, assembly.body))
        }
    }
}

use crate::output::CharacterChunk;
use crate::output::HighlightSelection;
use crate::output::OutputBuffer;
use crate::output::SixelImageChunk;
use crate::panes::alacritty_functions::xparse_color;
use crate::panes::link_handler::{DetectedLinks, LinkHandler};
use crate::panes::search::{RowSearch, SearchResult};
use crate::panes::terminal_character::attaches_to_preceding_cell;
use crate::panes::terminal_character::AnsiCode;
use crate::panes::terminal_character::CharsetIndex;
use crate::panes::terminal_character::Cursor;
use crate::panes::terminal_character::CursorShape;
use crate::panes::terminal_character::RcCharacterStyles;
use crate::panes::terminal_character::StandardCharset;
use crate::panes::terminal_character::TerminalCharacter;
use crate::panes::terminal_character::EMPTY_TERMINAL_CHARACTER;
use crate::panes::Selection;

use yinz_types::data::PaneContents;

fn get_top_non_canonical_rows(rows: &mut VecDeque<Row>) -> Vec<Row> {
    let mut index_of_last_non_canonical_row = None;
    for (i, row) in rows.iter().enumerate() {
        if row.is_canonical {
            break;
        } else {
            index_of_last_non_canonical_row = Some(i);
        }
    }
    match index_of_last_non_canonical_row {
        Some(index_of_last_non_canonical_row) => {
            rows.drain(..=index_of_last_non_canonical_row).collect()
        },
        None => vec![],
    }
}

fn get_bottom_canonical_row_and_wraps(rows: &mut VecDeque<Row>) -> Vec<Row> {
    let mut index_of_last_non_canonical_row = None;
    for (i, row) in rows.iter().enumerate().rev() {
        index_of_last_non_canonical_row = Some(i);
        if row.is_canonical {
            break;
        }
    }
    match index_of_last_non_canonical_row {
        Some(index_of_last_non_canonical_row) => {
            rows.drain(index_of_last_non_canonical_row..).collect()
        },
        None => vec![],
    }
}

fn get_top_canonical_row_and_wraps(rows: &mut VecDeque<Row>) -> Vec<Row> {
    let mut index_of_first_non_canonical_row = None;
    let mut end_index_of_first_canonical_line = None;
    for (i, row) in rows.iter().enumerate() {
        if row.is_canonical && end_index_of_first_canonical_line.is_none() {
            index_of_first_non_canonical_row = Some(i);
            end_index_of_first_canonical_line = Some(i);
            continue;
        }
        if row.is_canonical && end_index_of_first_canonical_line.is_some() {
            break;
        }
        if index_of_first_non_canonical_row.is_some() {
            end_index_of_first_canonical_line = Some(i);
            continue;
        }
    }
    match (
        index_of_first_non_canonical_row,
        end_index_of_first_canonical_line,
    ) {
        (Some(first_index), Some(last_index)) => rows.drain(first_index..=last_index).collect(),
        (Some(first_index), None) => rows.drain(first_index..).collect(),
        _ => vec![],
    }
}

/// Pulls `count` rows into the viewport, or fewer if the scrollback runs out or the viewport
/// reaches the first row of a screen that the program cleared.
fn transfer_rows_from_lines_above_to_viewport(
    lines_above: &mut LinesAbove,
    viewport: &mut VecDeque<Row>,
    sixel_grid: &mut SixelGrid,
    kitty_grid: &mut KittyGrid,
    count: usize,
    max_viewport_width: usize,
) {
    let mut rows_above = RowsFromLinesAbove::default();
    let wanted = viewport.len() + count;
    while viewport.len() < wanted && !viewport.front().is_some_and(|row| row.begins_screen) {
        let added = rows_above.transfer_to_viewport(
            lines_above,
            viewport,
            kitty_grid,
            1,
            max_viewport_width,
        );
        if added < 1 {
            break;
        }
    }
    rows_above.return_to_lines_above(lines_above, sixel_grid, kitty_grid, max_viewport_width);
}

/// The display rows of the logical line that is coming down out of `lines_above`, split once.
///
/// Scrollback keeps a logical line as one merged `Row`. Moving it into the viewport splits it into
/// display rows and merges what is left back, which costs the length of the line. A scroll that
/// moves many rows keeps one of these for its whole run, so it splits each line once instead of
/// once per row: crossing a long line costs its length, not its length times its row count.
/// `return_to_lines_above` must run before anything else reads `lines_above`.
#[derive(Default)]
struct RowsFromLinesAbove {
    /// Split rows still above the viewport, top first.
    rows: Vec<Row>,
}

impl RowsFromLinesAbove {
    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Pushes rows onto the top of the viewport until it has grown by `count` rows, splitting the
    /// next logical line of `lines_above` when the current one runs out. A logical line that
    /// continues at the top of the viewport is merged with those rows before it is split. Returns
    /// how much the viewport grew, which is negative when merged rows outnumber pushed ones.
    fn transfer_to_viewport(
        &mut self,
        lines_above: &mut LinesAbove,
        viewport: &mut VecDeque<Row>,
        kitty_grid: &mut KittyGrid,
        count: usize,
        max_viewport_width: usize,
    ) -> isize {
        let mut lines_added_to_viewport: isize = 0;
        loop {
            if lines_added_to_viewport as usize == count {
                break;
            }
            if self.rows.is_empty() {
                match lines_above.pop_back() {
                    Some(next_line) => {
                        let mut top_non_canonical_rows_in_dst =
                            get_top_non_canonical_rows(viewport);
                        let merged_row_count = top_non_canonical_rows_in_dst.len();
                        lines_added_to_viewport -= merged_row_count as isize;
                        let mut next_lines = vec![next_line];
                        next_lines.append(&mut top_non_canonical_rows_in_dst);
                        self.rows =
                            Row::from_rows(next_lines).split_to_rows_of_length(max_viewport_width);
                        if self.rows.is_empty() {
                            // no more lines at lines_above, the line we popped was probably empty
                            break;
                        }
                        let row_count_delta =
                            self.rows.len() as isize - 1 - merged_row_count as isize;
                        if row_count_delta > 0 {
                            kitty_grid.split_line_start_into_rows(
                                lines_above.len(),
                                row_count_delta as usize,
                            );
                        } else if row_count_delta < 0 {
                            kitty_grid.merge_rows_into_line_start(
                                lines_above.len(),
                                row_count_delta.unsigned_abs(),
                            );
                        }
                    },
                    None => break, // no more rows
                }
            }
            if let Some(row) = self.rows.pop() {
                viewport.push_front(row);
            }
            lines_added_to_viewport += 1;
        }
        lines_added_to_viewport
    }

    /// Merges the rows that stayed above the viewport back into one logical line in
    /// `lines_above`.
    fn return_to_lines_above(
        self,
        lines_above: &mut LinesAbove,
        sixel_grid: &mut SixelGrid,
        kitty_grid: &mut KittyGrid,
        max_viewport_width: usize,
    ) {
        if !self.rows.is_empty() {
            kitty_grid.merge_rows_into_line_start(lines_above.len(), self.rows.len() - 1);
            let excess_row = Row::from_rows(self.rows);
            bounded_push(
                lines_above,
                sixel_grid,
                kitty_grid,
                excess_row,
                max_viewport_width,
            );
        }
    }
}

fn transfer_rows_from_viewport_to_lines_above(
    viewport: &mut VecDeque<Row>,
    lines_above: &mut LinesAbove,
    sixel_grid: &mut SixelGrid,
    kitty_grid: &mut KittyGrid,
    count: usize,
    max_viewport_width: usize,
) -> isize {
    let mut transferred_rows_count: isize = 0;
    let drained_lines = std::cmp::min(count, viewport.len());
    for mut next_line in viewport.drain(..drained_lines) {
        transferred_rows_count +=
            calculate_row_display_height(next_line.width(), max_viewport_width) as isize;
        start_line_if_last_is_full(lines_above, kitty_grid, &mut next_line);
        let line = if next_line.is_canonical {
            next_line
        } else {
            let mut rows = lines_above.pop_last_line();
            kitty_grid.merge_rows_into_line_start(lines_above.len(), rows.len());
            rows.push(next_line);
            Row::from_rows(rows)
        };
        let dropped_height = bounded_push(
            lines_above,
            sixel_grid,
            kitty_grid,
            line,
            max_viewport_width,
        );
        transferred_rows_count -= dropped_height as isize;
    }
    transferred_rows_count
}

/// The display rows of the logical line that is coming up out of `lines_below`, split once.
///
/// The counterpart of [`RowsFromLinesAbove`] for scrolling down: one scroll keeps it for its whole
/// run, and `return_to_lines_below` merges what was not shown back into one row at the front of
/// `lines_below`, where a single-row scroll used to leave it after every row. Until then
/// `lines_below` lacks that row; `stand_in` is what code reading the grid's shape sees instead.
#[derive(Default)]
struct RowsFromLinesBelow {
    /// Split rows still below the viewport, bottom first, so the next one is at the end.
    rows: Vec<Row>,
}

impl RowsFromLinesBelow {
    fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// An empty row in place of the one `return_to_lines_below` would put at the front of
    /// `lines_below`: it has the same canonical flag and occupies the same single row, which is
    /// all the kitty row accounting reads.
    fn stand_in(&self) -> Option<Row> {
        let top = self.rows.last()?;
        let mut stand_in = Row::new();
        stand_in.is_canonical = top.is_canonical;
        Some(stand_in)
    }

    /// Pushes `count` rows onto the bottom of the viewport, splitting the next logical line of
    /// `lines_below` when the current one runs out. A logical line that continues from the bottom
    /// of the viewport is merged with those rows before it is split.
    fn transfer_to_viewport(
        &mut self,
        lines_below: &mut VecDeque<Row>,
        viewport: &mut VecDeque<Row>,
        count: usize,
        max_viewport_width: usize,
    ) {
        for _ in 0..count {
            let mut lines_pulled_from_viewport = 0;
            if self.rows.is_empty() {
                if !lines_below.is_empty() {
                    let mut top_non_canonical_rows_in_lines_below =
                        get_top_non_canonical_rows(lines_below);
                    self.rows = if !top_non_canonical_rows_in_lines_below.is_empty() {
                        let mut canonical_line = get_bottom_canonical_row_and_wraps(viewport);
                        lines_pulled_from_viewport += canonical_line.len();
                        canonical_line.append(&mut top_non_canonical_rows_in_lines_below);
                        Row::from_rows(canonical_line).split_to_rows_of_length(max_viewport_width)
                    } else {
                        let canonical_row = get_top_canonical_row_and_wraps(lines_below);
                        Row::from_rows(canonical_row).split_to_rows_of_length(max_viewport_width)
                    };
                    self.rows.reverse();
                } else {
                    break; // no more rows
                }
            }
            for _ in 0..(lines_pulled_from_viewport + 1) {
                if let Some(row) = self.rows.pop() {
                    viewport.push_back(row);
                }
            }
        }
    }

    /// Merges the rows that stayed below the viewport back into one row at the front of
    /// `lines_below`.
    fn return_to_lines_below(mut self, lines_below: &mut VecDeque<Row>) {
        if !self.rows.is_empty() {
            self.rows.reverse();
            lines_below.push_front(Row::from_rows(self.rows));
        }
    }
}

/// Makes a row that wraps from the last line of the scrollback start a row of its own there if that
/// line is too long to grow. Otherwise one endless line would never leave the scrollback, and every
/// scroll into it would wrap all of it again.
fn start_line_if_last_is_full(
    lines_above: &mut LinesAbove,
    kitty_grid: &mut KittyGrid,
    row: &mut Row,
) {
    if !row.is_canonical && lines_above.last_line_is_full_for(row) {
        row.is_canonical = true;
        row.continues_line = true;
        let line_index = lines_above.iter().filter(|line| line.is_canonical).count();
        kitty_grid.insert_canonical_anchor_line(line_index);
    }
}

/// Adds a row to the scrollback and drops as many of the oldest rows as that takes. Returns how many
/// rows they took up in a viewport of the given width.
fn bounded_push(
    lines_above: &mut LinesAbove,
    sixel_grid: &mut SixelGrid,
    kitty_grid: &mut KittyGrid,
    mut value: Row,
    max_viewport_width: usize,
) -> usize {
    // Every path into scrollback releases spare viewport capacity, including manual scrolling.
    if value.columns.len() < value.columns.capacity() / 2 {
        value.columns.shrink_to_fit();
    }
    lines_above.fit_width(max_viewport_width);
    let mut dropped_height = 0;
    while lines_above.is_full_for(value.columns.len()) {
        let Some(line) = lines_above.pop_front() else {
            break;
        };
        sixel_grid.offset_grid_top();
        kitty_grid.offset_grid_top();
        if line.is_canonical {
            let first_canonical_row = if kitty_grid.has_placement_anchored_to_first_canonical_line()
            {
                lines_above
                    .iter()
                    .position(|row| row.is_canonical)
                    .unwrap_or(lines_above.len())
            } else {
                0
            };
            kitty_grid.drop_first_canonical_anchor_line(first_canonical_row);
        }
        dropped_height += calculate_row_display_height(line.width(), max_viewport_width);
    }
    lines_above.push_back(value);
    dropped_height
}

fn default_tabstops(columns: usize) -> impl Iterator<Item = usize> {
    (TABSTOP_WIDTH..=columns).step_by(TABSTOP_WIDTH)
}

/// Default stops need only the width that they cover.
/// On the first edit, keep the actual columns in sorted order.
#[derive(Clone)]
struct TabStops {
    /// Normal screen width, or the widest width visited on the alternate screen.
    columns: usize,
    custom: Option<Vec<usize>>,
}

impl TabStops {
    fn new(columns: usize) -> Self {
        Self {
            columns,
            custom: None,
        }
    }

    fn restore(columns: usize, stops: BTreeSet<usize>) -> Self {
        let regular = stops.iter().copied().eq(default_tabstops(columns));
        Self {
            columns,
            custom: (!regular).then(|| stops.into_iter().collect()),
        }
    }

    /// Gives the columns that a wider screen adds their default stops, and keeps the others.
    fn widen(&mut self, width: usize) {
        if width <= self.columns {
            return;
        }
        if let Some(stops) = &mut self.custom {
            for stop in default_tabstops(width).skip_while(|&stop| stop < self.columns) {
                if let Err(index) = stops.binary_search(&stop) {
                    stops.insert(index, stop);
                }
            }
        }
        self.columns = width;
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        let (columns, custom) = match self.custom.as_deref() {
            None => (self.columns, &[][..]),
            Some(stops) => (0, stops),
        };
        default_tabstops(columns).chain(custom.iter().copied())
    }

    fn edit(&mut self) -> &mut Vec<usize> {
        self.custom
            .get_or_insert_with(|| default_tabstops(self.columns).collect())
    }

    fn next_after(&self, column: usize) -> Option<usize> {
        if let Some(stops) = &self.custom {
            return stops
                .get(stops.partition_point(|&stop| stop <= column))
                .copied();
        }
        let next = column.checked_add(TABSTOP_WIDTH - column % TABSTOP_WIDTH)?;
        (next <= self.columns).then_some(next)
    }

    fn previous_before(&self, column: usize) -> usize {
        if let Some(stops) = &self.custom {
            let end = stops.partition_point(|&stop| stop < column);
            return stops[..end].last().copied().unwrap_or(0);
        }
        let before = column.saturating_sub(1).min(self.columns);
        before - before % TABSTOP_WIDTH
    }
}

fn calculate_row_display_height(row_width: usize, viewport_width: usize) -> usize {
    if row_width <= viewport_width {
        return 1;
    }
    (row_width as f64 / viewport_width as f64).ceil() as usize
}

fn subtract_isize_from_usize(u: usize, i: isize) -> usize {
    if i.is_negative() {
        u.saturating_sub(i.unsigned_abs())
    } else {
        u + i as usize
    }
}

pub fn parse_osc7_path(raw: &[u8]) -> Option<std::path::PathBuf> {
    let s = std::str::from_utf8(raw).ok()?;
    let rest = s.strip_prefix("file://")?;
    let slash_idx = rest.find('/')?;
    let encoded_path = &rest[slash_idx..];
    let mut out = Vec::with_capacity(encoded_path.len());
    let bytes = encoded_path.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let end = i.checked_add(3)?;
            if end > bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..end]).ok()?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            out.push(byte);
            i = end;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    Some(std::path::PathBuf::from(decoded))
}

/// A row's full text, including every cell's attached code points.
fn row_text(row: &Row) -> String {
    let mut text = String::with_capacity(row.len());
    for character in &row.columns {
        character.push_text_to(&mut text);
    }
    text
}

/// Adds the text of a scrollback row to `lines`, which has one entry for each line of output.
fn push_line_text(lines: &mut Vec<String>, row: &Row, text: String) {
    match lines.last_mut() {
        Some(line) if !row.starts_line() => line.push_str(&text),
        _ => lines.push(text),
    }
}

fn dump_screen<'a>(lines: impl Iterator<Item = &'a Row> + Clone) -> String {
    // Reserve the line breaks too, so an ASCII dump doesn't double in size at the end.
    let mut buf = String::with_capacity(lines.clone().map(|line| line.len() + 1).sum());
    let mut line_start = 0;
    for (index, line) in lines.enumerate() {
        if line.starts_line() && index > 0 {
            trim_line_end(&mut buf, line_start);
            buf.push('\n');
            line_start = buf.len();
        }
        for character in &line.columns {
            character.push_text_to(&mut buf);
        }
    }
    trim_line_end(&mut buf, line_start);
    buf
}

/// Removes the spaces at the end of the last line in `text`, which begins at `line_start`. Rows can
/// have spaces up to the edge of the pane. They are text only if the line goes on in the next row,
/// so this has to wait for the end of the line.
fn trim_line_end(text: &mut String, line_start: usize) {
    let end = line_start + text[line_start..].trim_end_matches(' ').len();
    text.truncate(end);
}

/// The text of rows with their styles, as SGR sequences.
#[derive(Default)]
struct StyledText<'a> {
    text: String,
    last_styles: Option<&'a RcCharacterStyles>,
    /// Blanks at the end of the last row. They are text only if the line goes on in the next row.
    held_blanks: Vec<&'a TerminalCharacter>,
}

impl<'a> StyledText<'a> {
    /// Adds a row that is in the same line as the one before it.
    fn push_row(&mut self, row: &'a Row) {
        use std::fmt::Write;

        for character in &row.columns {
            // A space carrying marks is text, as the plain variants keep it.
            let space = character.character == ' ' && !character.has_attached();
            let styled = !matches!(character.styles.background, Some(AnsiCode::Reset) | None);
            if space && !styled {
                self.held_blanks.push(character);
                continue;
            }
            for character in self.held_blanks.drain(..).chain([character]) {
                // Only output style codes if style changed
                if self.last_styles != Some(&character.styles) {
                    write!(self.text, "{}", character.styles)
                        .expect("writing styles to a String is infallible");
                    self.last_styles = Some(&character.styles);
                }
                character.push_text_to(&mut self.text);
            }
        }
    }
    /// Ends the line without the blanks after its text. The next one begins with its styles.
    fn end_line(&mut self) {
        self.held_blanks.clear();
        self.last_styles = None;
    }
}

/// The line that `rows` are parts of.
fn line_with_ansi<'a>(rows: impl IntoIterator<Item = &'a Row>) -> String {
    let mut line = StyledText::default();
    rows.into_iter().for_each(|row| line.push_row(row));
    if line.last_styles.is_some() {
        line.text.push_str("\u{1b}[m");
    }
    line.text
}

fn dump_screen_with_ansi<'a>(rows: impl Iterator<Item = &'a Row>) -> String {
    let mut dump = StyledText::default();
    for (index, row) in rows.enumerate() {
        if row.starts_line() && index > 0 {
            dump.end_line();
            dump.text.push('\n');
        }
        dump.push_row(row);
    }
    dump.text.push_str("\u{1b}[m");
    dump.text
}

/// How the cursor came to the row it is in, which tells whether text printed at the start of the
/// row goes on from the row above or replaces what did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowEntry {
    /// The application has printed in the row since, or it did not matter.
    Settled,
    /// The terminal wrapped the text of the row above.
    Wrapped,
    /// Straight from the printed right edge of the row above to the start of this one.
    FromEdge {
        line_feed: bool,
        /// Whether text was printed since. So far, it was what the row already showed.
        repainting: bool,
    },
    /// With an absolute cursor position.
    Positioned {
        /// Whether that was the position without coordinates, which goes to the top left.
        home: bool,
    },
    /// With any other movement. Shells use these to edit a line that the terminal wrapped.
    Moved,
    /// Back to its start after printing in it or erasing it, by a program that prints on the
    /// primary screen and does not edit a line there. It replaces what the row shows, as a status
    /// line does.
    Returned {
        /// Whether text was printed since. So far, it was what the row already showed.
        repainting: bool,
    },
    /// The rows around the cursor moved.
    Shifted,
    /// A reverse index moved the whole screen down and left this row blank at its top.
    Reversed,
}

/// How far a program got with taking its prompt away from the last row of the screen, as pagers do
/// before they print text there or scroll back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptRow {
    /// The cursor is in another row, or the program does something else in this one.
    Other,
    /// The cursor was placed at the start of the row.
    Positioned,
    /// A carriage return came next. Right after `Positioned` it moves nothing, but less sends it.
    /// curses leaves out what does not move the cursor.
    Returned { after_positioned: bool },
    /// The row was then erased, or less made the terminal wrap into it with a space that it took
    /// back. Text may have been printed in it since.
    Blank,
    /// Text printed over the `Blank` row filled it, and the terminal wrapped into a new last row.
    /// The text can be the rest of the line above or a message. less makes the terminal wrap with
    /// a space that it takes back only for the former.
    Overflowed,
}

/// less prints this line where it leaves out text, not as a part of the line above.
const LESS_SKIPPED_TEXT: &str = "...skipping...";

/// What [`Grid::scroll_up_rows`] or [`Grid::scroll_down_rows`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RowsScrolled {
    /// Rows the viewport moved.
    pub(crate) steps: usize,
    /// Whether the last step exposed a new search match start.
    pub(crate) found_search_match: bool,
}

#[derive(Clone, Copy)]
struct KittyRowSnapshot {
    lines_above_len: usize,
    front_drops: u64,
    merged_rows: u64,
    split_rows: u64,
}

#[derive(Clone, Default)]
pub struct ProvisionalTextBudget {
    used: Rc<std::cell::Cell<usize>>,
    #[cfg(feature = "native-update-test-support")]
    test_sync: Option<TestSyncOutput>,
}

#[cfg(feature = "native-update-test-support")]
#[derive(Clone)]
struct TestSyncOutput {
    timeout: std::time::Duration,
    observe: std::sync::Arc<dyn Fn(bool, bool) + Send + Sync>,
}

#[cfg(feature = "native-update-test-support")]
impl ProvisionalTextBudget {
    #[doc(hidden)]
    pub fn used_bytes_for_test(&self) -> usize {
        self.used.get()
    }

    #[doc(hidden)]
    pub fn with_test_sync_output(
        timeout: std::time::Duration,
        observe: std::sync::Arc<dyn Fn(bool, bool) + Send + Sync>,
    ) -> Self {
        Self {
            test_sync: Some(TestSyncOutput { timeout, observe }),
            ..Self::default()
        }
    }
}

struct ProvisionalText {
    chunks: Vec<CharacterChunk>,
    budget: ProvisionalTextBudget,
    cost: usize,
}

impl Drop for ProvisionalText {
    fn drop(&mut self) {
        self.budget
            .used
            .set(self.budget.used.get().saturating_sub(self.cost));
    }
}

/// See [`Grid::unrendered_changes`].
pub struct UnrenderedChanges {
    output_buffer: OutputBuffer,
    overpainted_rows: Vec<usize>,
    hover_painted_rows: Vec<usize>,
    painted_over_text: bool,
    should_render: bool,
    repaint_completed_text: bool,
    deferred_sync_render: bool,
    locked: bool,
    link_refreshes: u64,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct FrameCursor {
    pub x: usize,
    pub y: usize,
    // A pending wrap follows the last column without positioning the host cursor.
    pub visible: Option<bool>,
    pub shape: CursorShape,
}

pub struct Grid {
    lines_above: LinesAbove,
    pub(crate) viewport: VecDeque<Row>,
    lines_below: VecDeque<Row>,
    horizontal_tabstops: TabStops,
    alternate_screen_state: Option<AlternateScreenState>,
    cursor: Cursor,
    /// The column and row the cursor had before a smaller alternate screen moved it, until the
    /// program writes again. A layout change can shrink a pane and grow it back without the
    /// program hearing of either, and the cursor must then be where the program left it.
    cursor_before_shrink: Option<(usize, usize)>,
    recent_styles: [RcCharacterStyles; 16],
    cursor_is_hidden: bool,
    saved_cursor_position: Option<Cursor>,
    scroll_region: (usize, usize),
    active_charset: CharsetIndex,
    preceding_char: Option<TerminalCharacter>,
    repeated_character: bool,
    terminal_emulator_colors: Rc<RefCell<Palette>>,
    terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
    pub(crate) output_buffer: OutputBuffer,
    title_stack: Vec<String>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    /// The cell of the frame that draws this grid's images. Text of another size than normal
    /// gives the grid other cells; its image chunks are in the pixels of these.
    frame_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    sixel_grid: SixelGrid,
    kitty: KittyState,
    sixel_host_support: bool,
    changed_colors: Option<[Option<AnsiCode>; 256]>,
    pub(crate) should_render: bool,
    /// While synchronized output holds renders back, when that lock lapses. Process-local: a
    /// migrated lock is restored with a fresh deadline.
    render_lock_deadline: Option<std::time::Instant>,
    // A pass fell inside a synchronized update and still needs its finished content.
    deferred_sync_render: bool,
    // Completed content: synchronized output may mutate the viewport before a forced repaint.
    completed_text: Vec<Vec<CharacterChunk>>,
    completed_cursor: Option<FrameCursor>,
    provisional_budget: Option<ProvisionalTextBudget>,
    provisional_text: Option<ProvisionalText>,
    provisional_inherited: bool,
    completed_sixel: Vec<SixelImageChunk>,
    completed_kitty: Vec<KittyImageChunk>,
    repaint_completed_text: bool,
    cursor_key_mode: bool, // DECCKM - when set, cursor keys should send ANSI direction codes (eg. "OD") instead of the arrow keys (eg. "[D")
    bracketed_paste_mode: bool, // when set, paste instructions to the terminal should be escaped with a special sequence
    origin_mode: bool,          // DECOM
    sixel_scrolling: bool,      // DECSDM
    insert_mode: bool,
    disable_linewrap: bool,
    new_line_mode: bool, // Automatic newline LNM
    clear_viewport_before_rendering: bool,
    /// See [`Self::take_screen_replaced`].
    screen_replaced: bool,
    image_updated: bool,
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) pending_messages_to_pty: Vec<Vec<u8>>,
    selection: Selection,
    agent_theme: AgentThemeTracker,
    copied_text_selection: Option<Selection>,
    /// The text `selection` had when it was finished, which is what gets copied.
    finished_selection_text: Option<String>,
    text_selection_active: bool,
    title: Option<String>,
    pub(crate) is_scrolled: bool,
    link_handler: Rc<RefCell<LinkHandler>>,
    /// The entries of `link_handler` for the URLs detected in this grid.
    detected_links: DetectedLinks,
    /// How often links were detected, and the rows whose links the last time changed.
    link_refreshes: u64,
    relinked_rows: Vec<usize>,
    row_entry: RowEntry,
    /// The row whose right edge the last carriage return left.
    returned_from_edge_of: Option<usize>,
    /// Whether the cursor's row was blank after [`RowEntry::Reversed`] and has been printed from
    /// its start since, without another movement.
    is_filling_reversed_row: bool,
    prompt_row: PromptRow,
    ring_bell: bool,
    scrollback_buffer_lines: usize,
    mouse_mode: MouseMode,
    mouse_tracking: MouseTracking,
    focus_event_tracking: bool,
    /// Has the app in this pane subscribed to host color-palette theme
    /// notifications via `CSI ? 2031 h`? When true, host-emitted DSR 997
    /// notifications (received by the client and forwarded as
    /// `ScreenInstruction::HostTerminalThemeChanged`) are pushed onto
    /// `pending_messages_to_pty` for this pane.
    color_palette_notification_enabled: bool,
    in_band_resize: InBandResize,
    visibility_reports: VisibilityReports,
    pub(crate) search_results: SearchResult,
    pending_clipboard_updates: Vec<String>,
    program_status_revision: u64,
    program_status: yinz_host_protocol::program_status::ProgramStatusRecords,
    applicable_program_status: yinz_host_protocol::program_status::ProgramStatusRecords,
    pending_osc7_cwd: Option<std::path::PathBuf>,
    pending_desktop_notifications: Vec<PendingNotification>,
    notification_tracker: NotificationTracker,
    /// Whitelisted host-terminal queries intercepted from the app running
    /// in this pane (CSI 14t / 16t pixel-dim queries, OSC 52 clipboard
    /// reads, CSI ?996n). Each entry is a query Yinz should answer from
    /// outside the pane; the reply is later routed back to this pane's pty.
    /// Color queries (OSC 10 / 11 / 4) are answered in the pane from the
    /// application baseline and never appear here.
    pending_forwarded_queries: Vec<crate::host_query::HostQuery>,
    pending_nested_session_messages: Vec<NestedSessionMessage>,
    ui_component_bytes: Option<Vec<u8>>,
    nested_frame_bytes: Option<Vec<u8>>,
    xtgettcap_bytes: Option<Vec<u8>>,
    style: Style,
    debug: bool,
    arrow_fonts: bool,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    supports_kitty_keyboard_protocol: bool, // has the app requested kitty keyboard support?
    explicitly_disable_kitty_keyboard_protocol: bool, // has kitty keyboard support been explicitly
    // disabled by user config?
    click: Click,
    /// Pane-scoped override for the default foreground colour. Narrow
    /// to literal RGB by construction — the setters below refuse
    /// palette-indexed / named variants silently, so this field can be
    /// converted to an `OSC 10` reply without fallibility and the
    /// render path can wrap it unconditionally.
    pane_default_fg: Option<(u8, u8, u8)>,
    /// Pane-scoped override for the default background colour. Same
    /// invariant as `pane_default_fg`.
    pane_default_bg: Option<(u8, u8, u8)>,
    application_fg: Option<(u8, u8, u8)>,
    application_bg: Option<(u8, u8, u8)>,
    plugin_highlights: HashMap<PluginId, Vec<(String, CompiledHighlight)>>,
    // key: plugin_id (u32), inner vec: (pattern, compiled) pairs
    hover_position: Option<Position>, // pane-relative cursor cell; None when outside pane
    cached_hover_tooltip: Option<String>,
    osc133_markers_seen: bool,
    osc133_command_selection: bool,
    /// The output of the last copied command, painted for a moment as feedback for
    /// `CopyLastCommandOutput`; cleared by `BackgroundJob::ClearCommandOutputFlash`.
    command_output_flash: Option<Selection>,
    word_separators: String,
    osc7_payload: Option<String>,
    /// Rows whose last render painted over the grid's cells (fake cursors), resent by the next
    /// render even where a row shift would otherwise move them on native viewers.
    overpainted_rows: Vec<usize>,
    /// Rows the last render painted a hover highlight on. Viewers hold that paint until those
    /// rows are sent again, wherever the pointer or the content has moved since.
    hover_painted_rows: Vec<usize>,
    /// Whether the last render painted a selection, search results or highlights over the text.
    /// Viewers hold that paint, so a row moved from there would show it after it is gone.
    painted_over_text: bool,
    /// Bumped whenever `lines_below` lengths stop being comparable (scrollback gained or lost
    /// rows, reflow, reset, the alternate screen), so a viewing offset is only compared with
    /// one from the same epoch.
    scrollback_epoch: u64,
}

impl Grid {
    pub fn host_colors(&self) -> (PaletteColor, PaletteColor) {
        let palette = self.terminal_emulator_colors.borrow();
        (palette.fg, palette.bg)
    }
    fn effective_foreground(&self) -> Option<(u8, u8, u8)> {
        self.application_fg
            .or(self.pane_default_fg)
            .or(self.style.terminal.map(|t| t.foreground))
    }
    fn effective_background(&self) -> Option<(u8, u8, u8)> {
        self.application_bg
            .or(self.pane_default_bg)
            .or(self.style.terminal.map(|t| t.background))
    }
    /// OSC 10 answer: the application's override, then the pane default, then the
    /// server baseline. Never a viewer's host color.
    pub(crate) fn application_foreground(&self) -> (u8, u8, u8) {
        self.application_fg
            .or(self.pane_default_fg)
            .unwrap_or(self.style.application.theme.foreground)
    }
    /// OSC 11 answer, in the same order as [`Self::application_foreground`].
    pub(crate) fn application_background(&self) -> (u8, u8, u8) {
        self.application_bg
            .or(self.pane_default_bg)
            .unwrap_or(self.style.application.theme.background)
    }
    fn application_default_colors(&self) -> ((u8, u8, u8), (u8, u8, u8)) {
        (self.application_foreground(), self.application_background())
    }
    /// OSC 4 answer: the application's literal register override, then the baseline.
    pub(crate) fn application_register(&self, index: u8) -> (u8, u8, u8) {
        self.changed_colors
            .as_ref()
            .and_then(|colors| colors[index as usize])
            .and_then(rgb_of_ansi_code)
            .unwrap_or_else(|| self.style.application.register(index))
    }
    /// Store the server-owned color-query baseline and report whether it changed the web
    /// snapshot palette. Native rendering follows `update_terminal_theme` separately.
    pub fn set_application_baseline(
        &mut self,
        baseline: yinz_types::style::ApplicationBaseline,
    ) -> bool {
        let defaults = self.application_default_colors();
        let ansi: [_; 16] = std::array::from_fn(|index| self.application_register(index as u8));
        self.style.application = baseline;
        defaults != self.application_default_colors()
            || (0..16)
                .zip(ansi)
                .any(|(index, color)| self.application_register(index) != color)
    }
    fn theme_background(&self) -> bool {
        self.style.terminal.is_some()
            && self.application_bg.is_none()
            && self.pane_default_bg.is_none()
    }
    fn effective_colors(&self) -> Option<[Option<AnsiCode>; 256]> {
        let Some(theme) = self.style.terminal else {
            return self.changed_colors;
        };
        let mut colors = self.changed_colors.unwrap_or([None; 256]);
        for (color, rgb) in colors.iter_mut().zip(theme.ansi) {
            *color = color.or(Some(AnsiCode::RgbCode(rgb)));
        }
        Some(colors)
    }
    pub fn update_terminal_theme(&mut self, theme: Option<yinz_types::style::TerminalTheme>) {
        if self.style.terminal == theme {
            return;
        }
        self.style.terminal = theme;
        self.recompile_agent_theme();
        self.repaint_completed_text_colors();
        self.output_buffer.update_all_lines();
        self.repaint_completed_text = true;
        self.should_render = true;
    }
    /// Recolor the frame shown while the application holds its synchronized output.
    fn repaint_completed_text_colors(&mut self) {
        let colors = self.effective_colors();
        let fg = self.effective_foreground().map(AnsiCode::RgbCode);
        let bg = self.effective_background().map(AnsiCode::RgbCode);
        let theme_background = self.theme_background();
        for chunk in self.completed_text.iter_mut().flatten() {
            chunk.theme_background = theme_background;
            chunk.add_changed_colors(colors);
            chunk.add_pane_defaults(fg, bg);
        }
    }
    /// Set pane defaults and report whether they changed the web snapshot colors.
    pub fn set_pane_default_colors(&mut self, fg: Option<String>, bg: Option<String>) -> bool {
        let defaults = self.application_default_colors();
        // Parse inputs; anything that isn't literal RGB (palette
        // index / named colour / parse failure) is silently dropped so
        // the invariant on `pane_default_{fg,bg}` is preserved.
        self.pane_default_fg = fg
            .as_ref()
            .and_then(|s| xparse_color(s.as_bytes()))
            .and_then(rgb_of_ansi_code);
        self.pane_default_bg = bg
            .as_ref()
            .and_then(|s| xparse_color(s.as_bytes()))
            .and_then(rgb_of_ansi_code);
        self.output_buffer.update_all_lines();
        defaults != self.application_default_colors()
    }
    pub fn get_pane_default_color_strings(&self) -> (Option<String>, Option<String>) {
        (
            self.pane_default_fg.map(rgb_to_hex_string),
            self.pane_default_bg.map(rgb_to_hex_string),
        )
    }
}

/// Extract the RGB triple from an `AnsiCode`, or `None` for any
/// other variant. Used at the ingress points that populate
/// `Grid::pane_default_{fg,bg}` to keep those fields narrow to
/// literal RGB.
fn rgb_of_ansi_code(code: AnsiCode) -> Option<(u8, u8, u8)> {
    match code {
        AnsiCode::RgbCode(rgb) => Some(rgb),
        _ => None,
    }
}

fn rgb_to_hex_string((r, g, b): (u8, u8, u8)) -> String {
    format!("#{:02x}{:02x}{:02x}", r, g, b)
}

/// Format an RGB triple as the body of an OSC 10/11 reply —
/// `rgb:RRRR/GGGG/BBBB` per xterm's ctlseqs, where each 8-bit
/// component is widened to the 16-bit hex form by repetition
/// (`0xAB` → `0xABAB`).
fn osc_color_reply_body((r, g, b): (u8, u8, u8)) -> String {
    let expand = |c: u8| (c as u16) * 0x0101;
    format!("rgb:{:04x}/{:04x}/{:04x}", expand(r), expand(g), expand(b))
}

const CLICK_TIME_THRESHOLD: u128 = 400; // Doherty Threshold

#[derive(Clone, Debug, Default)]
struct Click {
    position_and_time: Option<(Position, std::time::Instant)>,
    count: usize,
}

impl Click {
    pub fn record_click(&mut self, position: Position) {
        let click_is_same_position_as_last_click = self
            .position_and_time
            .map(|(p, _t)| p == position)
            .unwrap_or(false);
        let click_is_within_time_threshold = self
            .position_and_time
            .map(|(_p, t)| t.elapsed().as_millis() <= CLICK_TIME_THRESHOLD)
            .unwrap_or(false);
        if click_is_same_position_as_last_click && click_is_within_time_threshold {
            self.count += 1;
        } else {
            self.count = 1;
        }
        self.position_and_time = Some((position, std::time::Instant::now()));
        if self.count == 4 {
            self.reset();
        }
    }
    pub fn is_double_click(&self) -> bool {
        self.count == 2
    }
    pub fn is_triple_click(&self) -> bool {
        self.count == 3
    }
    pub fn reset(&mut self) {
        self.count = 0;
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum MouseMode {
    #[default]
    NoEncoding,
    Utf8,
    Sgr,
    /// Mode 1016. Older servers do not know it, so `grid/migration.rs` saves it as `Sgr`.
    #[serde(skip)]
    SgrPixels,
}

#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum MouseTracking {
    #[default]
    Off,
    Normal,
    ButtonEventTracking,
    AnyEventTracking,
}

impl Debug for Grid {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let mut buffer: Vec<Row> = Vec::from(self.viewport.clone());
        // pad buffer
        for _ in buffer.len()..self.height {
            buffer.push(Row::new().canonical());
        }

        // Show a picture's protocol in its cells, clipping any rows outside this viewport.
        let sixels = self
            .sixel_grid
            .image_cell_coordinates_in_viewport(self.height, self.lines_above.len());
        let kitty = self
            .kitty
            .grid
            .image_cell_coordinates_in_viewport(self.height, self.lines_above.len());
        for (label, pictures) in [
            (b"Sixel".as_slice(), sixels),
            (b"KittyImage".as_slice(), kitty),
        ] {
            for (top, bottom, left, right) in pictures {
                for row in buffer.iter_mut().take(bottom).skip(top) {
                    for x in left..right {
                        let c = char::from(label[x % label.len()]);
                        row.add_character_at(TerminalCharacter::new_singlewidth(c), x);
                    }
                }
            }
        }

        // display terminal characters with stripped styles
        for (i, row) in buffer.iter().enumerate() {
            let mut cow_row = Cow::Borrowed(row);
            self.search_results
                .mark_search_results_in_row(&mut cow_row, i);
            if row.is_canonical {
                writeln!(f, "{:02?} (C): {:?}", i, cow_row)?;
            } else {
                writeln!(f, "{:02?} (W): {:?}", i, cow_row)?;
            }
        }
        Ok(())
    }
}

/// One rendered frame of a grid: its character chunks, the raw VTE output to pass through if
/// there is any, and its sixel and kitty image chunks.
pub type RenderedGridFrame = (
    Vec<CharacterChunk>,
    Option<String>,
    Vec<SixelImageChunk>,
    Vec<KittyImageChunk>,
);

impl Grid {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rows: usize,
        columns: usize,
        terminal_emulator_colors: Rc<RefCell<Palette>>,
        terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
        link_handler: Rc<RefCell<LinkHandler>>,
        character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
        sixel_image_store: Rc<RefCell<SixelImageStore>>,
        kitty_image_store: Rc<RefCell<KittyImageStore>>,
        style: Style,
        debug: bool,
        arrow_fonts: bool,
        styled_underlines: bool,
        osc8_hyperlinks: bool,
        explicitly_disable_kitty_keyboard_protocol: bool,
    ) -> Self {
        let sixel_grid = SixelGrid::new(character_cell_size.clone(), sixel_image_store);
        let kitty_grid = KittyGrid::new(character_cell_size.clone(), kitty_image_store);
        Grid {
            lines_above: LinesAbove::new(super::scrollback::limit()),
            viewport: VecDeque::from(vec![Row::new().canonical()]),
            lines_below: VecDeque::new(),
            horizontal_tabstops: TabStops::new(columns),
            cursor: Cursor::new(0, 0, styled_underlines),
            cursor_before_shrink: None,
            recent_styles: [const { RcCharacterStyles::Reset }; 16],
            cursor_is_hidden: false,
            saved_cursor_position: None,
            scroll_region: (0, rows.saturating_sub(1)),
            preceding_char: None,
            repeated_character: false,
            width: columns,
            height: rows,
            should_render: true,
            cursor_key_mode: false,
            bracketed_paste_mode: false,
            origin_mode: false,
            sixel_scrolling: false,
            insert_mode: false,
            disable_linewrap: false,
            new_line_mode: false,
            alternate_screen_state: None,
            clear_viewport_before_rendering: false,
            screen_replaced: false,
            image_updated: false,
            active_charset: Default::default(),
            pending_messages_to_pty: vec![],
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            output_buffer: Default::default(),
            selection: Default::default(),
            agent_theme: AgentThemeTracker::new(style),
            title_stack: vec![],
            title: None,
            changed_colors: None,
            is_scrolled: false,
            link_handler,
            detected_links: Default::default(),
            link_refreshes: 0,
            relinked_rows: vec![],
            row_entry: RowEntry::Settled,
            returned_from_edge_of: None,
            is_filling_reversed_row: false,
            prompt_row: PromptRow::Other,
            ring_bell: false,
            scrollback_buffer_lines: 0,
            mouse_mode: MouseMode::default(),
            mouse_tracking: MouseTracking::default(),
            focus_event_tracking: false,
            color_palette_notification_enabled: false,
            in_band_resize: InBandResize::default(),
            visibility_reports: VisibilityReports::default(),
            frame_cell_size: character_cell_size.clone(),
            character_cell_size,
            search_results: Default::default(),
            sixel_grid,
            kitty: KittyState {
                grid: kitty_grid,
                parser: KittyCommandParser::new(),
                host_support: KittyHostSupport::Supported,
            },
            sixel_host_support: true,
            pending_clipboard_updates: vec![],
            program_status_revision: 0,
            program_status: Default::default(),
            applicable_program_status: Default::default(),
            pending_osc7_cwd: None,
            pending_desktop_notifications: Vec::new(),
            notification_tracker: NotificationTracker::default(),
            pending_forwarded_queries: Vec::new(),
            pending_nested_session_messages: Vec::new(),
            ui_component_bytes: None,
            nested_frame_bytes: None,
            xtgettcap_bytes: None,
            style,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            render_lock_deadline: None,
            deferred_sync_render: false,
            completed_text: vec![],
            completed_cursor: None,
            provisional_budget: None,
            provisional_text: None,
            provisional_inherited: false,
            completed_sixel: vec![],
            completed_kitty: vec![],
            repaint_completed_text: false,
            supports_kitty_keyboard_protocol: false,
            explicitly_disable_kitty_keyboard_protocol,
            click: Click::default(),
            pane_default_fg: None,
            pane_default_bg: None,
            application_fg: None,
            application_bg: None,
            plugin_highlights: HashMap::new(),
            hover_position: None,
            cached_hover_tooltip: None,
            osc133_markers_seen: false,
            osc133_command_selection: true,
            command_output_flash: None,
            copied_text_selection: None,
            finished_selection_text: None,
            text_selection_active: false,
            word_separators: DEFAULT_WORD_SEPARATORS.to_owned(),
            osc7_payload: None,
            overpainted_rows: Vec::new(),
            hover_painted_rows: Vec::new(),
            painted_over_text: false,
            scrollback_epoch: 0,
        }
    }
    pub fn set_selection_options(&mut self, osc133_command_selection: bool, word_separators: &str) {
        self.osc133_command_selection = osc133_command_selection;
        if self.word_separators != word_separators {
            self.word_separators = word_separators.to_owned();
        }
    }
    /// Last accepted OSC 7 URI, retained after the internal CWD update is drained.
    pub fn osc7_payload(&self) -> Option<&str> {
        self.osc7_payload.as_deref()
    }
    pub fn render_full_viewport(&mut self) {
        self.repaint_completed_text = true;
        self.output_buffer.update_all_lines();
    }
    /// Make the next render repeat what the last one sent, for watchers that mirror a
    /// client whose render has already consumed the changes. Only valid with no output in
    /// between.
    pub fn replay_last_render(&mut self) {
        if self.is_mid_frame() {
            // A locked grid only ever renders its whole completed text, which leaves the
            // changed lines for after the unlock.
            self.repaint_completed_text = true;
        } else {
            self.output_buffer.replay_last_read();
        }
    }
    pub fn take_rendered_lines(&mut self) -> crate::output::RenderedLines {
        self.output_buffer.take_rendered_lines()
    }
    pub fn restore_rendered_lines(&mut self, rendered: crate::output::RenderedLines) {
        self.output_buffer.restore_rendered_lines(rendered);
    }
    /// What the next render owes every viewer, for a render that only one of them will see.
    pub fn unrendered_changes(&self) -> UnrenderedChanges {
        UnrenderedChanges {
            output_buffer: self.output_buffer.clone(),
            overpainted_rows: self.overpainted_rows.clone(),
            hover_painted_rows: self.hover_painted_rows.clone(),
            painted_over_text: self.painted_over_text,
            should_render: self.should_render,
            repaint_completed_text: self.repaint_completed_text,
            deferred_sync_render: self.deferred_sync_render,
            locked: self.render_lock_deadline.is_some(),
            link_refreshes: self.link_refreshes,
        }
    }
    /// Owe every viewer `changes` again, with no output in between. Returns true if a
    /// synchronized-output lock lapsed meanwhile: only one viewer saw what it held back, so the
    /// grid is marked for a full render, which the caller has to request.
    pub fn restore_unrendered_changes(&mut self, changes: UnrenderedChanges) -> bool {
        if changes.locked && self.render_lock_deadline.is_none() {
            self.render_full_viewport();
            self.should_render = true;
            return true;
        }
        self.output_buffer = changes.output_buffer;
        self.overpainted_rows = changes.overpainted_rows;
        self.hover_painted_rows = changes.hover_painted_rows;
        self.painted_over_text = changes.painted_over_text;
        self.should_render = changes.should_render;
        self.repaint_completed_text = changes.repaint_completed_text;
        self.deferred_sync_render = changes.deferred_sync_render;
        if self.link_refreshes != changes.link_refreshes && !self.relinked_rows.is_empty() {
            // The cells have their new links already, so the next render would not find these.
            for row in &self.relinked_rows {
                self.output_buffer.update_line(*row);
            }
            self.should_render = true;
        }
        false
    }
    /// How far the viewport is scrolled back into the scrollback, and the epoch that offset
    /// belongs to; `None` on the alternate screen, which has no scrollback.
    pub fn viewport_scroll_state(&self) -> Option<(usize, u64)> {
        if self.alternate_screen_state.is_some() {
            return None;
        }
        Some((self.lines_below.len(), self.scrollback_epoch))
    }
    pub(crate) fn invalidate_scroll_offset(&mut self) {
        self.scrollback_epoch = self.scrollback_epoch.wrapping_add(1);
    }
    /// Resend a row the last render painted over outside the grid. After a full-height scroll
    /// the painted cell also moved up on viewers that apply row shifts, so that row is resent
    /// too.
    pub fn resend_overpainted_line(&mut self, line_index: usize) {
        self.output_buffer.update_line(line_index);
        self.overpainted_rows.push(line_index);
    }
    /// The rows marked by [`Self::resend_overpainted_line`] that no render has read since.
    pub fn unsent_overpainted_rows(&self) -> &[usize] {
        &self.overpainted_rows
    }
    pub fn advance_to_next_tabstop(&mut self) {
        self.cursor.x = self
            .horizontal_tabstops
            .next_after(self.cursor.x)
            .filter(|&stop| stop < self.width)
            .unwrap_or_else(|| self.width.saturating_sub(1));
        // A tab only moves the cursor. The columns it skips do not take the pen's styles.
        self.pad_current_line_until(self.cursor.x, EMPTY_TERMINAL_CHARACTER);
        self.output_buffer.update_line(self.cursor.y);
    }
    pub fn move_to_previous_tabstop(&mut self) {
        self.cursor.x = self
            .horizontal_tabstops
            .previous_before(self.cursor_column());
    }
    pub fn cursor_shape(&self) -> CursorShape {
        self.cursor.get_shape()
    }
    pub fn scrollback_position_and_length(&self) -> (usize, usize) {
        // (position, length)
        (
            self.lines_below.len(),
            (self.scrollback_buffer_lines + self.lines_below.len()),
        )
    }

    fn recalculate_scrollback_buffer_count(&mut self) -> usize {
        let mut scrollback_buffer_count = 0;
        for row_width in self.lines_above.widths() {
            // rows in lines_above are unwrapped, so we need to account for that
            if row_width > self.width {
                scrollback_buffer_count += calculate_row_display_height(row_width, self.width);
            } else {
                scrollback_buffer_count += 1;
            }
        }
        scrollback_buffer_count
    }

    fn set_horizontal_tabstop(&mut self) {
        let column = self.cursor_column();
        let stops = self.horizontal_tabstops.edit();
        if let Err(index) = stops.binary_search(&column) {
            stops.insert(index, column);
        }
    }
    fn clear_tabstop(&mut self, position: usize) {
        let stops = self.horizontal_tabstops.edit();
        if let Ok(index) = stops.binary_search(&position) {
            stops.remove(index);
        }
    }
    fn clear_all_tabstops(&mut self) {
        self.horizontal_tabstops.custom = Some(Vec::new());
    }
    fn save_cursor_position(&mut self) {
        self.saved_cursor_position = Some(self.cursor.clone());
    }
    fn restore_cursor_position(&mut self) {
        if let Some(saved_cursor_position) = &self.saved_cursor_position {
            self.cursor = saved_cursor_position.clone();
            // The alternate screen can have shrunk since. The slot can also hold a position of
            // the primary screen, so it keeps what was saved.
            self.cursor.clamp_to(self.height, self.width);
            self.enter_row(RowEntry::Positioned { home: false });
        }
    }
    fn configure_charset(&mut self, charset: StandardCharset, index: CharsetIndex) {
        self.cursor.charsets[index] = charset;
    }
    fn set_active_charset(&mut self, index: CharsetIndex) {
        self.active_charset = index;
    }
    /// The logical line in the viewport and the cursor's column in the joined text.
    fn cursor_in_canonical_line(&self, cursor: &Cursor, old_columns: usize) -> (usize, usize) {
        let mut line = 0;
        let mut start = 0;
        for (y, row) in self.viewport.iter().enumerate().take(cursor.y + 1).skip(1) {
            if row.is_canonical {
                line += 1;
                start = y;
            }
        }
        let Some(row) = self.viewport.get(cursor.y) else {
            return (line, 0);
        };
        let mut offset = self
            .viewport
            .range(start..cursor.y)
            .map(Row::width)
            .sum::<usize>();
        if !self.viewport[start].is_canonical {
            offset += self.lines_above.back().map_or(0, Row::width);
        }
        // In a one-column pane a pending wrap can follow a two-column character.
        let x = if old_columns == 1 && cursor.x == 1 && row.columns.len() == 1 {
            row.width().max(cursor.x)
        } else {
            cursor.x
        };
        (line, offset + x)
    }

    /// The row and column before trimming implicit blanks, including blank space past the text.
    fn rewrapped_cursor(
        line: &Row,
        columns: usize,
        mut offset: usize,
        at_start: bool,
    ) -> (usize, usize) {
        let mut y = 0;
        for cells in line.display_rows(columns) {
            let last = cells.end == line.columns.len();
            let width = line
                .columns
                .range(cells)
                .map(|cell| cell.width())
                .sum::<usize>();
            if last && width <= columns {
                break;
            }
            // A full row can have a wrap pending. A short row wraps before the next wide cell.
            if offset < width || (offset == width && width >= columns && !at_start) {
                return (y, offset);
            }
            offset -= width;
            y += 1;
        }
        // The last row can extend into as many full rows of blanks as the cursor needs.
        let extra = offset.saturating_sub(usize::from(!at_start)) / columns;
        (y + extra, offset - extra * columns)
    }

    pub fn scroll_up_one_line(&mut self) -> bool {
        self.scroll_up_rows(1, false).found_search_match
    }
    pub fn scroll_down_one_line(&mut self) -> bool {
        self.scroll_down_rows(1, false).found_search_match
    }
    /// Scrolls the viewport up by at most `count` rows, one row per step, and stops early when the
    /// scrollback runs out. With `stop_at_search_match` it also stops after the first step whose
    /// newly visible text starts a search match.
    ///
    /// Each step does what a single-row scroll does, but a logical line coming out of scrollback
    /// is split once for the whole run instead of being split and merged back on every step, so a
    /// multi-row scroll through a long line costs that line's length once.
    pub(crate) fn scroll_up_rows(
        &mut self,
        count: usize,
        stop_at_search_match: bool,
    ) -> RowsScrolled {
        let mut scrolled = RowsScrolled::default();
        let mut rows_above = RowsFromLinesAbove::default();
        let search = RowSearch::new(self);
        while scrolled.steps < count
            && (!self.lines_above.is_empty() || !rows_above.is_empty())
            && self.viewport.len() == self.height
        {
            let Some(line_to_push_down) = self.viewport.pop_back() else {
                break;
            };
            self.is_scrolled = true;
            self.lines_below.push_front(line_to_push_down);

            let reflow =
                rows_above.is_empty() && self.viewport.front().is_some_and(|row| !row.is_canonical);
            let retained =
                self.search_results
                    .before_reflow(SearchDirection::Up, &self.viewport, reflow);
            let transferred_rows_height = rows_above.transfer_to_viewport(
                &mut self.lines_above,
                &mut self.viewport,
                &mut self.kitty.grid,
                1,
                self.width,
            );
            self.scrollback_buffer_lines = self
                .scrollback_buffer_lines
                .saturating_sub(usize::try_from(transferred_rows_height).unwrap_or_default());

            self.selection.move_down(1);
            if let Some(copied_text_selection) = self.copied_text_selection.as_mut() {
                copied_text_selection.move_down(1);
            }
            if let Some(command_output_flash) = self.command_output_flash.as_mut() {
                command_output_flash.move_down(1);
            }
            scrolled.found_search_match = self.search_results.scroll(
                SearchDirection::Up,
                &self.viewport,
                rows_above
                    .rows
                    .iter()
                    .rev()
                    .chain(self.lines_above.iter().rev()),
                self.lines_below.iter(),
                &search,
                retained,
            );
            scrolled.steps += 1;
            if stop_at_search_match && scrolled.found_search_match {
                break;
            }
        }
        rows_above.return_to_lines_above(
            &mut self.lines_above,
            &mut self.sixel_grid,
            &mut self.kitty.grid,
            self.width,
        );
        if scrolled.steps > 0 {
            // A single-row scroll settles the placements below the viewport and marks the anchors
            // stale after every row. Between rows of one run nothing reads the anchors, and each
            // row's split and merge leave the rows below the viewport where the settle expects
            // them, so doing it once gives the same placements.
            self.kitty_invalidate_anchors();
        }
        self.output_buffer.update_all_lines();
        scrolled
    }
    /// Scrolls the viewport down by at most `count` rows, one row per step, and stops early at
    /// the bottom. With `stop_at_search_match` it also stops after the first step whose newly
    /// visible text starts a search match. Like [`Self::scroll_up_rows`], a logical line coming out
    /// of `lines_below` is split once for the whole run.
    pub(crate) fn scroll_down_rows(
        &mut self,
        count: usize,
        stop_at_search_match: bool,
    ) -> RowsScrolled {
        let mut scrolled = RowsScrolled::default();
        let mut rows_below = RowsFromLinesBelow::default();
        let search = RowSearch::new(self);
        if self.viewport.len() < self.height && !self.lines_below.is_empty() {
            // Older servers left a pane like this that grew while it was scrolled to the top.
            let missing = self.height - self.viewport.len();
            rows_below.transfer_to_viewport(
                &mut self.lines_below,
                &mut self.viewport,
                missing,
                self.width,
            );
            self.kitty_invalidate_anchors();
            self.output_buffer.update_all_lines();
        }
        while scrolled.steps < count
            && (!self.lines_below.is_empty() || !rows_below.is_empty())
            && self.viewport.len() == self.height
        {
            let Some(mut line_to_push_up) = self.viewport.pop_front() else {
                break;
            };

            self.scrollback_buffer_lines +=
                calculate_row_display_height(line_to_push_up.width(), self.width);

            start_line_if_last_is_full(
                &mut self.lines_above,
                &mut self.kitty.grid,
                &mut line_to_push_up,
            );
            let line_to_push_up = if line_to_push_up.is_canonical {
                line_to_push_up
            } else {
                match self.lines_above.pop_back() {
                    Some(mut last_line_above) => {
                        self.kitty
                            .grid
                            .merge_rows_into_line_start(self.lines_above.len(), 1);
                        last_line_above.append(&mut line_to_push_up);
                        last_line_above
                    },
                    None => {
                        // in this case, this line was not canonical but its beginning line was
                        // dropped out of scope, so we make it canonical and push it up
                        self.kitty.grid.insert_canonical_anchor_line(0);
                        line_to_push_up.canonical()
                    },
                }
            };

            let dropped_height = bounded_push(
                &mut self.lines_above,
                &mut self.sixel_grid,
                &mut self.kitty.grid,
                line_to_push_up,
                self.width,
            );
            self.scrollback_buffer_lines =
                self.scrollback_buffer_lines.saturating_sub(dropped_height);

            let reflow = rows_below.is_empty()
                && self
                    .lines_below
                    .front()
                    .is_some_and(|row| !row.is_canonical);
            let retained =
                self.search_results
                    .before_reflow(SearchDirection::Down, &self.viewport, reflow);
            rows_below.transfer_to_viewport(
                &mut self.lines_below,
                &mut self.viewport,
                1,
                self.width,
            );
            // Settling the placements below the viewport compares the rows below the viewport
            // with the previous frame, so it stays eager after every row as in a single-row
            // scroll. The kitty accounting counts the rows below the viewport, so the merged row a
            // single-row scroll would have left in `lines_below` is stood in for while it is still
            // split. The anchors are only marked stale here; a dropped scrollback line leaves them
            // stale too, and they are derived before anything reads them.
            match rows_below.stand_in() {
                Some(stand_in) => {
                    self.lines_below.push_front(stand_in);
                    self.kitty_invalidate_anchors();
                    self.lines_below.pop_front();
                },
                None => self.kitty_invalidate_anchors(),
            }

            self.selection.move_up(1);
            if let Some(copied_text_selection) = self.copied_text_selection.as_mut() {
                copied_text_selection.move_up(1);
            }
            if let Some(command_output_flash) = self.command_output_flash.as_mut() {
                command_output_flash.move_up(1);
            }
            scrolled.found_search_match = self.search_results.scroll(
                SearchDirection::Down,
                &self.viewport,
                self.lines_above.iter().rev(),
                rows_below.rows.iter().rev().chain(self.lines_below.iter()),
                &search,
                retained,
            );
            self.output_buffer.update_all_lines();
            scrolled.steps += 1;
            if stop_at_search_match && scrolled.found_search_match {
                break;
            }
        }
        rows_below.return_to_lines_below(&mut self.lines_below);
        if self.lines_below.is_empty() {
            self.is_scrolled = false;
        }
        scrolled
    }
    /// [`Self::change_size`] for a viewport that may not fit the size the grid has already, such
    /// as the one that a full-screen program hid while the pane was resized. It wraps the text
    /// again even if the width stays the same.
    pub fn force_change_size(&mut self, new_rows: usize, new_columns: usize) {
        self.resize(new_rows, new_columns, true);
    }
    /// Empty image grids with this grid's cells, for another screen or a fresh start.
    fn new_image_grids(&self) -> (SixelGrid, KittyGrid) {
        let cell = &self.character_cell_size;
        let sixel = SixelGrid::new(cell.clone(), self.sixel_grid.sixel_image_store.clone());
        let kitty = KittyGrid::new(cell.clone(), self.kitty.grid.kitty_image_store.clone());
        (
            sixel.with_frame_cell_size(self.frame_cell_size.clone()),
            kitty.with_frame_cell_size(self.frame_cell_size.clone()),
        )
    }
    /// Read the cell size from `handle` from now on. Both screens' graphics move to it at once:
    /// a resize on the alternate screen never reaches the saved primary images.
    pub fn set_character_cell_size(&mut self, handle: Rc<RefCell<Option<SizeInPixels>>>) {
        self.sixel_grid.set_character_cell_size(handle.clone());
        self.kitty.grid.set_character_cell_size(handle.clone());
        if let Some(alternate) = self.alternate_screen_state.as_mut() {
            alternate.sixel_grid.set_character_cell_size(handle.clone());
            alternate.kitty_grid.set_character_cell_size(handle.clone());
        }
        self.character_cell_size = handle;
        self.kitty_invalidate_anchors();
    }
    /// Nobody sees this grid until it renders again. See [`KittyGrid::hide_images`].
    pub fn hide_images(&self) {
        self.kitty.grid.hide_images();
        if let Some(alternate) = &self.alternate_screen_state {
            alternate.kitty_grid.hide_images();
        }
    }
    pub fn character_cell_size_possibly_changed(&mut self) {
        self.sixel_grid.character_cell_size_possibly_changed();
        self.kitty.grid.character_cell_size_possibly_changed();
        self.kitty_invalidate_anchors();
    }
    /// How many rows at the bottom of the viewport show nothing: below the cursor, without text,
    /// a background, a shell marker or an image. A clear leaves the whole screen below the prompt
    /// like that.
    fn unused_rows_at_bottom(&self) -> usize {
        if !self.lines_below.is_empty() {
            // The viewport is scrolled back, so its bottom is not the end of the output.
            return 0;
        }
        let below_images = self.character_cell_size.borrow().map_or(0, |cell| {
            let sixel_images = self.sixel_grid.image_coordinates().map(|(_, rect)| rect);
            let kitty_images = self.kitty.grid.placements().iter();
            sixel_images
                .chain(kitty_images.map(|placement| &placement.display_rect))
                .map(|rect| rect.y + rect.height as isize)
                .filter_map(|bottom| usize::try_from(bottom).ok())
                .map(|bottom| bottom.div_ceil(cell.height.max(1)))
                .max()
                .map_or(0, |row| row.saturating_sub(self.lines_above.len()))
        });
        let first_unused = below_images.max(self.cursor.y + 1);
        self.viewport
            .range(first_unused.min(self.viewport.len())..)
            .rev()
            .take_while(|row| row.is_canonical && row.is_unused())
            .count()
    }
    /// Scrolls to the bottom if the pane is scrolled back. Returns how much text was below the
    /// viewport: the lines that began there, and the width of the rest of the line that the
    /// viewport ended in, without the erased cells at its end.
    fn scroll_down_for_resize(&mut self) -> Option<(usize, usize)> {
        if self.lines_below.is_empty() {
            return None;
        }
        let lines = self.lines_below.iter().filter(|row| row.starts_line());
        let rest = self.lines_below.iter().take_while(|row| !row.starts_line());
        let mut width = 0;
        let mut rest_width = 0;
        for row in rest {
            let text_width = row.text_width();
            if text_width > 0 {
                rest_width = width + text_width;
            }
            width += row.width();
        }
        let text = (lines.count(), rest_width);
        self.scroll_down_rows(usize::MAX, false);
        Some(text)
    }
    /// How many rows the last `lines` lines of the text and `rest` columns of the line before them
    /// take in a pane `columns` wide. The viewport is wrapped to that width already.
    fn rows_of_last_text(&self, (mut lines, mut rest): (usize, usize), columns: usize) -> usize {
        let mut rows = 0;
        let mut at_end_of_line = true;
        for row in self.lines_above.iter().chain(&self.viewport).rev() {
            if lines > 0 {
                rows += row.display_height(columns);
                lines -= usize::from(row.starts_line());
                continue;
            }
            if rest == 0 {
                break;
            }
            let width = if at_end_of_line {
                row.text_width()
            } else {
                row.width()
            };
            at_end_of_line &= width == 0;
            let rest_begins_at = width.saturating_sub(rest);
            let mut end = 0;
            let is_in_rest = |cells: &Range<usize>| {
                let begin = end;
                end += row
                    .columns
                    .range(cells.clone())
                    .map(|cell| cell.width())
                    .sum::<usize>();
                begin >= rest_begins_at
            };
            rows += row.display_rows(columns).filter(is_in_rest).count();
            rest = rest.saturating_sub(width);
            if row.starts_line() {
                break;
            }
        }
        rows
    }
    /// Takes the size `new_rows` by `new_columns`, wrapping the text again if the width changes.
    ///
    /// A shorter pane first loses the unused rows at its bottom, and only the rest of the
    /// difference moves from the top to the scrollback. A taller pane pulls rows back from there,
    /// but not from above a screen that the program cleared. It grows below that.
    ///
    /// The size applies to the screen that the program writes to. A pane that is scrolled back
    /// takes it there and then shows the same text again.
    pub fn change_size(&mut self, new_rows: usize, new_columns: usize) {
        self.resize(new_rows, new_columns, false);
    }
    fn resize(&mut self, new_rows: usize, new_columns: usize, wrap_again: bool) {
        // Do nothing if this pane hasn't been given a proper size yet
        if new_columns == 0 || new_rows == 0 {
            return;
        }
        self.invalidate_scroll_offset();
        // A pane that only moves is given the size it has. Its program is not told, so it would
        // not set its margins again.
        let size_changed = (new_rows, new_columns) != (self.height, self.width);
        if self.alternate_screen_state.is_some() {
            // in alternate screen we do nothing but log the new size, the program in the terminal
            // is in control now. Until it redraws, or if it never does, its output goes on at a
            // visible cell. Rows and columns that no longer fit stay hidden until the pane grows
            // or scrolls.
            self.height = new_rows;
            self.width = new_columns;
            let cursor = (self.cursor.x, self.cursor.y);
            let unclamped = self.cursor_before_shrink.unwrap_or(cursor);
            (self.cursor.x, self.cursor.y) = unclamped;
            self.cursor.clamp_to(new_rows, new_columns);
            let is_moved = (self.cursor.x, self.cursor.y) != unclamped;
            self.cursor_before_shrink = is_moved.then_some(unclamped);
            self.horizontal_tabstops.widen(new_columns);
            if !self.search_results.needle.is_empty() {
                self.search_results.selections.clear();
                self.search_viewport();
                self.search_results.unset_active_selection_if_nonexistent();
            }
            if size_changed {
                self.set_scroll_region_to_viewport_size();
            }
            self.output_buffer.update_all_lines();
            return;
        }
        self.selection.reset();
        self.finished_selection_text = None;
        self.command_output_flash = None;
        self.character_cell_size_possibly_changed();
        // Without the needle, scrolling does not search. The viewport is searched below.
        let mut search_results = std::mem::take(&mut self.search_results);
        let below_viewport = self.scroll_down_for_resize();
        // The only functional reader of the anchors is the reprojection at the end of this
        // resize. Derive them now, from the pixels, starts and cell height the rewrap is about to
        // change.
        self.kitty_ensure_anchors();
        let unused_rows = self.unused_rows_at_bottom();
        let rewrap = new_columns != self.width || wrap_again;
        let mut rows_from_above = 0;
        if rewrap {
            // Erasing scrollback can leave the viewport starting in a wrapped line. Its
            // visible remainder is now a new line, including for cursor bookkeeping.
            if self.lines_above.is_empty()
                && let Some(first_row) = self.viewport.front_mut()
            {
                first_row.writing(&self.agent_theme.active);
                first_row.is_canonical = true;
            }
            // On alternate screen exit only the restored tab stops still have the primary width.
            let old_columns = self.horizontal_tabstops.columns;
            let position = self.cursor_in_canonical_line(&self.cursor, old_columns);
            let saved_position = self
                .saved_cursor_position
                .as_ref()
                .map(|cursor| self.cursor_in_canonical_line(cursor, old_columns));
            if old_columns != new_columns {
                self.horizontal_tabstops = TabStops::new(new_columns);
            }
            let mut viewport_canonical_lines = vec![];
            let mut cells_from_above = 0;
            for mut row in self.viewport.drain(..) {
                if row.is_canonical {
                    viewport_canonical_lines.push(row);
                } else if let Some(last_line) = viewport_canonical_lines.last_mut() {
                    last_line.append(&mut row);
                } else if let Some(mut first_line_above) = self.lines_above.pop_back() {
                    cells_from_above = first_line_above.columns.len();
                    first_line_above.append(&mut row);
                    viewport_canonical_lines.push(first_line_above);
                }
            }

            let mut new_viewport_rows = vec![];
            for (line_index, mut line) in viewport_canonical_lines.into_iter().enumerate() {
                let mut width_for_cursors = 0;
                let cursors = std::iter::once((position, &mut self.cursor))
                    .chain(saved_position.zip(self.saved_cursor_position.as_mut()));
                for ((index, offset), cursor) in cursors {
                    if index != line_index {
                        continue;
                    }
                    let (y, x) = Self::rewrapped_cursor(&line, new_columns, offset, cursor.x == 0);
                    cursor.y = new_viewport_rows.len() + y;
                    cursor.x = x.min(new_columns);
                    if y > 0 {
                        // One cell in the cursor's row keeps it through the split.
                        width_for_cursors = width_for_cursors.max(offset - x + 1);
                    }
                }

                // Remove unprinted padding before reflow, preserving explicitly printed spaces.
                let mut trim_at = None;
                for (index, character) in line.columns.iter().enumerate() {
                    let is_trimmable_space = character.is_implicit_blank()
                        && matches!(character.styles.background, Some(AnsiCode::Reset) | None)
                        && matches!(line.bg_color, Some(AnsiCode::Reset) | None);

                    if !is_trimmable_space {
                        // we can't trim this character, meaning that if we had a previous
                        // character that we marked as the trim_at point, we need to clear it
                        trim_at = None;
                    } else if trim_at.is_none() {
                        // we CAN trim this character, set the trim_at point only if it's not set
                        // because we want the trim_at point to be the EARLIEST trimmable character
                        trim_at = Some(index);
                    }
                }
                if let Some(trim_at) = trim_at {
                    let excess_width_until_trim_at = line.excess_width_until(trim_at);
                    let width = trim_at + excess_width_until_trim_at;
                    line.truncate(width.max(width_for_cursors));
                }
                // Erasing a whole row leaves it without any cells.
                for _ in line.width_cached()..width_for_cursors {
                    line.push(EMPTY_TERMINAL_CHARACTER);
                }

                let mut canonical_line_parts = line.split_to_rows_of_length(new_columns);
                if cells_from_above > 0 {
                    // The viewport began in this line, the first one.
                    let mut cells = 0;
                    rows_from_above = canonical_line_parts[1..]
                        .iter()
                        .zip(&canonical_line_parts)
                        .take_while(|(_, part)| {
                            cells += part.columns.len();
                            cells <= cells_from_above
                        })
                        .count();
                    cells_from_above = 0;
                }
                new_viewport_rows.append(&mut canonical_line_parts);
            }

            self.viewport = VecDeque::from(new_viewport_rows);

            if rows_from_above > 0 {
                // The part of the first line that was above the viewport goes back there.
                let rows = self.viewport.drain(..rows_from_above).collect();
                bounded_push(
                    &mut self.lines_above,
                    &mut self.sixel_grid,
                    &mut self.kitty.grid,
                    Row::from_rows(rows),
                    new_columns,
                );
            }
        }

        let rows_below = below_viewport.map_or(0, |text| self.rows_of_last_text(text, new_columns));
        let mut rows_added_at_bottom = 0;
        if rewrap || new_rows != self.height {
            let mut rows_removed_at_top = rows_from_above;
            let mut rows_pulled = 0;
            let current_viewport_row_count = self.viewport.len();
            match current_viewport_row_count.cmp(&new_rows) {
                Ordering::Less => {
                    transfer_rows_from_lines_above_to_viewport(
                        &mut self.lines_above,
                        &mut self.viewport,
                        &mut self.sixel_grid,
                        &mut self.kitty.grid,
                        new_rows - current_viewport_row_count,
                        new_columns,
                    );
                    rows_pulled = self
                        .viewport
                        .len()
                        .saturating_sub(current_viewport_row_count);
                    if !self.lines_above.is_empty() {
                        // Scrolling needs a full viewport.
                        rows_added_at_bottom = new_rows as isize - self.viewport.len() as isize;
                        while self.viewport.len() < new_rows {
                            self.viewport.push_back(
                                Row::new()
                                    .canonical()
                                    .with_agent_theme(Some(self.agent_theme.active.clone())),
                            );
                        }
                    }
                },
                Ordering::Greater => {
                    let surplus = current_viewport_row_count - new_rows;
                    let new_cursor_y = self.cursor.y.saturating_sub(rows_from_above);
                    let rows_below_cursor =
                        current_viewport_row_count.saturating_sub(new_cursor_y + 1);
                    let removed_rows = surplus.min(unused_rows).min(rows_below_cursor);
                    self.viewport
                        .truncate(current_viewport_row_count - removed_rows);
                    rows_added_at_bottom = -(removed_rows as isize);
                    let row_count_to_transfer = surplus - removed_rows;
                    rows_removed_at_top += row_count_to_transfer;
                    transfer_rows_from_viewport_to_lines_above(
                        &mut self.viewport,
                        &mut self.lines_above,
                        &mut self.sixel_grid,
                        &mut self.kitty.grid,
                        row_count_to_transfer,
                        new_columns,
                    );
                },
                Ordering::Equal => {},
            }
            // The row of a cursor can be gone: removed as unused below the text, or pushed off
            // the top by text below the cursor.
            for cursor in std::iter::once(&mut self.cursor).chain(&mut self.saved_cursor_position) {
                let y = cursor.y.saturating_sub(rows_removed_at_top) + rows_pulled;
                cursor.y = y.min(new_rows - 1);
            }
        }
        self.kitty_reproject_all_from_anchor();
        // A pane that is scrolled back still ends at the same text. Where a change of the height
        // only adds or removes rows below the text, it still begins at the same text.
        let height_change = new_rows as isize - self.height as isize;
        let at_bottom_for_height =
            rows_added_at_bottom.clamp(height_change.min(0), height_change.max(0));
        let rows_below =
            rows_below.saturating_add_signed(rows_added_at_bottom - at_bottom_for_height);
        self.height = new_rows;
        self.width = new_columns;
        if size_changed {
            self.set_scroll_region_to_viewport_size();
        }
        self.scrollback_buffer_lines = self.recalculate_scrollback_buffer_count();
        if below_viewport.is_some() {
            self.scroll_up_rows(rows_below, false);
        }
        search_results.selections.clear();
        self.search_results = search_results;
        self.search_viewport();
        // If we have thrown out the active element, set it to None
        self.search_results.unset_active_selection_if_nonexistent();
        self.output_buffer.update_all_lines();
    }
    /// Take the size `new_rows` by `new_columns` by keeping the top left of the viewport, as a
    /// viewer cropped to that size sees it. Unlike `change_size` this wraps and joins nothing and
    /// moves no row to or from the scrollback, which is dropped with the rows below the viewport.
    pub fn crop_to_size(&mut self, new_rows: usize, new_columns: usize) {
        if new_columns == 0 || new_rows == 0 {
            return;
        }
        self.lines_above.clear();
        self.lines_below.clear();
        self.is_scrolled = false;
        self.viewport.truncate(new_rows);
        for row in &mut self.viewport {
            row.crop_columns(new_columns);
            row.is_canonical = true;
            row.continues_line = false;
        }
        for cursor in std::iter::once(&mut self.cursor).chain(&mut self.saved_cursor_position) {
            cursor.y = cursor.y.min(new_rows - 1);
            cursor.x = cursor.x.min(new_columns - 1);
        }
        // Every row fits already, so this only updates what depends on the size.
        self.change_size(new_rows, new_columns);
    }
    pub fn as_character_lines(&self) -> Vec<Vec<TerminalCharacter>> {
        // this is only used in the tests
        // it's not part of testing the app, but rather is used to interpret the snapshots created
        // by it
        let mut lines: Vec<Vec<TerminalCharacter>> = self
            .viewport
            .iter()
            .map(|r| {
                let excess_width = r.excess_width();
                let mut line: Vec<TerminalCharacter> = r.columns.iter().cloned().collect();
                // pad line
                line.resize(
                    self.width.saturating_sub(excess_width),
                    EMPTY_TERMINAL_CHARACTER,
                );
                line
            })
            .collect();
        let empty_row = vec![EMPTY_TERMINAL_CHARACTER; self.width];
        for _ in lines.len()..self.height {
            lines.push(empty_row.clone());
        }
        lines
    }
    /// Whether a render paints over text wherever it is, not only under the pointer.
    fn paints_over_text(&self) -> bool {
        !self.search_results.selections.is_empty()
            || !self.selection.is_empty()
            || self.has_always_painted_highlights()
            || self.command_output_flash.is_some()
    }
    /// The rows a shifted render must resend whatever changed, or `None` when the grid holds
    /// state a row shift cannot carry: images, a selection, highlights that are painted wherever
    /// they match, scrollback being viewed, a short viewport, or a synchronized-output frame.
    /// Paint of the last render that is gone by now cannot be carried either.
    /// Hover highlights only paint the logical line under the pointer, so they resend its rows.
    fn rows_that_must_be_resent(&self) -> Option<Vec<usize>> {
        let shiftable = self.sixel_grid.image_coordinates().next().is_none()
            && self.kitty.grid.placement_count() == 0
            && !self.paints_over_text()
            && !self.painted_over_text
            && self.render_lock_deadline.is_none()
            && self.viewport.len() == self.height
            && self.lines_below.is_empty();
        if !shiftable {
            return None;
        }
        Some(
            self.hover_position
                .map(|hover| hover.line().max(0) as usize)
                .into_iter()
                .chain(self.overpainted_rows.iter().copied())
                .chain(self.hover_painted_rows.iter().copied())
                .collect(),
        )
    }
    pub fn read_changes(
        &mut self,
        x_offset: usize,
        y_offset: usize,
    ) -> (
        Vec<CharacterChunk>,
        Vec<SixelImageChunk>,
        Vec<KittyImageChunk>,
    ) {
        self.kitty_refresh_placeholder_placements();
        self.refresh_detected_links();
        let fresh_rows = self.rows_that_must_be_resent();
        self.overpainted_rows.clear();
        let mut changed_character_chunks = self.output_buffer.changed_chunks_in_viewport(
            self.viewport.make_contiguous(),
            self.width,
            self.height,
            x_offset,
            y_offset,
            fresh_rows.as_deref(),
        );
        for chunk in &mut changed_character_chunks {
            chunk.links = Some(self.link_handler.clone());
        }
        let changed_rects = self.output_buffer.changed_rects_in_viewport(self.height);
        if let Some(image_ids_to_reap) = self.sixel_grid.drain_image_ids_to_reap() {
            self.sixel_grid.reap_images(image_ids_to_reap);
        }
        let changed_sixel_image_chunks = self.sixel_grid.changed_sixel_chunks_in_viewport(
            changed_rects,
            self.lines_above.len(),
            self.width,
            x_offset,
            y_offset,
        );
        if self.kitty_settle_placements_below_the_viewport() {
            self.kitty_invalidate_anchors();
        }
        let kitty_image_chunks = self.kitty.grid.viewport_kitty_chunks(
            self.height,
            self.lines_above.len(),
            self.width,
            x_offset,
            y_offset,
        );
        self.output_buffer.consume();

        (
            changed_character_chunks,
            changed_sixel_image_chunks,
            kitty_image_chunks,
        )
    }
    /// The rows of the whole transcript. A scrolled viewport is only a window into it, with newer
    /// rows below.
    fn transcript_rows(&self) -> impl DoubleEndedIterator<Item = &Row> {
        self.lines_above
            .iter()
            .chain(&self.viewport)
            .chain(&self.lines_below)
    }
    /// The screen the program writes to and up to `scrollback_lines_to_serialize` lines above it,
    /// wherever the pane is scrolled to. `Some(0)` is all of the scrollback.
    pub fn serialize(&self, scrollback_lines_to_serialize: Option<usize>) -> Option<String> {
        let mut screen_rows = self.viewport.len();
        if !self.lines_below.is_empty() {
            // A row below the viewport can hold several rows of a wrapped line.
            let mut height = 0;
            screen_rows = self
                .transcript_rows()
                .rev()
                .take_while(|row| {
                    let is_on_screen = height < self.height;
                    height += row.display_height(self.width);
                    is_on_screen
                })
                .count();
        }
        let scrollback = self.transcript_rows().rev().skip(screen_rows);
        let scrollback_rows = match scrollback_lines_to_serialize {
            None => 0,
            Some(0) => scrollback.count(),
            Some(lines) => {
                let mut begun = 0;
                scrollback
                    .take_while(|row| {
                        let is_wanted = begun < lines;
                        begun += usize::from(row.is_canonical);
                        is_wanted
                    })
                    .count()
            },
        };
        let mut rows: Vec<Row> = self
            .transcript_rows()
            .rev()
            .take(screen_rows + scrollback_rows)
            .cloned()
            .collect();
        rows.reverse();
        self.output_buffer
            .serialize(&rows, self.osc8_hyperlinks, None)
            .ok()
    }
    pub fn serialize_handoff(
        &self,
        scrollback: Option<usize>,
        budget: usize,
    ) -> Option<(String, Option<yinz_types::agent::theme::AgentThemeHandoff>)> {
        use yinz_types::agent::theme::{AgentThemeHandoff, HandoffLaunch};
        let first = match scrollback {
            None => self.lines_above.len(),
            Some(0) => 0,
            Some(n) => self.lines_above.len().saturating_sub(n),
        };
        // Carry the rows below a scrolled viewport too, including when there is no agent palette
        // metadata.
        let rows: Vec<_> = self.transcript_rows().skip(first).cloned().collect();
        let serialize_legacy = || {
            self.output_buffer
                .serialize(&rows, self.osc8_hyperlinks, None)
                .ok()
                .map(|c| (crate::agent_theme::fit_legacy_contents(c, budget), None))
        };
        if !self
            .agent_theme
            .palettes
            .iter()
            .any(|p| p.upgrade().is_some_and(|p| p.has_snapshot()))
        {
            return serialize_legacy();
        }
        let mut metadata = AgentThemeHandoff::default();
        // The first entries are live. Equal snapshots from different jobs
        // must keep distinct identities across text replay.
        let mut live = Vec::new();
        if let Some(active) = &self.agent_theme.launch {
            live.push(self.agent_theme.active.clone());
            metadata.active = Some(HandoffLaunch {
                launch_id: active.launch_id.clone(),
                palette: 0,
            });
            metadata.snapshots.push(active.snapshot.clone());
        }
        for (launch, palette) in &self.agent_theme.paused {
            metadata.paused.push(HandoffLaunch {
                launch_id: launch.launch_id.clone(),
                palette: live.len(),
            });
            live.push(palette.clone());
            metadata.snapshots.push(launch.snapshot.clone());
        }
        let mut contents = self
            .output_buffer
            .serialize_handoff(
                &rows,
                self.width,
                self.osc8_hyperlinks,
                &mut metadata,
                &live,
            )
            .ok()?;
        if metadata.snapshots.is_empty() {
            return serialize_legacy();
        }
        // Cut at a serialized row boundary, never in an SGR/OSC or UTF-8 sequence.
        loop {
            let metadata_bytes = serde_json::to_vec(&metadata).ok()?.len();
            if contents.len() + metadata_bytes <= budget {
                return Some((contents, Some(metadata)));
            }
            // Cutting rows also frees associations and historical snapshots.
            // Recheck the smaller table before discarding the newest half.
            let minimum = (contents.len() + metadata_bytes)
                .saturating_sub(budget)
                .min(contents.len() / 2)
                .max(1);
            let Some(cut) = contents
                .match_indices("\n\r")
                .map(|(i, _)| i)
                .find(|i| *i >= minimum)
            else {
                // The live owner table survives every cut. Prefer a budgeted
                // capture of the original rows to dropping the last row too.
                return serialize_legacy();
            };
            metadata.trim_prefix(cut);
            contents = contents[cut..].to_owned();
        }
    }
    fn clear_completed_sixel(&mut self) {
        self.sixel_grid.reap_images(
            self.completed_sixel
                .drain(..)
                .map(|chunk| chunk.sixel_image_id)
                .collect(),
        );
    }
    /// Whether this grid holds any image: a Sixel, a Kitty placement, or a virtual placement,
    /// whose placeholder cells become placements only when the grid renders.
    pub fn has_images(&self) -> bool {
        self.sixel_grid.image_coordinates().next().is_some()
            || self.kitty.grid.placement_count() > 0
            || self.kitty.grid.has_virtual_placements()
    }
    /// Whether the next render can show an image: a Sixel, a Kitty placement, or placeholder
    /// cells, which become placements only when the grid renders. Images that are only in the
    /// scrollback do not count.
    pub fn shows_images(&self) -> bool {
        // Synchronized output keeps the completed frame, and its images, on screen.
        let completed = self.render_lock_deadline.is_some()
            && !(self.completed_sixel.is_empty() && self.completed_kitty.is_empty());
        completed
            || !self
                .sixel_grid
                .image_cell_coordinates_in_viewport(self.height, self.lines_above.len())
                .is_empty()
            || self.kitty.grid.shows_direct_placement(
                self.height,
                self.lines_above.len(),
                self.width,
            )
            || (self.kitty.grid.has_virtual_placements()
                && !self.kitty_placeholder_runs().is_empty())
    }
    pub fn render(
        &mut self,
        content_x: usize,
        content_y: usize,
        style: &Style,
    ) -> Result<Option<RenderedGridFrame>> {
        let forced_repaint = std::mem::take(&mut self.repaint_completed_text);
        self.expire_sync_output(std::time::Instant::now());
        self.deferred_sync_render = self.render_lock_deadline.is_some();
        if self.render_lock_deadline.is_some() {
            if !forced_repaint {
                return Ok(None);
            }
            // Rows replaced outside `read_changes` must not be moved later by a scroll
            // counted against the previous render.
            if self.output_buffer.shifted_up() > 0 {
                self.output_buffer.update_all_lines();
            }
            let chunks = (0..self.height)
                .flat_map(|y| {
                    let mut row = self.completed_text.get(y).cloned().unwrap_or_default();
                    if row.is_empty() {
                        row.push(CharacterChunk::new(vec![], 0, y));
                    }
                    row.retain(|chunk| chunk.x < self.width);
                    for chunk in &mut row {
                        chunk.retain_by_width(self.width.saturating_sub(chunk.x));
                    }
                    if let Some(last) = row.last_mut() {
                        let padding = self.width.saturating_sub(last.x + last.width());
                        last.terminal_characters
                            .extend(std::iter::repeat_n(EMPTY_TERMINAL_CHARACTER, padding));
                    }
                    for chunk in &mut row {
                        chunk.offset(content_x, content_y);
                    }
                    row
                })
                .collect();
            let mut sixel = vec![];
            let mut kitty = vec![];
            if let Some(cell_size) = *self.frame_cell_size.borrow() {
                for mut chunk in self.completed_sixel.iter().copied() {
                    chunk.sixel_image_pixel_width = chunk
                        .sixel_image_pixel_width
                        .min(self.width.saturating_sub(chunk.cell_x) * cell_size.width);
                    chunk.sixel_image_pixel_height = chunk
                        .sixel_image_pixel_height
                        .min(self.height.saturating_sub(chunk.cell_y) * cell_size.height);
                    if chunk.sixel_image_pixel_width == 0 || chunk.sixel_image_pixel_height == 0 {
                        continue;
                    }
                    chunk.cell_x += content_x;
                    chunk.cell_y += content_y;
                    sixel.push(chunk);
                }
                for mut chunk in self.completed_kitty.iter().copied() {
                    chunk.source_px_width = chunk.source_px_width.min(
                        (self.width.saturating_sub(chunk.cell_x) * cell_size.width)
                            .saturating_sub(chunk.cell_offset_x as usize),
                    );
                    chunk.source_px_height = chunk.source_px_height.min(
                        (self.height.saturating_sub(chunk.cell_y) * cell_size.height)
                            .saturating_sub(chunk.cell_offset_y as usize),
                    );
                    if chunk.source_px_width == 0 || chunk.source_px_height == 0 {
                        continue;
                    }
                    chunk.cell_x += content_x;
                    chunk.cell_y += content_y;
                    kitty.push(chunk);
                }
            }
            return Ok(Some((chunks, None, sixel, kitty)));
        }
        Ok(Some(
            self.render_unlocked(content_x, content_y, style, false),
        ))
    }

    fn render_unlocked(
        &mut self,
        content_x: usize,
        content_y: usize,
        style: &Style,
        cache_only: bool,
    ) -> RenderedGridFrame {
        self.kitty.grid.release_completed_frame();
        if let Some(alternate) = self.alternate_screen_state.as_mut() {
            alternate.kitty_grid.release_completed_frame();
        }
        // Retry resizes that could not fit alongside the protected completed frame.
        self.kitty.grid.character_cell_size_possibly_changed();
        let raw_vte_output = String::new();

        let (plugin_highlight_selections, hover_rows) = self.compute_plugin_highlight_selections();
        // The highlight can come or go without its row changing, such as when a program starts
        // tracking the mouse.
        if hover_rows != self.hover_painted_rows {
            for row in self.hover_painted_rows.iter().chain(&hover_rows) {
                self.output_buffer.update_line(*row);
            }
        }

        let (mut character_chunks, sixel_image_chunks, kitty_image_chunks) =
            self.read_changes(content_x, content_y);
        self.hover_painted_rows = hover_rows;
        self.painted_over_text = self.paints_over_text();

        for character_chunk in character_chunks.iter_mut() {
            // Store text and highlights relative to the pane.
            character_chunk.unoffset(content_x, content_y);
            character_chunk.theme_background = self.theme_background();
            character_chunk.add_changed_colors(self.effective_colors());
            // CharacterChunk still carries `Option<AnsiCode>` because
            // `adjust_styles_for_custom_bg_fg` assigns the value into
            // `CharacterStyles.{foreground,background}` (themselves
            // `Option<AnsiCode>`). Re-wrap the narrow RGB at the
            // boundary so the downstream pipeline stays uniform.
            character_chunk.add_pane_defaults(
                self.effective_foreground().map(AnsiCode::RgbCode),
                self.effective_background().map(AnsiCode::RgbCode),
            );
            // An empty selection still has a row, whose search results must show.
            if !self.selection.is_empty() && self.selection.contains_row(character_chunk.y) {
                let background_color = match style.colors.text_selected.background {
                    PaletteColor::Rgb(rgb) => AnsiCode::RgbCode(rgb),
                    PaletteColor::EightBit(col) => AnsiCode::ColorIndex(col),
                };
                let foreground_color = match style.colors.text_selected.base {
                    PaletteColor::Rgb(rgb) => AnsiCode::RgbCode(rgb),
                    PaletteColor::EightBit(col) => AnsiCode::ColorIndex(col),
                };

                character_chunk.add_selection_and_colors(
                    HighlightSelection {
                        selection: self.selection,
                        bg: Some(background_color),
                        fg: Some(foreground_color),
                        bold: false,
                        italic: false,
                        underline: false,
                        layer: HighlightLayer::ActionFeedback,
                    },
                    0,
                    0,
                );
            } else if !self.search_results.selections.is_empty() {
                for res in self.search_results.selections.iter() {
                    if res.contains_row(character_chunk.y) {
                        let (select_background_palette, select_foreground_palette) =
                            if Some(res) == self.search_results.active.as_ref() {
                                (
                                    style.colors.text_unselected.emphasis_0,
                                    style.colors.text_unselected.background,
                                )
                            } else {
                                (
                                    style.colors.text_unselected.emphasis_2,
                                    style.colors.text_unselected.background,
                                )
                            };
                        let background_color = match select_background_palette {
                            PaletteColor::Rgb(rgb) => AnsiCode::RgbCode(rgb),
                            PaletteColor::EightBit(col) => AnsiCode::ColorIndex(col),
                        };
                        let foreground_color = match select_foreground_palette {
                            PaletteColor::Rgb(rgb) => AnsiCode::RgbCode(rgb),
                            PaletteColor::EightBit(col) => AnsiCode::ColorIndex(col),
                        };
                        character_chunk.add_selection_and_colors(
                            HighlightSelection {
                                selection: *res,
                                bg: Some(background_color),
                                fg: Some(foreground_color),
                                bold: false,
                                italic: false,
                                underline: false,
                                layer: HighlightLayer::ActionFeedback,
                            },
                            0,
                            0,
                        );
                    }
                }
            }
            if let Some(command_output_flash) = self.command_output_flash
                && command_output_flash.contains_row(character_chunk.y)
            {
                let foreground_color = match style.colors.text_unselected.emphasis_0 {
                    PaletteColor::Rgb(rgb) => AnsiCode::RgbCode(rgb),
                    PaletteColor::EightBit(col) => AnsiCode::ColorIndex(col),
                };
                character_chunk.add_selection_and_colors(
                    HighlightSelection {
                        selection: command_output_flash,
                        bg: None,
                        fg: Some(foreground_color),
                        bold: false,
                        italic: false,
                        underline: false,
                        layer: HighlightLayer::ActionFeedback,
                    },
                    0,
                    0,
                );
            }
            // Apply pre-computed plugin highlight selections to this chunk.
            for hs in &plugin_highlight_selections {
                if hs.selection.contains_row(character_chunk.y) {
                    character_chunk.add_selection_and_colors(*hs, 0, 0);
                }
            }
        }
        self.clear_completed_sixel();
        // Sixel damage is incremental, but a forced repaint needs every visible image.
        self.completed_sixel = self
            .sixel_grid
            .changed_sixel_chunks_in_viewport(
                HashMap::from([(0, self.height)]),
                self.lines_above.len(),
                self.width,
                0,
                0,
            )
            .into_iter()
            .filter_map(|mut chunk| {
                chunk.sixel_image_id = self
                    .sixel_grid
                    .sixel_image_store
                    .borrow_mut()
                    .retain_image(chunk.sixel_image_id)?;
                Some(chunk)
            })
            .collect();
        self.completed_kitty = kitty_image_chunks
            .iter()
            .map(|chunk| {
                let mut chunk = *chunk;
                chunk.cell_x -= content_x;
                chunk.cell_y -= content_y;
                chunk
            })
            .collect();
        // Only a finished update owed to viewers supplies a cursor during the next lock.
        self.completed_cursor = if cache_only {
            self.frame_cursor()
        } else {
            None
        };
        // OutputBuffer emits complete rows. Cache all palette spans of each changed row.
        self.completed_text.resize_with(self.height, Vec::new);
        character_chunks = character_chunks
            .into_iter()
            .flat_map(|chunk| {
                let y = chunk.y;
                let mut chunks = match self.viewport.get(y) {
                    Some(row) => row.split_palette_chunks(chunk),
                    None => vec![chunk],
                };
                let rendered = if cache_only {
                    Vec::new()
                } else {
                    chunks.clone()
                };
                // Viewers have moved their rows by then: a repaint must not do it again.
                for completed in &mut chunks {
                    completed.row_shift = None;
                }
                self.completed_text[y] = chunks;
                rendered
            })
            .collect();
        for chunk in &mut character_chunks {
            chunk.offset(content_x, content_y);
        }
        (
            character_chunks,
            Some(raw_vte_output),
            sixel_image_chunks,
            kitty_image_chunks,
        )
    }
    /// The cursor for the rows a pane can present, never the one drawing an unfinished update.
    pub fn frame_cursor(&self) -> Option<FrameCursor> {
        if self.render_lock_deadline.is_some() {
            return self
                .completed_cursor
                .filter(|c| c.x < self.width && c.y < self.height);
        }
        let (x, y, visible) = match self.cursor_coordinates() {
            Some((x, y, visible)) => (x, y, Some(visible)),
            None => {
                let (x, y) = self.selection_cursor_coordinates()?;
                (x.min(self.width.checked_sub(1)?), y, None)
            },
        };
        Some(FrameCursor {
            x,
            y,
            visible,
            shape: self.cursor_shape(),
        })
    }
    /// First column and glyph at a cell of the same frame as the cursor.
    pub fn frame_cell(&self, x: usize, y: usize) -> Option<(usize, &TerminalCharacter)> {
        if self.render_lock_deadline.is_some() {
            let chunk = self
                .completed_text
                .get(y)?
                .iter()
                .rev()
                .find(|chunk| chunk.x <= x)?;
            let (index, inside) = chunk.prefix_by_width(x - chunk.x);
            return Some((x - inside, chunk.terminal_characters.get(index)?));
        }
        let row = self.viewport.get(y)?;
        let (index, start) = row.character_index_and_start_column(x);
        Some((start, row.columns.get(index)?))
    }
    /// Returns the cursor position and whether it is visible.
    /// The position is returned unconditionally (as long as the cursor is within
    /// bounds) so that the host terminal can position the cursor for IME even
    /// when the app has hidden it. The bool is true when the cursor is visible.
    pub fn cursor_coordinates(&self) -> Option<(usize, usize, bool)> {
        if let Some((x, y)) = self.text_selection_cursor() {
            // in a keyboard selection the cursor marks the end being moved, so that swapping
            // the ends is visible before the next movement key
            return Some((x, y, true));
        }
        let x = if self.disable_linewrap && self.cursor.x == self.width {
            self.cursor_column()
        } else {
            self.cursor.x
        };
        if x >= self.width || self.cursor.y >= self.height {
            None
        } else {
            Some((x, self.cursor.y, !self.cursor_is_hidden))
        }
    }
    /// While a keyboard selection is live, the cell of the end being moved - `None` otherwise.
    /// Panes render their cursor here so that swapping the ends is visible right away.
    pub fn text_selection_cursor(&self) -> Option<(usize, usize)> {
        if !self.text_selection_active {
            return None;
        }
        let end = self.selection.end;
        if end.line.get() < 0 || end.line.get() >= self.height as isize || self.width == 0 {
            return None;
        }
        let column = end.column.get().min(self.width.saturating_sub(1));
        Some((column, end.line.get() as usize))
    }
    pub fn selection_cursor_coordinates(&self) -> Option<(usize, usize)> {
        if self.cursor.x > self.width || self.cursor.y >= self.height {
            None
        } else {
            Some((self.cursor.x, self.cursor.y))
        }
    }
    /// Whether synchronized output is holding renders back.
    pub fn is_mid_frame(&self) -> bool {
        self.is_mid_frame_at(std::time::Instant::now())
    }
    fn is_mid_frame_at(&self, now: std::time::Instant) -> bool {
        self.render_lock_deadline
            .is_some_and(|deadline| now < deadline)
    }
    /// Whether output cleared the whole screen or switched to the other one since the last call.
    /// The program is then likely to be in the middle of a redraw. Synchronized output does not
    /// count: it says itself when the redraw is complete.
    pub fn take_screen_replaced(&mut self) -> bool {
        std::mem::take(&mut self.screen_replaced)
    }
    /// A complete graphics command can be shown after a short quiet period.
    /// Keep the signal until synchronized output releases the whole frame.
    pub fn take_image_update(&mut self) -> bool {
        if self.image_updated && !self.is_mid_frame() {
            self.image_updated = false;
            return true;
        }
        false
    }
    fn note_screen_replaced(&mut self) {
        self.screen_replaced |= !self.is_mid_frame();
    }
    /// When the synchronized-output lock lapses, if one is held. The screen wakes up then, so a
    /// pane whose application never ends its frame repaints without waiting for more output.
    pub fn sync_output_deadline(&self) -> Option<std::time::Instant> {
        self.render_lock_deadline
    }
    /// A parked pane only needs a wakeup if it still owns a provisional text capture.
    pub fn provisional_text_deadline(&self) -> Option<std::time::Instant> {
        self.provisional_text.as_ref()?;
        self.render_lock_deadline
    }
    /// Return the capture's budget charge without changing live rendering state.
    pub fn expire_provisional_text(&mut self, now: std::time::Instant) {
        if self
            .provisional_text_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            self.provisional_text = None;
        }
    }
    /// Releases a synchronized-output lock that lapsed by `now`, as if the frame had ended.
    /// Returns true if it did; the grid is then marked for rendering.
    pub fn expire_sync_output(&mut self, now: std::time::Instant) -> bool {
        if self.render_lock_deadline.is_none() || self.is_mid_frame_at(now) {
            return false;
        }
        self.unlock_renders();
        self.should_render = true;
        true
    }
    /// Clears all buffers with text for a current screen
    pub fn clear_screen(&mut self) {
        if self.alternate_screen_state.is_some() {
            log::warn!("Tried to clear pane with alternate_screen_state");
            return;
        }
        self.clear_screen_buffers();
        self.mark_for_rerender();
    }
    /// Dumps the viewport, or all retained lines including those below a scrolled viewport.
    pub fn dump_screen(&self, full: bool) -> String {
        if !full {
            return dump_screen(self.viewport.iter());
        }
        dump_screen(
            self.lines_above
                .iter()
                .chain(&self.viewport)
                .chain(&self.lines_below),
        )
    }
    /// Dumps the viewport or all retained lines, with ANSI styling.
    pub fn dump_screen_with_ansi(&self, full: bool) -> String {
        if !full {
            return dump_screen_with_ansi(self.viewport.iter());
        }
        dump_screen_with_ansi(
            self.lines_above
                .iter()
                .chain(&self.viewport)
                .chain(&self.lines_below),
        )
    }
    pub fn move_viewport_up(&mut self, count: usize) {
        self.scroll_up_rows(count, false);
        self.output_buffer.update_all_lines();
    }
    pub fn move_viewport_down(&mut self, count: usize) {
        self.scroll_down_rows(count, false);
        self.output_buffer.update_all_lines();
    }
    pub fn reset_viewport(&mut self) {
        let should_clear_output_buffer = self.is_scrolled;
        if self.is_scrolled {
            // Stops at the bottom, where scrolling down clears is_scrolled. No limit on the lines
            // of the scrollback bounds the rows that they take in a narrow pane.
            self.scroll_down_rows(usize::MAX, false);
        }
        if should_clear_output_buffer {
            self.output_buffer.update_all_lines();
        }
    }
    /// `count`, up to the number of rows from `top` to the bottom of the scroll region. A larger
    /// one, which a program may send, has no more rows to move. It would only take long and push
    /// the history out with blank lines.
    fn rows_to_move(&self, count: usize, top: usize) -> usize {
        count.min((self.scroll_region.1 + 1).saturating_sub(top))
    }
    /// `count`, up to the number of columns from the cursor to the right margin.
    fn columns_to_change(&self, count: usize) -> usize {
        count.min(self.width.saturating_sub(self.cursor.x))
    }
    pub fn rotate_scroll_region_up(&mut self, count: usize) {
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        let count = self.rows_to_move(count, scroll_region_top);
        self.pad_lines_until(scroll_region_bottom, EMPTY_TERMINAL_CHARACTER);
        for _ in 0..count {
            let mut pad_character = EMPTY_TERMINAL_CHARACTER;
            pad_character.styles = self.cursor.pending_styles.clone();
            let columns = VecDeque::from(vec![pad_character; self.width]);
            self.scroll_region_content_down(
                scroll_region_top,
                scroll_region_bottom,
                Row::from_columns(columns)
                    .canonical()
                    .with_agent_theme(Some(self.agent_theme.active.clone())),
            );
        }
        self.output_buffer
            .update_lines(scroll_region_top, scroll_region_bottom);
    }
    pub fn rotate_scroll_region_down(&mut self, count: usize) {
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        let count = self.rows_to_move(count, scroll_region_top);
        self.pad_lines_until(scroll_region_bottom, EMPTY_TERMINAL_CHARACTER);
        let mut pad_character = EMPTY_TERMINAL_CHARACTER;
        pad_character.styles = self.cursor.pending_styles.clone();
        for _ in 0..count {
            let columns = VecDeque::from(vec![pad_character.clone(); self.width]);
            self.scroll_region_content_up(
                scroll_region_top,
                scroll_region_top,
                scroll_region_bottom,
                Row::from_columns(columns)
                    .canonical()
                    .with_agent_theme(Some(self.agent_theme.active.clone())),
            );
        }
        self.output_buffer
            .update_lines(scroll_region_top, scroll_region_bottom);
    }
    pub fn fill_viewport(&mut self, character: TerminalCharacter) {
        if self.alternate_screen_state.is_some() {
            self.viewport.clear();
        } else {
            self.transfer_rows_to_lines_above(self.viewport.len())
        };

        for _ in 0..self.height {
            let columns = VecDeque::from(vec![character.clone(); self.width]);
            self.viewport.push_back(
                Row::from_columns(columns)
                    .canonical()
                    .with_agent_theme(Some(self.agent_theme.active.clone()))
                    .with_bg_color(
                        character
                            .styles
                            .background
                            .filter(|bg| *bg != AnsiCode::Reset),
                    ),
            );
        }
        self.output_buffer.update_all_lines();
    }
    /// The program cleared the whole screen.
    fn note_screen_begins(&mut self) {
        self.start_line_at(0);
        if let Some(row) = self.viewport.front_mut() {
            row.begins_screen = true;
        }
    }
    fn scroll_region_content_down(&mut self, at: usize, region_bottom: usize, new_row: Row) {
        // Restoring a saved cursor on the alternate screen can leave the scroll
        // margin below the last materialized row when reverse index reaches it.
        self.pad_lines_until(at, EMPTY_TERMINAL_CHARACTER);
        // Wrapped matches can change on either side of the moved rows, in both the old
        // and new logical lines. Ordinary scrolling still invalidates only its range.
        if !self.plugin_highlights.is_empty() {
            self.mark_logical_line_dirty(at);
            self.mark_logical_line_dirty(region_bottom);
        }
        let before = self.kitty_row_snapshot();
        if region_bottom < self.viewport.len() {
            self.viewport.remove(region_bottom);
        }
        self.viewport.insert(at, new_row);
        if !self.plugin_highlights.is_empty() {
            self.mark_logical_line_dirty(at);
            self.mark_logical_line_dirty(region_bottom);
        }
        self.kitty_region_scroll(at, region_bottom, -1, before, false);
        self.end_urls_above(at + 1);
        self.end_urls_above(region_bottom + 1);
        self.row_entry = RowEntry::Shifted;
    }
    fn scroll_region_content_up(
        &mut self,
        at: usize,
        region_top: usize,
        region_bottom: usize,
        new_row: Row,
    ) {
        if !self.plugin_highlights.is_empty() {
            self.mark_logical_line_dirty(at);
            self.mark_logical_line_dirty(region_bottom);
        }
        let before = self.kitty_row_snapshot();
        let into_scrollback = if at == 0
            && region_top == 0
            && self.alternate_screen_state.is_none()
            && !self.viewport.is_empty()
        {
            self.transfer_rows_to_lines_above(1);
            let old_selection = self.selection;
            let old_command_output_flash = self.command_output_flash;
            self.selection.move_up(1);
            if let Some(command_output_flash) = self.command_output_flash.as_mut() {
                command_output_flash.move_up(1);
            }
            // Highlights can move outside a partial scroll region, whose rows alone are
            // invalidated by CSI S and CSI M.
            let current_selection = self.selection;
            if !old_selection.is_empty() || !current_selection.is_empty() {
                self.update_selected_lines(&old_selection, &current_selection);
            }
            if let (Some(old_flash), Some(current_flash)) =
                (old_command_output_flash, self.command_output_flash)
            {
                self.update_selected_lines(&old_flash, &current_flash);
            }
            true
        } else {
            if at < self.viewport.len() {
                self.viewport.remove(at);
            }
            false
        };
        if self.viewport.len() >= region_bottom {
            self.viewport.insert(region_bottom, new_row);
        } else {
            self.viewport.push_back(new_row);
        }
        if !self.plugin_highlights.is_empty() {
            self.mark_logical_line_dirty(at);
            self.mark_logical_line_dirty(region_bottom);
        }
        self.kitty_region_scroll(at, region_bottom, 1, before, into_scrollback);
        // A row that is first on the screen can go on from the scrollback.
        if at > 0 {
            self.end_urls_above(at);
        }
        self.end_urls_above(region_bottom + 1);
        self.row_entry = RowEntry::Shifted;
    }
    fn scroll_region_up_at_bottom(&mut self, new_row: Row) {
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        if scroll_region_top >= self.viewport.len() {
            return;
        }
        if scroll_region_bottom == self.height.saturating_sub(1) && scroll_region_top == 0 {
            if self.alternate_screen_state.is_none() {
                self.transfer_rows_to_lines_above(1);
            } else {
                // Rows that a smaller pane hides must not scroll into view.
                self.viewport.truncate(self.height);
                self.viewport.pop_front();
            }
            self.viewport.push_back(new_row);
            self.selection.move_up(1);
            if let Some(command_output_flash) = self.command_output_flash.as_mut() {
                command_output_flash.move_up(1);
            }
            // Native viewers can move the whole viewport's rows instead of receiving them.
            if self.viewport.len() == self.height && self.lines_below.is_empty() {
                self.output_buffer.note_scroll_up(self.height);
            } else {
                self.output_buffer.update_all_lines();
            }
        } else {
            self.scroll_region_content_up(
                scroll_region_top,
                scroll_region_top,
                scroll_region_bottom,
                new_row,
            );
            self.output_buffer.update_all_lines();
        }
    }
    /// Add a line feed and report whether it scrolled the grid.
    pub fn add_canonical_line(&mut self) -> bool {
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        let entry = if self.is_at_printed_edge() || self.returned_from_printed_edge() {
            RowEntry::FromEdge {
                line_feed: true,
                repainting: false,
            }
        } else {
            RowEntry::Moved
        };
        if self.prompt_row == PromptRow::Blank {
            self.join_text_printed_over_prompt();
        }
        self.cursor.x = self.cursor_column();
        let scrolled = self.feed_line(scroll_region_top, scroll_region_bottom);
        self.enter_row(entry);
        scrolled
    }
    #[inline]
    fn feed_line(&mut self, scroll_region_top: usize, scroll_region_bottom: usize) -> bool {
        if self.cursor.y == scroll_region_bottom {
            if scroll_region_top >= self.viewport.len() {
                return false;
            }
            let scroll_bg = self.cursor.pending_styles.background;
            let mut new_row = Row::new()
                .canonical()
                .with_bg_color(scroll_bg)
                .with_agent_theme(Some(self.agent_theme.active.clone()));
            // Fixed-width logs can skip both geometric growth and a later scrollback shrink.
            if scroll_region_bottom > scroll_region_top
                && let Some(last) = self.viewport.get(scroll_region_bottom)
                && (5..=256).contains(&last.len())
                && last.len() == self.viewport[scroll_region_bottom - 1].len()
            {
                new_row.columns.reserve_exact(last.len());
            }
            self.scroll_region_up_at_bottom(new_row);
            self.kitty_invalidate_anchors();
            return true;
        }
        if self.viewport.len() <= self.cursor.y + 1 {
            // Nothing scrolls here (the cursor is above the scroll region's bottom), so this
            // is a plain cursor move onto a screen row the sparse viewport had not
            // materialised yet. A linefeed that does not scroll paints nothing: the pending
            // background belongs to the scroll branch above and to the erase handlers.
            let new_row = Row::new().canonical();
            self.viewport.push_back(new_row);
        }
        if self.cursor.y == self.height.saturating_sub(1) {
            self.output_buffer.update_all_lines();
        } else {
            self.cursor.y += 1;
            self.output_buffer.update_line(self.cursor.y);
        }
        false
    }
    pub fn move_cursor_to_beginning_of_line(&mut self) {
        self.is_filling_reversed_row = false;
        if self.cursor.y + 1 == self.height && self.prompt_row != PromptRow::Blank {
            self.prompt_row = PromptRow::Returned {
                after_positioned: self.prompt_row == PromptRow::Positioned && self.cursor.x == 0,
            };
        }
        // A terminal driver can send more than one carriage return before a line feed.
        if self.cursor.x > 0 {
            self.returned_from_edge_of = self.is_at_printed_edge().then_some(self.cursor.y);
            self.row_entry = match self.row_entry {
                // Shells make the terminal wrap with a space, which they then print over.
                RowEntry::Wrapped
                    if self.cursor.x == 1
                        && (!self.may_show_status_line()
                            || self.starts_with_space(self.cursor.y)) =>
                {
                    RowEntry::Wrapped
                },
                RowEntry::Settled | RowEntry::Wrapped | RowEntry::Returned { .. }
                    if self.may_show_status_line() =>
                {
                    RowEntry::Returned { repainting: false }
                },
                RowEntry::Positioned { .. } => RowEntry::Positioned { home: false },
                // The line feed came first.
                entry @ RowEntry::FromEdge {
                    repainting: false, ..
                } => entry,
                _ => RowEntry::Moved,
            };
        }
        self.cursor.x = 0;
    }
    /// Whether text printed over a row can be a status line that takes the place of another.
    /// Shells print over rows in the same way when they edit a wrapped line, and ask for
    /// bracketed paste while they do.
    fn may_show_status_line(&self) -> bool {
        self.alternate_screen_state.is_none() && !self.bracketed_paste_mode
    }
    fn starts_with_space(&self, y: usize) -> bool {
        let first = self.viewport.get(y).and_then(|row| row.columns.front());
        first.is_some_and(|cell| cell.character == ' ')
    }
    /// The cursor's row was erased from its start on, or all of it was.
    fn row_erased_from_start(&mut self) {
        if self.row_entry == RowEntry::Moved && self.may_show_status_line() {
            self.row_entry = RowEntry::Returned { repainting: false };
        }
    }
    fn enter_row(&mut self, entry: RowEntry) {
        self.row_entry = entry;
        self.returned_from_edge_of = None;
        self.is_filling_reversed_row = false;
        self.prompt_row = PromptRow::Other;
    }
    /// Whether the cursor is where printing at the right edge of its row left it.
    fn is_at_printed_edge(&self) -> bool {
        self.cursor.x >= self.width
            && !matches!(
                self.row_entry,
                RowEntry::Moved | RowEntry::Shifted | RowEntry::Reversed
            )
    }
    /// Whether only a carriage return followed the text at the right edge of the cursor's row.
    fn returned_from_printed_edge(&self) -> bool {
        self.cursor.x == 0
            && self.returned_from_edge_of == Some(self.cursor.y)
            && !matches!(self.row_entry, RowEntry::Shifted | RowEntry::Reversed)
    }
    /// `printed` was printed at column `x` of a row the cursor has just come to, where the pane
    /// showed `shown` before.
    #[cold]
    fn row_printed_after_entry(&mut self, x: usize, shown: char, printed: char) {
        let changed = shown != printed;
        self.returned_from_edge_of = None;
        let is_alternate = self.alternate_screen_state.is_some();
        let y = self.cursor.y;
        let entry = std::mem::replace(&mut self.row_entry, RowEntry::Settled);
        match entry {
            // Applications also repaint the rows of a line the terminal wrapped with line feeds.
            // The same text says nothing new about where its lines end.
            RowEntry::FromEdge {
                line_feed,
                repainting,
            } if (x == 0 || repainting) && !changed => {
                self.row_entry = RowEntry::FromEdge {
                    line_feed,
                    repainting: true,
                };
            },
            RowEntry::FromEdge {
                line_feed,
                repainting,
            } if x == 0 || repainting => {
                if line_feed || !is_alternate {
                    self.start_line_at(y);
                } else if let Some(row) = self.viewport.get_mut(y) {
                    row.continues_url = Some(true);
                }
            },
            RowEntry::Positioned { .. } if x == 0 && changed => self.start_line_at(y),
            // On the primary screen this can be a shell that edits a wrapped line.
            RowEntry::Moved if x == 0 && changed && is_alternate => self.start_line_at(y),
            RowEntry::Returned { repainting } if x == 0 || repainting => {
                if !changed {
                    self.row_entry = RowEntry::Returned { repainting: true };
                } else if (x == 0 || shown != ' ')
                    && !self.line_goes_on_over_prompt()
                    && self.url_reaches_end_of_row_above(y)
                {
                    // Without a URL, the row stays a part of the line that was wrapped into it.
                    self.start_line_at(y);
                }
            },
            RowEntry::Reversed => self.is_filling_reversed_row = x == 0 && is_alternate,
            _ => {},
        }
    }
    /// The cursor leaves the printed right edge of its row for another position. less scrolls
    /// back by printing rows from the bottom up, each at the top of the screen. It ends a line
    /// with a line feed also when the line just fits, so without one the line goes on in the row
    /// below. curses programs leave a line that just fits in the same way, so the rows are joined
    /// only once [`Grid::prompt_row_erased`] tells that this is less.
    fn edge_left_without_line_feed(&mut self) {
        if self.is_filling_reversed_row
            && let Some(row) = self.viewport.get_mut(self.cursor.y)
        {
            row.edge = RowEdge::LeftAfterReverseIndex;
        }
    }
    /// The cursor's row was erased from its start on.
    fn prompt_row_erased(&mut self) {
        let PromptRow::Returned { after_positioned } = self.prompt_row else {
            return;
        };
        self.prompt_row = PromptRow::Blank;
        if !after_positioned {
            return;
        }
        // less has scrolled back and is about to print its prompt.
        for y in 0..self.cursor.y.min(self.viewport.len()) {
            if self.viewport[y].edge != RowEdge::LeftAfterReverseIndex {
                continue;
            }
            self.viewport[y].edge = RowEdge::GoesOn;
            let below = y + 1;
            if below < self.cursor.y {
                self.viewport[below].continues_url = Some(true);
                self.output_buffer.update_line(below);
            }
        }
    }
    /// A backspace is about to move the cursor. less makes the terminal wrap a line that goes on
    /// with a space that it takes back. In the last row its prompt can come next, so the text
    /// there belongs to the line only once [`Grid::join_text_printed_over_prompt`] tells so.
    fn wrapping_space_taken_back(&mut self) {
        let y = self.cursor.y;
        if self.row_entry != RowEntry::Wrapped || self.cursor.x != 1 || !self.starts_with_space(y) {
            return;
        }
        if let Some(above) = y.checked_sub(1) {
            if self.prompt_row == PromptRow::Overflowed {
                self.join_to_row_above(above);
            }
            self.viewport[above].edge = RowEdge::GoesOn;
        }
        if y + 1 == self.height && self.scroll_region == (0, y) {
            self.viewport[y].continues_url = Some(false);
            self.prompt_row = PromptRow::Blank;
            self.output_buffer.update_line(y);
        }
    }
    /// The program left the application key modes, as less does right after it erased its prompt to
    /// exit. The rest of the line above will not come: what is printed here next is another
    /// program's, such as a shell's prompt.
    pub(super) fn keypad_mode_left(&mut self) {
        let y = self.cursor.y;
        if self.prompt_row != PromptRow::Blank
            || self.cursor.x != 0
            || self
                .viewport
                .get(y)
                .is_some_and(|row| row.columns.iter().any(|cell| cell.character != ' '))
        {
            return;
        }
        self.prompt_row = PromptRow::Other;
        if let Some(above) = y
            .checked_sub(1)
            .and_then(|above| self.viewport.get_mut(above))
        {
            above.edge = RowEdge::Unknown;
        }
        self.start_line_at(y);
    }
    /// Whether the cursor is in a [`PromptRow::Blank`] row below a line that goes on, so that text
    /// printed there can be the rest of that line.
    fn line_goes_on_over_prompt(&self) -> bool {
        let y = self.cursor.y;
        self.prompt_row == PromptRow::Blank
            && self.scroll_region == (0, self.height.saturating_sub(1))
            && y + 1 == self.height
            && y.checked_sub(1)
                .and_then(|above| self.viewport.get(above))
                .is_some_and(|above| above.edge == RowEdge::GoesOn)
    }
    /// A line feed takes the cursor from its [`PromptRow::Blank`] row to the next one. If a pager
    /// printed text there in place of its prompt, that is the rest of the line above, unless that
    /// line had ended. The prompt itself never scrolls up, so before this the text could have been
    /// another prompt.
    #[cold]
    fn join_text_printed_over_prompt(&mut self) {
        if !self.line_goes_on_over_prompt() {
            return;
        }
        let y = self.cursor.y;
        if self.shows_skipped_text(y) {
            self.start_line_at(y);
        } else {
            self.join_to_row_above(y);
        }
    }
    /// The terminal is about to wrap text out of its [`PromptRow::Blank`] row. Returns whether that
    /// text can still turn out to be the rest of the line above. Until then it is a line of its own.
    #[cold]
    fn overflow_prompt_row(&mut self) -> bool {
        if !self.line_goes_on_over_prompt() {
            return false;
        }
        let y = self.cursor.y;
        let can_go_on = !self.shows_skipped_text(y)
            && (self.alternate_screen_state.is_some() || !self.viewport[y].is_canonical);
        self.start_line_at(y);
        can_go_on
    }
    fn shows_skipped_text(&self, y: usize) -> bool {
        self.viewport.get(y).is_some_and(|row| {
            let text = row.columns.iter().map(|cell| cell.character);
            text.take(LESS_SKIPPED_TEXT.len())
                .eq(LESS_SKIPPED_TEXT.chars())
        })
    }
    /// The viewport row `y`, which a pager printed over its prompt, is the rest of the line above.
    fn join_to_row_above(&mut self, y: usize) {
        let is_alternate = self.alternate_screen_state.is_some();
        if let Some(row) = self.viewport.get_mut(y) {
            // On the primary screen only a wrap by the terminal joins rows.
            row.continues_url = is_alternate.then_some(true);
            if !is_alternate && self.prompt_row == PromptRow::Overflowed {
                row.is_canonical = false;
                row.continues_line = false;
                self.kitty_invalidate_anchors();
            }
            self.output_buffer.update_line(y);
        }
    }
    /// The viewport row `y` came to be below another one than before.
    fn end_urls_above(&mut self, y: usize) {
        if let Some(above) = y
            .checked_sub(1)
            .and_then(|above| self.viewport.get_mut(above))
        {
            above.edge = RowEdge::Unknown;
        }
        if let Some(row) = self.viewport.get_mut(y)
            && (!row.starts_line() || row.continues_url.is_some())
        {
            row.continues_url = Some(false);
        }
    }
    /// The viewport row `y` starts a line of its own.
    fn start_line_at(&mut self, y: usize) {
        if self
            .viewport
            .get(y)
            .is_none_or(|row| row.starts_line() && row.continues_url.is_none())
        {
            return;
        }
        if !self.plugin_highlights.is_empty() {
            self.mark_logical_line_dirty(y);
        }
        let row = &mut self.viewport[y];
        row.is_canonical = true;
        row.continues_line = false;
        row.continues_url = None;
        self.output_buffer.update_line(y);
        self.kitty_invalidate_anchors();
    }
    pub fn add_character_at_cursor_position(
        &mut self,
        terminal_character: TerminalCharacter,
        should_insert_character: bool,
    ) {
        // this function assumes the current line has enough room for terminal_character (that its
        // width has been checked beforehand)
        match self.viewport.get_mut(self.cursor.y) {
            Some(row) => {
                row.writing(&self.agent_theme.active);
                if self.insert_mode || should_insert_character {
                    row.insert_character_at(terminal_character, self.cursor.x);
                    if row.width() > self.width {
                        row.truncate(self.width);
                    }
                } else {
                    row.add_character_at(terminal_character, self.cursor.x);
                }
                if let Some(character_cell_size) = *self.character_cell_size.borrow() {
                    let scrollback_size_in_pixels =
                        self.lines_above.len() * character_cell_size.height;
                    let absolute_x_in_pixels = self.cursor.x * character_cell_size.width;
                    let absolute_y_in_pixels =
                        scrollback_size_in_pixels + (self.cursor.y * character_cell_size.height);
                    let rect_to_cut_out = PixelRect {
                        x: absolute_x_in_pixels,
                        y: absolute_y_in_pixels as isize,
                        width: character_cell_size.width,
                        height: character_cell_size.height,
                    };
                    if let Some(images_to_cut_out) =
                        self.sixel_grid.cut_off_rect_from_images(rect_to_cut_out)
                    {
                        for (image_id, rect_in_image_to_cut_out) in images_to_cut_out {
                            self.sixel_grid
                                .remove_pixels_from_image(image_id, rect_in_image_to_cut_out);
                        }
                    }
                }
                self.output_buffer.update_line(self.cursor.y);
            },
            None => {
                // pad lines until cursor if they do not exist
                for _ in self.viewport.len()..self.cursor.y {
                    self.viewport.push_back(Row::new().canonical());
                }
                let mut new_row = Row::new().canonical();
                new_row.writing(&self.agent_theme.active);
                new_row.add_character_at(terminal_character, self.cursor.x);
                self.viewport.push_back(new_row);
                self.output_buffer.update_line(self.cursor.y);
            },
        }
    }
    pub fn add_character(&mut self, terminal_character: TerminalCharacter) {
        let character_width = terminal_character.width();
        if character_width == 0 {
            self.add_zero_width_character(terminal_character.character);
            return;
        }
        if self.cursor.x + character_width > self.width {
            if self.disable_linewrap {
                // Continue overwriting the last cell. A wide character that
                // cannot fit there still has nowhere to go.
                if character_width != 1 || self.width == 0 {
                    return;
                }
                self.cursor.x = self.width - 1;
            } else {
                self.line_wrap();
            }
        }
        if matches!(self.row_entry, RowEntry::Settled | RowEntry::Wrapped) {
            self.add_character_at_cursor_position(terminal_character, false);
        } else {
            let (x, y) = (self.cursor.x, self.cursor.y);
            let shown = self.viewport.get_mut(y).and_then(|row| {
                let index = row.cell_index_at_column(x)?;
                Some(row.columns[index].character)
            });
            let printed = terminal_character.character;
            self.add_character_at_cursor_position(terminal_character, false);
            self.row_printed_after_entry(x, shown.unwrap_or(' '), printed);
        }
        // Only printing can leave a wrap pending one past the right margin.
        self.cursor.x = (self.cursor.x + character_width).min(self.width);
        if self.cursor.x >= self.width {
            self.set_row_edge(RowEdge::Unknown);
        }
    }
    /// The program printed the cursor's row up to the cursor, which is at the right edge.
    fn set_row_edge(&mut self, edge: RowEdge) {
        let is_alternate = self.alternate_screen_state.is_some();
        if let Some(row) = self.viewport.get_mut(self.cursor.y) {
            row.edge = edge;
            // The primary screen wraps its rows again when the width changes.
            row.printed_width = u32::try_from(self.cursor.x)
                .ok()
                .filter(|_| is_alternate)
                .and_then(NonZeroU32::new);
        }
    }
    /// A zero-width code point belongs to the cell before it rather than to a cell of its own.
    ///
    /// The row/column diacritics of a kitty unicode placeholder come first: they are zero width
    /// by construction and carry the position of the cell before them inside its image. Spec,
    /// "Unicode placeholders": "the row and column of the image can be specified using
    /// diacritics". Otherwise combining marks, joiners and variation selectors (everything
    /// zero width from U+0300 on, and the soft hyphen) are attached to the preceding cell's
    /// text, as Zellij does with grapheme mode off; cells keep their widths, so wrapping,
    /// erasing and reflow are unchanged. A mark with no cell before it is dropped.
    fn add_zero_width_character(&mut self, character: char) {
        if self.record_placeholder_diacritic(character) {
            return;
        }
        if attaches_to_preceding_cell(character) {
            self.attach_code_point(character);
        }
    }
    /// The column of the cell a zero-width code point attaches to: the one the cursor has just
    /// moved past, or the last one while a wrap is pending.
    fn attach_target_column(&self) -> Option<usize> {
        if self.cursor.x >= self.width {
            self.width.checked_sub(1)
        } else {
            self.cursor.x.checked_sub(1)
        }
    }
    fn attach_code_point(&mut self, character: char) {
        let Some(column) = self.attach_target_column() else {
            return;
        };
        let Some(row) = self.viewport.get_mut(self.cursor.y) else {
            return;
        };
        let Some(index) = row.cell_index_at_column(column) else {
            return;
        };
        let target = &mut row.columns[index];
        // A placeholder's marks are its image coordinates; anything else is not part of it.
        if target.character == PLACEHOLDER || !target.attach(character) {
            return;
        }
        let cell = target.clone();
        // REP repeats the whole cluster.
        self.set_preceding_character(cell);
        self.output_buffer.update_line(self.cursor.y);
    }
    /// Attach a row/column diacritic to the placeholder cell the cursor has just moved past.
    /// Returns whether the diacritic was consumed.
    ///
    /// The cell to the left is the one being annotated: printing a placeholder advances the cursor
    /// like any other single-width character, so by the time its marks arrive the cursor sits one
    /// column further on.
    fn record_placeholder_diacritic(&mut self, character: char) -> bool {
        let Some(value) = diacritic_value(character) else {
            return false;
        };
        let Some(column) = self.cursor.x.checked_sub(1) else {
            return false;
        };
        let Some(row) = self.viewport.get_mut(self.cursor.y) else {
            return false;
        };
        if row.push_placeholder_mark_value(column, value) {
            self.output_buffer.update_line(self.cursor.y);
            return true;
        }
        false
    }
    pub fn get_character_under_cursor(&self) -> Option<TerminalCharacter> {
        self.get_character_at(self.cursor.x, self.cursor.y)
    }
    /// The character at a viewport cell - the cursor is not necessarily there, eg. when a
    /// keyboard selection has moved the rendered cursor to the end being moved.
    pub fn get_character_at(&self, x: usize, y: usize) -> Option<TerminalCharacter> {
        let absolute_x_in_line = self.get_absolute_character_index(x, y)?;
        self.viewport
            .get(y)
            .and_then(|current_line| current_line.columns.get(absolute_x_in_line))
            .cloned()
    }
    pub fn get_absolute_character_index(&self, x: usize, y: usize) -> Option<usize> {
        Some(self.viewport.get(y)?.absolute_character_index(x))
    }
    /// Cursor motion and position reports see the last cell while a wrap is pending.
    fn cursor_column(&self) -> usize {
        self.cursor.x.min(self.width.saturating_sub(1))
    }
    pub fn move_cursor_forward_until_edge(&mut self, count: usize) {
        self.cursor.x = self
            .cursor
            .x
            .saturating_add(count)
            .min(self.width.saturating_sub(1));
    }
    /// Wrapping belongs to the right edge of the preceding row. Erasing
    /// that edge removes the old continuation; only a later autowrap can restore it.
    fn break_line_wraps_after(&mut self, first_row: usize, last_row: usize) {
        let rows = self.viewport.len();
        for row in self.viewport.range_mut(
            first_row.min(rows)..last_row.saturating_add(1).clamp(first_row.min(rows), rows),
        ) {
            row.printed_width = None;
            row.edge = RowEdge::Unknown;
        }
        let start = first_row.saturating_add(1);
        let end = last_row.saturating_add(2).min(self.viewport.len());
        if start >= end
            || self
                .viewport
                .range(start..end)
                .all(|row| row.starts_line() && row.continues_url.is_none())
        {
            return;
        }
        if !self.plugin_highlights.is_empty() {
            // Splitting a logical line can change matches on both sides of the erasure.
            self.mark_logical_line_dirty(start);
            self.mark_logical_line_dirty(end - 1);
        }
        for row in self.viewport.range_mut(start..end) {
            row.is_canonical = true;
            row.continues_line = false;
            row.continues_url = None;
        }
        self.kitty_invalidate_anchors();
    }
    pub fn replace_characters_in_line_after_cursor(&mut self, replace_with: TerminalCharacter) {
        if let Some(row) = self.viewport.get_mut(self.cursor.y) {
            row.writing(&self.agent_theme.active);
            row.bg_color = replace_with
                .styles
                .background
                .filter(|bg| *bg != AnsiCode::Reset);
            row.replace_and_pad_end(self.cursor.x, self.width, replace_with);
        }
        if self.cursor.x < self.width {
            self.break_line_wraps_after(self.cursor.y, self.cursor.y);
        }
        self.output_buffer.update_line(self.cursor.y);
    }
    pub fn replace_characters_in_line_before_cursor(&mut self, replace_with: TerminalCharacter) {
        if let Some(row) = self.viewport.get_mut(self.cursor.y) {
            row.writing(&self.agent_theme.active);
            // A prefix erase leaves the tail's padding colour intact unless it reaches the edge.
            if self.cursor.x >= self.width.saturating_sub(1) {
                row.bg_color = replace_with
                    .styles
                    .background
                    .filter(|bg| *bg != AnsiCode::Reset);
            }
            row.replace_and_pad_beginning(self.cursor.x, replace_with);
        }
        if self.cursor.x >= self.width.saturating_sub(1) {
            self.break_line_wraps_after(self.cursor.y, self.cursor.y);
        }
        self.output_buffer.update_line(self.cursor.y);
    }
    pub fn clear_all_after_cursor(&mut self, replace_with: TerminalCharacter) {
        let erase_bg = replace_with
            .styles
            .background
            .filter(|bg| !matches!(bg, AnsiCode::Reset));
        if let Some(cursor_row) = self.viewport.get_mut(self.cursor.y) {
            cursor_row.writing(&self.agent_theme.active);
            cursor_row.truncate(self.cursor.x);
            // The erase's background is the padding colour of every row it touches from
            // now on, and a colourless erase takes an earlier one away: the rows are
            // filled to `width` here, but a widening or a DCH reopens the padding, and
            // `replace_columns` leaves `bg_color` alone.
            let replace_with_columns = VecDeque::from(vec![replace_with.clone(); self.width]);
            self.replace_characters_in_line_after_cursor(replace_with);
            for row in self.viewport.iter_mut().skip(self.cursor.y + 1) {
                row.writing(&self.agent_theme.active);
                row.replace_columns(replace_with_columns.clone());
                row.bg_color = erase_bg;
            }
            // The screen rows below the viewport are erased too. They render as default
            // until they exist, so only a coloured erase has to materialise them, and
            // `Row::bg_color` paints their padding without giving them a width (`ESC[2J`
            // goes through `fill_viewport` and already covers the whole screen).
            if erase_bg.is_some() {
                while self.viewport.len() < self.height {
                    self.viewport.push_back(
                        Row::new()
                            .canonical()
                            .with_bg_color(erase_bg)
                            .with_agent_theme(Some(self.agent_theme.active.clone())),
                    );
                }
            }
            self.break_line_wraps_after(self.cursor.y + 1, self.viewport.len().saturating_sub(1));
            // Many terminal descriptions clear the screen like this. An erase from the top left is
            // no clear if the cursor came there in another way. zsh, for one, erases from the
            // start of its prompt after every resize, and in a pane that collapsed to the height
            // of the prompt that is the top row.
            if (self.cursor.x, self.cursor.y) == (0, 0)
                && self.row_entry == (RowEntry::Positioned { home: true })
            {
                self.note_screen_begins();
            }
            self.output_buffer
                .update_lines(self.cursor.y, self.viewport.len() - 1);
        }
    }
    pub fn clear_all_before_cursor(&mut self, replace_with: TerminalCharacter) {
        if self.viewport.get(self.cursor.y).is_some() {
            let erase_bg = replace_with
                .styles
                .background
                .filter(|bg| *bg != AnsiCode::Reset);
            let replace_with_columns = VecDeque::from(vec![replace_with.clone(); self.width]);
            self.replace_characters_in_line_before_cursor(replace_with);
            for row in self.viewport.iter_mut().take(self.cursor.y) {
                row.writing(&self.agent_theme.active);
                row.replace_columns(replace_with_columns.clone());
                row.bg_color = erase_bg;
            }
            if self.cursor.y > 0 {
                self.break_line_wraps_after(0, self.cursor.y - 1);
            }
            self.output_buffer.update_lines(0, self.cursor.y);
        }
    }
    pub fn clear_cursor_line(&mut self) {
        if let Some(viewport_line) = self.viewport.get_mut(self.cursor.y) {
            viewport_line.writing(&self.agent_theme.active);
            viewport_line.replace_columns(VecDeque::new());
            viewport_line.bg_color = self
                .cursor
                .pending_styles
                .background
                .filter(|bg| *bg != AnsiCode::Reset);
            self.output_buffer.update_line(self.cursor.y);
        }
        self.break_line_wraps_after(self.cursor.y, self.cursor.y);
    }
    pub fn clear_all(&mut self, replace_with: TerminalCharacter) {
        let erase_bg = replace_with
            .styles
            .background
            .filter(|bg| *bg != AnsiCode::Reset);
        let replace_with_columns = VecDeque::from(vec![replace_with.clone(); self.width]);
        self.replace_characters_in_line_after_cursor(replace_with);
        for row in &mut self.viewport {
            row.writing(&self.agent_theme.active);
            row.replace_columns(replace_with_columns.clone());
            row.bg_color = erase_bg;
        }
        self.break_line_wraps_after(0, self.viewport.len().saturating_sub(1));
        self.output_buffer.update_all_lines();
    }
    fn line_wrap(&mut self) {
        let overflows_prompt_row =
            self.prompt_row == PromptRow::Blank && self.overflow_prompt_row();
        if self.cursor.x < self.width
            && let Some(row) = self.viewport.get_mut(self.cursor.y)
        {
            // A wide character did not fit in the last column.
            row.remove_blank_at_edge(self.width);
        }
        self.set_row_edge(RowEdge::Unknown);
        self.cursor.x = 0;
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        if self.cursor.y == scroll_region_bottom {
            if scroll_region_top >= self.viewport.len() {
                return;
            }
            let wrapped_row = Row::new()
                .with_bg_color(self.cursor.pending_styles.background)
                .with_agent_theme(Some(self.agent_theme.active.clone()));
            self.scroll_region_up_at_bottom(wrapped_row);
            self.enter_row(RowEntry::Wrapped);
            if overflows_prompt_row {
                self.prompt_row = PromptRow::Overflowed;
            }
        } else if self.cursor.y == self.height.saturating_sub(1) {
            // the cursor is on the last line of the screen but below the scroll region's
            // bottom margin: there is nowhere to scroll to, so we wrap onto the same line
            // (mirroring what add_canonical_line does in this situation)
            self.output_buffer.update_line(self.cursor.y);
            self.enter_row(RowEntry::Moved);
        } else {
            self.cursor.y += 1;
            self.enter_row(RowEntry::Wrapped);
            if self.viewport.len() <= self.cursor.y {
                // A wrap that does not scroll paints nothing but the wrapped character, so
                // the row it lands on takes no background (see `add_canonical_line`).
                let line_wrapped_row = Row::new();
                self.viewport.push_back(line_wrapped_row);
                self.output_buffer.update_line(self.cursor.y);
            } else if let Some(current_line) = self.viewport.get_mut(self.cursor.y) {
                current_line.writing(&self.agent_theme.active);
                current_line.is_canonical = false;
                current_line.continues_line = false;
                current_line.continues_url = None;
            }
        }
    }
    fn clear_lines_above(&mut self) {
        self.invalidate_scroll_offset();
        self.lines_above.clear();
        if self.viewport.front().is_some_and(|row| !row.starts_line()) {
            // The start of its line is gone, and with it the link of a URL that began there.
            self.output_buffer.update_line(0);
        }
        self.scrollback_buffer_lines = self.recalculate_scrollback_buffer_count();
    }

    fn pad_current_line_until(&mut self, position: usize, pad_character: TerminalCharacter) {
        if self.viewport.get(self.cursor.y).is_none() {
            self.pad_lines_until(self.cursor.y, pad_character.clone());
        }
        if let Some(current_row) = self.viewport.get_mut(self.cursor.y) {
            current_row.writing(&self.agent_theme.active);
            let mut effective_pad = pad_character;
            if let Some(bg_color) = current_row.bg_color
                && matches!(
                    effective_pad.styles.background,
                    Some(AnsiCode::Reset) | None
                )
            {
                effective_pad
                    .styles
                    .update(|styles| styles.background = Some(bg_color));
            }
            for _ in current_row.width_cached()..position {
                let column = current_row.width_cached();
                let existing = current_row.palettes.at(column).cloned();
                current_row.write_palette = existing;
                current_row.add_character_at(effective_pad.clone(), column);
            }
            self.output_buffer.update_line(self.cursor.y);
        }
    }
    fn pad_lines_until(&mut self, position: usize, pad_character: TerminalCharacter) {
        for _ in self.viewport.len()..=position {
            let columns = VecDeque::from(vec![pad_character.clone(); self.width]);
            self.viewport.push_back(
                Row::from_columns(columns)
                    .canonical()
                    .with_agent_theme(Some(self.agent_theme.active.clone())),
            );
            self.output_buffer.update_line(self.viewport.len() - 1);
        }
    }
    // DECOM makes row addresses relative to the scrolling region. Clamp
    // after translating so that even a very short region stays in bounds.
    fn addressed_row(&self, row: usize) -> usize {
        if self.origin_mode {
            let (top, bottom) = self.scroll_region;
            top.saturating_add(row).min(bottom)
        } else {
            row.min(self.height.saturating_sub(1))
        }
    }

    fn set_origin_mode(&mut self, enabled: bool) {
        self.origin_mode = enabled;
        self.move_cursor_home();
    }

    pub fn move_cursor_to(&mut self, x: usize, y: usize, pad_character: TerminalCharacter) {
        let from = (self.cursor.x, self.cursor.y);
        let from_edge = self.is_at_printed_edge();
        if from_edge {
            self.edge_left_without_line_feed();
        }
        self.cursor.x = std::cmp::min(self.width.saturating_sub(1), x);
        self.cursor.y = self.addressed_row(y);
        let prompt_row = self.prompt_row;
        self.enter_row(match (self.cursor.x, self.cursor.y) {
            (0, y) if from_edge && y == from.1 + 1 => RowEntry::FromEdge {
                line_feed: false,
                repainting: false,
            },
            // vim makes the terminal wrap with one character, which it then prints over. less takes
            // it back first when it repaints the rows of a search result.
            (0, y) if from.0 <= 1 && from.1 == y && self.row_entry == RowEntry::Wrapped => {
                RowEntry::Wrapped
            },
            _ => RowEntry::Positioned { home: false },
        });
        if self.cursor.x == 0 && self.cursor.y + 1 == self.height {
            // The position after the space that less took back moves nothing. The row is still the
            // one its prompt or the rest of the line comes to.
            self.prompt_row = match (self.row_entry, prompt_row) {
                (RowEntry::Wrapped, PromptRow::Blank) => PromptRow::Blank,
                _ => PromptRow::Positioned,
            };
        }
        self.pad_lines_until(self.cursor.y, pad_character.clone());
        self.pad_current_line_until(self.cursor.x, pad_character);
    }
    /// Moves the cursor to the top left, as a program does before it clears the screen.
    fn move_cursor_home(&mut self) {
        self.move_cursor_to(0, 0, EMPTY_TERMINAL_CHARACTER);
        if self.row_entry == (RowEntry::Positioned { home: false }) {
            self.row_entry = RowEntry::Positioned { home: true };
        }
    }
    pub fn move_cursor_up(&mut self, count: usize) {
        self.cursor.x = self.cursor_column();
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        self.enter_row(RowEntry::Moved);
        if self.cursor.y >= scroll_region_top && self.cursor.y <= scroll_region_bottom {
            self.cursor.y = std::cmp::max(self.cursor.y.saturating_sub(count), scroll_region_top);
            return;
        }
        self.cursor.y = self.cursor.y.saturating_sub(count);
    }
    pub fn move_cursor_up_with_scrolling(&mut self, count: usize) {
        self.cursor.x = self.cursor_column();
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        for _ in 0..count {
            let current_line_index = self.cursor.y;
            if current_line_index == scroll_region_top {
                // if we're at the top line, we create a new line and remove the last line that
                // would otherwise overflow
                self.scroll_region_content_down(
                    current_line_index,
                    scroll_region_bottom,
                    Row::new()
                        .canonical()
                        .with_bg_color(self.cursor.pending_styles.background),
                );
                if scroll_region_top == 0 && scroll_region_bottom + 1 == self.height {
                    self.enter_row(RowEntry::Reversed);
                }
            } else {
                self.move_cursor_up(1);
            }
        }
        self.output_buffer.update_all_lines();
    }
    pub fn move_cursor_down_until_edge_of_screen(
        &mut self,
        count: usize,
        pad_character: TerminalCharacter,
    ) {
        self.cursor.x = self.cursor_column();
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        let from = self.cursor.y;
        let from_edge = self.returned_from_printed_edge();
        if self.cursor.y >= scroll_region_top && self.cursor.y <= scroll_region_bottom {
            self.cursor.y = std::cmp::min(self.cursor.y + count, scroll_region_bottom);
        } else {
            self.cursor.y = std::cmp::min(self.cursor.y + count, self.height.saturating_sub(1));
        }
        self.enter_row(if from_edge && self.cursor.y == from + 1 {
            RowEntry::FromEdge {
                line_feed: false,
                repainting: false,
            }
        } else {
            RowEntry::Moved
        });
        self.pad_lines_until(self.cursor.y, pad_character);
    }
    pub fn move_cursor_back(&mut self, count: usize) {
        if self.cursor.x == self.width {
            // on the rightmost screen edge, backspace skips one character
            self.cursor.x = self.cursor.x.saturating_sub(1);
        }
        if self.cursor.x < count {
            self.cursor.x = 0;
        } else {
            self.cursor.x -= count;
        }
    }
    pub fn hide_cursor(&mut self) {
        self.cursor_is_hidden = true;
    }
    pub fn show_cursor(&mut self) {
        self.cursor_is_hidden = false;
    }
    pub fn set_scroll_region(&mut self, top_line_index: usize, bottom_line_index: Option<usize>) {
        let bottom_line_index = bottom_line_index.unwrap_or(self.height.saturating_sub(1));
        if top_line_index >= bottom_line_index || bottom_line_index >= self.height {
            return;
        }
        self.scroll_region = (top_line_index, bottom_line_index);
        let mut pad_character = EMPTY_TERMINAL_CHARACTER;
        pad_character.styles = self.cursor.pending_styles.clone();
        self.move_cursor_to(0, 0, pad_character); // DECSTBM moves the cursor to column 1 line 1 of the page
    }
    pub fn set_scroll_region_to_viewport_size(&mut self) {
        self.scroll_region = (0, self.height.saturating_sub(1));
    }
    pub fn delete_lines_in_scroll_region(
        &mut self,
        count: usize,
        pad_character: TerminalCharacter,
    ) {
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        let current_line_index = self.cursor.y;
        if current_line_index >= scroll_region_top && current_line_index <= scroll_region_bottom {
            // when deleting lines inside the scroll region, we must make sure it stays the
            // same size (and that other lines below it aren't shifted inside it)
            // so we delete the current line(s) and add an empty line at the end of the scroll
            // region
            for _ in 0..self.rows_to_move(count, current_line_index) {
                let columns = VecDeque::from(vec![pad_character.clone(); self.width]);
                self.scroll_region_content_up(
                    current_line_index,
                    scroll_region_top,
                    scroll_region_bottom,
                    Row::from_columns(columns)
                        .canonical()
                        .with_agent_theme(Some(self.agent_theme.active.clone())),
                );
            }
            self.output_buffer
                .update_lines(current_line_index, scroll_region_bottom);
        }
    }
    pub fn add_empty_lines_in_scroll_region(
        &mut self,
        count: usize,
        pad_character: TerminalCharacter,
    ) {
        let (scroll_region_top, scroll_region_bottom) = self.scroll_region;
        let current_line_index = self.cursor.y;
        if current_line_index >= scroll_region_top && current_line_index <= scroll_region_bottom {
            // when adding empty lines inside the scroll region, we must make sure it stays the
            // same size and that lines don't "leak" outside of it
            // so we add an empty line where the cursor currently is, and delete the last line
            // of the scroll region
            for _ in 0..self.rows_to_move(count, current_line_index) {
                let columns = VecDeque::from(vec![pad_character.clone(); self.width]);
                self.scroll_region_content_down(
                    current_line_index,
                    scroll_region_bottom,
                    Row::from_columns(columns)
                        .canonical()
                        .with_agent_theme(Some(self.agent_theme.active.clone())),
                );
            }
            self.output_buffer
                .update_lines(current_line_index, scroll_region_bottom);
        }
    }
    pub fn move_cursor_to_column(&mut self, column: usize) {
        if column == 0 && self.may_show_status_line() {
            // Status lines use this in place of a carriage return.
            self.move_cursor_to_beginning_of_line();
        }
        self.cursor.x = column;
        let pad_character = EMPTY_TERMINAL_CHARACTER;
        self.pad_current_line_until(self.cursor.x, pad_character);
    }
    pub fn move_cursor_to_line(&mut self, line: usize, pad_character: TerminalCharacter) {
        self.cursor.x = self.cursor_column();
        self.cursor.y = self.addressed_row(line);
        self.enter_row(RowEntry::Positioned { home: false });
        self.pad_lines_until(self.cursor.y, pad_character);
        let pad_character = EMPTY_TERMINAL_CHARACTER;
        self.pad_current_line_until(self.cursor.x, pad_character);
    }
    pub fn replace_with_empty_chars(&mut self, count: usize, empty_char_style: RcCharacterStyles) {
        let mut empty_character = EMPTY_TERMINAL_CHARACTER;
        empty_character.styles = empty_char_style;
        let count = self.columns_to_change(count);
        let pad_until = self.cursor.x + count;
        self.pad_current_line_until(pad_until, empty_character.clone());
        if let Some(current_row) = self.viewport.get_mut(self.cursor.y) {
            current_row.writing(&self.agent_theme.active);
            for i in 0..count {
                current_row.replace_character_at(empty_character.clone(), self.cursor.x + i);
            }
            self.output_buffer.update_line(self.cursor.y);
        }
        if count > 0 && self.cursor.x < self.width && pad_until == self.width {
            self.break_line_wraps_after(self.cursor.y, self.cursor.y);
        }
    }
    fn erase_characters(&mut self, count: usize, empty_char_style: RcCharacterStyles) {
        let count = self.columns_to_change(count);
        let mut empty_character = EMPTY_TERMINAL_CHARACTER;
        empty_character.styles = empty_char_style;
        if let Some(current_row) = self.viewport.get_mut(self.cursor.y) {
            current_row.writing(&self.agent_theme.active);
            // pad row if needed
            if current_row.width_cached() < self.width {
                let padding_count = self.width - current_row.width_cached();
                let mut columns_padding =
                    VecDeque::from(vec![EMPTY_TERMINAL_CHARACTER; padding_count]);
                current_row.columns.append(&mut columns_padding);
                current_row.invalidate_width_cache();
            }
            for _ in 0..count {
                // The cursor can be on the second half of a wide character, which goes as a whole.
                let (_, start) = current_row.character_index_and_start_column(self.cursor.x);
                let deleted_character = current_row.delete_and_return_character(self.cursor.x);
                let excess_width = deleted_character
                    .map(|terminal_character| terminal_character.width())
                    .unwrap_or(0)
                    .saturating_sub(1);
                for _ in 0..excess_width {
                    current_row.insert_character_at(empty_character.clone(), start);
                }
                current_row.push(empty_character.clone());
            }
            self.output_buffer.update_line(self.cursor.y);
        }
        if count > 0 && self.cursor.x < self.width {
            self.break_line_wraps_after(self.cursor.y, self.cursor.y);
        }
    }
    fn add_newline(&mut self) {
        self.add_canonical_line();
        self.mark_for_rerender();
    }
    pub fn mark_for_rerender(&mut self) {
        self.should_render = true;
    }
    /// Whether something changed since the pane last rendered this grid.
    pub fn should_render(&self) -> bool {
        self.should_render
    }
    pub fn set_should_render(&mut self, should_render: bool) {
        self.should_render = should_render;
    }
    /// Changes during parsing can be detected without constructing presentation snapshots.
    pub fn program_status_revision(&self) -> u64 {
        self.program_status_revision
    }
    fn advance_program_status_revision(&mut self) {
        self.program_status_revision = self.program_status_revision.wrapping_add(1);
    }
    /// Every program status the app in this pane reported, current or not.
    pub fn program_status(&self) -> &yinz_host_protocol::program_status::ProgramStatusRecords {
        &self.program_status
    }
    /// The reported statuses that still describe what the pane is doing.
    pub fn applicable_program_status(
        &self,
    ) -> &yinz_host_protocol::program_status::ProgramStatusRecords {
        &self.applicable_program_status
    }
    /// Forget the transient statuses and stop applying any, for a pane whose process exited.
    ///
    /// Outside the parse-time contract of [`Grid::program_status_revision`]: this neither
    /// advances the revision nor asks for a render. The pane decides what to repaint and
    /// whom to tell.
    pub fn drop_transient_program_status(&mut self) {
        self.program_status.drop_transient();
        self.applicable_program_status.clear_all();
    }
    /// Stop applying every reported status, and return whether any was applied.
    ///
    /// Outside the parse-time contract of [`Grid::program_status_revision`]: this neither
    /// advances the revision nor asks for a render. A caller that gets `true` back repaints
    /// and notifies as it sees fit.
    pub fn clear_applicable_program_status(&mut self) -> bool {
        self.applicable_program_status.clear_all()
    }
    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }
    /// Whether the viewport is scrolled back from the live bottom of the output.
    pub fn is_scrolled(&self) -> bool {
        self.is_scrolled
    }
    /// Bytes the grid has queued for the pane's pty, oldest first, leaving none queued.
    pub fn take_pending_messages_to_pty(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_messages_to_pty)
    }
    /// Mode 2048, which the PTY writer answers once the PTY has its size.
    pub fn in_band_resize(&self) -> &InBandResize {
        &self.in_band_resize
    }
    /// Mode 2033, which the screen answers and reports for.
    pub fn visibility_reports(&self) -> &VisibilityReports {
        &self.visibility_reports
    }
    pub fn visibility_reports_mut(&mut self) -> &mut VisibilityReports {
        &mut self.visibility_reports
    }
    pub fn take_pending_agent_theme_updates(
        &mut self,
    ) -> Vec<yinz_types::agent::theme::AgentThemeEvent> {
        std::mem::take(&mut self.agent_theme.pending_updates)
    }
    pub fn take_pending_forwarded_queries(&mut self) -> Vec<crate::host_query::HostQuery> {
        std::mem::take(&mut self.pending_forwarded_queries)
    }
    pub fn has_pending_forwarded_queries(&self) -> bool {
        !self.pending_forwarded_queries.is_empty()
    }
    pub fn take_pending_nested_session_messages(&mut self) -> Vec<NestedSessionMessage> {
        std::mem::take(&mut self.pending_nested_session_messages)
    }
    pub fn take_pending_clipboard_updates(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_clipboard_updates)
    }
    pub fn take_pending_desktop_notifications(&mut self) -> Vec<PendingNotification> {
        std::mem::take(&mut self.pending_desktop_notifications)
    }
    pub fn take_pending_osc7_cwd(&mut self) -> Option<std::path::PathBuf> {
        self.pending_osc7_cwd.take()
    }
    /// DECCKM: cursor keys send application sequences (`ESC O D`) rather than `ESC [ D`.
    pub fn cursor_key_mode(&self) -> bool {
        self.cursor_key_mode
    }
    /// Whether the app asked for pasted text wrapped in bracketed-paste markers.
    pub fn bracketed_paste_mode(&self) -> bool {
        self.bracketed_paste_mode
    }
    /// LNM: a line feed also returns the cursor to the first column.
    pub fn new_line_mode(&self) -> bool {
        self.new_line_mode
    }
    /// Whether the program tracks motion and gets its position in pixels (mode 1016).
    pub fn wants_pixel_motion(&self) -> bool {
        matches!(self.mouse_mode, MouseMode::SgrPixels)
            && matches!(
                self.mouse_tracking,
                MouseTracking::ButtonEventTracking | MouseTracking::AnyEventTracking
            )
    }
    pub fn mouse_tracking(&self) -> &MouseTracking {
        &self.mouse_tracking
    }
    /// Whether the app asked for the kitty keyboard protocol.
    pub fn supports_kitty_keyboard_protocol(&self) -> bool {
        self.supports_kitty_keyboard_protocol
    }
    /// The window title the app set (OSC 0 or 2, or popped from its title stack), if any.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    // A match can extend into scrollback. Keep its full coordinates for navigation,
    // but only repaint rows in the pane, including when computing Sixel damage.
    pub(super) fn invalidate_search_highlight(&mut self, selection: &Selection) {
        let visible_rows = self.viewport.len().min(self.height);
        let start = selection.start.line().max(0);
        let end = selection.end.line().min(visible_rows as isize - 1);
        if start <= end {
            self.output_buffer
                .update_lines(start as usize, end as usize);
        }
    }

    /// The canonical line and column span of each viewport row. A scroll can
    /// rewrap the first line, moving cells across the scrollback boundary.
    pub(super) fn search_row_spans(&self) -> impl Iterator<Item = (usize, Range<usize>)> + '_ {
        let prefix = self
            .lines_above
            .back()
            .filter(|_| self.viewport.front().is_some_and(|row| !row.is_canonical));
        let mut line =
            self.lines_above.lines_gone() + self.lines_above.len() - usize::from(prefix.is_some());
        let mut column = prefix.map_or(0, Row::width);
        self.viewport.iter().enumerate().map(move |(index, row)| {
            if index > 0 && row.is_canonical {
                line += 1;
                column = 0;
            }
            let start = column;
            column += row.width();
            (line, start..column)
        })
    }

    pub fn search_viewport(&mut self) {
        // A full-screen program can retain the hidden parts of its previous, larger grid.
        let visible_rows = self.viewport.len().min(self.height);
        let search = RowSearch::new(self);
        for ridx in 0..visible_rows {
            let selections = search.search_row(
                ridx,
                &self.viewport,
                self.lines_above.iter().rev(),
                self.lines_below.iter(),
                visible_rows,
            );
            for selection in &selections {
                self.invalidate_search_highlight(selection);
            }

            self.search_results.selections.extend(selections);
        }
    }

    pub fn search_results(&self) -> &SearchResult {
        &self.search_results
    }
    pub fn cached_hover_tooltip(&self) -> Option<&str> {
        self.cached_hover_tooltip.as_deref()
    }
    /// Whether the app rang the bell since the pane last cleared it.
    pub fn ring_bell(&self) -> bool {
        self.ring_bell
    }
    pub fn clear_ring_bell(&mut self) {
        self.ring_bell = false;
    }
    // A live clear erases the transcript and homes the cursor. The same
    // application is still running and expects its input and display modes.
    fn clear_screen_buffers(&mut self) {
        self.cursor.x = 0;
        self.cursor.y = 0;
        self.lines_above.take();
        self.lines_below = VecDeque::new();
        self.is_scrolled = false;
        self.viewport = VecDeque::from(vec![Row::new().canonical()]);
        self.invalidate_scroll_offset();
        self.clear_viewport_before_rendering = true;
        self.enter_row(RowEntry::Settled);
        self.output_buffer.update_all_lines();
        self.scrollback_buffer_lines = 0;
        self.search_results = Default::default();
        if let Some(images_to_reap) = self.sixel_grid.clear() {
            self.sixel_grid.reap_images(images_to_reap);
        }
        self.kitty.grid.teardown();
        self.kitty.grid = self.new_image_grids().1;
    }
    pub fn reset_terminal_state(&mut self) {
        let changed = self.program_status.clear_all();
        let applicable_changed = self.applicable_program_status.clear_all();
        if changed || applicable_changed {
            self.advance_program_status_revision();
        }
        if let Some(alternate_screen_state) = self.alternate_screen_state.as_mut() {
            alternate_screen_state.kitty_grid.teardown();
        }
        self.clear_screen_buffers();
        self.alternate_screen_state = None;
        self.cursor_key_mode = false;
        self.cursor = Cursor::new(0, 0, self.styled_underlines);
        self.cursor_before_shrink = None;
        self.saved_cursor_position = None;
        self.active_charset = Default::default();
        self.preceding_char = None;
        self.repeated_character = false;
        self.horizontal_tabstops = TabStops::new(self.width);
        self.bracketed_paste_mode = false;
        self.insert_mode = false;
        self.color_palette_notification_enabled = false;
        self.in_band_resize.reset();
        self.visibility_reports = VisibilityReports::default();
        self.origin_mode = false;
        self.disable_linewrap = false;
        self.new_line_mode = false;
        self.cursor.change_shape(CursorShape::Initial);
        self.changed_colors = None;
        self.sixel_scrolling = false;
        self.mouse_mode = MouseMode::NoEncoding;
        self.mouse_tracking = MouseTracking::Off;
        self.focus_event_tracking = false;
        self.cursor_is_hidden = false;
        self.supports_kitty_keyboard_protocol = false;
        self.set_scroll_region_to_viewport_size();
        self.application_fg = None;
        self.application_bg = None;
        self.title_stack.clear();
        self.osc133_markers_seen = false;
        self.osc7_payload = None;
        self.kitty.parser.abort_pending();
        // A reset ends any frame in progress but keeps the capture budget set by
        // migration for the next synchronized frame.
        self.unlock_renders();
        // The reset drops the frame that viewers were owed. They get the next one instead.
        self.deferred_sync_render |= std::mem::take(&mut self.repaint_completed_text);
        self.completed_text.clear();
        self.completed_cursor = None;
        self.clear_completed_sixel();
        self.completed_kitty.clear();
    }
    /// `reset_terminal_state`, except what is on screen is scrolled into `lines_above` and the
    /// scrollback survives, so a command respawned in this pane appends to the transcript
    /// instead of erasing it. A pane the user scrolled back through keeps the rows below its
    /// viewport too: the scroll position is normalized first. Alternate-screen contents are
    /// still discarded: the primary screen they were hiding is what gets preserved. Images
    /// anchored in the preserved lines are dropped with the rest of the graphics state; the
    /// text remains.
    pub fn reset_terminal_state_preserving_scrollback(&mut self) {
        self.invalidate_scroll_offset();
        if let Some(mut alternate_screen_state) = self.alternate_screen_state.take() {
            if let Some(image_ids_to_reap) = self.sixel_grid.clear() {
                self.sixel_grid.reap_images(image_ids_to_reap);
            }
            self.kitty.grid.teardown();
            alternate_screen_state.apply_contents_to(
                &mut self.lines_above,
                &mut self.viewport,
                &mut self.cursor,
                &mut self.sixel_grid,
                &mut self.kitty.grid,
                &mut self.supports_kitty_keyboard_protocol,
            );
        }
        // A scrolled-up pane keeps the rows newer than what is on screen in `lines_below`, which
        // the reset below would drop. Scroll back down first, so the whole transcript is in
        // `lines_above` + `viewport` by the time we take them. This has to happen after the
        // alternate screen was swapped back out: `lines_below` belongs to the primary screen
        // either way, because entering the alternate screen does not clear it.
        self.reset_viewport();
        let mut preserved_lines = self.lines_above.take();
        let mut screen_rows = std::mem::take(&mut self.viewport);
        // Trailing untouched rows are screen padding, not output.
        while screen_rows.back().is_some_and(|row| row.is_empty()) {
            screen_rows.pop_back();
        }
        self.reset_terminal_state();
        self.viewport
            .resize_with(self.height, || Row::new().canonical());
        self.note_screen_begins();
        let screen_row_count = screen_rows.len();
        transfer_rows_from_viewport_to_lines_above(
            &mut screen_rows,
            &mut preserved_lines,
            &mut self.sixel_grid,
            &mut self.kitty.grid,
            screen_row_count,
            self.width,
        );
        self.lines_above = preserved_lines;
        self.scrollback_buffer_lines = self.recalculate_scrollback_buffer_count();
    }
    fn set_preceding_character(&mut self, terminal_character: TerminalCharacter) {
        self.preceding_char = Some(terminal_character);
    }

    fn set_title(&mut self, title: &str) {
        self.title = Some(bounded_title(title));
    }
    fn push_current_title_to_stack(&mut self) {
        if let Some(title) = &self.title {
            if self.title_stack.len() == MAX_TITLE_STACK_SIZE {
                self.title_stack.remove(0);
            }
            self.title_stack.push(title.clone());
        }
    }
    fn pop_title_from_stack(&mut self) {
        if let Some(popped_title) = self.title_stack.pop() {
            self.title = Some(popped_title);
        }
    }
    fn transfer_rows_to_lines_above(&mut self, count: usize) {
        self.invalidate_scroll_offset();
        self.kitty_settle_placements_below_the_viewport();
        let transferred_rows_count = transfer_rows_from_viewport_to_lines_above(
            &mut self.viewport,
            &mut self.lines_above,
            &mut self.sixel_grid,
            &mut self.kitty.grid,
            count,
            self.width,
        );
        self.kitty_invalidate_anchors();

        self.scrollback_buffer_lines =
            subtract_isize_from_usize(self.scrollback_buffer_lines, transferred_rows_count);
    }
    fn move_cursor_down_by_pixels(&mut self, pixel_count: usize) {
        if let Some(character_cell_size) = { *self.character_cell_size.borrow() } {
            // thanks borrow checker
            let pixel_height = character_cell_size.height;
            let to_move = (pixel_count as f64 / pixel_height as f64).ceil() as usize;
            for _ in 0..to_move {
                self.add_canonical_line();
            }
        }
    }
    fn pixel_coordinates(&self, x: usize, y: usize) -> Option<(usize, usize)> {
        let cell = (*self.character_cell_size.borrow())?;
        Some((x * cell.width, (self.lines_above.len() + y) * cell.height))
    }
    fn current_cursor_pixel_coordinates(&self) -> Option<(usize, usize)> {
        self.pixel_coordinates(self.cursor.x, self.cursor.y)
    }
    fn create_sixel_image(&mut self) {
        let origin = if self.sixel_scrolling {
            self.pixel_coordinates(0, 0)
        } else {
            self.current_cursor_pixel_coordinates()
        };
        if let Some((x, y)) = origin
            && let Some((height, _)) = self.sixel_grid.end_image(x, y)
        {
            self.image_updated = true;
            if !self.sixel_scrolling {
                self.move_cursor_down_by_pixels(height);
            }
            self.render_full_viewport();
        }
    }

    pub fn is_alternate_mode_active(&self) -> bool {
        self.alternate_screen_state.is_some()
    }
    pub fn focus_event(&self) -> Option<String> {
        if self.focus_event_tracking {
            Some("\u{1b}[I".into())
        } else {
            None
        }
    }
    pub fn unfocus_event(&self) -> Option<String> {
        if self.focus_event_tracking {
            Some("\u{1b}[O".into())
        } else {
            None
        }
    }
    pub fn delete_viewport_and_scroll(&mut self) {
        self.invalidate_scroll_offset();
        self.lines_above.clear();
        self.viewport.clear();
        self.lines_below.clear();
    }
    pub fn reset_cursor_position(&mut self) {
        self.cursor = Cursor::new(0, 0, self.styled_underlines);
        self.cursor_before_shrink = None;
    }
    /// Queue a CSI ?997;{1|2}n DSR notification of host color-palette
    /// theme mode onto this grid's pty-write queue. No-op when the app
    /// has not opted in via `CSI ? 2031 h`.
    pub fn push_color_palette_dsr(&mut self, mode: HostTerminalThemeMode) {
        if !self.color_palette_notification_enabled {
            return;
        }
        let code = match mode {
            HostTerminalThemeMode::Dark => 1,
            HostTerminalThemeMode::Light => 2,
        };
        self.pending_messages_to_pty
            .push(format!("\u{1b}[?997;{}n", code).into_bytes());
    }
    pub fn lock_renders(&mut self) {
        let now = std::time::Instant::now();
        // Repeating the begin marker keeps the original deadline, so an application cannot hold
        // a frame back forever by sending it over and over.
        if self.is_mid_frame_at(now) {
            return;
        }
        #[cfg(feature = "native-update-test-support")]
        let painted = !self.completed_text.is_empty();
        if self.deferred_sync_render && self.render_lock_deadline.is_none() {
            // Back-to-back updates can leave no gap for the timer. Cache one finished
            // frame per missed pass and keep its damage owed until a viewer sees it.
            self.deferred_sync_render = false;
            let style = self.style;
            self.render_unlocked(0, 0, &style, true);
            self.replay_last_render();
            self.repaint_completed_text = true;
        }
        self.provisional_text = None;
        self.provisional_inherited = false;
        if let Some(budget) = self.provisional_budget.clone() {
            self.provisional_text = self.capture_provisional_text(budget);
        }
        self.kitty
            .grid
            .protect_completed_frame(&self.completed_kitty);
        if let Some(alternate) = self.alternate_screen_state.as_mut() {
            alternate
                .kitty_grid
                .protect_completed_frame(&self.completed_kitty);
        }
        #[cfg(feature = "native-update-test-support")]
        if let Some(test) = self
            .provisional_budget
            .as_ref()
            .and_then(|budget| budget.test_sync.as_ref())
        {
            self.render_lock_deadline = Some(now + test.timeout);
            (test.observe)(true, painted);
            return;
        }
        self.render_lock_deadline = Some(now + SYNCHRONIZED_OUTPUT_TIMEOUT);
    }
    pub fn unlock_renders(&mut self) {
        #[cfg(feature = "native-update-test-support")]
        if self.render_lock_deadline.is_some()
            && let Some(test) = self
                .provisional_budget
                .as_ref()
                .and_then(|budget| budget.test_sync.as_ref())
        {
            (test.observe)(false, !self.completed_text.is_empty());
        }
        self.render_lock_deadline = None;
        self.provisional_text = None;
        self.provisional_inherited = false;
    }
    pub fn set_provisional_text_budget(&mut self, budget: Option<ProvisionalTextBudget>) {
        self.provisional_text = None;
        // Only migration restore can supply inherited completed text.
        if budget.is_none() {
            self.provisional_inherited = false;
        }
        self.provisional_budget = budget;
        #[cfg(feature = "native-update-test-support")]
        if self.provisional_inherited
            && let Some(test) = self
                .provisional_budget
                .as_ref()
                .and_then(|budget| budget.test_sync.as_ref())
        {
            self.render_lock_deadline = Some(std::time::Instant::now() + test.timeout);
            (test.observe)(true, !self.completed_text.is_empty());
        }
    }

    fn capture_provisional_text(&self, budget: ProvisionalTextBudget) -> Option<ProvisionalText> {
        const PANE_LIMIT: usize = 4 * 1024 * 1024;
        let cost = self.provisional_cost(self.width, self.height)?;
        let total = budget.used.get().checked_add(cost)?;
        if cost > PANE_LIMIT || total > yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT {
            return None;
        }
        budget.used.set(total);
        Some(ProvisionalText {
            chunks: self.provisional_viewport(self.width, self.height),
            budget,
            cost,
        })
    }

    fn provisional_cost(&self, cols: usize, rows: usize) -> Option<usize> {
        let cells = cols.checked_mul(rows)?;
        if cells > yinz_types::update_client::NATIVE_BASELINE_CELL_LIMIT {
            return None;
        }
        let mut cost = cells * std::mem::size_of::<TerminalCharacter>();
        let mut text = String::new();
        for row in self.viewport.iter().take(rows) {
            cost = cost.checked_add(std::mem::size_of::<CharacterChunk>())?;
            // Count palette changes at the starts of painted characters, including padding.
            let mut palette_at = row.palettes.at_in_order();
            let mut previous = None;
            let mut x = 0;
            for cell in row.viewport_cells(cols, &EMPTY_TERMINAL_CHARACTER, cols < self.width) {
                let palette = palette_at(x).map(Rc::as_ptr);
                if x != 0 && palette != previous {
                    cost = cost.checked_add(std::mem::size_of::<CharacterChunk>())?;
                }
                previous = palette;
                x += cell.width();
                if cell.has_attached() {
                    text.clear();
                    cell.push_attached_to(&mut text);
                    cost = cost.checked_add(text.len())?;
                }
                if cost > yinz_types::update_client::NATIVE_BASELINE_BYTE_LIMIT {
                    return None;
                }
            }
            cost = cost
                .checked_add(x.saturating_sub(cols) * std::mem::size_of::<TerminalCharacter>())?;
        }
        let blank_rows = rows.saturating_sub(self.viewport.len());
        cost.checked_add(blank_rows * std::mem::size_of::<CharacterChunk>())
    }

    fn provisional_viewport(&self, cols: usize, rows: usize) -> Vec<CharacterChunk> {
        (0..rows)
            .flat_map(|y| {
                let row = self.viewport.get(y);
                let characters = OutputBuffer::extract_viewport_row(row, cols, cols < self.width);
                let mut chunk = CharacterChunk::new(characters, 0, y);
                chunk.links = Some(self.link_handler.clone());
                chunk.theme_background = self.theme_background();
                chunk.changed_colors = self.effective_colors();
                chunk.add_pane_defaults(
                    self.effective_foreground().map(AnsiCode::RgbCode),
                    self.effective_background().map(AnsiCode::RgbCode),
                );
                match row {
                    Some(row) => row.split_palette_chunks(chunk),
                    None => vec![chunk],
                }
            })
            .collect()
    }

    pub fn provisional_text(
        &self,
        mut columns: Range<usize>,
        rows: usize,
        remaining: &mut usize,
    ) -> Option<Vec<CharacterChunk>> {
        columns.end = columns.end.min(self.width);
        let cols = columns.end;
        let rows = rows.min(self.height);
        let locked = self.is_mid_frame();
        let mut chunks = if !locked {
            *remaining = remaining.checked_sub(self.provisional_cost(cols, rows)?)?;
            self.provisional_viewport(cols, rows)
        } else if let Some(text) = &self.provisional_text {
            Self::copy_provisional_chunks(text.chunks.iter(), cols, rows, remaining)?
        } else {
            if !self.provisional_inherited || self.completed_text.len() != self.height {
                return None;
            }
            // A missing/incomplete inherited row cannot be filled from live cells.
            for row in &self.completed_text {
                let mut end = 0;
                for chunk in row {
                    if chunk.x != end {
                        return None;
                    }
                    end += chunk
                        .terminal_characters
                        .iter()
                        .map(TerminalCharacter::width)
                        .sum::<usize>();
                }
                if end != self.width {
                    return None;
                }
            }
            Self::copy_provisional_chunks(
                self.completed_text.iter().flatten(),
                cols,
                rows,
                remaining,
            )?
        };
        chunks.retain_mut(|chunk| {
            let background = if locked {
                None
            } else {
                self.viewport.get(chunk.y).and_then(|row| row.bg_color)
            };
            chunk.clip_provisional_columns(&columns, background)
        });
        Some(chunks)
    }

    fn copy_provisional_chunks<'a>(
        chunks: impl Iterator<Item = &'a CharacterChunk>,
        cols: usize,
        rows: usize,
        remaining: &mut usize,
    ) -> Option<Vec<CharacterChunk>> {
        let mut output = Vec::new();
        let mut text = String::new();
        for chunk in chunks.filter(|chunk| chunk.x < cols && chunk.y < rows) {
            output.push(chunk.clone_projection_prefix(cols - chunk.x, remaining, &mut text)?);
        }
        Some(output)
    }
    pub fn update_theme(&mut self, theme: Styling) {
        self.style.colors = theme;
        self.recompile_agent_theme();
    }
    pub fn set_agent_theme_mapping(
        &mut self,
        mapping: yinz_types::agent::theme::AgentThemeMapping,
    ) {
        if self.style.agent_theme_mapping != mapping {
            self.style.agent_theme_mapping = mapping;
            self.recompile_agent_theme();
        }
    }
    pub fn apply_agent_theme_event(&mut self, event: yinz_types::agent::theme::AgentThemeEvent) {
        if self.agent_theme.apply_event(event, self.style) {
            self.repaint_for_agent_theme();
        }
    }
    /// Out-of-band state never enters the VTE parser: a split escape sequence
    /// in the application's output must not consume a discovery notification.
    pub fn update_detected_agent_theme(
        &mut self,
        state: Option<yinz_types::agent::theme::DetectedAgentTheme>,
    ) {
        if self.agent_theme.update_detected(state, self.style) {
            self.repaint_for_agent_theme();
        }
    }
    pub fn begin_agent_run(&mut self) {
        self.agent_theme.begin_run(self.style);
    }
    fn observe_agent_terminal_color(&mut self, code: u8, rgb: (u8, u8, u8)) {
        if self
            .agent_theme
            .observe_terminal_color(code, rgb, self.style)
        {
            self.repaint_for_agent_theme();
        }
    }
    fn recompile_agent_theme(&mut self) {
        self.agent_theme.recompile(self.style);
        self.repaint_for_agent_theme();
    }
    /// Redraw everything after the agent palettes changed.
    fn repaint_for_agent_theme(&mut self) {
        self.output_buffer.update_all_lines();
        self.repaint_completed_text = true;
        self.should_render = true;
    }

    pub fn update_arrow_fonts(&mut self, should_support_arrow_fonts: bool) {
        self.arrow_fonts = should_support_arrow_fonts;
    }
    /// The two rendering options a config reload can change. Links are serialized with the new
    /// setting from the next frame; cells already parsed keep the underline style they were
    /// parsed with, and the cursor's pending style picks the new one up at its next reset.
    pub fn update_render_options(&mut self, styled_underlines: bool, osc8_hyperlinks: bool) {
        self.styled_underlines = styled_underlines;
        self.osc8_hyperlinks = osc8_hyperlinks;
    }
    /// Turn the kitty keyboard protocol off, or back on, after the fact. Turning it off also
    /// forgets a negotiation the app has already made, so it stops receiving kitty-encoded keys
    /// at once; turning it back on waits for the app to ask again.
    pub fn set_kitty_keyboard_protocol_disabled(&mut self, disabled: bool) {
        self.explicitly_disable_kitty_keyboard_protocol = disabled;
        if disabled {
            self.supports_kitty_keyboard_protocol = false;
            if let Some(alternate_screen_state) = self.alternate_screen_state.as_mut() {
                alternate_screen_state.supports_kitty_keyboard_protocol = false;
            }
        }
    }
    pub fn update_kitty_host_support(&mut self, supported: KittyHostSupport) {
        self.kitty.host_support = supported;
    }
    pub fn update_sixel_host_support(&mut self, supported: bool) {
        self.sixel_host_support = supported;
    }
    pub fn has_selection(&self) -> bool {
        !self.selection.is_empty()
    }
    pub fn pane_contents(
        &self,
        get_full_scrollback: bool,
        max_scrollback_lines: Option<usize>,
    ) -> PaneContents {
        let viewport = self.viewport.iter().map(row_text).collect();
        let mut contents = if get_full_scrollback {
            let rows = self.lines_above.tail(max_scrollback_lines);
            let mut lines_above_viewport = Vec::with_capacity(rows.len());
            for row in rows {
                push_line_text(&mut lines_above_viewport, row, row_text(row));
            }
            let lines_below_viewport = self.lines_below.iter().map(row_text).collect();
            PaneContents::new_with_scrollback(
                viewport,
                self.selection.start,
                self.selection.end,
                lines_above_viewport,
                lines_below_viewport,
            )
        } else {
            PaneContents::new(viewport, self.selection.start, self.selection.end)
        };
        contents.cursor = self.visible_cursor_in_viewport().map(Into::into);
        // `lines_below` is the scroll offset: it is only non-empty once the viewport has been
        // moved up off the live tail.
        contents.is_scrolled = !self.lines_below.is_empty();
        contents
    }
    pub fn pane_contents_with_ansi(
        &self,
        get_full_scrollback: bool,
        max_scrollback_lines: Option<usize>,
    ) -> PaneContents {
        let mut viewport: Vec<String> = Vec::with_capacity(self.viewport.len());
        for row in &self.viewport {
            viewport.push(line_with_ansi([row]));
        }

        let mut contents = if get_full_scrollback {
            // The scrollback keeps a line in one row, or in several if it is too long for that.
            let rows: Vec<&Row> = self.lines_above.tail(max_scrollback_lines).collect();
            let mut lines_above_viewport = Vec::with_capacity(rows.len());
            for line in rows.chunk_by(|_, next| !next.starts_line()) {
                let mut text = line_with_ansi(line.iter().copied());
                text.shrink_to_fit();
                lines_above_viewport.push(text);
            }
            let mut lines_below_viewport: Vec<String> = Vec::with_capacity(self.lines_below.len());
            for row in &self.lines_below {
                lines_below_viewport.push(line_with_ansi([row]));
            }
            PaneContents::new_with_scrollback(
                viewport,
                self.selection.start,
                self.selection.end,
                lines_above_viewport,
                lines_below_viewport,
            )
        } else {
            PaneContents::new(viewport, self.selection.start, self.selection.end)
        };
        contents.cursor = self.visible_cursor_in_viewport().map(Into::into);
        // `lines_below` is the scroll offset: it is only non-empty once the viewport has been
        // moved up off the live tail.
        contents.is_scrolled = !self.lines_below.is_empty();
        contents
    }

    fn visible_cursor_in_viewport(&self) -> Option<(usize, usize)> {
        self.cursor_coordinates()
            .and_then(|(x, y, is_visible)| if is_visible { Some((x, y)) } else { None })
    }
}

impl Drop for Grid {
    fn drop(&mut self) {
        self.clear_completed_sixel();
        self.kitty.grid.teardown();
        if let Some(alt) = self.alternate_screen_state.as_mut() {
            alt.kitty_grid.teardown();
        }
    }
}

pub struct AlternateScreenState {
    lines_above: LinesAbove,
    viewport: VecDeque<Row>,
    cursor: Cursor,
    horizontal_tabstops: TabStops,
    sixel_grid: SixelGrid,
    kitty_grid: KittyGrid,
    supports_kitty_keyboard_protocol: bool,
}
impl AlternateScreenState {
    fn new(
        lines_above: LinesAbove,
        viewport: VecDeque<Row>,
        cursor: Cursor,
        horizontal_tabstops: TabStops,
        sixel_grid: SixelGrid,
        kitty_grid: KittyGrid,
        supports_kitty_keyboard_protocol: bool,
    ) -> Self {
        AlternateScreenState {
            lines_above,
            viewport,
            cursor,
            horizontal_tabstops,
            sixel_grid,
            kitty_grid,
            supports_kitty_keyboard_protocol,
        }
    }
    pub fn apply_contents_to(
        &mut self,
        lines_above: &mut LinesAbove,
        viewport: &mut VecDeque<Row>,
        cursor: &mut Cursor,
        sixel_grid: &mut SixelGrid,
        kitty_grid: &mut KittyGrid,
        supports_kitty_keyboard_protocol: &mut bool,
    ) {
        std::mem::swap(&mut self.lines_above, lines_above);
        std::mem::swap(&mut self.viewport, viewport);
        std::mem::swap(&mut self.cursor, cursor);
        std::mem::swap(&mut self.sixel_grid, sixel_grid);
        std::mem::swap(&mut self.kitty_grid, kitty_grid);
        std::mem::swap(
            &mut self.supports_kitty_keyboard_protocol,
            supports_kitty_keyboard_protocol,
        );
    }
}

/// One decoded unicode placeholder cell, carried left to right so the next cell can inherit from
/// it. The colours ride along because inheritance is only allowed between cells that share them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedPlaceholderCell {
    image_id: u32,
    placement_id: u32,
    row_in_image: u16,
    column_in_image: u16,
    id_most_significant_byte: u16,
    foreground: Option<AnsiCode>,
    underline_colour: Option<AnsiCode>,
}

/// A maximal run of adjacent placeholder cells showing consecutive columns of one row of one
/// virtual placement. Each becomes a single [`KittyPlacement`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct KittyPlaceholderRun {
    image_id: u32,
    placement_id: u32,
    internal_id: crate::panes::kitty_graphics::InternalImageId,
    variant_key: super::kitty_graphics::store::ScaledImageKey,
    fitted_px: (usize, usize),
    z_index: i32,
    row_in_image: u16,
    column_in_image: u16,
    screen_row: usize,
    screen_column: usize,
    span: usize,
}

/// The image or placement id a placeholder cell carries in one of its colours.
///
/// Spec, "Unicode placeholders": "the image ID is encoded in the foreground color of the cell",
/// as the low byte of a 256-colour index or the low three bytes of a 24-bit colour. A cell with no
/// colour set names no image, which is what makes an ordinary `U+10EEEE` in text inert.
fn kitty_image_id_from_colour(colour: Option<AnsiCode>) -> Option<u32> {
    match colour? {
        AnsiCode::ColorIndex(index) => Some(index as u32),
        AnsiCode::RgbCode((r, g, b)) => Some(((r as u32) << 16) | ((g as u32) << 8) | b as u32),
        AnsiCode::NamedColor(named) => Some(named as u32),
        _ => None,
    }
}

#[cfg(test)]
#[path = "./unit/grid_tests/mod.rs"]
mod grid_tests;

#[cfg(test)]
#[path = "./unit/row_tests.rs"]
mod row_tests;

#[cfg(test)]
#[path = "unit/osc7_parser_tests.rs"]
mod osc7_parser_tests;
