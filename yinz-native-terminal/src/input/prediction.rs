//! Predicts typed text that the program has not echoed yet.
//!
//! [`Predictor`] takes the input messages sent, the frames applied, the count of input the
//! server has handled and the time. It returns the text to draw at the cursor until the echo
//! arrives. It knows nothing about windows or links, and of particular programs only what an empty
//! composer of Claude or Codex looks like, see [`crate::input::composer`].
//!
//! The text typed since the last break is kept as `base`, which the program is known to show,
//! and a queue of pending edits. Applying the first few edits to `base` gives every text the
//! program can be showing. Each frame selects one of them by what stands left of the cursor,
//! on whatever row the cursor is. The prediction is the difference between that text and the
//! final one. Whenever two texts fit equally well, nothing is drawn.
//!
//! # What proves an echo
//!
//! Outside of an empty composer, nothing is drawn until the program has echoed a character typed
//! since the last break, so text typed at a silent or masked prompt stays hidden. Any real echo counts, including the
//! terminal's own. After `ssh host` and Enter, the terminal still echoes until `ssh` turns echo
//! off to ask for a password. Password letters typed in that interval appear on the screen and
//! prove the run, so letters typed after them can be drawn until the frame with the prompt
//! arrives. The same holds for a program that, without a break, follows an echoed key with a
//! hidden prompt. Frames do not tell the window that echo was turned off.
//!
//! An echo can also belong to text typed before the break. `stale` keeps such text, and an echo
//! that it explains, alone or together with the text typed after it, proves nothing. Repeated
//! letters can still, rarely, defeat this check.
//!
//! # Empty composers
//!
//! An empty composer of Claude or Codex shows what is typed, so a letter typed while it is on the
//! screen starts a run that counts as proven, with an empty `base`. `!` and `?` are the exceptions:
//! both programs act on them there. A first digit starts no run either, because Claude can take it
//! as an answer beside the empty composer. It waits for its echo. Such a composer run also differs
//! from others in that the empty text is a text the program can show, so deleting everything does
//! not end it.
//!
//! The composer on the screen can be out of date, or the letter can be meant for something else.
//! A run therefore starts only if
//!
//! - no edit is pending. Letters typed before the composer appeared can have answered a dialog;
//! - the server has handled everything sent before the letter, and pointer motion, which is not
//!   counted, is followed by a handled key or [`MOTION_SETTLES`] old;
//! - the pane has proved itself since something was sent that no frame showed, or that can send
//!   later letters elsewhere. Handled input was passed on, but a stalled program can show it any
//!   time later. And after Ctrl+n, for example, `h` resizes a pane while the composer stays on the
//!   screen. `proved_panes` holds the panes that showed an echo since. A first `!` or `?` does not
//!   count as unshown, because the letter after it still comes first in the text. But `!` starts a
//!   shell mode in which the next mark is text, so a mark after an unanswered `!` does count.
//!
//! In every other case the letters wait for an echo, as they do anywhere else.
//!
//! # What a break leaves drawn
//!
//! Text drawn before a plain Enter or a pointer message was proven, and neither deletes it, so
//! `kept` holds a copy of the run that ended. It follows later frames but receives no input, so
//! nothing typed after the break is ever added to it. Input that can delete or move the text ends
//! it at once, and every other break hides the text as well. A frame that the text typed after the
//! break explains as well ends it too, see [`Kept`].
//!
//! Deleting everything typed is a break too. If echoed letters are still on the screen then, `kept`
//! holds a copy that only covers them, so that they do not come back until the program deletes them.
//! More text or another Backspace does not end that copy, but such a frame does.
//!
//! # Text without an answer
//!
//! On a link that went silent, text drawn like the program's own would look accepted. Once the
//! oldest input behind a prediction is [`UNANSWERED`] old, the text is underlined at any speed.

use std::collections::{BTreeSet, VecDeque};
use std::ops::Range;
use std::time::{Duration, Instant};

use unicode_width::UnicodeWidthChar;
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_types::data::{BareKey, KeyModifier, KeyWithModifier};
use yinz_types::input::actions::Action;
use yinz_types::mouse::{MouseEvent, MouseEventType};

use crate::emulation::screen_buffer::{Occupancy, ScreenBuffer};
use crate::input::composer::{self, PaneRow};

/// Mosh's thresholds, as round-trip times: predictions show above the first and stop at the
/// second, and the same for their underline.
const SHOW_ABOVE: Duration = Duration::from_millis(60);
const HIDE_AT: Duration = Duration::from_millis(40);
const UNDERLINE_ABOVE: Duration = Duration::from_millis(160);
const PLAIN_AT: Duration = Duration::from_millis(100);
/// How many of the newest latency measurements count.
const RECENT: usize = 8;
/// Few links have longer round trips than this, but many stalls are longer. A quick answer among
/// such measurements is more likely to show a fast link that stalls than a slow link.
const LIKELY_STALL_ABOVE: Duration = Duration::from_millis(250);
/// Input this old that the program has not shown marks its prediction as unconfirmed. The window's
/// notice about a silent tunnel takes as long.
const UNANSWERED: Duration = Duration::from_secs(3);
/// Programs wrap words, and swallow the space before them, within this many columns of the
/// right edge.
const WRAP_MARGIN: usize = 4;
/// Pointer motion can move the focus, and the server does not count it. A frame has shown the
/// result after this time.
const MOTION_SETTLES: Duration = Duration::from_secs(1);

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
    /// How many cells from `column` on lose what they show, because `text` replaces a
    /// placeholder. Those that `text` does not reach become blank.
    pub clear: usize,
    /// Where the cursor belongs after `text`.
    pub cursor_column: usize,
    pub underline: bool,
}

/// Decides what to draw before the server answers. Use one per connection.
#[derive(Debug, Default, Clone)]
pub struct Predictor {
    /// How many counted messages were sent, which is also the number of the newest.
    sent: u64,
    handled: u64,
    /// The typed text the program is known to show.
    base: Vec<char>,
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
    /// Edits from before the current run, or given up in it, whose echo may still arrive, oldest
    /// first. A break does not separate them: one frame can show the text on both sides of it.
    stale: Vec<Change>,
    /// How many entries of `stale` are from before the last input that can send later letters
    /// elsewhere.
    stale_before: usize,
    /// The text from before `stale` and `unsettled`. It was echoed, but a program that wraps a
    /// word or redraws its line prints it again.
    settled: Vec<char>,
    /// The program has echoed text typed since the last break.
    proven: bool,
    /// The echo pushes text to the right, so the user types in the middle of a line.
    middle: bool,
    anchor: Option<Anchor>,
    /// The run started in an empty composer. Only while `proven`.
    composer: Option<ComposerRun>,
    /// The panes that echoed text since some was last left unshown, or since input that can send
    /// later letters elsewhere. `None` while neither happened, so every pane counts as proved.
    proved_panes: Option<BTreeSet<u64>>,
    /// A `!` was typed in an empty composer, and no text typed after it was echoed yet. The program
    /// can be in its shell mode by now, where the next `!` or `?` is text.
    unsettled_shell: bool,
    /// The last pointer motion: how many counted messages came before it, and when it was sent.
    motion: Option<(u64, Instant)>,
    /// The last frame with a visible cursor.
    view: Option<View>,
    /// The last frame of any kind hid the cursor.
    cursor_hidden: bool,
    /// `view` shows `base` directly left of its cursor.
    matched: bool,
    /// A frame without a cursor showed the final text up to the right edge.
    complete_at_edge: bool,
    /// Characters that arrived through the latest uninterrupted echoes of this run.
    arrived: Vec<char>,
    speed: Speed,
    /// The oldest pending edit has waited for [`UNANSWERED`].
    overdue: bool,
    /// The run that the last Enter, pointer message or complete deletion ended, while its
    /// prediction is still drawn.
    kept: Option<Box<Kept>>,
}

#[derive(Debug, Clone, Copy)]
struct ComposerRun {
    /// The pane it started in, if the frame had a number for it.
    pane: Option<u64>,
    /// A frame showed visible text of the run.
    confirmed: bool,
}

/// A copy of a run that ended. It receives no input.
///
/// If everything in the run was deleted, the copy covers what the program still shows of it.
/// Otherwise it draws what the program does not show yet.
///
/// A frame with the text typed next must not be taken for one from before it. After `b `, motion
/// and `b`, the second `b` can look like the first one on a new row. The server's count cannot tell,
/// because it can come after the echo. Once there is such text, the copy therefore follows frames
/// only on the cells where the run stood, and ends at the first frame that the later text explains
/// as well. `gti` stays covered while `git` replaces it, but a lone `g` can be the old one or the
/// new one.
#[derive(Debug, Clone)]
struct Kept {
    run: Predictor,
    /// What was typed or deleted after the run ended, as one line for each place where the text
    /// can start. Empty if there was no such input.
    later: Vec<LaterText>,
}

/// Input after a run, up to the present. The program can show the text after any of it.
#[derive(Debug, Default, Clone)]
struct LaterText {
    /// The text of the run, if the input continues it.
    before: Vec<char>,
    changes: Vec<Change>,
    /// `before` after all of `changes`.
    text: Vec<char>,
    /// How many Backspaces met no text here. They deleted text from before the run, or nothing, so
    /// the text starts at most this many cells left of the run.
    deleted_before: usize,
    /// An Enter came first, so the text can start in any column.
    anywhere: bool,
}

impl LaterText {
    fn continuing(run: Vec<char>) -> Self {
        Self {
            text: run.clone(),
            before: run,
            ..Default::default()
        }
    }

    fn push(&mut self, change: Change) {
        if change == Change::Erase && self.text.is_empty() {
            self.deleted_before += 1;
        }
        change.apply(&mut self.text);
        self.changes.push(change);
    }

    /// Whether the text, after some of its changes, can be what stands left of the cursor. `run`
    /// is where the text of the run stood.
    fn explains(&self, view: &View, run: Anchor) -> bool {
        let mut text = self.before.clone();
        self.changes.iter().any(|change| {
            change.apply(&mut text);
            self.can_show(&text, view, run)
        })
    }

    fn can_show(&self, text: &[char], view: &View, run: Anchor) -> bool {
        let margin = view.cells.len().saturating_sub(WRAP_MARGIN);
        // Whether the text can start in any column, because a new prompt or a wrap moved it.
        let moves = self.anywhere || run.index > 0 || run.column + text.len() >= margin;
        // Whether it can continue from the row above. Backspace can have gone back to that row.
        let wraps = moves || self.deleted_before > run.column;
        // At the margin the program may have taken a space without showing it.
        let swallowed = text.iter().rev().take_while(|typed| **typed == ' ').count();
        let hidden = if wraps { swallowed } else { 0 };
        (0..=hidden).any(|hidden| {
            let visible = &text[..text.len() - hidden];
            let standing = view.standing(visible);
            if standing == 0 {
                return false;
            }
            let start = view.column - standing;
            let leftmost = run.column.saturating_sub(self.deleted_before);
            let whole = standing == visible.len();
            (whole && (moves || (leftmost..=run.column).contains(&start)))
                || (wraps && view.cells[..start].iter().all(|cell| cell.is_blank()))
        })
    }
}

impl Kept {
    /// Whether the copy stays after `change`. `starts` tells that no text was typed since the
    /// last break.
    fn outlasts(&mut self, change: Change, starts: bool) -> bool {
        let deleted = self.run.is_deleted();
        if !deleted {
            // Typing a letter again that the copy is about to delete makes the final text look
            // like one that the copy takes for unfinished.
            let deletes = |edit: &Edit| edit.change == Change::Erase;
            if change == Change::Erase || self.run.pending.iter().any(deletes) {
                return false;
            }
        }
        // After a pointer message, or after keys that the program seems to have ignored, the
        // text can also start afresh.
        let afresh = match self.later.last() {
            None => Some(LaterText::default()),
            Some(last) => (starts && !last.text.is_empty()).then(|| LaterText {
                deleted_before: last.deleted_before,
                anywhere: last.anywhere,
                ..Default::default()
            }),
        };
        if !deleted && self.later.is_empty() {
            self.later
                .push(LaterText::continuing(self.run.final_text()));
        }
        self.later.extend(afresh);
        for later in &mut self.later {
            later.push(change);
        }
        true
    }

    /// A plain Enter was sent. A new prompt can stand on the same row.
    fn entered(&mut self) {
        let waits = |last: &LaterText| last.anywhere && last.changes.is_empty();
        if self.run.is_deleted() && !self.later.last().is_some_and(waits) {
            self.later.push(LaterText {
                anywhere: true,
                ..Default::default()
            });
        }
    }

    /// Whether the copy stays after a frame.
    fn follow(
        &mut self,
        screen: &ScreenBuffer,
        pane_row: &PaneRow,
        handled: Option<u64>,
        now: Instant,
    ) -> bool {
        let place = self.run.place();
        self.run.run_frame(screen, pane_row, handled, now);
        if self.run.run_prediction().is_none() {
            return false;
        }
        if self.later.is_empty() {
            return true;
        }
        let (Some(view), Some(anchor)) = (&self.run.view, self.run.anchor) else {
            return false;
        };
        self.run.place() == place && !self.later.iter().any(|later| later.explains(view, anchor))
    }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Anchor {
    column: usize,
    index: usize,
}

/// Where the text of a composer starts.
const COMPOSER_START: Anchor = Anchor {
    column: composer::TEXT_COLUMN,
    index: 0,
};

impl Predictor {
    /// A mapped shortcut can look like printable text. Count only keys, never
    /// clicks, and require fresh evidence of echo after either kind of move.
    pub(crate) fn navigation(&mut self, counted: bool) {
        self.sent += u64::from(counted);
        self.kept = None;
        self.end_run();
        self.distrust_panes();
        self.stale_before = self.stale.len();
    }

    /// Record a message written to the server. Call this once for each, in order.
    ///
    /// Key, Text and Paste messages are numbered from 1, as the server's handled count
    /// numbers them.
    pub fn sent(&mut self, message: &ClientToServerMsg, now: Instant) {
        match message {
            ClientToServerMsg::Key { key, .. } => {
                self.sent += 1;
                match change(key) {
                    Some(change) => self.edit(change, now),
                    None => {
                        if key.bare_key == BareKey::Enter && key.key_modifiers.is_empty() {
                            self.keep_drawn();
                            if let Some(kept) = &mut self.kept {
                                kept.entered();
                            }
                        } else {
                            self.kept = None;
                        }
                        self.end_run();
                    },
                }
            },
            ClientToServerMsg::Text(text) | ClientToServerMsg::Paste(text) => {
                self.sent += 1;
                self.kept = None;
                self.end_run();
                self.stale
                    .extend(text.chars().map(|typed| Change::Type(fold(typed))));
                self.distrust_panes();
            },
            // These can move the focus or the program's cursor. Even plain motion can, with
            // `focus_follows_mouse`.
            ClientToServerMsg::PaneMouse(_)
            | ClientToServerMsg::Mouse { .. }
            | ClientToServerMsg::Action { .. } => {
                self.keep_drawn();
                self.end_run();
                if is_motion(message) {
                    self.motion = Some((self.sent, now));
                    if self.unsettled_shell {
                        // An echo in the next pane says nothing about the one with the `!`.
                        self.distrust_panes();
                    }
                }
            },
            _ => {},
        }
        if can_redirect(message) {
            self.distrust_panes();
            self.stale_before = self.stale.len();
        }
        self.check_overdue(now);
    }

    /// A character was typed or deleted.
    fn edit(&mut self, change: Change, now: Instant) {
        let starts = self.is_deleted();
        // Claude can take a first digit as an answer and leave the composer empty.
        let can_answer = starts && matches!(change, Change::Type(typed) if typed.is_ascii_digit());
        if can_answer && self.composer.is_some() {
            self.keep_drawn();
            self.leave_composer();
        }
        self.kept.take_if(|kept| !kept.outlasts(change, starts));
        if let Change::Type(typed) = change {
            let in_composer = self.composer.is_some() || self.shown_composer().is_some();
            if starts && in_composer && matches!(typed, '!' | '?') {
                // The program acts on it instead of inserting it.
                self.keep_drawn();
                self.end_run();
                if self.unsettled_shell {
                    // Or it inserts it, and no frame showed that.
                    self.stale.push(change);
                    self.distrust_panes();
                }
                self.unsettled_shell |= typed == '!';
                return;
            }
            self.leave_changed_composer();
            if !can_answer {
                self.start_in_composer(now);
            }
        }
        self.pending.push_back(Edit {
            number: self.sent,
            change,
            at: now,
        });
        if self.composer.is_none() {
            if self.is_deleted() {
                self.keep_drawn();
            }
            self.restart_after_empty();
        }
    }

    /// The last frame, if it shows an empty composer and the cursor in it.
    fn shown_composer(&self) -> Option<&View> {
        self.view
            .as_ref()
            .filter(|view| !self.cursor_hidden && view.empty_composer)
    }

    /// Before a letter is added: it was not typed at the composer if the last frame shows
    /// something else.
    fn leave_changed_composer(&mut self) {
        let Some(run) = self.composer else {
            return;
        };
        let same_pane = self.view.as_ref().is_some_and(|view| view.pane == run.pane);
        if self.matched && same_pane && !self.cursor_hidden {
            return;
        }
        self.leave_composer();
    }

    /// Go on as an ordinary run, which needs an echo unless the program shows some of its text.
    fn leave_composer(&mut self) {
        if self.base.is_empty() {
            self.drop_proof();
        }
        self.composer = None;
        self.restart_after_empty();
    }

    /// Start a run with the letter that was just sent, if an empty composer is sure to show it.
    fn start_in_composer(&mut self, now: Instant) {
        if self.proven || !self.base.is_empty() || !self.pending.is_empty() {
            return;
        }
        let Some(pane) = self.shown_composer().map(|view| view.pane) else {
            return;
        };
        let all_handled = self.handled + 1 >= self.sent;
        let motion_settled = self.motion.is_none_or(|(sent, at)| {
            self.handled > sent || now.saturating_duration_since(at) >= MOTION_SETTLES
        });
        let proved = match &self.proved_panes {
            None => true,
            Some(proved) => pane.is_some_and(|pane| proved.contains(&pane)),
        };
        if !all_handled || !motion_settled || !proved {
            return;
        }
        self.reset_run();
        self.kept = None;
        self.joined = false;
        self.complete_at_edge = false;
        self.proven = true;
        self.matched = true;
        self.anchor = Some(COMPOSER_START);
        self.composer = Some(ComposerRun {
            pane,
            confirmed: false,
        });
    }

    /// Text was sent that no frame showed, or input that can send later letters elsewhere. Which
    /// pane gets it is not always known, so every pane has to echo something again.
    fn distrust_panes(&mut self) {
        self.proved_panes = Some(BTreeSet::new());
    }

    fn prove_pane(&mut self, pane: Option<u64>) {
        if let (Some(proved), Some(pane)) = (&mut self.proved_panes, pane) {
            proved.insert(pane);
        }
    }

    /// Text that a frame can show late proves its pane too, once it is there. Text typed before
    /// `stale_before` does not, because later letters can go elsewhere.
    fn prove_by_late_text(&mut self) {
        let Some(view) = self.view.as_ref().filter(|_| !self.stale.is_empty()) else {
            return;
        };
        if self.cursor_hidden || self.proved_panes.is_none() || view.empty_composer {
            return;
        }
        let (older, newer) = self.stale.split_at(self.stale_before);
        // What the row can end with without any of the newer text.
        let is_older = |text: &[char]| {
            let mut line = self.settled.clone();
            line.ends_with(text)
                || older.iter().any(|change| {
                    change.apply(&mut line);
                    line.ends_with(text)
                })
        };
        let shows = |text: &[char]| {
            let standing = view.standing(text);
            let shown = &text[text.len() - standing..];
            let before = &view.cells[..view.column - standing];
            shown.iter().any(|typed| *typed != ' ')
                && (standing == text.len() || before.iter().all(|cell| cell.is_blank()))
                && !is_older(shown)
        };
        let mut text = Vec::new();
        for change in newer {
            change.apply(&mut text);
        }
        let shown = !newer.is_empty()
            && (shows(&text)
                || self.pending.iter().any(|edit| {
                    edit.change.apply(&mut text);
                    shows(&text)
                }));
        if shown {
            let pane = view.pane;
            self.prove_pane(pane);
        }
    }

    /// Nothing older than the current run can still arrive.
    fn clear_stale(&mut self) {
        self.stale.clear();
        self.stale_before = 0;
        self.unsettled_shell = false;
    }

    /// The general rules apply to the edits still pending.
    fn drop_proof(&mut self) {
        self.proven = false;
        self.composer = None;
        self.anchor = None;
        self.matched = false;
    }

    /// Compare a frame that was just applied with the typed text.
    ///
    /// `pane_row` tells where `screen` shows the focused pane's content. `handled` is the number
    /// of the newest message the server had handled, if the frame carries one.
    pub fn frame(
        &mut self,
        screen: &ScreenBuffer,
        pane_row: &PaneRow,
        handled: Option<u64>,
        now: Instant,
    ) {
        self.cursor_hidden = !screen.cursor_is_visible();
        self.run_frame(screen, pane_row, handled, now);
        self.prove_by_late_text();
        if self.proven || !screen.cursor_is_visible() {
            self.kept = None;
        }
        self.kept
            .take_if(|kept| !kept.follow(screen, pane_row, handled, now));
        self.check_overdue(now);
    }

    /// Note whether the text has waited too long for an answer. Input and frames do this too, so
    /// it is only needed at [`Self::overdue_at`].
    pub fn check_overdue(&mut self, now: Instant) {
        let oldest = self.pending.front();
        self.overdue =
            oldest.is_some_and(|edit| now.saturating_duration_since(edit.at) >= UNANSWERED);
        if let Some(kept) = &mut self.kept {
            kept.run.check_overdue(now);
        }
    }

    /// What to draw over the last frame, if anything.
    pub fn prediction(&self) -> Option<Prediction> {
        self.run_prediction()
            .or_else(|| self.kept.as_ref()?.run.run_prediction())
    }

    /// Content-free diagnostics for the forwarded window's continuous typing probe.
    #[cfg(any(test, feature = "attachment-test-support"))]
    pub(crate) fn typing_status(&self) -> (usize, Option<&'static str>) {
        let quick = self
            .speed
            .recent
            .iter()
            .filter(|&&sample| sample <= HIDE_AT)
            .count();
        let blocked = if !self.proven {
            Some("unproven")
        } else if !self.matched {
            Some("unmatched")
        } else if self.middle {
            Some("middle")
        } else if self.complete_at_edge {
            Some("edge")
        } else if !self.speed.show {
            Some("fast-link")
        } else if self.prediction().is_none() {
            Some("no-overlay")
        } else {
            None
        };
        (quick, blocked)
    }

    /// When the prediction becomes underlined because nothing answered it, unless it already is.
    pub fn overdue_at(&self) -> Option<Instant> {
        let drawn = if self.run_prediction().is_some() {
            self
        } else {
            let kept = &self.kept.as_ref()?.run;
            kept.run_prediction().map(|_| kept)?
        };
        let oldest = drawn.pending.front().filter(|_| !drawn.overdue)?;
        Some(oldest.at + UNANSWERED)
    }

    /// Before a break: keep what is drawn. An older copy stays.
    fn keep_drawn(&mut self) {
        if self.kept.is_none() && self.run_prediction().is_some() {
            self.kept = Some(Box::new(Kept {
                run: self.clone(),
                later: Vec::new(),
            }));
        }
    }

    /// Nothing typed since the last break is left.
    fn is_deleted(&self) -> bool {
        self.final_text().is_empty()
    }

    /// Where the text stands on the screen.
    fn place(&self) -> Option<(usize, usize, Anchor)> {
        let view = self.view.as_ref()?;
        Some((view.row, view.left, self.anchor?))
    }

    /// [`Self::frame`] for the current run alone.
    fn run_frame(
        &mut self,
        screen: &ScreenBuffer,
        pane_row: &PaneRow,
        handled: Option<u64>,
        now: Instant,
    ) {
        self.handled = self.handled.max(handled.unwrap_or(0));
        let columns = pane_row.columns.start..pane_row.columns.end.min(screen.size().cols);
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
            self.drop_unconfirmed_composer();
            self.forget_handled();
            return;
        }
        let view = View {
            row,
            column: column - columns.start,
            cells: read_row(screen, row, columns.clone()),
            left: columns.start,
            pane: pane_row.pane,
            empty_composer: composer::is_empty(screen, pane_row),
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

    fn run_prediction(&self) -> Option<Prediction> {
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
        // Both programs replace their whole placeholder at the first character.
        let clear = if view.empty_composer && self.base.is_empty() && !text.is_empty() {
            view.cells[view.column..]
                .iter()
                .rposition(|cell| !cell.is_blank())
                .map_or(0, |last| last + 1)
        } else {
            0
        };
        let cursor = (start + text.chars().count()).min(end.saturating_sub(1).max(start));
        Some(Prediction {
            row: view.row,
            column: view.left + view.column,
            cover,
            text,
            clear,
            cursor_column: view.left + cursor,
            underline: self.speed.underline || self.overdue,
        })
    }

    /// Start over after a break. Text still pending was never shown.
    fn end_run(&mut self) {
        if !self.pending.is_empty() {
            self.distrust_panes();
        }
        self.forget_run();
    }

    /// Start over. The echo of the text typed so far may still arrive.
    fn forget_run(&mut self) {
        let edits = self.unsettled.drain(..).chain(self.pending.drain(..));
        self.stale.extend(edits.map(|edit| edit.change));
        self.reset_run();
    }

    fn reset_run(&mut self) {
        self.base.clear();
        self.drop_proof();
        self.middle = false;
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
            self.forget_run();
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
        let edits = self
            .unsettled
            .drain(..)
            .chain(self.pending.drain(..handled));
        self.stale.extend(edits.map(|edit| edit.change));
        self.distrust_panes();
        self.base.clear();
        self.drop_proof();
        self.restart_after_empty();
    }

    /// The program shows `text`, which includes the first `edits` pending edits. Returns the newest
    /// edit that must have been echoed for that, unless `text` was shown before.
    fn show(&mut self, text: Vec<char>, edits: usize) -> Option<Edit> {
        self.unsettled.extend(self.pending.drain(..edits));
        if self.base == text {
            return None;
        }
        // Only the edits up to the first that gives `text` must have been echoed.
        let echoed = self.echoed;
        let mut shown = std::mem::replace(&mut self.base, text);
        let first = self
            .unsettled
            .iter()
            .filter(|edit| edit.number > echoed)
            .find(|edit| {
                edit.change.apply(&mut shown);
                shown == self.base
            })
            .copied();
        if let Some(edit) = first {
            self.echoed = edit.number;
        }
        first
    }

    /// Drop the edits that the server has handled and the program has echoed.
    fn settle(&mut self) {
        let settled = self.handled.min(self.echoed);
        self.unsettled.retain(|edit| {
            let keep = edit.number > settled;
            if !keep {
                edit.change.apply(&mut self.settled);
            }
            keep
        });
    }

    /// Find the text a frame shows after an echo was proven.
    fn follow(&mut self, before: Option<&View>, view: &View, now: Instant) {
        let handled = self.handled_edits();
        match self.find(view, handled..=self.pending.len()) {
            Found::State(state) => {
                self.middle |= before.is_some_and(|before| view.pushed_text_since(before));
                self.confirm_composer(&state.text, view);
                let drawn = state.edits < self.pending.len();
                // The other edits can still be on their way, and would look too fast.
                if let Some(echoed) = self.show(state.text, state.edits) {
                    self.speed
                        .record(now.saturating_duration_since(echoed.at), drawn);
                }
                self.anchor = Some(state.anchor);
                self.matched = true;
            },
            Found::Unclear => {
                self.anchor = None;
                self.drop_unconfirmed_composer();
            },
            // Without the anchor, the next frame would no longer see that the blanks fit.
            Found::BlanksOrWrap => self.drop_unconfirmed_composer(),
            Found::Nothing if handled == 0 => self.drop_unconfirmed_composer(),
            Found::Nothing => {
                // The program ignored handled edits if it still shows the text before them.
                let earlier = self.find(view, 0..=handled - 1);
                if let Found::State(state) = earlier {
                    let ignored = handled - state.edits;
                    self.show(state.text, state.edits);
                    self.settle();
                    let edits = self
                        .unsettled
                        .drain(..)
                        .chain(self.pending.drain(..ignored));
                    self.stale.extend(edits.map(|edit| edit.change));
                    self.distrust_panes();
                    self.drop_proof();
                    self.restart_after_empty();
                } else {
                    self.drop_unconfirmed_composer();
                    self.forget_handled();
                }
            },
        }
    }

    /// A composer was idle or is gone. Whatever took its place has to echo the text first.
    fn drop_unconfirmed_composer(&mut self) {
        if self.composer.is_some() && self.base.is_empty() {
            self.drop_proof();
        }
    }

    /// The first frame with visible text of a composer run proves what an echo does elsewhere.
    fn confirm_composer(&mut self, text: &[char], view: &View) {
        let Some(run) = &mut self.composer else {
            return;
        };
        if run.confirmed || text.iter().all(|typed| *typed == ' ') {
            return;
        }
        run.confirmed = true;
        self.clear_stale();
        self.settled.clear();
        self.prove_pane(view.pane);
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
        // The end of the line if the program still echoes everything in `stale`. It begins with
        // the settled text, because the frame before can have caught a line partly redrawn.
        let mut line = self.settled.clone();
        let mut explained = false;
        for change in &self.stale {
            change.apply(&mut line);
            explained |= line.ends_with(&self.arrived);
        }
        // How many edits lead to the first text that ends with the echo.
        let mut edits = None;
        // A text that can be the current one, and whether another can be instead.
        let mut current: Option<Vec<char>> = None;
        let mut several = false;
        if cells.iter().all(|cell| cell.plain) {
            let mut text = self.base.clone();
            let mut consider = |text: &Vec<char>| match &current {
                None => current = Some(text.clone()),
                Some(other) => several |= other != text,
            };
            for (index, edit) in self.pending.iter().enumerate() {
                edit.change.apply(&mut text);
                edit.change.apply(&mut line);
                let typed = edit.change != Change::Erase && text.ends_with(&echo);
                if typed {
                    edits.get_or_insert(index + 1);
                }
                if typed || line.ends_with(&echo) {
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
        if !new || explained {
            return;
        }
        // The start of the typed text is not known yet, so the frame may show all of it.
        let last = self.final_text();
        if last != text && view.standing(&last) == last.len() {
            self.arrived.clear();
            return;
        }
        let standing = view.standing(&text);
        // `edits` are the fewest that explain the echo, and programs echo in order.
        let newest = self.pending[edits - 1];
        // No text of this run was drawn before its first echo.
        self.speed
            .record(now.saturating_duration_since(newest.at), false);
        self.settled.clone_from(&self.base);
        self.show(text[text.len() - standing..].to_vec(), edits);
        self.echoed = newest.number;
        self.joined = !view.starts_word(view.column - standing);
        self.anchor = Some(Anchor {
            column: view.column - standing,
            index: 0,
        });
        self.proven = true;
        self.matched = true;
        // Programs echo in order, so nothing older can still arrive. `stale` starts afresh, and
        // what arrived so far cannot tell its future entries from new text.
        self.clear_stale();
        self.arrived.clear();
        self.prove_pane(view.pane);
        // The part of the text that does not stand here is gone from `base`.
        self.restart_after_empty();
    }

    /// Find the only text that fits the frame, among those with a number of edits in `edits`.
    fn find(&self, view: &View, edits: std::ops::RangeInclusive<usize>) -> Found {
        if self
            .composer
            .is_some_and(|run| view.empty_composer && view.pane == run.pane)
            && let Some(edits) = self.first_empty(edits.clone())
        {
            return Found::State(State {
                text: Vec::new(),
                edits,
                anchor: COMPOSER_START,
            });
        }
        let margin = view.cells.len().saturating_sub(WRAP_MARGIN);
        let mut by_column = Best::default();
        let mut by_wrap = Best::default();
        // A text of blanks alone fits the column rule. The blanks can also be an indent, with
        // the typed spaces swallowed, so this selects nothing but makes a wrap doubtful.
        let mut blanks_fit = false;
        // Texts whose first word would continue at the left edge. Where that word starts is
        // unknown, so a letter from before the text can stand in for a missing one. They select
        // nothing, but make every other text doubtful.
        let mut by_unknown_start = Best::default();
        // Texts that lack handled edits. The count can come before the echo, and `e` at the
        // left edge can end both `sle` and `slee`, so they still make a wrap doubtful.
        let mut outdated_wrap = Best::default();
        // Texts of one word that would fit a wrap if the start of that word were known.
        let mut by_joined_word = Best::default();
        // There are several such texts. The word can have moved to the next row as a whole, with
        // letters from before the text, so each of them makes a wrap with another text doubtful.
        let mut several_joined = false;
        // The cursor stands where the text began, as it does once everything is deleted. A letter
        // from before the text can then look like a word of it that wrapped.
        let mut emptied = false;
        let mut reached_margin = false;
        let mut text = self.base.clone();
        for count in 0..=*edits.end() {
            if let Some(edit) = count.checked_sub(1).and_then(|at| self.pending.get(at)) {
                edit.change.apply(&mut text);
            }
            if !edits.contains(&count) {
                if let Some(wrap) = view.fits_wrap(&text, self.joined, false) {
                    outdated_wrap.offer(wrap.length, &text, count);
                }
                continue;
            }
            if let Some(anchor) = self.anchor
                && text.len() >= anchor.index
            {
                reached_margin |= anchor.column + text.len() - anchor.index >= margin;
            }
            emptied |= text.is_empty()
                && self
                    .anchor
                    .is_some_and(|anchor| anchor.index == 0 && anchor.column == view.column);
            let anchored = view.fits_anchor(&text, self.anchor);
            let column = anchored
                .filter(|length| text.iter().rev().take(*length).any(|typed| *typed != ' '));
            blanks_fit |= anchored.is_some() && column.is_none();
            let wrap = view.fits_wrap(&text, self.joined, false);
            if let Some(length) = column {
                by_column.offer(length, &text, count);
            }
            if let Some(wrap) = &wrap {
                let best = if wrap.start_unknown {
                    &mut by_unknown_start
                } else {
                    &mut by_wrap
                };
                best.offer(wrap.length, &text, count);
            }
            if self.joined && view.standing(&text) == text.len() {
                several_joined |= by_joined_word
                    .state
                    .as_ref()
                    .is_some_and(|other| other.text != text);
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
            let other = [by_wrap, by_unknown_start, by_joined_word]
                .iter()
                .any(|best| {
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
        let unknown_start = by_unknown_start.state.is_some();
        if blanks_fit && (unknown_start || by_wrap.state.is_some()) {
            return Found::BlanksOrWrap;
        }
        if unknown_start {
            return Found::Unclear;
        }
        match by_wrap.state {
            Some(_) if by_wrap.tied || emptied || several_joined => Found::Unclear,
            Some(wrapped)
                if by_joined_word
                    .state
                    .is_some_and(|other| other.text != wrapped.text) =>
            {
                Found::Unclear
            },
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

    /// The fewest pending edits, among those in `edits`, that leave no text.
    fn first_empty(&self, edits: std::ops::RangeInclusive<usize>) -> Option<usize> {
        let mut text = self.base.clone();
        (0..=*edits.end()).find(|count| {
            if let Some(edit) = count.checked_sub(1).and_then(|at| self.pending.get(at)) {
                edit.change.apply(&mut text);
            }
            text.is_empty() && edits.contains(count)
        })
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
                pane: None,
                empty_composer: false,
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

/// Whether the message is pointer motion without a button or wheel. It can still move the focus,
/// with `focus_follows_mouse`.
fn is_motion(message: &ClientToServerMsg) -> bool {
    let event = match message {
        ClientToServerMsg::PaneMouse(mouse) => &mouse.event,
        ClientToServerMsg::Mouse { event, .. } => event,
        ClientToServerMsg::Action {
            action: Action::MouseEvent { event },
            ..
        } => event,
        _ => return false,
    };
    let MouseEvent {
        event_type: MouseEventType::Motion,
        left: false,
        right: false,
        middle: false,
        wheel_up: false,
        wheel_down: false,
        wheel_left: false,
        wheel_right: false,
        ..
    } = event
    else {
        return false;
    };
    true
}

/// Whether input can make later letters go elsewhere, for example to one of Yinz's modes, a menu or
/// another pane. The window cannot know what a key or click does, so this lists what cannot.
fn can_redirect(message: &ClientToServerMsg) -> bool {
    match message {
        ClientToServerMsg::Key { key, .. } => {
            let enter = key.bare_key == BareKey::Enter
                && key
                    .key_modifiers
                    .iter()
                    .all(|modifier| *modifier == KeyModifier::Shift);
            !enter && change(key).is_none()
        },
        ClientToServerMsg::PaneMouse(_)
        | ClientToServerMsg::Mouse { .. }
        | ClientToServerMsg::Action { .. } => !is_motion(message),
        // Text and pastes only have to show up first. Other messages are no input.
        _ => false,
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
#[derive(Debug, Clone)]
struct View {
    row: usize,
    /// The cursor's column, counted from `left`.
    column: usize,
    cells: Vec<Cell>,
    /// The pane's first column on the screen.
    left: usize,
    /// The server's number for the pane, if the frame had one.
    pane: Option<u64>,
    /// The cursor stands in an empty composer.
    empty_composer: bool,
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
    /// With `joined`, `text` begins right behind other text, so its first word is longer than
    /// what was typed. Only an indent shows that the program broke that word and that nothing
    /// from before `text` stands on the row, so a fit without one has `start_unknown`.
    ///
    /// `at_edge` is for a full row, where a false fit only hides. It also accepts a row filled
    /// by the spaces after the word, and a word whose start is no longer known.
    fn fits_wrap(&self, text: &[char], joined: bool, at_edge: bool) -> Option<WrapFit> {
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
        let whole = joined && length >= text.len() && !at_edge;
        if word > 0 && standing >= length && !whole {
            let start = self.column - length;
            if at_edge || self.starts_word(start) {
                return Some(WrapFit {
                    length,
                    start_unknown: false,
                });
            }
        }
        let indent = before_cursor
            .iter()
            .take_while(|cell| cell.is_blank())
            .count();
        let part = self.column - indent;
        if part == 0 {
            return (at_edge && self.column > 0 && standing >= self.column).then_some(WrapFit {
                length: self.column,
                start_unknown: false,
            });
        }
        // The whole text can also stand on this row, where a joined word broke.
        let continues = part < length || (whole && part == length);
        (continues && standing >= part).then(|| WrapFit {
            length: part,
            // `length` stops at `limit`, so it cannot tell whether a longer word is the first.
            start_unknown: joined
                && !at_edge
                && indent == 0
                && !text[..text.len() - blanks].contains(&' '),
        })
    }

    /// Whether the text right of the old cursor moved along with the cursor.
    fn pushed_text_since(&self, before: &View) -> bool {
        // The first character replaces a placeholder and does not push it.
        if !self.advanced_from(before) || before.empty_composer {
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

struct WrapFit {
    /// How much of the text stands left of the cursor.
    length: usize,
    /// The row can begin with a letter from before the text, so the fit proves nothing.
    start_unknown: bool,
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

/// How slow the link is, and what that asks for.
#[derive(Debug, Clone)]
struct Speed {
    /// The newest measurements, oldest first. Each is a round trip and whatever time the program
    /// and both computers took.
    recent: VecDeque<Duration>,
    show: bool,
    underline: bool,
}

impl Default for Speed {
    /// The link counts as slow until it is measured.
    fn default() -> Self {
        Self {
            recent: VecDeque::with_capacity(RECENT),
            show: true,
            underline: true,
        }
    }
}

impl Speed {
    /// Add a measurement. `drawn` tells that text is still drawn early after it. Such text would
    /// vanish until its echo, so the link counts as fast only once there is none.
    fn record(&mut self, sample: Duration, drawn: bool) {
        let new_link = self.recent.len() < RECENT;
        if !new_link {
            self.recent.pop_front();
        }
        self.recent.push_back(sample);
        // After a link change, older quick echoes can mask a sustained slowdown.
        // Require a consecutive majority so the next sample cannot immediately hide
        // previews again. A likely program stall breaks the streak.
        let sustained = !new_link
            && self
                .recent
                .iter()
                .rev()
                .take(RECENT / 2 + 1)
                .all(|&delay| delay > SHOW_ABOVE && delay <= LIKELY_STALL_ABOVE);
        self.show = sustained
            || self.is_slow(self.show, SHOW_ABOVE, HIDE_AT, new_link)
            || (self.show && drawn);
        self.underline = self.is_slow(self.underline, UNDERLINE_ABOVE, PLAIN_AT, new_link);
    }

    /// Whether the link is slow, if it becomes so above `above` and stops at `until`. `new_link`
    /// tells that `recent` still has every measurement of the connection.
    ///
    /// A busy program or computer only ever adds time, so the shortest measurements are closest to
    /// the link's own. An average would follow every stall, and text would be drawn early for a few
    /// letters and then not, in the middle of a word.
    fn is_slow(&self, was_slow: bool, above: Duration, until: Duration, new_link: bool) -> bool {
        let mut sorted: Vec<_> = self.recent.iter().copied().collect();
        sorted.sort_unstable();
        let count = sorted.len();
        let longer_than = |rank: usize, limit| sorted.get(rank).is_some_and(|it| *it > limit);

        // The second shortest decides, in case the shortest matched an echo to the wrong key.
        // Until there are `RECENT`, a few stalls can be all but one of them.
        let becomes_slow = longer_than(usize::from(count == RECENT), above);
        // At least half of them must be short, because a link with jitter always has a few that are.
        // The second measurement is half of them, so a stall as the first one wears off at once.
        let stays_slow = was_slow && longer_than(count.saturating_sub(1) / 2, until);
        // But the second one can also be the quick answer of a slow link. Such a link is slow again
        // once no more than a quarter are short, unless the others look like stalls. The middle one
        // tells, so that a single stall does not count. If all but one are long, the link is slow
        // again at `RECENT` in any case.
        let first_was_slow = new_link && self.recent.front().is_some_and(|it| *it > until);
        let was_misjudged = first_was_slow
            && count >= 4
            && longer_than(count / 4, until)
            && !longer_than(count / 2, LIKELY_STALL_ABOVE);
        becomes_slow || stays_slow || was_misjudged
    }
}

#[cfg(test)]
#[path = "unit/prediction_composer_props.rs"]
mod composer_props;
#[cfg(test)]
#[path = "unit/prediction_composer_tests.rs"]
mod composer_tests;
#[cfg(test)]
#[path = "unit/prediction_props.rs"]
mod props;
#[cfg(test)]
#[path = "unit/prediction_tests.rs"]
mod tests;
