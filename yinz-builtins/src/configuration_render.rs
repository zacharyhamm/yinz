//! Layouts of the Configuration pane. Each returns the rows it was asked for and no more.

use crate::{
    common_ui::fill_line,
    configuration_ownership::{Choice, Exclusion},
    configuration_presets::Preset,
    configuration_rebind::{ModifierField, Modifiers, SUGGESTED_UNLOCK_KEYS},
};
use std::{collections::BTreeMap, ops::Range};
use yinz_plugin_sdk::{
    types::data::{KeyModifier, KeyWithModifier, ModeInfo},
    ui::{
        serialize_nested_list_with_coordinates, serialize_ribbon_with_coordinates,
        serialize_text_with_coordinates, take_columns,
        text::{sanitize, width, wrap},
        NestedListItem, RenderBuffer, Text,
    },
};

/// The modifiers in the order the editor lists them.
pub(crate) const MODIFIERS: [KeyModifier; 4] = [
    KeyModifier::Ctrl,
    KeyModifier::Alt,
    KeyModifier::Super,
    KeyModifier::Shift,
];
/// The presets screen always offers the presets with these leaders.
pub(crate) const PRESET_PRIMARY: KeyModifier = KeyModifier::Ctrl;
pub(crate) const PRESET_SECONDARY: KeyModifier = KeyModifier::Alt;

const FORM_WIDTH: usize = 70;

struct Canvas {
    out: String,
    rows: usize,
    columns: usize,
}

impl Canvas {
    fn new(rows: usize, columns: usize) -> Self {
        Self {
            out: String::new(),
            rows,
            columns,
        }
    }

    fn fits(&self, x: usize, y: usize) -> bool {
        x < self.columns && y < self.rows
    }

    fn text(&mut self, text: Text, x: usize, y: usize) {
        self.text_within(text, x, y, usize::MAX);
    }

    /// Draw one line in at most `columns`.
    fn text_within(&mut self, text: Text, x: usize, y: usize, columns: usize) {
        if !self.fits(x, y) {
            return;
        }
        let content = take_columns(text.content(), columns.min(self.columns - x));
        let columns = width(&content);
        if columns > 0 {
            self.out.push_str(&serialize_text_with_coordinates(
                &text.with_content(content),
                x,
                y,
                Some(columns),
                None,
            ));
        }
    }

    /// Draw list items in `columns`, or less at the edge of the pane.
    fn list(&mut self, mut items: Vec<NestedListItem>, x: usize, y: usize, columns: usize) {
        if !self.fits(x, y) {
            return;
        }
        items.truncate(self.rows - y);
        let columns = Some(columns.min(self.columns - x));
        self.out.push_str(&serialize_nested_list_with_coordinates(
            items, x, y, columns, None,
        ));
    }

    fn ribbon(&mut self, label: &str, selected: bool, x: usize) {
        // The host pads a ribbon with one column on each side.
        if x + 2 >= self.columns || self.rows == 0 {
            return;
        }
        let text = Text::new(take_columns(label, self.columns - x - 2));
        let text = if selected { text.selected() } else { text };
        self.out
            .push_str(&serialize_ribbon_with_coordinates(&text, x, 0, None, None));
    }

    /// The key help on the last row, and a message at `row` that gets the room it needs.
    fn footer(&mut self, help: &[&str], message: Option<&str>, x: usize, row: usize) {
        let last = self.rows.saturating_sub(1);
        let lines = message.map(|message| {
            let message = sanitize(message);
            let lines = wrap(&message, self.columns.saturating_sub(x).max(1));
            if row + lines.len() <= last {
                (lines, x, row)
            } else {
                // Cover the rows from the bottom. A message matters more than the help.
                let mut lines = wrap(&message, self.columns.max(1));
                if lines.len() > self.rows {
                    lines.truncate(self.rows);
                    if let Some(line) = lines.last_mut() {
                        *line = format!("{}…", take_columns(line, self.columns.saturating_sub(1)));
                    }
                }
                let row = self.rows - lines.len();
                (lines, 0, row)
            }
        });
        if lines
            .as_ref()
            .is_none_or(|(lines, _, row)| row + lines.len() <= last)
        {
            let help = help
                .iter()
                .find(|help| width(help) <= self.columns)
                .or(help.last());
            if let Some(help) = help {
                // Blanks hide a list that reaches this row.
                let blanks = " ".repeat(self.columns.saturating_sub(width(help)));
                self.text(keys(&format!("{help}{blanks}")), 0, last);
            }
        }
        for (offset, line) in lines.iter().flat_map(|(lines, ..)| lines).enumerate() {
            let (x, row) = lines.as_ref().map_or((0, 0), |(_, x, row)| (*x, *row));
            // Blanks hide whatever the message covers.
            let blanks = " ".repeat(self.columns.saturating_sub(x + width(line)));
            let text = Text::new(format!("{line}{blanks}")).color_all(3);
            self.text(text, x, row + offset);
        }
    }
}

/// Emphasize every `<key>`.
fn keys(line: &str) -> Text {
    let mut text = Text::new(line);
    let mut start = None;
    for (index, character) in line.chars().enumerate() {
        match (character, start) {
            ('<', _) => start = Some(index),
            ('>', Some(from)) => {
                text = text.color_range(2, from..index + 1);
                start = None;
            },
            _ => {},
        }
    }
    text
}

pub(crate) fn modifier_text(modifiers: &Modifiers) -> String {
    if modifiers.is_empty() {
        return "<UNBOUND>".into();
    }
    modifiers
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("-")
}

fn menu(canvas: &mut Canvas, mode: &ModeInfo, rebind: bool) {
    let (first, second, second_x) = if canvas.columns >= 51 {
        ("Rebind leader keys", "Change mode behavior", 28)
    } else {
        ("Rebind keys", "Mode behavior", 21)
    };
    canvas.text(Text::new("<TAB>").color_all(3).opaque(), 0, 0);
    let background = mode.style.colors.text_unselected.background;
    canvas.out.push_str("\x1b[0;6H");
    canvas.out.push_str(&fill_line(background));
    canvas.ribbon(first, rebind, 6);
    canvas.ribbon(second, !rebind, second_x);
}

/// What the editor shows for one leader.
#[derive(Debug)]
pub(crate) enum Leader<'a> {
    /// The client's keybindings have not arrived yet.
    Waiting,
    Modifiers(Option<&'a Modifiers>),
    Toggle(Option<&'a KeyWithModifier>),
    Capturing,
    /// The user must confirm it before it can change. `found` is the leader or their number.
    Unconfirmed {
        found: String,
    },
}

impl Leader<'_> {
    fn text(&self) -> String {
        match self {
            Self::Waiting | Self::Capturing => "...".into(),
            Self::Modifiers(modifiers) => {
                modifiers.map_or_else(|| modifier_text(&Modifiers::new()), modifier_text)
            },
            Self::Toggle(Some(key)) => key.to_string(),
            Self::Toggle(None) => "<UNBOUND>".into(),
            Self::Unconfirmed { found } => found.clone(),
        }
    }

    fn modifiers(&self) -> Option<&Modifiers> {
        match self {
            Self::Modifiers(modifiers) => *modifiers,
            Self::Toggle(key) => key.map(|key| &key.key_modifiers),
            _ => None,
        }
    }

    fn unbound(&self) -> bool {
        match self {
            Self::Modifiers(modifiers) => modifiers.is_none_or(Modifiers::is_empty),
            Self::Toggle(key) => key.is_none(),
            _ => false,
        }
    }
}

pub(crate) struct Rebind<'a> {
    pub mode: &'a ModeInfo,
    pub unlock_first: bool,
    pub primary: Leader<'a>,
    pub secondary: Leader<'a>,
    pub focus: Option<ModifierField>,
    pub modifier: usize,
    pub message: Option<&'a str>,
}

impl Rebind<'_> {
    fn warning(&self, columns: usize) -> Option<&'static str> {
        let unusual = |leader: &Leader<'_>| {
            leader.modifiers().is_some_and(|modifiers| {
                modifiers.len() > 1 || modifiers.contains(&KeyModifier::Super)
            })
        };
        if unusual(&self.primary) || unusual(&self.secondary) {
            Some(if columns >= 38 {
                "Warning: requires supporting terminal."
            } else {
                "Requires supporting terminal"
            })
        } else if self.primary.unbound() && self.secondary.unbound() {
            Some(if columns >= 49 {
                "Warning: no leaders defined. UI will be disabled."
            } else {
                "No leaders. UI will be unusable."
            })
        } else {
            None
        }
    }

    fn column(&self, canvas: &mut Canvas, field: ModifierField, x: usize, y: usize, wide: bool) {
        let primary = field == ModifierField::Primary;
        let (leader, label, color) = match (field, self.unlock_first) {
            (ModifierField::Primary, true) => (&self.primary, "Unlock Toggle: ", 3),
            (ModifierField::Primary, false) => (&self.primary, "Primary: ", 3),
            (ModifierField::Secondary, true) => (&self.secondary, "Secondary Modifier: ", 0),
            (ModifierField::Secondary, false) => (&self.secondary, "Secondary: ", 0),
        };
        let label = if wide { label } else { "" };
        let title = format!("{label}{}", leader.text());
        let focused = self.focus == Some(field);
        let whole_line = matches!(leader, Leader::Toggle(_) | Leader::Unconfirmed { .. });
        // Keep the left column out of the right one.
        let columns = if !primary {
            usize::MAX
        } else if wide {
            30
        } else {
            16
        };
        let title_width = width(&title);
        let text = Text::new(title).color_range(color, label.chars().count()..);
        canvas.text_within(
            if focused && whole_line {
                text.selected()
            } else {
                text
            },
            x,
            y,
            columns,
        );
        match leader {
            Leader::Modifiers(modifiers) => {
                let items = MODIFIERS
                    .iter()
                    .enumerate()
                    .map(|(index, modifier)| {
                        let mut item = NestedListItem::new(modifier.to_string());
                        if modifiers.is_some_and(|modifiers| modifiers.contains(modifier)) {
                            item = item.color_all(color);
                        }
                        if focused && index == self.modifier {
                            item = item.selected();
                        }
                        item
                    })
                    .collect();
                canvas.list(items, x, y + 1, title_width.max(item_width("Super", 0)));
            },
            Leader::Unconfirmed { .. } => {
                canvas.text_within(Text::new("Needs confirming"), x, y + 1, columns);
                canvas.text_within(keys("<SPACE> - review"), x, y + 2, columns);
            },
            Leader::Capturing => {
                let examples: Vec<_> = SUGGESTED_UNLOCK_KEYS
                    .iter()
                    .map(|key| format!("\"{key}\""))
                    .collect();
                let prompt = if wide {
                    "[Enter new key] eg."
                } else {
                    "[New key] eg."
                };
                let end = prompt.chars().count() - 4;
                let mut columns = item_width(prompt, 0);
                let mut items = vec![NestedListItem::new(prompt).color_range(3, ..end)];
                let per_line = if wide { 2 } else { 1 };
                for (index, pair) in examples.chunks(per_line).enumerate() {
                    let comma = if wide && (index + 1) * per_line < examples.len() {
                        ","
                    } else {
                        ""
                    };
                    let line = format!("{}{comma}", pair.join(", "));
                    columns = columns.max(item_width(&line, 0));
                    items.push(NestedListItem::new(line));
                }
                canvas.list(items, x, y + 1, columns);
            },
            Leader::Waiting | Leader::Toggle(_) => {},
        }
    }
}

pub(crate) fn rebind(view: &Rebind<'_>, rows: usize, columns: usize) -> String {
    let mut canvas = Canvas::new(rows, columns);
    if rows == 0 || columns == 0 {
        return canvas.out;
    }
    menu(&mut canvas, view.mode, true);
    let wide = columns >= 62;
    let medium = columns >= 35;
    let form = if wide { 62 } else { 35 };
    let x = columns.saturating_sub(form) / 2;
    let y = rows.saturating_sub(10) / 2;
    let title = match (view.unlock_first, wide, medium) {
        (true, true, _) => "Rebind leader keys (Non-Colliding preset)",
        (true, false, true) => "Rebind leader keys (Non-Colliding)",
        (false, true, _) => "Rebind leader keys (Default preset)",
        _ => "Rebind leader keys",
    };
    let explanations = match (view.unlock_first, wide, medium) {
        (true, true, _) => [
            "Unlock toggle - used to expose the other modes (eg. PANE, TAB)",
            "Secondary modifier - prefixes common actions (eg. New Pane)",
        ],
        (true, false, true) => [
            "Unlock toggle - expose other modes",
            "Secondary modifier - common actions",
        ],
        (false, true, _) => [
            "Primary - the modifier used to switch modes (eg. PANE, TAB)",
            "Secondary - the modifier used for common actions (eg. New Pane)",
        ],
        (false, false, true) => [
            "Primary - used to switch modes",
            "Secondary - common actions",
        ],
        _ => ["", ""],
    };
    canvas.text(Text::new(title).color_all(2), x, y);
    for (offset, explanation) in explanations.into_iter().enumerate() {
        let term = explanation.split(" - ").next().unwrap_or_default();
        let text = Text::new(explanation).color_range(1, ..term.chars().count());
        canvas.text(text, x, y + 2 + offset);
    }
    view.column(&mut canvas, ModifierField::Primary, x, y + 5, wide);
    view.column(
        &mut canvas,
        ModifierField::Secondary,
        x + form / 2,
        y + 5,
        wide,
    );
    let message = view.message.or_else(|| view.warning(columns));
    // Below the modifiers, also in a short pane.
    let message_row = (rows.saturating_sub(15) / 2 + 14)
        .min(rows.saturating_sub(2))
        .max(y + 10);
    let help: &[&str] = if matches!(view.primary, Leader::Capturing) {
        &[
            "Next key replaces the unlock toggle. <ESC> - cancel",
            "New toggle key or <ESC> to cancel",
            "New key / <ESC>",
        ]
    } else {
        &[
            "Help: <←↓↑→> - navigate, <SPACE> - select, <ENTER> - apply, <Ctrl a> - save, <Ctrl c> - reset, <ESC> - close",
            "Help: <←↓↑→/SPACE> - navigate/select, <ENTER/Ctrl a> - apply/save, <Ctrl c> - reset, <ESC> - close",
            "Help: <←↓↑→>/<SPACE>/<ENTER> select/<Ctrl a> save/<Ctrl c> reset/<ESC>",
            "<←↓↑→>/<SPACE>/<ENTER>/<Ctrl a>/<Ctrl c>/<ESC>",
            "<←↓↑→/SPACE/ENTER/^a/^c/ESC>",
            "<↓↑/SPACE/ENTER/ESC>",
        ]
    };
    canvas.footer(help, message, x, message_row);
    canvas.out
}

/// The columns of a list item with its bullet.
fn item_width(text: &str, indent: usize) -> usize {
    2 * indent + 3 + width(text)
}

/// The items for one preset and the columns they take.
fn preset_items(
    preset: Preset,
    selected: bool,
    wide: bool,
    medium: bool,
) -> (Vec<NestedListItem>, usize) {
    let primary = PRESET_PRIMARY.to_string();
    let roomy = wide || medium;
    let (title, description) = match preset {
        Preset::Default => (
            "1. Default",
            if wide {
                "All modes available directly from the base mode, eg.:".to_owned()
            } else if medium {
                "Modes available directly, eg.:".to_owned()
            } else {
                "Directly, eg.:".to_owned()
            },
        ),
        Preset::UnlockFirst => (
            if roomy {
                "2. Unlock First (non-colliding)"
            } else {
                "2. Unlock First"
            },
            if wide {
                format!("Single key modes available after unlocking with {primary} g, eg.:")
            } else if medium {
                format!("Single key modes after {primary} g, eg.:")
            } else {
                format!("{primary} g + single key, eg.:")
            },
        ),
    };
    let example = |key: &str, mode: &str| {
        let (chord, verb) = match preset {
            Preset::Default => (
                format!("{primary} {key}"),
                if roomy { " - to enter " } else { " - " },
            ),
            Preset::UnlockFirst => (
                format!("{primary} g + {key}"),
                if roomy { " to enter " } else { " " },
            ),
        };
        let line = format!("{chord}{verb}{mode} mode");
        let columns = item_width(&line, 1);
        let mut item = NestedListItem::new(line).indent(1);
        let last = chord.chars().count();
        item = match preset {
            Preset::Default => item.color_range(3, ..last),
            Preset::UnlockFirst => item
                .color_range(3, ..last - key.chars().count() - 3)
                .color_range(3, last - key.chars().count()..last),
        };
        (item.color_substring(2, mode), columns)
    };
    let columns = item_width(&description, 1);
    let items = [
        (
            NestedListItem::new(title).color_all(1),
            item_width(title, 0),
        ),
        (NestedListItem::new(description).indent(1), columns),
        example("p", "PANE"),
        example("t", "TAB"),
    ];
    let columns = items.iter().map(|(_, columns)| *columns).max();
    let items = items
        .into_iter()
        .map(|(item, _)| if selected { item.selected() } else { item })
        .collect();
    (items, columns.unwrap_or_default())
}

pub(crate) fn presets(
    mode: &ModeInfo,
    selected: Option<Preset>,
    message: Option<&str>,
    rows: usize,
    columns: usize,
) -> String {
    let mut canvas = Canvas::new(rows, columns);
    if rows == 0 || columns == 0 {
        return canvas.out;
    }
    menu(&mut canvas, mode, false);
    let (primary, secondary) = (PRESET_PRIMARY.to_string(), PRESET_SECONDARY.to_string());
    let name = primary.chars().count();
    let wide = columns >= 61 + name;
    let medium = columns >= 36 + name;
    let form = name
        + if wide {
            61
        } else if medium {
            36
        } else {
            26
        };
    let x = columns.saturating_sub(form) / 2;
    let y = rows.saturating_sub(15) / 2;
    let tall = rows > 14;
    let title = if wide {
        "Override keybindings with one of the following presets:"
    } else {
        "Override keybindings:"
    };
    canvas.text(Text::new(title).color_all(2), x, y + 1);
    for (preset, row) in [
        (Preset::Default, if tall { 3 } else { 2 }),
        (Preset::UnlockFirst, if tall { 8 } else { 6 }),
    ] {
        let (items, columns) = preset_items(preset, selected == Some(preset), wide, medium);
        canvas.list(items, x, y + row, columns);
    }
    let leaders = if wide {
        format!("Leader keys: {primary} - modes, {secondary} - quicknav and shortcuts")
    } else {
        format!("Leaders: {primary}, {secondary}")
    };
    let label = leaders.find(':').map_or(0, |colon| colon + 1);
    canvas.text(
        Text::new(leaders)
            .color_range(2, ..label)
            .color_substring(3, if wide { &primary } else { "Ctrl," })
            .color_substring(0, &secondary),
        x,
        y + if tall { 13 } else { 10 },
    );
    canvas.footer(
        &[
            "Help: <↓↑> - navigate, <ENTER> - apply, <Ctrl a> - apply & save, <ESC> - close",
            "Help: <↓↑> / <ENTER> / <Ctrl a> / <ESC>",
            "<↓↑>/<ENTER>/<Ctrl a>/<ESC>",
            "<↓↑/ENTER/^a/ESC>",
        ],
        message,
        x,
        y + if tall { 14 } else { 11 },
    );
    canvas.out
}

/// Lines that scroll to keep one block in view.
#[derive(Default)]
struct Page {
    lines: Vec<Text>,
    block: Range<usize>,
}

/// How far a block that is taller than the page can be scrolled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Paging {
    pub max: usize,
    pub step: usize,
}

impl Page {
    fn wrapped(&mut self, text: &str, columns: usize, style: impl Fn(Text) -> Text) {
        self.lines.extend(
            wrap(text, columns)
                .into_iter()
                .map(|line| style(Text::new(line))),
        );
    }

    fn gap(&mut self, shown: bool) {
        if shown {
            self.lines.push(Text::new(""));
        }
    }

    /// The lines to show in `budget` rows. `offset` scrolls within a block that does not fit.
    fn window(&self, budget: usize, offset: usize) -> (Range<usize>, Paging) {
        // Scroll just enough to show the block, or its beginning.
        let top = if self.lines.len() <= budget {
            0
        } else {
            self.block.start.min(self.block.end.saturating_sub(budget))
        };
        let max = self.block.end.saturating_sub(top + budget);
        let start = top + offset.min(max);
        let paging = Paging {
            max,
            step: budget.saturating_sub(1).max(1),
        };
        (start..(start + budget).min(self.lines.len()), paging)
    }

    /// Draw above the last row.
    fn draw(&self, canvas: &mut Canvas, offset: usize, columns: usize) -> Paging {
        let budget = page_rows(canvas);
        let x = (canvas.columns - columns) / 2;
        let (shown, paging) = self.window(budget, offset);
        let y = (budget - shown.len()) / 2;
        for (row, line) in self.lines[shown].iter().enumerate() {
            canvas.text(line.clone(), x, y + row);
        }
        paging
    }

    /// Draw from the top, below lines that stay in place. `heading` is told what is hidden.
    fn draw_below(
        &self,
        canvas: &mut Canvas,
        heading: impl FnOnce(Hidden) -> Text,
        pinned: Vec<Text>,
        offset: usize,
        columns: usize,
    ) -> Paging {
        let x = (canvas.columns - columns) / 2;
        let budget = page_rows(canvas).saturating_sub(1 + pinned.len());
        let (shown, paging) = self.window(budget, offset);
        let hidden = Hidden {
            above: shown.start > 0,
            below: shown.end < self.lines.len(),
        };
        let lines = std::iter::once(heading(hidden))
            .chain(pinned)
            .chain(self.lines[shown].iter().cloned());
        for (row, line) in lines.enumerate() {
            canvas.text(line, x, row);
        }
        paging
    }
}

/// The rows of a page. The last row is for a help line, unless it is the only one.
fn page_rows(canvas: &Canvas) -> usize {
    canvas.rows - usize::from(canvas.rows > 1)
}

/// Whether a page has lines that are out of view.
#[derive(Clone, Copy)]
struct Hidden {
    above: bool,
    below: bool,
}

/// One line at the bottom: a message if there is one, else the longest help that fits.
fn bottom_line(canvas: &mut Canvas, help: &[&str], message: Option<&str>) {
    if canvas.rows < 2 {
        return;
    }
    let message = message.map(sanitize);
    let line = message.as_deref().or_else(|| {
        help.iter()
            .find(|help| width(help) <= canvas.columns)
            .or(help.last())
            .copied()
    });
    if let Some(line) = line {
        canvas.text(Text::new(line).color_all(2), 0, canvas.rows - 1);
    }
}

/// The first step of the first-run setup.
pub(crate) fn setup_presets(
    selected: Option<Preset>,
    message: Option<&str>,
    rows: usize,
    columns: usize,
) -> String {
    let mut canvas = Canvas::new(rows, columns);
    if rows == 0 || columns == 0 {
        return canvas.out;
    }
    let form = columns.min(FORM_WIDTH);
    let gaps = rows >= 20;
    let primary = PRESET_PRIMARY;
    let mut page = Page::default();
    page.wrapped(
        "Hi there! How would you like to interact with Yinz?",
        form,
        |line| line.color_all(2),
    );
    page.gap(gaps);
    page.wrapped("Not sure? Press <ENTER> to choose Default.", form, |line| {
        line
    });
    page.gap(gaps);
    page.wrapped(
        "Everything can always be changed later. Tips appear on screen - you don't need to remember anything.",
        form,
        |line| line,
    );
    page.gap(gaps);
    for preset in [Preset::Default, Preset::UnlockFirst] {
        let (title, description, prefix) = match preset {
            Preset::Default => (
                "1. Default",
                "All modes available directly from the base mode, eg.:".to_owned(),
                format!("{primary} "),
            ),
            Preset::UnlockFirst => (
                "2. Unlock First (non-colliding)",
                format!("Single key modes available after unlocking with {primary} g, eg.:"),
                format!("{primary} g + "),
            ),
        };
        let start = page.lines.len();
        let style = |line: Text| {
            if selected == Some(preset) {
                line.selected()
            } else {
                line
            }
        };
        page.wrapped(title, form, |line| style(line.color_all(1)));
        page.wrapped(&description, form, style);
        for example in ["p - to enter PANE mode", "t - to enter TAB mode"] {
            page.wrapped(&format!("{prefix}{example}"), form, |line| {
                style(line.color_all(3))
            });
        }
        // Without a choice, show the first one.
        if preset == selected.unwrap_or(Preset::Default) {
            page.block = start..page.lines.len();
        }
        page.gap(gaps);
    }
    page.wrapped(
        &format!("Leader keys: {primary} - modes, {PRESET_SECONDARY} - quicknav and shortcuts"),
        form,
        |line| line.color_all(2),
    );
    page.draw(&mut canvas, 0, form);
    bottom_line(
        &mut canvas,
        &[
            "↑↓ navigate · Enter save & next · Esc close",
            "↑↓ · Enter next · Esc",
            "↑↓ Enter Esc",
        ],
        message,
    );
    canvas.out
}

pub(crate) fn leader_name(field: ModifierField, unlock_first: bool) -> &'static str {
    match field {
        ModifierField::Primary if unlock_first => "unlock toggle",
        ModifierField::Primary => "primary leader",
        ModifierField::Secondary => "secondary leader",
    }
}

fn count(number: usize, noun: &str) -> String {
    format!("{number} {noun}{}", if number == 1 { "" } else { "s" })
}

/// What was found, without guessing which of several leaders is in use.
fn found(name: &str, leaders: &[String]) -> String {
    match leaders {
        [] => format!("No {name} was found in your keybindings."),
        [leader] => format!(
            "One {name} was found: {leader}. Its shortcuts differ from the presets, so check what it manages."
        ),
        _ => format!(
            "{} could be the {name}: {}. Choose the one that this editor should manage.",
            count(leaders.len(), "key"),
            leaders.join(", ")
        ),
    }
}

fn describe(page: &mut Page, choice: &Choice, name: &str, columns: usize) {
    let mut line = |text: String| page.wrapped(&text, columns, |line| line);
    if choice.leader.is_some() {
        line(format!(
            "  Manages {}.",
            count(choice.manages.len(), "shortcut")
        ));
    } else {
        line(format!("  This keymap has no {name}. You can add one."));
    }
    let mut excluded = Vec::<(&KeyWithModifier, Exclusion, usize)>::new();
    for item in &choice.excluded {
        match excluded
            .iter_mut()
            .find(|(key, reason, _)| *key == &item.key && *reason == item.reason)
        {
            Some((_, _, modes)) => *modes += 1,
            None => excluded.push((&item.key, item.reason, 1)),
        }
    }
    if !excluded.is_empty() {
        line("  Left out:".into());
    }
    for (key, reason, modes) in excluded {
        let reason = match reason {
            Exclusion::NotBound => "not bound",
            Exclusion::OtherAction => "runs another action",
        };
        line(format!("    {key}: {reason} ({})", count(modes, "mode")));
    }
    let mut stays = BTreeMap::<_, usize>::new();
    for (_, key) in &choice.stays {
        *stays.entry(key).or_default() += 1;
    }
    if !stays.is_empty() || !choice.other_leaders.is_empty() {
        line("  Stays as it is:".into());
    }
    for leader in &choice.other_leaders {
        line(format!("    {leader} and its shortcuts"));
    }
    for (key, modes) in stays {
        line(format!("    {key} ({})", count(modes, "mode")));
    }
}

pub(crate) struct Confirmation<'a> {
    pub name: &'a str,
    pub choices: &'a [Choice],
    pub selected: usize,
    pub offset: usize,
    pub message: Option<&'a str>,
}

pub(crate) fn confirmation(
    view: &Confirmation<'_>,
    rows: usize,
    columns: usize,
) -> (String, Paging) {
    let mut canvas = Canvas::new(rows, columns);
    if rows == 0 || columns == 0 {
        return (canvas.out, Paging::default());
    }
    let form = columns.min(FORM_WIDTH);
    let gaps = rows >= 20;
    let mut page = Page::default();
    page.wrapped(&format!("Confirm the {}", view.name), form, |line| {
        line.color_all(2)
    });
    page.gap(gaps);
    let leaders: Vec<_> = view
        .choices
        .iter()
        .filter_map(|choice| choice.leader.as_ref().map(ToString::to_string))
        .collect();
    let found = found(view.name, &leaders);
    page.wrapped(&found, form, |line| line);
    page.gap(gaps);
    let introduction = page.lines.len();
    for (index, choice) in view.choices.iter().enumerate() {
        let start = page.lines.len();
        let selected = index == view.selected;
        page.wrapped(&choice_title(index, choice, view.name), form, |line| {
            let line = line.color_all(1);
            if selected {
                line.selected()
            } else {
                line
            }
        });
        if selected {
            describe(&mut page, choice, view.name, form);
            page.block = start..page.lines.len();
        }
    }
    let budget = page_rows(&canvas);
    // A page that does not fit scrolls below a short heading. A choice needs two rows itself.
    let paging = if page.lines.len() > budget && budget >= 3 && !view.choices.is_empty() {
        page.lines.drain(..introduction);
        page.block = page.block.start - introduction..page.block.end - introduction;
        let others = other_choices(view, form);
        let others = if others.len() + 4 <= budget {
            others
        } else {
            vec![]
        };
        // Rows that the choices leave free say why this is asked.
        let free = budget.saturating_sub(1 + others.len() + page.lines.len());
        let pinned = shortened(&found, form, free)
            .into_iter()
            .map(Text::new)
            .chain(others)
            .collect();
        page.draw_below(
            &mut canvas,
            |hidden| short_heading(view, hidden, form),
            pinned,
            view.offset,
            form,
        )
    } else {
        page.draw(&mut canvas, view.offset, form)
    };
    let help: &[&str] = if paging.max > 0 {
        &[
            "↑↓ scroll, then choose · Enter confirm, nothing is applied yet · Esc back",
            "↑↓ scroll/choose · Enter confirm · Esc",
            "↑↓ · Enter · Esc",
        ]
    } else {
        &[
            "↑↓ choose · Enter confirm, nothing is applied yet · Esc back",
            "↑↓ choose · Enter confirm · Esc back",
            "↑↓ · Enter · Esc",
        ]
    };
    bottom_line(&mut canvas, help, view.message);
    (canvas.out, paging)
}

fn choice_title(index: usize, choice: &Choice, name: &str) -> String {
    let title = choice
        .leader
        .as_ref()
        .map_or_else(|| format!("No {name}"), ToString::to_string);
    format!("{}. {title}", index + 1)
}

/// `text` in at most `rows` lines. An ellipsis after a whole word marks where it was cut.
fn shortened(text: &str, columns: usize, rows: usize) -> Vec<String> {
    let mut lines = wrap(text, columns);
    if lines.len() <= rows {
        return lines;
    }
    lines.truncate(rows);
    if let Some(line) = lines.last_mut() {
        while width(line) >= columns {
            // A word that fills the line has to be split.
            let end = line.rfind(' ');
            *line = end.map_or_else(
                || take_columns(line, columns.saturating_sub(1)),
                |end| line[..end].to_owned(),
            );
            if end.is_none() {
                break;
            }
        }
        line.push('…');
    }
    lines
}

/// What is asked, which choice is selected and where the page goes on, in one line.
fn short_heading(view: &Confirmation<'_>, hidden: Hidden, columns: usize) -> Text {
    let name = view.name;
    let position = format!("{} of {}", view.selected + 1, view.choices.len());
    let (arrow, more) = match (hidden.above, hidden.below) {
        (false, false) => ("", ""),
        (false, true) => (" ↓", " more"),
        (true, false) => (" ↑", " more"),
        (true, true) => (" ↑↓", " more"),
    };
    let mut capitalized = name.to_owned();
    if let Some(first) = capitalized.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let lines = [
        format!("Confirm {name}: {position}{arrow}{more}"),
        format!("{capitalized}: {position}{arrow}{more}"),
        format!("{capitalized}: {position}{arrow}"),
        format!("{position}{arrow}"),
    ];
    let line = lines.iter().find(|line| width(line) <= columns);
    Text::new(line.unwrap_or(&lines[3])).color_all(2)
}

/// The choices that are not selected, which can be out of view.
fn other_choices(view: &Confirmation<'_>, columns: usize) -> Vec<Text> {
    let others: Vec<_> = view
        .choices
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != view.selected)
        .map(|(index, choice)| choice_title(index, choice, view.name))
        .collect();
    if others.is_empty() {
        return vec![];
    }
    let label = if others.len() == 1 {
        "Other choice"
    } else {
        "Other choices"
    };
    wrap(&format!("{label}: {}", others.join(", ")), columns)
        .into_iter()
        .map(Text::new)
        .collect()
}

/// A project is being created. Skipping does not stop it, so the status comes before the hint.
pub(crate) fn creating(status: &str, rows: usize, columns: usize) -> RenderBuffer {
    let mut canvas = Canvas::new(rows, columns);
    if rows > 0 && columns > 0 {
        let form = columns.min(FORM_WIDTH);
        let mut lines = wrap(&sanitize(status), form);
        lines.truncate(rows);
        let hint = rows > lines.len();
        let title = rows > lines.len() + 2;
        let used = lines.len() + 2 * usize::from(title) + usize::from(hint);
        let x = (columns - form) / 2;
        let mut y = (rows - used) / 2;
        if title {
            canvas.text(Text::new("Choose your first project"), x, y);
            y += 2;
        }
        for line in lines {
            canvas.text(Text::new(line), x, y);
            y += 1;
        }
        if hint {
            canvas.text(Text::new("Esc skip"), x, y);
        }
    }
    RenderBuffer {
        output: canvas.out,
        cursor: Some(None),
    }
}
