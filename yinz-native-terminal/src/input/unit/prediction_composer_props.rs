//! Random typing against two simulated panes with composers and shells, behind a simulated server
//! that has modes, a palette and a focus of its own.
//!
//! Input reaches the server, which routes it to a pane, and later the pane's program, which can
//! stall for any time. The count follows the server and says nothing about the program. No letter
//! is typed twice in a run, because repeated ones can rarely be confused.

use hegel::generators;

use super::*;
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::terminal::TerminalState;
use crate::testing::painter::Painter;
use yinz_types::mouse::MouseEvent;
use yinz_types::position::Position;
use yinz_types::structured_render::{PaneMouse, ATTR_DIM};

const PLACEHOLDER: &str = "Try \"fix it\"";
/// The palette is shown like a pane, but has no number.
const PALETTE: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Type(char),
    Backspace,
    Enter,
    Escape,
    /// The server takes the letters after it.
    Mode,
    /// The palette opens. If the flag is set, Enter in it leaves the server in the mode above.
    Palette(bool),
    /// Another pane gets the focus.
    Click,
    FocusKey,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    TakesLetters,
    Palette(bool),
}

#[derive(Debug, Clone, Default)]
struct Program {
    /// It has a composer. Otherwise it is a shell.
    composer: bool,
    /// `!` started the composer's shell mode, which has another prompt.
    shell_mode: bool,
    /// Vim's normal mode. It looks like the insert mode.
    normal_mode: bool,
    /// A question beside the empty composer takes a first digit and leaves the composer as it is.
    question: bool,
    /// A dialog takes the next letter. The flag tells whether its cursor is hidden.
    dialog: Option<bool>,
    text: String,
    waiting: VecDeque<Input>,
    /// Every text it had. The last is `text`.
    history: Vec<String>,
}

impl Program {
    fn new(composer: bool) -> Self {
        Self {
            composer,
            history: vec![String::new()],
            ..Default::default()
        }
    }

    /// Handle one key. Returns a letter that it did not take as text because of a mode.
    fn step(&mut self) -> Option<char> {
        let input = self.waiting.pop_front()?;
        let mut ignored = None;
        match input {
            Input::Type(_) if self.dialog.take().is_some() => {},
            _ if self.dialog.is_some() => {},
            Input::Escape => self.normal_mode ^= self.composer,
            Input::Type(typed) if self.normal_mode => ignored = Some(typed),
            _ if self.normal_mode => {},
            Input::Type('!') if self.at_start() => self.shell_mode = true,
            Input::Type('?') if self.at_start() => {},
            Input::Type(typed) if self.question && self.at_start() && typed.is_ascii_digit() => {
                ignored = Some(typed)
            },
            Input::Type(typed) => self.text.push(typed),
            Input::Backspace if self.text.is_empty() => self.shell_mode = false,
            Input::Backspace => {
                self.text.pop();
            },
            Input::Enter => {
                self.text.clear();
                self.shell_mode = false;
            },
            _ => {},
        }
        self.history.push(self.text.clone());
        ignored
    }

    fn at_start(&self) -> bool {
        self.composer && !self.shell_mode && self.text.is_empty()
    }

    fn is_empty_composer(&self) -> bool {
        self.at_start() && self.dialog.is_none()
    }
}

/// Everything behind the link.
#[derive(Debug, Clone)]
struct Server {
    /// The panes and the palette.
    programs: [Program; 3],
    focus: usize,
    mode: Mode,
    /// Input that has not arrived.
    link: VecDeque<Input>,
    /// How many counted messages arrived.
    arrived: u64,
    /// Letters that a mode, the palette, Vim's normal mode or a question took.
    taken: Vec<char>,
}

impl Server {
    /// The pane or the palette, whichever has the cursor.
    fn shown(&self) -> usize {
        match self.mode {
            Mode::Palette(_) => PALETTE,
            _ => self.focus,
        }
    }

    fn receive(&mut self) {
        let Some(input) = self.link.pop_front() else {
            return;
        };
        self.arrived += u64::from(!matches!(input, Input::Click | Input::Motion));
        let typed = match input {
            Input::Type(typed) => Some(typed),
            _ => None,
        };
        match (input, self.mode) {
            (Input::Click | Input::Motion, _) => self.focus = 1 - self.focus,
            (Input::FocusKey, Mode::Normal) => self.focus = 1 - self.focus,
            (Input::Mode, Mode::Normal) => self.mode = Mode::TakesLetters,
            (Input::Palette(then), Mode::Normal) => {
                self.mode = Mode::Palette(then);
                self.programs[PALETTE] = Program::new(false);
            },
            (_, Mode::Normal) => self.programs[self.focus].waiting.push_back(input),
            (Input::Enter | Input::Escape, Mode::TakesLetters) => self.mode = Mode::Normal,
            (Input::Enter, Mode::Palette(true)) => self.mode = Mode::TakesLetters,
            (Input::Enter | Input::Escape, Mode::Palette(_)) => self.mode = Mode::Normal,
            (_, Mode::TakesLetters) => self.taken.extend(typed),
            (_, Mode::Palette(_)) => {
                self.taken.extend(typed);
                self.programs[PALETTE].waiting.push_back(input);
                self.programs[PALETTE].step();
            },
        }
    }

    fn step(&mut self, pane: usize) {
        let ignored = self.programs[pane].step();
        self.taken.extend(ignored);
    }

    /// Everything arrives and every program catches up.
    fn finish(&mut self) {
        while !self.link.is_empty() {
            self.receive();
        }
        for pane in 0..2 {
            while !self.programs[pane].waiting.is_empty() {
                self.step(pane);
            }
        }
    }
}

/// What the last frame showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    pane: usize,
    empty_composer: bool,
    cursor: bool,
    dialog: bool,
    /// The length of the pane's history.
    history: usize,
    /// The count it carried.
    handled: u64,
}

struct World {
    server: Server,
    predictor: Predictor,
    state: TerminalState,
    now: Instant,
    /// The panes are beside each other. Otherwise they are at the same place, like tabs.
    beside: bool,
    width: usize,
    sent: u64,
    handled: u64,
    /// The oldest pointer message that no frame has answered.
    pointer: Option<Instant>,
    seen: Seen,
    /// Each letter typed, with what the screen showed.
    typed: Vec<(char, Seen)>,
    /// The number of each Enter, with the text it submitted and its pane.
    submitted: Vec<(u64, usize, String)>,
    letters: Vec<char>,
    log: Vec<String>,
}

impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("beside {}\n{}", self.beside, self.log.join("\n"));
        }
    }
}

impl World {
    fn new(tc: &hegel::TestCase) -> Self {
        let width = tc.draw(generators::sampled_from(vec![14, 40]));
        let mut composer = Program::new(true);
        composer.question = tc.draw(generators::booleans());
        let mut world = Self {
            server: Server {
                programs: [
                    composer,
                    Program::new(tc.draw(generators::booleans())),
                    Program::new(false),
                ],
                focus: 0,
                mode: Mode::Normal,
                link: VecDeque::new(),
                arrived: 0,
                taken: Vec::new(),
            },
            predictor: Predictor::default(),
            state: TerminalState::new(8, 2 * width),
            now: Instant::now(),
            beside: tc.draw(generators::booleans()),
            width,
            sent: 0,
            handled: 0,
            pointer: None,
            seen: Seen {
                pane: 0,
                empty_composer: true,
                cursor: true,
                dialog: false,
                history: 1,
                handled: 0,
            },
            typed: Vec::new(),
            submitted: Vec::new(),
            letters: ('a'..='z').chain('A'..='Z').rev().collect(),
            log: Vec::new(),
        };
        world.frame();
        world
    }

    fn send(&mut self, input: Input) {
        let key = |bare_key| KeyWithModifier::new(bare_key);
        let ctrl = |typed| KeyWithModifier::new(BareKey::Char(typed)).with_ctrl_modifier();
        let at = Position::new(1, 1);
        let key = match input {
            Input::Type(typed) => Ok(key(BareKey::Char(typed))),
            Input::Backspace => Ok(key(BareKey::Backspace)),
            Input::Enter => Ok(key(BareKey::Enter)),
            Input::Escape => Ok(key(BareKey::Esc)),
            Input::Mode => Ok(ctrl('n')),
            Input::Palette(_) => Ok(ctrl('p')),
            Input::FocusKey => Ok(ctrl('o')),
            Input::Click => Err(MouseEvent::new_left_press_event(at)),
            Input::Motion => Err(MouseEvent::new_buttonless_motion(at)),
        };
        let message = match key {
            Ok(key) => {
                self.sent += 1;
                ClientToServerMsg::Key {
                    key,
                    raw_bytes: Vec::new(),
                    is_kitty_keyboard_protocol: false,
                }
            },
            Err(event) => {
                self.pointer.get_or_insert(self.now);
                ClientToServerMsg::PaneMouse(PaneMouse {
                    epoch: 0,
                    revision: 0,
                    token: 0,
                    dx: 0,
                    dy: 0,
                    event,
                })
            },
        };
        match input {
            Input::Type(typed) => self.typed.push((typed, self.seen)),
            Input::Enter => {
                // What the pane shows when the Enter reaches it.
                let mut later = self.server.clone();
                later.finish();
                for (pane, program) in later.programs.into_iter().enumerate() {
                    self.submitted.push((self.sent, pane, program.text));
                }
            },
            _ => {},
        }
        self.server.link.push_back(input);
        self.predictor.sent(&message, self.now);
        let drawn = self.predictor.prediction().map(|it| (it.cover, it.text));
        self.log.push(format!("send {input:?}, then {drawn:?}"));
    }

    fn type_letter(&mut self) {
        if let Some(typed) = self.letters.pop() {
            self.send(Input::Type(typed));
        }
    }

    /// Where the shown pane starts.
    fn left(&self, pane: usize) -> usize {
        if self.beside && pane == 1 {
            self.width
        } else {
            0
        }
    }

    fn frame(&mut self) {
        let pane = self.server.shown();
        let (left, width) = (self.left(pane), self.width);
        let program = &self.server.programs[pane];
        let hidden = program.dialog == Some(true);
        let mut column = 0;
        Painter::apply(&mut self.state, |painter| {
            painter.full_repaint();
            let mut row = 1;
            if program.dialog.is_some() {
                painter.text(1, left, "1. Yes");
            } else {
                let prompt = match (program.composer, program.shell_mode, pane) {
                    (true, false, _) => "❯\u{a0}",
                    (true, true, _) => "!\u{a0}",
                    (false, _, PALETTE) => "> ",
                    (false, ..) => "$ ",
                };
                if program.composer {
                    painter.text(0, left, &"─".repeat(width));
                }
                // The panes break lines at the edge. Words are in the replayed captures.
                let mut line: Vec<char> = prompt.chars().collect();
                for typed in program.text.chars() {
                    if line.len() + 1 >= width {
                        painter.text(row, left, &line.iter().collect::<String>());
                        row += 1;
                        line = vec![' '; 2];
                    }
                    line.push(typed);
                }
                painter.text(row, left, &line.iter().collect::<String>());
                if program.at_start() {
                    painter.styled(1, left + 2, &PLACEHOLDER[..width.min(14) - 2], |cell| {
                        cell.attrs |= ATTR_DIM;
                    });
                }
                column = line.len();
            }
            if hidden {
                painter.hidden_cursor(0, 0);
            } else {
                painter.cursor(row, left + column, CursorShape::Block);
            }
        });
        let pane_row = PaneRow {
            columns: left..left + width,
            row_above: true,
            pane: (pane != PALETTE).then_some(pane as u64 + 1),
        };
        self.predictor
            .frame(self.state.screen(), &pane_row, Some(self.handled), self.now);
        self.seen = Seen {
            pane,
            empty_composer: program.is_empty_composer(),
            cursor: !hidden,
            dialog: program.dialog.is_some(),
            history: program.history.len(),
            handled: self.handled,
        };
        let waits = self
            .server
            .link
            .iter()
            .any(|input| matches!(input, Input::Click | Input::Motion));
        if !waits {
            self.pointer = None;
        }
        let drawn = self.predictor.prediction().map(|it| (it.cover, it.text));
        self.log.push(format!(
            "frame of {pane} {:?} dialog {:?}, handled {}, then {drawn:?}",
            program.text, program.dialog, self.handled
        ));
    }

    /// Let time pass and some input arrive. Every part advances on its own.
    fn advance(&mut self, tc: &hegel::TestCase) {
        let pick = |max: usize| tc.draw(generators::integers::<usize>().max_value(max));
        // One step in eight is a long silence.
        let silence = if pick(7) == 7 { 1100 } else { 100 };
        let step = Duration::from_millis(silence);
        // The plan's assumption: a frame answers pointer input within a second.
        if self
            .pointer
            .is_some_and(|sent| self.now + step - sent >= Duration::from_millis(900))
        {
            let last = |input: &Input| matches!(input, Input::Click | Input::Motion);
            while self.server.link.iter().any(last) {
                self.server.receive();
            }
            self.frame();
        }
        self.now += step;
        for _ in 0..pick(self.server.link.len()) {
            self.server.receive();
        }
        for pane in 0..2 {
            // A stall in every other step, and otherwise any number of steps.
            if pick(1) == 1 {
                for _ in 0..pick(self.server.programs[pane].waiting.len()) {
                    self.server.step(pane);
                }
            }
        }
        let behind = usize::try_from(self.server.arrived - self.handled).expect("a count");
        self.handled += pick(behind) as u64;
    }

    fn finish(&mut self) {
        self.now += Duration::from_millis(300);
        self.server.finish();
        self.handled = self.sent;
        self.frame();
        assert_eq!(self.predictor.prediction(), None);
    }

    /// The text behind the prompt as the window draws it, if it predicts anything.
    fn drawn(&self) -> Option<String> {
        let prediction = self.predictor.prediction()?;
        let left = self.left(self.seen.pane);
        let mut cells: Vec<char> = (left..left + self.width)
            .map(|column| self.state.screen().cell(prediction.row, column).character())
            .collect();
        let start = prediction.column - prediction.cover - left;
        cells[start..prediction.column - left + prediction.clear].fill(' ');
        for (cell, typed) in cells[start..].iter_mut().zip(prediction.text.chars()) {
            *cell = typed;
        }
        let text: String = cells[composer::TEXT_COLUMN..].iter().collect();
        Some(text.trim_end().to_owned())
    }

    /// The row shows a text that its pane has from the shown one onwards, or the submitted text
    /// until its Enter is counted.
    fn check_text(&self) {
        let Some(drawn) = self.drawn() else {
            return;
        };
        let pane = self.seen.pane;
        let mut later = self.server.clone();
        later.finish();
        let submitted = self
            .submitted
            .iter()
            .filter(|(number, of, _)| *number > self.seen.handled && *of == pane);
        let history = &later.programs[pane].history;
        // The palette starts afresh each time.
        let from = (self.seen.history - 1).min(history.len());
        let mut texts = history[from..]
            .iter()
            .chain(submitted.map(|(_, _, text)| text));
        assert!(
            texts.any(|text| {
                // A line that wrapped shows the end of the text, and text stops at the edge.
                if self.width > 20 {
                    *text == drawn
                } else {
                    text.contains(&drawn)
                }
            }),
            "drew {drawn:?} in {pane}"
        );
    }

    /// Letters drawn over an empty composer were typed at it, and nothing else took them.
    fn check_letters(&self) {
        let Some(prediction) = self.predictor.prediction() else {
            return;
        };
        let mut later = self.server.clone();
        later.finish();
        if !self.seen.empty_composer {
            // Here an echo proved the text, and `check_text` compares it.
            return;
        }
        assert!(
            !prediction
                .text
                .starts_with(|typed: char| typed.is_ascii_digit()),
            "a first digit was drawn without an echo"
        );
        for drawn in prediction.text.chars() {
            let (_, seen) = self
                .typed
                .iter()
                .find(|(typed, _)| *typed == drawn)
                .expect("a typed letter");
            assert!(
                !later.taken.contains(&drawn),
                "{drawn:?} was taken by something else"
            );
            assert!(
                seen.pane == self.seen.pane && seen.cursor && !seen.dialog,
                "{drawn:?} was typed at something else"
            );
        }
    }
}

/// One step in four is no plain letter.
fn draw_input(tc: &hegel::TestCase, redirects: bool, world: &mut World) {
    let pick = |max: u8| tc.draw(generators::integers::<u8>().max_value(max));
    if pick(3) < 3 {
        return world.type_letter();
    }
    let marks = ['!', '?', '1', '2'].map(Input::Type);
    let mut inputs = vec![
        Input::Backspace,
        Input::Backspace,
        Input::Enter,
        Input::Enter,
        Input::Motion,
    ];
    inputs.extend(marks);
    if redirects {
        inputs.extend([
            Input::Escape,
            Input::Mode,
            Input::Palette(false),
            Input::Palette(true),
            Input::Click,
            Input::FocusKey,
        ]);
    }
    let input = tc.draw(generators::sampled_from(inputs));
    // Each mark and digit comes at most once, like the letters.
    if !matches!(input, Input::Type(mark) if world.typed.iter().any(|(typed, _)| *typed == mark)) {
        world.send(input);
    }
}

fn drawn_text_is_what_its_pane_gets(tc: &hegel::TestCase, redirects: bool) {
    let mut world = World::new(tc);
    let steps = tc.draw(generators::integers::<usize>().min_value(1).max_value(40));
    for _ in 0..steps {
        draw_input(tc, redirects, &mut world);
        world.check_text();
        world.check_letters();
        if tc.draw(generators::booleans()) {
            world.advance(tc);
            world.check_text();
            if tc.draw(generators::booleans()) {
                world.frame();
                world.check_text();
                world.check_letters();
            }
        }
    }
    world.finish();
}

#[hegel::test(test_cases = 1500)]
fn composers_draw_only_what_was_typed_in_them(tc: hegel::TestCase) {
    drawn_text_is_what_its_pane_gets(&tc, false);
}

#[hegel::test(test_cases = 1500)]
fn composers_draw_nothing_that_a_mode_or_another_pane_takes(tc: hegel::TestCase) {
    drawn_text_is_what_its_pane_gets(&tc, true);
}

/// Dialogs open and the focus changes without input from the window. A letter that such a dialog
/// takes can be drawn if the composer was still on the screen, so the row can differ from what the
/// program gets.
#[hegel::test(test_cases = 1500)]
fn composers_draw_only_what_was_typed_while_they_were_shown(tc: hegel::TestCase) {
    let mut world = World::new(&tc);
    // A dialog can take the letter before a digit, which a question would then take as the first.
    world.server.programs[0].question = false;
    let steps = tc.draw(generators::integers::<usize>().min_value(1).max_value(40));
    for _ in 0..steps {
        draw_input(&tc, true, &mut world);
        world.check_letters();
        match tc.draw(generators::integers::<u8>().max_value(9)) {
            0 => world.server.focus = 1 - world.server.focus,
            it @ 1..=3 => {
                let focus = world.server.focus;
                let program = &mut world.server.programs[focus];
                if program.composer && program.text.is_empty() {
                    program.dialog = Some(it == 1);
                }
            },
            _ => {},
        }
        if tc.draw(generators::booleans()) {
            world.advance(&tc);
            if tc.draw(generators::booleans()) {
                world.frame();
                world.check_letters();
            }
        }
    }
}

/// Hiding is always safe, so the tests above would pass if composers never drew anything early.
#[test]
fn first_letters_of_messages_are_drawn_at_once() {
    let mut predictor = Predictor::default();
    let mut state = TerminalState::new(3, 40);
    let mut now = Instant::now();
    let mut sent = 0;
    let mut drawn = 0;
    let mut show = |predictor: &mut Predictor, text: &str, handled, now| {
        Painter::apply(&mut state, |painter| {
            painter.full_repaint();
            painter.text(0, 0, &"─".repeat(40));
            painter.text(1, 0, &format!("❯ {text}"));
            painter.cursor(1, 2 + text.len(), CursorShape::Block);
        });
        let pane_row = PaneRow {
            columns: 0..40,
            row_above: true,
            pane: Some(1),
        };
        predictor.frame(state.screen(), &pane_row, Some(handled), now);
    };
    show(&mut predictor, "", 0, now);
    let messages = ["fix the build", "run the tests", "now commit it"];
    for message in messages {
        let before = sent;
        // Frames are three keys behind.
        for (index, typed) in message.chars().enumerate() {
            sent += 1;
            let key = ClientToServerMsg::Key {
                key: KeyWithModifier::new(BareKey::Char(typed)),
                raw_bytes: Vec::new(),
                is_kitty_keyboard_protocol: false,
            };
            predictor.sent(&key, now);
            let last = predictor.prediction().map(|it| it.text);
            drawn += usize::from(last.is_some_and(|text| text.ends_with(typed)));
            now += Duration::from_millis(100);
            let shown = (index + 1).saturating_sub(3);
            show(
                &mut predictor,
                &message[..shown],
                before + shown as u64,
                now,
            );
        }
        sent += 1;
        let key = ClientToServerMsg::Key {
            key: KeyWithModifier::new(BareKey::Enter),
            raw_bytes: Vec::new(),
            is_kitty_keyboard_protocol: false,
        };
        predictor.sent(&key, now);
        now += Duration::from_millis(100);
        show(&mut predictor, message, sent - 1, now);
        now += Duration::from_millis(500);
        show(&mut predictor, "", sent, now);
    }
    let letters: usize = messages.iter().map(|message| message.len()).sum();
    assert_eq!(drawn, letters);
}
