//! Random typing against a small simulated program.

use hegel::{generators, Phase};

use super::*;
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::terminal::TerminalState;
use crate::testing::painter::Painter;
use yinz_types::mouse::MouseEvent;
use yinz_types::position::Position;
use yinz_types::structured_render::PaneMouse;

const ROWS: usize = 12;

/// Everything but shrinking. That replays tens of thousands of sessions, which can outlast the
/// time a test has, and then no failure is reported at all. The log of the first session that fails
/// is short enough to read. To look for a shorter one, add `Phase::Shrink` and run the test alone.
const PHASES: [Phase; 3] = [Phase::Explicit, Phase::Reuse, Phase::Generate];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Continue at the left edge, with the cursor already on the next row.
    Hard,
    /// The terminal's own echo: the cursor hides while the last column is full.
    Terminal,
    /// Move whole words to the next row, behind an indent, and swallow the space before them.
    Words { indent: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Echo {
    Plain,
    Silent,
    Masked,
}

struct Shown {
    lines: Vec<Vec<char>>,
    /// `None` while the cursor is hidden.
    cursor: Option<(usize, usize)>,
}

fn lay_out(prompt: &str, text: &[char], cols: usize, layout: Layout) -> Shown {
    let mut lines: Vec<Vec<char>> = vec![prompt.chars().collect()];
    match layout {
        Layout::Hard | Layout::Terminal => {
            for typed in text {
                if lines[lines.len() - 1].len() == cols {
                    lines.push(Vec::new());
                }
                lines.last_mut().expect("a line").push(*typed);
            }
        },
        Layout::Words { indent } => {
            for piece in text.split_inclusive(|typed| *typed == ' ') {
                let word = piece.iter().take_while(|typed| **typed != ' ').count();
                let used = lines[lines.len() - 1].len();
                if used + word > cols && word > 0 && used > indent {
                    lines.push(vec![' '; indent]);
                }
                for typed in piece {
                    if lines[lines.len() - 1].len() == cols {
                        if *typed == ' ' {
                            continue;
                        }
                        lines.push(vec![' '; indent]);
                    }
                    lines.last_mut().expect("a line").push(*typed);
                }
            }
        },
    }
    let (row, column) = (lines.len() - 1, lines[lines.len() - 1].len());
    let cursor = match layout {
        _ if column < cols => Some((row, column)),
        Layout::Hard => {
            lines.push(Vec::new());
            Some((row + 1, 0))
        },
        Layout::Terminal => None,
        // An editor keeps a block cursor on the last cell or moves it to the next row.
        Layout::Words { indent } => {
            lines.push(vec![' '; indent]);
            Some((row + 1, indent))
        },
    };
    Shown { lines, cursor }
}

/// A program behind a link. Input travels to the server, then to the program.
struct Session {
    predictor: Predictor,
    state: TerminalState,
    now: Instant,
    cols: usize,
    layout: Layout,
    echo: Echo,
    prompt: String,
    /// Blank rows above the input line.
    top: usize,
    /// The typed text after each message.
    texts: Vec<Vec<char>>,
    handled: usize,
    echoed: usize,
    /// `echoed` at the last frame with a cursor.
    shown: usize,
    /// What happened, printed when a test fails.
    log: Vec<String>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{:?} {:?}\n{}", self.layout, self.echo, self.log.join("\n"));
        }
    }
}

impl Session {
    fn new(cols: usize, layout: Layout, echo: Echo, prompt: &str) -> Self {
        let mut session = Self {
            predictor: Predictor::default(),
            state: TerminalState::new(ROWS, cols),
            now: Instant::now(),
            cols,
            layout,
            echo,
            prompt: prompt.to_owned(),
            top: 0,
            texts: vec![Vec::new()],
            handled: 0,
            echoed: 0,
            shown: 0,
            log: Vec::new(),
        };
        session.frame();
        session
    }

    fn typed(&self) -> &[char] {
        &self.texts[self.texts.len() - 1]
    }

    fn key(&mut self, bare_key: BareKey) {
        self.predictor.sent(
            &ClientToServerMsg::Key {
                key: KeyWithModifier::new(bare_key),
                raw_bytes: Vec::new(),
                is_kitty_keyboard_protocol: false,
            },
            self.now,
        );
        self.log.push(format!("key {bare_key:?}"));
        let mut text = self.typed().to_vec();
        match bare_key {
            BareKey::Char(typed) => text.push(typed),
            BareKey::Backspace => {
                text.pop();
            },
            _ => {},
        }
        self.texts.push(text);
    }

    /// End the run without changing the text: by a key that hides what is drawn, or by an Enter or
    /// a pointer motion, which keep it. The motion takes no message number.
    fn end_run(&mut self, tc: &hegel::TestCase) {
        match tc.draw(generators::sampled_from(vec![
            Some(BareKey::End),
            Some(BareKey::Enter),
            None,
        ])) {
            Some(key) => self.key(key),
            None => {
                let event = MouseEvent::new_buttonless_motion(Position::new(1, 1));
                self.predictor.sent(
                    &ClientToServerMsg::PaneMouse(PaneMouse {
                        epoch: 0,
                        revision: 0,
                        token: 0,
                        dx: 0,
                        dy: 0,
                        event,
                    }),
                    self.now,
                );
                self.log.push("motion".to_owned());
            },
        }
    }

    fn sent(&self) -> usize {
        self.texts.len() - 1
    }

    fn visible_text(&self) -> Vec<char> {
        let text = &self.texts[self.echoed];
        match self.echo {
            Echo::Plain => text.clone(),
            Echo::Silent => Vec::new(),
            Echo::Masked => vec!['*'; text.len()],
        }
    }

    /// Show the program's current state in a frame. Returns whether its cursor is visible.
    fn frame(&mut self) -> bool {
        let shown = lay_out(&self.prompt, &self.visible_text(), self.cols, self.layout);
        self.show(&shown, self.top)
    }

    /// Show a frame that caught the program after it moved the cursor back to print the typed
    /// text on the cursor's row again.
    fn partly_redrawn_frame(&mut self) {
        let mut shown = lay_out(&self.prompt, &self.visible_text(), self.cols, self.layout);
        let Some((row, _)) = shown.cursor else {
            return;
        };
        let start = match self.layout {
            _ if row == 0 => self.prompt.len(),
            Layout::Words { indent } => indent,
            Layout::Hard | Layout::Terminal => 0,
        };
        shown.lines[row].truncate(start);
        shown.cursor = Some((row, start));
        self.show(&shown, self.top);
    }

    fn show(&mut self, shown: &Shown, top: usize) -> bool {
        Painter::apply(&mut self.state, |painter| {
            painter.full_repaint();
            for (row, line) in shown.lines.iter().enumerate() {
                if !line.is_empty() {
                    painter.text(top + row, 0, &line.iter().collect::<String>());
                }
            }
            match shown.cursor {
                Some((row, column)) => painter.cursor(top + row, column, CursorShape::Block),
                None => painter.hidden_cursor(0, 0),
            }
        });
        self.predictor.frame(
            self.state.screen(),
            &PaneRow {
                columns: 0..self.cols,
                row_above: false,
                pane: None,
            },
            Some(self.handled as u64),
            self.now,
        );
        let lines: Vec<String> = shown
            .lines
            .iter()
            .map(|line| line.iter().collect())
            .collect();
        self.log.push(format!(
            "frame {lines:?} from row {top}, cursor {:?}, handled {}, then {:?}",
            shown.cursor,
            self.handled,
            self.predictor.prediction().map(|it| (it.cover, it.text)),
        ));
        if shown.cursor.is_some() {
            self.shown = self.echoed;
        }
        shown.cursor.is_some()
    }

    /// Let time pass and some input arrive. The count and the echo advance on their own, so
    /// either can come first, and steps without a frame stand for coalesced and lost ones.
    fn advance(&mut self, tc: &hegel::TestCase) {
        self.now += Duration::from_millis(100);
        self.handled = tc.draw(
            generators::integers::<usize>()
                .min_value(self.handled)
                .max_value(self.sent()),
        );
        self.echoed = tc.draw(
            generators::integers::<usize>()
                .min_value(self.echoed)
                .max_value(self.sent()),
        );
    }

    fn finish(&mut self) {
        self.now += Duration::from_millis(100);
        self.handled = self.sent();
        self.echoed = self.sent();
    }
}

fn draw_key(tc: &hegel::TestCase, alphabet: &str) -> BareKey {
    // One key in eight is a Backspace.
    if tc.draw(generators::integers::<u8>().max_value(7)) == 7 {
        BareKey::Backspace
    } else {
        BareKey::Char(tc.draw(generators::sampled_from(
            alphabet.chars().collect::<Vec<_>>(),
        )))
    }
}

fn draw_layout(tc: &hegel::TestCase) -> Layout {
    tc.draw(generators::sampled_from(vec![
        Layout::Hard,
        Layout::Terminal,
        Layout::Words { indent: 0 },
        Layout::Words { indent: 2 },
    ]))
}

fn draw_steps(tc: &hegel::TestCase, max: usize) -> usize {
    tc.draw(generators::integers::<usize>().min_value(1).max_value(max))
}

#[hegel::test(test_cases = 500, phases = PHASES)]
fn silent_and_masked_prompts_never_yield_a_prediction(tc: hegel::TestCase) {
    let echo = tc.draw(generators::sampled_from(vec![Echo::Silent, Echo::Masked]));
    let layout = draw_layout(&tc);
    let mut session = Session::new(16, layout, echo, "pass: ");
    for _ in 0..draw_steps(&tc, 40) {
        let key = draw_key(&tc, "ab* ");
        session.key(key);
        assert_eq!(session.predictor.prediction(), None);
        session.advance(&tc);
        if tc.draw(generators::booleans()) {
            session.top = tc.draw(generators::integers::<usize>().max_value(2));
            session.frame();
            assert_eq!(session.predictor.prediction(), None);
        }
    }
}

/// Once a frame shows the result of everything typed, nothing is left, whether or not the
/// server's count has caught up. Either breaks fall between any two keys, or frames show a line
/// whose text is about to be printed again. Not both, because together they can rarely make
/// repeated letters look like new ones.
#[hegel::test(test_cases = 500, phases = PHASES)]
fn nothing_is_left_once_everything_is_shown(tc: hegel::TestCase) {
    let layout = draw_layout(&tc);
    let mut session = Session::new(12, layout, Echo::Plain, "$ ");
    let redraws = tc.draw(generators::booleans());
    for _ in 0..draw_steps(&tc, 40) {
        // One key in eight ends the run without changing the text.
        if !redraws && tc.draw(generators::integers::<u8>().max_value(7)) == 7 {
            session.end_run(&tc);
        } else {
            let key = draw_key(&tc, "abcde ");
            session.key(key);
        }
        session.advance(&tc);
        // One step in eight shows a partly redrawn line.
        if redraws && tc.draw(generators::integers::<u8>().max_value(7)) == 7 {
            session.partly_redrawn_frame();
        }
        if tc.draw(generators::booleans()) {
            session.top = tc.draw(generators::integers::<usize>().max_value(2));
            session.frame();
            if session.texts[session.echoed] == session.typed() {
                assert_eq!(session.predictor.prediction(), None);
            }
        }
    }
    session.finish();
    session.frame();
    assert_eq!(session.predictor.prediction(), None);
}

/// The words are distinct, because repeated ones can rarely be confused around a wrap.
#[hegel::test(test_cases = 500, phases = PHASES)]
fn drawn_text_is_what_was_typed_next(tc: hegel::TestCase) {
    let layout = draw_layout(&tc);
    let mut session = Session::new(14, layout, Echo::Plain, "$ ");
    let mut words = vec![
        "the", "quick", "brown", "fox", "jumps", "over", "lazy", "dogs", "while", "cats", "sleep",
    ];
    let mut shown = Vec::new();
    for _ in 0..draw_steps(&tc, 7) {
        let word =
            words.remove(tc.draw(generators::integers::<usize>().max_value(words.len() - 1)));
        for typed in word.chars().chain([' ']) {
            session.key(BareKey::Char(typed));
            check_drawn(&session, &shown);
            session.advance(&tc);
            if tc.draw(generators::booleans()) && session.frame() {
                shown = session.visible_text();
            }
            check_drawn(&session, &shown);
        }
    }
}

/// Two letters on a row without a prompt or an indent, so text from before a break often looks
/// like the text after it. The server's count is never behind the echo. Every run begins right
/// behind other letters, because Backspace removes none of the first ones.
#[hegel::test(test_cases = 2000, phases = PHASES)]
fn repeated_letters_joined_at_the_left_edge_are_never_drawn_too_early(tc: hegel::TestCase) {
    let mut session = Session::new(40, Layout::Hard, Echo::Plain, "");
    let first = draw_steps(&tc, 3);
    for _ in 0..first {
        session.key(BareKey::Char(
            tc.draw(generators::sampled_from(vec!['a', 'b'])),
        ));
        session.finish();
        session.frame();
    }
    session.key(BareKey::End);
    let mut shown = session.visible_text();
    for _ in 0..draw_steps(&tc, 30) {
        // One key in eight ends the run without changing the text.
        if tc.draw(generators::integers::<u8>().max_value(7)) == 7 {
            session.end_run(&tc);
        } else {
            let key = draw_key(&tc, "ab");
            if key != BareKey::Backspace || session.typed().len() > first {
                session.key(key);
            }
        }
        check_drawn(&session, &shown);
        session.advance(&tc);
        session.handled = session.handled.max(session.echoed);
        if tc.draw(generators::booleans()) && session.frame() {
            shown = session.visible_text();
        }
        check_drawn(&session, &shown);
    }
}

/// A word is deleted, with up to four Backspaces too many, and another one is typed. Few letters and
/// short rows make the two look alike and wrap. Nothing is covered once the program shows a later
/// text, and old letters are covered in every frame that no later text looks like.
#[hegel::test(test_cases = 1000, phases = PHASES)]
fn a_replaced_word_is_covered_only_in_frames_from_before_its_deletion(tc: hegel::TestCase) {
    let layout = draw_layout(&tc);
    let prompt = tc.draw(generators::sampled_from(vec!["", "$ ", "ab"]));
    let mut session = Session::new(12, layout, Echo::Plain, prompt);
    let letter = |tc: &hegel::TestCase| {
        BareKey::Char(tc.draw(generators::sampled_from(vec!['a', 'b', 'c'])))
    };
    let length = draw_steps(&tc, 5);
    for _ in 0..length {
        session.key(letter(&tc));
        session.finish();
        session.frame();
    }
    let extra = tc.draw(generators::integers::<usize>().max_value(4));
    for _ in 0..length + extra {
        session.key(BareKey::Backspace);
    }
    let deleted = session.sent() - extra;
    let covered = session.predictor.prediction().is_some();
    for _ in 0..draw_steps(&tc, 14) {
        session.key(if tc.draw(generators::integers::<u8>().max_value(7)) == 7 {
            BareKey::Backspace
        } else {
            letter(&tc)
        });
    }
    let mut ambiguous = false;
    for _ in 0..12 {
        session.advance(&tc);
        // A key that was handled long ago without an echo counts as ignored, which ends the cover.
        session.handled = session.handled.min(session.echoed);
        if !session.frame() {
            return;
        }
        let covers = session.predictor.run_prediction().is_none()
            && session.predictor.prediction().is_some();
        if session.echoed >= deleted {
            assert!(!covers, "covered text that was typed later");
            return;
        }
        let old = &session.texts[session.echoed];
        ambiguous |= session.texts[deleted..].contains(old);
        // Behind letters, or at the edge, later text can start left of the word or wrap.
        let longest = session.texts[deleted..].iter().map(Vec::len).max();
        if covered && !ambiguous && prompt == "$ " && longest < Some(5) {
            assert!(covers, "showed deleted text again");
        }
    }
}

#[track_caller]
fn check_drawn(session: &Session, shown: &[char]) {
    let Some(prediction) = session.predictor.prediction() else {
        return;
    };
    let typed = session.typed();
    let predictor = &session.predictor;
    let covers_deleted = predictor.run_prediction().is_none()
        && predictor
            .kept
            .as_ref()
            .is_some_and(|kept| kept.run.is_deleted());
    if covers_deleted {
        // It waits for the program to delete the cells, also if some letters were typed again.
        let texts = &session.texts[session.shown..];
        let left = texts.iter().map(|text| common_prefix(shown, text)).min();
        let deleted = shown.len() - left.expect("a text");
        assert_eq!(prediction.text, "");
        assert!(
            prediction.cover <= deleted,
            "covered {} cells where {deleted} were deleted",
            prediction.cover
        );
        return;
    }
    let kept = common_prefix(shown, typed);
    let rest: String = typed[kept..].iter().collect();
    assert_eq!(prediction.cover, shown.len() - kept);
    assert!(
        rest.starts_with(&prediction.text),
        "drew {:?} where {rest:?} was typed",
        prediction.text
    );
}

/// Hiding is always safe, so the other tests would pass if nothing were ever drawn.
#[test]
fn most_text_is_drawn_at_once_on_a_slow_link() {
    let text = "please move the parser into its own module and keep the old name as an alias, \
                then run the tests for both crates and tell me which of them still fail ";
    for layout in [
        Layout::Hard,
        Layout::Terminal,
        Layout::Words { indent: 0 },
        Layout::Words { indent: 2 },
    ] {
        let mut session = Session::new(40, layout, Echo::Plain, "> ");
        let mut drawn = 0;
        for typed in text.chars() {
            session.key(BareKey::Char(typed));
            let last = session.predictor.prediction();
            drawn += usize::from(last.is_some_and(|it| it.text.ends_with(typed)));
            // Ten characters a second, and three on their way.
            session.now += Duration::from_millis(100);
            session.echoed = session.sent().saturating_sub(3);
            session.handled = session.echoed;
            session.frame();
        }
        let share = 100 * drawn / text.len();
        assert!(share >= 80, "{share}% with {layout:?}");
    }
}

/// A password typed before its prompt appears, while the command's echo is still on its way
/// and its count may have arrived. The terminal does not echo the password: letters that it
/// does echo before a program turns echo off prove the run, as the module says. Both lines can
/// contain corrected typos. No letter is typed twice within a line, because repeated ones can
/// rarely be confused. What Enter leaves drawn is the rest of the command.
#[hegel::test(test_cases = 500, phases = PHASES)]
fn a_password_typed_ahead_is_never_drawn(tc: hegel::TestCase) {
    let mut session = Session::new(40, Layout::Hard, Echo::Plain, "$ ");
    let command = draw_line(&tc);
    let password = draw_line(&tc);
    for key in &command {
        session.key(*key);
        session.advance(&tc);
        if tc.draw(generators::booleans()) {
            session.frame();
        }
    }
    // The screen column where drawn text starts, and the text.
    let drawn = |session: &Session| {
        let prediction = session.predictor.prediction()?;
        Some((prediction.column - prediction.cover, prediction.text))
    };
    let at_enter = drawn(&session);
    session.key(BareKey::Enter);
    assert_eq!(drawn(&session), at_enter);
    let check = |session: &Session| {
        let Some((start, text)) = drawn(session) else {
            return;
        };
        let (first, whole) = at_enter.as_ref().expect("nothing was drawn at Enter");
        let whole: Vec<char> = whole.chars().collect();
        // Cells left of the text drawn at Enter were already covered or shown.
        let rest: String = start
            .checked_sub(*first)
            .and_then(|skipped| whole.get(skipped..))
            .unwrap_or_else(|| panic!("drew {text:?} at {start}, outside of {at_enter:?}"))
            .iter()
            .collect();
        assert_eq!(text, rest);
    };
    for key in &password {
        session.key(*key);
        check(&session);
        session.advance(&tc);
        if tc.draw(generators::booleans()) {
            let line = |text: &[char]| "$ ".chars().chain(text.iter().copied()).collect();
            let prompted = session.echoed > command.len();
            let shown = if !prompted {
                let line: Vec<char> = line(&session.texts[session.echoed]);
                Shown {
                    cursor: Some((0, line.len())),
                    lines: vec![line],
                }
            } else {
                let prompt: Vec<char> = "Password: ".chars().collect();
                Shown {
                    cursor: Some((1, prompt.len())),
                    lines: vec![line(&session.texts[command.len()]), prompt],
                }
            };
            session.show(&shown, 0);
            check(&session);
            if prompted {
                assert_eq!(session.predictor.prediction(), None);
            }
        }
    }
}

/// Keys with no letter among them twice, and one Backspace in four.
fn draw_line(tc: &hegel::TestCase) -> Vec<BareKey> {
    let mut letters: Vec<char> = "abcdefgh ".chars().collect();
    (0..draw_steps(tc, 8))
        .map(|_| {
            if tc.draw(generators::integers::<u8>().max_value(3)) == 3 {
                BareKey::Backspace
            } else {
                let last = letters.len() - 1;
                let at = tc.draw(generators::integers::<usize>().max_value(last));
                BareKey::Char(letters.remove(at))
            }
        })
        .collect()
}
