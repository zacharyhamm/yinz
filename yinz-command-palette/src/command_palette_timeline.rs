//! Navigation and context for the loaded part of a conversation.
use super::*;

impl AgentView {
    /// Printable shortcuts belong to the controls around the editors. A query
    /// or draft must always be able to contain the same characters literally.
    pub(super) fn shortcut(&mut self, key: &KeyWithModifier) -> Option<Outcome> {
        if self.focus == Focus::Prompt || (self.focus == Focus::Search && self.search_expanded) {
            return None;
        }
        if key.bare_key == BareKey::Enter && key.has_only_modifiers(&[KeyModifier::Ctrl]) {
            return Some(self.action_shortcut("history-focus"));
        }
        if key.is_key_without_modifier(BareKey::Char('?'))
            || (matches!(key.bare_key, BareKey::Char('/' | '?'))
                && key.has_only_modifiers(&[KeyModifier::Shift]))
        {
            self.reader("Agent keys".into(), self.key_sheet(), String::new());
            return Some(Outcome::None);
        }
        if !key.has_no_modifiers() {
            return None;
        }
        match key.bare_key {
            BareKey::Char('/') => {
                self.focus = Focus::Search;
                self.search_expanded = true;
            },
            BareKey::Char('p') if self.prompt_available => self.focus = Focus::Prompt,
            BareKey::Char('d') => return Some(self.action_shortcut("history-details")),
            BareKey::Char(ch @ ('[' | ']')) => {
                let next = if ch == '[' {
                    self.events
                        .iter()
                        .take(self.selected)
                        .rposition(|e| e.data.kind == "prompt")
                } else {
                    self.events
                        .iter()
                        .enumerate()
                        .skip(self.selected + 1)
                        .find(|(_, e)| e.data.kind == "prompt")
                        .map(|(i, _)| i)
                };
                if let Some(next) = next {
                    self.focus = Focus::Messages;
                    self.selected = next;
                    self.following = false;
                    self.reveal = true;
                }
            },
            BareKey::Char('j' | 'k')
            | BareKey::Up
            | BareKey::Down
            | BareKey::Home
            | BareKey::End
            | BareKey::PageUp
            | BareKey::PageDown
                if self.focus == Focus::Search =>
            {
                self.focus = Focus::Messages;
                return None; // Apply the key to the timeline immediately.
            },
            _ => return None,
        }
        Some(Outcome::None)
    }

    fn action_shortcut(&mut self, id: &str) -> Outcome {
        self.actions
            .iter()
            .position(|a| a.id == id)
            .map_or(Outcome::None, |index| self.activate_action(index))
    }

    fn key_sheet(&self) -> String {
        let mut sections = vec![
            "**Tab / Shift+Tab**  Move between controls. Shortcuts below apply outside text fields.",
            "**/**  Search this run. Enter moves to results. Esc clears the search.",
            "**Buttons**  Arrows move between actions. Enter or Space runs the selected action, including Resume.",
            "**Collapsed Search or Messages**  ↑ ↓ or k j select an event. Enter on collapsed Search opens search. In Messages, Enter opens the selection. Use / inside a reader to find text.",
            "**[ and ]**  Jump to the previous or next prompt among loaded events.",
            "**Home / End**  From collapsed Search or Messages, select the first or last event. End follows on the latest live page. On buttons, select the first or last action.",
            "**PgUp / PgDn**  Scroll from collapsed Search or Messages. Use the buttons below the timeline to load more history.",
        ];
        if self.actions.iter().any(|a| a.id == "history-details") {
            sections.push("**d**  Inspect session details.");
        }
        if self.actions.iter().any(|a| a.id == "history-focus") {
            sections.push("**Ctrl+Enter**  Leave the palette and focus the live pane.");
        }
        if self.prompt_available {
            sections.push("**p**  Compose a prompt. Ctrl+r recalls a past prompt. Shift+Enter or Alt+Enter inserts a new line.");
            sections.push(if self.draft_only() {
                "Draft only. No conversation ID is available."
            } else {
                "Plain Enter sends and can replace the agent’s draft."
            });
        }
        sections.join("\n\n")
    }

    fn draft_only(&self) -> bool {
        self.header.live.as_ref().is_some_and(|pane| {
            pane.process
                .agent
                .as_ref()
                .and_then(|agent| agent.session_id.as_deref())
                .is_none_or(str::is_empty)
        })
    }

    pub(super) fn timeline_footer(&self, width: usize) -> MdLine {
        let mut hints = match self.focus {
            Focus::Prompt if self.draft_only() => {
                vec!["Draft only", "No conversation ID", "Tab Next"]
            },
            Focus::Prompt => vec![
                "Enter Send",
                "Shift+Enter New line",
                "Ctrl+r Recall",
                "Tab Next",
            ],
            Focus::Action(_) => vec!["Enter Choose", "←/→ Move", "? Keys", "Tab Next"],
            Focus::Search if self.search_expanded => vec!["Enter Results", "Tab Next"],
            Focus::Search => vec!["Enter Search", "↓ Messages", "? Keys"],
            Focus::Messages if self.events.is_empty() => vec!["/ Search", "? Keys", "Tab Next"],
            Focus::Messages => vec![
                if self.searching {
                    "Enter Context"
                } else {
                    "Enter Read"
                },
                "j/k Move",
                "? Keys",
                "[ ] Prompts",
            ],
        };
        if matches!(self.focus, Focus::Messages | Focus::Search)
            && !(self.focus == Focus::Search && self.search_expanded)
        {
            if self.prompt_available {
                hints.push("p Prompt");
            }
            if self.actions.iter().any(|a| a.id == "history-focus") {
                hints.push("Ctrl+Enter Focus");
            }
        }
        let esc = if self.search_expanded {
            "Esc Clear search"
        } else {
            "Esc Back"
        };
        if width < 36 && hints.contains(&"? Keys") {
            return dim(footer::fit_hints(
                &["? Keys".into(), hints[0].into()],
                "Esc",
                width,
            ));
        }
        let hints: Vec<_> = hints.into_iter().map(str::to_owned).collect();
        dim(footer::fit_hints(&hints, esc, width))
    }

    pub(super) fn timeline_rule(&self, width: usize) -> MdLine {
        let event = self.events.get(self.selected);
        if self.target_lost && (event.is_none() || width < "Offline".width()) {
            return dim(fit(&format!("{OFFLINE} "), width, '─'));
        }
        let Some(event) = event else {
            return dim("─".repeat(width));
        };
        let count = self.events.len();
        let position = format!("{}/{count}", self.selected + 1);
        let mut parts = vec![];
        if self.target_lost {
            parts.push("Offline");
            parts.push("Retrying");
        } else if self.searching {
            parts.push("Results");
        } else if self.header.live.is_some() && self.header.pinned {
            parts.push("Paused");
            if self
                .actions
                .iter()
                .any(|action| action.id.ends_with(":latest"))
            {
                parts.push("Use Latest");
            }
        } else if self.header.live.is_some() && self.newest {
            parts.push(if self.following {
                "Following"
            } else {
                "Paused"
            });
        }
        parts.push(&position);
        if !self.following && self.focus == Focus::Messages {
            parts.push("End ↓");
        }
        parts.push(&event.data.kind);
        if !event.data.time.is_empty() {
            parts.push(&event.data.time);
        }
        let mut text = String::new();
        for part in parts {
            let gap = if text.is_empty() { "" } else { " · " };
            if text.width() + gap.width() + part.width() > width {
                break;
            }
            text.push_str(gap);
            text.push_str(part);
        }
        let remaining = width.saturating_sub(text.width());
        if remaining > 1 {
            text.push(' ');
            text.push_str(&"─".repeat(remaining - 1));
        }
        dim(text)
    }
}
