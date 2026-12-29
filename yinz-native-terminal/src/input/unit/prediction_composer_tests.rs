//! Captured output of the real programs, one chunk for each key, replayed through the server's
//! terminal and its serialization. Nothing was submitted while capturing. The start screens name a
//! neutral directory of the same length.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::*;
use crate::emulation::screen_buffer::ScreenBuffer;
use yinz_terminal::output::{NativeRenderState, Output};
use yinz_terminal::panes::sixel::SixelImageStore;
use yinz_terminal::panes::{kitty_graphics::KittyImageStore, Grid, LinkHandler};
use yinz_terminal::ClientId;
use yinz_types::pane_size::Size;
use yinz_types::structured_render::decode;
use yinz_types::style::{Palette, Style};

const CLIENT: ClientId = ClientId::new(1);

#[derive(serde::Deserialize)]
struct Fixture {
    provider: String,
    interface: String,
    version: String,
    rows: usize,
    cols: usize,
    chunks: Vec<Chunk>,
}

#[derive(serde::Deserialize)]
struct Chunk {
    key: String,
    output: String,
}

fn fixtures() -> [Fixture; 3] {
    [
        include_str!("fixtures/composers/claude-inline.json"),
        include_str!("fixtures/composers/claude-fullscreen.json"),
        include_str!("fixtures/composers/codex.json"),
    ]
    .map(|raw| serde_json::from_str(raw).expect("a fixture"))
}

struct Replay {
    name: String,
    grid: Grid,
    parser: vte::Parser,
    links: Rc<RefCell<LinkHandler>>,
    output: Output,
    states: HashMap<ClientId, NativeRenderState>,
    size: Size,
    screen: ScreenBuffer,
    predictor: Predictor,
    now: Instant,
}

impl Replay {
    fn new(fixture: &Fixture) -> Self {
        let links = Rc::new(RefCell::new(LinkHandler::new()));
        let grid = Grid::new(
            fixture.rows,
            fixture.cols,
            Rc::new(RefCell::new(Palette::default())),
            Rc::new(RefCell::new(HashMap::new())),
            links.clone(),
            Rc::new(RefCell::new(None)),
            Rc::new(RefCell::new(SixelImageStore::default())),
            Rc::new(RefCell::new(KittyImageStore::default())),
            Style::default(),
            false,
            true,
            true,
            true,
            false,
        );
        Self {
            name: format!(
                "{} {} {}",
                fixture.provider, fixture.interface, fixture.version
            ),
            grid,
            parser: vte::Parser::new(),
            links,
            output: Output::default(),
            states: HashMap::from([(CLIENT, NativeRenderState::default())]),
            size: Size {
                rows: fixture.rows,
                cols: fixture.cols,
            },
            screen: ScreenBuffer::new(fixture.rows, fixture.cols),
            predictor: Predictor::default(),
            now: Instant::now(),
        }
    }

    /// Show what the program printed for one key in one frame.
    fn show(&mut self, chunk: &Chunk, handled: Option<u64>) {
        self.now += Duration::from_millis(200);
        self.show_frame(std::slice::from_ref(chunk), handled);
    }

    fn show_frame(&mut self, batch: &[Chunk], handled: Option<u64>) {
        for chunk in batch {
            self.parser.advance(&mut self.grid, chunk.output.as_bytes());
        }
        let chunks = self
            .grid
            .render(0, 0, &Style::default())
            .unwrap()
            .map(|frame| frame.0)
            .unwrap_or_default();
        self.output
            .add_clients(&HashSet::from([CLIENT]), self.links.clone(), None);
        self.output
            .add_character_chunks_to_client(CLIENT, chunks, None)
            .unwrap();
        let cursor = match self.grid.cursor_coordinates() {
            Some((column, row, true)) => format!("\x1b[{};{}H\x1b[?25h", row + 1, column + 1),
            _ => "\x1b[?25l".to_owned(),
        };
        self.output
            .add_post_vte_instruction_to_client(CLIENT, &cursor);
        let sizes = HashMap::from([(CLIENT, self.size)]);
        let frames = self
            .output
            .serialize_native(&mut self.states, &sizes, &HashMap::new());
        self.screen
            .apply(&decode(&frames[&CLIENT]).unwrap())
            .unwrap();
        self.compare(handled);
    }

    fn press(&mut self, fixture: &Fixture, index: usize) {
        let message = ClientToServerMsg::Key {
            key: pressed(fixture, &fixture.chunks[index]),
            raw_bytes: Vec::new(),
            is_kitty_keyboard_protocol: false,
        };
        self.predictor.sent(&message, self.now);
    }

    /// The whole screen is one pane.
    fn pane_row(&self) -> PaneRow {
        PaneRow {
            columns: 0..self.size.cols,
            row_above: self.screen.cursor_position().0 > 0,
            pane: Some(1),
        }
    }

    fn compare(&mut self, handled: Option<u64>) {
        let row = self.pane_row();
        self.predictor.frame(&self.screen, &row, handled, self.now);
    }

    /// The cursor's row as the window draws it, if anything is predicted.
    fn drawn_row(&self) -> Option<String> {
        let prediction = self.predictor.prediction()?;
        let mut cells: Vec<char> = self.row(prediction.row).chars().collect();
        let start = prediction.column - prediction.cover;
        cells[start..prediction.column + prediction.clear].fill(' ');
        for (cell, typed) in cells[start..].iter_mut().zip(prediction.text.chars()) {
            *cell = typed;
        }
        Some(cells.into_iter().collect())
    }

    /// Whatever text is drawn is the end of the line typed so far.
    #[track_caller]
    fn check(&self, lines: &[String], lag: usize) {
        // Without text the prediction only covers cells. It does not reach a first letter that was
        // forgotten because older text explained its echo.
        let drawn = self.predictor.prediction();
        if drawn.is_none_or(|prediction| prediction.text.is_empty()) {
            return;
        }
        let row = self.drawn_row().expect("a prediction");
        let text: String = row.chars().skip(composer::TEXT_COLUMN).collect();
        let line = lines[lines.len() - 1].trim_end();
        // Text stops at the right edge, because the window does not know where the program wraps.
        let cut = !row.ends_with(' ');
        assert!(
            line.ends_with(text.trim_end()) || (cut && line.contains(&text)),
            "{} {lag}: drew {text:?} of {line:?}",
            self.name
        );
    }

    fn row(&self, row: usize) -> String {
        (0..self.size.cols)
            .map(|column| fold(self.screen.cell(row, column).character()))
            .collect()
    }
}

/// The key that was pressed for a chunk.
fn pressed(fixture: &Fixture, chunk: &Chunk) -> KeyWithModifier {
    match chunk.key.as_str() {
        "Backspace" => KeyWithModifier::new(BareKey::Backspace),
        "Escape" => KeyWithModifier::new(BareKey::Esc),
        "Newline" if fixture.provider == "codex" => {
            KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier()
        },
        "Newline" => KeyWithModifier::new(BareKey::Enter).with_shift_modifier(),
        typed => KeyWithModifier::new(BareKey::Char(typed.chars().next().expect("a key"))),
    }
}

/// The chunk of the nth press of `key`.
fn position(fixture: &Fixture, key: &str, nth: usize) -> usize {
    let mut chunks = fixture.chunks.iter().enumerate();
    let found = chunks.by_ref().filter(|(_, chunk)| chunk.key == key);
    found.map(|(index, _)| index).nth(nth).expect("a chunk")
}

/// Where the text of the long line starts.
fn long_line(fixture: &Fixture) -> usize {
    position(fixture, "p", 0)
}

/// The program after its first `chunks` chunks, on a connection that has sent nothing yet.
fn replayed(fixture: &Fixture, chunks: usize) -> Replay {
    let mut replay = Replay::new(fixture);
    for chunk in &fixture.chunks[..chunks] {
        replay.show(chunk, None);
    }
    replay.predictor = Predictor::default();
    replay.compare(None);
    replay
}

#[test]
fn the_captures_contain_their_cases() {
    for fixture in fixtures() {
        let mut replay = Replay::new(&fixture);
        let mut rows = Vec::new();
        let mut empty = Vec::new();
        for chunk in &fixture.chunks {
            replay.show(chunk, None);
            let name = &replay.name;
            assert!(replay.screen.cursor_is_visible(), "{name}: {}", chunk.key);
            let (row, _) = replay.screen.cursor_position();
            rows.push((row, replay.row(row)));
            empty.push(composer::is_empty(&replay.screen, &replay.pane_row()));
        }
        let name = &replay.name;
        let first = |key| position(&fixture, key, 0);
        let prompt = if fixture.provider == "codex" {
            '›'
        } else {
            '❯'
        };
        let shows = |index: usize, text: &str| {
            assert_eq!(rows[index].1.trim_end(), text, "{name}: {index}");
        };
        // The start screen has a placeholder, and Backspace brings it back.
        assert!(rows[0].1.len() > 20, "{name}");
        for index in [0, first("h") + 1, first("!") + 1, first("/") + 1] {
            assert!(empty[index], "{name}: {index}");
        }
        shows(first("h"), &format!("{prompt} h"));
        shows(first("/"), &format!("{prompt} /"));
        assert!(rows[first("!")].1.starts_with("! "), "{name}");
        assert!(empty[first("?")], "{name}");
        // Every other key leaves text, or stands on a row without a prompt.
        for (index, chunk) in fixture.chunks.iter().enumerate().skip(long_line(&fixture)) {
            assert!(!empty[index], "{name}: {index} {}", chunk.key);
        }
        // A line that wraps, Backspace back across the wrap, and a newline with text behind it.
        let wrapped = position(&fixture, "r", 4);
        shows(wrapped, "  near");
        let newline = first("Newline");
        assert!(rows[newline - 1].1.starts_with(prompt), "{name}");
        shows(newline, "");
        shows(newline + 4, "  then");
        assert!(
            rows[fixture.chunks.len() - 1].1.starts_with(prompt),
            "{name}"
        );
    }
}

/// Like the QUIC probe, type 36 keys at 50 ms intervals. Deliver three echoes
/// together 150 ms after the last of them, before the handled count advances.
#[test]
fn continuous_typing_survives_partial_echoes_and_unrelated_frames() {
    for fixture in fixtures() {
        let start = long_line(&fixture);
        let line = &fixture.chunks[start..start + 36];
        let mut replay = replayed(&fixture, start);
        let mut typed = String::new();
        let mut echoed = 0;
        for (index, chunk) in line.iter().enumerate() {
            replay.now += Duration::from_millis(50);
            replay.press(&fixture, start + index);
            typed.push_str(&chunk.key);
            let drawn = replay.drawn_row().expect("pending text");
            let text: String = drawn.chars().skip(composer::TEXT_COLUMN).collect();
            assert_eq!(
                text.trim_end(),
                typed.trim_end(),
                "{} key {}",
                replay.name,
                index + 1
            );
            assert_eq!(
                replay.predictor.prediction().unwrap().cursor_column,
                composer::TEXT_COLUMN + typed.chars().count()
            );
            // A redraw elsewhere leaves the cursor row unchanged.
            replay.compare(None);
            assert_eq!(replay.drawn_row().as_ref(), Some(&drawn));
            if index + 1 == echoed + 6 {
                replay.show_frame(&line[echoed..echoed + 3], None);
                echoed += 3;
                assert_eq!(
                    replay.drawn_row(),
                    Some(drawn),
                    "{} key {}",
                    replay.name,
                    index + 1
                );
            }
        }
        let predicted = replay.drawn_row().unwrap();
        replay.now += Duration::from_millis(150);
        replay.show_frame(&line[echoed..], None);
        assert_eq!(replay.row(replay.screen.cursor_position().0), predicted);
        assert_eq!(replay.drawn_row(), None);
        replay.now += Duration::from_millis(250);
        replay.compare(Some(line.len() as u64));
        assert_eq!(replay.drawn_row(), None);
    }
}

/// The slash menu opens somewhere else in each: Claude's composer grows upwards in fullscreen and
/// downwards inline.
#[test]
fn the_first_character_replaces_the_placeholder() {
    for fixture in fixtures() {
        for key in ["h", "/"] {
            let index = position(&fixture, key, 0);
            let mut replay = replayed(&fixture, index);
            let name = replay.name.clone();
            let placeholder = replay.row(replay.screen.cursor_position().0);
            replay.press(&fixture, index);
            let drawn = replay.drawn_row().expect("the character is drawn");
            assert!(placeholder.trim_end().chars().count() > 20, "{name}");
            replay.show(&fixture.chunks[index], Some(1));
            let (row, _) = replay.screen.cursor_position();
            assert_eq!(drawn, replay.row(row), "{name}: {key}");
            assert_eq!(replay.drawn_row(), None, "{name}: {key}");
            // Deleting it draws a blank row until the placeholder is back.
            replay.press(&fixture, index + 1);
            let drawn = replay.drawn_row().expect("the character is covered");
            assert_eq!(drawn.trim_end().chars().count(), 1, "{name}: {drawn:?}");
            replay.show(&fixture.chunks[index + 1], Some(2));
            assert_eq!(replay.drawn_row(), None, "{name}: {key}");
            replay.press(&fixture, index);
            assert!(replay.drawn_row().is_some(), "{name}: {key} again");
        }
    }
}

#[test]
fn keys_that_the_programs_act_on_draw_nothing() {
    for fixture in fixtures() {
        for key in ["!", "?"] {
            let index = position(&fixture, key, 0);
            let mut replay = replayed(&fixture, index);
            let name = replay.name.clone();
            replay.press(&fixture, index);
            assert_eq!(replay.drawn_row(), None, "{name}: {key}");
            // Neither is text typed after it, before and after the program reacts.
            replay.press(&fixture, position(&fixture, "h", 0));
            assert_eq!(replay.drawn_row(), None, "{name}: {key}");
            replay.show(&fixture.chunks[index], Some(1));
            assert_eq!(replay.drawn_row(), None, "{name}: {key}");
        }
    }
}

/// A long line that wraps, Backspace across the wrap, a newline, more text, and Backspace back over
/// it. Frames arrive `lag` keys behind.
#[test]
fn wrapped_and_deleted_text_is_drawn_as_the_programs_show_it() {
    for fixture in fixtures() {
        for lag in [0, 1, 3, 6] {
            let start = long_line(&fixture);
            let mut replay = replayed(&fixture, start);
            let mut lines = vec![String::new()];
            let mut letters = 0;
            let mut drawn = 0;
            for index in start..fixture.chunks.len() {
                let chunk = &fixture.chunks[index];
                replay.press(&fixture, index);
                match chunk.key.as_str() {
                    "Backspace" => {
                        if lines.last_mut().expect("a line").pop().is_none() {
                            lines.pop();
                        }
                    },
                    "Newline" => lines.push(String::new()),
                    typed => {
                        letters += 1;
                        let line = lines.last_mut().expect("a line");
                        line.push_str(typed);
                        let row = replay.drawn_row();
                        drawn += usize::from(row.is_some_and(|row| {
                            row.trim_end().ends_with(line.trim_end())
                                || line.trim_end().ends_with(row[4..].trim())
                        }));
                    },
                }
                replay.check(&lines, lag);
                let Some(shown) = (index - start).checked_sub(lag) else {
                    continue;
                };
                replay.show(&fixture.chunks[start + shown], Some(shown as u64 + 1));
                replay.check(&lines, lag);
            }
            for shown in fixture.chunks.len() - start - lag..fixture.chunks.len() - start {
                replay.show(&fixture.chunks[start + shown], Some(shown as u64 + 1));
                replay.check(&lines, lag);
            }
            assert_eq!(replay.drawn_row(), None, "{} {lag}", replay.name);
            let share = 100 * drawn / letters;
            println!("{} {lag}: {share}%", replay.name);
            assert!(share >= 70, "{} {lag}: {share}%", replay.name);
        }
    }
}
