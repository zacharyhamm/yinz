use super::*;
use crate::emulation::screen_buffer::CursorShape;
use crate::emulation::terminal::TerminalState;
use crate::testing::painter::Painter;
use yinz_types::structured_render::ATTR_BOLD;

const COLS: usize = 16;

/// What stands on the cursor's row and the one above it. The pane starts at `left`.
struct Screen {
    left: usize,
    above: String,
    prompt: &'static str,
    placeholder: &'static str,
    attrs: u16,
    row: usize,
    column: usize,
    row_above: bool,
}

impl Screen {
    fn claude() -> Self {
        Self {
            left: 0,
            above: "─".repeat(COLS),
            prompt: "❯\u{a0}",
            placeholder: "Try \"fix\"",
            attrs: ATTR_DIM,
            row: 1,
            column: 2,
            row_above: true,
        }
    }

    fn codex() -> Self {
        Self {
            above: String::new(),
            prompt: "› ",
            placeholder: "Ask Codex",
            row_above: false,
            ..Self::claude()
        }
    }

    fn is_empty(&self) -> bool {
        let mut state = TerminalState::new(3, self.left + COLS);
        Painter::apply(&mut state, |painter| {
            painter.full_repaint();
            if self.left > 0 {
                painter.text(0, 0, &"x".repeat(self.left));
                painter.text(1, 0, &"x".repeat(self.left));
            }
            if self.row > 0 && !self.above.is_empty() {
                painter.text(self.row - 1, self.left, &self.above);
            }
            painter.text(self.row, self.left, self.prompt);
            let start = self.left + self.prompt.chars().count();
            if !self.placeholder.is_empty() {
                painter.styled(self.row, start, self.placeholder, |cell| {
                    cell.attrs |= self.attrs;
                });
            }
            painter.cursor(self.row, self.left + self.column, CursorShape::Block);
        });
        let row = PaneRow {
            columns: self.left..self.left + COLS,
            row_above: self.row_above,
            pane: None,
        };
        is_empty(state.screen(), &row)
    }
}

#[test]
fn empty_composers_are_recognized() {
    for screen in [Screen::claude, Screen::codex] {
        assert!(screen().is_empty());
        assert!(Screen {
            placeholder: "",
            ..screen()
        }
        .is_empty());
        assert!(Screen {
            left: 5,
            ..screen()
        }
        .is_empty());
    }
    assert!(Screen {
        prompt: "❯ ",
        ..Screen::claude()
    }
    .is_empty());
    assert!(Screen {
        prompt: "›\u{a0}",
        ..Screen::codex()
    }
    .is_empty());
    // Codex needs nothing above it.
    assert!(Screen {
        row: 0,
        ..Screen::codex()
    }
    .is_empty());
    assert!(Screen {
        above: "─".repeat(COLS),
        ..Screen::codex()
    }
    .is_empty());
}

#[test]
fn each_condition_is_needed() {
    for screen in [Screen::claude, Screen::codex] {
        for column in [0, 1, 3, 8] {
            assert!(!Screen { column, ..screen() }.is_empty(), "{column}");
        }
        for prompt in ["$ ", "> ", "! ", "❯x", "›x", "  "] {
            assert!(!Screen { prompt, ..screen() }.is_empty(), "{prompt:?}");
        }
        for attrs in [0, ATTR_BOLD] {
            assert!(!Screen { attrs, ..screen() }.is_empty(), "a draft");
        }
    }
    // Codex's start screen animates dots across the row.
    let dots = Screen {
        placeholder: "  ·  •",
        attrs: 0,
        ..Screen::codex()
    };
    assert!(!dots.is_empty());
}

/// Shell prompts use the same character as Claude.
#[test]
fn claude_needs_its_rule_in_its_own_pane() {
    let rule = "─".repeat(COLS);
    for above in [
        String::new(),
        "some output".to_owned(),
        "─".repeat(COLS - 1),
        rule.replacen('─', " ", 1),
        "━".repeat(COLS),
    ] {
        assert!(
            !Screen {
                above: above.clone(),
                ..Screen::claude()
            }
            .is_empty(),
            "{above:?}"
        );
    }
    assert!(!Screen {
        row: 0,
        ..Screen::claude()
    }
    .is_empty());
    // The rule belongs to a border or to another pane.
    assert!(!Screen {
        row_above: false,
        ..Screen::claude()
    }
    .is_empty());
}
