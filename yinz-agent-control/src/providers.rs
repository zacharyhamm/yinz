pub mod agy;
pub mod claude_idle;
pub mod claude_notifications;
pub mod claude_observer;
pub mod codex;
use crate::host::AgentHost;
use yinz_types::pane_id::PaneId;
pub struct Composer {
    pub empty: bool,
    pub before_cursor: String,
}
use yinz_types::agent::{
    control::{claude_prompt_text, needs_paste_lead_in, pi_prompt_text, PASTE_LEAD_IN},
    provider::{AgentInput, MidTurnInput},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
    Agy,
    Pi,
    Muse,
    Other,
}

impl Provider {
    pub fn for_kind(kind: &str) -> Self {
        match kind {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "agy" => Self::Agy,
            "pi" => Self::Pi,
            "muse" => Self::Muse,
            _ => Self::Other,
        }
    }

    pub(crate) fn closeout_id<T>(self, turn: T, prompt: T) -> T {
        match self {
            Self::Claude => prompt,
            _ => turn,
        }
    }

    pub fn turn_key<T>(self, turn: T, prompt: T) -> T {
        match self {
            Self::Claude | Self::Agy => prompt,
            _ => turn,
        }
    }

    pub fn incomplete_stop(self, hook: &yinz_types::agent::AgentHook) -> bool {
        hook.hook_event_name() == "Stop"
            && match self {
                Self::Claude => {
                    hook.claude()
                        .and_then(|claude| claude.turn_complete.value())
                        != Some(true)
                        && !hook.is_claude_interruption()
                },
                Self::Agy => hook.agy().and_then(|agy| agy.turn_complete.value()) != Some(true),
                _ => false,
            }
    }

    pub fn web_command(self, text: &str) -> bool {
        text.trim_start().starts_with('/')
            || match self {
                Self::Claude => claude_prompt_text(text).trim_start().starts_with('/'),
                Self::Pi => pi_prompt_text(text).starts_with('/'),
                _ => false,
            }
    }

    pub fn trimmed(self, text: &str) -> &str {
        match self {
            Self::Pi => pi_prompt_text(text),
            _ => text.trim(),
        }
    }

    pub fn normalize(self, prompt: String) -> String {
        match self {
            Self::Claude => claude_prompt_text(&prompt).into_owned(),
            _ => prompt,
        }
    }

    /// Whether the prompt editor stays usable while a turn runs, so Enter steers the turn or
    /// queues the text. Checked with Claude 2.1, Codex 0.179, Pi 1.0, Muse 1.5 and agy 1.6.
    /// Plugin-registered providers declare it instead; see [`MidTurn`].
    fn accepts_input_while_busy(self) -> bool {
        self != Self::Other
    }

    pub fn default_submit_delay_ms(self) -> u64 {
        match self {
            Self::Claude => 500,
            _ => 100,
        }
    }

    /// Whether text without a paste is only typed. A plugin agent has such text only for its
    /// declared reset command.
    pub fn type_empty_paste(self) -> bool {
        matches!(self, Self::Codex | Self::Pi | Self::Other)
    }
}

/// What Yinz may do with a prompt while the agent's turn runs. Each prompt keeps the value it
/// was admitted with, so a plugin that registers again cannot change it in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidTurn {
    /// The agent must be idle.
    Refused,
    /// A built-in provider, whose editor and clearing input Yinz knows.
    Builtin,
    /// A plugin provider declared it. Yinz cannot read this agent's editor.
    Declared {
        mode: MidTurnInput,
        /// The clear key edits the draft without interrupting the turn.
        clear_key: bool,
    },
}

impl MidTurn {
    pub fn new(kind: &str, input: Option<&AgentInput>) -> Self {
        if Provider::for_kind(kind).accepts_input_while_busy() {
            return Self::Builtin;
        }
        match input.and_then(|input| Some((input.mid_turn?, input.clear_key_mid_turn))) {
            Some((mode, clear_key)) => Self::Declared { mode, clear_key },
            None => Self::Refused,
        }
    }

    /// The provider as it is registered now, for a pane without a prompt of its own.
    pub fn registered(kind: &str) -> Self {
        let provider = yinz_types::agent::provider::registered_provider(kind);
        Self::new(kind, provider.as_ref().and_then(|p| p.input.as_ref()))
    }

    pub fn accepted(self) -> bool {
        self != Self::Refused
    }

    pub fn declared(self) -> bool {
        matches!(self, Self::Declared { .. })
    }

    /// Text submitted during a turn starts a turn of its own.
    pub fn queues(self) -> bool {
        matches!(
            self,
            Self::Declared {
                mode: MidTurnInput::Queued,
                ..
            }
        )
    }
}

pub use yinz_types::agent::control::is_command_with_input as is_command;
pub fn encode_prompt(kind: &str, input: Option<&AgentInput>, prompt: String) -> (Vec<u8>, Vec<u8>) {
    if input.is_some_and(|input| input.is_reset(&prompt)) {
        (prompt.into_bytes(), Vec::new())
    } else if let Some(input) = input {
        (
            input.paste_prefix.as_bytes().to_vec(),
            prompt.replace('\n', &input.newline).into_bytes(),
        )
    } else if needs_paste_lead_in(kind, &prompt) {
        (
            format!("{PASTE_LEAD_IN} ").into_bytes(),
            prompt.into_bytes(),
        )
    } else if (Provider::for_kind(kind) == Provider::Claude && prompt.starts_with('/'))
        || yinz_types::agent::control::is_conversation_reset(kind, None, &prompt)
    {
        let end = prompt.find(char::is_whitespace).unwrap_or(prompt.len());
        (
            prompt.as_bytes()[..end].to_vec(),
            prompt.as_bytes()[end..].to_vec(),
        )
    } else {
        (Vec::new(), prompt.into_bytes())
    }
}

fn pi_status_border(row: &str, columns: usize) -> bool {
    row.chars().count() == columns
        && row.starts_with("── ")
        && row.ends_with("──")
        && row.contains(" Working ")
}

pub fn draft_composer(host: &impl AgentHost, pane: PaneId, kind: &str) -> Option<Composer> {
    let provider = Provider::for_kind(kind);
    if !matches!(provider, Provider::Claude | Provider::Codex | Provider::Pi) {
        return None;
    }
    let (columns, contents) = host.viewport(pane, false)?;
    let (x, y) = contents.cursor?.into_tuple();
    if contents.is_scrolled || y >= contents.viewport.len() {
        return None;
    }
    let rows = &contents.viewport;
    let separator = |row: &String| row.chars().count() == columns && row.chars().all(|c| c == '─');
    let (top, bottom, prefix) = match provider {
        Provider::Claude | Provider::Pi => {
            // While Pi works, its top border carries the status: `── ⠹ Working ───`.
            let labelled =
                |row: &String| provider == Provider::Pi && pi_status_border(row, columns);
            let top = rows[..y]
                .iter()
                .rposition(|row| separator(row) || labelled(row))?
                + 1;
            let bottom = y + 1 + rows[y + 1..].iter().position(separator)?;
            let prefix = if provider == Provider::Claude { 2 } else { 0 };
            if provider == Provider::Pi {
                // Pi has no prompt prefix. Its cyan borders distinguish the
                // editor from full-width rules typed into a multiline draft.
                let ansi = host.viewport(pane, true)?.1;
                let top_rule = ansi.viewport.get(top - 1)?;
                let bottom_rule = ansi.viewport.get(bottom)?;
                let cyan = "\x1b[38;5;6m";
                if !top_rule.starts_with(cyan)
                    || !bottom_rule.starts_with(cyan)
                    || (!pi_status_border(&rows[top - 1], columns) && bottom_rule != top_rule)
                {
                    return None;
                }
            }
            if provider == Provider::Claude
                && !rows[top].starts_with("❯\u{a0}")
                && !rows[top].starts_with("❯ ")
            {
                return None;
            }
            // Extra panels below the composer are not an editor footer.
            if rows[bottom + 1..]
                .iter()
                .filter(|row| !row.trim().is_empty())
                .count()
                > 2
            {
                return None;
            }
            (top, bottom, prefix)
        },
        Provider::Codex => {
            let top = rows[..=y].iter().rposition(|row| row.starts_with("› "))?;
            let is_footer = |row: &String| row.starts_with("  ") && row.contains(" · ");
            let bottom = y + 1 + rows[y + 1..].iter().position(is_footer)?;
            // Shift+Tab can leave the collaboration-mode footer above the
            // normal status row, occupying the editor's trailing blank row.
            let mode_footer = rows[bottom].trim_end().ends_with("Plan mode")
                || rows[bottom].trim_end().ends_with("Default mode");
            let mut footer = rows[bottom + 1..]
                .iter()
                .filter(|row| !row.trim().is_empty());
            let extra_footer = footer.next();
            // Codex 0.179 keeps a hint row under the status row; it changes with the draft.
            let hint_footer = extra_footer.is_some_and(|row| {
                row.starts_with("  ")
                    && (row.contains("? for shortcuts") || row.contains("tab to queue message"))
            });
            let two_row_mode = mode_footer && extra_footer.is_some_and(is_footer);
            if top == 0
                || !rows[top - 1].trim().is_empty()
                || (!two_row_mode && (bottom <= y + 1 || !rows[bottom - 1].trim().is_empty()))
                || (extra_footer.is_some() && !two_row_mode && !hint_footer)
                || footer.next().is_some()
                || rows[top + 1..bottom]
                    .iter()
                    .any(|row| !row.is_empty() && !row.starts_with("  "))
            {
                return None;
            }
            (top, bottom, 2)
        },
        _ => return None,
    };
    if (y == top && x < prefix) || rows[top..bottom].iter().any(separator) {
        return None;
    }
    // Only the editor and its validated footer belong to this composer.
    // Codex also renders remote image rows immediately above the blank row
    // preceding its prompt. Local images and pastes are inline editor text.
    let remote_image = provider == Provider::Codex
        && top.checked_sub(2).is_some_and(|row| {
            rows[row]
                .trim_end()
                .strip_prefix("  [Image #")
                .and_then(|label| label.strip_suffix(']'))
                .is_some_and(|number| {
                    !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
                })
        });
    let indicators = remote_image
        || rows[top..].iter().any(|row| {
            row.contains("[Image") || row.contains("[Pasted") || row.contains("[Attached")
        });
    // Captured Codex 0.160.x and Claude 2.1.289 placeholders are dim;
    // identically spelled typed drafts are not. Codex can style padding
    // after the hint, so a reset immediately after it is not required.
    let hint: String = rows[top].chars().skip(prefix).collect();
    let hint = hint.trim_end();
    let known_hint = match provider {
        Provider::Codex => hint == "Ask Codex to do anything",
        Provider::Claude => {
            (hint.starts_with("Try \"") && hint.ends_with('"'))
                || hint == "Press up to edit queued messages"
        },
        _ => false,
    };
    let placeholder = known_hint
        && host
            .viewport(pane, true)?
            .1
            .viewport
            .get(top)
            .is_some_and(|row| row.contains(&format!("\x1b[2m\x1b[23m{hint}")));
    let empty = !indicators
        && y == top
        && x == prefix
        && (rows[top].chars().skip(prefix).all(char::is_whitespace) || placeholder)
        && rows[top + 1..bottom]
            .iter()
            .all(|row| row.trim().is_empty());
    let mut before_cursor = String::new();
    for (index, row) in rows.iter().enumerate().take(y + 1).skip(top) {
        let row = if index < y {
            row.trim_end()
        } else {
            row.as_str()
        };
        let mut column = 0;
        for character in row.chars() {
            let width = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
            if index == y && column + width > x {
                break;
            }
            if column >= prefix {
                before_cursor.push(character);
            }
            column += width;
        }
    }
    Some(Composer {
        empty,
        before_cursor,
    })
}

/// How to clear the editor of an agent whose turn may be running.
pub enum BusyClear {
    /// The ordinary clear key, sent behind text that keeps the editor from being empty.
    ClearKey,
    /// Bytes that edit the draft and nothing else.
    Bytes(Vec<u8>),
    /// No safe input is known; the prompt joins the draft.
    Keep,
}

pub fn busy_clear(kind: &str) -> BusyClear {
    match Provider::for_kind(kind) {
        // Claude 2.1.354 interrupts its turn on Ctrl-C even while the editor holds text.
        // Ctrl-U and Ctrl-K kill the lines before and after the cursor, one per key, and do
        // nothing in an empty editor. It reads a burst of 128 control bytes as pasted text,
        // so a longer draft takes several of these writes.
        Provider::Claude => BusyClear::Bytes([[0x15; 16], [0x0b; 16]].concat()),
        Provider::Agy => BusyClear::Keep,
        _ => BusyClear::ClearKey,
    }
}

/// Whether the prompt editor is on screen and provably holds no text.
pub fn empty_composer(host: &impl AgentHost, pane: PaneId, kind: &str) -> bool {
    match Provider::for_kind(kind) {
        Provider::Muse => startup_composer(host, pane, kind, true),
        _ => draft_composer(host, pane, kind).is_some_and(|composer| composer.empty),
    }
}

/// Whether the prompt editor is on screen, with or without text.
pub fn visible_composer(host: &impl AgentHost, pane: PaneId, kind: &str) -> bool {
    match Provider::for_kind(kind) {
        Provider::Muse => startup_composer(host, pane, kind, false),
        _ => draft_composer(host, pane, kind).is_some(),
    }
}

pub fn startup_composer(
    host: &impl AgentHost,
    pane_id: PaneId,
    kind: &str,
    require_empty: bool,
) -> bool {
    let Some((columns, contents)) = host.viewport(pane_id, false) else {
        return false;
    };
    let Some((x, y)) = contents.cursor.map(|cursor| cursor.into_tuple()) else {
        return false;
    };
    if contents.is_scrolled || y >= contents.viewport.len() {
        return false;
    }
    let separator =
        |line: &String| line.chars().count() == columns && line.chars().all(|c| c == '─');
    if separator(&contents.viewport[y]) {
        return false;
    }
    let Some(top) = contents.viewport[..y].iter().rposition(separator) else {
        return false;
    };
    let Some(bottom) = contents.viewport[y + 1..]
        .iter()
        .position(separator)
        .map(|offset| y + 1 + offset)
    else {
        return false;
    };
    let input = &contents.viewport[top + 1..bottom];
    let Some(text) = input[0].strip_prefix(if kind == "agy" { '>' } else { '❯' }) else {
        return false;
    };
    if (!text.is_empty() && !text.starts_with(' ')) || (y == top + 1 && x < 2) {
        return false;
    }
    // On an empty line AGY sometimes paints the current mode after the cursor.
    let hint = kind == "agy"
        && ["Auto mode:", "Plan mode:", "Accept-edits mode:"]
            .iter()
            .any(|prefix| text.trim_start().starts_with(prefix));
    !require_empty
        || (y == top + 1
            && x == 2
            && (text.trim().is_empty() || hint)
            && input[1..].iter().all(|line| line.trim().is_empty()))
}
