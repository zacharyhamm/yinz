use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;
use yinz_server::panes::PaneEnvironment;

pub use yinz_server::panes::terminal_character::AnsiCode;
use yinz_server::panes::{LinkHandler, TerminalPane};

use yinz_types::pane_size::{Dimension, PaneGeom, Size, SizeInPixels};
use yinz_types::style::{Palette, Style};

#[derive(Default)]
struct ReceivedBytes {
    bytes: Vec<u8>,
    /// Where each write ends in `bytes`, and when it came. The client writes a frame at a time.
    writes: Vec<(usize, Instant)>,
}

#[derive(Default)]
struct ReceivedBytesWithChangeSignal {
    received_bytes: Mutex<ReceivedBytes>,
    change_signal: Condvar,
    stdout_tap: Mutex<Option<crossbeam::channel::Sender<Vec<u8>>>>,
}

#[derive(Clone)]
pub struct ClientScreen {
    inner: Arc<ReceivedBytesWithChangeSignal>,
    size: Arc<Mutex<Size>>,
    /// The names of the `ServerToClientMsg`s the client has taken off the socket, in order.
    /// Shared with `FakeClientOsApi`, which is what appends to it.
    ///
    /// A wait that times out has three ways to have got there: the keystroke never reached the
    /// server, the server never re-rendered, or the render never reached the client. The grid alone
    /// cannot tell them apart - this trail can, so the timeout message carries its tail.
    server_messages: yinz_test_support::Watched<Vec<String>>,
}

impl ClientScreen {
    pub fn new(size: Arc<Mutex<Size>>) -> Self {
        ClientScreen {
            inner: Arc::new(ReceivedBytesWithChangeSignal::default()),
            size,
            server_messages: Default::default(),
        }
    }

    /// The shared trail, for `FakeClientOsApi` to append to and hand back out.
    pub fn server_messages(&self) -> yinz_test_support::Watched<Vec<String>> {
        self.server_messages.clone()
    }

    pub(crate) fn server_message_tail(&self) -> String {
        const TAIL: usize = 30;
        let server_messages = self.server_messages.lock();
        let skipped = server_messages.len().saturating_sub(TAIL);
        format!(
            "=== last {} of {} server messages ===\n{}",
            server_messages.len() - skipped,
            server_messages.len(),
            server_messages[skipped..].join(", ")
        )
    }

    pub fn writer(&self) -> Box<dyn std::io::Write> {
        Box::new(ClientScreenWriter {
            inner: self.inner.clone(),
        })
    }

    pub fn set_stdout_tap(&self, sender: crossbeam::channel::Sender<Vec<u8>>) {
        *self.inner.stdout_tap.lock().unwrap() = Some(sender);
    }

    pub fn snapshot(&self) -> GridSnapshot {
        let size = *self.size.lock().unwrap();
        let bytes = self.inner.received_bytes.lock().unwrap().bytes.clone();
        render_bytes(&bytes, size)
    }

    /// What the screen showed after each write past the first `start` bytes, and when.
    pub fn frames_after(&self, start: usize) -> Vec<(Instant, GridSnapshot)> {
        let size = *self.size.lock().unwrap();
        let (bytes, writes) = {
            let received = self.inner.received_bytes.lock().unwrap();
            (received.bytes.clone(), received.writes.clone())
        };
        // Replay the history once. The first selected frame still needs the entire
        // prefix, including any terminal state established before `start`.
        let mut pane = build_terminal_pane(size);
        let mut parser = vte::Parser::new();
        let mut parsed = 0;
        writes
            .into_iter()
            .filter(|(end, _)| *end > start)
            .map(|(end, at)| {
                parser.advance(pane.grid_mut(), &bytes[parsed..end]);
                parsed = end;
                (at, snapshot_terminal_pane(&mut pane))
            })
            .collect()
    }

    pub(crate) fn wait_for_grid<T>(
        &self,
        what: &str,
        observe: impl Fn(&GridSnapshot) -> Option<T>,
    ) -> T {
        self.wait_for_output(what, |bytes| {
            let size = *self.size.lock().unwrap();
            observe(&render_bytes(bytes, size))
        })
        .1
    }

    pub fn raw_bytes(&self) -> Vec<u8> {
        self.inner.received_bytes.lock().unwrap().bytes.clone()
    }

    pub fn wait_until_raw_output(&self, what: &str, predicate: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        self.wait_for_output(what, |bytes| predicate(bytes).then_some(()))
            .0
    }

    pub fn wait_until(
        &self,
        what: &str,
        predicate: impl Fn(&GridSnapshot) -> bool,
    ) -> GridSnapshot {
        self.wait_for_output(what, |bytes| {
            let size = *self.size.lock().unwrap();
            let grid = render_bytes(bytes, size);
            predicate(&grid).then_some(grid)
        })
        .1
    }

    /// A predicate may query the same session, or wait for a command that needs
    /// its stdout writer. Run it without the writer's lock. Recheck the write
    /// count under the lock before sleeping so a write during a check is seen.
    fn wait_for_output<T>(&self, what: &str, observe: impl Fn(&[u8]) -> Option<T>) -> (Vec<u8>, T) {
        let started = Instant::now();
        let deadline = started + crate::default_timeout();
        let mut bytes = Vec::new();
        let mut received = self.inner.received_bytes.lock().unwrap();
        loop {
            // The log is append-only. Copy only the new bytes at each wake.
            bytes.extend_from_slice(&received.bytes[bytes.len()..]);
            let generation = received.writes.len();
            drop(received);
            if let Some(value) = observe(&bytes) {
                log::info!(
                    "startup: output condition {what:?} reached after {:?}",
                    started.elapsed()
                );
                return (bytes, value);
            }

            let now = Instant::now();
            if now >= deadline {
                let size = *self.size.lock().unwrap();
                let grid = render_bytes(&bytes, size);
                panic!(
                    "timed out waiting for: {what}\ncursor: {:?}\nlast rendered grid:\n{}\n=== (received {} stdout bytes, generation {generation}) ===\n{}{}\n=== yinz log tail ({}) ===\n{}",
                    grid.cursor,
                    grid.text,
                    bytes.len(),
                    self.server_message_tail(),
                    crate::test_env::panics_so_far(),
                    crate::test_env::log_file_path().display(),
                    crate::test_env::log_tail(40),
                );
            }
            let log = self.inner.received_bytes.lock().unwrap();
            received = self
                .inner
                .change_signal
                .wait_timeout_while(
                    log,
                    deadline.saturating_duration_since(Instant::now()),
                    |output| output.writes.len() == generation,
                )
                .unwrap()
                .0;
        }
    }
}

struct ClientScreenWriter {
    inner: Arc<ReceivedBytesWithChangeSignal>,
}

impl std::io::Write for ClientScreenWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut received_bytes = self.inner.received_bytes.lock().unwrap();
        received_bytes.bytes.extend_from_slice(buf);
        let end = received_bytes.bytes.len();
        received_bytes.writes.push((end, Instant::now()));
        if let Some(stdout_tap) = self.inner.stdout_tap.lock().unwrap().as_ref() {
            let _ = stdout_tap.send(buf.to_vec());
        }
        self.inner.change_signal.notify_all();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPosition {
    pub x: usize,
    pub y: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coord {
    pub col: usize,
    pub row: usize,
}

pub fn col(col: usize) -> CoordBuilder {
    CoordBuilder { col }
}

pub struct CoordBuilder {
    col: usize,
}

impl CoordBuilder {
    pub fn row(self, row: usize) -> Coord {
        Coord { col: self.col, row }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CellStyle {
    pub dim: bool,
    pub italic: bool,
    pub bold: bool,
    pub foreground: Option<AnsiCode>,
    pub background: Option<AnsiCode>,
}

#[derive(Clone, Debug)]
pub struct GridSnapshot {
    pub text: String,
    pub cursor: Option<CursorPosition>,
    pub styles: Vec<Vec<CellStyle>>,
}

/// Palette rows may already be visible before the newly typed filter arrives.
pub fn palette_choice_ready(screen: &str, query: &str, label: &str) -> bool {
    screen.contains(&format!("> {query}")) && screen.contains(&format!("› {label}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookMenu {
    Pending,
    Fallback,
    Ready,
}

impl HookMenu {
    /// With no selection the builtin removes Copy. A configured menu shown
    /// after the hook deadline can include all the other requested actions.
    pub fn read(screen: &str, labels: &[&str]) -> Self {
        if screen.contains("Copy") && !(labels.contains(&"Copy URL") && screen.contains("Copy URL"))
        {
            Self::Fallback
        } else if labels.iter().all(|label| screen.contains(label)) {
            Self::Ready
        } else {
            Self::Pending
        }
    }
}

impl GridSnapshot {
    pub fn contains(&self, needle: &str) -> bool {
        self.text.contains(needle)
    }
    pub fn cell_style(&self, x: usize, y: usize) -> CellStyle {
        self.styles
            .get(y)
            .and_then(|row| row.get(x))
            .copied()
            .unwrap_or_default()
    }
    pub fn cell_foreground(&self, x: usize, y: usize) -> Option<AnsiCode> {
        self.cell_style(x, y).foreground
    }
    pub fn char_is_dim(&self, x: usize, y: usize) -> bool {
        self.cell_style(x, y).dim
    }
    pub fn char_is_italic(&self, x: usize, y: usize) -> bool {
        self.cell_style(x, y).italic
    }
    pub fn char_is_bold(&self, x: usize, y: usize) -> bool {
        self.cell_style(x, y).bold
    }
    pub fn row_has_italic(&self, y: usize) -> bool {
        self.styles
            .get(y)
            .is_some_and(|row| row.iter().any(|cell| cell.italic))
    }
    pub fn row_has_bold(&self, y: usize) -> bool {
        self.styles
            .get(y)
            .is_some_and(|row| row.iter().any(|cell| cell.bold))
    }
    pub fn row_count(&self) -> usize {
        self.styles.len()
    }
    pub fn row_of_line(&self, needle: &str) -> Option<usize> {
        self.text.lines().position(|line| line.contains(needle))
    }
    pub fn region_has_dim(
        &self,
        x_range: std::ops::Range<usize>,
        y_range: std::ops::Range<usize>,
    ) -> bool {
        for y in y_range {
            for x in x_range.clone() {
                if self.char_is_dim(x, y) {
                    return true;
                }
            }
        }
        false
    }
    pub fn line_has_dim(&self, needle: &str) -> bool {
        match self.row_of_line(needle) {
            Some(y) => self
                .styles
                .get(y)
                .is_some_and(|row| row.iter().any(|cell| cell.dim)),
            None => false,
        }
    }
    pub fn char_dim_of(&self, needle: &str) -> Option<bool> {
        self.text.lines().enumerate().find_map(|(y, line)| {
            line.find(needle)
                .map(|byte_index| line[..byte_index].chars().count())
                .map(|x| self.char_is_dim(x, y))
        })
    }
    pub fn cursor_is_at(&self, coord: Coord) -> bool {
        self.cursor
            == Some(CursorPosition {
                x: coord.col,
                y: coord.row,
            })
    }
    /// Pane creation and the first PTY output can arrive in separate frames.
    /// Match the text immediately left of the real cursor, even with many prompts.
    pub fn cursor_follows(&self, text: &str) -> bool {
        let Some(cursor) = self.cursor else {
            return false;
        };
        let len = text.chars().count();
        let Some(start) = cursor.x.checked_sub(len) else {
            return false;
        };
        self.text.lines().nth(cursor.y).is_some_and(|line| {
            line.chars()
                .skip(start)
                .take(len + 1)
                .eq(text.chars().chain(['█']))
        })
    }

    pub fn prompt_at(&self, coord: Coord) -> bool {
        self.cursor_is_at(coord) && self.cursor_follows(crate::harness::PROMPT_TEXT)
    }

    pub fn status_bar_appears(&self) -> bool {
        self.text.contains("Ctrl +") && self.text.contains("LOCK")
    }
    pub fn project_bar_line(&self) -> Option<&str> {
        self.text
            .lines()
            .find(|line| line.trim_start().starts_with("Yinz "))
    }
    pub fn tab_bar_line(&self) -> Option<&str> {
        let mut lines = self.text.lines();
        let project = lines.find(|line| line.trim_start().starts_with("Yinz "))?;
        Some(
            lines
                .next()
                .filter(|line| line.trim_start().starts_with(''))
                .unwrap_or(project),
        )
    }
    /// The tab plugin can lag the pane grid. A title in terminal output does
    /// not establish that the tab bar has caught up.
    pub fn tab_bar_contains(&self, title: &str) -> bool {
        self.tab_bar_line()
            .is_some_and(|bar| bar.contains('') && bar.contains(title))
    }

    pub fn tab_bar_appears(&self) -> bool {
        self.text
            .lines()
            .any(|line| line.trim_start().starts_with("Yinz ") && line.contains(''))
    }
    pub fn lines(&self) -> Vec<String> {
        self.text.lines().map(|l| l.to_owned()).collect()
    }
}

impl std::fmt::Display for GridSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.text)
    }
}

fn render_bytes(bytes: &[u8], win_size: Size) -> GridSnapshot {
    let mut terminal_pane = build_terminal_pane(win_size);
    let mut vte_parser = vte::Parser::new();
    vte_parser.advance(terminal_pane.grid_mut(), bytes);

    snapshot_terminal_pane(&mut terminal_pane)
}

pub(crate) fn snapshot_terminal_pane(terminal_pane: &mut TerminalPane) -> GridSnapshot {
    let cursor = terminal_pane
        .cursor_coordinates()
        .and_then(|(x, y, visible)| {
            if visible {
                Some(CursorPosition { x, y })
            } else {
                None
            }
        });
    let mut text = String::new();
    let mut styles: Vec<Vec<CellStyle>> = Vec::new();
    let output_lines = terminal_pane.read_buffer_as_lines();
    for (line_index, line) in output_lines.iter().enumerate() {
        let mut style_row: Vec<CellStyle> = Vec::with_capacity(line.len());
        for (character_index, terminal_character) in line.iter().enumerate() {
            let character_style = &terminal_character.styles;
            style_row.push(CellStyle {
                dim: matches!(character_style.dim, Some(AnsiCode::On)),
                italic: matches!(character_style.italic, Some(AnsiCode::On)),
                bold: matches!(character_style.bold, Some(AnsiCode::On)),
                foreground: character_style.foreground,
                background: character_style.background,
            });
            let character_position = CursorPosition {
                x: character_index,
                y: line_index,
            };
            if cursor == Some(character_position) {
                text.push('█');
                continue;
            }
            text.push(terminal_character.character);
        }
        styles.push(style_row);
        if line_index != output_lines.len() - 1 {
            text.push('\n');
        }
    }
    GridSnapshot {
        text,
        cursor,
        styles,
    }
}

pub(crate) fn build_terminal_pane(win_size: Size) -> TerminalPane {
    let mut rows = Dimension::fixed(win_size.rows);
    let mut cols = Dimension::fixed(win_size.cols);
    rows.set_inner(win_size.rows);
    cols.set_inner(win_size.cols);
    let position_and_size = PaneGeom {
        x: 0,
        y: 0,
        rows,
        cols,
        stacked: None,
        is_pinned: false,
        logical_position: None,
    };
    let pid = 0;
    let pane_index = 0;
    let pane_name = String::new();
    let link_handler = Rc::new(RefCell::new(LinkHandler::new()));
    let character_cell_size = Rc::new(RefCell::new(Some(SizeInPixels {
        height: 21,
        width: 8,
    })));
    let sixel_image_store = Rc::new(RefCell::new(Default::default()));
    let terminal_emulator_colors = Rc::new(RefCell::new(Palette::default()));
    let terminal_emulator_color_codes = Rc::new(RefCell::new(HashMap::new()));
    let initial_pane_title = None;
    let invoked_with = None;
    let debug = false;
    let arrow_fonts = true;
    let styled_underlines = true;
    let osc8_hyperlinks = true;
    let explicitly_disable_keyboard_protocol = false;
    let notification_end = None;
    TerminalPane::new(
        yinz_server::TerminalId::new(pid),
        position_and_size,
        Style::default(),
        pane_index,
        pane_name,
        initial_pane_title,
        invoked_with,
        notification_end,
        &PaneEnvironment {
            link_handler,
            character_cell_size,
            sixel_image_store,
            terminal_emulator_colors,
            terminal_emulator_color_codes,
            debug,
            arrow_fonts,
            styled_underlines,
            osc8_hyperlinks,
            explicitly_disable_kitty_keyboard_protocol: explicitly_disable_keyboard_protocol,
            ..PaneEnvironment::default()
        },
    )
}

#[cfg(test)]
#[path = "unit/client_screen_tests.rs"]
mod tests;
