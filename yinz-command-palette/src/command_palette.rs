//! Native command palette. The screen owns its lifetime and input capture.

pub use yinz_tile_markdown::escape_literal;
use yinz_tile_markdown::{self as md, MdLine, MdStyle, Options};

#[path = "command_palette_agent.rs"]
mod agent;
#[path = "command_palette_live_agent.rs"]
mod live_agent;
#[path = "command_palette_quota.rs"]
mod quota;
#[path = "command_palette_selection.rs"]
mod selection;
pub use agent::PROMPT_LIBRARY_ACTION;
pub use live_agent::AgentPresentation;
pub use quota::QuotaImage;
pub use selection::PaletteSelection;

use nucleo_matcher::{
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
    Matcher, Utf32Str,
};
use std::sync::{atomic::AtomicBool, Arc};
use yinz_types::keys::{BareKey, KeyModifier, KeyWithModifier};
use yinz_types::pane_size::Viewport;
use yinz_types::position::Position;
use yinz_types::style::Style;
use yinz_types::text_input::viewport::{take_columns, viewport};
use yinz_types::text_input::TextInput;

use yinz_terminal::output::CharacterChunk;
use yinz_terminal::panes::terminal_character::{
    AnsiCode, RcCharacterStyles, TerminalCharacter, RESET_STYLES,
};
use yinz_terminal::ui::damage::CellRect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Agent,
    Command,
    Plugin,
    Pane,
    Tab,
    Session,
    ExitedSession,
    WarpTabSession,
    WarpPaneSession,
    WarpTab,
    WarpPane,
    Project,
    Theme,
    TabGroup,
}

impl EntryKind {
    fn parent_label(self) -> Option<&'static str> {
        match self {
            Self::WarpTabSession => Some("Warp tab · Source session"),
            Self::WarpPaneSession => Some("Warp pane · Source session"),
            Self::WarpTab => Some("Warp tab"),
            Self::WarpPane => Some("Warp pane"),
            Self::TabGroup => Some("Switch tab group"),
            Self::Theme => Some("Change theme"),
            Self::Project => Some("Switch current project"),
            Self::Command | Self::Plugin => None,
            Self::Agent => Some("Agents"),
            Self::Pane => Some("Focus pane"),
            Self::Tab => Some("Switch tab"),
            Self::Session => Some("Switch session"),
            Self::ExitedSession => Some("Exited sessions"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub description: String,
    pub shortcut: String,
    pub aliases: Vec<String>,
    pub kind: EntryKind,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    None,
    Dismiss,
    Cancel,
    Activate(String),
    FocusAgent(String),
    Submit { id: String, values: Vec<String> },
}

pub enum FieldValue {
    Text(TextInput),
    Choice {
        options: Vec<String>,
        selected: usize,
    },
}

pub struct Field {
    pub input_options: Option<yinz_types::command_palette::InputOptions>,
    pub capturing: bool,
    pub label: String,
    pub value: FieldValue,
}

impl Field {
    pub fn text(label: &str, value: &str) -> Self {
        Self {
            input_options: None,
            capturing: false,
            label: label.into(),
            value: FieldValue::Text(TextInput::new(value.into())),
        }
    }

    pub fn choice(label: &str, options: &[&str]) -> Self {
        Self {
            input_options: None,
            capturing: false,
            label: label.into(),
            value: FieldValue::Choice {
                options: options.iter().map(|s| (*s).into()).collect(),
                selected: 0,
            },
        }
    }

    fn text_value(&self) -> String {
        match &self.value {
            FieldValue::Text(input) => input.get_text().into(),
            FieldValue::Choice { options, selected } => {
                options.get(*selected).cloned().unwrap_or_default()
            },
        }
    }
}

pub struct Form {
    pub id: String,
    pub title: String,
    pub fields: Vec<Field>,
    pub submit: String,
    pub confirmation: bool,
    pub actions: Vec<(String, String)>,
    selected: usize,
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
        }
    }

    fn rows(&self) -> usize {
        self.fields.len() + 1 + usize::from(self.confirmation) + self.actions.len()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSection {
    pub title: String,
    pub entries: Vec<Entry>,
    pub semantic: bool,
    pub status: Option<String>,
}

#[derive(Default)]
pub struct CommandPalette {
    /// The view on screen. Views it was pushed over wait in `frames`, innermost last. A view
    /// other than the root with no frames is a first page: going back from it closes the palette.
    frame: PaletteFrame,
    frames: Vec<PaletteFrame>,
    current_project: Option<String>,
    matcher: Matcher,
}

/// One palette view: its query, entries, selection and mode. Pushing a view saves the current
/// frame whole, and going back restores it.
#[derive(Default)]
struct PaletteFrame {
    view: u64,
    busy: bool,
    pending: bool,
    mode: PaletteMode,
    /// Measurements from the last stored layout, which key handling pages by.
    memo: LayoutMemo,
    agent_metadata: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    agent_presentations: std::collections::BTreeMap<String, AgentPresentation>,
    metadata: Option<String>,
    description: String,
    columns: Vec<yinz_types::command_palette::Column>,
    table_cells: std::collections::BTreeMap<String, Vec<String>>,
    /// The table entry the last layout drew at the top, so scrolling keeps its rows still.
    table_top_entry: Option<String>,
    description_offset: usize,
    metadata_offset: usize,
    metadata_focus: u8,
    native_entries: Vec<Entry>,
    sections: Vec<PluginSection>,
    title: Option<String>,
    input: TextInput,
    selected: usize,
    selected_status: Option<usize>,
    selection_explicit: bool,
    browsing: bool,
    entries: Vec<Entry>,
    entry_sections: Vec<Option<usize>>,
    matches: Vec<usize>,
    /// Set for a view whose provider replaces its rows while they are on screen.
    source: Option<SourceRows>,
    picker: Option<EntryKind>,
    saved_search: Vec<(Option<EntryKind>, TextInput, Option<String>)>,
    choice_input: TextInput,
    error: Option<PaletteError>,
}

/// What keeps Enter on the row the user saw while a provider replaces a view's rows.
#[derive(Default)]
struct SourceRows {
    /// Entries that report a state and are not destinations.
    status_ids: std::collections::BTreeSet<String>,
    /// The query the rows on screen answer.
    answered: Option<String>,
    /// The highlighted entry last painted for the user.
    drawn: Option<String>,
    /// The query when the held row disappeared. No row is highlighted until the user selects
    /// one or edits the query.
    selection_required: Option<String>,
    /// The highlight moved by itself from a status row to a destination that is not painted yet.
    await_draw: bool,
}

/// What a status row says when the user chooses it.
fn status_text(entry: &Entry) -> String {
    plain_text(if entry.description.trim().is_empty() {
        &entry.label
    } else {
        &entry.description
    })
}

enum PaletteError {
    Message(String, Option<Arc<AtomicBool>>),
    /// What the status row `id` said when the user chose it.
    Status {
        id: String,
        text: String,
    },
    Number {
        bounds: String,
        label: String,
    },
}

impl PaletteError {
    fn footer(&self, width: usize) -> String {
        match self {
            Self::Message(message, _) | Self::Status { text: message, .. } => message.clone(),
            Self::Number { bounds, label } => {
                // Never clip a bound into a different number when the palette shrinks.
                if terminal_width(bounds) > width {
                    return "Invalid number · widen to see limits".into();
                }
                if bounds.is_empty() {
                    return format!("Enter a whole number · {label}");
                }
                let prompt = format!("{bounds} · whole number");
                if terminal_width(&prompt) > width {
                    return bounds.clone();
                }
                format!("{prompt} · {label}")
            },
        }
    }
}

/// What a view shows under its input line. A view shows one mode at a time: opening text or an
/// agent replaces the current mode, and a form opens over a list, keeping its worktree creation,
/// or replaces text or an agent.
enum PaletteMode {
    /// Entries to search and choose from, under a form while one is open.
    List {
        worktree: Option<WorktreeCreation>,
        form: Option<Form>,
    },
    /// A read-only Markdown document.
    Text(TextView),
    /// An agent's header, timeline, prompt and actions.
    Agent(Box<agent::AgentView>),
}

impl Default for PaletteMode {
    fn default() -> Self {
        Self::List {
            worktree: None,
            form: None,
        }
    }
}

struct TextView {
    text: String,
    offset: usize,
}

/// A worktree search's creation entry, offered for the query when no worktree matches it.
struct WorktreeCreation {
    id: String,
    label: String,
    /// Entries that navigate elsewhere rather than name a worktree.
    navigation: Vec<String>,
}

/// What a layout measured, for paging keys and the next layout. Computing a layout never
/// changes the palette; `layout` stores its memo.
#[derive(Clone, Default)]
struct LayoutMemo {
    result_width: usize,
    page_rows: usize,
    text_rows: usize,
    description_offset: usize,
    description_rows: usize,
    description_total: usize,
    metadata_rows: usize,
    metadata_total: usize,
    table_top_entry: Option<String>,
}

impl PaletteFrame {
    fn form(&self) -> Option<&Form> {
        match &self.mode {
            PaletteMode::List { form, .. } => form.as_ref(),
            _ => None,
        }
    }

    fn form_mut(&mut self) -> Option<&mut Form> {
        match &mut self.mode {
            PaletteMode::List { form, .. } => form.as_mut(),
            _ => None,
        }
    }

    fn text(&self) -> Option<&TextView> {
        match &self.mode {
            PaletteMode::Text(text) => Some(text),
            _ => None,
        }
    }

    fn agent(&self) -> Option<&agent::AgentView> {
        match &self.mode {
            PaletteMode::Agent(agent) => Some(agent),
            _ => None,
        }
    }

    fn agent_mut(&mut self) -> Option<&mut agent::AgentView> {
        match &mut self.mode {
            PaletteMode::Agent(agent) => Some(agent),
            _ => None,
        }
    }

    fn worktree(&self) -> Option<&WorktreeCreation> {
        match &self.mode {
            PaletteMode::List { worktree, .. } => worktree.as_ref(),
            _ => None,
        }
    }

    /// Run `update` on the agent view, opening one for `header` unless this view shows one.
    fn open_agent(
        &mut self,
        header: impl FnOnce() -> yinz_bus::command_palette::HistoryHeader,
        update: impl FnOnce(&mut agent::AgentView),
    ) {
        if !matches!(self.mode, PaletteMode::Agent(_)) {
            self.mode = PaletteMode::Agent(Box::new(agent::AgentView::new(header())));
        }
        if let PaletteMode::Agent(agent) = &mut self.mode {
            update(agent);
        }
    }
}

/// An optional quota raster, in absolute terminal cells. Text remains the fallback.
#[derive(Clone, Debug)]
pub struct QuotaPlacement {
    pub rect: CellRect,
    pub display: agent_proto::quota::Display,
}

pub struct CommandPaletteLayout {
    pub rect: CellRect,
    border: usize,
    input_y: usize,
    options_y: usize,
    options_rows: usize,
    first_option: usize,
    footer_y: Option<usize>,
    picker_heading_y: Option<usize>,
    result_rows: Vec<ResultRow>,
    result_overflow: Option<(usize, usize)>,
    text_lines: Vec<MdLine>,
    metadata_lines: Vec<MdLine>,
    description_lines: Vec<MdLine>,
    description_y: usize,
    metadata_y: usize,
    description_offset: usize,
    description_total: usize,
    agent: Option<agent::AgentLayout>,
}

impl CommandPaletteLayout {
    pub fn quota_image(&self) -> Option<&QuotaPlacement> {
        self.agent.as_ref()?.quota.as_ref()
    }
    /// Hide the ordinary percentage only after the managed image was prepared successfully.
    pub fn use_quota_image(&mut self) {
        if let Some(agent) = &mut self.agent
            && let Some(header) = agent.graphical_header.take()
        {
            for (line, graphical) in agent.lines.iter_mut().zip(header) {
                *line = graphical;
            }
        }
    }
}

enum ResultRow {
    Heading(String),
    Divider,
    Status(usize, String),
    Entry(usize, usize),
}

impl ResultRow {
    fn selectable(&self) -> bool {
        matches!(self, Self::Entry(_, _) | Self::Status(_, _))
    }
}

impl CommandPalette {
    /// Controls own their press/drag/release. Text rows defer clicks so a drag can select text.
    pub fn mouse_control(&self, layout: &CommandPaletteLayout, position: Position) -> bool {
        let Ok(y) = usize::try_from(position.line()) else {
            return false;
        };
        let x = position.column();
        if !layout.rect.contains(x, y) {
            return false;
        }
        if let Some(agent) = &layout.agent {
            let origin_x = layout.rect.x + layout.border + agent.padding;
            let origin_y = layout.rect.y + layout.border;
            return x
                .checked_sub(origin_x)
                .zip(y.checked_sub(origin_y))
                .is_some_and(|(x, y)| agent.mouse_control(x, y));
        }
        if let Some(form) = self.frame.form() {
            if !(layout.options_y..layout.options_y + layout.options_rows).contains(&y) {
                return false;
            }
            use unicode_width::UnicodeWidthStr;
            let left = layout.rect.x + layout.border;
            let right = layout.rect.x + layout.rect.cols.saturating_sub(layout.border);
            let index = layout.first_option + y - layout.options_y;
            if let Some(field) = form.fields.get(index) {
                let prefix = inline(&field.label).text.width() + 2;
                let end = match &field.value {
                    FieldValue::Text(_) => right,
                    FieldValue::Choice { .. } => {
                        (left + prefix + field.text_value().width() + 4).min(right)
                    },
                };
                return (left + prefix..end).contains(&x);
            }
            let label = if form.confirmation && index == form.fields.len() {
                "Cancel"
            } else if index == form.fields.len() + usize::from(form.confirmation) {
                &form.submit
            } else {
                form.actions
                    .get(index - form.fields.len() - 1 - usize::from(form.confirmation))
                    .map(|action| action.1.as_str())
                    .unwrap_or_default()
            };
            return (left..(left + inline(label).text.width()).min(right)).contains(&x);
        }
        self.frame.text().is_none()
            && y == layout.input_y
            && (layout.rect.x + layout.border + 2
                ..layout.rect.x + layout.rect.cols.saturating_sub(layout.border))
                .contains(&x)
    }

    /// Transient UI state, separate from the history reply and pane manifest.
    pub fn set_agent_header_flash(&mut self, live_id: Option<String>, flash: bool) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.live_id = live_id;
            agent.hook_flash = flash;
        }
    }

    /// Whether a flashing agent's marker is on screen. This measures a fresh layout for
    /// `surface` without storing it, so asking never moves the palette's paging or anchors.
    pub fn has_visible_flashing_agent(
        &self,
        surface: Viewport,
        arrow_fonts: bool,
        flashing_ids: &std::collections::HashSet<String>,
    ) -> bool {
        let (layout, memo) = self.measure(surface);
        match &self.frame.mode {
            PaletteMode::Agent(agent) => {
                agent.shows_header()
                    && agent
                        .live_id
                        .as_ref()
                        .is_some_and(|id| flashing_ids.contains(id))
                    && agent.header_flashes(layout.rect, layout.border, arrow_fonts)
            },
            PaletteMode::Text(_) | PaletteMode::List { form: Some(_), .. } => false,
            PaletteMode::List { form: None, .. } => layout.result_rows.iter().any(|row| {
                let ResultRow::Entry(index, line) = row else {
                    return false;
                };
                let entry = &self.frame.entries[self.frame.matches[*index]];
                flashing_ids.contains(&entry.id)
                    && self.agent_presentation(*index).is_some_and(|agent| {
                        agent
                            .lines(
                                memo.result_width,
                                self.entry_line_limit(*index, layout.options_rows),
                            )
                            .get(*line)
                            .is_some_and(|line| line.text.starts_with('●'))
                    })
            }),
        }
    }

    pub fn set_agent_history(
        &mut self,
        header: yinz_bus::command_palette::HistoryHeader,
        events: Vec<yinz_bus::command_palette::HistoryEvent>,
        actions: Vec<Entry>,
        status: String,
    ) {
        self.frame.metadata = None;
        let searching = !self.frame.input.get_text().is_empty();
        let opening = header.clone();
        self.frame.open_agent(
            || opening,
            |agent| {
                agent.search_mode(searching);
                agent.newest = !searching && !actions.iter().any(|a| a.id.ends_with(":newer"));
                agent.update(header, events, actions, status);
            },
        );
    }
    pub fn refresh_agent_title(
        &mut self,
        pane: yinz_types::data::PaneInfo,
        project: String,
        branch: String,
    ) {
        if let Some(agent) = self.frame.agent_mut() {
            let header = &mut agent.header;
            header.task.clone_from(&pane.title);
            if let Some(presentation) = AgentPresentation::from_pane(&pane) {
                header.status = format!(
                    "[{}] · {} · {}",
                    presentation.pane_id,
                    presentation.provider,
                    match presentation.state {
                        yinz_types::agent::AgentState::Busy => "working",
                        yinz_types::agent::AgentState::Waiting => "needs input",
                        yinz_types::agent::AgentState::Idle => "idle",
                        yinz_types::agent::AgentState::Exited => "exited",
                    }
                );
            }
            if let Some(session) = pane
                .process
                .agent
                .as_ref()
                .and_then(|a| a.session_id.as_ref())
            {
                header.session_id = format!("session {session}");
            }
            header.live = Some(pane);
            header.project = project;
            header.branch = branch;
        }
    }
    pub fn set_agent_usage(&mut self, usage: yinz_types::agent::control::ProviderUsage) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.header.usage = Some(usage);
        }
    }
    pub fn open_agent_reader(&mut self, header: String, markdown: String, tool: String) {
        self.frame.open_agent(
            || yinz_bus::command_palette::HistoryHeader {
                name: String::new(),
                status: String::new(),
                location: String::new(),
                started: String::new(),
                details: String::new(),
                ..Default::default()
            },
            |agent| agent.reader(header, markdown, tool),
        );
    }
    pub fn agent_following(&self) -> bool {
        self.frame.agent().is_some_and(|a| a.following)
    }
    pub fn agent_prompt_text(&self) -> Option<String> {
        self.frame
            .agent()
            .and_then(|agent| agent.prompt_text().map(str::to_owned))
    }
    pub fn set_agent_prompt(&mut self, text: &str) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.set_prompt(text);
        }
    }
    pub fn agent_prompt_sent(&mut self) -> bool {
        if let Some(agent) = self.frame.agent_mut() {
            agent.prompt_sent();
            self.frame.error = None;
            true
        } else {
            false
        }
    }
    pub fn agent_first_revision(&self) -> Option<u64> {
        self.frame.agent().and_then(|a| a.first_revision())
    }
    pub fn agent_page_request(&mut self, following: bool) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.page_request(following);
        }
    }
    pub fn agent_retarget_run(&mut self) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.retarget_run();
        }
    }
    pub fn select_agent_revision(&mut self, revision: u64) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.select_revision(revision);
        }
    }
    pub fn scroll(&mut self, down: bool) {
        if self.frame.busy {
            return;
        }
        if let Some(agent) = self.frame.agent_mut() {
            agent.scroll(down, 3);
            return;
        }
        // Wheel input must not edit form fields or capture a key binding.
        if self.frame.form().is_some() {
            return;
        }
        let key = KeyWithModifier::new(if down { BareKey::Down } else { BareKey::Up });
        for _ in 0..3 {
            self.handle_key(key.clone());
        }
    }

    /// Recompute for the current selection using the last rendered dimensions.
    /// Wrapped entries contribute only one ID; headings and status rows contribute none.
    pub fn visible_entry_ids(&self) -> Vec<&str> {
        let mut ids = Vec::new();
        let memo = &self.frame.memo;
        for row in self.visible_result_rows(memo.page_rows, memo.result_width) {
            if let ResultRow::Entry(index, _) = row {
                let id = self.frame.entries[self.frame.matches[index]].id.as_str();
                if ids.last().copied() != Some(id) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    pub fn action_label(&self, id: &str) -> String {
        self.frame
            .form()
            .filter(|form| form.id == id)
            .map(|form| form.title.clone())
            .or_else(|| {
                self.frame
                    .entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.label.clone())
            })
            .map(|label| plain_text(&label))
            .unwrap_or_else(|| "Palette action".into())
    }

    pub fn update_form_values(&mut self, values: &[String]) {
        if let Some(form) = self.frame.form_mut() {
            for (field, value) in form.fields.iter_mut().zip(values) {
                if let FieldValue::Text(input) = &mut field.value {
                    *input = TextInput::new(value.clone());
                }
            }
        }
    }

    pub fn form_values(&self) -> Option<(&str, Vec<String>)> {
        self.frame.form().map(|form| {
            (
                form.id.as_str(),
                form.fields.iter().map(Field::text_value).collect(),
            )
        })
    }

    pub fn query(&self) -> &str {
        self.frame.input.get_text()
    }

    pub fn is_root(&self) -> bool {
        self.frame.view == 0 && self.frame.picker.is_none() && self.frame.form().is_none()
    }

    /// The palette opened at this view, so no earlier view lies under it.
    fn is_first_page(&self) -> bool {
        self.frame.view != 0 && self.frames.is_empty()
    }

    /// The root as it opens. Its entries wait for a search or for the arrow keys, and Enter
    /// chooses nothing.
    fn is_unsearched_root(&self) -> bool {
        self.is_root()
            && self.query().is_empty()
            && !self.frame.browsing
            && self.frame.metadata.is_none()
            && self.frame.description.is_empty()
            && self.frame.text().is_none()
            && self.frame.agent().is_none()
    }

    /// Only the input line shows. A message needs the footer, and so the full layout.
    fn is_compact(&self) -> bool {
        self.is_unsearched_root() && self.frame.error.is_none()
    }

    pub fn set_entries(&mut self, entries: Vec<Entry>) {
        if self.frame.view != 0 || self.frame.native_entries == entries {
            return;
        }
        self.frame.native_entries = entries;
        self.rebuild_entries();
    }

    pub fn set_sections(&mut self, sections: Vec<PluginSection>) {
        if self.frame.sections == sections {
            return;
        }
        self.frame.sections = sections;
        self.rebuild_entries();
    }

    /// Show freshly ranked results from the top, whatever row the last ranking had selected.
    pub fn set_ranked_section(&mut self, section: PluginSection) {
        self.frame.table_top_entry.take();
        self.frame.selection_explicit = false;
        self.frame.selected = 0;
        self.set_sections(vec![section]);
    }

    pub fn set_section_status(&mut self, status: Option<String>) {
        if let Some(section) = self.frame.sections.first_mut() {
            section.status = status;
            self.rebuild_entries();
        }
    }

    /// Show the rows of a provider that replaces them while they are on screen. `status_ids`
    /// names the entries that are not destinations, and `answered` the query these rows answer.
    pub fn set_source_section(
        &mut self,
        section: PluginSection,
        status_ids: std::collections::BTreeSet<String>,
        answered: Option<String>,
    ) {
        let held = self.held_id().map(str::to_owned);
        let was_status = !self.frame.selection_explicit
            && self
                .selected_entry()
                .is_some_and(|entry| self.is_status(&entry.id));
        let source = self.frame.source.get_or_insert_default();
        source.status_ids = status_ids;
        source.answered = answered;
        if let Some(PaletteError::Status { id, text }) = &self.frame.error
            && !(self.is_status(id)
                && section
                    .entries
                    .iter()
                    .any(|entry| entry.id == *id && status_text(entry) == *text))
        {
            self.frame.error = None;
        }
        let sections = vec![section];
        if self.frame.sections == sections {
            return;
        }
        self.frame.sections = sections;
        self.rebuild_entries_keeping(held);
        if was_status
            && !self.frame.selection_explicit
            && self
                .selected_entry()
                .is_some_and(|entry| !self.is_status(&entry.id))
            && let Some(source) = &mut self.frame.source
        {
            source.await_draw = true;
        }
    }

    /// The highlighted entry, if replacing the rows must not move the highlight to another one:
    /// the user chose it, or has seen it among the results of the current query.
    pub fn held_id(&self) -> Option<&str> {
        let frame = &self.frame;
        let id = frame
            .matches
            .get(frame.selected)
            .map(|i| frame.entries[*i].id.as_str())?;
        let seen = match &frame.source {
            Some(source) if source.selection_required.is_some() => return None,
            Some(source) => {
                source.answered.as_deref() == Some(self.query())
                    && source.drawn.as_deref() == Some(id)
                    && !source.status_ids.contains(id)
            },
            None => false,
        };
        (frame.selection_explicit || seen).then_some(id)
    }

    /// Record that the user can see the highlighted entry of `layout`.
    pub fn mark_drawn(&mut self, layout: &CommandPaletteLayout) {
        let Some(id) = self.selected_entry().map(|entry| entry.id.clone()) else {
            return;
        };
        let selected = self.frame.selected;
        if let Some(source) = &mut self.frame.source
            && layout
                .result_rows
                .iter()
                .any(|row| matches!(row, ResultRow::Entry(index, 0) if *index == selected))
        {
            source.drawn = Some(id);
            source.await_draw = false;
        }
    }

    fn is_status(&self, id: &str) -> bool {
        self.frame
            .source
            .as_ref()
            .is_some_and(|source| source.status_ids.contains(id))
    }

    fn selection_required(&self) -> bool {
        self.frame
            .source
            .as_ref()
            .is_some_and(|source| source.selection_required.is_some())
    }

    /// The best match, passing over rows that are not destinations.
    fn automatic_row(&self) -> usize {
        self.frame
            .matches
            .iter()
            .position(|i| !self.is_status(&self.frame.entries[*i].id))
            .unwrap_or(0)
    }

    fn rebuild_entries(&mut self) {
        self.rebuild_entries_keeping(self.held_id().map(str::to_owned));
    }

    /// Match the current entries again and keep `held` highlighted.
    fn rebuild_entries_keeping(&mut self, held: Option<String>) {
        self.frame.entries = self
            .frame
            .native_entries
            .iter()
            .chain(self.frame.sections.iter().flat_map(|s| &s.entries))
            .cloned()
            .collect();
        self.frame.entry_sections = std::iter::repeat_n(None, self.frame.native_entries.len())
            .chain(
                self.frame
                    .sections
                    .iter()
                    .enumerate()
                    .flat_map(|(i, section)| std::iter::repeat_n(Some(i), section.entries.len())),
            )
            .collect();
        self.rematch();
        let kept = held.as_ref().and_then(|id| {
            self.frame
                .matches
                .iter()
                .position(|i| self.frame.entries[*i].id == *id)
        });
        if let Some(index) = kept {
            self.frame.selected = index;
        } else {
            self.frame.selection_explicit = false;
            if held.is_some()
                && let Some(source) = &mut self.frame.source
            {
                source.selection_required = Some(self.frame.input.get_text().to_owned());
                // An earlier message must not hide the request to select again.
                self.frame.error = None;
            }
            // `rematch` left the index of a row that is gone within the remaining rows.
            if !self.selection_required() {
                self.frame.selected = self.automatic_row();
            }
        }
        self.normalize_region_selection();
    }

    pub fn push_view(&mut self, id: u64, title: String) {
        let mut previous = std::mem::replace(
            &mut self.frame,
            PaletteFrame {
                view: id,
                title: Some(title),
                ..PaletteFrame::default()
            },
        );
        previous.busy = false;
        previous.pending = false;
        self.frames.push(previous);
    }

    /// Show a view with nothing under it. Text typed into the view it replaces stays, and
    /// searches the new one.
    pub fn open_first_page(&mut self, id: u64, title: String) {
        self.frames.clear();
        self.frame = PaletteFrame {
            view: id,
            title: Some(title),
            input: std::mem::take(&mut self.frame.input),
            ..PaletteFrame::default()
        };
    }

    pub fn open_text(&mut self, text: String) {
        self.frame.mode = match std::mem::take(&mut self.frame.mode) {
            // A refreshed document keeps the reader's place.
            PaletteMode::Text(view) => PaletteMode::Text(TextView { text, ..view }),
            _ => PaletteMode::Text(TextView { text, offset: 0 }),
        };
    }

    pub fn reset_to_root(&mut self) {
        while self.frame.view != 0 {
            // A first page has no root under it, so it gives way to a fresh one.
            self.frame = self.frames.pop().unwrap_or_default();
        }
        self.frame.busy = false;
        self.frame.pending = false;
    }

    pub fn select_id(&mut self, id: &str) {
        if let Some(index) = self
            .frame
            .matches
            .iter()
            .position(|i| self.frame.entries[*i].id == id)
        {
            self.select_row(&ResultRow::Entry(index, 0));
        }
    }

    pub fn set_query(&mut self, query: String) {
        self.frame.input = TextInput::new(query);
        self.rematch_query();
    }

    pub fn clear_searches(&mut self) {
        self.clear_view_search();
        // Each saved view rematches its own entries, so bring it forward for the clear.
        for index in 0..self.frames.len() {
            std::mem::swap(&mut self.frame, &mut self.frames[index]);
            self.clear_view_search();
            std::mem::swap(&mut self.frame, &mut self.frames[index]);
        }
    }

    fn clear_view_search(&mut self) {
        self.set_query(String::new());
        for (_, input, selected) in &mut self.frame.saved_search {
            *input = TextInput::default();
            *selected = None;
        }
    }

    /// The view's id; 0 is the native root list.
    pub fn view(&self) -> u64 {
        self.frame.view
    }

    pub fn busy(&self) -> bool {
        self.frame.busy
    }

    pub fn set_busy(&mut self, busy: bool) {
        self.frame.busy = busy;
    }

    pub fn pending(&self) -> bool {
        self.frame.pending
    }

    pub fn set_pending(&mut self, pending: bool) {
        self.frame.pending = pending;
    }

    pub fn agent_metadata(
        &self,
    ) -> &std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
        &self.frame.agent_metadata
    }

    pub fn set_agent_metadata(
        &mut self,
        metadata: std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>>,
    ) {
        self.frame.agent_metadata = metadata;
    }

    pub fn agent_presentations(&self) -> &std::collections::BTreeMap<String, AgentPresentation> {
        &self.frame.agent_presentations
    }

    pub fn set_agent_presentations(
        &mut self,
        presentations: std::collections::BTreeMap<String, AgentPresentation>,
    ) {
        self.frame.agent_presentations = presentations;
    }

    /// Detail text shown between the description and the results, or a confirmation's title.
    pub fn metadata(&self) -> Option<&str> {
        self.frame.metadata.as_deref()
    }

    pub fn set_metadata(&mut self, metadata: Option<String>) {
        self.frame.metadata = metadata;
    }

    pub fn description(&self) -> &str {
        &self.frame.description
    }

    pub fn set_description(&mut self, description: String) {
        self.frame.description = description;
    }

    /// Table columns and each entry's cells; empty columns show a plain list.
    pub fn set_table(
        &mut self,
        columns: Vec<yinz_types::command_palette::Column>,
        cells: std::collections::BTreeMap<String, Vec<String>>,
    ) {
        self.frame.columns = columns;
        self.frame.table_cells = cells;
    }

    pub fn current_project(&self) -> Option<&str> {
        self.current_project.as_deref()
    }

    pub fn set_current_project(&mut self, project: Option<String>) {
        self.current_project = project;
    }

    pub fn theme_picker(&self) -> bool {
        self.frame.picker == Some(EntryKind::Theme)
    }

    pub fn agent_picker(&self) -> bool {
        self.frame.picker == Some(EntryKind::Agent)
    }

    fn awaiting_source_selection(&self) -> bool {
        !self.frame.selection_explicit
            && self
                .frame
                .source
                .as_ref()
                .is_some_and(|source| source.answered.as_deref() != Some(self.query()))
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        if self.frame.selected_status.is_some() || self.selection_required() {
            return None;
        }
        self.frame
            .matches
            .get(self.frame.selected)
            .map(|i| &self.frame.entries[*i])
            .filter(|entry| self.in_focused_region(entry))
    }

    fn in_focused_region(&self, entry: &Entry) -> bool {
        self.frame.metadata.is_none()
            || (self.frame.metadata_focus != 0
                && entry.id.contains("event:") == (self.frame.metadata_focus == 1))
    }

    fn normalize_region_selection(&mut self) {
        if self.frame.metadata.is_none() || self.frame.metadata_focus == 0 {
            return;
        }
        if self.selected_entry().is_none() {
            self.frame.selected = self
                .frame
                .matches
                .iter()
                .position(|i| self.in_focused_region(&self.frame.entries[*i]))
                .unwrap_or(self.frame.matches.len());
        }
        self.frame.selected_status = None;
    }

    fn ranked_root_search(&self) -> bool {
        self.is_root() && !self.frame.input.get_text().trim().is_empty()
    }

    /// Configure the worktree view's creation row and navigation rows hidden during search.
    pub fn set_worktree_creation(&mut self, id: String, navigation: Vec<String>) {
        if let Some(entry) = self.frame.entries.iter().find(|entry| entry.id == id) {
            // Only list views offer worktree creation.
            if let PaletteMode::List { worktree, .. } = &mut self.frame.mode {
                *worktree = Some(WorktreeCreation {
                    id,
                    label: entry.label.clone(),
                    navigation,
                });
                self.rematch();
            }
        }
    }

    pub fn worktree_creation_values(&self, id: &str) -> Vec<String> {
        if self
            .frame
            .worktree()
            .is_some_and(|creation| creation.id == id)
            && !self.query().trim().is_empty()
        {
            vec![self.query().to_owned()]
        } else {
            vec![]
        }
    }

    fn rematch(&mut self) {
        let worktree_search = self.frame.worktree().is_some() && !self.query().trim().is_empty();
        if let Some(WorktreeCreation { id, label, .. }) = self.frame.worktree() {
            let label = if worktree_search {
                escape_literal(&format!("Create worktree ‘{}’", self.query()))
            } else {
                label.clone()
            };
            let id = id.clone();
            if let Some(entry) = self.frame.entries.iter_mut().find(|entry| entry.id == id) {
                entry.label = label;
            }
        }
        let agent_query = yinz_bus::command_palette::query::AgentQuery::parse(
            self.frame.input.get_text(),
            yinz_bus::command_palette::query::LIVE_FIELDS,
        );
        let pattern = Pattern::new(
            self.frame.input.get_text(),
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        let agent_pattern = Pattern::new(
            agent_query.as_ref().map(|q| q.text.as_str()).unwrap_or(""),
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        );
        if (self.is_root() || self.agent_picker())
            && self.frame.form().is_none()
            && let Err(error) = &agent_query
        {
            self.set_error(error.clone());
        }
        let ranked_root_search = self.ranked_root_search();
        let mut buffer = Vec::new();
        let mut matches: Vec<_> = self
            .frame
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                self.frame.picker.map_or(
                    !matches!(
                        entry.kind,
                        EntryKind::Theme
                            | EntryKind::TabGroup
                            | EntryKind::Project
                            | EntryKind::WarpTabSession
                            | EntryKind::WarpPaneSession
                            | EntryKind::WarpTab
                            | EntryKind::WarpPane
                    ),
                    |kind| {
                        entry.kind == kind
                            || (kind == EntryKind::Agent && entry.id == "agent-filters")
                            || (kind == EntryKind::Session
                                && entry.kind == EntryKind::ExitedSession)
                    },
                )
            })
            .filter_map(|(index, entry)| {
                if let Some(WorktreeCreation {
                    id: create,
                    navigation,
                    ..
                }) = self.frame.worktree()
                {
                    if worktree_search {
                        if entry.id == *create {
                            return Some((index, 0));
                        }
                        if navigation.contains(&entry.id) {
                            return None;
                        }
                    } else {
                        return Some((index, 0));
                    }
                }
                if self.frame.picker == Some(EntryKind::Agent) && entry.id == "agent-filters" {
                    return Some((index, u32::MAX));
                }
                let section = self.frame.entry_sections[index].map(|i| &self.frame.sections[i]);
                let semantic = section.is_some_and(|s| s.semantic);
                if semantic && !ranked_root_search {
                    return Some((index, 0));
                }
                let pattern = if entry.kind == EntryKind::Agent {
                    let query = agent_query.as_ref().ok()?;
                    if !self
                        .frame
                        .agent_metadata
                        .get(&entry.id)
                        .is_some_and(|m| query.matches(m))
                    {
                        return None;
                    }
                    &agent_pattern
                } else {
                    &pattern
                };
                std::iter::once(&inline(&entry.label).text)
                    .chain(entry.aliases.iter())
                    .chain(
                        self.frame
                            .agent_presentations
                            .get(&entry.id)
                            .filter(|_| entry.kind == EntryKind::Agent)
                            .into_iter()
                            .flat_map(|agent| [&agent.project, &agent.branch]),
                    )
                    .chain(section.filter(|_| ranked_root_search).map(|s| &s.title))
                    .filter_map(|text| {
                        pattern.score(Utf32Str::new(text, &mut buffer), &mut self.matcher)
                    })
                    .max()
                    .or_else(|| semantic.then_some(0))
                    .map(|score| (index, score))
            })
            .collect();
        // Search agents by relevance, with exact project/worktree matches in a
        // separate tier above every fuzzy score. Stable ties retain panel order.
        // Keep the agent slots so other kinds retain their ranking and placement.
        let mut ordered_agents: Vec<_> = matches
            .iter()
            .filter(|(index, _)| self.frame.entries[*index].kind == EntryKind::Agent)
            .copied()
            .collect();
        if let Ok(query) = &agent_query
            && !query.text.trim().is_empty()
        {
            ordered_agents.sort_by_cached_key(|(index, score)| {
                std::cmp::Reverse((
                    self.agent_exact_location_match(&self.frame.entries[*index], &query.text),
                    *score,
                ))
            });
        }
        matches.sort_by_key(|(index, score)| {
            let section = self.frame.entry_sections[*index];
            let group = match self.frame.entries[*index].kind {
                EntryKind::Plugin if ranked_root_search && *score > 0 => 0,
                EntryKind::Plugin => 3 + section.unwrap_or(0),
                EntryKind::Session => 1,
                EntryKind::ExitedSession => 2,
                _ => 0,
            };
            (
                group,
                std::cmp::Reverse(if self.theme_picker() { 0 } else { *score }),
            )
        });
        let mut ordered_agents = ordered_agents.into_iter();
        self.frame.matches = matches
            .into_iter()
            .map(|(index, _)| {
                if self.frame.entries[index].kind == EntryKind::Agent {
                    ordered_agents.next().map_or(index, |(index, _)| index)
                } else {
                    index
                }
            })
            .collect();
        if worktree_search
            && let Some(WorktreeCreation { id: create, .. }) = self.frame.worktree()
            && let Some(position) = self
                .frame
                .matches
                .iter()
                .position(|i| self.frame.entries[*i].id == *create)
        {
            let index = self.frame.matches.remove(position);
            self.frame.matches.push(index);
        }
        self.frame.selected = self
            .frame
            .selected
            .min(self.frame.matches.len().saturating_sub(1));
        self.frame.selected_status = if self.frame.matches.is_empty() && self.frame.picker.is_none()
        {
            self.frame
                .sections
                .iter()
                .position(|section| section.status.is_some())
        } else {
            None
        };
    }

    fn agent_exact_location_match(&self, entry: &Entry, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        let metadata = self.frame.agent_metadata.get(&entry.id);
        let presentation = self.frame.agent_presentations.get(&entry.id);
        metadata
            .into_iter()
            .flat_map(|metadata| [metadata.get("project"), metadata.get("directory")])
            .flatten()
            .map(String::as_str)
            .chain(
                presentation
                    .into_iter()
                    .flat_map(|agent| [agent.project.as_str(), agent.branch.as_str()]),
            )
            .any(|value| value.to_lowercase() == query)
            || metadata
                .and_then(|metadata| metadata.get("directory"))
                .and_then(|directory| directory.trim_end_matches('/').rsplit('/').next())
                .is_some_and(|name| name.to_lowercase() == query)
    }

    pub fn open_picker(&mut self, kind: EntryKind) {
        let selected = self
            .selected_entry()
            .filter(|_| self.frame.selection_explicit)
            .map(|entry| entry.id.clone());
        self.frame.saved_search.push((
            self.frame.picker,
            std::mem::take(&mut self.frame.input),
            selected,
        ));
        self.frame.picker = Some(kind);
        self.frame.selection_explicit = false;
        self.frame.selected = 0;
        self.frame.error = None;
        self.rematch();
    }

    pub fn open_form(&mut self, form: Form) {
        let help = form
            .fields
            .iter()
            .filter_map(|f| {
                f.input_options
                    .as_ref()
                    .filter(|o| !o.help.is_empty() || !o.error.is_empty())
                    .map(|o| format!("{}: {} {}", f.label, o.help, o.error))
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        if !help.trim().is_empty() {
            self.frame.metadata = Some(help);
        }
        match &mut self.frame.mode {
            PaletteMode::List { form: open, .. } => *open = Some(form),
            mode => {
                *mode = PaletteMode::List {
                    worktree: None,
                    form: Some(form),
                }
            },
        }
        self.frame.error = None;
    }

    pub fn clear_error(&mut self) {
        self.frame.error = None;
    }

    /// Remove `message` if it is the error on screen, and show `replacement` instead. A different
    /// error stays.
    pub fn resolve_error(&mut self, message: &str, replacement: Option<String>) {
        if matches!(&self.frame.error, Some(PaletteError::Message(shown, _)) if shown == message) {
            self.frame.error = replacement.map(|text| PaletteError::Message(text, None));
        }
    }

    pub fn set_error(&mut self, error: String) {
        self.frame.error = Some(PaletteError::Message(error, None));
    }

    pub fn set_execution_error(&mut self, error: String, request: Arc<AtomicBool>) {
        self.frame.error = Some(PaletteError::Message(error, Some(request)));
    }

    pub fn resolve_execution_error(&mut self, message: &str, request: &Arc<AtomicBool>) {
        if let Some(PaletteError::Message(shown, Some(origin))) = &self.frame.error
            && shown == message
            && Arc::ptr_eq(origin, request)
        {
            self.clear_error();
        }
    }

    pub fn back(&mut self) -> Outcome {
        self.frame.error = None;
        if self.theme_picker() && self.frame.form().is_some() {
            return Outcome::Cancel;
        }
        if self.frame.busy {
            return Outcome::Cancel;
        }
        if self.is_first_page() {
            return Outcome::Dismiss;
        }
        if self.frame.pending && !self.is_root() {
            return Outcome::Cancel;
        }
        let PaletteFrame { mode, input, .. } = &mut self.frame;
        if let PaletteMode::Agent(agent) = mode
            && agent.back(input)
        {
            return Outcome::None;
        }
        if let Some(previous) = self.frames.pop() {
            self.frame = previous;
            return Outcome::None;
        }
        if let PaletteMode::List { form, .. } = &mut self.frame.mode
            && form.take().is_some()
        {
            self.frame.metadata = None;
            return Outcome::None;
        }
        if let Some((picker, input, selected)) = self.frame.saved_search.pop() {
            self.frame.input = input;
            self.frame.picker = picker;
            self.rematch();
            let selected = selected.and_then(|id| {
                self.frame
                    .matches
                    .iter()
                    .position(|i| self.frame.entries[*i].id == id)
            });
            self.frame.selection_explicit = selected.is_some();
            self.frame.selected = selected.unwrap_or(0);
            Outcome::None
        } else {
            Outcome::Dismiss
        }
    }

    pub fn handle_key(&mut self, key: KeyWithModifier) -> Outcome {
        if !self.frame.busy
            && let Some(outcome) = self.form_field_key(&key)
        {
            return outcome;
        }
        if key.bare_key == BareKey::Esc {
            return self.back();
        }
        if self.frame.busy {
            return Outcome::None;
        }
        let PaletteFrame {
            mode, view, input, ..
        } = &mut self.frame;
        if let PaletteMode::Agent(agent) = mode {
            return agent.key(&key, *view, input);
        }
        let key = match key.bare_key {
            BareKey::Char('n') if key.has_only_modifiers(&[KeyModifier::Ctrl]) => {
                KeyWithModifier::new(BareKey::Down)
            },
            BareKey::Char('p') if key.has_only_modifiers(&[KeyModifier::Ctrl]) => {
                KeyWithModifier::new(BareKey::Up)
            },
            _ => key,
        };
        if self.description_key(&key) || self.metadata_key(&key) {
            return Outcome::None;
        }
        if self.frame.text().is_some() {
            self.text_key(&key);
            return Outcome::None;
        }
        // Leave Alt/Super character chords to palette shortcuts.
        if matches!(key.bare_key, BareKey::Char(_))
            && (key.has_modifiers(&[KeyModifier::Alt]) || key.has_modifiers(&[KeyModifier::Super]))
        {
            return Outcome::None;
        }
        if self.frame.form().is_some() {
            self.form_key(key)
        } else {
            self.list_key(key)
        }
    }

    /// Keys a form field takes before Esc: key capture and multiline line breaks.
    fn form_field_key(&mut self, key: &KeyWithModifier) -> Option<Outcome> {
        let field = self
            .frame
            .form_mut()
            .and_then(|f| f.fields.get_mut(f.selected))?;
        if field.capturing {
            if let FieldValue::Text(input) = &mut field.value {
                input.set_text(key.to_string());
            }
            field.capturing = false;
            return Some(Outcome::None);
        }
        if field
            .input_options
            .as_ref()
            .is_some_and(|o| o.kind == "key")
            && key.bare_key == BareKey::F(2)
        {
            field.capturing = true;
            return Some(Outcome::None);
        }
        if field
            .input_options
            .as_ref()
            .is_some_and(|o| o.kind == "multiline")
            && key.bare_key == BareKey::Enter
            && key.has_only_modifiers(&[KeyModifier::Shift])
        {
            if let FieldValue::Text(input) = &mut field.value {
                insert_multiline(input, "\n");
            }
            return Some(Outcome::None);
        }
        None
    }

    /// Alt+PgUp/PgDn pages a long description in any non-agent mode.
    fn description_key(&mut self, key: &KeyWithModifier) -> bool {
        if self.frame.description.is_empty()
            || !key.has_only_modifiers(&[KeyModifier::Alt])
            || !matches!(key.bare_key, BareKey::PageUp | BareKey::PageDown)
        {
            return false;
        }
        let page = self.frame.memo.description_rows.max(1);
        let end = self.frame.memo.description_total.saturating_sub(page);
        let offset = self.frame.description_offset.min(end);
        self.frame.description_offset = if key.bare_key == BareKey::PageDown {
            offset.saturating_add(page).min(end)
        } else {
            offset.saturating_sub(page)
        };
        true
    }

    /// Agent info's metadata, timeline and actions regions, outside a form.
    fn metadata_key(&mut self, key: &KeyWithModifier) -> bool {
        if self.frame.form().is_some() || self.frame.metadata.is_none() {
            return false;
        }
        if key.bare_key == BareKey::Tab {
            self.frame.metadata_focus = (self.frame.metadata_focus
                + if key.has_modifiers(&[KeyModifier::Shift]) {
                    2
                } else {
                    1
                })
                % 3;
            self.normalize_region_selection();
            return true;
        }
        if self.frame.metadata_focus == 0 {
            let page = self.frame.memo.metadata_rows.max(1);
            let offset = &mut self.frame.metadata_offset;
            *offset = (*offset).min(self.frame.memo.metadata_total.saturating_sub(page));
            match key.bare_key {
                BareKey::Up => *offset = offset.saturating_sub(1),
                BareKey::Down => *offset = offset.saturating_add(1),
                BareKey::PageUp => *offset = offset.saturating_sub(page),
                BareKey::PageDown => *offset = offset.saturating_add(page),
                BareKey::Home => *offset = 0,
                BareKey::End => *offset = usize::MAX,
                _ => {},
            }
            return true;
        }
        if !matches!(
            key.bare_key,
            BareKey::Up
                | BareKey::Down
                | BareKey::PageUp
                | BareKey::PageDown
                | BareKey::Home
                | BareKey::End
        ) {
            return false;
        }
        self.normalize_region_selection();
        if matches!(key.bare_key, BareKey::PageUp | BareKey::PageDown) {
            self.page_selection(key.bare_key == BareKey::PageDown);
            return true;
        }
        let region: Vec<_> = self
            .frame
            .matches
            .iter()
            .enumerate()
            .filter(|(_, i)| self.in_focused_region(&self.frame.entries[**i]))
            .map(|(position, _)| position)
            .collect();
        if !region.is_empty() {
            let current = region
                .iter()
                .position(|i| *i == self.frame.selected)
                .unwrap_or(0);
            let next = match key.bare_key {
                BareKey::Up => current.saturating_sub(1),
                BareKey::Down => current.saturating_add(1),
                BareKey::Home => 0,
                BareKey::End => region.len() - 1,
                _ => current,
            };
            self.frame.selection_explicit = true;
            self.frame.selected = region[next.min(region.len() - 1)];
            self.frame.selected_status = None;
        }
        true
    }

    fn text_key(&mut self, key: &KeyWithModifier) {
        let page = self.frame.memo.page_rows.max(1);
        let end = self.frame.memo.text_rows.saturating_sub(page);
        let PaletteMode::Text(text) = &mut self.frame.mode else {
            return;
        };
        let offset = &mut text.offset;
        *offset = (*offset).min(end);
        match key.bare_key {
            BareKey::Up => *offset = offset.saturating_sub(1),
            BareKey::Down => *offset = (*offset + 1).min(end),
            BareKey::PageUp => *offset = offset.saturating_sub(page),
            BareKey::PageDown => *offset = offset.saturating_add(page).min(end),
            BareKey::Home => *offset = 0,
            BareKey::End => *offset = end,
            _ => {},
        }
    }

    fn form_key(&mut self, key: KeyWithModifier) -> Outcome {
        let PaletteFrame {
            mode: PaletteMode::List {
                form: Some(form), ..
            },
            choice_input,
            error,
            metadata_offset,
            memo,
            ..
        } = &mut self.frame
        else {
            return Outcome::None;
        };
        if form.confirmation && matches!(key.bare_key, BareKey::PageUp | BareKey::PageDown) {
            let page = memo.metadata_rows.max(1);
            *metadata_offset = (*metadata_offset).min(memo.metadata_total.saturating_sub(page));
            *metadata_offset = if key.bare_key == BareKey::PageDown {
                metadata_offset.saturating_add(page)
            } else {
                metadata_offset.saturating_sub(page)
            };
            return Outcome::None;
        }
        if let Some(Field {
            value: FieldValue::Choice { options, selected },
            ..
        }) = form.fields.get_mut(form.selected)
            && matches!(key.bare_key, BareKey::Char(_) | BareKey::Backspace)
        {
            choice_input.handle_key(key);
            let pattern = Pattern::new(
                choice_input.get_text(),
                CaseMatching::Ignore,
                Normalization::Smart,
                AtomKind::Fuzzy,
            );
            let mut buffer = Vec::new();
            if let Some((index, _)) = options
                .iter()
                .enumerate()
                .filter_map(|(i, value)| {
                    pattern
                        .score(Utf32Str::new(value, &mut buffer), &mut self.matcher)
                        .map(|score| (i, score))
                })
                .max_by_key(|(_, score)| *score)
            {
                *selected = index;
            }
            return Outcome::None;
        }
        if matches!(
            key.bare_key,
            BareKey::Up | BareKey::Down | BareKey::Tab | BareKey::Enter
        ) {
            *choice_input = TextInput::default();
        }
        match key.bare_key {
            BareKey::Up => form.selected = (form.selected + form.rows() - 1) % form.rows(),
            BareKey::Tab if key.has_modifiers(&[KeyModifier::Shift]) => {
                form.selected = (form.selected + form.rows() - 1) % form.rows();
            },
            BareKey::Down | BareKey::Tab => form.selected = (form.selected + 1) % form.rows(),
            BareKey::Enter => {
                if form.selected < form.fields.len() {
                    form.selected += 1;
                } else if form.confirmation && form.selected == form.fields.len() {
                    return self.back();
                } else {
                    for (index, field) in form.fields.iter().enumerate() {
                        if let Some(options) = &field.input_options
                            && options.kind == "number"
                            && field.text_value().parse::<i64>().ok().is_none_or(|v| {
                                options.minimum.is_some_and(|min| v < min)
                                    || options.maximum.is_some_and(|max| v > max)
                            })
                        {
                            let bounds = match (options.minimum, options.maximum) {
                                (Some(min), Some(max)) => format!("{min} to {max}"),
                                (Some(min), None) => format!("At least {min}"),
                                (None, Some(max)) => format!("At most {max}"),
                                (None, None) => String::new(),
                            };
                            *error = Some(PaletteError::Number {
                                bounds,
                                label: field.label.clone(),
                            });
                            form.selected = index;
                            return Outcome::None;
                        }
                    }
                    return Outcome::Submit {
                        id: form
                            .actions
                            .get(form.selected.saturating_sub(
                                form.fields.len() + 1 + usize::from(form.confirmation),
                            ))
                            .filter(|_| {
                                form.selected > form.fields.len() + usize::from(form.confirmation)
                            })
                            .map(|a| a.0.clone())
                            .unwrap_or_else(|| form.id.clone()),
                        values: form.fields.iter().map(Field::text_value).collect(),
                    };
                }
            },
            _ => {
                if let Some(field) = form.fields.get_mut(form.selected) {
                    match &mut field.value {
                        FieldValue::Text(input) => {
                            input.handle_key(key);
                        },
                        FieldValue::Choice { options, selected } if !options.is_empty() => {
                            match key.bare_key {
                                BareKey::Left => {
                                    *selected = (*selected + options.len() - 1) % options.len()
                                },
                                BareKey::Right => *selected = (*selected + 1) % options.len(),
                                _ => {},
                            }
                        },
                        _ => {},
                    }
                }
            },
        }
        Outcome::None
    }

    fn list_key(&mut self, key: KeyWithModifier) -> Outcome {
        if self.is_unsearched_root() {
            match key.bare_key {
                BareKey::Enter => return Outcome::None,
                BareKey::PageUp | BareKey::PageDown | BareKey::Up | BareKey::Down
                    if key.has_no_modifiers()
                        || matches!(key.bare_key, BareKey::PageUp | BareKey::PageDown) =>
                {
                    self.frame.browsing = true;
                    if let Some(row) = self.result_rows(1).first() {
                        self.select_row(row);
                    }
                    return Outcome::None;
                },
                _ => {},
            }
        }
        match key.bare_key {
            BareKey::Enter if key.has_only_modifiers(&[KeyModifier::Ctrl]) => {
                if let Some(entry) = self
                    .selected_entry()
                    .filter(|entry| entry.kind == EntryKind::Agent)
                {
                    return Outcome::FocusAgent(entry.id.clone());
                }
            },
            BareKey::PageUp | BareKey::PageDown => {
                self.page_selection(key.bare_key == BareKey::PageDown);
            },
            BareKey::Up | BareKey::Down if key.has_no_modifiers() => {
                let rows: Vec<_> = self
                    .result_rows(1)
                    .into_iter()
                    .filter(ResultRow::selectable)
                    .collect();
                let selected = rows
                    .iter()
                    .position(|row| self.row_anchors(row))
                    .unwrap_or(0);
                // With no row highlighted, the first press highlights one.
                let next = if self.selection_required() && self.frame.selected_status.is_none() {
                    selected
                } else if key.bare_key == BareKey::Up {
                    selected.saturating_sub(1)
                } else {
                    (selected + 1).min(rows.len().saturating_sub(1))
                };
                if let Some(row) = rows.get(next) {
                    self.select_row(row);
                }
            },
            BareKey::Enter if key.has_no_modifiers() => {
                if let Some(entry) = self.selected_entry() {
                    if self.awaiting_source_selection()
                        || self
                            .frame
                            .source
                            .as_ref()
                            .is_some_and(|source| source.await_draw)
                    {
                        return Outcome::None;
                    }
                    if self.is_status(&entry.id) {
                        self.frame.error = Some(PaletteError::Status {
                            id: entry.id.clone(),
                            text: status_text(entry),
                        });
                        return Outcome::None;
                    }
                    return Outcome::Activate(entry.id.clone());
                }
            },
            _ => {
                let before = self.frame.input.get_text().to_owned();
                self.frame.input.handle_key(key);
                if self.frame.input.get_text() != before {
                    self.rematch_query();
                }
            },
        }
        Outcome::None
    }

    pub fn insert_text(&mut self, text: &str) {
        if self.frame.busy
            || self.frame.text().is_some()
            || self.frame.agent().is_some_and(|a| a.is_reader())
        {
            return;
        }
        let PaletteFrame { mode, input, .. } = &mut self.frame;
        if let PaletteMode::Agent(agent) = mode {
            agent.insert_text(input, text);
            return;
        }
        if let Some(field) = self
            .frame
            .form_mut()
            .and_then(|f| f.fields.get_mut(f.selected))
            && field
                .input_options
                .as_ref()
                .is_some_and(|o| o.kind == "multiline" || o.kind == "text")
        {
            if let FieldValue::Text(input) = &mut field.value {
                insert_multiline(input, text);
            }
            return;
        }
        let text: String = text
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        if let Some(form) = self.frame.form_mut() {
            if let Some(Field {
                value: FieldValue::Text(input),
                ..
            }) = form.fields.get_mut(form.selected)
            {
                input.insert_text(&text);
            }
        } else {
            self.frame.input.insert_text(&text);
            self.rematch_query();
        }
    }

    fn rematch_query(&mut self) {
        self.frame.table_top_entry.take();
        if self.is_root() {
            self.frame.browsing = false;
        }
        self.frame.selection_explicit = false;
        self.frame.error = None;
        let query = self.frame.input.get_text();
        if let Some(source) = &mut self.frame.source
            && source.selection_required.as_deref() != Some(query)
        {
            source.selection_required = None;
        }
        if !self.selection_required() {
            self.frame.selected = 0;
        }
        self.rematch();
        if !self.selection_required() {
            self.frame.selected = self.automatic_row();
        }
        self.normalize_region_selection();
    }

    fn selection(&self) -> usize {
        self.frame
            .form()
            .map_or(self.frame.selected, |form| form.selected)
    }

    fn row_selected(&self, row: &ResultRow) -> bool {
        match row {
            ResultRow::Entry(index, _) => {
                self.selected_entry().is_some() && *index == self.frame.selected
            },
            ResultRow::Status(section, _) => self.frame.selected_status == Some(*section),
            ResultRow::Heading(_) | ResultRow::Divider => false,
        }
    }

    /// The row that scrolling and arrow keys start from. A view that requires a selection keeps
    /// the place of the row that is gone.
    fn row_anchors(&self, row: &ResultRow) -> bool {
        self.row_selected(row)
            || (self.selection_required()
                && self.frame.selected_status.is_none()
                && matches!(row, ResultRow::Entry(index, _) if *index == self.frame.selected))
    }

    fn select_row(&mut self, row: &ResultRow) {
        match row {
            ResultRow::Entry(index, _) => {
                if let Some(source) = &mut self.frame.source {
                    source.selection_required = None;
                }
                self.frame.selection_explicit = true;
                self.frame.selected = *index;
                self.frame.selected_status = None;
            },
            ResultRow::Status(section, _) => self.frame.selected_status = Some(*section),
            ResultRow::Heading(_) | ResultRow::Divider => (),
        }
    }

    fn result_rows(&self, capacity: usize) -> Vec<ResultRow> {
        if capacity == 0 || self.frame.form().is_some() || self.frame.text().is_some() {
            return vec![];
        }
        let mut rows = Vec::new();
        let mut previous = (None, None);
        for (index, entry_index) in self.frame.matches.iter().enumerate() {
            let entry = &self.frame.entries[*entry_index];
            let section = self.frame.entry_sections[*entry_index];
            if entry.kind == EntryKind::Plugin && !self.ranked_root_search() {
                continue;
            }
            let label = if let Some(section) = section {
                Some(self.frame.sections[section].title.as_str())
            } else if self.frame.picker == Some(EntryKind::Session) {
                match entry.kind {
                    EntryKind::Session => Some("Live sessions"),
                    EntryKind::ExitedSession => Some("Exited sessions"),
                    _ => None,
                }
            } else if self.frame.picker.is_none() {
                entry.kind.parent_label()
            } else {
                None
            };
            if (section, label) != previous
                && capacity >= 2
                && self.frame.columns.is_empty()
                && let Some(label) = label
            {
                rows.push(ResultRow::Heading(label.into()));
            }
            // Only divide adjacent live-agent groups after filtering and ranking.
            // Waiting agents belong to the working group; exited agents stay unchanged.
            if (self.is_root() || self.agent_picker())
                && let Some(ResultRow::Entry(previous, _)) = rows.last()
                && matches!(
                    self.agent_presentation(*previous).map(|agent| agent.state),
                    Some(
                        yinz_types::agent::AgentState::Busy
                            | yinz_types::agent::AgentState::Waiting
                    )
                )
                && self.agent_presentation(index).map(|agent| agent.state)
                    == Some(yinz_types::agent::AgentState::Idle)
            {
                rows.push(ResultRow::Divider);
            }
            rows.push(ResultRow::Entry(index, 0));
            previous = (section, label);
        }
        if self.frame.picker.is_none() {
            for (section_index, section) in self.frame.sections.iter().enumerate() {
                let entries: Vec<_> = self
                    .frame
                    .matches
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| {
                        !self.ranked_root_search()
                            && self.frame.entry_sections[**entry] == Some(section_index)
                    })
                    .map(|(index, _)| ResultRow::Entry(index, 0))
                    .collect();
                if entries.is_empty() && section.status.is_none() {
                    continue;
                }
                if capacity >= 2 && self.frame.columns.is_empty() {
                    rows.push(ResultRow::Heading(section.title.clone()));
                }
                rows.extend(entries);
                if let Some(status) = &section.status {
                    rows.push(ResultRow::Status(section_index, status.clone()));
                }
            }
        }
        rows
    }

    /// Allocate in terminal cells. Collapse gaps first, then shrink preferred
    /// metadata widths so a flexible subject retains a useful share of the row.
    fn table_widths(&self, width: usize) -> (Vec<usize>, usize) {
        let count = self.frame.columns.len();
        if count == 0 {
            return (vec![], 0);
        }
        let gap = usize::from(width >= count * 2 - 1);
        let available = width.saturating_sub(gap * (count - 1));
        if available == 0 {
            return (vec![0; count], gap);
        }
        let mut widths: Vec<_> = self
            .frame
            .columns
            .iter()
            .map(|c| c.width.unwrap_or(1))
            .collect();
        let flexible = self.frame.columns.iter().position(|c| c.width.is_none());
        if let Some(index) = flexible {
            widths[index] = (available / 3).max(1);
        }
        if widths.iter().sum::<usize>() > available {
            // Find the common ceiling in logarithmic time instead of removing
            // thousands of cells individually on every measurement/render pass.
            let capped = |index: usize, width: usize, ceiling: usize| {
                width.min(ceiling).max(usize::from(Some(index) == flexible))
            };
            let mut low = 0;
            let mut high = widths.iter().copied().max().unwrap_or(0);
            while low < high {
                let ceiling = low + (high - low).div_ceil(2);
                let total: usize = widths
                    .iter()
                    .enumerate()
                    .map(|(i, width)| capped(i, *width, ceiling))
                    .sum();
                if total <= available {
                    low = ceiling;
                } else {
                    high = ceiling - 1;
                }
            }
            let total: usize = widths
                .iter()
                .enumerate()
                .map(|(i, width)| capped(i, *width, low))
                .sum();
            let mut remaining = available.saturating_sub(total);
            for (i, width) in widths.iter_mut().enumerate() {
                let reduced = capped(i, *width, low);
                // The old largest-first loop shrank later columns first on ties.
                let extra = usize::from(remaining > 0 && reduced == low && *width > reduced);
                *width = reduced + extra;
                remaining -= extra;
            }
        }
        if let Some(index) = flexible {
            widths[index] += available.saturating_sub(widths.iter().sum());
        }
        (widths, gap)
    }

    fn table_lines(&self, cells: &[String], width: usize, max_lines: usize) -> Vec<MdLine> {
        let (widths, gap) = self.table_widths(width);
        let columns: Vec<Vec<String>> = self
            .frame
            .columns
            .iter()
            .zip(&widths)
            .enumerate()
            .map(|(i, (column, width))| {
                let width = *width;
                if width == 0 {
                    return vec![String::new()];
                }
                // Cells are plain text, never Markdown. Normalize permitted whitespace.
                let text = cells
                    .get(i)
                    .cloned()
                    .unwrap_or_default()
                    .replace(['\n', '\t'], " ");
                let limit = column.max_lines.min(max_lines).max(1);
                let mut lines = if limit == 1 {
                    vec![MdLine::plain(&text)]
                } else {
                    wrap_inline(&MdLine::plain(&text), width)
                };
                let truncated =
                    lines.len() > limit || lines.iter().any(|l| terminal_width(&l.text) > width);
                lines.truncate(limit);
                if truncated && let Some(last) = lines.last_mut() {
                    last.text = format!("{}…", take_columns(&last.text, width.saturating_sub(1)));
                }
                lines
                    .into_iter()
                    .map(|line| take_columns(&line.text, width))
                    .collect()
            })
            .collect();
        let height = columns.iter().map(Vec::len).max().unwrap_or(1);
        (0..height)
            .map(|line| {
                let mut text = String::new();
                for (i, (column, width)) in columns.iter().zip(&widths).enumerate() {
                    if i > 0 {
                        text.push_str(&" ".repeat(gap));
                    }
                    let cell = column.get(line).map(String::as_str).unwrap_or_default();
                    text.push_str(cell);
                    text.push_str(&" ".repeat(width.saturating_sub(terminal_width(cell))));
                }
                MdLine::plain(text)
            })
            .collect()
    }

    fn entry_lines(&self, index: usize, width: usize, max_lines: usize) -> Vec<MdLine> {
        use unicode_width::UnicodeWidthStr;
        let entry = &self.frame.entries[self.frame.matches[index]];
        if !self.frame.columns.is_empty()
            && let Some(cells) = self.frame.table_cells.get(&entry.id)
        {
            return self.table_lines(cells, width.saturating_sub(2), max_lines);
        }
        let shortcut = take_columns(&entry.shortcut, width.saturating_sub(3));
        let width = width.saturating_sub(shortcut.width() + usize::from(!shortcut.is_empty()));
        let width = width - width.saturating_sub(1).min(2);
        if width == 0 {
            return vec![MdLine::blank()];
        }
        if let Some(agent) = self.agent_presentation(index) {
            return agent.lines(width, max_lines);
        }
        let label = inline(&entry.label);
        let mut lines = wrap_inline(&label, width);
        for line in lines.iter_mut().skip(1) {
            *line = std::mem::take(line).indent(2.min(width.saturating_sub(1)));
        }
        let truncated =
            lines.len() > max_lines || lines.iter().any(|line| line.text.width() > width);
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            if truncated {
                last.text = take_columns(&last.text, width.saturating_sub(1));
                last.styles.truncate(last.text.chars().count());
                append(last, &MdLine::plain("…"));
            } else if !entry.description.is_empty() {
                append(last, &MdLine::plain(" — "));
                append(last, &inline(&entry.description));
            }
        }
        lines
    }

    fn agent_presentation(&self, index: usize) -> Option<&AgentPresentation> {
        let entry = &self.frame.entries[self.frame.matches[index]];
        (entry.kind == EntryKind::Agent)
            .then(|| self.frame.agent_presentations.get(&entry.id))
            .flatten()
    }

    fn has_visible_focus_marker(&self, layout: &CommandPaletteLayout) -> bool {
        if self.frame.form().is_some()
            || self.frame.text().is_some()
            || self.frame.metadata.is_some()
        {
            return false;
        }
        layout.result_rows.iter().enumerate().any(|(row, result)| {
            let ResultRow::Entry(index, line) = result else {
                return false;
            };
            self.agent_presentation(*index)
                .is_some_and(|agent| agent.focused)
                && self
                    .entry_lines(
                        *index,
                        layout.rect.cols.saturating_sub(2 * layout.border),
                        self.entry_line_limit(*index, layout.options_rows)
                            .min(line + layout.result_rows.len() - row),
                    )
                    .get(*line)
                    .is_some_and(|line| line.text.contains('⌖'))
        })
    }

    fn entry_line_limit(&self, index: usize, capacity: usize) -> usize {
        let heading = usize::from(self.entry_heading(index).is_some());
        let entry = &self.frame.entries[self.frame.matches[index]];
        let limit =
            if self.frame.table_cells.contains_key(&entry.id) && !self.frame.columns.is_empty() {
                self.frame
                    .columns
                    .iter()
                    .map(|c| c.max_lines)
                    .max()
                    .unwrap_or(1)
            } else if self.agent_presentation(index).is_some() {
                5
            } else {
                2
            };
        capacity.saturating_sub(heading).clamp(1, limit)
    }

    fn entry_heading(&self, index: usize) -> Option<String> {
        if !self.frame.columns.is_empty() {
            return None;
        }
        let entry = &self.frame.entries[self.frame.matches[index]];
        if entry.kind == EntryKind::Plugin {
            self.frame.entry_sections[self.frame.matches[index]]
                .map(|i| self.frame.sections[i].title.clone())
        } else if self.frame.picker == Some(EntryKind::Session) {
            match entry.kind {
                EntryKind::Session => Some("Live sessions".into()),
                EntryKind::ExitedSession => Some("Exited sessions".into()),
                _ => None,
            }
        } else if self.frame.picker.is_none() {
            entry.kind.parent_label().map(String::from)
        } else {
            None
        }
    }

    fn wrapped_result_rows(&self, capacity: usize, width: usize) -> Vec<ResultRow> {
        let rows = self.result_rows(capacity);
        rows.into_iter()
            .flat_map(|row| {
                if let ResultRow::Entry(index, _) = row {
                    let max_lines = self.entry_line_limit(index, capacity);
                    (0..self.entry_lines(index, width, max_lines).len())
                        .map(|line| ResultRow::Entry(index, line))
                        .collect()
                } else {
                    vec![row]
                }
            })
            .collect()
    }

    fn page_selection(&mut self, down: bool) {
        let capacity = self
            .frame
            .memo
            .page_rows
            .saturating_sub(usize::from(!self.frame.columns.is_empty()))
            .max(1);
        let mut rows = self.wrapped_result_rows(capacity, self.frame.memo.result_width);
        if self.frame.metadata.is_some() {
            rows.retain(|row| {
                matches!(row, ResultRow::Entry(index, _)
                if self.in_focused_region(&self.frame.entries[self.frame.matches[*index]]))
            });
        }
        if rows.is_empty() {
            return;
        }
        let selected = rows
            .iter()
            .position(|row| self.row_anchors(row))
            .unwrap_or(0);
        let heading = match &rows[selected] {
            ResultRow::Entry(index, _) => self.entry_heading(*index).is_some(),
            ResultRow::Status(_, _) => true,
            ResultRow::Heading(_) | ResultRow::Divider => false,
        };
        let distance = capacity.saturating_sub(usize::from(heading)).max(1);
        let target = if down {
            selected
                .saturating_add(distance)
                .min(rows.len().saturating_sub(1))
        } else {
            selected.saturating_sub(distance)
        };
        let row = if down {
            rows[target..].iter().find(|row| row.selectable())
        } else {
            rows[..=target]
                .iter()
                .rev()
                .find(|row| row.selectable())
                .or_else(|| rows.iter().find(|row| row.selectable()))
        };
        if let Some(row) = row {
            self.select_row(row);
        }
    }

    fn visible_result_rows(&self, capacity: usize, width: usize) -> Vec<ResultRow> {
        if self.frame.columns.is_empty() || capacity < 2 {
            return self.visible_result_body(capacity, width);
        }
        let headers = self
            .frame
            .columns
            .iter()
            .map(|c| c.header.clone())
            .collect::<Vec<_>>();
        let header = self
            .table_lines(&headers, width.saturating_sub(2), 1)
            .first()
            .map(|l| format!("  {}", l.text))
            .unwrap_or_default();
        let mut rows = vec![ResultRow::Heading(header)];
        rows.extend(self.visible_result_body(capacity - 1, width));
        rows
    }

    fn visible_result_body(&self, capacity: usize, width: usize) -> Vec<ResultRow> {
        let rows = self.wrapped_result_rows(capacity, width);
        if rows.is_empty() {
            return rows;
        }
        let selected = rows
            .iter()
            .rposition(|row| self.row_anchors(row))
            .unwrap_or(0);
        let first_fitting = (selected + 1).saturating_sub(capacity);
        let mut start = first_fitting;
        if !self.frame.columns.is_empty()
            && rows.len() > capacity
            && let Some(anchor) = self.frame.table_top_entry.as_deref()
            && let Some(top) = rows.iter().position(|row| {
                matches!(row, ResultRow::Entry(index, 0)
                    if self.frame.entries[self.frame.matches[*index]].id == anchor)
            })
        {
            let selected_first = match rows[selected] {
                ResultRow::Entry(_, line) => selected - line,
                _ => selected,
            };
            // Keep the whole selection visible and fill the viewport near the end.
            start = top.clamp(first_fitting, selected_first.min(rows.len() - capacity));
        }
        let sticky_heading = |start: usize| {
            if !self.frame.columns.is_empty() {
                return None;
            }
            if let Some(ResultRow::Status(section, _)) = rows.get(start) {
                return Some(self.frame.sections[*section].title.clone());
            }
            let Some(ResultRow::Entry(index, _)) = rows.get(start) else {
                return None;
            };
            self.entry_heading(*index)
        };
        // Keep whole entries below their repeated heading, including the selected title.
        loop {
            let heading = usize::from(capacity >= 2 && sticky_heading(start).is_some());
            if selected >= start + capacity - heading
                || matches!(rows.get(start), Some(ResultRow::Entry(_, line)) if *line > 0)
                || matches!(rows.get(start), Some(ResultRow::Divider))
            {
                start += 1;
            } else {
                break;
            }
        }
        let mut visible = Vec::new();
        if capacity >= 2
            && let Some(heading) = sticky_heading(start)
        {
            visible.push(ResultRow::Heading(heading));
        }
        let remaining = capacity - visible.len();
        visible.extend(rows.into_iter().skip(start).take(remaining));
        if matches!(
            visible.last(),
            Some(ResultRow::Heading(_) | ResultRow::Divider)
        ) {
            visible.pop();
        }
        visible
    }

    fn result_overflow(&self, visible: &[ResultRow]) -> Option<(usize, usize)> {
        let visible_entries: std::collections::BTreeSet<_> = visible
            .iter()
            .filter_map(|row| match row {
                ResultRow::Entry(index, _) => Some(*index),
                _ => None,
            })
            .collect();
        if visible_entries.is_empty() {
            return None;
        }
        // Use display order, which can differ from match order for provider sections.
        // Count each entry once, even if it wraps or appears in multiple sections.
        let mut seen = std::collections::BTreeSet::new();
        let entries: Vec<_> = self
            .result_rows(1)
            .into_iter()
            .filter_map(|row| match row {
                ResultRow::Entry(index, _) => Some(index),
                _ => None,
            })
            .filter(|index| seen.insert(*index))
            .collect();
        let above = entries
            .iter()
            .position(|index| visible_entries.contains(index))?;
        let below = entries.len() - above - visible_entries.len();
        (above > 0 || below > 0).then_some((above, below))
    }

    /// Lay the palette out for `surface` and keep what it measured, so paging keys and the
    /// next layout use the rows on screen.
    pub fn layout(&mut self, surface: Viewport) -> CommandPaletteLayout {
        self.layout_with_arrow_fonts(surface, true)
    }

    pub fn layout_with_arrow_fonts(
        &mut self,
        surface: Viewport,
        arrow_fonts: bool,
    ) -> CommandPaletteLayout {
        let (mut layout, memo) = self.measure(surface);
        self.frame.description_offset = memo.description_offset;
        if let Some(top) = &memo.table_top_entry {
            self.frame.table_top_entry = Some(top.clone());
        }
        let PaletteFrame {
            mode,
            input,
            error,
            busy,
            pending,
            ..
        } = &mut self.frame;
        if let PaletteMode::Agent(agent) = mode {
            layout.agent = Some(agent.layout(
                layout.rect,
                layout.border,
                input,
                match error {
                    Some(PaletteError::Message(message, _)) => Some(message),
                    _ => None,
                },
                *busy || *pending,
                arrow_fonts,
            ));
        }
        self.frame.memo = memo;
        layout
    }

    /// The layout for `surface` and what it measured, without changing the palette. `layout`
    /// adds an agent view's own layout, which can move the agent's scroll position.
    fn measure(&self, surface: Viewport) -> (CommandPaletteLayout, LayoutMemo) {
        let expanded = !self.frame.columns.is_empty()
            || self.frame.metadata.is_some()
            || !self.frame.description.is_empty()
            || self.frame.text().is_some()
            || self.frame.agent().is_some();
        let cols = surface.cols.min(if expanded { 110 } else { 74 });
        let fit_results = !self.is_compact()
            && self.frame.form().is_none()
            && self.frame.text().is_none()
            && self.frame.agent().is_none();
        let max_rows = if fit_results {
            (surface.rows * 3 / 5).max(1).min(surface.rows)
        } else {
            surface.rows.min(if expanded {
                36
            } else if self.is_compact() {
                3
            } else {
                11
            })
        };
        let border =
            usize::from(cols >= 3 && (max_rows >= 4 || (max_rows == 3 && self.is_compact())));
        let description_lines = if self.frame.description.is_empty() {
            vec![]
        } else {
            md::render(
                &self.frame.description,
                cols.saturating_sub(2 * border),
                Options::compact(),
            )
        };
        let mut metadata_lines = self
            .frame
            .metadata
            .as_ref()
            .map(|text| md::render(text, cols.saturating_sub(2 * border), Options::compact()))
            .unwrap_or_default();
        let content_heights = |rows: usize| {
            let content_end = rows.saturating_sub(border + usize::from(rows >= 5));
            let description_y = border + 1 + usize::from(rows >= 6);
            let description_height = rows
                .saturating_sub(7)
                .min(rows / 3)
                .max(1)
                .min(content_end.saturating_sub(description_y).saturating_sub(1))
                .min(description_lines.len());
            let metadata_height = if self.frame.metadata.is_some() {
                rows.saturating_sub(7 + description_height).min(rows / 3)
            } else {
                0
            };
            let options_rows =
                content_end.saturating_sub(description_y + description_height + metadata_height);
            (description_height, metadata_height, options_rows)
        };
        let rows = if fit_results {
            // Measure at the cap so shrinking does not hide wrapped lines or detail text.
            let (description_rows, metadata_rows, capacity) = content_heights(max_rows);
            let required = self
                .wrapped_result_rows(
                    capacity.saturating_sub(usize::from(!self.frame.columns.is_empty())),
                    cols.saturating_sub(2 * border),
                )
                .len()
                .saturating_add(usize::from(!self.frame.columns.is_empty()))
                .max(1);
            let metadata_rows = metadata_rows.min(metadata_lines.len());
            (max_rows.min(6)..=max_rows)
                .find(|rows| {
                    let (description_height, metadata_height, capacity) = content_heights(*rows);
                    required <= capacity
                        && description_height >= description_rows
                        && metadata_height >= metadata_rows
                })
                .unwrap_or(max_rows)
        } else {
            max_rows
        };
        let (description_height, metadata_height, options_rows) = content_heights(rows);
        let rect = CellRect {
            x: surface.x + (surface.cols - cols) / 2,
            y: surface.y + (surface.rows / 10).min(surface.rows - rows),
            cols,
            rows,
        };
        let input_y = rect.y + border;
        let footer_y = (rows >= 5).then_some(rect.y + rows.saturating_sub(border + 1));
        let description_y = input_y + 1 + usize::from(rows >= 6);
        let description_total = description_lines.len();
        let description_offset = self
            .frame
            .description_offset
            .min(description_lines.len().saturating_sub(description_height));
        let description_lines = description_lines
            .into_iter()
            .skip(description_offset)
            .take(description_height)
            .collect::<Vec<_>>();
        let metadata_y = description_y + description_lines.len();
        let metadata_total = metadata_lines.len();
        let offset = self
            .frame
            .metadata_offset
            .min(metadata_lines.len().saturating_sub(metadata_height));
        metadata_lines = metadata_lines
            .into_iter()
            .skip(offset)
            .take(metadata_height)
            .collect();
        let options_y = metadata_y + metadata_height;
        let (text_lines, text_offset) = self.frame.text().map_or((vec![], 0), |view| {
            let lines = md::render(
                &view.text,
                cols.saturating_sub(2 * border),
                Options::compact(),
            );
            let offset = view.offset.min(lines.len().saturating_sub(options_rows));
            (lines, offset)
        });
        let result_width = cols.saturating_sub(2 * border);
        let result_rows = self.visible_result_rows(options_rows, result_width);
        let table_top_entry = if self.frame.columns.is_empty() {
            None
        } else {
            result_rows.iter().find_map(|row| match row {
                ResultRow::Entry(index, 0) => {
                    Some(self.frame.entries[self.frame.matches[*index]].id.clone())
                },
                _ => None,
            })
        };
        let memo = LayoutMemo {
            result_width,
            page_rows: options_rows,
            text_rows: text_lines.len(),
            description_offset,
            description_rows: description_height,
            description_total,
            metadata_rows: metadata_height,
            metadata_total,
            table_top_entry,
        };
        let result_overflow = if footer_y.is_some() && self.frame.agent().is_none() {
            self.result_overflow(&result_rows)
        } else {
            None
        };
        let layout = CommandPaletteLayout {
            agent: None,
            rect,
            metadata_lines,
            metadata_y,
            description_lines,
            description_y,
            border,
            input_y,
            options_y,
            options_rows,
            first_option: (self.selection() + 1).saturating_sub(options_rows),
            footer_y,
            picker_heading_y: (self.frame.picker.is_some()
                && self.frame.form().is_none()
                && rows >= 6)
                .then_some(input_y + 1),
            result_rows,
            result_overflow,
            text_lines: text_lines
                .into_iter()
                .skip(text_offset)
                .take(options_rows)
                .collect(),
            description_offset,
            description_total,
        };
        (layout, memo)
    }

    pub fn click(&mut self, layout: &CommandPaletteLayout, position: Position) -> Outcome {
        let Ok(y) = usize::try_from(position.line()) else {
            return Outcome::None;
        };
        if !layout.rect.contains(position.column(), y) {
            return Outcome::None;
        }
        let PaletteFrame { mode, input, .. } = &mut self.frame;
        if let (PaletteMode::Agent(agent), Some(agent_layout)) = (mode, &layout.agent) {
            let content = CellRect {
                x: layout.rect.x + layout.border + agent_layout.padding,
                y: layout.rect.y + layout.border,
                cols: layout
                    .rect
                    .cols
                    .saturating_sub(2 * (layout.border + agent_layout.padding)),
                rows: layout.rect.rows.saturating_sub(2 * layout.border),
            };
            if !content.contains(position.column(), y) {
                return Outcome::None;
            }
            return agent.click(
                agent_layout,
                position.column() - content.x,
                y - content.y,
                input,
            );
        }
        if (layout.options_y..layout.options_y + layout.options_rows).contains(&y) {
            let index = layout.first_option + y - layout.options_y;
            if let Some(form) = self.frame.form_mut() {
                if index < form.rows() {
                    form.selected = index;
                }
            } else if let Some(row) = layout.result_rows.get(y - layout.options_y) {
                if self.is_unsearched_root() && row.selectable() {
                    self.frame.browsing = true;
                }
                self.select_row(row);
                if self.frame.metadata.is_some()
                    && let ResultRow::Entry(index, _) = row
                {
                    self.frame.metadata_focus = if self.frame.entries[self.frame.matches[*index]]
                        .id
                        .contains("event:")
                    {
                        1
                    } else {
                        2
                    };
                }
            }
        }
        Outcome::None
    }

    pub fn cursor(&self, layout: &CommandPaletteLayout) -> Option<(usize, usize)> {
        if let Some(agent) = &layout.agent {
            return (!self.frame.busy)
                .then_some(agent.cursor)
                .flatten()
                .map(|(x, y)| {
                    (
                        layout.rect.x + layout.border + agent.padding + x,
                        layout.rect.y + layout.border + y,
                    )
                });
        }
        if layout.rect.is_empty()
            || self.frame.text().is_some()
            || self.frame.busy
            || (self.frame.form().is_none()
                && self.frame.metadata.is_some()
                && self.frame.metadata_focus == 0)
        {
            return None;
        }
        if let Some(form) = self.frame.form() {
            let field = form.fields.get(form.selected)?;
            let FieldValue::Text(input) = &field.value else {
                return None;
            };
            let y = layout.options_y + form.selected.saturating_sub(layout.first_option);
            if y >= layout.options_y + layout.options_rows {
                return None;
            }
            let (_, column) = viewport(
                &format!("{}: ", inline(&field.label).text),
                input.get_text(),
                input.get_cursor_position(),
                layout.rect.cols.saturating_sub(2 * layout.border),
            );
            return Some((layout.rect.x + layout.border + column, y));
        }
        let (_, column) = self.input_line(layout);
        Some((layout.rect.x + layout.border + column, layout.input_y))
    }

    fn input_line(&self, layout: &CommandPaletteLayout) -> (String, usize) {
        viewport(
            "> ",
            self.frame.input.get_text(),
            self.frame.input.get_cursor_position(),
            layout.rect.cols.saturating_sub(2 * layout.border),
        )
    }

    /// The input row: the query, or a form's or text view's title.
    fn input_text(&self, layout: &CommandPaletteLayout) -> String {
        match &self.frame.mode {
            PaletteMode::List {
                form: Some(form), ..
            } => form.title.clone(),
            PaletteMode::Text(_) => self.frame.title.clone().unwrap_or_default(),
            _ => self.input_line(layout).0,
        }
    }

    fn footer_help(&self, layout: &CommandPaletteLayout, width: usize) -> String {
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
        let help = if form.is_some_and(|f| f.confirmation) {
            "↑↓ Select  Enter Choose  PgUp/PgDn Details  Esc Back"
        } else if self.frame.metadata.is_some() && form.is_none() {
            "Tab Metadata/Timeline/Actions · ↑↓ PgUp/PgDn · Enter Open · Esc Back"
        } else if self.frame.text().is_some() {
            "↑↓ Scroll  PgUp/PgDn Page  Home/End  Esc Back"
        } else if form.is_some() && self.frame.metadata.is_some() {
            "Tab/↑↓ Fields  Enter Submit  PgUp/PgDn Details  Esc Back"
        } else if form.is_some() {
            "Tab/↑↓/Ctrl+n/p Fields  Enter Submit  Esc Back"
        } else if self
            .selected_entry()
            .is_some_and(|entry| entry.kind == EntryKind::Agent)
        {
            "↑↓ Select · Enter Info · Ctrl+Enter Focus · Esc Back"
        } else if self.selection_required() && !self.frame.matches.is_empty() {
            "Selection is gone · Select again  ↑↓/Ctrl+n/p Select  Esc Back"
        } else if self.theme_picker() {
            "↑↓ Preview · Enter Save · Esc Back"
        } else if self.frame.picker.is_some() || self.frame.view != 0 {
            "↑↓/Ctrl+n/p Select  Enter Choose  Esc Back"
        } else {
            "↑↓/Ctrl+n/p Select  Enter Choose  Esc Close"
        };
        let help = if self.is_first_page() {
            help.replace("Esc Back", "Esc Close")
        } else {
            help.to_owned()
        };
        let help = if layout.description_total > layout.description_lines.len() {
            format!(
                "Alt+PgUp/Dn Desc {}–{}/{} · {help}",
                layout.description_offset + 1,
                layout.description_offset + layout.description_lines.len(),
                layout.description_total
            )
        } else {
            help
        };
        let help = if let Some((above, below)) = layout.result_overflow {
            format!("↑ {above} above · ↓ {below} below · {help}")
        } else {
            help
        };
        let legend = " · ⌖ focused pane";
        if self.has_visible_focus_marker(layout)
            && terminal_width(&help) + terminal_width(legend) <= width
        {
            format!("{help}{legend}")
        } else {
            help
        }
    }

    /// One row of an open form: a field, Cancel, the submit button or an extra action.
    fn form_row(&self, form: &Form, index: usize, width: usize) -> RowContent {
        let is_selected = index == form.selected;
        let mut row = RowContent {
            style: if is_selected {
                RowStyle::Selected
            } else {
                RowStyle::Fill
            },
            ..RowContent::default()
        };
        row.text = if let Some(field) = form.fields.get(index) {
            row.markdown = inline(&field.label);
            match &field.value {
                FieldValue::Text(input) => {
                    viewport(
                        &format!("{}: ", row.markdown.text),
                        input.get_text(),
                        input.get_cursor_position(),
                        width,
                    )
                    .0
                },
                FieldValue::Choice { .. } => format!(
                    "{}: ‹ {} ›{}",
                    row.markdown.text,
                    field.text_value(),
                    if is_selected && !self.frame.choice_input.get_text().is_empty() {
                        format!(" (search: {})", self.frame.choice_input.get_text())
                    } else {
                        String::new()
                    }
                ),
            }
        } else if form.confirmation && index == form.fields.len() {
            "Cancel".into()
        } else if index == form.fields.len() + usize::from(form.confirmation) {
            row.markdown = inline(&form.submit);
            row.markdown.text.clone()
        } else {
            row.markdown = inline(
                form.actions
                    .get(index - form.fields.len() - 1 - usize::from(form.confirmation))
                    .map(|a| a.1.as_str())
                    .unwrap_or_default(),
            );
            row.markdown.text.clone()
        };
        row
    }

    /// One row of the result list at terminal row `y`.
    fn list_row(&self, layout: &CommandPaletteLayout, y: usize, width: usize) -> RowContent {
        let row = layout.result_rows.get(y - layout.options_y);
        let is_selected = row.is_some_and(|row| self.row_selected(row))
            && !self.awaiting_source_selection()
            // Enter chooses nothing here.
            && !self.is_unsearched_root();
        let mut content = RowContent {
            style: if is_selected {
                RowStyle::Selected
            } else if matches!(
                row,
                Some(ResultRow::Heading(_) | ResultRow::Divider | ResultRow::Status(_, _))
            ) {
                RowStyle::Heading
            } else {
                RowStyle::Fill
            },
            ..RowContent::default()
        };
        content.text = match row {
            Some(ResultRow::Heading(label) | ResultRow::Status(_, label)) => {
                content.markdown = if !self.frame.columns.is_empty()
                    && matches!(row, Some(ResultRow::Heading(_)))
                {
                    MdLine::plain(label)
                } else {
                    inline(label)
                };
                content.markdown.text.clone()
            },
            Some(ResultRow::Divider) => "─".repeat(width),
            Some(ResultRow::Entry(index, line)) => {
                use unicode_width::UnicodeWidthStr;
                let entry = &self.frame.entries[self.frame.matches[*index]];
                let shortcut = take_columns(&entry.shortcut, width.saturating_sub(3));
                let label_width =
                    width.saturating_sub(shortcut.width() + usize::from(!shortcut.is_empty()));
                let remaining = layout.result_rows.len() - (y - layout.options_y);
                let max_lines = self
                    .entry_line_limit(*index, layout.options_rows)
                    .min(line + remaining);
                let lines = self.entry_lines(*index, width, max_lines);
                content.selected_agent = is_selected && self.agent_presentation(*index).is_some();
                let prefix = if is_selected && *line == 0 {
                    "› "
                } else {
                    "  "
                };
                let prefix = take_columns(prefix, label_width.saturating_sub(1).min(2));
                content.markdown = lines
                    .get(*line)
                    .cloned()
                    .unwrap_or_default()
                    .prepend(&prefix, MdStyle::default());
                let label = take_columns(&content.markdown.text, label_width);
                content.markdown.styles.truncate(label.chars().count());
                let indent = if *line == 0 {
                    prefix.chars().count()
                } else {
                    label.chars().take_while(|c| c.is_whitespace()).count()
                };
                content.label_span = indent..label.chars().count();
                if *line == 0 && !shortcut.is_empty() {
                    let label = fit(&label, label_width, ' ');
                    content.shortcut_start = label.chars().count() + 1;
                    format!("{label} {shortcut}")
                } else {
                    label
                }
            },
            None if self.frame.matches.is_empty()
                && y == layout.options_y
                    + usize::from(!self.frame.columns.is_empty() && layout.options_rows >= 2) =>
            {
                if self.frame.picker == Some(EntryKind::Project)
                    && !self
                        .frame
                        .entries
                        .iter()
                        .any(|e| e.kind == EntryKind::Project)
                {
                    "No projects".into()
                } else {
                    "No matches".into()
                }
            },
            None => String::new(),
        };
        content
    }

    pub fn chunks(&self, layout: &CommandPaletteLayout, style: &Style) -> Vec<CharacterChunk> {
        if let Some(agent) = &layout.agent {
            return agent::chunks(layout, agent, style);
        }
        let rect = layout.rect;
        if rect.is_empty() {
            return vec![];
        }
        // Default-background spaces let the compositor reveal the tinted text underneath.
        let fill: RcCharacterStyles = RESET_STYLES
            .foreground(Some(style.colors.text_unselected.base.into()))
            .into();
        let border: RcCharacterStyles = RESET_STYLES
            .foreground(Some(style.colors.text_unselected.emphasis_0.into()))
            .background(Some(style.colors.text_unselected.background.into()))
            .into();
        let selected: RcCharacterStyles = RESET_STYLES
            .foreground(Some(style.colors.text_selected.base.into()))
            .background(Some(style.colors.text_selected.background.into()))
            .into();
        let heading: RcCharacterStyles = RESET_STYLES
            .foreground(Some(style.colors.text_unselected.base.into()))
            .dim(Some(AnsiCode::On))
            .into();
        let width = rect.cols - 2 * layout.border;
        (rect.y..rect.y + rect.rows)
            .map(|y| {
                let mut markdown = MdLine::blank();
                let mut selected_agent = false;
                let mut shortcut_start = usize::MAX;
                let mut label_span = 0..usize::MAX;
                let (text, styles) = if layout.border == 1 && y == rect.y {
                    (
                        format!(
                            "╭{}╮",
                            fit(
                                &if self.frame.form().is_some_and(|f| f.confirmation) {
                                    " Confirm · PgUp/PgDn scroll details ".into()
                                } else if self.frame.metadata.is_some()
                                    && self.frame.form().is_none()
                                {
                                    format!(
                                        " Agent info · {} ",
                                        ["Metadata", "Timeline", "Actions"]
                                            [self.frame.metadata_focus as usize]
                                    )
                                } else {
                                    format!(
                                        " Do · Project: {} ",
                                        self.current_project.as_deref().unwrap_or("None")
                                    )
                                },
                                width,
                                '─'
                            )
                        ),
                        border.clone(),
                    )
                } else if layout.border == 1 && y == rect.y + rect.rows - 1 {
                    (format!("╰{}╯", "─".repeat(width)), border.clone())
                } else {
                    let (text, styles) = if y == layout.input_y {
                        (self.input_text(layout), fill.clone())
                    } else if Some(y) == layout.picker_heading_y {
                        (
                            self.frame
                                .picker
                                .and_then(EntryKind::parent_label)
                                .unwrap_or_default()
                                .into(),
                            heading.clone(),
                        )
                    } else if Some(y) == layout.footer_y {
                        (
                            self.frame
                                .error
                                .as_ref()
                                .map(|error| error.footer(width))
                                .unwrap_or_else(|| self.footer_help(layout, width)),
                            if self.frame.error.is_some() {
                                fill.clone()
                            } else {
                                heading.clone()
                            },
                        )
                    } else if (layout.description_y..layout.metadata_y).contains(&y) {
                        (
                            {
                                markdown = layout
                                    .description_lines
                                    .get(y - layout.description_y)
                                    .cloned()
                                    .unwrap_or_default();
                                markdown.text.clone()
                            },
                            heading.clone(),
                        )
                    } else if (layout.metadata_y..layout.options_y).contains(&y) {
                        (
                            {
                                markdown = layout
                                    .metadata_lines
                                    .get(y - layout.metadata_y)
                                    .cloned()
                                    .unwrap_or_default();
                                markdown.text.clone()
                            },
                            if self.frame.metadata_focus == 0 {
                                fill.clone()
                            } else {
                                heading.clone()
                            },
                        )
                    } else if (layout.options_y..layout.options_y + layout.options_rows)
                        .contains(&y)
                    {
                        let row = match &self.frame.mode {
                            PaletteMode::Text(_) => RowContent::markdown(
                                layout
                                    .text_lines
                                    .get(y - layout.options_y)
                                    .cloned()
                                    .unwrap_or_default(),
                            ),
                            PaletteMode::List {
                                form: Some(form), ..
                            } => self.form_row(
                                form,
                                layout.first_option + y - layout.options_y,
                                width,
                            ),
                            _ => self.list_row(layout, y, width),
                        };
                        markdown = row.markdown;
                        selected_agent = row.selected_agent;
                        shortcut_start = row.shortcut_start;
                        label_span = row.label_span;
                        (
                            row.text,
                            match row.style {
                                RowStyle::Selected => selected.clone(),
                                RowStyle::Heading => heading.clone(),
                                RowStyle::Fill => fill.clone(),
                            },
                        )
                    } else {
                        (String::new(), fill.clone())
                    };
                    let text = if (y == layout.input_y
                        && matches!(
                            self.frame.mode,
                            PaletteMode::Text(_) | PaletteMode::List { form: Some(_), .. }
                        ))
                        || (Some(y) == layout.footer_y && self.frame.error.is_some())
                    {
                        markdown = inline(&text);
                        markdown.text.clone()
                    } else {
                        text
                    };
                    let text_len = text.chars().count();
                    label_span.end = label_span.end.min(text_len);
                    let text = fit(
                        &text
                            .chars()
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .collect::<String>(),
                        width,
                        ' ',
                    );
                    // Semantic spaces cover backing glyphs; alignment and fill stay translucent.
                    let text_styles: RcCharacterStyles = styles
                        .background(Some(match styles.background {
                            None | Some(AnsiCode::Reset) => {
                                style.colors.text_unselected.background.into()
                            },
                            Some(background) => background,
                        }))
                        .into();
                    let subtle: RcCharacterStyles = text_styles.dim(Some(AnsiCode::On)).into();
                    let mut characters = Vec::new();
                    if layout.border == 1 {
                        characters.push(TerminalCharacter::new_styled('│', border.clone()));
                    }
                    characters.extend(text.chars().enumerate().map(|(index, c)| {
                        TerminalCharacter::new_styled(
                            c,
                            paint_markdown_with_selection(
                                if (shortcut_start..text_len).contains(&index) {
                                    subtle.clone()
                                } else if label_span.contains(&index) {
                                    text_styles.clone()
                                } else {
                                    styles.clone()
                                },
                                markdown.styles.get(index).copied().unwrap_or_default(),
                                style,
                                selected_agent,
                            ),
                        )
                    }));
                    if layout.border == 1 {
                        characters.push(TerminalCharacter::new_styled('│', border.clone()));
                    }
                    return CharacterChunk::new(characters, rect.x, y);
                };
                CharacterChunk::new(
                    text.chars()
                        .map(|c| TerminalCharacter::new_styled(c, styles.clone()))
                        .collect(),
                    rect.x,
                    y,
                )
            })
            .collect()
    }
}

/// What one options row shows, before the palette frames and paints it.
struct RowContent {
    text: String,
    markdown: MdLine,
    style: RowStyle,
    selected_agent: bool,
    shortcut_start: usize,
    label_span: std::ops::Range<usize>,
}

impl Default for RowContent {
    fn default() -> Self {
        Self {
            text: String::new(),
            markdown: MdLine::blank(),
            style: RowStyle::Fill,
            selected_agent: false,
            shortcut_start: usize::MAX,
            label_span: 0..usize::MAX,
        }
    }
}

impl RowContent {
    fn markdown(markdown: MdLine) -> Self {
        Self {
            text: markdown.text.clone(),
            markdown,
            ..Self::default()
        }
    }
}

enum RowStyle {
    Selected,
    Heading,
    Fill,
}

/// Convert a Markdown palette label to the text shown in plain-text notifications.
pub fn plain_text(text: &str) -> String {
    inline(text).text
}

// Labels occupy one logical line; block bodies use the normal Markdown layout.
fn inline(text: &str) -> MdLine {
    let mut line = MdLine::blank();
    for block in md::parse(text) {
        if !line.is_empty() {
            append(&mut line, &MdLine::plain(" "));
        }
        append(&mut line, &MdLine::plain(block.prefix));
        if block.rule {
            append(&mut line, &MdLine::plain("───"));
        }
        // Flatten table cells without allocating a padded grid for a one-line preview.
        let chars = if let Some(table) = block.table {
            table
                .head
                .into_iter()
                .chain(table.rows.into_iter().flatten())
                .flat_map(|mut cell| {
                    cell.push(md::StyledChar {
                        ch: ' ',
                        style: MdStyle::default(),
                    });
                    cell
                })
                .collect()
        } else {
            block.chars
        };
        for styled in chars {
            line.text
                .push(if styled.ch == '\n' { ' ' } else { styled.ch });
            line.styles.push(styled.style);
        }
    }
    line
}

fn append(line: &mut MdLine, other: &MdLine) {
    if line.styles.is_empty() {
        line.styles
            .resize(line.text.chars().count(), MdStyle::default());
    }
    line.text.push_str(&other.text);
    line.styles.extend(
        other
            .text
            .chars()
            .enumerate()
            .map(|(i, _)| other.styles.get(i).copied().unwrap_or_default()),
    );
}

fn wrap_inline(line: &MdLine, width: usize) -> Vec<MdLine> {
    let block = md::MdBlock {
        chars: line
            .text
            .chars()
            .enumerate()
            .map(|(i, ch)| md::StyledChar {
                ch,
                style: line.styles.get(i).copied().unwrap_or_default(),
            })
            .collect(),
        ..Default::default()
    };
    md::render_block(&block, width)
}

fn paint_markdown_with_selection(
    base: RcCharacterStyles,
    md: MdStyle,
    style: &Style,
    selected: bool,
) -> RcCharacterStyles {
    if md == MdStyle::default() {
        return base;
    }
    let colors = if selected {
        style.colors.text_selected
    } else {
        style.colors.text_unselected
    };
    let mut painted = *base;
    if md.bold {
        painted = painted.bold(Some(AnsiCode::On));
    }
    if md.dim {
        painted = painted.dim(Some(AnsiCode::On));
    }
    if md.strike {
        painted = painted.strike(Some(AnsiCode::On));
    }
    if let Some(color) = md.color {
        painted = painted.foreground(Some(
            match color {
                0 => colors.emphasis_0,
                1 => colors.emphasis_1,
                2 => colors.emphasis_2,
                _ => colors.emphasis_3,
            }
            .into(),
        ));
    }
    if md.error {
        painted = painted.foreground(Some(style.colors.exit_code_error.base.into()));
    }
    painted.into()
}

// Match take_columns, Markdown wrapping, and emitted TerminalCharacters, which
// account for each character rather than treating an emoji sequence as one glyph.
fn terminal_width(text: &str) -> usize {
    use unicode_width::UnicodeWidthChar;
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

fn fit(text: &str, cols: usize, pad: char) -> String {
    let mut text = take_columns(text, cols);
    let width = terminal_width(&text);
    text.extend(std::iter::repeat_n(pad, cols.saturating_sub(width)));
    text
}

#[cfg(test)]
#[path = "unit/command_palette_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/command_palette_live_agent_tests.rs"]
mod live_agent_tests;

fn insert_multiline(input: &mut TextInput, text: &str) {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let cursor = input.get_cursor_position();
    let mut value = input.get_text().to_owned();
    let byte = value
        .char_indices()
        .nth(cursor)
        .map(|(i, _)| i)
        .unwrap_or(value.len());
    value.insert_str(byte, &text);
    input.replace_text(value, cursor + text.chars().count());
}
