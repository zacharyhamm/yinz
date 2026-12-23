//! Predicts typed text that the program has not echoed yet.
//!
//! [`Predictor`] takes the input messages sent, the frames applied, the count of input the
//! server has handled and the time. It returns the text to draw at the cursor until the echo
//! arrives. It knows nothing about windows, links or particular programs.
//!
//! The text typed since the last break is kept as `base`, which the program is known to show,
//! and a queue of pending edits. Applying the first few edits to `base` gives every text the
//! program can be showing. Each frame selects one of them by what stands left of the cursor,
//! on whatever row the cursor is. The prediction is the difference between that text and the
//! final one. Whenever two texts fit equally well, nothing is drawn.
//!
//! # What proves an echo
//!
//! Nothing is drawn until the program has echoed a character typed since the last break, so
//! text typed at a silent or masked prompt stays hidden. Any real echo counts, including the
//! terminal's own. After `ssh host` and Enter, the terminal still echoes until `ssh` turns echo
//! off to ask for a password. Password letters typed in that interval appear on the screen and
//! prove the run, so letters typed after them can be drawn until the frame with the prompt
//! arrives. The same holds for a program that, without a break, follows an echoed key with a
//! hidden prompt. Frames do not tell the window that echo was turned off.
//!
//! An echo can also belong to text typed before the break. `stale` keeps such text, and an echo
//! that it explains proves nothing. Repeated letters can still, rarely, defeat this check.

use std::collections::VecDeque;
use std::ops::Range;
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthChar;
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_types::data::{BareKey, KeyModifier, KeyWithModifier};

use crate::emulation::screen_buffer::{Occupancy, ScreenBuffer};

/// Mosh's thresholds, as round-trip times: predictions show above the first and stop at the
/// second, and the same for their underline.
const SHOW_ABOVE: Duration = Duration::from_millis(60);
const HIDE_AT: Duration = Duration::from_millis(40);
const UNDERLINE_ABOVE: Duration = Duration::from_millis(160);
const PLAIN_AT: Duration = Duration::from_millis(100);
/// The weight of a new latency measurement is one part in this many.
const SMOOTHING: u32 = 8;
/// Programs wrap words, and swallow the space before them, within this many columns of the
/// right edge.
const WRAP_MARGIN: usize = 4;

/// Text to draw over the last frame until the program shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prediction {
    /// The cursor position in the frame this was computed for.
    pub row: usize,
    pub column: usize,
    /// How many cells left of `column` to cover. `text` starts at the leftmost of them, and
    /// those it does not reach become blank.
    pub cover: usize,
    pub text: String,
    /// Where the cursor belongs after `text`.
    pub cursor_column: usize,
    pub underline: bool,
}

/// Decides what to draw before the server answers. Use one per connection.
#[derive(Debug, Default)]
pub struct Predictor {
    /// How many counted messages were sent, which is also the number of the newest.
    sent: u64,
    handled: u64,
    /// The typed text the program is known to show.
    base: Vec<char>,
    /// What `base` would be if no edit had been forgotten. The echo of such edits may be late.
    unforgotten: Vec<char>,
    /// Edits after `base`, oldest first.
    pending: VecDeque<Edit>,
    /// Edits already in `base` whose echo may still be confused with later text. Those newer
    /// than `echoed` leave `base` as it is.
    unsettled: Vec<Edit>,
    /// The newest edit that must have been echoed for the program to show `base`. A typed
    /// character and the Backspace that removed it leave no trace, so their echo can be late.
    echoed: u64,
    /// `base` began right behind other text, so where its first word starts is unknown.
    joined: bool,
    stale: Stale,
    /// The program has echoed text typed since the last break.
    proven: bool,
    /// The echo pushes text to the right, so the user types in the middle of a line.
    middle: bool,
    anchor: Option<Anchor>,
    /// The last frame with a visible cursor.
    view: Option<View>,
    /// `view` shows `base` directly left of its cursor.
    matched: bool,
    /// A frame without a cursor showed the final text up to the right edge.
    complete_at_edge: bool,
    /// Characters that arrived through the latest uninterrupted echoes of this run.
    arrived: Vec<char>,
    speed: Speed,
}

#[derive(Debug, Clone, Copy)]
struct Edit {
    number: u64,
    change: Change,
    at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Type(char),
    Erase,
}

impl Change {
    fn apply(self, text: &mut Vec<char>) {
        match self {
            Change::Type(character) => text.push(character),
            Change::Erase => {
                text.pop();
            },
        }
    }
}

/// The typed text from `index` on starts at `column` of the cursor's row.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    column: usize,
    index: usize,
}

impl Predictor {
    /// Record a message written to the server. Call this once for each, in order.
    ///
    /// Key, Text and Paste messages are numbered from 1, as the server's handled count
    /// numbers them.
    pub fn sent(&mut self, message: &ClientToServerMsg, now: Instant) {
        match message {
            ClientToServerMsg::Key { key, .. } => {
                self.sent += 1;
                match change(key) {
                    Some(change) => {
                        self.pending.push_back(Edit {
                            number: self.sent,
                            change,
                            at: now,
                        });
                        self.restart_after_empty();
                    },
                    None => self.start_over(),
                }
            },
            ClientToServerMsg::Text(text) | ClientToServerMsg::Paste(text) => {
                self.sent += 1;
                self.apply_unforgotten(self.pending.len());
                let mut line = std::mem::take(&mut self.unforgotten);
                self.forget_run();
                line.extend(text.chars().map(fold));
                self.unforgotten = line;
                // Their echo continues the line, so the text typed next joins the same run.
                self.stale
                    .extend(text.chars().map(|typed| Change::Type(fold(typed))));
            },
            // These can move the focus or the program's cursor. Even plain motion can, with
            // `focus_follows_mouse`.
            ClientToServerMsg::PaneMouse(_) | ClientToServerMsg::Action { .. } => self.start_over(),
            _ => {},
        }
    }

    /// Compare a frame that was just applied with the typed text.
    ///
    /// `columns` are the focused pane's content columns in `screen`. `handled` is the number
    /// of the newest message the server had handled, if the frame carries one.
    pub fn frame(
        &mut self,
        screen: &ScreenBuffer,
        columns: Range<usize>,
        handled: Option<u64>,
        now: Instant,
    ) {
        self.handled = self.handled.max(handled.unwrap_or(0));
        let columns = columns.start..columns.end.min(screen.size().cols);
        if !screen.cursor_is_visible() {
            // Yinz hides the cursor after a character fills the last column, so a frame that
            // shows everything can lack one. It does not say on which row that happened.
            self.complete_at_edge |= self.proven && self.final_text_reaches_edge(screen, columns);
            return;
        }
        self.complete_at_edge = false;
        self.matched = false;
        let before = self.view.take();
        let (row, column) = screen.cursor_position();
        if !columns.contains(&column) {
            self.arrived.clear();
            self.forget_handled();
            return;
        }
        let view = View {
            row,
            column: column - columns.start,
            cells: read_row(screen, row, columns.clone()),
            left: columns.start,
        };
        if self.proven {
            self.follow(before.as_ref(), &view, now);
        } else {
            self.look_for_echo(before.as_ref(), &view, now);
        }
        self.view = Some(view);
        if self.proven {
            self.settle();
        }
    }

    /// What to draw over the last frame, if anything.
    pub fn prediction(&self) -> Option<Prediction> {
        if !self.proven || !self.matched || self.middle || self.complete_at_edge || !self.speed.show
        {
            return None;
        }
        let view = self.view.as_ref()?;
        let text = self.final_text();
        let kept = common_prefix(&self.base, &text);
        // Text before the anchor stands on another row.
        if kept < self.anchor?.index {
            return None;
        }
        let cover = self.base.len() - kept;
        let start = view.column.checked_sub(cover)?;
        let end = (view.column..view.cells.len())
            .find(|column| view.cells[*column].is_border())
            .unwrap_or(view.cells.len());
        let text: String = text[kept..]
            .iter()
            .take(end.saturating_sub(start))
            .collect();
        if cover == 0 && text.is_empty() {
            return None;
        }
        let cursor = (start + text.chars().count()).min(end.saturating_sub(1).max(start));
        Some(Prediction {
            row: view.row,
            column: view.left + view.column,
            cover,
            text,
            cursor_column: view.left + cursor,
            underline: self.speed.underline,
        })
    }

    /// End the run at a key or click whose effect is unknown.
    fn start_over(&mut self) {
        self.forget_run();
        self.stale.end_run();
    }

    fn forget_run(&mut self) {
        let edits = self.unsettled.drain(..).chain(self.pending.drain(..));
        self.stale.extend(edits.map(|edit| edit.change));
        self.reset_run();
    }

    fn reset_run(&mut self) {
        self.base.clear();
        self.unforgotten.clear();
        self.proven = false;
        self.middle = false;
        self.anchor = None;
        self.matched = false;
        self.arrived.clear();
    }

    /// Deleting everything typed is a break, also while the deletion is still pending.
    fn restart_after_empty(&mut self) {
        let mut length = self.base.len();
        let mut emptied = None;
        for (index, edit) in self.pending.iter().enumerate() {
            match edit.change {
                Change::Type(_) => length += 1,
                Change::Erase if length > 1 => length -= 1,
                Change::Erase => {
                    length = 0;
                    emptied = Some(index);
                },
            }
        }
        if let Some(index) = emptied {
            let rest = self.pending.split_off(index + 1);
            self.apply_unforgotten(index + 1);
            let line = std::mem::take(&mut self.unforgotten);
            // The program can still show forgotten text here, and its late echo then runs on
            // into the text typed next. So this does not end the run in `stale`.
            self.forget_run();
            self.unforgotten = line;
            self.pending = rest;
        }
    }

    /// How many pending edits the server has handled.
    fn handled_edits(&self) -> usize {
        self.pending
            .iter()
            .take_while(|edit| edit.number <= self.handled)
            .count()
    }

    /// The program does not show the edits the server has handled. Their echo may still
    /// come, but they are never drawn again.
    fn forget_handled(&mut self) {
        let handled = self.handled_edits();
        if handled == 0 {
            return;
        }
        if self.proven {
            self.settle();
        }
        self.apply_unforgotten(handled);
        let edits = self
            .unsettled
            .drain(..)
            .chain(self.pending.drain(..handled));
        self.stale.extend(edits.map(|edit| edit.change));
        self.base.clear();
        self.proven = false;
        self.anchor = None;
        self.restart_after_empty();
    }

    /// The program shows `text`, which includes the first `edits` pending edits.
    fn show(&mut self, text: Vec<char>, edits: usize) {
        self.apply_unforgotten(edits);
        self.unsettled.extend(self.pending.drain(..edits));
        // Only the edits up to the first that gives `text` must have been echoed.
        if self.base != text {
            let echoed = self.echoed;
            let mut shown = std::mem::take(&mut self.base);
            let first = self
                .unsettled
                .iter()
                .filter(|edit| edit.number > echoed)
                .find(|edit| {
                    edit.change.apply(&mut shown);
                    shown == text
                });
            if let Some(edit) = first {
                self.echoed = edit.number;
            }
        }
        self.base = text;
    }

    /// Drop the edits that the server has handled and the program has echoed.
    fn settle(&mut self) {
        let settled = self.handled.min(self.echoed);
        self.unsettled.retain(|edit| edit.number > settled);
    }

    /// Follow the first `edits` pending edits, which are about to leave the queue.
    fn apply_unforgotten(&mut self, edits: usize) {
        for edit in self.pending.iter().take(edits) {
            edit.change.apply(&mut self.unforgotten);
        }
    }

    fn measure(&mut self, edits: usize, now: Instant) {
        if let Some(newest) = edits.checked_sub(1).and_then(|at| self.pending.get(at)) {
            self.speed.record(now.saturating_duration_since(newest.at));
        }
    }

    /// Find the text a frame shows after an echo was proven.
    fn follow(&mut self, before: Option<&View>, view: &View, now: Instant) {
        let handled = self.handled_edits();
        match self.find(view, handled..=self.pending.len()) {
            Found::State(state) => {
                self.middle |= before.is_some_and(|before| view.pushed_text_since(before));
                self.measure(state.edits, now);
                self.show(state.text, state.edits);
                self.anchor = Some(state.anchor);
                self.matched = true;
            },
            Found::Unclear => self.anchor = None,
            // Without the anchor, the next frame would no longer see that the blanks fit.
            Found::BlanksOrWrap => {},
            Found::Nothing if handled == 0 => {},
            Found::Nothing => {
                // The program ignored handled edits if it still shows the text before them.
                let earlier = self.find(view, 0..=handled - 1);
                if let Found::State(state) = earlier {
                    let ignored = handled - state.edits;
                    self.show(state.text, state.edits);
                    self.apply_unforgotten(ignored);
                    self.settle();
                    let edits = self
                        .unsettled
                        .drain(..)
                        .chain(self.pending.drain(..ignored));
                    self.stale.extend(edits.map(|edit| edit.change));
                    self.proven = false;
                    self.anchor = None;
                    self.restart_after_empty();
                } else {
                    self.forget_handled();
                }
            },
        }
    }

    /// Check whether the cursor moved past characters typed since the last break.
    fn look_for_echo(&mut self, before: Option<&View>, view: &View, now: Instant) {
        if let Some(before) = before {
            if view.advanced_from(before) {
                self.check_advance(before, view, now);
            } else if !view.same_cursor(before) {
                self.arrived.clear();
            }
        }
        if !self.proven {
            self.forget_handled();
        }
    }

    fn check_advance(&mut self, before: &View, view: &View, now: Instant) {
        let cells = &view.cells[before.column..view.column];
        let echo: Vec<char> = cells.iter().map(|cell| cell.character).collect();
        if !view.shows_before(before.column, &self.arrived) {
            self.arrived.clear();
        }
        self.arrived.extend(&echo);
        // How many edits lead to the first text that ends with the echo.
        let mut edits = None;
        // A text that can be the current one, and whether another can be instead.
        let mut current: Option<Vec<char>> = None;
        let mut several = false;
        if cells.iter().all(|cell| cell.plain) {
            let mut text = self.base.clone();
            let mut unforgotten = self.unforgotten.clone();
            let mut consider = |text: &Vec<char>| match &current {
                None => current = Some(text.clone()),
                Some(other) => several |= other != text,
            };
            for (index, edit) in self.pending.iter().enumerate() {
                edit.change.apply(&mut text);
                edit.change.apply(&mut unforgotten);
                let typed = edit.change != Change::Erase && text.ends_with(&echo);
                if typed {
                    edits.get_or_insert(index + 1);
                }
                if typed || unforgotten.ends_with(&echo) {
                    consider(&text);
                }
            }
        }
        let (Some(edits), Some(text)) = (edits, current) else {
            self.arrived.clear();
            return;
        };
        self.middle |= view.pushed_text_since(before);
        // A text without all handled edits cannot be current, so its echo came late.
        if several || edits < self.handled_edits() {
            self.arrived.clear();
            return;
        }
        let new = cells
            .iter()
            .zip(&before.cells[before.column..view.column])
            .any(|(now, then)| now != then && !now.is_blank() && now.character != '*');
        if !new {
            return;
        }
        if self.stale.explains(&self.arrived) {
            return;
        }
        // The start of the typed text is not known yet, so the frame may show all of it.
        let last = self.final_text();
        if last != text && view.standing(&last) == last.len() {
            self.arrived.clear();
            return;
        }
        self.measure(edits, now);
        let standing = view.standing(&text);
        // `edits` are the fewest that explain the echo, and programs echo in order.
        let newest = self.pending[edits - 1].number;
        self.show(text[text.len() - standing..].to_vec(), edits);
        self.echoed = newest;
        self.unforgotten.clone_from(&self.base);
        self.joined = !view.starts_word(view.column - standing);
        self.anchor = Some(Anchor {
            column: view.column - standing,
            index: 0,
        });
        self.proven = true;
        self.matched = true;
        // Programs echo in order, so nothing older can still arrive. `stale` starts afresh, and
        // what arrived so far cannot tell its future entries from new text.
        self.stale.clear();
        self.arrived.clear();
        // The part of the text that does not stand here is gone from `base`.
        self.restart_after_empty();
    }

    /// Find the only text that fits the frame, among those with a number of edits in `edits`.
    fn find(&self, view: &View, edits: std::ops::RangeInclusive<usize>) -> Found {
        let margin = view.cells.len().saturating_sub(WRAP_MARGIN);
        let mut by_column = Best::default();
        let mut by_wrap = Best::default();
        // A text of blanks alone fits the column rule. The blanks can also be an indent, with
        // the typed spaces swallowed, so this selects nothing but makes a wrap doubtful.
        let mut blanks_fit = false;
        // Texts that lack handled edits. The count can come before the echo, and `e` at the
        // left edge can end both `sle` and `slee`, so they still make a wrap doubtful.
        let mut outdated_wrap = Best::default();
        // Texts of one word that would fit a wrap if the start of that word were known.
        let mut by_joined_word = Best::default();
        let mut reached_margin = false;
        let mut text = self.base.clone();
        for count in 0..=*edits.end() {
            if let Some(edit) = count.checked_sub(1).and_then(|at| self.pending.get(at)) {
                edit.change.apply(&mut text);
            }
            if !edits.contains(&count) {
                if let Some(length) = view.fits_wrap(&text, self.joined, false) {
                    outdated_wrap.offer(length, &text, count);
                }
                continue;
            }
            if let Some(anchor) = self.anchor
                && text.len() >= anchor.index
            {
                reached_margin |= anchor.column + text.len() - anchor.index >= margin;
            }
            let anchored = view.fits_anchor(&text, self.anchor);
            let column = anchored
                .filter(|length| text.iter().rev().take(*length).any(|typed| *typed != ' '));
            blanks_fit |= anchored.is_some() && column.is_none();
            let wrap = view.fits_wrap(&text, self.joined, false);
            if let Some(length) = column {
                by_column.offer(length, &text, count);
            }
            if let Some(length) = wrap {
                by_wrap.offer(length, &text, count);
            }
            if self.joined && view.standing(&text) == text.len() {
                by_joined_word.offer(text.len(), &text, count);
            }
            // At the margin the program may have taken a space without showing it.
            if column.is_none() && wrap.is_none() && view.column >= margin {
                let blanks = text.iter().rev().take_while(|typed| **typed == ' ');
                for hidden in 1..=blanks.take(view.column).count() {
                    let visible = &text[..text.len() - hidden];
                    if view.fits_anchor(visible, self.anchor).is_some()
                        || view.fits_wrap(visible, self.joined, false).is_some()
                    {
                        return Found::Unclear;
                    }
                }
            }
        }
        if by_column.tied {
            return Found::Unclear;
        }
        if let Some(column) = by_column.state {
            let other = [by_wrap, by_joined_word].iter().any(|best| {
                best.tied
                    || best
                        .state
                        .as_ref()
                        .is_some_and(|wrapped| wrapped.text != column.text)
            });
            return if other && (reached_margin || view.opens_row(&column.text)) {
                Found::Unclear
            } else {
                column.at(view.column)
            };
        }
        match by_wrap.state {
            Some(_) if blanks_fit => Found::BlanksOrWrap,
            Some(_) if by_wrap.tied => Found::Unclear,
            Some(wrapped)
                if outdated_wrap.state.as_ref().is_some_and(|old| {
                    old.length >= wrapped.length && (outdated_wrap.tied || old.text != wrapped.text)
                }) =>
            {
                Found::Unclear
            },
            Some(wrapped) => wrapped.at(view.column),
            None => Found::Nothing,
        }
    }

    fn final_text(&self) -> Vec<char> {
        let mut text = self.base.clone();
        for edit in &self.pending {
            edit.change.apply(&mut text);
        }
        text
    }

    fn final_text_reaches_edge(&self, screen: &ScreenBuffer, columns: Range<usize>) -> bool {
        let text = self.final_text();
        (0..screen.size().rows).any(|row| {
            let cells = read_row(screen, row, columns.clone());
            let view = View {
                row,
                column: cells.len(),
                cells,
                left: columns.start,
            };
            view.fits_anchor(&text, self.anchor).is_some()
                || view.fits_wrap(&text, self.joined, true).is_some()
        })
    }
}

/// The edit a key makes to the typed text, or `None` if it is a break.
fn change(key: &KeyWithModifier) -> Option<Change> {
    match key.bare_key {
        BareKey::Backspace if key.key_modifiers.is_empty() => Some(Change::Erase),
        BareKey::Char(character)
            if key
                .key_modifiers
                .iter()
                .all(|modifier| *modifier == KeyModifier::Shift) =>
        {
            // The keyboard layout already applied Shift. With Caps Lock it types `a`.
            (character.width() == Some(1)).then(|| Change::Type(fold(character)))
        },
        _ => None,
    }
}

/// Programs show a typed space as either kind.
fn fold(character: char) -> char {
    if character == '\u{a0}' {
        ' '
    } else {
        character
    }
}

fn common_prefix(one: &[char], other: &[char]) -> usize {
    one.iter()
        .zip(other)
        .take_while(|(one, other)| one == other)
        .count()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    character: char,
    /// One column holding one character. Other cells match no typed text.
    plain: bool,
}

impl Cell {
    fn is_blank(self) -> bool {
        self.plain && self.character == ' '
    }

    fn is_border(self) -> bool {
        ('\u{2500}'..='\u{257f}').contains(&self.character)
    }

    fn shows(self, typed: char) -> bool {
        self.plain && self.character == typed
    }
}

fn read_row(screen: &ScreenBuffer, row: usize, columns: Range<usize>) -> Vec<Cell> {
    columns
        .map(|column| Cell {
            character: fold(screen.cell(row, column).character()),
            plain: screen.occupancy(row, column) == Occupancy::Single
                && screen.cluster_at(row, column).is_none()
                && !screen.is_group_continuation(row, column),
        })
        .collect()
}

/// The cursor's row within the pane's columns.
#[derive(Debug)]
struct View {
    row: usize,
    /// The cursor's column, counted from `left`.
    column: usize,
    cells: Vec<Cell>,
    /// The pane's first column on the screen.
    left: usize,
}

impl View {
    fn same_row(&self, before: &View) -> bool {
        self.row == before.row && self.left == before.left && self.cells.len() == before.cells.len()
    }

    fn same_cursor(&self, before: &View) -> bool {
        self.same_row(before) && self.column == before.column
    }

    fn advanced_from(&self, before: &View) -> bool {
        self.same_row(before) && self.column > before.column
    }

    /// How many characters at the end of `text` stand directly left of the cursor.
    fn standing(&self, text: &[char]) -> usize {
        text.iter()
            .rev()
            .zip(self.cells[..self.column].iter().rev())
            .take_while(|(typed, cell)| cell.shows(**typed))
            .count()
    }

    fn shows_before(&self, column: usize, text: &[char]) -> bool {
        column.checked_sub(text.len()).is_some_and(|start| {
            self.cells[start..column]
                .iter()
                .zip(text)
                .all(|(cell, typed)| cell.shows(*typed))
        })
    }

    fn starts_word(&self, column: usize) -> bool {
        column.checked_sub(1).is_none_or(|before| {
            let cell = self.cells[before];
            cell.is_blank() || cell.is_border()
        })
    }

    /// Whether only an indent stands before the last word of `text`, which ends at the cursor.
    fn opens_row(&self, text: &[char]) -> bool {
        let typed = text.iter().rev();
        let blanks = typed.clone().take_while(|typed| **typed == ' ').count();
        let word = typed
            .skip(blanks)
            .take_while(|typed| **typed != ' ')
            .count();
        self.cells[..self.column.saturating_sub(blanks + word)]
            .iter()
            .all(|cell| cell.is_blank())
    }

    /// The column rule: the cursor column tells how much text has arrived on this row.
    /// Returns how much of `text` stands on it.
    fn fits_anchor(&self, text: &[char], anchor: Option<Anchor>) -> Option<usize> {
        let anchor = anchor?;
        let length = text.len().checked_sub(anchor.index)?;
        (length > 0
            && anchor.column + length == self.column
            && self.shows_before(self.column, &text[anchor.index..]))
        .then_some(length)
    }

    /// The wrap rule: the last word of `text`, with the spaces after it, stands left of the
    /// cursor, or as much of it as fits back to the left edge. Returns that length.
    ///
    /// With `joined`, `text` begins right behind other text.
    /// `at_edge` is for a full row, where a false fit only hides. It also accepts a row filled
    /// by the spaces after the word, and a word whose start is no longer known.
    fn fits_wrap(&self, text: &[char], joined: bool, at_edge: bool) -> Option<usize> {
        let before_cursor = &self.cells[..self.column];
        // One more than fits is enough to know that a word does not fit.
        let limit = self.column + 1;
        let from_end = || text.iter().rev().copied();
        let blanks = from_end()
            .take(limit)
            .take_while(|typed| *typed == ' ')
            .count();
        let word = from_end()
            .skip(blanks)
            .take(limit)
            .take_while(|typed| *typed != ' ')
            .count();
        let length = blanks + word;
        let standing = self.standing(text);
        // The start of the first word is on the screen only if nothing stood before it.
        if joined && length >= text.len() && !at_edge {
            return None;
        }
        if word > 0 && standing >= length {
            let start = self.column - length;
            if at_edge || self.starts_word(start) {
                return Some(length);
            }
        }
        let indent = before_cursor
            .iter()
            .take_while(|cell| cell.is_blank())
            .count();
        let part = self.column - indent;
        if part == 0 {
            return (at_edge && self.column > 0 && standing >= self.column).then_some(self.column);
        }
        (part < length && standing >= part).then_some(part)
    }

    /// Whether the text right of the old cursor moved along with the cursor.
    fn pushed_text_since(&self, before: &View) -> bool {
        if !self.advanced_from(before) {
            return false;
        }
        let distance = self.column - before.column;
        let after = &before.cells[before.column..];
        let gap = after.iter().take_while(|cell| cell.is_blank()).count();
        let run = after[gap..]
            .iter()
            .take_while(|cell| !cell.is_blank() && !cell.is_border())
            .count();
        let start = before.column + gap;
        let old = &before.cells[start..start + run];
        // The cell after the run tells `aaa` that stayed from `aaa` pushed by another `a`.
        let stayed = self.cells[start..]
            .iter()
            .take(run + 1)
            .eq(before.cells[start..].iter().take(run + 1));
        let moved = self.cells.get(start + distance..).unwrap_or_default();
        let visible = run.min(moved.len());
        visible > 0 && !stayed && moved[..visible] == old[..visible]
    }
}

enum Found {
    State(State),
    /// Several texts fit, so none can be chosen.
    Unclear,
    /// Blanks fit where the text started, but a word also fits as if it had wrapped.
    BlanksOrWrap,
    Nothing,
}

struct State {
    text: Vec<char>,
    /// How many pending edits `text` includes.
    edits: usize,
    anchor: Anchor,
}

/// The text with the longest fit so far.
#[derive(Default)]
struct Best {
    state: Option<Fit>,
    /// Another text fits as well as `state`.
    tied: bool,
}

struct Fit {
    text: Vec<char>,
    edits: usize,
    length: usize,
}

impl Best {
    fn offer(&mut self, length: usize, text: &[char], edits: usize) {
        match &self.state {
            Some(best) if best.length > length => {},
            // The same text after more edits looks the same. The first claims the least.
            Some(best) if best.length == length => self.tied |= best.text != text,
            _ => {
                self.state = Some(Fit {
                    text: text.to_vec(),
                    edits,
                    length,
                });
                self.tied = false;
            },
        }
    }
}

impl Fit {
    fn at(self, column: usize) -> Found {
        Found::State(State {
            anchor: Anchor {
                column: column - self.length,
                index: self.text.len() - self.length,
            },
            text: self.text,
            edits: self.edits,
        })
    }
}

/// Text from before the current run, or given up in it, whose echo may still arrive.
#[derive(Debug, Default)]
struct Stale {
    runs: Vec<Vec<Change>>,
    /// The last run can still grow.
    open: bool,
}

impl Stale {
    fn extend(&mut self, changes: impl Iterator<Item = Change>) {
        let mut changes = changes.peekable();
        if changes.peek().is_none() {
            return;
        }
        if !self.open {
            self.runs.push(Vec::new());
            self.open = true;
        }
        if let Some(run) = self.runs.last_mut() {
            run.extend(changes);
        }
    }

    fn end_run(&mut self) {
        self.open = false;
    }

    fn clear(&mut self) {
        self.runs.clear();
        self.open = false;
    }

    /// Whether `echo` could be the end of what an older run showed at some point.
    fn explains(&self, echo: &[char]) -> bool {
        self.runs.iter().any(|run| {
            let mut text = Vec::new();
            run.iter().any(|change| {
                change.apply(&mut text);
                text.ends_with(echo)
            })
        })
    }
}

/// How slow the link is, and what that asks for.
#[derive(Debug)]
struct Speed {
    latency: Option<Duration>,
    show: bool,
    underline: bool,
}

impl Default for Speed {
    /// The link counts as slow until it is measured.
    fn default() -> Self {
        Self {
            latency: None,
            show: true,
            underline: true,
        }
    }
}

impl Speed {
    fn record(&mut self, sample: Duration) {
        let latency = match self.latency {
            Some(latency) => (latency * (SMOOTHING - 1) + sample) / SMOOTHING,
            None => sample,
        };
        self.latency = Some(latency);
        self.show = latency > SHOW_ABOVE || (self.show && latency > HIDE_AT);
        self.underline = latency > UNDERLINE_ABOVE || (self.underline && latency > PLAIN_AT);
    }
}

#[cfg(test)]
#[path = "unit/prediction_props.rs"]
mod props;
#[cfg(test)]
#[path = "unit/prediction_tests.rs"]
mod tests;
