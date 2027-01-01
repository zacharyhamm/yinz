use super::{claude_prompt_text, pi_prompt_text, AgentHook, AgentInput, Cow};

/// Built-in prompt behavior. Kinds in records and messages stay strings.
#[derive(Clone, Copy, PartialEq, Eq, strum_macros::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
    Agy,
    Pi,
    Muse,
    /// Any kind without built-in prompt support, including Cursor and plugin providers.
    Other,
}

impl Provider {
    pub fn for_kind(kind: &str) -> Self {
        kind.parse().unwrap_or(Self::Other)
    }

    pub fn reports_before_conversation(self) -> bool {
        match self {
            Self::Muse | Self::Agy => true,
            Self::Claude | Self::Codex | Self::Pi | Self::Other => false,
        }
    }

    pub fn identifies_turn_by_prompt_id(self) -> bool {
        match self {
            Self::Claude | Self::Agy => true,
            Self::Codex | Self::Pi | Self::Muse | Self::Other => false,
        }
    }

    pub fn turn_key<T>(self, turn: T, prompt: T) -> T {
        if self.identifies_turn_by_prompt_id() {
            prompt
        } else {
            turn
        }
    }

    /// AGY identifies a turn by prompt ID but fences closeout with the turn ID.
    pub fn closeout_id<T>(self, turn: T, prompt: T) -> T {
        match self {
            Self::Claude => prompt,
            Self::Codex | Self::Agy | Self::Pi | Self::Muse | Self::Other => turn,
        }
    }

    pub fn incomplete_stop(self, hook: &AgentHook) -> bool {
        hook.hook_event_name() == "Stop"
            && match self {
                Self::Claude => {
                    hook.claude()
                        .and_then(|claude| claude.turn_complete.value())
                        != Some(true)
                        && !hook.is_claude_interruption()
                },
                Self::Agy => hook.agy().and_then(|agy| agy.turn_complete.value()) != Some(true),
                Self::Codex | Self::Pi | Self::Muse | Self::Other => false,
            }
    }

    pub fn web_command(self, text: &str) -> bool {
        text.trim_start().starts_with('/')
            || match self {
                Self::Claude => claude_prompt_text(text).trim_start().starts_with('/'),
                Self::Pi => pi_prompt_text(text).starts_with('/'),
                Self::Codex | Self::Agy | Self::Muse | Self::Other => false,
            }
    }

    pub fn trimmed(self, text: &str) -> &str {
        match self {
            Self::Pi => pi_prompt_text(text),
            Self::Claude | Self::Codex | Self::Agy | Self::Muse | Self::Other => text.trim(),
        }
    }

    pub fn normalize(self, prompt: String) -> String {
        match self {
            Self::Claude => claude_prompt_text(&prompt).into_owned(),
            Self::Codex | Self::Agy | Self::Pi | Self::Muse | Self::Other => prompt,
        }
    }

    /// Whether the prompt editor stays usable while a turn runs, so Enter steers the turn or
    /// queues the text. Checked with Claude 2.1, Codex 0.179, Pi 1.0, Muse 1.5 and agy 1.6.
    /// Plugin providers declare this capability in their input settings.
    pub fn accepts_input_while_busy(self) -> bool {
        match self {
            Self::Claude | Self::Codex | Self::Agy | Self::Pi | Self::Muse => true,
            Self::Other => false,
        }
    }

    pub fn default_submit_delay_ms(self) -> u64 {
        match self {
            Self::Claude => 500,
            Self::Codex | Self::Agy | Self::Pi | Self::Muse | Self::Other => 100,
        }
    }

    /// Whether text without a paste is only typed. A plugin agent has such text only for its
    /// declared reset command.
    pub fn type_empty_paste(self) -> bool {
        match self {
            Self::Codex | Self::Pi | Self::Other => true,
            Self::Claude | Self::Agy | Self::Muse => false,
        }
    }

    pub(super) fn supports_builtin_prompt(self) -> bool {
        match self {
            Self::Claude | Self::Codex | Self::Agy | Self::Pi | Self::Muse => true,
            Self::Other => false,
        }
    }

    pub(super) fn is_conversation_reset(self, input: Option<&AgentInput>, prompt: &str) -> bool {
        let builtin = match self {
            Self::Claude => prompt == "/clear",
            Self::Codex | Self::Pi => prompt == "/new",
            Self::Agy | Self::Muse | Self::Other => false,
        };
        builtin || input.is_some_and(|input| input.is_reset(prompt))
    }

    pub(super) fn command_text(self, text: &str) -> Cow<'_, str> {
        match self {
            Self::Claude => claude_prompt_text(text),
            Self::Codex | Self::Agy | Self::Pi | Self::Muse | Self::Other => Cow::Borrowed(text),
        }
    }

    pub(super) fn is_command(self, input: Option<&AgentInput>, prompt: &str) -> bool {
        if self.is_conversation_reset(input, prompt) {
            return false;
        }
        let text = self.command_text(prompt);
        let (text, bang) = match self {
            Self::Claude => (text.trim_start(), true),
            Self::Pi => (pi_prompt_text(&text), true),
            Self::Codex | Self::Agy | Self::Muse | Self::Other => (text.trim_start(), false),
        };
        if let Some(input) = input {
            return input.is_command_prompt(text);
        }
        text.starts_with('/') || (bang && text.starts_with('!'))
    }

    pub(super) fn needs_paste_lead_in(self, prompt: &str) -> bool {
        match self {
            Self::Claude => {
                !prompt.starts_with(['/', '!', '#'])
                    && (prompt.trim().contains('\n') || prompt.len() >= 500)
            },
            Self::Codex | Self::Agy | Self::Pi | Self::Muse | Self::Other => false,
        }
    }

    pub(super) fn supports_web_slash_input(self) -> bool {
        match self {
            Self::Claude | Self::Codex | Self::Pi => true,
            Self::Agy | Self::Muse | Self::Other => false,
        }
    }

    pub fn supports_draft_clear(self) -> bool {
        match self {
            Self::Claude | Self::Codex | Self::Pi => true,
            Self::Agy | Self::Muse | Self::Other => false,
        }
    }
}
