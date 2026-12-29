use std::collections::BTreeSet;

use super::*;
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::terminal::TerminalState;
use crate::testing::painter::Painter;
use yinz_types::input::actions::Action;
use yinz_types::mouse::MouseEvent;
use yinz_types::position::Position;
use yinz_types::structured_render::{PaneMouse, ATTR_DIM};

const PLACEHOLDER: &str = "Try \"fix it\"";
const STEP: Duration = Duration::from_millis(200);

/// Sends keys and shows whole frames. Every frame arrives one [`STEP`] after the last event
/// before it, so the link counts as slow unless a test says otherwise.
struct Window {
    predictor: Predictor,
    state: TerminalState,
    columns: Range<usize>,
    /// The number of the pane that has the cursor.
    pane: Option<u64>,
    now: Instant,
    sent: u64,
}

impl Window {
    fn new(cols: usize) -> Self {
        Self {
            predictor: Predictor::default(),
            state: TerminalState::new(6, cols),
            columns: 0..cols,
            pane: Some(1),
            now: Instant::now(),
            sent: 0,
        }
    }

    /// A window whose program has shown `line`, with the cursor behind it.
    fn at(cols: usize, line: &str) -> Self {
        let mut window = Self::new(cols);
        window.line(line, Some(0));
        window
    }

    /// `at("$ ")` after `text` was typed and echoed one character at a time.
    fn echoed(cols: usize, text: &str) -> Self {
        let mut window = Self::at(cols, "$ ");
        let mut line = "$ ".to_owned();
        for typed in text.chars() {
            window.press(typed);
            line.push(typed);
            window.line(&line, Some(window.sent));
        }
        window
    }

    fn send(&mut self, message: ClientToServerMsg) {
        self.predictor.sent(&message, self.now);
        if matches!(
            message,
            ClientToServerMsg::Key { .. }
                | ClientToServerMsg::Text(_)
                | ClientToServerMsg::Paste(_)
        ) {
            self.sent += 1;
        }
    }

    fn key_with(&mut self, bare_key: BareKey, modifiers: &[KeyModifier]) {
        self.send(ClientToServerMsg::Key {
            key: KeyWithModifier::new_with_modifiers(
                bare_key,
                modifiers.iter().copied().collect::<BTreeSet<_>>(),
            ),
            raw_bytes: Vec::new(),
            is_kitty_keyboard_protocol: false,
        });
    }

    fn key(&mut self, bare_key: BareKey) {
        self.key_with(bare_key, &[]);
    }

    fn press(&mut self, typed: char) {
        self.key(BareKey::Char(typed));
    }

    fn type_text(&mut self, text: &str) {
        for typed in text.chars() {
            self.press(typed);
        }
    }

    fn erase(&mut self, times: usize) {
        for _ in 0..times {
            self.key(BareKey::Backspace);
        }
    }

    fn paint(&mut self, handled: Option<u64>, paint: impl FnOnce(&mut Painter)) {
        self.now += STEP;
        self.paint_now(handled, paint);
    }

    fn paint_now(&mut self, handled: Option<u64>, paint: impl FnOnce(&mut Painter)) {
        Painter::apply(&mut self.state, |painter| {
            painter.full_repaint();
            paint(painter);
        });
        let pane_row = PaneRow {
            columns: self.columns.clone(),
            row_above: self.state.cursor_position().0 > 0,
            pane: self.pane,
        };
        self.predictor
            .frame(self.state.screen(), &pane_row, handled, self.now);
    }

    /// Show `lines` from the top, with the cursor at `cursor`.
    fn screen(&mut self, lines: &[&str], cursor: (usize, usize), handled: Option<u64>) {
        self.paint(handled, |painter| {
            draw(painter, lines);
            painter.cursor(cursor.0, cursor.1, CursorShape::Block);
        });
    }

    /// An empty composer on a connection that has sent nothing.
    fn in_composer() -> Self {
        let mut window = Self::new(40);
        window.composer("", Some(0));
        window
    }

    /// Show Claude's composer with `text` in it, or its placeholder.
    fn composer(&mut self, text: &str, handled: Option<u64>) {
        let rule = "─".repeat(self.columns.len());
        self.paint(handled, |painter| {
            painter.text(0, 0, &rule);
            painter.text(1, 0, &format!("❯\u{a0}{text}"));
            if text.is_empty() {
                painter.styled(1, 2, PLACEHOLDER, |cell| cell.attrs |= ATTR_DIM);
            }
            painter.cursor(1, 2 + text.chars().count(), CursorShape::Block);
        });
    }

    /// Show the composer in its shell mode, which has another prompt.
    fn shell_mode(&mut self, text: &str, handled: Option<u64>) {
        let rule = "─".repeat(self.columns.len());
        let line = format!("!\u{a0}{text}");
        self.screen(&[&rule, &line], (1, line.chars().count()), handled);
    }

    /// Type `text` in the composer, with an echo for each letter.
    fn compose(&mut self, text: &str) {
        for length in 1..=text.len() {
            self.press(text.as_bytes()[length - 1].into());
            self.composer(&text[..length], Some(self.sent));
        }
    }

    /// Send a message that the pane echoes, so that it counts as proved.
    fn prove(&mut self) {
        self.compose("ok");
        self.submit();
    }

    /// Enter, then the emptied composer once the server has handled it.
    fn submit(&mut self) {
        self.key(BareKey::Enter);
        self.composer("", Some(self.sent));
    }

    /// The first letter of the next message is drawn at once.
    #[track_caller]
    fn predicts_the_next_message(&mut self) {
        self.composer("", Some(self.sent));
        self.draws_nothing();
        self.press('x');
        self.draws(0, "x");
    }

    fn wait(&mut self, millis: u64) {
        self.now += Duration::from_millis(millis);
    }

    fn hidden(&mut self, lines: &[&str], handled: Option<u64>) {
        self.paint(handled, |painter| {
            draw(painter, lines);
            painter.hidden_cursor(0, 0);
        });
    }

    /// Show one line with the cursor behind it.
    fn line(&mut self, line: &str, handled: Option<u64>) {
        self.screen(&[line], (0, line.chars().count()), handled);
    }

    /// The number of cells to cover and the text to draw.
    fn drawn(&self) -> Option<(usize, String)> {
        self.predictor
            .prediction()
            .map(|prediction| (prediction.cover, prediction.text))
    }

    #[track_caller]
    fn draws(&self, cover: usize, text: &str) {
        assert_eq!(self.drawn(), Some((cover, text.to_owned())));
    }

    #[track_caller]
    fn draws_nothing(&self) {
        assert_eq!(self.predictor.prediction(), None);
    }
}

fn draw(painter: &mut Painter, lines: &[&str]) {
    for (row, line) in lines.iter().enumerate() {
        if !line.is_empty() {
            painter.text(row, 0, line);
        }
    }
}

// Typing and Backspace.

#[test]
fn typed_text_is_drawn_after_the_first_echo() {
    let mut window = Window::at(40, "$ ");
    window.type_text("gi");
    window.draws_nothing();
    window.line("$ g", Some(1));
    window.draws(0, "i");
    window.press('t');
    assert_eq!(
        window.predictor.prediction(),
        Some(Prediction {
            row: 0,
            column: 3,
            cover: 0,
            text: "it".to_owned(),
            clear: 0,
            cursor_column: 5,
            underline: true,
        })
    );
    window.line("$ git", Some(3));
    window.draws_nothing();
}

#[test]
fn an_echo_of_a_space_proves_nothing() {
    let mut window = Window::at(40, "$ ");
    window.type_text(" ls");
    window.line("$  ", Some(1));
    window.draws_nothing();
    window.line("$  l", Some(2));
    window.draws(0, "s");
}

#[test]
fn a_no_break_space_shows_a_typed_space() {
    let mut window = Window::echoed(40, "a");
    window.type_text(" b");
    window.line("$ a\u{a0}", Some(2));
    window.draws(0, "b");
}

/// The layout has applied Shift and Caps Lock to the character, and together they type `b`.
#[test]
fn shift_does_not_change_the_character() {
    let mut window = Window::echoed(40, "a");
    window.key_with(BareKey::Char('b'), &[KeyModifier::Shift]);
    window.key_with(BareKey::Char('C'), &[KeyModifier::Shift]);
    window.press('D');
    window.draws(0, "bCD");
    window.line("$ ab", Some(2));
    window.draws(0, "CD");
}

#[test]
fn backspace_removes_a_pending_character_and_then_covers_shown_ones() {
    let mut window = Window::echoed(40, "abc");
    window.press('d');
    window.erase(1);
    window.draws_nothing();
    window.erase(1);
    window.draws(1, "");
    assert_eq!(
        window.predictor.prediction().map(|it| it.cursor_column),
        Some(4)
    );
    window.press('x');
    window.draws(1, "x");
    window.press('y');
    window.draws(1, "xy");
    window.line("$ abxy", Some(window.sent));
    window.draws_nothing();
}

#[test]
fn deleting_everything_covers_it_until_the_program_does() {
    let mut window = Window::echoed(40, "ab");
    window.erase(1);
    window.draws(1, "");
    window.erase(1);
    window.draws(2, "");
    // What is typed next waits for its own echo.
    window.type_text("cd");
    window.draws(2, "");
    // Another frame from before the deletion, then its first half.
    window.line("$ ab", Some(2));
    window.draws(2, "");
    window.line("$ a", Some(3));
    window.draws(1, "");
    window.line("$ ", Some(4));
    window.draws_nothing();
    window.line("$ c", Some(5));
    window.draws(0, "d");
    // One more Backspace than there is text.
    window.erase(3);
    window.draws(1, "");
    window.press('e');
    window.draws(1, "");
    window.line("$", Some(window.sent - 1));
    window.draws_nothing();
}

/// The letters were never echoed, so there is nothing to cover.
#[test]
fn deleting_text_that_was_never_echoed_draws_nothing() {
    let mut window = Window::at(40, "$ ");
    window.type_text("ab");
    window.erase(3);
    window.draws_nothing();
    window.type_text("c");
    window.draws_nothing();
}

/// The count can come after the echo, so a frame with the same letters typed again looks like one
/// from before the deletion.
#[test]
fn text_typed_again_after_deleting_it_is_not_covered() {
    let deleted = || {
        let mut window = Window::echoed(40, "sl");
        window.erase(2);
        window.draws(2, "");
        window
    };
    let mut window = deleted();
    window.type_text("sl");
    window.draws(2, "");
    window.line("$ sl", Some(2));
    window.draws_nothing();

    // The first letter differs, but the same word stands behind it.
    let mut window = deleted();
    window.type_text("a sl");
    window.draws(2, "");
    window.line("$ a sl", Some(2));
    window.draws_nothing();

    // Backspace went on into the text before it, which was typed again too.
    let mut window = Window::echoed(40, "xs");
    window.key(BareKey::End);
    window.press('l');
    window.line("$ xsl", Some(4));
    window.erase(1);
    window.draws(1, "");
    window.erase(1);
    window.draws(1, "");
    window.type_text("sl");
    window.draws(1, "");
    window.line("$ xsl", Some(4));
    window.draws_nothing();
}

/// Frames from before the deletion stay covered while the replacement cannot look like them, also
/// if it starts with the same letter or Backspace was pressed once too often.
#[test]
fn old_frames_stay_covered_while_another_word_is_typed() {
    // The old word, the Backspaces, the new word, and how many old letters the new one explains.
    for (old, erased, new, explained) in [
        ("gti", 3, "git", 1),
        ("gti", 4, "git", 1),
        ("sl", 2, "ls", 0),
        ("sl", 3, "ls", 0),
        ("sl", 9, "ls", 0),
        ("sl", 2, "a sl", 0),
        ("aba", 3, "ba", 0),
        ("make", 6, "mkae", 1),
    ] {
        let mut window = Window::echoed(40, old);
        let shown = window.sent;
        window.erase(erased);
        window.type_text(new);
        for left in (0..=old.len()).rev() {
            window.line(&format!("$ {}", &old[..left]), Some(shown));
            if left > explained {
                window.draws(left, "");
            } else {
                window.draws_nothing();
            }
        }
        window.line(&format!("$ {new}"), Some(window.sent));
        window.draws_nothing();
    }
}

/// At the bottom of the screen, the prompt after Enter stands where the last one stood. It can be
/// shorter, so a frame that ends with what was typed after it proves no deletion.
#[test]
fn a_word_typed_after_enter_is_not_covered() {
    for (typed, line) in [("sl", "$ sl"), ("$ sl", "$ sl"), ("l", "$ sl")] {
        let mut window = Window::echoed(40, "sl");
        window.erase(2);
        window.key(BareKey::Enter);
        window.type_text(typed);
        window.draws(2, "");
        window.line(line, Some(2));
        window.draws_nothing();
    }
    let mut window = Window::echoed(40, "sl");
    window.erase(2);
    window.key(BareKey::Enter);
    window.type_text("cd");
    window.line("$ sl", Some(2));
    window.draws(2, "");
}

/// A replacement that fills the row can continue where the deleted word stood.
#[test]
fn a_wrapped_replacement_is_not_covered() {
    let mut window = Window::echoed(12, "a");
    window.key(BareKey::End);
    window.screen(&["$ a", ""], (1, 0), Some(2));
    window.type_text("s");
    window.screen(&["$ a", "s"], (1, 1), Some(3));
    window.type_text("l");
    window.screen(&["$ a", "sl"], (1, 2), Some(4));
    window.erase(2);
    window.draws(2, "");
    window.type_text("abcdefghijklsl");
    window.screen(&["abcdefghijkl", "sl"], (1, 2), Some(4));
    window.draws_nothing();
}

/// Backspace can go on into the text from before the break, which can look the same.
#[test]
fn a_word_before_the_deleted_one_is_not_covered() {
    let mut window = Window::echoed(40, "-");
    window.screen(&["ab "], (0, 3), Some(1));
    window.key(BareKey::End);
    window.type_text("ab");
    window.line("ab ab", Some(4));
    window.press('c');
    window.erase(3);
    window.draws(2, "");
    window.erase(1);
    window.draws(2, "");
    window.line("ab", Some(4));
    window.draws_nothing();
}

#[test]
fn a_break_that_can_move_the_cursor_ends_the_cover_of_deleted_text() {
    let mut window = Window::echoed(40, "ab");
    window.erase(2);
    window.key(BareKey::Enter);
    window.draws(2, "");
    window.key(BareKey::Left);
    window.draws_nothing();
}

#[test]
fn every_input_but_enter_and_the_pointer_hides_at_once() {
    let breaks: [fn(&mut Window); 6] = [
        |window| window.key(BareKey::Left),
        |window| window.key_with(BareKey::Char('a'), &[KeyModifier::Ctrl]),
        |window| window.key_with(BareKey::Backspace, &[KeyModifier::Shift]),
        |window| window.press('日'),
        |window| window.send(ClientToServerMsg::Paste("x".to_owned())),
        |window| window.send(ClientToServerMsg::Text("x".to_owned())),
    ];
    for input in breaks {
        let mut window = Window::echoed(40, "ab");
        window.press('c');
        window.draws(0, "c");
        input(&mut window);
        window.draws_nothing();
        window.press('d');
        window.draws_nothing();
    }
}

// Text drawn before Enter or a pointer message.

fn motion() -> ClientToServerMsg {
    ClientToServerMsg::PaneMouse(PaneMouse {
        epoch: 0,
        revision: 0,
        token: 0,
        dx: 0,
        dy: 0,
        event: MouseEvent::new_buttonless_motion(Position::new(1, 1)),
    })
}

/// The breaks that leave drawn text on the screen.
const KEEPING: [fn(&mut Window); 2] = [
    |window| window.key(BareKey::Enter),
    |window| window.send(motion()),
];

#[test]
fn drawn_text_stays_after_enter_or_motion_and_gets_nothing_typed_later() {
    for input in KEEPING {
        let mut window = Window::echoed(40, "ab");
        window.press('c');
        input(&mut window);
        window.draws(0, "c");
        window.press('d');
        window.draws(0, "c");
        // The next frame may still lack it.
        window.line("$ ab", Some(2));
        window.draws(0, "c");
        window.press('e');
        window.draws(0, "c");
        window.line("$ abc", Some(3));
        window.draws_nothing();
    }
}

#[test]
fn echoes_shorten_the_text_kept_after_a_break() {
    for input in KEEPING {
        let mut window = Window::echoed(40, "ab");
        window.type_text("cde");
        input(&mut window);
        window.draws(0, "cde");
        window.line("$ abc", Some(3));
        window.draws(0, "de");
        window.line("$ abcd", Some(4));
        window.draws(0, "e");
        window.line("$ abcde", Some(5));
        window.draws_nothing();
    }
}

#[test]
fn a_frame_that_does_not_fit_ends_the_kept_text() {
    let frames: [fn(&mut Window); 4] = [
        |window| window.line("loading", None),
        |window| window.screen(&["$ abc", ""], (1, 0), None),
        |window| window.screen(&["$ abc", "$ "], (1, 2), None),
        |window| window.hidden(&["$ ab"], None),
    ];
    for input in KEEPING {
        for frame in frames {
            let mut window = Window::echoed(40, "ab");
            window.press('c');
            input(&mut window);
            window.draws(0, "c");
            frame(&mut window);
            window.draws_nothing();
            // It does not come back.
            window.line("$ ab", None);
            window.draws_nothing();
        }
    }
}

#[test]
fn motion_in_the_middle_of_a_word_erases_nothing() {
    let mut window = Window::echoed(40, "wo");
    window.type_text("rd");
    window.draws(0, "rd");
    for typed in "swxyz".chars() {
        window.send(motion());
        window.draws(0, "rd");
        window.press(typed);
        window.draws(0, "rd");
    }
    window.line("$ word", Some(4));
    window.draws_nothing();
    // The run after the last motion proves itself, and the copy of the first is gone.
    window.line("$ wordswxyz", Some(9));
    window.press('!');
    window.line("$ wordswxyz!", Some(10));
    window.press('?');
    window.draws(0, "?");
}

#[test]
fn a_second_break_leaves_the_kept_text_alone() {
    for first in KEEPING {
        for second in KEEPING {
            let mut window = Window::echoed(40, "ab");
            window.type_text("cd");
            first(&mut window);
            window.press('x');
            second(&mut window);
            window.draws(0, "cd");
            window.line("$ abc", Some(3));
            window.draws(0, "d");
        }
    }
}

#[test]
fn input_that_can_move_or_delete_text_ends_the_kept_text() {
    let inputs: [fn(&mut Window); 7] = [
        |window| window.key(BareKey::End),
        |window| window.key(BareKey::Left),
        |window| window.key_with(BareKey::Char('w'), &[KeyModifier::Ctrl]),
        |window| window.key_with(BareKey::Enter, &[KeyModifier::Shift]),
        |window| window.send(ClientToServerMsg::Text("x".to_owned())),
        |window| window.send(ClientToServerMsg::Paste("x".to_owned())),
        |window| window.erase(1),
    ];
    for input in KEEPING {
        for ending in inputs {
            let mut window = Window::echoed(40, "ab");
            window.press('c');
            input(&mut window);
            window.draws(0, "c");
            ending(&mut window);
            window.draws_nothing();
            window.line("$ ab", None);
            window.draws_nothing();
        }
    }
}

/// The frame before the echo and the one after the deletion look the same.
#[test]
fn a_letter_deleted_after_a_break_is_not_drawn_again() {
    for input in KEEPING {
        for deletion_counted in [false, true] {
            let mut window = Window::echoed(40, "ab");
            window.press('c');
            input(&mut window);
            window.erase(1);
            window.draws_nothing();
            let handled = if deletion_counted { window.sent } else { 2 };
            window.line("$ ab", Some(handled));
            window.draws_nothing();
        }
    }
}

/// `b` typed again makes the line end as it did before the Backspace.
#[test]
fn a_kept_deletion_ends_once_text_is_typed_after_it() {
    for input in KEEPING {
        let mut window = Window::echoed(40, "ab");
        window.erase(1);
        window.draws(1, "");
        input(&mut window);
        window.draws(1, "");
        window.press('b');
        window.draws_nothing();
        window.line("$ ab", Some(window.sent));
        window.draws_nothing();
    }
}

/// The second `b` can be the first one on a new row, or the one typed after the break.
#[test]
fn text_typed_after_a_break_does_not_bring_the_kept_text_back() {
    for input in KEEPING {
        let mut window = Window::echoed(40, "b");
        window.press(' ');
        input(&mut window);
        window.draws(0, " ");
        window.press('b');
        window.draws(0, " ");
        // The echo comes before the count.
        window.line("$ b b", Some(1));
        window.draws_nothing();
    }
}

/// The frame shows everything typed. Its last row begins like the text before the break.
#[test]
fn wrapped_text_typed_after_a_break_does_not_bring_the_kept_text_back() {
    for input in KEEPING {
        let mut window = Window::echoed(12, "aaaaaaab");
        window.type_text("aa");
        input(&mut window);
        window.draws(0, "aa");
        window.type_text("aab");
        window.draws(0, "aa");
        window.screen(&["$ aaaaaaabaa", "aab"], (1, 3), Some(8));
        window.draws_nothing();
    }
}

/// The program scrolled by a row, so the end of the text stands where its beginning was, in the same
/// column behind the indent. The last letter before the break and the first one after it look like
/// the first two.
#[test]
fn a_word_continued_after_a_break_does_not_bring_the_kept_text_back() {
    for input in KEEPING {
        let mut window = Window::new(12);
        window.screen(&["", "$ "], (1, 2), Some(0));
        window.press('a');
        window.screen(&["", "$ a"], (1, 3), Some(1));
        window.type_text("bcdefghija");
        input(&mut window);
        window.draws(0, "bcdefghij");
        window.press('b');
        window.screen(&["$ abcdefghij", "  ab"], (1, 4), Some(1));
        window.draws_nothing();
    }
}

/// The program took the Enter and shows an equal prompt on the same row, with the start of the same
/// word. That can also be the frame from before the Enter.
#[test]
fn a_word_repeated_after_a_break_does_not_bring_the_kept_text_back() {
    for input in KEEPING {
        let mut window = Window::echoed(40, "ma");
        window.type_text("ke");
        input(&mut window);
        window.draws(0, "ke");
        window.press('m');
        window.line("$ ma", Some(2));
        window.draws(0, "ke");
        window.press('a');
        window.line("$ ma", Some(2));
        window.draws_nothing();
    }
}

/// The program deleted the run, and the cursor is back where it began. The letter left of it was
/// typed before the run, and does not count as the run's own behind an indent.
#[test]
fn a_letter_before_a_deleted_one_is_not_covered_behind_a_blank() {
    let mut window = Window::new(12);
    window.line(" d", Some(0));
    window.press('d');
    window.line(" dd", Some(1));
    window.press('c');
    window.erase(1);
    window.erase(1);
    window.draws(1, "");
    window.line(" d", Some(1));
    window.draws_nothing();
}

// Text without an answer.

#[test]
fn text_without_an_answer_is_underlined_after_a_while() {
    let underline = |window: &Window| window.predictor.prediction().map(|it| it.underline);
    for after_enter in [false, true] {
        let mut window = Window::echoed(40, "a");
        window.predictor.speed = measured(&[90, 90]);
        assert_eq!(window.predictor.overdue_at(), None);
        window.press('b');
        let overdue = window.now + UNANSWERED;
        window.now += Duration::from_secs(1);
        window.press('c');
        if after_enter {
            window.key(BareKey::Enter);
        }
        // The oldest input counts, so typing on does not put it off.
        assert_eq!(window.predictor.overdue_at(), Some(overdue));
        window
            .predictor
            .check_overdue(overdue - Duration::from_millis(1));
        assert_eq!(underline(&window), Some(false));
        window.predictor.check_overdue(overdue);
        assert_eq!(underline(&window), Some(true));
        assert_eq!(window.predictor.overdue_at(), None);

        // An answer to the oldest input ends it, and the stall does not count as latency.
        window.now = overdue - STEP;
        window.line("$ ab", Some(2));
        assert_eq!(underline(&window), Some(false));
        assert_eq!(
            window.predictor.overdue_at(),
            Some(overdue + Duration::from_secs(1))
        );
    }
}

#[test]
fn typing_on_a_silent_link_is_underlined_without_a_check() {
    let mut window = Window::echoed(40, "a");
    window.predictor.speed.underline = false;
    window.press('b');
    window.now += UNANSWERED;
    window.press('c');
    let prediction = window.predictor.prediction().expect("a prediction");
    assert!(prediction.underline);
    // What follows a break has not waited.
    window.key(BareKey::End);
    window.press('d');
    assert!(!window.predictor.overdue);
}

// Matching: wraps, moving rows, ambiguity.

/// The count of the first keys comes before their echo, and both the first key and the last
/// give a text that ends with the echoed letter.
#[test]
fn an_echo_that_several_texts_end_with_proves_nothing() {
    let mut window = Window::at(40, "$ ");
    window.type_text("the cat");
    window.line("$ t", Some(2));
    window.draws_nothing();
}

#[test]
fn a_wrap_between_words_continues_on_the_next_row() {
    let mut window = Window::echoed(12, "one two");
    window.type_text(" three");
    window.draws(0, " th");
    window.screen(&["$ one two", "  thr"], (1, 5), Some(11));
    window.draws(0, "ee");
    window.type_text(" x");
    window.draws(0, "ee x");
    // The new row now follows the column rule.
    window.screen(&["$ one two", "  three x"], (1, 9), Some(window.sent));
    window.draws_nothing();
}

#[test]
fn a_wrap_inside_a_word_continues_at_the_left_edge() {
    for indent in ["", "  "] {
        let mut window = Window::echoed(10, "abcdef");
        window.type_text("ghijkl");
        window.draws(0, "gh");
        let second = format!("{indent}ij");
        window.screen(
            &["$ abcdefgh", &second],
            (1, second.len()),
            Some(window.sent - 2),
        );
        window.draws(0, "kl");
    }
}

#[test]
fn backspace_does_not_cover_text_on_another_row() {
    let mut window = Window::echoed(12, "one two");
    window.type_text(" six");
    window.screen(&["$ one two", "  six"], (1, 5), Some(window.sent));
    window.erase(2);
    window.draws(2, "");
    window.erase(2);
    window.draws_nothing();
}

#[test]
fn an_input_line_can_move_to_another_row() {
    let mut window = Window::echoed(40, "ab");
    window.type_text("cd");
    window.screen(&["output", "", "$ abc"], (2, 5), Some(3));
    window.draws(0, "d");
    let prediction = window.predictor.prediction().expect("a prediction");
    assert_eq!((prediction.row, prediction.column), (2, 5));
}

#[test]
fn repeated_words_that_fit_equally_draw_nothing() {
    let mut window = Window::echoed(40, "a b");
    window.type_text(" b c");
    // The line moved sideways: this shows either the first `b` or the second.
    window.line("      b", None);
    window.draws_nothing();
    window.line("      b b c", Some(window.sent));
    window.draws_nothing();
    window.press('d');
    window.draws(0, "d");
}

/// The row ends in `sl`. An `e` on the next one can be the first or the second, and the count
/// of the second can come before its echo.
#[test]
fn a_repeated_letter_after_a_wrap_draws_nothing() {
    let mut window = Window::echoed(8, "a bcs");
    window.type_text("lee");
    window.screen(&["$ a bcsl", "e"], (1, 1), Some(window.sent));
    window.press('p');
    window.draws_nothing();
    window.screen(&["$ a bcsl", "eep"], (1, 3), Some(window.sent));
    window.press('s');
    window.draws(0, "s");
}

/// The typed word began right behind other text and wrapped with it. The cursor stands where
/// it stood after five letters, but seven have arrived.
#[test]
fn a_word_joined_to_other_text_is_not_taken_for_a_shorter_one() {
    let mut window = Window::at(12, "$ aaaa");
    window.type_text("bbbbb");
    window.line("$ aaaabbbbb", Some(5));
    window.type_text("bbc");
    window.draws(0, "b");
    window.screen(&["$", "aaaabbbbbbb"], (1, 11), None);
    window.draws_nothing();
}

/// The typed word began right behind other text and broke before its first `b`. The row shows
/// the final text, but one more `b` would look the same.
#[test]
fn a_doubled_letter_where_a_joined_word_breaks_draws_nothing() {
    let mut window = Window::at(12, "$ xxxxxxx");
    window.type_text("aedbb");
    window.erase(1);
    window.line("$ xxxxxxxa", Some(1));
    for _ in 0..2 {
        window.screen(&["$ xxxxxxxaed", "  b"], (1, 3), Some(4));
        window.draws_nothing();
    }
    window.screen(&["$ xxxxxxxaed", "  b"], (1, 3), Some(6));
    window.draws_nothing();
}

/// Only the end of a word joined to other text stands on the new row.
#[test]
fn a_joined_word_that_breaks_continues_on_the_next_row() {
    let mut window = Window::at(12, "$ xxxxxxx");
    window.type_text("abcde");
    window.line("$ xxxxxxxa", Some(1));
    window.screen(&["$ xxxxxxxabc", "  d"], (1, 3), Some(4));
    window.draws(0, "e");
}

/// The word moved to the next row as a whole, with the `b` from before the run. The frame shows
/// everything, or a program that broke the word shows the `b` that is deleted again.
#[test]
fn a_joined_word_that_moves_with_the_letter_before_it_draws_nothing() {
    let mut window = Window::at(12, "$ aaaaaa b");
    window.press('b');
    window.line("$ aaaaaa bb", Some(1));
    window.press('b');
    window.draws(0, "b");
    window.press('b');
    window.erase(1);
    window.screen(&["$ aaaaaa", "  bbb"], (1, 5), Some(2));
    window.draws_nothing();
}

/// The row can show the end of `abxab`, or the `ab` that is left behind an `x` from before the run.
/// No text in between looks like it.
#[test]
fn a_joined_word_is_not_taken_for_the_end_of_a_longer_one() {
    let mut window = Window::at(12, "$ aaaaa x");
    for (typed, line) in [('a', "$ aaaaa xa"), ('b', "$ aaaaa xab")] {
        window.press(typed);
        window.line(line, Some(window.sent));
    }
    window.type_text("xab");
    window.draws(0, "x");
    window.erase(3);
    window.screen(&["$ aaaaa", "  xab"], (1, 5), Some(2));
    window.draws_nothing();
}

/// The first `a` was handled before its echo, so the known text lacks it.
#[test]
fn text_without_its_start_is_not_matched_as_a_whole_word() {
    let mut window = Window::at(12, "$ ");
    window.type_text("aa");
    window.line("$ a", Some(1));
    window.type_text("ab");
    window.line("$ aaab", Some(1));
    window.erase(1);
    window.type_text("aa");
    window.line("$ aaa", Some(6));
    window.erase(1);
    window.line("$ aaaa", Some(6));
    window.draws_nothing();
}

/// The frame shows the one blank that is left. The earlier `x` and that blank look like the
/// deleted ` x ` after a wrap.
#[test]
fn a_blank_that_is_left_does_not_lose_to_a_deleted_word() {
    let mut window = Window::echoed(40, "x");
    window.key(BareKey::End);
    window.type_text(" x ");
    window.line("$ x x", Some(4));
    window.line("$ x x ", Some(5));
    window.erase(2);
    window.draws(2, "");
    for _ in 0..2 {
        window.line("$ x ", None);
        window.draws_nothing();
    }
    window.line("$ x ", Some(window.sent));
    window.draws_nothing();
}

#[test]
fn a_space_swallowed_at_the_margin_draws_nothing() {
    let mut window = Window::echoed(10, "abcdefg");
    window.type_text(" x");
    window.line("$ abcdefg", None);
    window.draws_nothing();
    window.screen(&["$ abcdefg", "  x"], (1, 3), Some(window.sent));
    window.press('y');
    window.draws(0, "y");
}

#[test]
fn a_frame_that_shows_something_else_draws_nothing() {
    let mut window = Window::echoed(40, "ab");
    window.press('c');
    window.line("loading", None);
    window.draws_nothing();
    window.line("$ ab", None);
    window.draws(0, "c");
}

#[test]
fn wide_and_combined_cells_match_no_typed_text() {
    let mut window = Window::echoed(40, "ab");
    window.type_text("cd");
    window.paint(None, |painter| {
        painter.text(0, 0, "$ ab");
        painter.cluster(0, 4, "c\u{301}", 1);
        painter.cursor(0, 5, CursorShape::Block);
    });
    window.draws_nothing();
    window.paint(None, |painter| {
        painter.wide(0, 0, '日');
        painter.cursor(0, 2, CursorShape::Block);
    });
    window.draws_nothing();
}

#[test]
fn a_cursor_outside_the_pane_draws_nothing() {
    let mut window = Window::echoed(40, "ab");
    window.columns = 0..4;
    window.press('c');
    window.line("$ ab", None);
    window.draws_nothing();
}

// Text after the cursor.

#[test]
fn a_shell_suggestion_is_covered() {
    let mut window = Window::at(40, "$ ");
    window.type_text("git");
    window.screen(&["$ grep -r foo"], (0, 3), Some(1));
    window.draws(0, "it");
    window.screen(&["$ git status"], (0, 4), Some(2));
    window.draws(0, "t");
    window.screen(&["$ git status"], (0, 5), Some(3));
    window.type_text(" s");
    window.draws(0, " s");
}

#[test]
fn a_placeholder_is_covered_and_a_right_prompt_stays() {
    let mut window = Window::new(40);
    window.screen(&["> Type here              12:30"], (0, 2), Some(0));
    window.type_text("abc");
    window.screen(&["> a                      12:30"], (0, 3), Some(1));
    window.draws(0, "bc");
    window.screen(&["> ab                     12:30"], (0, 4), Some(2));
    window.draws(0, "c");
}

#[test]
fn a_suggestion_of_repeated_letters_is_not_pushed() {
    let mut window = Window::new(40);
    window.screen(&["$ aaaa"], (0, 2), Some(0));
    window.press('a');
    window.screen(&["$ aaaa"], (0, 3), Some(1));
    // Nothing is new in its cell, so this proves nothing either.
    window.press('b');
    window.screen(&["$ aab"], (0, 4), Some(2));
    window.draws_nothing();
    window.press('c');
    window.screen(&["$ aabc"], (0, 5), Some(3));
    window.press('d');
    // The first letter was forgotten once handled, and the line was never pushed.
    window.draws_nothing();
    window.screen(&["$ aabcd"], (0, 6), Some(4));
    window.press('e');
    window.draws_nothing();
}

#[test]
fn typing_in_the_middle_of_a_line_hides_until_the_next_break() {
    for (before, after, more) in [
        ("$ world", "$ aworld", "$ abworld"),
        // Past a gap of blanks.
        ("$     // note", "$ a    // note", "$ ab    // note"),
        // The typed letter repeats what follows.
        ("$ aaa", "$ aaaa", "$ abaaa"),
    ] {
        let mut window = Window::new(40);
        window.screen(&[before], (0, 2), Some(0));
        window.press('a');
        window.screen(&[after], (0, 3), Some(1));
        window.type_text("bc");
        window.draws_nothing();
        window.screen(&[more], (0, 4), Some(2));
        window.draws_nothing();
    }
}

#[test]
fn a_bracket_pushed_by_later_echoes_hides_until_the_next_break() {
    let mut window = Window::at(40, "$ ");
    window.press('(');
    window.screen(&["$ ()"], (0, 3), Some(1));
    window.type_text("ab");
    window.draws(0, "ab");
    window.screen(&["$ (a)"], (0, 4), Some(2));
    window.draws_nothing();
    window.key(BareKey::End);
    window.screen(&["$ (a)"], (0, 5), Some(4));
    window.type_text("xy");
    window.screen(&["$ (a)x"], (0, 6), Some(5));
    window.draws(0, "y");
}

// The handled count.

#[test]
fn an_ignored_key_is_forgotten_and_hides_until_the_next_echo() {
    let mut window = Window::echoed(40, "ab");
    window.type_text("cd");
    window.draws(0, "cd");
    window.line("$ ab", Some(3));
    window.draws_nothing();
    window.press('e');
    window.draws_nothing();
    window.line("$ abd", Some(4));
    window.draws(0, "e");
}

/// The count of the first `e` comes before its echo, which then looks like that of the second.
#[test]
fn a_late_echo_of_an_ignored_key_proves_nothing() {
    let mut window = Window::at(40, "$ ");
    window.type_text("sl");
    window.line("$ sl", Some(2));
    window.press('e');
    window.line("$ sl", Some(3));
    window.type_text("ep");
    window.line("$ sle", Some(3));
    window.draws_nothing();
}

#[test]
fn an_echo_that_can_begin_with_older_text_proves_nothing() {
    let mut window = Window::at(40, "$ ");
    window.send(ClientToServerMsg::Paste("b".to_owned()));
    window.type_text("bbx");
    // The pasted `b` and one more, not the two typed ones.
    window.line("$ bb", Some(1));
    window.draws_nothing();
}

#[test]
fn handled_text_that_fits_nowhere_is_forgotten() {
    let mut window = Window::echoed(40, "ab");
    window.type_text("cd");
    window.line("menu", Some(3));
    window.draws_nothing();
    window.line("menud", Some(4));
    window.press('e');
    window.draws(0, "e");
}

#[test]
fn a_hidden_cursor_changes_nothing() {
    let mut window = Window::echoed(40, "ab");
    window.press('c');
    window.hidden(&["loading"], None);
    window.draws(0, "c");
    window.line("$ ab", None);
    window.draws(0, "c");
}

#[test]
fn a_count_that_arrives_with_a_hidden_cursor_covers_later_frames() {
    let mut window = Window::echoed(40, "ab");
    window.press('c');
    window.hidden(&["$ ab"], Some(3));
    window.draws(0, "c");
    window.line("$ ab", None);
    window.draws_nothing();
}

#[test]
fn only_key_text_and_paste_take_a_number() {
    let mut window = Window::echoed(40, "ab");
    window.send(ClientToServerMsg::RequestRepaint);
    window.send(ClientToServerMsg::RenderFrameAck { seq: 9 });
    window.press('c');
    // Messages without a number do not end the run either.
    window.draws(0, "c");
    window.line("$ ab", Some(2));
    window.draws(0, "c");
    window.send(ClientToServerMsg::Text("x".to_owned()));
    window.send(ClientToServerMsg::Paste("y".to_owned()));
    window.line("$ abcxy", Some(5));
    window.press('d');
    window.line("$ abcxyd", Some(6));
    window.type_text("ef");
    window.line("$ abcxyd", Some(6));
    window.draws(0, "ef");
    window.line("$ abcxyd", Some(7));
    window.draws_nothing();
}

// Prompts that do not echo.

#[test]
fn nothing_is_drawn_at_a_silent_prompt() {
    let mut window = Window::at(40, "Password: ");
    for count in 1..=6 {
        window.press('s');
        window.draws_nothing();
        window.line("Password: ", Some(count));
        window.draws_nothing();
    }
}

#[test]
fn nothing_is_drawn_at_a_masked_prompt() {
    let mut window = Window::at(40, "Password: ");
    let mut line = "Password: ".to_owned();
    for (index, typed) in "a*b**c".chars().enumerate() {
        window.press(typed);
        window.press('*');
        window.draws_nothing();
        line.push('*');
        window.line(&line, Some(2 * index as u64 + 1));
        window.draws_nothing();
        line.push('*');
        window.line(&line, Some(2 * index as u64 + 2));
        window.draws_nothing();
    }
}

#[test]
fn a_prompt_with_letters_of_a_password_typed_ahead_proves_nothing() {
    let mut window = Window::echoed(40, "su");
    window.key(BareKey::Enter);
    window.screen(&["$ su", ""], (1, 0), Some(3));
    window.type_text("d: ");
    window.screen(&["$ su", "Password: "], (1, 10), Some(3));
    window.draws_nothing();
    window.press('x');
    window.draws_nothing();
}

/// The program echoes the end of the command only after the server has handled it. The
/// password typed ahead starts with the same letter. The terminal does not echo the password.
#[test]
fn a_late_echo_of_the_command_does_not_prove_a_password_typed_ahead() {
    let mut window = Window::echoed(40, "sudo l");
    window.press('s');
    window.line("$ sudo l", Some(7));
    window.key(BareKey::Enter);
    window.type_text("secret");
    window.line("$ sudo ls", Some(7));
    window.draws_nothing();
    window.screen(&["$ sudo ls", "Password: "], (1, 10), Some(8));
    window.draws_nothing();
}

#[test]
fn a_late_echo_without_any_count_does_not_prove_either() {
    let mut window = Window::echoed(40, "sudo l");
    window.press('s');
    window.key(BareKey::Enter);
    window.type_text("secret");
    window.line("$ sudo ls", None);
    window.draws_nothing();
}

#[test]
fn a_late_echo_after_a_deletion_is_recognized() {
    let mut window = Window::echoed(40, "sudo l");
    window.type_text("xs");
    window.line("$ sudo l", Some(8));
    window.erase(2);
    window.press('s');
    window.key(BareKey::Enter);
    window.type_text("secret");
    window.line("$ sudo l", Some(11));
    window.line("$ sudo ls", Some(11));
    window.draws_nothing();
}

/// The count of a typo and its deletion comes before their echo. The screen looks the same
/// before and after both, so it does not tell that the typo can still appear.
#[test]
fn a_late_echo_of_a_deleted_typo_does_not_prove_a_password_typed_ahead() {
    // The keys counted by the frame that follows the typo: both, or also an unechoed `s`.
    for counted_after_typo in [false, true] {
        let mut window = Window::echoed(40, "sudo l");
        window.press('h');
        window.erase(1);
        window.line("$ sudo l", Some(8));
        window.press('s');
        if counted_after_typo {
            window.line("$ sudo l", Some(9));
        }
        window.key(BareKey::Enter);
        window.type_text("hunter2");
        let handled = Some(if counted_after_typo { 9 } else { 8 });
        for line in ["$ sudo lh", "$ sudo l", "$ sudo ls"] {
            window.line(line, handled);
            window.draws_nothing();
        }
    }
}

/// The letters were handled before their echo and forgotten, so the Backspace has no known
/// text to delete. The late echo still runs from them into the space typed after it.
#[test]
fn a_late_echo_across_a_deletion_of_forgotten_text_proves_nothing() {
    let mut window = Window::at(40, "$ ");
    window.type_text("gae");
    window.line("$ ga", Some(3));
    window.press('c');
    window.erase(1);
    window.press(' ');
    window.key(BareKey::Enter);
    window.type_text("e hunter2");
    window.line("$ gae ", Some(7));
    window.draws_nothing();
}

/// Text that follows a corrected typo shows that the typo was echoed, so its letter can prove
/// the next line.
#[test]
fn a_deleted_typo_is_settled_by_the_text_after_it() {
    let mut window = Window::echoed(40, "l");
    window.press('h');
    window.erase(1);
    window.line("$ l", Some(3));
    window.press('s');
    window.line("$ ls", Some(4));
    window.key(BareKey::Enter);
    window.type_text("hi");
    window.screen(&["$ ls", "$ "], (1, 2), Some(5));
    window.screen(&["$ ls", "$ h"], (1, 3), Some(6));
    window.draws(0, "i");
}

/// The blank before the late `s` belongs to the prompt. It must not count as the blank typed
/// before the password, which would make the two look like new text.
#[test]
fn the_blank_of_a_prompt_does_not_tell_a_late_echo_from_new_text() {
    let mut window = Window::at(40, "$ ");
    window.press('s');
    window.line("$ ", Some(1));
    window.key(BareKey::Enter);
    window.type_text(" secret");
    window.line("$ s", Some(2));
    window.draws_nothing();
}

#[test]
fn a_late_echo_of_pasted_text_proves_nothing() {
    for paste in [ClientToServerMsg::Paste, ClientToServerMsg::Text] {
        let mut window = Window::at(40, "$ ");
        window.send(paste("ls".to_owned()));
        window.type_text("sx");
        window.line("$ l", Some(1));
        window.line("$ ls", Some(1));
        window.draws_nothing();
    }
}

#[test]
fn a_repeated_command_proves_once_it_differs() {
    let mut window = Window::at(40, "$ ");
    window.type_text("ls");
    window.key(BareKey::Enter);
    window.type_text("lsx -a");
    window.screen(&["$ ls", "$ "], (1, 2), Some(3));
    window.screen(&["$ ls", "$ l"], (1, 3), Some(4));
    window.draws_nothing();
    window.screen(&["$ ls", "$ ls"], (1, 4), Some(5));
    window.draws_nothing();
    window.screen(&["$ ls", "$ lsx"], (1, 5), Some(6));
    window.draws(0, " -a");
}

#[test]
fn the_mouse_ends_the_run_without_taking_a_number() {
    let press = MouseEvent::new_left_press_event(Position::new(1, 1));
    let motion = MouseEvent::new_buttonless_motion(Position::new(1, 1));
    for event in [press, motion] {
        let messages = [
            ClientToServerMsg::PaneMouse(PaneMouse {
                epoch: 0,
                revision: 0,
                token: 0,
                dx: 0,
                dy: 0,
                event,
            }),
            ClientToServerMsg::Action {
                action: Action::MouseEvent { event },
                terminal_id: None,
                client_id: None,
                is_cli_client: false,
            },
        ];
        for message in messages {
            let mut window = Window::echoed(40, "ab");
            window.press('c');
            window.send(message);
            window.draws(0, "c");
            // What was drawn stays, and nothing typed later joins it.
            window.type_text("xy");
            window.draws(0, "c");
            window.line("$ abc", Some(3));
            window.draws_nothing();
            window.line("$ abcx", Some(4));
            window.draws(0, "y");
            window.line("$ abcx", Some(5));
            window.draws_nothing();
        }
    }
}

/// One frame echoes a character from each side of a break. Both look like the text after it.
#[test]
fn an_echo_from_both_sides_of_a_break_proves_nothing() {
    let motion = MouseEvent::new_buttonless_motion(Position::new(1, 1));
    let breaks: [fn(&mut Window, MouseEvent); 2] = [
        |window, event| {
            window.send(ClientToServerMsg::Action {
                action: Action::MouseEvent { event },
                terminal_id: None,
                client_id: None,
                is_cli_client: false,
            });
        },
        |window, _| window.key(BareKey::End),
    ];
    for input in breaks {
        // Everything typed is on the screen once the last dash is erased.
        let mut window = Window::at(40, "$ ");
        window.press('-');
        input(&mut window, motion);
        window.type_text("--");
        let handled = Some(window.sent - 1);
        window.line("$ --", handled);
        window.erase(1);
        window.draws_nothing();
        window.line("$ --", handled);
        window.draws_nothing();

        // The third dot belongs where the next text would be drawn.
        let mut window = Window::echoed(40, "wait");
        window.press('.');
        input(&mut window, motion);
        window.type_text("..");
        let handled = window.sent - 1;
        window.line("$ wait..", Some(handled));
        window.type_text(" ok");
        window.draws_nothing();
        window.line("$ wait...", Some(handled + 1));
        window.draws_nothing();
        window.line("$ wait... o", Some(handled + 3));
        window.draws(0, "k");
    }
}

/// Neither old run alone explains the echo, but the two together do.
#[test]
fn an_echo_of_text_around_an_older_break_proves_nothing() {
    let mut window = Window::at(40, "$ ");
    for typed in ['a', 'b'] {
        window.press(typed);
        window.key(BareKey::End);
    }
    window.type_text("abx");
    window.line("$ ab", Some(4));
    window.draws_nothing();
    window.line("$ ababx", Some(window.sent));
    window.draws_nothing();
}

/// The word wraps with a letter that was on the screen before, so the echo includes that `b`.
/// The first `a` after it was counted before its echo.
#[test]
fn a_shown_word_that_wraps_is_not_taken_for_new_text() {
    let mut window = Window::echoed(12, "abcdefg b");
    window.press('a');
    window.line("$ abcdefg b", Some(10));
    window.screen(&["$ abcdefg", "  "], (1, 2), Some(10));
    window.type_text("aa");
    window.screen(&["$ abcdefg", "  baa"], (1, 5), Some(11));
    window.erase(1);
    window.draws_nothing();
}

/// A frame can catch the program after it moved the cursor back to redraw its line. The next
/// one then prints `bc` again with one new `b`, not with the two that were typed.
#[test]
fn a_line_printed_again_behind_a_prompt_is_not_taken_for_new_text() {
    let mut window = Window::echoed(40, "bc");
    window.press('b');
    window.line("$ bc", Some(3));
    window.press('b');
    window.line("$ ", Some(3));
    window.erase(1);
    for handled in [3, 3, 4, 5] {
        window.line("$ bcb", Some(handled));
        window.draws_nothing();
    }
}

/// The same with a doubled letter whose deletion is on its way.
#[test]
fn a_corrected_letter_is_not_covered_after_its_line_is_printed_again() {
    for handled in [2, 3, 4] {
        let mut window = Window::echoed(40, "i");
        window.type_text("hh");
        window.line("$ i", Some(2));
        window.erase(1);
        window.line("$ ", Some(2));
        for _ in 0..2 {
            window.line("$ ih", Some(handled));
            window.draws_nothing();
        }
        window.press('f');
        window.draws_nothing();
    }
}

/// The row starts with an `a` from before the break. It must not stand in for the typed one that
/// was counted before its echo, or `b` would be drawn where that one belongs.
#[test]
fn a_letter_at_the_left_edge_does_not_stand_in_for_a_missing_one() {
    let mut window = Window::at(40, "");
    window.press('a');
    window.line("a", Some(1));
    window.key(BareKey::End);
    window.press('a');
    window.line("aa", Some(2));
    window.type_text("ab");
    for _ in 0..2 {
        window.line("aa", Some(4));
        window.draws_nothing();
    }
    window.line("aaa", Some(4));
    window.draws_nothing();
    window.line("aaab", Some(5));
    window.draws_nothing();
}

/// The same with several repeated letters on their way. Only longer texts than the row fit, and
/// they must not be chosen either: `b` would be drawn, or an `a` covered, too early.
#[test]
fn letters_at_the_left_edge_do_not_stand_in_for_several_missing_ones() {
    let deletion = [BareKey::Char('a'), BareKey::Char('a'), BareKey::Backspace];
    let letters = [BareKey::Char('a'), BareKey::Char('a'), BareKey::Char('b')];
    let more_letters = [
        BareKey::Char('a'),
        BareKey::Char('a'),
        BareKey::Char('a'),
        BareKey::Char('b'),
    ];
    for keys in [&deletion[..], &letters, &more_letters] {
        for handled in 4..=3 + keys.len() as u64 {
            let mut window = Window::at(40, "");
            window.press('a');
            window.line("a", Some(1));
            window.key(BareKey::End);
            window.press('a');
            window.line("aa", Some(3));
            for key in keys {
                window.key(*key);
            }
            for _ in 0..2 {
                window.line("aa", Some(handled));
                window.draws_nothing();
            }
        }
    }
}

/// The final text is longer than the row by more than one letter. Its last two look like the
/// first two on the row, and the Backspace must not cover the second.
#[test]
fn a_joined_word_much_longer_than_its_row_is_not_matched_at_the_left_edge() {
    let mut window = Window::at(40, "");
    window.press('a');
    window.line("a", Some(1));
    window.key(BareKey::End);
    window.type_text("ab");
    window.line("aa", Some(3));
    window.draws(0, "b");
    window.type_text("aa");
    window.line("aa", Some(4));
    window.draws_nothing();
    window.erase(1);
    window.draws_nothing();
}

/// Without a letter that could stand in for another, the column still tells what has arrived.
#[test]
fn text_joined_at_the_left_edge_is_drawn_when_only_one_text_fits() {
    let mut window = Window::at(40, "");
    window.press('a');
    window.line("a", Some(1));
    window.key(BareKey::End);
    window.type_text("bcd");
    window.line("ab", Some(3));
    window.draws(0, "cd");
    window.line("abc", Some(4));
    window.draws(0, "d");
}

/// The program can print a character from before the break again, so the same one after it causes
/// doubt until the text differs.
#[test]
fn text_that_repeats_what_a_break_follows_proves_once_it_differs() {
    let mut window = Window::echoed(40, "-");
    window.key(BareKey::End);
    window.type_text("--xy");
    window.line("$ ---", Some(2));
    window.draws_nothing();
    window.line("$ ---x", Some(5));
    window.draws(0, "y");
}

// The right edge and other limits.

#[test]
fn text_stops_at_the_right_edge() {
    let mut window = Window::echoed(8, "ab");
    window.type_text("cdefgh");
    assert_eq!(
        window
            .predictor
            .prediction()
            .map(|it| (it.text, it.cursor_column)),
        Some(("cdef".to_owned(), 7))
    );
}

#[test]
fn text_stops_before_a_border() {
    let mut window = Window::new(20);
    window.screen(&["│ >       │"], (0, 4), Some(0));
    window.press('a');
    window.screen(&["│ > a     │"], (0, 5), Some(1));
    window.type_text("bcdefghi");
    assert_eq!(
        window
            .predictor
            .prediction()
            .map(|it| (it.text, it.cursor_column)),
        Some(("bcdef".to_owned(), 9))
    );
}

#[test]
fn columns_are_those_of_the_screen() {
    let mut window = Window::new(20);
    window.columns = 10..18;
    window.screen(&["left      $ "], (0, 12), Some(0));
    window.press('a');
    window.screen(&["left      $ a"], (0, 13), Some(1));
    window.type_text("bcdefgh");
    let prediction = window.predictor.prediction().expect("a prediction");
    assert_eq!(prediction.column, 13);
    assert_eq!(prediction.text, "bcdef");
    assert_eq!(prediction.cursor_column, 17);
}

#[test]
fn a_character_in_the_last_column_leaves_nothing_to_draw() {
    // On the first row.
    let mut window = Window::echoed(8, "abcd");
    window.type_text("ef");
    window.draws(0, "ef");
    window.hidden(&["$ abcdef"], Some(window.sent));
    window.draws_nothing();

    // After a wrap.
    let mut window = Window::echoed(8, "abcd");
    window.type_text("efghijkl");
    window.screen(&["$ abcdef", "ghijkl"], (1, 6), Some(window.sent));
    window.type_text("mn");
    window.draws(0, "mn");
    window.hidden(&["$ abcdef", "ghijklmn"], Some(window.sent));
    window.draws_nothing();

    // Two rows in one frame, the second filled by spaces.
    let mut window = Window::echoed(8, "abcd");
    window.type_text("ef");
    window.type_text(&" ".repeat(8));
    window.draws(0, "ef");
    window.hidden(&["$ abcdef"], None);
    window.draws_nothing();
}

#[test]
fn a_hidden_cursor_before_the_last_character_keeps_the_prediction() {
    let mut window = Window::echoed(8, "abcd");
    window.type_text("ef");
    window.hidden(&["$ abcde"], None);
    window.draws(0, "ef");
}

// Speed.

/// The speed after these measurements, in milliseconds, with nothing drawn early after any.
fn measured(latencies: &[u64]) -> Speed {
    let mut speed = Speed::default();
    for latency in latencies {
        speed.record(Duration::from_millis(*latency), false);
    }
    speed
}

/// Type a letter, let it be echoed after `latency`, and return the prediction for the next one.
fn echo_after(window: &mut Window, line: &mut String, latency: u64) -> Option<Prediction> {
    window.press('a');
    line.push('a');
    window.now += Duration::from_millis(latency);
    let handled = window.sent;
    window.paint_now(Some(handled), |painter| {
        painter.text(0, 0, line);
        painter.cursor(0, line.len(), CursorShape::Block);
    });
    // A pending character makes the decision visible.
    window.press('#');
    let prediction = window.predictor.prediction();
    window.erase(1);
    prediction
}

/// Clean to Rtt150. Deliver an echo before a simultaneous keypress, so a preview
/// on that frame counts only keys already sent and still awaiting confirmation.
fn first_preview(first_batch: usize) -> (Duration, usize, usize) {
    let mut window = Window::at(80, "$ ");
    let mut line = String::from("$ ");
    let echo = |window: &mut Window, line: &str, handled| {
        window.paint_now(Some(handled), |painter| {
            painter.text(0, 0, line);
            painter.cursor(0, line.len(), CursorShape::Block);
        });
    };
    for letter in "abcdefgh".chars() {
        window.press(letter);
        line.push(letter);
        window.wait(10);
        let sent = window.sent;
        echo(&mut window, &line, sent);
    }
    assert_eq!(window.predictor.typing_status(), (8, Some("fast-link")));

    let warmup = line.len();
    let start = window.now;
    let keys = "ijklmnopqrstuv";
    assert!(keys.is_ascii(), "each key must occupy one byte");
    for (sent, letter) in keys.char_indices() {
        // At 50 ms per key, the third tick confirms the first letter.
        let confirmed = sent.saturating_sub(2);
        if confirmed >= first_batch {
            echo(
                &mut window,
                &line[..warmup + confirmed],
                8 + confirmed as u64,
            );
            if window.drawn().is_some() {
                window.draws(0, &keys[confirmed..sent]);
                return (window.now - start, sent, confirmed);
            }
        }
        window.press(letter);
        assert_eq!(window.predictor.typing_status().1, Some("fast-link"));
        line.push(letter);
        window.wait(50);
    }
    panic!("no preview after sustained slowdown");
}

#[test]
fn sustained_slowdown_resumes_previews() {
    assert_eq!(first_preview(1), (Duration::from_millis(350), 7, 5));
    assert_eq!(first_preview(3), (Duration::from_millis(450), 9, 7));
}

#[test]
fn previews_stop_again_when_the_link_recovers() {
    let mut latencies = vec![10; RECENT];
    latencies.extend([150; 5]);
    latencies.extend([10; RECENT]);
    let drawn = drawn_after(&latencies);
    let mut expected = vec![false; latencies.len()];
    expected[RECENT + 4..RECENT + 8].fill(true);
    assert_eq!(drawn, expected);
}

#[test]
fn isolated_and_repeated_stalls_break_the_slowdown_streak() {
    let mut latencies = vec![10; RECENT];
    latencies.extend([150, 10, 10]);
    latencies.extend([150, 150, 150, 150, 10, 10].repeat(4));
    latencies.extend([10, 10, 150, 150, 700, 150, 150, 150]);
    assert_eq!(drawn_after(&latencies), vec![false; latencies.len()]);
}

#[test]
fn predictions_follow_the_measured_latency() {
    let mut window = Window::at(200, "$ ");
    let mut line = "$ ".to_owned();
    let mut seen = Vec::new();
    // Slow, then fast enough to drop the underline and later the text, then slow again.
    for latency in [180, 90, 20, 500].into_iter().flat_map(|it| [it; RECENT]) {
        let prediction = echo_after(&mut window, &mut line, latency);
        let underline = prediction.map(|it| it.underline);
        if seen.last() != Some(&underline) {
            seen.push(underline);
        }
    }
    assert_eq!(seen, [Some(true), Some(false), None, Some(true)]);
}

#[test]
fn a_link_counts_as_slow_until_the_first_measurement() {
    let speed = Speed::default();
    assert!(speed.show && speed.underline);

    for (milliseconds, show, underline) in [
        (30, false, false),
        (40, false, false),
        // Between two thresholds the state stays as it was, which is slow at first.
        (41, true, false),
        (61, true, false),
        (100, true, false),
        (101, true, true),
        (161, true, true),
    ] {
        let speed = measured(&[milliseconds]);
        assert_eq!((speed.show, speed.underline), (show, underline));
    }

    // Exactly 60 ms does not show yet, and exactly 160 ms is not underlined yet.
    for (milliseconds, show, underline) in [
        (60, false, false),
        (61, true, false),
        (160, true, false),
        (161, true, true),
    ] {
        let mut speed = measured(&[20]);
        for _ in 0..RECENT {
            speed.record(Duration::from_millis(milliseconds), false);
        }
        assert_eq!((speed.show, speed.underline), (show, underline));
    }
}

/// Busy programs and computers stall again and again. Letters drawn early for a few keys and then
/// not would make typing stutter.
#[test]
fn stalls_do_not_make_a_fast_link_slow() {
    for latency in [5, 20, 40] {
        let mut window = Window::at(400, "$ ");
        let mut line = "$ ".to_owned();
        for key in 0..100 {
            // Up to three in a row, and never fewer than two answers without one in `RECENT`.
            let stalls = key > 0 && matches!(key % 5, 1..=3);
            let latency = if stalls { 700 } else { latency };
            assert_eq!(
                echo_after(&mut window, &mut line, latency),
                None,
                "after key {key} at {latency} ms"
            );
        }
    }
}

/// The first measurement cannot tell a stall from a slow link, but the next one does.
#[test]
fn a_stall_as_the_first_measurement_wears_off() {
    assert!(measured(&[5000]).show);
    assert!(!measured(&[5000, 20]).show);
}

/// An echo that is matched to the wrong key can look too fast.
#[test]
fn one_short_measurement_does_not_make_a_slow_link_fast() {
    let mut speed = measured(&[150; RECENT]);
    for latency in [0].into_iter().chain([150; RECENT]) {
        speed.record(Duration::from_millis(latency), false);
        assert!(speed.show && speed.underline == measured(&[150]).underline);
    }
}

/// On a link with jitter, a few answers are always quick. Drawing must not stop and start for them.
#[test]
fn a_few_quick_answers_do_not_make_a_slow_link_fast() {
    let mut speed = measured(&[90; RECENT]);
    for latency in [90, 35, 80, 100, 38, 75, 110, 95].repeat(10) {
        speed.record(Duration::from_millis(latency), false);
        assert!(speed.show, "after {latency} ms");
    }
    // Half of them do.
    let mut speed = measured(&[90; RECENT]);
    let shows = [35; RECENT / 2].map(|latency| {
        speed.record(Duration::from_millis(latency), false);
        speed.show
    });
    assert_eq!(shows, [true, true, true, false]);
}

/// Type letters on a new connection with these latencies. For each, tell whether the next letter is
/// drawn early.
fn drawn_after(latencies: &[u64]) -> Vec<bool> {
    let mut window = Window::at(400, "$ ");
    let mut line = "$ ".to_owned();
    latencies
        .iter()
        .map(|latency| echo_after(&mut window, &mut line, *latency).is_some())
        .collect()
}

#[test]
fn one_quick_answer_does_not_make_a_new_slow_link_fast() {
    for quick in 2..RECENT {
        for (latency, underline) in [(50, false), (90, false), (150, true), (200, true)] {
            let mut latencies = [latency; 2 * RECENT];
            latencies[quick] = 0;
            assert_eq!(
                drawn_after(&latencies),
                [true; 2 * RECENT],
                "at {latency} ms with a quick answer at {quick}"
            );
            for count in 1..=latencies.len() {
                assert_eq!(measured(&latencies[..count]).underline, underline);
            }
        }
    }
}

/// The second answer cannot tell a stall before it from a slow link with one quick answer. The
/// fourth one can.
#[test]
fn a_quick_second_answer_makes_a_slow_link_fast_only_briefly() {
    for latency in [50, 90, 150] {
        let mut latencies = [latency; 2 * RECENT];
        latencies[1] = 0;
        let mut expected = [true; 2 * RECENT];
        expected[1..3].fill(false);
        assert_eq!(drawn_after(&latencies), expected, "at {latency} ms");
        assert_eq!(
            measured(&latencies[..4]).underline,
            measured(&[latency]).underline
        );
    }
}

#[test]
fn a_few_quick_answers_do_not_make_a_new_slow_link_fast() {
    let jitter = [90, 35, 80, 100, 38, 75, 110, 95];
    for start in 0..jitter.len() {
        let mut latencies = jitter;
        latencies.rotate_left(start);
        if latencies[0] <= 40 {
            // The first answer decides alone.
            continue;
        }
        let drawn = drawn_after(&latencies.repeat(5));
        // Only a quick second answer counts for more, and not for long.
        let from = if latencies[1] <= 40 { 3 } else { 0 };
        assert!(
            drawn[from..].iter().all(|drawn| *drawn),
            "{latencies:?}: {drawn:?}"
        );
    }

    // Two quick answers among the first four are half of them, but two among eight are few.
    let drawn = drawn_after(&[90, 35, 38, 100, 75, 110, 95, 90, 90, 35, 38, 100]);
    assert_eq!(drawn.iter().position(|drawn| !drawn), Some(1));
    assert!(drawn[RECENT - 1..].iter().all(|drawn| *drawn), "{drawn:?}");
}

/// With one ordinary stall among the first four, the answers still look like those of a slow link.
#[test]
fn a_stall_does_not_keep_a_slow_link_with_a_quick_answer_fast() {
    for stall in [0, 2, 3] {
        let mut latencies = [90; 2 * RECENT];
        latencies[1] = 20;
        latencies[stall] = 700;
        let mut expected = [true; 2 * RECENT];
        expected[1..3].fill(false);
        assert_eq!(drawn_after(&latencies), expected, "with a stall at {stall}");
    }
}

/// Such a link looks like a fast one that stalls until only one of `RECENT` answers was quick.
#[test]
fn a_quick_second_answer_stops_letters_for_longer_on_a_very_slow_link() {
    let mut latencies = [600; 2 * RECENT];
    latencies[1] = 0;
    let mut expected = [true; 2 * RECENT];
    expected[1..RECENT - 1].fill(false);
    assert_eq!(drawn_after(&latencies), expected);
}

/// One quick answer between stalls is enough. More stalls do not make the link slow again while at
/// least two of `RECENT` answers are quick.
#[test]
fn stalls_around_the_first_quick_answer_do_not_make_a_fast_link_slow_again() {
    for latency in [5, 20, 40] {
        for stall in [300, 700] {
            let start = [stall, latency, stall, stall];
            let quick = [latency; 2 * RECENT];
            let stalls = [latency, latency, stall, stall, stall];
            for latencies in [
                [&start[..], &quick[..]].concat(),
                start.repeat(8),
                [&start[..], &[stall], &stalls.repeat(6)[..]].concat(),
            ] {
                let mut expected = vec![false; latencies.len()];
                expected[0] = true;
                assert_eq!(drawn_after(&latencies), expected, "{latencies:?}");
                for count in 2..=latencies.len() {
                    assert!(!measured(&latencies[..count]).underline);
                }
            }
        }
    }
}

/// Two quick answers in a row after the first stalls make the link fast, and the usual pattern of
/// stalls does not change that.
#[test]
fn stalls_at_the_start_of_a_fast_link_wear_off_once() {
    for stalls in 1..=3 {
        // Up to three stalls, then the pattern of `stalls_do_not_make_a_fast_link_slow`.
        let mut latencies = vec![700; stalls];
        latencies.extend([20, 20, 700, 700, 700].repeat(10));
        let drawn = drawn_after(&latencies);
        let switches = drawn.windows(2).filter(|pair| pair[0] != pair[1]).count();
        assert_eq!((drawn[0], switches), (true, 1), "{stalls}: {drawn:?}");
        assert!(!drawn[2 * RECENT]);
    }
}

/// The count of a letter comes before its echo if the program is busy. A Backspace typed since then
/// leaves the text as the frame shows it, but the program cannot have answered it yet.
#[test]
fn a_letter_deleted_before_its_echo_is_not_a_short_measurement() {
    let soon = Duration::from_millis(10);

    let mut window = Window::in_composer();
    window.press('h');
    window.wait(400);
    window.erase(1);
    window.now -= STEP - soon;
    window.composer("", Some(1));
    window.press('x');
    window.draws(0, "x");

    // The late echo of the first `c` looks like that of the second one.
    let mut window = Window::echoed(40, "ab");
    window.press('c');
    window.wait(400);
    window.erase(1);
    window.now -= STEP - soon;
    window.line("$ ab", Some(3));
    window.press('c');
    window.now -= STEP - soon;
    window.line("$ abc", Some(3));
    window.press('d');
    window.draws(0, "d");
    let shortest = window.predictor.speed.recent.iter().min();
    assert_eq!(shortest, Some(&STEP));
}

#[test]
fn a_link_that_becomes_fast_hides_no_drawn_letter() {
    let mut window = Window::at(40, "$ ");
    let show = |window: &mut Window, line: &str| {
        window.now += Duration::from_millis(10);
        window.paint_now(None, |painter| {
            painter.text(0, 0, line);
            painter.cursor(0, line.len(), CursorShape::Block);
        });
    };
    window.press('a');
    window.line("$ a", None);
    window.type_text("bcd");
    window.draws(0, "bcd");
    // These short measurements make the link fast, but the letters are on the screen already.
    show(&mut window, "$ ab");
    window.draws(0, "cd");
    show(&mut window, "$ abc");
    window.draws(0, "d");
    // Letters typed on are drawn as well, until the program has caught up.
    window.press('e');
    window.draws(0, "de");
    show(&mut window, "$ abcde");
    window.press('f');
    window.draws_nothing();
}

#[test]
fn a_steadily_slow_link_gets_its_underline() {
    let mut speed = measured(&[20]);
    for _ in 0..RECENT {
        speed.record(Duration::from_secs(1), false);
    }
    assert!(speed.show && speed.underline);
}

// Empty composers.

#[test]
fn the_first_letter_in_an_empty_composer_is_drawn_at_once() {
    for typed in "h/@#$&:~".chars() {
        let mut window = Window::in_composer();
        window.press(typed);
        assert_eq!(
            window.predictor.prediction(),
            Some(Prediction {
                row: 1,
                column: 2,
                cover: 0,
                text: typed.to_string(),
                clear: PLACEHOLDER.len(),
                cursor_column: 3,
                underline: true,
            })
        );
        // Frames without news leave it, whether or not they have a cursor.
        window.composer("", Some(0));
        window.hidden(&[], Some(0));
        window.composer("", Some(0));
        window.draws(0, &typed.to_string());
        window.press('i');
        window.composer(&typed.to_string(), Some(1));
        window.draws(0, "i");
        assert_eq!(window.predictor.prediction().map(|it| it.clear), Some(0));
        window.composer(&format!("{typed}i"), Some(2));
        window.draws_nothing();
    }
}

#[test]
fn a_prompt_without_the_rule_waits_for_an_echo() {
    let mut window = Window::at(40, "❯ ");
    window.type_text("ls");
    window.draws_nothing();
    window.line("❯ l", Some(1));
    window.draws(0, "s");
}

#[test]
fn deleting_everything_in_a_composer_goes_on() {
    let mut window = Window::in_composer();
    window.press('h');
    window.erase(1);
    window.draws_nothing();
    window.type_text("hello");
    window.draws(0, "hello");
    // The late first letter, its deletion, and the word.
    window.composer("h", Some(1));
    window.draws(0, "ello");
    window.composer("", Some(2));
    window.draws(0, "hello");
    window.composer("hello", Some(7));
    window.draws_nothing();
    window.erase(5);
    window.draws(5, "");
    window.press('a');
    window.draws(5, "a");
    window.composer("", Some(12));
    window.draws(0, "a");
    // One Backspace more than there is text.
    window.erase(2);
    window.draws_nothing();
    window.press('b');
    window.draws(0, "b");
}

#[test]
fn a_key_that_the_composer_ignores_disappears_when_it_was_handled() {
    let mut window = Window::in_composer();
    window.press('j');
    window.draws(0, "j");
    window.composer("", Some(1));
    window.draws_nothing();
    // The program can still show it, so the next text waits for an echo.
    window.type_text("ab");
    window.draws_nothing();
    window.composer("a", Some(2));
    window.draws(0, "b");
    window.composer("ab", Some(3));
    window.submit();
    window.predicts_the_next_message();
}

#[test]
fn letters_with_a_meaning_in_an_empty_composer_are_not_drawn() {
    for typed in ['!', '?'] {
        let mut window = Window::in_composer();
        window.type_text(&format!("{typed}ab"));
        window.draws_nothing();
        window.composer("", Some(0));
        window.draws_nothing();
        // Once it was handled, a composer that is still empty takes text again.
        let mut window = Window::in_composer();
        window.press(typed);
        window.composer("", Some(1));
        window.press('a');
        window.draws(0, "a");
        // Behind text both are ordinary characters.
        window.press(typed);
        window.draws(0, &format!("a{typed}"));
    }
    // What was drawn before it stays covered until the program deletes it.
    let mut window = Window::in_composer();
    window.compose("h");
    window.erase(1);
    window.press('!');
    window.draws(1, "");
    window.composer("h", Some(1));
    window.draws(1, "");
    window.composer("", Some(2));
    window.draws_nothing();
}

/// After `!` a stalled program can be in its shell mode while its composer still looks empty. The next
/// mark is text there, so a letter after it is not the first one.
#[test]
fn a_mark_after_an_exclamation_mark_can_be_text() {
    for typed in ['!', '?'] {
        for between in ["", "?"] {
            let mut window = Window::in_composer();
            window.type_text(&format!("!{between}"));
            window.composer("", Some(window.sent));
            window.press(typed);
            window.composer("", Some(window.sent));
            window.type_text("ab");
            window.draws_nothing();
            // The program goes on, and its echo proves the pane.
            let text = format!("{between}{typed}ab");
            for length in 0..=text.len() {
                window.shell_mode(&text[..length], Some(window.sent));
                window.draws_nothing();
            }
            window.submit();
            window.predicts_the_next_message();
        }
        // Without an earlier `!` the program acts on both.
        let mut window = Window::in_composer();
        window.type_text(&format!("?{typed}"));
        window.composer("", Some(2));
        window.press('a');
        window.draws(0, "a");
    }
}

/// An echo of text typed after `!` shows that the program has handled it.
#[test]
fn an_echo_settles_an_exclamation_mark() {
    let mut window = Window::in_composer();
    window.press('!');
    window.shell_mode("", Some(1));
    window.press('l');
    window.shell_mode("l", Some(2));
    window.submit();
    window.press('?');
    window.composer("", Some(window.sent));
    window.press('a');
    window.draws(0, "a");
}

/// The frame with the older message says nothing about the marks after it.
#[test]
fn text_from_before_the_marks_does_not_settle_them() {
    let mut window = Window::in_composer();
    window.type_text("ok");
    window.key(BareKey::Enter);
    window.type_text("!?");
    window.composer("ok", Some(window.sent));
    window.composer("", Some(window.sent));
    window.press('a');
    window.draws_nothing();
}

/// Motion can move the focus away from the pane with the `!` and back. An echo in the other pane says
/// nothing about it.
#[test]
fn an_echo_in_another_pane_does_not_settle_an_exclamation_mark() {
    let mut window = Window::in_composer();
    window.press('!');
    window.focus(|window| window.send(motion()), 2, true, "");
    window.compose("ok");
    window.submit();
    window.focus(|window| window.send(motion()), 1, true, "");
    window.press('?');
    window.composer("", Some(window.sent));
    window.press('a');
    window.draws_nothing();
}

/// Claude can take a digit as an answer beside the empty composer.
#[test]
fn a_first_digit_in_an_empty_composer_waits_for_its_echo() {
    for typed in '0'..='9' {
        // It is text: the echo proves the run, and the next message starts at once.
        let mut window = Window::in_composer();
        window.press(typed);
        window.draws_nothing();
        window.composer("", Some(0));
        window.press('a');
        window.draws_nothing();
        window.composer(&typed.to_string(), Some(1));
        window.draws(0, "a");
        window.composer(&format!("{typed}a"), Some(2));
        window.submit();
        window.predicts_the_next_message();
        // It is an answer: nothing is drawn before an echo, also of the text after it.
        let mut window = Window::in_composer();
        window.press(typed);
        window.composer("", Some(1));
        window.draws_nothing();
        window.press('o');
        window.draws_nothing();
        window.press('k');
        window.draws_nothing();
        window.composer("o", Some(2));
        window.draws(0, "k");
        // Behind text it is an ordinary character.
        let mut window = Window::in_composer();
        window.press('a');
        window.press(typed);
        window.draws(0, &format!("a{typed}"));
    }
}

/// A composer run whose text was deleted does not draw a first digit either.
#[test]
fn a_first_digit_after_a_deletion_waits_for_its_echo() {
    // No frame showed the deleted letter.
    let mut window = Window::in_composer();
    window.press('h');
    window.erase(1);
    window.press('1');
    window.draws_nothing();
    window.composer("", Some(2));
    window.draws_nothing();
    window.composer("1", Some(3));
    window.press('2');
    window.draws(0, "2");
    // The deleted letter is still shown, and stays covered.
    let mut window = Window::in_composer();
    window.compose("h");
    window.erase(1);
    window.press('1');
    window.draws(1, "");
    window.composer("h", Some(1));
    window.draws(1, "");
    window.composer("", Some(2));
    window.draws_nothing();
    window.composer("1", Some(3));
    window.press('2');
    window.draws(0, "2");
    // The program has already deleted it.
    let mut window = Window::in_composer();
    window.compose("h");
    window.erase(1);
    window.composer("", Some(2));
    window.press('1');
    window.draws_nothing();
    window.composer("", Some(3));
    window.draws_nothing();
}

/// At any other prompt they are text.
#[test]
fn exclamation_and_question_marks_prove_an_ordinary_prompt() {
    for prompt in ["$ ", "❯ "] {
        for typed in ['!', '?'] {
            let mut window = Window::at(40, prompt);
            window.key(BareKey::Enter);
            window.line(prompt, Some(1));
            window.type_text(&format!("{typed}git"));
            window.draws_nothing();
            window.line(&format!("{prompt}{typed}"), Some(2));
            window.draws(0, "git");
        }
    }
}

/// The composer is recognized, but the count does not cover the Enter yet.
#[test]
fn a_mark_is_a_break_in_a_composer_that_is_not_trusted_yet() {
    for typed in ['!', '?'] {
        let mut window = Window::in_composer();
        window.compose("ok");
        window.key(BareKey::Enter);
        window.composer("", Some(2));
        window.press(typed);
        window.draws_nothing();
        window.composer("", Some(4));
        window.press('a');
        window.draws(0, "a");
        // Typed ahead of the composer, it is a pending letter like any other.
        let mut window = Window::in_composer();
        window.compose("ok");
        window.key(BareKey::Enter);
        window.type_text(&format!("{typed}a"));
        window.composer("", Some(3));
        window.draws_nothing();
        window.press('b');
        window.draws_nothing();
    }
}

#[test]
fn the_next_message_waits_for_the_count_of_the_enter() {
    let mut window = Window::in_composer();
    window.compose("ok");
    window.key(BareKey::Enter);
    window.composer("", Some(2));
    window.press('a');
    window.draws_nothing();
    window.composer("", Some(3));
    window.draws_nothing();
    window.press('b');
    window.draws_nothing();
    window.composer("a", Some(4));
    window.draws(0, "b");

    let mut window = Window::in_composer();
    window.prove();
    window.predicts_the_next_message();
}

#[test]
fn motion_before_the_first_letter_has_to_settle() {
    let mut window = Window::in_composer();
    window.send(motion());
    window.press('a');
    window.draws_nothing();

    let mut window = Window::in_composer();
    window.send(motion());
    window.wait(1000);
    window.press('a');
    window.draws(0, "a");

    // An Enter sent after the motion was handled.
    let mut window = Window::in_composer();
    window.send(motion());
    window.key(BareKey::Enter);
    window.composer("", Some(1));
    window.press('a');
    window.draws(0, "a");
}

#[test]
fn what_replaces_a_composer_has_to_echo() {
    for prompt in ["Password: ", "$ ", "❯ "] {
        let mut window = Window::in_composer();
        window.type_text("abc");
        window.draws(0, "abc");
        window.line(prompt, Some(0));
        window.draws_nothing();
        window.press('d');
        window.draws_nothing();
        window.line(prompt, Some(4));
        window.draws_nothing();
        window.press('e');
        window.line(&format!("{prompt}*"), Some(4));
        window.draws_nothing();
    }
}

/// Text of an earlier message arrives at the prompt that took the composer's place.
#[test]
fn a_late_echo_after_a_composer_run_proves_nothing() {
    let mut window = Window::in_composer();
    window.prove();
    window.type_text("ab");
    window.key(BareKey::Enter);
    window.line("Password: ", Some(window.sent));
    window.type_text("cb");
    window.line("Password: a", Some(window.sent));
    window.draws_nothing();
    window.line("Password: ab", Some(window.sent));
    window.draws_nothing();
}

/// The replaced composer no longer proves text, so a letter that older text explains does not either.
#[test]
fn an_idle_run_does_not_follow_what_replaces_its_composer() {
    let mut window = Window::in_composer();
    window.compose("x");
    window.press('a');
    window.key(BareKey::Enter);
    window.composer("xa", Some(window.sent));
    window.composer("", Some(window.sent));
    window.type_text("ab");
    window.draws(0, "ab");
    window.line("$ ", Some(window.sent - 2));
    window.draws_nothing();
    window.line("$ a", Some(window.sent - 2));
    window.draws_nothing();
}

#[test]
fn a_command_after_several_messages_is_drawn_after_its_first_echo() {
    let mut window = Window::in_composer();
    for message in ["please list the tests", "now fix the first bug", "/exit"] {
        let (first, rest) = message.split_at(2);
        window.type_text(first);
        window.draws(0, first);
        window.composer(first, Some(window.sent));
        window.type_text(rest);
        window.draws(0, rest);
        window.key(BareKey::Enter);
        window.composer(message, Some(window.sent - 3));
        window.composer("", Some(window.sent));
    }
    window.line("$ ", Some(window.sent));
    window.type_text("list");
    window.draws_nothing();
    window.line("$ l", Some(window.sent - 3));
    window.draws(0, "ist");
}

// Text that no frame showed.

fn click() -> ClientToServerMsg {
    pointer(MouseEvent::new_left_press_event(Position::new(1, 1)))
}

fn pointer(event: MouseEvent) -> ClientToServerMsg {
    ClientToServerMsg::PaneMouse(PaneMouse {
        epoch: 0,
        revision: 0,
        token: 0,
        dx: 0,
        dy: 0,
        event,
    })
}

fn action(action: Action) -> ClientToServerMsg {
    ClientToServerMsg::Action {
        action,
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    }
}

#[test]
fn unanswered_text_before_a_pointer_message_stays_in_its_place() {
    let messages: [fn() -> ClientToServerMsg; 3] =
        [motion, click, || action(Action::ToggleFocusFullscreen)];
    for message in messages {
        let mut window = Window::in_composer();
        window.type_text("hello");
        window.send(message());
        window.wait(1100);
        window.type_text(" world");
        window.draws(0, "hello");
        window.composer("hello", Some(0));
        window.draws_nothing();
        window.composer("hello", Some(5));
        window.draws_nothing();
        window.composer("hello world", Some(11));
        window.draws_nothing();
    }
    // Handled, but the motion is recent.
    let mut window = Window::in_composer();
    window.type_text("hello");
    window.composer("hello", Some(5));
    window.send(motion());
    window.composer("", Some(5));
    window.press('a');
    window.draws_nothing();
}

/// Counted input can still wait in a program that stalls.
#[test]
fn text_that_a_stalled_program_did_not_show_blocks_the_next() {
    let nothing: fn(&mut Window) = |_| {};
    let between: [fn(&mut Window); 3] = [
        nothing,
        |window| window.key(BareKey::Enter),
        |window| {
            window.send(motion());
            window.wait(1100);
        },
    ];
    for (index, between) in between.into_iter().enumerate() {
        for pasted in [false, true] {
            // ` wor` is pending when the count arrives, or typed after it.
            for early in [false, true] {
                let mut window = Window::in_composer();
                if pasted {
                    window.send(ClientToServerMsg::Paste("hello".to_owned()));
                } else {
                    window.type_text("hello");
                }
                let handled = window.sent;
                window.wait(300);
                between(&mut window);
                if early {
                    window.type_text(" wor");
                }
                window.composer("", Some(handled));
                window.draws_nothing();
                if !early {
                    window.composer("", Some(window.sent));
                    window.wait(1100);
                    window.type_text(" wor");
                }
                window.draws_nothing();
                window.composer("", Some(window.sent));
                window.draws_nothing();
                window.composer("hello", Some(window.sent));
                window.draws_nothing();
                if index == 1 {
                    window.composer("", Some(window.sent));
                    window.draws_nothing();
                    window.composer(" wor", Some(window.sent));
                    window.draws_nothing();
                    // `hello` and ` wor` never stood together, so only an echo helps.
                    window.press('d');
                    window.composer(" word", Some(window.sent));
                } else {
                    window.composer("hello wor", Some(window.sent));
                }
                window.draws_nothing();
                window.submit();
                window.predicts_the_next_message();
            }
        }
    }
}

/// The previous message is still on the screen while the program is busy.
#[test]
fn an_older_message_on_the_screen_proves_nothing() {
    let mut window = Window::in_composer();
    window.compose("abc");
    window.key(BareKey::Enter);
    window.type_text("hello");
    window.composer("abc", Some(window.sent));
    window.composer("", Some(window.sent));
    window.type_text(" wor");
    window.draws_nothing();

    // The same after the other pane proved itself, which forgets the old text.
    let mut window = Window::in_composer();
    window.compose("abc");
    window.key(BareKey::Enter);
    window.type_text("hello");
    window.send(motion());
    window.pane = Some(2);
    window.line("$ ", Some(window.sent));
    window.type_text("ls");
    window.line("$ l", Some(window.sent));
    window.line("$ ls", Some(window.sent));
    window.send(motion());
    window.pane = Some(1);
    window.composer("abc", Some(window.sent));
    window.press('c');
    window.composer("abc", Some(window.sent - 1));
    window.composer("", Some(window.sent - 1));
    window.draws_nothing();
    window.wait(1100);
    window.press('d');
    window.draws_nothing();
}

/// Ways to give another pane the focus.
const CHANGES: [fn(&mut Window); 3] = [
    |window| window.send(click()),
    |window| window.key_with(BareKey::Char('l'), &[KeyModifier::Alt]),
    |window| window.send(motion()),
];

impl Window {
    /// Focus `pane`, which shows `text` in a composer or at a shell prompt, and let motion settle.
    fn focus(&mut self, change: fn(&mut Self), pane: u64, composer: bool, text: &str) {
        change(self);
        self.pane = Some(pane);
        self.shows(composer, text);
        self.wait(1100);
    }

    /// Everything sent was handled.
    fn shows(&mut self, composer: bool, text: &str) {
        if composer {
            self.composer(text, Some(self.sent));
        } else {
            self.line(&format!("$ {text}"), Some(self.sent));
        }
    }
}

#[test]
fn each_pane_proves_itself() {
    for change in CHANGES {
        for (composer, types) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut window = Window::in_composer();
            window.type_text("hello");
            window.composer("", Some(5));
            window.focus(change, 2, composer, "");
            if types {
                window.type_text("is");
                window.draws_nothing();
                window.sent -= 1;
                window.shows(composer, "i");
                window.sent += 1;
                window.draws(0, "s");
                window.shows(composer, "is");
                window.key(BareKey::Enter);
                window.shows(composer, "");
            }
            window.focus(change, 1, true, "");
            window.type_text(" wor");
            window.draws_nothing();
            for text in ["", "hello", "hello wor"] {
                window.composer(text, Some(window.sent));
                window.draws_nothing();
            }
            // An echo in this pane, and then its next message.
            window.press('d');
            window.composer("hello word", Some(window.sent));
            window.submit();
            window.predicts_the_next_message();
        }
    }
}

#[test]
fn only_motion_leaves_the_other_pane_its_proof() {
    for (index, change) in CHANGES.into_iter().enumerate() {
        let mut window = Window::in_composer();
        window.type_text("hello");
        window.composer("", Some(5));
        window.focus(change, 2, true, "");
        window.compose("ok");
        window.submit();
        window.focus(change, 1, true, "");
        window.press('a');
        window.draws_nothing();
        window.composer("a", Some(window.sent));
        window.focus(change, 2, true, "");
        window.press('b');
        if index == 2 {
            window.draws(0, "b");
        } else {
            window.draws_nothing();
        }
    }
}

#[test]
fn a_pane_without_a_number_counts_as_proved_only_before_anything_was_missed() {
    let mut window = Window::in_composer();
    window.pane = None;
    window.composer("", Some(0));
    window.predicts_the_next_message();
    window.composer("x", Some(1));
    window.submit();
    window.predicts_the_next_message();
    window.composer("", Some(window.sent));
    window.compose("ok");
    window.submit();
    window.press('a');
    window.draws_nothing();
}

#[test]
fn text_kept_after_a_break_is_not_drawn_in_another_composer() {
    let mut window = Window::in_composer();
    window.press('h');
    window.send(click());
    window.draws(0, "h");
    window.pane = Some(2);
    window.composer("", Some(0));
    window.draws_nothing();
}

/// The last letters of a message are seen before or with the count, so nothing was missed.
#[test]
fn text_shown_after_its_enter_does_not_block() {
    // The count comes with the emptied composer, or with a second frame that shows the text.
    for counted_late in [false, true] {
        let mut window = Window::in_composer();
        window.compose("hel");
        window.type_text("lo");
        window.key(BareKey::Enter);
        window.composer("hello", Some(if counted_late { 3 } else { window.sent }));
        if counted_late {
            window.composer("hello", Some(window.sent));
        }
        window.predicts_the_next_message();
    }
    // The last row of a wrapped message.
    let mut window = Window::in_composer();
    window.compose("first");
    window.type_text(" second");
    window.key(BareKey::Enter);
    let rule = "─".repeat(40);
    window.screen(&[&rule, "❯ first", "  second"], (2, 8), Some(window.sent));
    window.predicts_the_next_message();
}

// Input that can send later letters elsewhere.

#[test]
fn letters_after_a_key_that_can_redirect_them_wait_for_an_echo() {
    let redirect: [fn(&mut Window); 3] = [
        |window| window.key_with(BareKey::Char('n'), &[KeyModifier::Ctrl]),
        // On another pane or on a bar, with the cursor still in the composer.
        |window| window.send(click()),
        |window| window.key(BareKey::Esc),
    ];
    for redirect in redirect {
        for end in [BareKey::Esc, BareKey::Enter] {
            let mut window = Window::in_composer();
            redirect(&mut window);
            window.composer("", Some(window.sent));
            for typed in ['h', 'j', 'h'] {
                window.press(typed);
                window.draws_nothing();
            }
            window.composer("", Some(window.sent));
            window.draws_nothing();
            window.wait(1100);
            window.press('h');
            window.draws_nothing();
            window.key(end);
            window.composer("", Some(window.sent));
            window.type_text("ok");
            window.draws_nothing();
            window.composer("o", Some(window.sent - 1));
            window.draws(0, "k");
            window.composer("ok", Some(window.sent));
            window.submit();
            window.predicts_the_next_message();
        }
    }
}

#[test]
fn only_listed_input_leaves_the_proofs_alone() {
    let key = |bare_key, modifiers: &[KeyModifier]| ClientToServerMsg::Key {
        key: KeyWithModifier::new_with_modifiers(bare_key, modifiers.iter().copied().collect()),
        raw_bytes: Vec::new(),
        is_kitty_keyboard_protocol: false,
    };
    let at = Position::new(1, 1);
    let drag = MouseEvent {
        left: true,
        ..MouseEvent::new_buttonless_motion(at)
    };
    let wheel = MouseEvent {
        wheel_up: true,
        ..MouseEvent::new_buttonless_motion(at)
    };
    let press = MouseEvent::new_left_press_event(at);
    let release = MouseEvent::new_left_release_event(at);
    let mouse_action = |event| action(Action::MouseEvent { event });
    let plain = MouseEvent::new_buttonless_motion(at);
    let blocking = [
        key(BareKey::Char('x'), &[KeyModifier::Alt]),
        key(BareKey::Char('x'), &[KeyModifier::Ctrl]),
        key(BareKey::Char('x'), &[KeyModifier::Super]),
        key(BareKey::Enter, &[KeyModifier::Alt]),
        key(BareKey::Backspace, &[KeyModifier::Ctrl]),
        key(BareKey::Tab, &[]),
        key(BareKey::Left, &[]),
        key(BareKey::Esc, &[]),
        key(BareKey::F(1), &[]),
        key(BareKey::Char('日'), &[]),
        pointer(press),
        pointer(release),
        pointer(drag),
        pointer(wheel),
        mouse_action(press),
        mouse_action(drag),
        mouse_action(wheel),
        action(Action::ToggleFocusFullscreen),
    ];
    let allowed = [
        key(BareKey::Char('x'), &[]),
        key(BareKey::Char('X'), &[KeyModifier::Shift]),
        key(BareKey::Char('!'), &[]),
        key(BareKey::Backspace, &[]),
        key(BareKey::Enter, &[]),
        key(BareKey::Enter, &[KeyModifier::Shift]),
        pointer(plain),
        mouse_action(plain),
    ];
    let proofs = |message: &ClientToServerMsg, before: Option<BTreeSet<u64>>| {
        let mut window = Window::in_composer();
        window.predictor.proved_panes = before;
        window.send(message.clone());
        window.predictor.proved_panes
    };
    let proved = Some(BTreeSet::from([1]));
    for message in blocking {
        for before in [None, proved.clone()] {
            let after = proofs(&message, before);
            assert_eq!(after, Some(BTreeSet::new()), "{message:?}");
        }
    }
    for message in allowed {
        for before in [None, proved.clone()] {
            assert_eq!(proofs(&message, before.clone()), before, "{message:?}");
        }
    }
    // Messages that are no input.
    let resize = ClientToServerMsg::RequestRepaint;
    assert_eq!(proofs(&resize, None), None);
}

#[test]
fn a_message_after_a_click_into_the_composer_lifts_the_block() {
    let mut window = Window::in_composer();
    window.send(click());
    window.compose("ok");
    window.submit();
    window.predicts_the_next_message();

    // All within one round trip. Only the late frame shows the message.
    let mut window = Window::in_composer();
    window.send(click());
    window.type_text("ok");
    window.key(BareKey::Enter);
    window.draws_nothing();
    window.composer("ok", Some(0));
    window.predicts_the_next_message();
}

#[test]
fn text_from_before_a_redirecting_key_lifts_nothing() {
    // The letter after the key equals the last one of the text, or not.
    for typed in ['h', 'k'] {
        let mut window = Window::in_composer();
        window.type_text("ok");
        window.key(BareKey::Enter);
        window.key_with(BareKey::Char('n'), &[KeyModifier::Ctrl]);
        window.composer("ok", Some(0));
        window.composer("", Some(0));
        window.composer("", Some(window.sent));
        window.press(typed);
        window.draws_nothing();
        window.composer("", Some(window.sent));
        window.press(typed);
        window.draws_nothing();

        let mut window = Window::in_composer();
        window.type_text("ok");
        window.key(BareKey::Enter);
        window.key_with(BareKey::Char('n'), &[KeyModifier::Ctrl]);
        window.press(typed);
        window.composer("ok", Some(0));
        window.composer("", Some(window.sent));
        window.press(typed);
        window.draws_nothing();
    }
}

/// The letter was taken by a mode, but an older frame seems to show it.
#[test]
fn older_text_that_ends_with_a_taken_letter_lifts_nothing() {
    let mut window = Window::in_composer();
    window.compose("ok");
    window.key(BareKey::Enter);
    window.key_with(BareKey::Char('n'), &[KeyModifier::Ctrl]);
    window.press('k');
    window.composer("ok", Some(window.sent));
    window.composer("", Some(window.sent));
    window.press('h');
    window.draws_nothing();
}

/// The palette is a popup, which has no number, and Enter can leave another mode behind.
#[test]
fn letters_echoed_in_a_popup_prove_no_pane() {
    let mut window = Window::in_composer();
    window.key_with(BareKey::Char('p'), &[KeyModifier::Ctrl]);
    window.pane = None;
    window.line("> ", Some(window.sent));
    window.type_text("re");
    window.line("> r", Some(window.sent - 1));
    window.draws(0, "e");
    window.line("> re", Some(window.sent));
    window.key(BareKey::Enter);
    window.pane = Some(1);
    window.composer("", Some(window.sent));
    window.press('h');
    window.draws_nothing();
}

// Letters typed before the composer appeared.

#[test]
fn the_answer_to_a_dialog_is_not_drawn_in_the_composer() {
    for hidden in [false, true] {
        let mut window = Window::in_composer();
        if hidden {
            window.hidden(&["1. Yes", "2. No"], Some(0));
        } else {
            window.screen(&["1. Yes", "2. No"], (0, 0), Some(0));
        }
        window.press('1');
        window.draws_nothing();
        window.composer("", Some(0));
        window.draws_nothing();
        window.type_text("ok");
        window.draws_nothing();
        window.composer("", Some(1));
        window.draws_nothing();
        window.composer("o", Some(2));
        window.draws(0, "k");
        window.composer("ok", Some(3));
        window.submit();
        window.predicts_the_next_message();
    }
}

#[test]
fn text_typed_ahead_waits_for_its_echo() {
    let mut window = Window::in_composer();
    window.compose("ok");
    window.key(BareKey::Enter);
    window.type_text("ab");
    window.composer("", Some(3));
    window.draws_nothing();
    window.press('c');
    window.draws_nothing();
    window.composer("a", Some(4));
    window.draws(0, "bc");
}

#[test]
fn a_letter_for_a_pane_that_closed_is_not_drawn_in_the_next() {
    let mut window = Window::in_composer();
    window.press('h');
    window.pane = Some(2);
    window.composer("", Some(0));
    window.draws_nothing();
    window.press('i');
    window.draws_nothing();
    window.composer("", Some(1));
    window.press('j');
    window.draws_nothing();
    window.composer("i", Some(2));
    window.draws(0, "j");
}

#[test]
fn a_letter_typed_to_a_dialog_does_not_join_the_text_in_the_composer() {
    // Its cursor is hidden.
    let mut window = Window::in_composer();
    window.press('h');
    window.hidden(&["1. Yes"], Some(0));
    window.press('1');
    window.composer("", Some(0));
    window.draws_nothing();
    // The text in the composer was shown and deleted.
    for hidden in [false, true] {
        let mut window = Window::in_composer();
        window.compose("h");
        window.erase(1);
        if hidden {
            window.hidden(&["1. Yes"], Some(1));
        } else {
            window.screen(&["1. Yes"], (0, 0), Some(1));
        }
        window.press('1');
        window.composer("", Some(2));
        window.draws_nothing();
    }
    // A frame without a cursor and no letter typed during it change nothing.
    let mut window = Window::in_composer();
    window.press('h');
    window.hidden(&["1. Yes"], Some(0));
    window.composer("", Some(0));
    window.press('i');
    window.draws(0, "hi");
}
