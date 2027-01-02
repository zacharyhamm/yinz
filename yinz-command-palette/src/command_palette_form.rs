//! Forms and confirmations: their rows, keys, clicks and help.

use super::{append, clip_line, inline, terminal_width, wrap_inline, PaletteError, RowContent};
use nucleo_matcher::{
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
    Matcher, Utf32Str,
};
use yinz_tile_markdown::{self as md, MdLine, MdStyle, Options};
use yinz_types::command_palette::InputOptions;
use yinz_types::keys::{BareKey, KeyModifier, KeyWithModifier};
use yinz_types::text_input::viewport::{column_to_cursor, take_columns, viewport};
use yinz_types::text_input::TextInput;

/// A choice with more options than this shows which one is selected.
const COUNTED_OPTIONS: usize = 3;
/// A choice with more options than this says that typing finds one.
const SEARCHED_OPTIONS: usize = 5;

pub enum FieldValue {
    Text(TextInput),
    Choice {
        options: Vec<String>,
        selected: usize,
    },
}

pub struct Field {
    pub input_options: Option<InputOptions>,
    pub label: String,
    pub value: FieldValue,
    /// The value the form opened with.
    initial: String,
}

impl Field {
    pub fn text(label: &str, value: &str) -> Self {
        Self {
            input_options: None,
            label: label.into(),
            value: FieldValue::Text(TextInput::new(value.into())),
            initial: value.into(),
        }
    }

    /// A text field with a kind, help and limits.
    pub fn input(label: &str, value: &str, options: InputOptions) -> Self {
        Self {
            input_options: Some(options),
            ..Self::text(label, value)
        }
    }

    pub fn choice<S: AsRef<str>>(label: &str, options: &[S]) -> Self {
        Self::choice_of(label, options, None)
    }

    /// A choice that opens at `initial`, or at the first option.
    pub fn choice_of<S: AsRef<str>>(label: &str, options: &[S], initial: Option<&str>) -> Self {
        let options: Vec<String> = options.iter().map(|s| s.as_ref().into()).collect();
        let selected = initial
            .and_then(|initial| options.iter().position(|option| option == initial))
            .unwrap_or(0);
        Self {
            input_options: None,
            label: label.into(),
            initial: options.get(selected).cloned().unwrap_or_default(),
            value: FieldValue::Choice { options, selected },
        }
    }

    pub(super) fn text_value(&self) -> String {
        match &self.value {
            FieldValue::Text(input) => input.get_text().into(),
            FieldValue::Choice { options, selected } => {
                options.get(*selected).cloned().unwrap_or_default()
            },
        }
    }

    /// Replace the value. A choice keeps its option unless `value` is one of them.
    pub(super) fn set_value(&mut self, value: &str) {
        match &mut self.value {
            FieldValue::Text(input) => *input = TextInput::new(value.into()),
            FieldValue::Choice { options, selected } => {
                if let Some(index) = options.iter().position(|option| option == value) {
                    *selected = index;
                }
            },
        }
    }

    fn is_kind(&self, kind: &str) -> bool {
        self.input_options
            .as_ref()
            .is_some_and(|options| options.kind == kind)
    }

    /// Keep the value editable even when the label is wider than the dialog.
    /// Reserve the full choice before clipping the label. Even the last cell can
    /// distinguish two options. Text needs room for the cursor as well.
    fn prompt(&self, width: usize) -> MdLine {
        let reserve = match &self.value {
            FieldValue::Choice { options, selected } => {
                4 + options.get(*selected).map_or(0, |s| terminal_width(s))
            },
            FieldValue::Text(input) => {
                1 + terminal_width(&take_columns(input.get_text(), 4)).min(3)
            },
        };
        let label_width = width.saturating_sub(reserve + 2);
        if label_width == 0 {
            return MdLine::blank();
        }
        let mut prompt = clip_line(inline(&self.label), label_width);
        append(&mut prompt, &MdLine::plain(": "));
        prompt
    }

    fn help_lines(&self, width: usize) -> Vec<MdLine> {
        let Some(options) = &self.input_options else {
            return vec![];
        };
        let render = |text: &str| {
            if text.trim().is_empty() {
                vec![]
            } else {
                md::render(text, width, Options::compact())
            }
        };
        let mut lines = render(&options.help);
        lines.extend(render(&options.error).into_iter().map(|mut line| {
            let error = MdStyle {
                error: true,
                ..MdStyle::default()
            };
            line.styles = vec![error; line.text.chars().count()];
            line
        }));
        lines
    }

    fn number_error(&self) -> Option<PaletteError> {
        let options = self
            .input_options
            .as_ref()
            .filter(|options| options.kind == "number")?;
        let valid = self.text_value().parse::<i64>().is_ok_and(|value| {
            options.minimum.is_none_or(|minimum| value >= minimum)
                && options.maximum.is_none_or(|maximum| value <= maximum)
        });
        (!valid).then(|| PaletteError::Number {
            bounds: match (options.minimum, options.maximum) {
                (Some(min), Some(max)) => format!("{min} to {max}"),
                (Some(min), None) => format!("At least {min}"),
                (None, Some(max)) => format!("At most {max}"),
                (None, None) => String::new(),
            },
            label: self.label.clone(),
        })
    }
}

/// An extra button, which gets the values of the fields as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormAction {
    pub id: String,
    pub label: String,
    pub description: String,
}

pub struct Form {
    pub id: String,
    pub title: String,
    pub fields: Vec<Field>,
    pub submit: String,
    pub confirmation: bool,
    pub actions: Vec<FormAction>,
    pub(super) selected: usize,
    /// What the user typed to find an option of the focused choice.
    search: TextInput,
    /// No option matches `search`.
    search_missed: bool,
    /// The next key becomes the value of the focused field.
    pub(super) capturing: bool,
    /// The focused key field has a new value, so Enter goes on instead of recording again.
    recorded: bool,
}

#[derive(Clone, Copy)]
enum FormRow<'a> {
    Field(&'a Field),
    Cancel,
    Submit,
    Action(&'a FormAction),
}

/// What a form makes of a key or a click.
pub(super) enum FormEvent {
    None,
    Back,
    Submit { id: String, values: Vec<String> },
    Invalid(PaletteError),
}

impl Form {
    pub fn new(
        id: String,
        title: String,
        fields: Vec<Field>,
        submit: &str,
        confirmation: bool,
    ) -> Self {
        Self {
            id,
            title,
            fields,
            submit: submit.into(),
            confirmation,
            actions: vec![],
            selected: 0,
            search: TextInput::default(),
            search_missed: false,
            capturing: false,
            recorded: false,
        }
    }

    pub(super) fn rows(&self) -> usize {
        self.fields.len() + 1 + usize::from(self.confirmation) + self.actions.len()
    }

    fn row(&self, index: usize) -> Option<FormRow<'_>> {
        if let Some(field) = self.fields.get(index) {
            return Some(FormRow::Field(field));
        }
        let button = index - self.fields.len();
        match button.checked_sub(usize::from(self.confirmation)) {
            None => Some(FormRow::Cancel),
            Some(0) => Some(FormRow::Submit),
            Some(action) => self.actions.get(action - 1).map(FormRow::Action),
        }
    }

    /// Fields and buttons are kept apart by a blank line where there is room for it.
    pub(super) fn has_gap(&self) -> bool {
        !self.fields.is_empty()
    }

    pub(super) fn line_of(&self, row: usize, gap: bool) -> usize {
        row + usize::from(gap && row >= self.fields.len())
    }

    pub(super) fn row_at(&self, line: usize, gap: bool) -> Option<usize> {
        let row = match line.cmp(&self.fields.len()) {
            std::cmp::Ordering::Less => line,
            std::cmp::Ordering::Equal if gap => return None,
            _ => line - usize::from(gap),
        };
        (row < self.rows()).then_some(row)
    }

    pub(super) fn values(&self) -> Vec<String> {
        self.fields.iter().map(Field::text_value).collect()
    }

    pub(super) fn edited(&self) -> bool {
        self.fields
            .iter()
            .any(|field| field.text_value() != field.initial)
    }

    /// The name of a button by the id it submits, for messages about it.
    pub(super) fn button_label(&self, id: &str) -> Option<&str> {
        self.actions
            .iter()
            .find(|action| action.id == id)
            .map(|action| action.label.as_str())
            .or_else(|| (self.id == id && self.confirmation).then_some(self.submit.as_str()))
    }

    /// The question of a confirmation and the help of the focused field, with the most lines
    /// that any field needs. A form with one field always shows its help. The key that a field
    /// waits for can be any key, so what the help says does not apply then.
    pub(super) fn help(&self, width: usize) -> (Vec<MdLine>, usize) {
        let mut lines = if self.confirmation {
            wrap_inline(&inline(&self.title), width)
        } else {
            vec![]
        };
        let shown = if self.fields.len() == 1 {
            0
        } else {
            self.selected
        };
        let mut tallest = 0;
        let mut focused = vec![];
        for (index, field) in self.fields.iter().enumerate() {
            let help = field.help_lines(width);
            tallest = tallest.max(help.len());
            if index == shown && !self.capturing {
                focused = help;
            }
        }
        let height = lines.len() + tallest;
        lines.append(&mut focused);
        (lines, height)
    }

    fn focus(&mut self, row: usize) {
        self.capturing = false;
        self.clear_search();
        if self.selected != row {
            self.selected = row;
            self.recorded = false;
        }
    }

    /// Typing on a button goes to the field that `error` starts with, so a refused value can be
    /// corrected at once, or else to the only text field.
    fn resume_typing(&mut self, error: Option<&str>) {
        if self.selected < self.fields.len() {
            return;
        }
        if let Some(row) = error
            .and_then(|error| self.field_named_by(error))
            .or_else(|| self.only_text_field())
        {
            self.focus(row);
        }
    }

    /// The field whose label starts `error`, and the longest such label if there are several.
    fn field_named_by(&self, error: &str) -> Option<usize> {
        let error = inline(error).text;
        let labels = self.fields.iter().map(|field| inline(&field.label).text);
        labels
            .enumerate()
            .filter(|(_, label)| {
                let rest = error.strip_prefix(label.as_str());
                !label.is_empty()
                    && rest.is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
            })
            .max_by_key(|(_, label)| label.len())
            .map(|(row, _)| row)
    }

    fn only_text_field(&self) -> Option<usize> {
        let mut fields = self.fields.iter();
        let is_text = |field: &Field| matches!(field.value, FieldValue::Text(_));
        let row = fields.position(is_text)?;
        (!fields.any(is_text)).then_some(row)
    }

    fn clear_search(&mut self) {
        self.search = TextInput::default();
        self.search_missed = false;
    }

    /// Move the focus by `rows` without passing the first or last one.
    pub(super) fn scroll(&mut self, down: bool, rows: usize) {
        let row = if down {
            (self.selected + rows).min(self.rows() - 1)
        } else {
            self.selected.saturating_sub(rows)
        };
        self.focus(row);
    }

    /// Record `key` in the focused field if it waits for one. Esc leaves its value alone.
    pub(super) fn capture(&mut self, key: &KeyWithModifier) -> bool {
        if !self.capturing {
            return false;
        }
        self.capturing = false;
        if key.bare_key == BareKey::Esc && key.has_no_modifiers() {
            return true;
        }
        if let Some(Field {
            value: FieldValue::Text(input),
            ..
        }) = self.fields.get_mut(self.selected)
        {
            input.set_text(key.to_string());
            self.recorded = true;
        }
        true
    }

    /// `error` is the message on screen.
    pub(super) fn key(
        &mut self,
        key: KeyWithModifier,
        error: Option<&str>,
        matcher: &mut Matcher,
    ) -> FormEvent {
        let rows = self.rows();
        match key.bare_key {
            BareKey::Up => self.focus((self.selected + rows - 1) % rows),
            BareKey::Tab if key.has_modifiers(&[KeyModifier::Shift]) => {
                self.focus((self.selected + rows - 1) % rows)
            },
            BareKey::Down | BareKey::Tab => self.focus((self.selected + 1) % rows),
            BareKey::Enter => return self.enter(&key),
            BareKey::F(2)
                if self
                    .fields
                    .get(self.selected)
                    .is_some_and(|field| field.is_kind("key")) =>
            {
                self.capturing = true
            },
            _ => self.edit(key, error, matcher),
        }
        FormEvent::None
    }

    fn enter(&mut self, key: &KeyWithModifier) -> FormEvent {
        let recorded = self.recorded;
        let selected = self.selected;
        if let Some(field) = self.fields.get_mut(selected) {
            if field.is_kind("multiline")
                && key.has_only_modifiers(&[KeyModifier::Shift])
                && let FieldValue::Text(input) = &mut field.value
            {
                input.insert_text("\n");
            } else if field.is_kind("key") && !recorded {
                self.capturing = true;
            } else {
                self.focus(selected + 1);
            }
            return FormEvent::None;
        }
        self.activate()
    }

    /// Do what the focused button does.
    fn activate(&mut self) -> FormEvent {
        let id = match self.row(self.selected) {
            Some(FormRow::Cancel) => return FormEvent::Back,
            Some(FormRow::Submit) => {
                let invalid = self
                    .fields
                    .iter()
                    .enumerate()
                    .find_map(|(row, field)| Some((row, field.number_error()?)));
                if let Some((row, error)) = invalid {
                    self.focus(row);
                    return FormEvent::Invalid(error);
                }
                self.id.clone()
            },
            Some(FormRow::Action(action)) => action.id.clone(),
            Some(FormRow::Field(_)) | None => return FormEvent::None,
        };
        FormEvent::Submit {
            id,
            values: self.values(),
        }
    }

    fn edit(&mut self, key: KeyWithModifier, error: Option<&str>, matcher: &mut Matcher) {
        if matches!(
            key.bare_key,
            BareKey::Char(_) | BareKey::Backspace | BareKey::Delete
        ) {
            self.resume_typing(error);
        }
        let Some(field) = self.fields.get_mut(self.selected) else {
            return;
        };
        match &mut field.value {
            FieldValue::Text(input) => {
                let before = input.get_text().to_owned();
                input.handle_key(key);
                self.recorded |= input.get_text() != before;
            },
            FieldValue::Choice { options, .. } if options.is_empty() => {},
            FieldValue::Choice { options, selected } => match key.bare_key {
                BareKey::Left => self.cycle(false),
                BareKey::Right => self.cycle(true),
                BareKey::Char(' ') if self.search.is_empty() => self.cycle(true),
                BareKey::Backspace if self.search.is_empty() => {},
                BareKey::Char(_) | BareKey::Backspace => {
                    self.search.handle_key(key);
                    let found = best_option(options, self.search.get_text(), matcher);
                    self.search_missed = found.is_none() && !self.search.is_empty();
                    if let Some(found) = found {
                        *selected = found;
                    }
                },
                _ => {},
            },
        }
    }

    fn cycle(&mut self, forward: bool) {
        self.clear_search();
        if let Some(Field {
            value: FieldValue::Choice { options, selected },
            ..
        }) = self.fields.get_mut(self.selected)
            && !options.is_empty()
        {
            let step = if forward { 1 } else { options.len() - 1 };
            *selected = (*selected + step) % options.len();
        }
    }

    pub(super) fn insert_text(&mut self, text: &str, error: Option<&str>) -> FormEvent {
        if self.capturing {
            return FormEvent::None;
        }
        self.resume_typing(error);
        let Some(field) = self.fields.get_mut(self.selected) else {
            return FormEvent::None;
        };
        let lines = field.is_kind("multiline") || field.is_kind("text");
        if let FieldValue::Text(input) = &mut field.value {
            if lines {
                input.insert_text(text);
            } else {
                let text = text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix(['\r', '\n']))
                    .unwrap_or(text);
                if text.contains(['\r', '\n', '\u{2028}', '\u{2029}']) {
                    return FormEvent::Invalid(PaletteError::reported(
                        "Paste a single line.".into(),
                    ));
                }
                input.insert_text(&super::one_line(text));
            }
            self.recorded = true;
        }
        FormEvent::None
    }

    /// The cursor that decides which part of a long value shows: the end where the user types,
    /// and the start in every other field.
    fn window_cursor(&self, row: usize, input: &TextInput) -> usize {
        if row == self.selected {
            input.get_cursor_position()
        } else {
            0
        }
    }

    /// The column of the text cursor in the focused row.
    pub(super) fn cursor(&self, width: usize) -> Option<usize> {
        let field = self.fields.get(self.selected)?;
        let FieldValue::Text(input) = &field.value else {
            return None;
        };
        (!self.capturing).then(|| {
            // The palette lays out styled labels one character at a time. A joined emoji
            // can therefore occupy more columns here than in a plain string.
            let start = terminal_width(&field.prompt(width).text);
            start
                + viewport(
                    "",
                    input.get_text(),
                    input.get_cursor_position(),
                    width.saturating_sub(start),
                )
                .1
        })
    }

    /// Whether a press at column `x` acts at once instead of starting a text selection.
    pub(super) fn mouse_control(&self, row: usize, x: usize, width: usize) -> bool {
        self.fields.get(row).is_some_and(|field| {
            let start = terminal_width(&field.prompt(width).text);
            match &field.value {
                FieldValue::Text(_) => x >= start,
                FieldValue::Choice { .. } => {
                    (start..start + terminal_width(&field.text_value()) + 4).contains(&x)
                },
            }
        })
    }

    pub(super) fn click(&mut self, row: usize, x: usize, width: usize) -> FormEvent {
        let Some(field) = self.fields.get(row) else {
            self.focus(row);
            return self.activate();
        };
        let prompt = field.prompt(width).text;
        let start = terminal_width(&prompt);
        let shown = match &field.value {
            FieldValue::Text(input) => {
                let cursor = column_to_cursor(
                    "",
                    input.get_text(),
                    self.window_cursor(row, input),
                    width.saturating_sub(start),
                    x.saturating_sub(start),
                );
                self.focus(row);
                if x >= start
                    && let Some(Field {
                        value: FieldValue::Text(input),
                        ..
                    }) = self.fields.get_mut(row)
                {
                    input.move_to_position(cursor);
                }
                return FormEvent::None;
            },
            FieldValue::Choice { .. } => {
                terminal_width(&choice_value(&field.text_value(), start, width))
            },
        };
        self.focus(row);
        // The arrows and the space beside each of them.
        if (start..start + 2).contains(&x) {
            self.cycle(false);
        } else if (start + shown + 2..start + shown + 4).contains(&x) {
            self.cycle(true);
        }
        FormEvent::None
    }

    pub(super) fn row_content(&self, row: usize, width: usize) -> RowContent {
        let line = match self.row(row) {
            None => MdLine::blank(),
            Some(FormRow::Cancel) => button("Cancel", "", width),
            Some(FormRow::Submit) => button(&self.submit, "", width),
            Some(FormRow::Action(action)) => button(&action.label, &action.description, width),
            Some(FormRow::Field(field)) => self.field_line(row, field, width),
        };
        RowContent::markdown(clip_line(line, width)).selected(row == self.selected)
    }

    fn field_line(&self, row: usize, field: &Field, width: usize) -> MdLine {
        let focused = row == self.selected;
        let mut line = field.prompt(width);
        let start = terminal_width(&line.text);
        match &field.value {
            FieldValue::Text(_) if focused && self.capturing => {
                append(&mut line, &MdLine::plain("Press the new key…"));
            },
            FieldValue::Text(input) if focused => {
                let text = show_breaks(input.get_text());
                let cursor = self.window_cursor(row, input);
                line.text
                    .push_str(&viewport("", &text, cursor, width.saturating_sub(start)).0);
                dim_breaks(&mut line);
            },
            FieldValue::Text(input) => {
                // One cell too many makes the row clip with an ellipsis.
                let text = take_columns(&show_breaks(input.get_text()), width + 1);
                append(&mut line, &MdLine::plain(text));
                dim_breaks(&mut line);
            },
            FieldValue::Choice { options, selected } => {
                let value = choice_value(&field.text_value(), start, width);
                append(&mut line, &MdLine::plain(format!("‹ {value} ›")));
                let mut notes = vec![];
                if options.len() > COUNTED_OPTIONS {
                    notes.push(format!("{} of {}", selected + 1, options.len()));
                }
                if focused && !self.search.is_empty() {
                    let result = if self.search_missed {
                        "no match"
                    } else {
                        "search"
                    };
                    notes.push(format!("{result}: {}", self.search.get_text()));
                }
                for note in notes {
                    let note = dim(&format!("  {note}"));
                    if terminal_width(&line.text) + terminal_width(&note.text) <= width {
                        append(&mut line, &note);
                    }
                }
            },
        }
        line
    }

    /// What the keys do for the focused row, most important first.
    pub(super) fn hints(&self) -> Vec<String> {
        let mut hints = match self.row(self.selected) {
            Some(FormRow::Cancel) => vec!["Enter Cancel".to_owned()],
            Some(FormRow::Submit) => vec![button_hint(&self.submit)],
            Some(FormRow::Action(action)) => vec![button_hint(&action.label)],
            Some(FormRow::Field(field)) => match &field.value {
                FieldValue::Choice { options, .. } => {
                    let mut hints = vec!["Enter Next".to_owned(), "←→ Change".to_owned()];
                    if options.len() > SEARCHED_OPTIONS {
                        hints.push("Type to find".into());
                    }
                    hints
                },
                FieldValue::Text(_) if field.is_kind("key") => {
                    if self.recorded {
                        vec!["Enter Next".into(), "F2 Record key".into()]
                    } else {
                        vec!["Enter/F2 Record key".into()]
                    }
                },
                FieldValue::Text(_) if field.is_kind("multiline") => {
                    vec!["Enter Next".into(), "Shift+Enter New line".into()]
                },
                FieldValue::Text(_) => vec!["Enter Next".into()],
            },
            None => vec![],
        };
        if self.rows() > 1 {
            hints.push("↑↓ Move".into());
        }
        hints
    }
}

/// The option that matches `query` best, the first of them on a tie. One that is or starts with
/// the query comes first, so that a name inside a longer one can be typed.
fn best_option(options: &[String], query: &str, matcher: &mut Matcher) -> Option<usize> {
    if query.trim().is_empty() {
        return None;
    }
    let pattern = Pattern::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let typed = query.trim().to_lowercase();
    let mut buffer = Vec::new();
    options
        .iter()
        .enumerate()
        .filter_map(|(index, option)| {
            pattern
                .score(Utf32Str::new(option, &mut buffer), matcher)
                .map(|score| {
                    let option = option.to_lowercase();
                    let rank = (option == typed, option.starts_with(&typed), score);
                    (rank, std::cmp::Reverse(index))
                })
        })
        .max()
        .map(|(_, std::cmp::Reverse(index))| index)
}

/// A choice's value, cut so that both arrows stay in a row of `width` cells.
fn choice_value(value: &str, start: usize, width: usize) -> String {
    let available = width.saturating_sub(start + 4);
    if available == 0 {
        return value.into();
    }
    clip_line(MdLine::plain(value), available).text
}

fn button(label: &str, description: &str, width: usize) -> MdLine {
    let label = inline(label);
    // A row too narrow for the brackets still shows the name whole.
    if (width.saturating_sub(4) + 1..=width).contains(&terminal_width(&label.text)) {
        return label;
    }
    let mut line = MdLine::plain("[ ");
    append(&mut line, &clip_line(label, width.saturating_sub(4)));
    append(&mut line, &MdLine::plain(" ]"));
    // A few letters of a description say nothing.
    if !description.trim().is_empty() && terminal_width(&line.text) + 8 <= width {
        append(&mut line, &dim(&format!("  {}", inline(description).text)));
    }
    line
}

fn button_hint(label: &str) -> String {
    let label = inline(label).text;
    format!("Enter {}", label.trim_end_matches(['…', ' ']))
}

pub(super) fn dim(text: &str) -> MdLine {
    let style = MdStyle {
        dim: true,
        ..MdStyle::default()
    };
    MdLine {
        text: text.into(),
        styles: vec![style; text.chars().count()],
    }
}

/// What stands for a line break in a field of one row.
const LINE_BREAK: char = '↵';

/// `text` for a single row, with every line break visible. A break stays one character, so
/// cursor positions keep their meaning.
pub(super) fn show_breaks(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' { LINE_BREAK } else { c })
        .collect()
}

fn dim_breaks(line: &mut MdLine) {
    let count = line.text.chars().count();
    line.styles.resize(count, MdStyle::default());
    for (style, c) in line.styles.iter_mut().zip(line.text.chars()) {
        style.dim |= c == LINE_BREAK;
    }
}
