//! The footer: what the keys do now, or a message.

use super::{
    clip_line, inline, terminal_width, wrap_inline, CommandPalette, CommandPaletteLayout,
    EntryKind, MdLine, MdStyle, PaletteError,
};

impl PaletteError {
    pub(super) fn reported(error: String) -> Self {
        Self::Message {
            text: error.clone(),
            reported: Some((error, None)),
        }
    }

    /// A number message states its limits whole or not at all, never a clipped number.
    fn number_line(bounds: &str, label: &str, width: usize) -> String {
        if terminal_width(bounds) > width {
            return "Invalid number · widen to see limits".into();
        }
        if bounds.is_empty() {
            return format!("Enter a whole number · {label}");
        }
        let prompt = format!("{bounds} · whole number");
        if terminal_width(&prompt) > width {
            return bounds.into();
        }
        format!("{prompt} · {label}")
    }
}

impl CommandPalette {
    /// The error or notice in at most `limit` lines. A long one shows whole until the next key,
    /// then keeps to the footer.
    pub(super) fn message_lines(&self, width: usize, limit: usize) -> Vec<MdLine> {
        let (line, error) = match (&self.frame.error, &self.frame.notice) {
            (Some(PaletteError::Number { bounds, label }), _) => {
                let line = PaletteError::number_line(bounds, label, width);
                return vec![clip_line(painted(inline(&line), true), width)];
            },
            (Some(PaletteError::Message { text, .. }), _) => (inline(text), true),
            (Some(PaletteError::Status { text, .. }), _) => (inline(text), false),
            (None, Some(notice)) => (inline(notice), false),
            (None, None) => return vec![],
        };
        let line = painted(line, error);
        if !self.frame.message_unread || limit <= 1 || terminal_width(&line.text) <= width {
            return vec![clip_line(line, width)];
        }
        let mut lines = wrap_inline(&line, width);
        if lines.len() > limit {
            lines.truncate(limit);
            if let Some(last) = lines.last_mut() {
                last.text.push_str(&" ".repeat(width));
            }
        }
        lines
            .into_iter()
            .map(|line| clip_line(line, width))
            .collect()
    }

    /// What the keys do now. The least important hints go first when the row is narrow, and
    /// Esc stays.
    pub(super) fn footer_help(&self, layout: &CommandPaletteLayout, width: usize) -> String {
        if self.frame.busy {
            return [
                "Working…  Esc stops waiting",
                "Esc stops waiting",
                "Working…",
            ]
            .into_iter()
            .find(|hint| terminal_width(hint) <= width)
            .unwrap_or("…")
            .into();
        }
        let form = self.frame.form();
        if form.is_some_and(|form| form.capturing) {
            return fit_hints(&[], "Esc Cancel", width);
        }
        let mut hints = match form {
            Some(form) => {
                let mut hints = form.hints();
                // Nothing else says that more fields and the buttons are further down.
                if form.rows() > layout.options_rows {
                    hints.insert(0, format!("{}/{}", form.selected + 1, form.rows()));
                }
                hints
            },
            None if self.frame.text().is_some() => text_hints(layout),
            None => self.list_hints(layout),
        };
        let help_overflows = layout.help_total > layout.help_lines.len();
        let description_overflows = layout.description_total > layout.description_lines.len();
        if help_overflows {
            hints.push("PgUp/PgDn Scroll".into());
        }
        if description_overflows {
            let keys = if form.is_some() && !help_overflows {
                "PgUp/PgDn"
            } else {
                "Alt+PgUp/PgDn"
            };
            hints.push(format!(
                "{keys} Description {}–{}/{}",
                layout.description_offset + 1,
                layout.description_offset + layout.description_lines.len(),
                layout.description_total
            ));
        }
        if self.has_visible_focus_marker(layout) {
            hints.push("⌖ focused pane".into());
        }
        let previewing = self.theme_picker() && form.is_some();
        let esc = if self.is_root() || self.is_first_page() || previewing {
            "Esc Close"
        } else {
            "Esc Back"
        };
        fit_hints(&hints, esc, width)
    }

    fn list_hints(&self, layout: &CommandPaletteLayout) -> Vec<String> {
        const SEARCHING: &str = "Searching…";
        let mut hints: Vec<String> = Vec::new();
        // An empty list says itself that it loads.
        let empty = self.frame.matches.is_empty();
        let awaiting = !empty && self.awaiting_source_selection();
        if self.selection_required() && !empty {
            hints.push("Selection is gone · Select again".into());
        } else if awaiting {
            hints.push(SEARCHING.into());
        }
        if let Some((place, count)) = layout.list_position {
            hints.push(match place {
                Some(place) => format!("{place}/{count}"),
                None => format!("{count} items"),
            });
        }
        if self.is_unsearched_root() {
            hints.push("Type to search".into());
        } else if let Some(entry) = self
            .selected_entry()
            .filter(|entry| !self.awaiting_source_selection() && !self.is_status(&entry.id))
        {
            if entry.kind == EntryKind::Agent {
                hints.push("Enter Info".into());
                hints.push("Ctrl+Enter Focus".into());
            } else {
                hints.push("Enter Choose".into());
            }
        }
        if !empty {
            hints.push(if self.theme_picker() {
                "↑↓ Preview".into()
            } else {
                "↑↓ Select".into()
            });
        }
        if layout.list_position.is_some() {
            hints.push("PgUp/PgDn Page".into());
        }
        if self.is_root() && self.frame.pending && !awaiting && !empty && !self.query().is_empty() {
            hints.push(SEARCHING.into());
        }
        hints
    }
}

fn text_hints(layout: &CommandPaletteLayout) -> Vec<String> {
    if layout.text_total <= layout.text_lines.len() {
        return vec![];
    }
    vec![
        format!(
            "{}–{}/{}",
            layout.text_offset + 1,
            layout.text_offset + layout.text_lines.len(),
            layout.text_total
        ),
        "↑↓ Scroll".into(),
        "PgUp/PgDn Page".into(),
        "Home/End".into(),
    ]
}

/// As many of `hints` as fit before `esc`.
pub(super) fn fit_hints(hints: &[String], esc: &str, width: usize) -> String {
    (0..=hints.len())
        .rev()
        .map(|kept| {
            let mut parts: Vec<_> = hints[..kept].iter().map(String::as_str).collect();
            parts.push(esc);
            parts.join("  ")
        })
        .find(|line| terminal_width(line) <= width)
        .unwrap_or_else(|| "Esc".into())
}

fn painted(mut line: MdLine, error: bool) -> MdLine {
    line.styles
        .resize(line.text.chars().count(), MdStyle::default());
    for style in &mut line.styles {
        style.error |= error;
    }
    line
}
