//! Native command palette. The screen owns its lifetime and input capture.

pub use yinz_tile_markdown::escape_literal;
use yinz_tile_markdown::{self as md, MdLine, MdStyle, Options};

#[path = "command_palette_agent.rs"]
mod agent;
#[path = "command_palette_footer.rs"]
mod footer;
#[path = "command_palette_form.rs"]
mod form;
#[path = "command_palette_live_agent.rs"]
mod live_agent;
#[path = "command_palette_quota.rs"]
mod quota;
#[path = "command_palette_selection.rs"]
mod selection;
pub use agent::PROMPT_LIBRARY_ACTION;
use form::{dim, FormEvent};
pub use form::{Field, FieldValue, Form, FormAction};
pub use live_agent::AgentPresentation;
pub use quota::QuotaImage;
pub use selection::PaletteSelection;

use nucleo_matcher::{
    pattern::{AtomKind, CaseMatching, Normalization, Pattern},
    Matcher, Utf32Str,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{atomic::AtomicBool, Arc};
use yinz_types::command_palette::Column;
use yinz_types::keys::{BareKey, KeyModifier, KeyWithModifier};
use yinz_types::mouse::MouseEvent;
use yinz_types::pane_size::Viewport;
use yinz_types::position::Position;
use yinz_types::style::Style;
use yinz_types::text_input::viewport::{column_to_cursor, take_columns, viewport};
use yinz_types::text_input::TextInput;

use yinz_terminal::output::CharacterChunk;
use yinz_terminal::panes::terminal_character::{
    AnsiCode, RcCharacterStyles, TerminalCharacter, RESET_STYLES,
};
use yinz_terminal::ui::damage::CellRect;

pub const PEER_AGENT_PREFIX: &str = "live-agent:peer:";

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
    /// A macro to edit. The rows that run macros are commands.
    Macro,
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
            Self::Macro => Some("Edit macro"),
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
    /// Input that arrived while an action was running.
    typed_ahead: VecDeque<TypedAhead>,
    interrupted_prompt_input: bool,
}

/// Tells the pages of an open palette apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageId {
    view: u64,
    picker: Option<EntryKind>,
    form: Option<String>,
}

/// Input for the page that opens when the running action ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedAhead {
    Key(KeyWithModifier),
    Text(String),
}

/// What precedes the query on the input line.
const QUERY_PROMPT: &str = "> ";
/// The most cells that the name of an action takes in a message about it.
const LABEL_CELLS: usize = 40;
/// Limits of the input kept while an action runs.
const TYPED_AHEAD_ITEMS: usize = 64;
const TYPED_AHEAD_BYTES: usize = 4096;
const NO_WAITING: &str = "No matching agents need input";

/// Pages with a table, a document or an agent use this width, and other pages the narrow one.
const WIDE_COLS: usize = 110;
const NARROW_COLS: usize = 74;
/// The most rows a form, a document or an agent covers.
const PAGE_ROWS: usize = 36;
/// The rows a long table can cover where four fifths of the terminal are fewer.
const TABLE_ROWS: usize = 20;
/// An explanation of a setting takes two lines of this width, or three at most. A narrower
/// column that explains its rows can leave the table. The highlighted row's text for it shows
/// below the rows instead.
const EXPLAINING_CELLS: usize = 46;
/// Lines of that text.
const DETAIL_LINES: usize = 2;
/// The most lines of a command between the rows of a table, with its description.
const COMMAND_LINES: usize = 3;
/// The other rows that must fit where that text shows: the header, a few entries and the blank
/// line above the text.
const DETAIL_ROOM: usize = 5;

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
    description: String,
    columns: Vec<Column>,
    table_cells: BTreeMap<String, Vec<String>>,
    column_fit: ColumnFit,
    /// The entry the last layout drew at the top, so that moving the highlight and clicking keep
    /// the rows still.
    top_entry: Option<String>,
    description_offset: usize,
    help_offset: usize,
    native_entries: Vec<Entry>,
    sections: Vec<PluginSection>,
    title: Option<String>,
    input: TextInput,
    selected: usize,
    selected_status: Option<usize>,
    selection_explicit: bool,
    /// The highlighted entry last painted for the user.
    drawn: Option<String>,
    /// The query when the held row disappeared. Wait for a choice or a query edit.
    selection_required: Option<String>,
    browsing: bool,
    entries: Vec<Entry>,
    entry_sections: Vec<Option<usize>>,
    matches: Vec<usize>,
    /// Set for a view whose provider replaces its rows while they are on screen.
    source: Option<SourceRows>,
    picker: Option<EntryKind>,
    saved_search: Vec<(Option<EntryKind>, TextInput, Option<String>)>,
    error: Option<PaletteError>,
    /// A result to report. It stays until the next key.
    notice: Option<String>,
    /// Nothing was typed since the message appeared, so all of it shows.
    message_unread: bool,
    /// Enter was pressed before the rows for the query arrived. It runs when they do.
    waiting_enter: bool,
    /// The view was returned to, so the row the user left may be gone.
    returned: bool,
}

/// What decides the columns of a table. The texts of earlier rows count while the user searches,
/// so the columns do not move with every key.
#[derive(Default)]
struct ColumnFit {
    /// The widest text of each column so far, and zero while a column has shown none.
    widest: Vec<usize>,
    /// The width of the page that those texts were shown at.
    cols: usize,
    /// The rows between the description and the footer of the largest page.
    room: usize,
    /// Wrapped rows at the current inner width. Selection and scrolling only change which
    /// lines are visible, so measuring the page and drawing it can share these.
    width: usize,
    lines: BTreeMap<String, Vec<MdLine>>,
}

/// What keeps Enter on the row the user saw while a provider replaces a view's rows.
#[derive(Default)]
struct SourceRows {
    /// Entries that report a state and are not destinations.
    status_ids: std::collections::BTreeSet<String>,
    /// The query the rows on screen answer.
    answered: Option<String>,
    /// The highlight moved by itself from a status row to a destination that is not painted yet.
    await_draw: bool,
    /// An action finished after the provider read these rows, so they can hold what it removed.
    outdated: bool,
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
    Message {
        text: String,
        /// The part of `text` that a plugin reported, and the request it answered.
        reported: Option<(String, Option<Arc<AtomicBool>>)>,
    },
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
    help_rows: usize,
    help_total: usize,
    top_entry: Option<String>,
}

impl PaletteFrame {
    /// Take the texts of the current rows into account for the widths of the columns.
    fn note_cells(&mut self) {
        self.column_fit.lines.clear();
        if self.columns.is_empty() {
            return;
        }
        let widest = &mut self.column_fit.widest;
        widest.resize(self.columns.len(), 0);
        for cells in self.table_cells.values() {
            for (widest, text) in widest.iter_mut().zip(cells) {
                *widest = (*widest).max(terminal_width(one_line(text).trim_end()));
            }
        }
    }

    /// The width that the page asks for.
    fn cols(&self) -> usize {
        match &self.mode {
            PaletteMode::Text(_) | PaletteMode::Agent(_) => WIDE_COLS,
            PaletteMode::List { form: None, .. } if !self.columns.is_empty() => WIDE_COLS,
            PaletteMode::List { .. } => NARROW_COLS,
        }
    }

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
    /// The error or notice, on the footer row and the rows above it.
    message_lines: Vec<MdLine>,
    title_y: Option<usize>,
    result_rows: Vec<ResultRow>,
    /// The highlighted entry's place and the number of entries, when some do not fit.
    list_position: Option<(Option<usize>, usize)>,
    text_lines: Vec<MdLine>,
    text_offset: usize,
    text_total: usize,
    /// A blank line separates the fields of a form from its buttons.
    form_gap: bool,
    help_lines: Vec<MdLine>,
    help_y: usize,
    help_total: usize,
    detail_lines: Vec<MdLine>,
    detail_y: usize,
    description_lines: Vec<MdLine>,
    description_y: usize,
    description_offset: usize,
    description_total: usize,
    agent: Option<agent::AgentLayout>,
}

/// The rows that each part of a page gets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PageFit {
    rows: usize,
    description: usize,
    help: usize,
    options: usize,
    /// Everything fits, with blank lines between the parts.
    spaced: bool,
}

/// Fit a form or a document with `description` and `help` lines, `options` rows and `gaps`
/// blank lines between them into `cap` rows. Text that does not fit scrolls, so what is left
/// goes to the rows first and is then shared by the text.
fn fit_page(
    cap: usize,
    border: usize,
    description: usize,
    help: usize,
    options: usize,
    gaps: usize,
) -> PageFit {
    let text = description + help;
    let rows = (text + options + gaps + 5).min(cap).max(cap.min(6));
    let body = body_rows(rows, border);
    if text + options <= body {
        let spaced = text + options + gaps <= body;
        return PageFit {
            rows,
            description,
            help,
            options: body - text - if spaced { gaps } else { 0 },
            spaced,
        };
    }
    let floor = options.min(body.div_ceil(2).max(1)).min(body);
    let mut shown = text.min(body - floor);
    if body >= 2 && text > 0 {
        shown = shown.max(1);
    }
    let shared = help.min(shown - description.min(shown / 2));
    let description = description.min(shown - shared);
    let help = help.min(shown - description);
    PageFit {
        rows,
        description,
        help,
        options: body - description - help,
        spaced: false,
    }
}

/// Rows below the input line and above the footer.
fn body_rows(rows: usize, border: usize) -> usize {
    rows.saturating_sub(2 * border + 1 + usize::from(rows >= 6) + usize::from(rows >= 5))
}

impl CommandPaletteLayout {
    fn content_width(&self) -> usize {
        self.rect.cols.saturating_sub(2 * self.border)
    }

    /// The column of `x` inside the border.
    fn content_column(&self, x: usize) -> Option<usize> {
        x.checked_sub(self.rect.x + self.border)
            .filter(|column| *column < self.content_width())
    }

    /// Message lines cover the rows above the footer while they show.
    fn message_line(&self, y: usize) -> Option<&MdLine> {
        let first = (self.footer_y? + 1).checked_sub(self.message_lines.len())?;
        self.message_lines.get(y.checked_sub(first)?)
    }

    /// The row of `form` drawn at terminal row `y`.
    fn form_row_at(&self, form: &Form, y: usize) -> Option<usize> {
        if self.message_line(y).is_some() {
            return None;
        }
        let line = y
            .checked_sub(self.options_y)
            .filter(|line| *line < self.options_rows)?;
        form.row_at(self.first_option + line, self.form_gap)
    }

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
    /// Controls own their press/drag/release. Other rows, buttons among them, act on release so
    /// that a drag can select their text.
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
        let Some(x) = layout.content_column(x) else {
            return false;
        };
        if let Some(form) = self.frame.form() {
            return layout
                .form_row_at(form, y)
                .is_some_and(|row| form.mouse_control(row, x, layout.content_width()));
        }
        self.frame.text().is_none() && y == layout.input_y && x >= QUERY_PROMPT.len()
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
        let searching = header.searching;
        let opening = header.clone();
        self.frame.open_agent(
            || opening,
            |agent| {
                agent.search_mode(searching);
                agent.newest = !searching && !header.pinned;
                agent.update(header, events, actions, status);
            },
        );
    }
    pub fn agent_header(&self) -> Option<&yinz_bus::command_palette::HistoryHeader> {
        Some(&self.frame.agent()?.header)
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
    pub fn open_loading_agent_reader(&mut self) {
        self.frame
            .open_agent(Default::default, agent::AgentView::loading_reader);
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
    pub fn set_agent_target_lost(&mut self, lost: bool) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.target_lost = lost;
            if lost && let Some(pane) = &mut agent.header.live {
                pane.process.session_usage = None;
            }
        }
    }
    pub fn agent_following(&self) -> bool {
        self.frame
            .agent()
            .is_some_and(|a| a.following && !a.target_lost)
    }
    pub fn agent_prompt_text(&self) -> Option<String> {
        self.frame
            .agent()
            .and_then(|agent| agent.prompt_text().map(str::to_owned))
    }
    /// Focus and Resume close the whole stack, including drafts under a worker or tool view.
    pub fn unsent_agent_prompt(&self) -> Option<&str> {
        self.frames
            .iter()
            .chain([&self.frame])
            .rev()
            .filter_map(PaletteFrame::agent)
            .filter_map(agent::AgentView::prompt_text)
            .find(|text| !text.is_empty())
    }

    pub fn agent_search_pending(&mut self) {
        let searching = !self.query().is_empty();
        if let Some(agent) = self.frame.agent_mut() {
            agent.search_pending(searching);
        }
    }

    pub fn agent_history_failed(&mut self) {
        if let Some(agent) = self.frame.agent_mut() {
            agent.history_failed();
        }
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
    /// Scroll by a wheel notch, or by the rows that a trackpad moved.
    pub fn wheel(&mut self, event: &MouseEvent) {
        let down = event.wheel_down;
        if self.frame.busy || self.frame.form().is_some_and(|form| form.capturing) {
            return;
        }
        self.note_input();
        if let Some(agent) = self.frame.agent_mut() {
            agent.scroll(down, event.wheel_steps(3));
            return;
        }
        let confirmation_scrolls = self
            .frame
            .form()
            .is_some_and(|form| form.confirmation && self.help_overflows());
        if confirmation_scrolls {
            self.scroll_help(down, event.wheel_steps(3));
        } else if let Some(form) = self.frame.form_mut() {
            // The wheel must not edit a field.
            form.scroll(down, event.wheel_steps(1));
            self.frame.help_offset = 0;
        } else {
            let key = KeyWithModifier::new(if down { BareKey::Down } else { BareKey::Up });
            for _ in 0..event.wheel_steps(3) {
                self.handle_key(key.clone());
            }
        }
    }

    /// The user did something, so messages that waited for it go.
    fn note_input(&mut self) {
        self.frame.notice = None;
        self.frame.message_unread = false;
        self.frame.waiting_enter = false;
        self.frame.returned = false;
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

    /// What messages call the action `id`: its button or entry, or the page it submits.
    pub fn action_label(&self, id: &str) -> String {
        let form = self.frame.form();
        let label = form
            .and_then(|form| form.button_label(id))
            .or_else(|| {
                form.filter(|form| form.id == id)
                    .map(|form| form.title.as_str())
            })
            .or_else(|| {
                self.frame
                    .entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.label.as_str())
            })
            .unwrap_or("Palette action");
        let label = plain_text(label);
        let label = MdLine::plain(label.trim_end_matches(['…', ' ']));
        clip_line(label, LABEL_CELLS).text
    }

    pub fn update_form_values(&mut self, values: &[String]) {
        self.with_form(|form, _| {
            for (field, value) in form.fields.iter_mut().zip(values) {
                field.set_value(value);
            }
        });
    }

    /// Run `act` on the open form. A new value takes away the error about the last one.
    fn with_form<T>(&mut self, act: impl FnOnce(&mut Form, &mut Matcher) -> T) -> Option<T> {
        let form = self.frame.form_mut()?;
        let before = form.values();
        let result = act(form, &mut self.matcher);
        if form.values() != before {
            self.frame.error = None;
        }
        Some(result)
    }

    pub fn form_values(&self) -> Option<(&str, Vec<String>)> {
        self.frame
            .form()
            .map(|form| (form.id.as_str(), form.values()))
    }

    /// Whether closing the palette would lose what the user put in a form.
    pub fn holds_edits(&self) -> bool {
        self.frames
            .iter()
            .chain([&self.frame])
            .filter_map(PaletteFrame::form)
            .any(Form::edited)
    }

    pub fn query(&self) -> &str {
        self.frame.input.get_text()
    }

    pub fn is_root(&self) -> bool {
        self.frame.view == 0 && self.frame.picker.is_none() && self.frame.form().is_none()
    }

    /// Whether a typed letter only goes into the query.
    pub fn typing_searches(&self) -> bool {
        !self.frame.busy
            && !matches!(self.frame.mode, PaletteMode::Agent(_))
            && self.frame.text().is_none()
            && self.frame.form().is_none()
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
            && self.frame.description.is_empty()
            && self.frame.text().is_none()
            && self.frame.agent().is_none()
    }

    /// Only the input line shows. A message needs the footer, and so the full layout.
    fn is_compact(&self) -> bool {
        self.is_unsearched_root() && self.frame.error.is_none() && self.frame.notice.is_none()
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
        self.frame.top_entry = None;
        self.frame.selection_explicit = false;
        self.frame.selected = 0;
        self.set_sections(vec![section]);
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
        let searches = |source: &SourceRows| {
            let query = source.answered.as_deref();
            query.is_some_and(|query| !query.trim().is_empty())
        };
        let searched = searches(source);
        source.status_ids = status_ids;
        source.answered = answered;
        if searches(source) != searched {
            // A page and its search results can have different columns.
            self.frame.column_fit.widest.clear();
            self.frame.note_cells();
        }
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
        if self.selection_required() {
            return None;
        }
        let id = frame
            .matches
            .get(frame.selected)
            .map(|i| frame.entries[*i].id.as_str())?;
        let seen = frame.drawn.as_deref() == Some(id)
            && match &frame.source {
                Some(source) => {
                    source.answered.as_deref() == Some(self.query())
                        && !source.status_ids.contains(id)
                },
                None => id.starts_with(PEER_AGENT_PREFIX),
            };
        (frame.selection_explicit || seen).then_some(id)
    }

    /// Record that the user can see the highlighted entry of `layout`.
    pub fn mark_drawn(&mut self, layout: &CommandPaletteLayout) {
        let Some(id) = self.selected_entry().map(|entry| entry.id.clone()) else {
            return;
        };
        let selected = self.frame.selected;
        if layout
            .result_rows
            .iter()
            .any(|row| matches!(row, ResultRow::Entry(index, 0) if *index == selected))
        {
            self.frame.drawn = Some(id);
            if let Some(source) = &mut self.frame.source {
                source.await_draw = false;
            }
        }
    }

    fn is_status(&self, id: &str) -> bool {
        self.frame
            .source
            .as_ref()
            .is_some_and(|source| source.status_ids.contains(id))
    }

    fn selection_required(&self) -> bool {
        self.frame.selection_required.is_some()
    }

    /// The best match, passing over rows that are not destinations.
    fn automatic_row(&self) -> usize {
        if self.agent_picker() && !self.query().trim().is_empty() {
            // Keep Filters reachable with Up, but Enter should inspect the best hit.
            return self
                .frame
                .matches
                .iter()
                .position(|i| self.frame.entries[*i].kind == EntryKind::Agent)
                .unwrap_or(0);
        }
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
            let chosen = std::mem::take(&mut self.frame.selection_explicit);
            let held_peer = held
                .as_deref()
                .is_some_and(|id| id.starts_with(PEER_AGENT_PREFIX));
            if !held_peer && held.is_some() && (self.frame.returned || (self.outdated() && !chosen))
            {
                // The action that the user came back from removed the row. Stay beside it.
                self.frame.returned = false;
                if let Some(source) = &mut self.frame.source {
                    source.await_draw = true;
                }
                if self
                    .selected_entry()
                    .is_some_and(|entry| self.is_status(&entry.id))
                {
                    self.frame.selected = self.automatic_row();
                }
                return;
            }
            if held_peer || (held.is_some() && self.frame.source.is_some()) {
                self.frame.selection_required = Some(self.frame.input.get_text().to_owned());
                // An earlier message must not hide the request to select again.
                self.frame.error = None;
            }
            // `rematch` left the index of a row that is gone within the remaining rows.
            if !self.selection_required() {
                self.frame.selected = self.automatic_row();
            }
        }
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
        self.drop_repeated_enter();
    }

    /// Forget an Enter that was pressed again before this page opened. It would choose something
    /// that the user has not seen. One that follows a typed text was meant for this page.
    fn drop_repeated_enter(&mut self) {
        while matches!(self.typed_ahead.front(), Some(TypedAhead::Key(key)) if key.bare_key == BareKey::Enter)
        {
            self.typed_ahead.pop_front();
        }
    }

    /// Show a view with nothing under it. Text typed into the view it replaces stays, and
    /// searches the new one. An Enter that followed it waits for the rows of the new one.
    pub fn open_first_page(&mut self, id: u64, title: String) {
        self.frames.clear();
        self.frame = PaletteFrame {
            view: id,
            title: Some(title),
            input: std::mem::take(&mut self.frame.input),
            waiting_enter: self.frame.waiting_enter,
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

    /// Close the views above `view`, which keeps its search and selection. Returns whether
    /// `view` is open.
    pub fn return_to(&mut self, view: u64) -> bool {
        if self.frame.view != view {
            let Some(index) = self.frames.iter().rposition(|frame| frame.view == view) else {
                return false;
            };
            self.frames.truncate(index + 1);
            self.frame = self.frames.pop().unwrap_or_default();
        }
        self.frame.busy = false;
        self.frame.error = None;
        self.frame.returned = true;
        for frame in self.frames.iter_mut().chain([&mut self.frame]) {
            if let Some(source) = &mut frame.source {
                source.outdated = true;
            }
        }
        self.drop_repeated_enter();
        true
    }

    /// Whether an action finished since the provider read the rows of this view.
    pub fn outdated(&self) -> bool {
        let source = self.frame.source.as_ref();
        source.is_some_and(|source| source.outdated)
    }

    /// The provider read the rows of this view again.
    pub fn set_current(&mut self) {
        if let Some(source) = &mut self.frame.source {
            source.outdated = false;
        }
    }

    /// Clear a search that finds nothing since the user came back to this view: the action that
    /// they came back from took away the row that they had searched for.
    pub fn drop_stale_search(&mut self) -> bool {
        let stale = self.frame.returned && !self.query().is_empty();
        if stale {
            self.clear_view_search();
        }
        stale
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

    pub fn page(&self) -> PageId {
        PageId {
            view: self.frame.view,
            picker: self.frame.picker,
            form: self.frame.form().map(|form| form.id.clone()),
        }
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
        self.refresh_waiting_notice();
    }

    pub fn description(&self) -> &str {
        &self.frame.description
    }

    pub fn set_description(&mut self, description: String) {
        self.frame.description = description;
    }

    /// Table columns and each entry's cells; empty columns show a plain list.
    pub fn set_table(&mut self, columns: Vec<Column>, cells: BTreeMap<String, Vec<String>>) {
        if self.frame.columns == columns && self.frame.table_cells == cells {
            return;
        }
        self.frame.columns = columns;
        self.frame.table_cells = cells;
        self.frame.note_cells();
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
        // The score, and whether a name matches that well. An entry that only an alias finds
        // comes after the one with that name.
        const UNRANKED: (u32, bool) = (0, false);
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
                            | EntryKind::Macro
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
                            return Some((index, UNRANKED));
                        }
                        if navigation.contains(&entry.id) {
                            return None;
                        }
                    } else {
                        return Some((index, UNRANKED));
                    }
                }
                if self.frame.picker == Some(EntryKind::Agent) && entry.id == "agent-filters" {
                    return Some((index, (u32::MAX, true)));
                }
                let section = self.frame.entry_sections[index].map(|i| &self.frame.sections[i]);
                let semantic = section.is_some_and(|s| s.semantic);
                if semantic && !ranked_root_search {
                    return Some((index, UNRANKED));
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
                let mut score = |text: &String| {
                    pattern.score(Utf32Str::new(text, &mut buffer), &mut self.matcher)
                };
                let alias = entry.aliases.iter().filter_map(&mut score).max();
                let name = std::iter::once(&inline(&entry.label).text)
                    .chain(
                        self.frame
                            .agent_presentations
                            .get(&entry.id)
                            .filter(|_| entry.kind == EntryKind::Agent)
                            .into_iter()
                            .flat_map(|agent| [&agent.project, &agent.branch]),
                    )
                    .chain(section.filter(|_| ranked_root_search).map(|s| &s.title))
                    .filter_map(score)
                    .max();
                name.max(alias)
                    .map(|score| (index, (score, name >= alias)))
                    .or_else(|| semantic.then_some((index, UNRANKED)))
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
            ordered_agents.sort_by_cached_key(|(index, (score, _))| {
                std::cmp::Reverse((
                    self.agent_exact_location_match(&self.frame.entries[*index], &query.text),
                    *score,
                ))
            });
        }
        matches.sort_by_key(|(index, score)| {
            let section = self.frame.entry_sections[*index];
            let group = match self.frame.entries[*index].kind {
                EntryKind::Plugin if ranked_root_search && score.0 > 0 => 0,
                EntryKind::Plugin => 3 + section.unwrap_or(0),
                EntryKind::Session => 1,
                EntryKind::ExitedSession => 2,
                _ => 0,
            };
            (
                group,
                std::cmp::Reverse(if self.theme_picker() {
                    UNRANKED
                } else {
                    *score
                }),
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
        self.refresh_waiting_notice();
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
        self.frame.drawn = None;
        self.frame.selection_required = None;
        self.frame.selection_explicit = false;
        self.frame.selected = 0;
        self.frame.top_entry = None;
        self.frame.error = None;
        self.rematch();
    }

    pub fn open_form(&mut self, form: Form) {
        self.frame.help_offset = 0;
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

    /// The next input that arrived while an action ran, for `replay` on the page that is open
    /// now. A confirmation is only answered by someone who can read it, and an error stops
    /// what the user had in mind, so both drop the rest.
    pub fn next_typed_ahead(&mut self) -> Option<TypedAhead> {
        if self.frame.busy {
            return None;
        }
        if self.frame.error.is_some() || self.frame.form().is_some_and(|form| form.confirmation) {
            self.typed_ahead.clear();
        }
        self.typed_ahead.pop_front()
    }

    /// Handle input that was typed before the page opened. A result that the page reports stays
    /// until the user presses a key that follows it.
    pub fn replay(&mut self, input: TypedAhead) -> Outcome {
        let (view, notice) = (self.frame.view, self.frame.notice.clone());
        let outcome = match input {
            TypedAhead::Key(key) => self.handle_key(key),
            TypedAhead::Text(text) => {
                self.insert_text(&text);
                Outcome::None
            },
        };
        if let Some(notice) = notice
            && self.frame.view == view
            && self.frame.error.is_none()
        {
            self.set_notice(notice);
        }
        outcome
    }

    pub fn clear_typed_ahead(&mut self) {
        self.typed_ahead.clear();
    }

    fn type_ahead(&mut self, input: TypedAhead) {
        if self.interrupted_prompt_input {
            return;
        }
        let bytes = |input: &TypedAhead| match input {
            TypedAhead::Key(_) => 0,
            TypedAhead::Text(text) => text.len(),
        };
        let held: usize = self.typed_ahead.iter().map(bytes).sum();
        if self.typed_ahead.len() < TYPED_AHEAD_ITEMS && held + bytes(&input) <= TYPED_AHEAD_BYTES {
            self.typed_ahead.push_back(input);
        } else if self
            .frame
            .agent()
            .is_some_and(|agent| agent.prompt_text().is_some())
        {
            // A later Enter must never send a partial instruction. Discard the
            // entire interrupted edit, including any keys until the reply.
            self.typed_ahead.clear();
            self.interrupted_prompt_input = true;
        }
    }

    pub fn finish_prompt_wait(&mut self) {
        if std::mem::take(&mut self.interrupted_prompt_input) {
            let warning =
                "Queued input too long. Re-enter the follow-up and review before sending.";
            let message = self
                .error_text()
                .map_or_else(|| warning.to_owned(), |error| format!("{error} {warning}"));
            self.set_error(message);
        }
    }

    /// The Enter that waited for the rows of the query, if they are here now.
    pub fn take_waiting_enter(&mut self) -> Outcome {
        if !self.frame.waiting_enter || self.frame.busy || self.awaiting_source_selection() {
            return Outcome::None;
        }
        // A source has answered by now. Elsewhere, wait for every provider.
        if self.frame.pending && self.frame.source.is_none() {
            return Outcome::None;
        }
        let entry = self
            .selected_entry()
            .map(|entry| (entry.id.clone(), self.is_status(&entry.id)));
        self.frame.waiting_enter = false;
        match entry {
            Some((id, false)) => Outcome::Activate(id),
            _ => Outcome::None,
        }
    }

    /// Report a result in the footer until the next key.
    pub fn set_notice(&mut self, notice: String) {
        self.frame.error = None;
        self.frame.notice = Some(notice);
        self.frame.message_unread = true;
    }

    fn show_error(&mut self, error: PaletteError) {
        self.typed_ahead.clear();
        self.frame.waiting_enter = false;
        self.frame.notice = None;
        // A background poll that fails the same way again must not unfold a message that the
        // user has read.
        let repeated = matches!(
            (&self.frame.error, &error),
            (
                Some(PaletteError::Message { text: shown, .. }),
                PaletteError::Message { text, .. },
            ) if shown == text
        );
        self.frame.message_unread |= !repeated;
        self.frame.error = Some(error);
    }

    pub fn clear_error(&mut self) {
        self.frame.error = None;
    }

    /// Remove `message` if it is the error on screen, and show `replacement` instead. A different
    /// error stays.
    pub fn resolve_error(&mut self, message: &str, replacement: Option<String>) {
        if self
            .reported_error()
            .is_some_and(|(shown, _)| shown == message)
        {
            self.frame.error = replacement.map(PaletteError::reported);
        }
    }

    pub fn set_error(&mut self, error: String) {
        self.show_error(PaletteError::reported(error));
    }

    /// Show why the action `label` failed. `error` alone identifies the failure when it is
    /// resolved later.
    pub fn set_execution_error(&mut self, label: &str, error: String, request: Arc<AtomicBool>) {
        // A form that was submitted already has its name at the top.
        let titled = self
            .frame
            .form()
            .is_some_and(|form| !form.confirmation && self.action_label(&form.id) == label);
        let text = if titled {
            error.clone()
        } else {
            format!("{label}: {error}")
        };
        self.show_error(PaletteError::Message {
            text,
            reported: Some((error, Some(request))),
        });
    }

    pub fn resolve_execution_error(&mut self, message: &str, request: &Arc<AtomicBool>) {
        if self.reported_error().is_some_and(|(shown, origin)| {
            shown == message
                && origin
                    .as_ref()
                    .is_some_and(|origin| Arc::ptr_eq(origin, request))
        }) {
            self.clear_error();
        }
    }

    /// The error on screen, without the name of the action that it is about.
    fn error_text(&self) -> Option<String> {
        match self.frame.error.as_ref()? {
            PaletteError::Message { text, reported } => {
                Some(reported.as_ref().map_or(text, |(error, _)| error).clone())
            },
            PaletteError::Number { label, .. } => Some(label.clone()),
            PaletteError::Status { .. } => None,
        }
    }

    fn reported_error(&self) -> Option<&(String, Option<Arc<AtomicBool>>)> {
        match &self.frame.error {
            Some(PaletteError::Message { reported, .. }) => reported.as_ref(),
            _ => None,
        }
    }

    pub fn back(&mut self) -> Outcome {
        self.frame.error = None;
        self.typed_ahead.clear();
        if self.theme_picker() && self.frame.form().is_some() {
            return Outcome::Cancel;
        }
        if self.frame.busy {
            return Outcome::Cancel;
        }
        if self.is_first_page() {
            return Outcome::Dismiss;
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
            self.frame.help_offset = 0;
            return Outcome::None;
        }
        if let Some((picker, input, selected)) = self.frame.saved_search.pop() {
            self.frame.selection_required = None;
            self.frame.input = input;
            self.frame.picker = picker;
            self.frame.drawn = None;
            self.frame.top_entry = None;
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
        if self.frame.busy {
            if key.bare_key == BareKey::Esc {
                return self.back();
            }
            self.type_ahead(TypedAhead::Key(key));
            return Outcome::None;
        }
        self.note_input();
        if self.with_form(|form, _| form.capture(&key)) == Some(true) {
            return Outcome::None;
        }
        if key.bare_key == BareKey::Esc {
            return self.back();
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
        if self.description_key(&key) {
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

    /// Alt+PgUp/PgDn pages a long description in any non-agent mode.
    fn description_key(&mut self, key: &KeyWithModifier) -> bool {
        if self.frame.description.is_empty()
            || !key.has_only_modifiers(&[KeyModifier::Alt])
            || !matches!(key.bare_key, BareKey::PageUp | BareKey::PageDown)
        {
            return false;
        }
        self.scroll_description(key.bare_key == BareKey::PageDown);
        true
    }

    fn scroll_description(&mut self, down: bool) {
        let memo = &self.frame.memo;
        let page = memo.description_rows.max(1);
        let end = memo.description_total.saturating_sub(page);
        self.frame.description_offset = moved(self.frame.description_offset, down, page, end);
    }

    fn scroll_help(&mut self, down: bool, lines: usize) {
        let memo = &self.frame.memo;
        let end = memo.help_total.saturating_sub(memo.help_rows);
        self.frame.help_offset = moved(self.frame.help_offset, down, lines, end);
    }

    fn help_overflows(&self) -> bool {
        self.frame.memo.help_total > self.frame.memo.help_rows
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
        if matches!(key.bare_key, BareKey::PageUp | BareKey::PageDown) {
            let down = key.bare_key == BareKey::PageDown;
            if self.help_overflows() {
                self.scroll_help(down, self.frame.memo.help_rows.max(1));
            } else {
                self.scroll_description(down);
            }
            return Outcome::None;
        }
        let error = self.error_text();
        let done = self.with_form(|form, matcher| {
            let focused = form.selected;
            let event = form.key(key, error.as_deref(), matcher);
            (event, form.selected != focused)
        });
        let Some((event, moved)) = done else {
            return Outcome::None;
        };
        if moved {
            self.frame.help_offset = 0;
        }
        self.form_outcome(event)
    }

    fn form_outcome(&mut self, event: FormEvent) -> Outcome {
        match event {
            FormEvent::None => Outcome::None,
            FormEvent::Back => self.back(),
            FormEvent::Submit { id, values } => Outcome::Submit { id, values },
            FormEvent::Invalid(error) => {
                self.show_error(error);
                Outcome::None
            },
        }
    }

    fn list_key(&mut self, key: KeyWithModifier) -> Outcome {
        if self.agent_picker()
            && key.bare_key == BareKey::Tab
            && (key.has_no_modifiers() || key.has_only_modifiers(&[KeyModifier::Shift]))
        {
            self.next_waiting_agent(key.has_modifiers(&[KeyModifier::Shift]));
            return Outcome::None;
        }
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
            BareKey::Enter if key.has_no_modifiers() => return self.choose(),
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

    /// What Enter does in a list.
    fn choose(&mut self) -> Outcome {
        // Without a search, Enter would choose whatever comes first in rows nobody has seen.
        let searched = !self.query().trim().is_empty();
        if self.awaiting_source_selection() {
            self.frame.waiting_enter = searched;
            return Outcome::None;
        }
        let Some(entry) = self.selected_entry() else {
            self.frame.waiting_enter =
                searched && self.frame.pending && self.frame.matches.is_empty();
            return Outcome::None;
        };
        if self
            .frame
            .source
            .as_ref()
            .is_some_and(|source| source.await_draw)
        {
            return Outcome::None;
        }
        if self.is_status(&entry.id) {
            let error = PaletteError::Status {
                id: entry.id.clone(),
                text: status_text(entry),
            };
            self.show_error(error);
            return Outcome::None;
        }
        Outcome::Activate(entry.id.clone())
    }

    pub fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.frame.busy {
            self.type_ahead(TypedAhead::Text(text.into()));
            return;
        }
        if self.frame.text().is_some() || self.frame.agent().is_some_and(|a| a.read_only_reader()) {
            return;
        }
        self.note_input();
        let error = self.error_text();
        if let Some(event) = self.with_form(|form, _| form.insert_text(text, error.as_deref())) {
            self.form_outcome(event);
            return;
        }
        let PaletteFrame { mode, input, .. } = &mut self.frame;
        match mode {
            PaletteMode::Agent(agent) => agent.insert_text(input, text),
            _ => {
                input.insert_text(&one_line(text));
                self.rematch_query();
            },
        }
    }

    fn rematch_query(&mut self) {
        self.frame.drawn = None;
        self.frame.top_entry = None;
        if self.is_root() {
            self.frame.browsing = false;
        }
        self.frame.selection_explicit = false;
        self.frame.error = None;
        let query = self.frame.input.get_text();
        if self.frame.selection_required.as_deref() != Some(query) {
            self.frame.selection_required = None;
        }
        if !self.selection_required() {
            self.frame.selected = 0;
        }
        self.rematch();
        if !self.selection_required() {
            self.frame.selected = self.automatic_row();
        }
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

    /// Whether `row` is drawn as the one Enter chooses.
    fn row_highlighted(&self, row: &ResultRow) -> bool {
        self.row_selected(row) && !self.awaiting_source_selection() && !self.is_unsearched_root()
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
                self.frame.selection_required = None;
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

    /// The last column, if it explains the rows.
    fn explaining_column(&self) -> Option<usize> {
        let last = self.frame.columns.len().checked_sub(1)?;
        (last > 0 && self.frame.columns[last].explains).then_some(last)
    }

    /// The widest text that `column` has shown.
    fn widest(&self, column: usize) -> usize {
        let widest = &self.frame.column_fit.widest;
        widest.get(column).copied().unwrap_or(0)
    }

    /// The columns that `width` cells show, each with its index and width, and the gap between
    /// them. A table with rows leaves out the columns that have shown no text, and every table
    /// the explanations of its rows where they do not fit.
    fn table_columns(&self, width: usize) -> (Vec<(usize, usize)>, usize) {
        let explaining = self.explaining_column();
        let columns = 0..self.frame.columns.len();
        let has_text = |column: &usize| self.widest(*column) > 0;
        // Before the first rows arrive, nothing is known about the columns.
        let unknown = self.frame.matches.is_empty() && !columns.clone().any(|c| has_text(&c));
        let mut shown: Vec<usize> = columns.filter(|c| unknown || has_text(c)).collect();
        let columns = self.fit_columns(&shown, width);
        if let Some(&(last, cells)) = columns.0.last()
            && explaining == Some(last)
            && cells < EXPLAINING_CELLS
            && cells < self.widest(last)
            && self.detail_height(last, width) + DETAIL_ROOM <= self.frame.column_fit.room
        {
            shown.pop();
            return self.fit_columns(&shown, width);
        }
        columns
    }

    /// Share `width` cells between the `shown` columns. Cells that are left go to columns whose
    /// text is cut.
    fn fit_columns(&self, shown: &[usize], width: usize) -> (Vec<(usize, usize)>, usize) {
        let columns: Vec<&Column> = shown.iter().map(|i| &self.frame.columns[*i]).collect();
        let (mut widths, gap) = table_widths(&columns, width);
        if self.explaining_column().is_some() {
            let used = widths.iter().sum::<usize>() + gap * widths.len().saturating_sub(1);
            let mut spare = width.saturating_sub(used);
            for ((index, column), width) in shown.iter().zip(columns).zip(&mut widths) {
                let needed = self.widest(*index).max(terminal_width(&column.header));
                let extra = needed.saturating_sub(*width).min(spare);
                *width += extra;
                spare -= extra;
            }
        }
        (shown.iter().copied().zip(widths).collect(), gap)
    }

    /// The lines to keep below the rows for the texts of `column`.
    fn detail_height(&self, column: usize, width: usize) -> usize {
        if self.widest(column) <= width {
            1
        } else {
            DETAIL_LINES
        }
    }

    /// The highlighted row's text for the column that is left out for lack of room, and the
    /// lines to keep for it.
    fn table_detail(&self, width: usize) -> (Vec<MdLine>, usize) {
        let (shown, _) = self.table_columns(width);
        let left_out = |column: &usize| {
            self.widest(*column) > 0 && shown.iter().all(|(index, _)| index != column)
        };
        let Some(column) = self.explaining_column().filter(left_out) else {
            return (vec![], 0);
        };
        let height = self.detail_height(column, width);
        let text = self
            .selected_entry()
            .filter(|_| !self.awaiting_source_selection())
            .and_then(|entry| self.frame.table_cells.get(&entry.id)?.get(column));
        let lines = text.map_or(vec![], |text| {
            clipped_lines(&one_line(text), width, height)
                .into_iter()
                .map(|line| line.indent(2))
                .collect()
        });
        (lines, height)
    }

    fn table_lines(&self, cells: &[String], width: usize, max_lines: usize) -> Vec<MdLine> {
        #[cfg(test)]
        table_tests::WRAPS.set(table_tests::WRAPS.get() + 1);
        let (shown, gap) = self.table_columns(width);
        // An explanation steps back behind the row that it explains.
        let quiet = self.explaining_column();
        let columns: Vec<(usize, usize, Vec<MdLine>)> = shown
            .into_iter()
            .map(|(index, width)| {
                // Cells are plain text, never Markdown.
                let text = cells
                    .get(index)
                    .map(|text| one_line(text))
                    .unwrap_or_default();
                let limit = self.frame.columns[index].max_lines.min(max_lines).max(1);
                (index, width, clipped_lines(&text, width, limit))
            })
            .collect();
        let height = columns.iter().map(|c| c.2.len()).max().unwrap_or(0).max(1);
        (0..height)
            .map(|line| {
                let mut row = MdLine::blank();
                for (position, (index, width, lines)) in columns.iter().enumerate() {
                    if position > 0 {
                        append(&mut row, &MdLine::plain(" ".repeat(gap)));
                    }
                    let text = lines.get(line).map(|l| l.text.as_str()).unwrap_or_default();
                    let cell = fit(text, *width, ' ');
                    append(
                        &mut row,
                        &if quiet == Some(*index) {
                            dim(&cell)
                        } else {
                            MdLine::plain(cell)
                        },
                    );
                }
                row
            })
            .collect()
    }

    fn cached_lines(&self, index: usize, width: usize) -> Option<&[MdLine]> {
        let fit = &self.frame.column_fit;
        if fit.width != width {
            return None;
        }
        let entry = &self.frame.entries[self.frame.matches[index]];
        fit.lines.get(&entry.id).map(Vec::as_slice)
    }

    fn entry_lines(&self, index: usize, width: usize, max_lines: usize) -> Cow<'_, [MdLine]> {
        use unicode_width::UnicodeWidthStr;
        let entry = &self.frame.entries[self.frame.matches[index]];
        if !self.frame.columns.is_empty()
            && let Some(cells) = self.frame.table_cells.get(&entry.id)
        {
            if let Some(lines) = self.cached_lines(index, width)
                && lines.len() <= max_lines
            {
                return Cow::Borrowed(lines);
            }
            // A row cut off at the bottom needs a new ellipsis on its last visible line.
            return Cow::Owned(self.table_lines(cells, width.saturating_sub(2), max_lines));
        }
        let shortcut = take_columns(&entry.shortcut, width.saturating_sub(3));
        let width = width.saturating_sub(shortcut.width() + usize::from(!shortcut.is_empty()));
        let width = width - width.saturating_sub(1).min(2);
        if width == 0 {
            return Cow::Owned(vec![MdLine::blank()]);
        }
        if let Some(agent) = self.agent_presentation(index) {
            return Cow::Owned(agent.lines(width, max_lines));
        }
        let mut description = MdLine::blank();
        if !entry.description.is_empty() {
            description = inline(&entry.description).prepend(" — ", MdStyle::default());
            for style in &mut description.styles {
                style.dim = true;
            }
        }
        // A command between the rows of a table wraps whole, as they do.
        let table = !self.frame.columns.is_empty();
        let mut label = inline(&entry.label);
        let indent = 2.min(width.saturating_sub(1));
        let mut wrap_at = width;
        if table {
            append(&mut label, &description);
            if terminal_width(&label.text) > width {
                wrap_at -= indent;
            }
        }
        let mut lines = wrap_inline(&label, wrap_at);
        for line in lines.iter_mut().skip(1) {
            *line = std::mem::take(line).indent(indent);
        }
        let truncated =
            lines.len() > max_lines || lines.iter().any(|line| line.text.width() > width);
        lines.truncate(max_lines);
        if let Some(last) = lines.last_mut() {
            if truncated {
                last.text = take_columns(&last.text, width.saturating_sub(1));
                last.styles.truncate(last.text.chars().count());
                append(last, &MdLine::plain("…"));
            } else if !table {
                append(last, &description);
            }
        }
        Cow::Owned(lines)
    }

    fn agent_presentation(&self, index: usize) -> Option<&AgentPresentation> {
        let entry = &self.frame.entries[self.frame.matches[index]];
        (entry.kind == EntryKind::Agent)
            .then(|| self.frame.agent_presentations.get(&entry.id))
            .flatten()
    }

    fn next_waiting_agent(&mut self, reverse: bool) {
        let count = self.frame.matches.len();
        let next = (1..=count)
            .map(|step| (self.frame.selected + if reverse { count - step } else { step }) % count)
            .find(|&index| {
                self.agent_presentation(index)
                    .is_some_and(|agent| agent.state == yinz_types::agent::AgentState::Waiting)
            });
        if let Some(index) = next {
            self.select_row(&ResultRow::Entry(index, 0));
        } else if self.frame.error.is_none() {
            self.set_notice(NO_WAITING.into());
        }
    }

    fn refresh_waiting_notice(&mut self) {
        if self.frame.notice.as_deref() == Some(NO_WAITING)
            && (0..self.frame.matches.len()).any(|i| {
                self.agent_presentation(i)
                    .is_some_and(|agent| agent.state == yinz_types::agent::AgentState::Waiting)
            })
        {
            self.frame.notice = None;
        }
    }

    fn agents_title(&self, width: usize) -> MdLine {
        use yinz_types::agent::AgentState::*;
        let mut counts = [(Waiting, 0), (Busy, 0), (Idle, 0), (Exited, 0)];
        for agent in (0..self.frame.matches.len()).filter_map(|i| self.agent_presentation(i)) {
            if let Some((_, count)) = counts.iter_mut().find(|(state, _)| *state == agent.state) {
                *count += 1;
            }
        }
        let total: usize = counts.iter().map(|(_, count)| count).sum();
        if total == 0 {
            return MdLine::plain(if self.query().trim().is_empty() {
                "Agents · None live"
            } else {
                "Agents · No matches"
            });
        }
        let mut line = MdLine::plain(format!("Agents ({total})"));
        let hint = "  Tab Next waiting";
        let waiting = counts[0].1 > 0;
        let mut stats = MdLine::blank();
        for (state, count) in counts {
            if count == 0 {
                continue;
            }
            let (glyph, _, color) = yinz_terminal::ui::agent_title::status(state);
            let text = format!("  {glyph} {count}");
            let style = MdStyle {
                color,
                bold: state == Waiting,
                ..Default::default()
            };
            append(
                &mut stats,
                &MdLine {
                    styles: vec![style; text.chars().count()],
                    text,
                },
            );
        }
        if terminal_width(&line.text) + terminal_width(&stats.text) <= width {
            append(&mut line, &stats);
        }
        if waiting && terminal_width(&line.text) + terminal_width(hint) <= width {
            append(&mut line, &MdLine::plain(hint));
        }
        line
    }

    fn has_visible_focus_marker(&self, layout: &CommandPaletteLayout) -> bool {
        if self.frame.form().is_some() || self.frame.text().is_some() {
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
            } else if !self.frame.columns.is_empty() {
                COMMAND_LINES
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
                    // Only drawing a visible clipped row needs the new ellipsis.
                    let height = self.cached_lines(index, width).map_or_else(
                        || self.entry_lines(index, width, max_lines).len(),
                        |lines| lines.len().min(max_lines),
                    );
                    (0..height)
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
        let rows = self.wrapped_result_rows(capacity, self.frame.memo.result_width);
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
        if rows.len() > capacity
            && let Some(anchor) = self.frame.top_entry.as_deref()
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
        // The highlight starts below the rows that only report something. Show those too.
        let reports = |row: &ResultRow| match row {
            ResultRow::Entry(index, _) => {
                self.is_status(&self.frame.entries[self.frame.matches[*index]].id)
            },
            _ => true,
        };
        if first_fitting == 0 && rows[..start].iter().all(reports) {
            start = 0;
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

    /// The highlighted entry's place in the list and the number of entries, if `visible` leaves
    /// some out.
    fn list_position(&self, visible: &[ResultRow]) -> Option<(Option<usize>, usize)> {
        let index = |row: &ResultRow| match row {
            ResultRow::Entry(index, _) => Some(*index),
            _ => None,
        };
        let visible: std::collections::BTreeSet<_> = visible.iter().filter_map(index).collect();
        // Display order can differ from match order for provider sections. Count each entry
        // once, even if it wraps or appears in several sections.
        let mut seen = std::collections::BTreeSet::new();
        let entries: Vec<_> = self
            .result_rows(1)
            .iter()
            .filter_map(index)
            .filter(|index| seen.insert(*index))
            .collect();
        if visible.is_empty() || visible.len() >= entries.len() {
            return None;
        }
        let place = entries
            .iter()
            .position(|index| self.row_highlighted(&ResultRow::Entry(*index, 0)))
            .map(|position| position + 1);
        Some((place, entries.len()))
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
        self.note_columns(surface);
        let (mut layout, memo) = self.measure(surface);
        self.frame.description_offset = memo.description_offset;
        if let Some(top) = &memo.top_entry {
            self.frame.top_entry = Some(top.clone());
        }
        let PaletteFrame {
            mode,
            input,
            busy,
            pending,
            ..
        } = &mut self.frame;
        if let PaletteMode::Agent(agent) = mode {
            layout.agent = Some(agent.layout(
                layout.rect,
                layout.border,
                input,
                &layout.message_lines,
                *busy || *pending,
                arrow_fonts,
            ));
        }
        self.frame.memo = memo;
        layout
    }

    fn cols(&self) -> usize {
        // A page keeps the width of the pages under it, so the window does not jump.
        self.frames
            .iter()
            .filter(|frame| frame.view != 0)
            .chain([&self.frame])
            .map(PaletteFrame::cols)
            .max()
            .unwrap_or(NARROW_COLS)
    }

    /// Fit a list into `max_rows`: as few rows as show everything.
    fn fit_list(
        &self,
        max_rows: usize,
        border: usize,
        width: usize,
        description: usize,
        detail: usize,
    ) -> PageFit {
        let header = usize::from(!self.frame.columns.is_empty());
        let fit = |rows: usize, description: usize| PageFit {
            rows,
            description,
            options: body_rows(rows, border).saturating_sub(description),
            ..PageFit::default()
        };
        // On a short surface the description scrolls and the rows keep most of the room.
        let shared = |rows: usize| {
            let shown = rows.saturating_sub(7).min(rows / 3).max(1);
            fit(
                rows,
                shown
                    .min(body_rows(rows, border).saturating_sub(1))
                    .min(description),
            )
        };
        let most = shared(max_rows);
        let required = self
            .wrapped_result_rows(most.options.saturating_sub(header), width)
            .len()
            .max(1)
            + header
            + detail;
        let rows = (required + description + 5).max(max_rows.min(6));
        if rows <= max_rows {
            return fit(rows, description);
        }
        (max_rows.min(6)..=max_rows)
            .map(shared)
            .find(|fit| required <= fit.options && fit.description >= most.description)
            .unwrap_or(most)
    }

    /// The columns and the most rows that the page can cover on `surface`, and its border.
    fn bounds(&self, surface: Viewport) -> (usize, usize, usize) {
        let cols = surface.cols.min(self.cols());
        let compact = self.is_compact();
        let most = if compact {
            3
        } else if !matches!(self.frame.mode, PaletteMode::List { form: None, .. }) {
            PAGE_ROWS
        } else if self.frame.columns.is_empty() {
            (surface.rows * 3 / 5).max(1)
        } else {
            // A table is a page of its own, and needs more of a short terminal to be useful.
            (surface.rows * 4 / 5).max(TABLE_ROWS)
        };
        let max_rows = most.min(surface.rows);
        let border = usize::from(cols >= 3 && (max_rows >= 4 || (max_rows == 3 && compact)));
        (cols, max_rows, border)
    }

    /// The lines of the description on a page with `width` cells inside its border.
    fn description_lines(&self, width: usize) -> Vec<MdLine> {
        if self.frame.description.is_empty() {
            return vec![];
        }
        md::render(&self.frame.description, width, Options::compact())
    }

    /// Prepare the columns of a table for `surface`.
    fn note_columns(&mut self, surface: Viewport) {
        if self.frame.columns.is_empty() {
            return;
        }
        let (cols, max_rows, border) = self.bounds(surface);
        let width = cols.saturating_sub(2 * border);
        let description = self.description_lines(width).len();
        let fit = &mut self.frame.column_fit;
        let room = body_rows(max_rows, border).saturating_sub(description);
        if fit.room != room || fit.width != width {
            fit.lines.clear();
            fit.room = room;
            fit.width = width;
        }
        if fit.cols != cols {
            // Every column moves now, so only the rows on screen count. A column that has shown
            // a text still stays.
            fit.cols = cols;
            for widest in &mut fit.widest {
                *widest = (*widest).min(1);
            }
            self.frame.note_cells();
        }
        if self.frame.column_fit.lines.is_empty() {
            let cells = self.frame.table_cells.iter();
            self.frame.column_fit.lines = cells
                .map(|(id, cells)| {
                    let lines = self.table_lines(cells, width.saturating_sub(2), usize::MAX);
                    (id.clone(), lines)
                })
                .collect();
        }
    }

    /// The layout for `surface` and what it measured, without changing the palette. `layout`
    /// adds an agent view's own layout, which can move the agent's scroll position.
    fn measure(&self, surface: Viewport) -> (CommandPaletteLayout, LayoutMemo) {
        let (cols, max_rows, border) = self.bounds(surface);
        let compact = self.is_compact();
        let list = matches!(self.frame.mode, PaletteMode::List { form: None, .. });
        let width = cols.saturating_sub(2 * border);
        let description_lines = self.description_lines(width);
        let description_total = description_lines.len();
        let text_lines = match self.frame.text() {
            Some(view) if !view.text.is_empty() => {
                md::render(&view.text, width, Options::compact())
            },
            _ => vec![],
        };
        let form = self.frame.form();
        let confirmation = form.is_some_and(|form| form.confirmation);
        let (help_lines, help_height) = form.map_or((vec![], 0), |form| form.help(width));
        let help_total = help_lines.len();
        let (mut detail_lines, mut detail_rows) = (vec![], 0);
        let has_description = usize::from(description_total > 0);
        let has_help = usize::from(help_height > 0);
        let fit = match &self.frame.mode {
            PaletteMode::Agent(_) => PageFit {
                rows: max_rows,
                options: body_rows(max_rows, border),
                ..PageFit::default()
            },
            PaletteMode::Text(_) => fit_page(
                max_rows,
                border,
                description_total,
                0,
                text_lines.len().max(1),
                has_description,
            ),
            PaletteMode::List {
                form: Some(form), ..
            } => fit_page(
                max_rows,
                border,
                description_total,
                help_height,
                form.rows(),
                has_description + has_help + usize::from(form.has_gap()),
            ),
            PaletteMode::List { form: None, .. } if compact => PageFit {
                rows: max_rows,
                options: body_rows(max_rows, border),
                ..PageFit::default()
            },
            PaletteMode::List { form: None, .. } => {
                let (lines, height) = self.table_detail(width.saturating_sub(2));
                if height > 0 {
                    detail_lines = lines;
                    // A blank line keeps it apart from the rows.
                    detail_rows = height + 1;
                }
                self.fit_list(max_rows, border, width, description_total, detail_rows)
            },
        };
        let rows = fit.rows;
        let top = (surface.rows / 10).min(surface.rows - rows);
        let mut rect = CellRect {
            x: surface.x + (surface.cols - cols) / 2,
            y: surface.y + top,
            cols,
            rows,
        };
        let input_y = rect.y + border;
        let has_footer = match self.frame.mode {
            PaletteMode::Agent(_) => agent::has_footer(rows.saturating_sub(2 * border)),
            _ => rows >= 5,
        };
        let last = (rect.y + rows).saturating_sub(border + 1);
        // A list can be a single row, which must stay in view when its action fails. A long
        // message gets rows of its own below it, and covers rows only where there are none.
        let below = if list { surface.rows - top - rows } else { 0 };
        let room = last.saturating_sub(input_y) + below;
        // A page too small for a footer also says what happened, until the next key.
        let message_lines = if room > 0 && (has_footer || self.frame.message_unread) {
            let padding = match self.frame.mode {
                PaletteMode::Agent(_) => agent::padding(width),
                _ => 0,
            };
            self.message_lines(width - 2 * padding, room)
        } else {
            vec![]
        };
        let added = message_lines
            .len()
            .saturating_sub(usize::from(has_footer))
            .min(below);
        rect.rows += added;
        let footer_y = (has_footer || !message_lines.is_empty()).then_some(last + added);
        let gap = |present: usize| usize::from(fit.spaced && present > 0);
        let form_gap = fit.spaced && form.is_some_and(Form::has_gap);
        let options_rows = (fit.options + usize::from(form_gap)).saturating_sub(detail_rows);
        let body_y = input_y + 1 + usize::from(rows >= 6);
        let (description_y, help_y, options_y);
        // The question of a confirmation comes first, and the help of a field last.
        if confirmation {
            help_y = body_y;
            description_y = help_y + fit.help + gap(has_help.min(has_description));
            options_y = description_y + fit.description + gap(has_help.max(has_description));
        } else {
            description_y = body_y;
            options_y = description_y + fit.description + gap(has_description);
            help_y = options_y + options_rows + gap(has_help);
        }
        let description_offset = self
            .frame
            .description_offset
            .min(description_total.saturating_sub(fit.description));
        let help_offset = self
            .frame
            .help_offset
            .min(help_total.saturating_sub(fit.help));
        let text_total = text_lines.len();
        let text_offset = self.frame.text().map_or(0, |view| {
            view.offset.min(text_total.saturating_sub(options_rows))
        });
        let window = |lines: Vec<MdLine>, offset: usize, rows: usize| -> Vec<MdLine> {
            lines.into_iter().skip(offset).take(rows).collect()
        };
        let result_rows = self.visible_result_rows(options_rows, width);
        let top_entry = result_rows.iter().find_map(|row| match row {
            ResultRow::Entry(index, 0) => {
                Some(self.frame.entries[self.frame.matches[*index]].id.clone())
            },
            _ => None,
        });
        let memo = LayoutMemo {
            result_width: width,
            page_rows: options_rows,
            text_rows: text_total,
            description_offset,
            description_rows: fit.description,
            description_total,
            help_rows: fit.help,
            help_total,
            top_entry,
        };
        let list_position = if footer_y.is_some() && list {
            self.list_position(&result_rows)
        } else {
            None
        };
        let named_table = self.frame.view != 0 && !self.frame.columns.is_empty();
        let layout = CommandPaletteLayout {
            agent: None,
            rect,
            message_lines,
            help_lines: window(help_lines, help_offset, fit.help),
            help_y,
            help_total,
            detail_lines,
            detail_y: options_y + options_rows + 1,
            description_lines: window(description_lines, description_offset, fit.description),
            description_y,
            border,
            input_y,
            options_y,
            options_rows,
            first_option: form.map_or(0, |form| {
                (form.line_of(form.selected, form_gap) + 1).saturating_sub(options_rows)
            }),
            form_gap,
            footer_y,
            title_y: (list && rows >= 6 && (self.frame.picker.is_some() || named_table))
                .then_some(input_y + 1),
            result_rows,
            list_position,
            text_lines: window(text_lines, text_offset, options_rows),
            text_offset,
            text_total,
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
        self.note_input();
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
        let Some(x) = layout.content_column(position.column()) else {
            return Outcome::None;
        };
        // The message leaves with this click, so the rows under it were not there to click.
        if layout.message_line(y).is_some() {
            return Outcome::None;
        }
        let clicked = self.with_form(|form, _| {
            let row = layout.form_row_at(form, y)?;
            Some(form.click(row, x, layout.content_width()))
        });
        match clicked {
            Some(Some(event)) => {
                self.frame.help_offset = 0;
                return self.form_outcome(event);
            },
            Some(None) => return Outcome::None,
            None => {},
        }
        if self.frame.text().is_some() {
            return Outcome::None;
        }
        if y == layout.input_y {
            let input = &mut self.frame.input;
            if x >= QUERY_PROMPT.len() {
                let cursor = column_to_cursor(
                    QUERY_PROMPT,
                    input.get_text(),
                    input.get_cursor_position(),
                    layout.content_width(),
                    x,
                );
                input.move_to_position(cursor);
            }
            return Outcome::None;
        }
        let Some(row) = y
            .checked_sub(layout.options_y)
            .and_then(|row| layout.result_rows.get(row))
        else {
            return Outcome::None;
        };
        if self.row_highlighted(row) {
            return self.choose();
        }
        if self.is_unsearched_root() && row.selectable() {
            self.frame.browsing = true;
        }
        self.select_row(row);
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
        if layout.rect.is_empty() || self.frame.text().is_some() || self.frame.busy {
            return None;
        }
        if let Some(form) = self.frame.form() {
            let column = form.cursor(layout.content_width())?;
            let line = form.line_of(form.selected, layout.form_gap);
            let y = layout.options_y + line.saturating_sub(layout.first_option);
            return (layout.form_row_at(form, y) == Some(form.selected))
                .then_some((layout.rect.x + layout.border + column, y));
        }
        let (_, column) = self.input_line(layout);
        Some((layout.rect.x + layout.border + column, layout.input_y))
    }

    fn input_line(&self, layout: &CommandPaletteLayout) -> (String, usize) {
        viewport(
            QUERY_PROMPT,
            self.frame.input.get_text(),
            self.frame.input.get_cursor_position(),
            layout.content_width(),
        )
    }

    /// The input row: the query, or the title of a form or a document.
    fn input_text(&self, layout: &CommandPaletteLayout) -> MdLine {
        let title = match &self.frame.mode {
            // The question is the page. Without room for it, it takes the place of the title.
            PaletteMode::List {
                form: Some(form), ..
            } if form.confirmation && !layout.help_lines.is_empty() => "Confirm",
            PaletteMode::List {
                form: Some(form), ..
            } => &form.title,
            PaletteMode::Text(_) => self.frame.title.as_deref().unwrap_or_default(),
            _ => return MdLine::plain(self.input_line(layout).0),
        };
        let mut title = inline(title);
        title
            .styles
            .resize(title.text.chars().count(), MdStyle::default());
        for style in &mut title.styles {
            style.bold = true;
        }
        clip_line(title, layout.content_width())
    }

    /// One row of the result list at terminal row `y`.
    fn list_row(&self, layout: &CommandPaletteLayout, y: usize, width: usize) -> RowContent {
        let row = layout.result_rows.get(y - layout.options_y);
        let is_selected = row.is_some_and(|row| self.row_highlighted(row));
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
                content.markdown = clip_line(content.markdown, label_width);
                let label = content.markdown.text.clone();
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
                } else if self.frame.pending {
                    "Loading…".into()
                } else if self.query().trim().is_empty() {
                    "No matches".into()
                } else {
                    content.markdown = clip_line(MdLine::plain(no_matches(self.query())), width);
                    content.markdown.text.clone()
                }
            },
            None => String::new(),
        };
        content
    }

    /// What the terminal row `y` inside the border shows.
    fn row_content(&self, layout: &CommandPaletteLayout, y: usize, width: usize) -> RowContent {
        let line = |lines: &[MdLine], first: usize| {
            y.checked_sub(first)
                .and_then(|line| lines.get(line))
                .cloned()
        };
        if y == layout.input_y {
            return RowContent::markdown(self.input_text(layout));
        }
        if let Some(message) = layout.message_line(y) {
            return RowContent::markdown(message.clone());
        }
        if Some(y) == layout.footer_y {
            return RowContent::text(self.footer_help(layout, width)).heading();
        }
        if Some(y) == layout.title_y {
            let title = match self.frame.picker {
                Some(EntryKind::Agent) => self.agents_title(width),
                Some(kind) => MdLine::plain(kind.parent_label().unwrap_or_default()),
                None => inline(self.frame.title.as_deref().unwrap_or_default()),
            };
            return RowContent::markdown(clip_line(title, width)).heading();
        }
        if let Some(line) = line(&layout.description_lines, layout.description_y) {
            return RowContent::markdown(line).heading();
        }
        if let Some(line) = line(&layout.help_lines, layout.help_y) {
            let help = RowContent::markdown(line);
            // The question of a confirmation is not a side note.
            return if self.frame.form().is_some_and(|form| form.confirmation) {
                help
            } else {
                help.heading()
            };
        }
        if let Some(line) = line(&layout.detail_lines, layout.detail_y) {
            return RowContent::markdown(line).heading();
        }
        if !(layout.options_y..layout.options_y + layout.options_rows).contains(&y) {
            return RowContent::default();
        }
        match &self.frame.mode {
            PaletteMode::Text(_) => {
                RowContent::markdown(line(&layout.text_lines, layout.options_y).unwrap_or_default())
            },
            PaletteMode::List {
                form: Some(form), ..
            } => layout
                .form_row_at(form, y)
                .map(|row| form.row_content(row, width))
                .unwrap_or_default(),
            _ => self.list_row(layout, y, width),
        }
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
                let frame = if layout.border == 0 {
                    None
                } else if y == rect.y {
                    let title = format!(
                        " Do · Project: {} ",
                        self.current_project.as_deref().unwrap_or("None")
                    );
                    Some(format!("╭{}╮", fit(&title, width, '─')))
                } else if y == rect.y + rect.rows - 1 {
                    Some(format!("╰{}╯", "─".repeat(width)))
                } else {
                    None
                };
                if let Some(frame) = frame {
                    let characters = frame
                        .chars()
                        .map(|c| TerminalCharacter::new_styled(c, border.clone()))
                        .collect();
                    return CharacterChunk::new(characters, rect.x, y);
                }
                let row = self.row_content(layout, y, width);
                let styles = match row.style {
                    RowStyle::Selected => selected.clone(),
                    RowStyle::Heading => heading.clone(),
                    RowStyle::Fill => fill.clone(),
                };
                let text_len = row.text.chars().count();
                let label_span = row.label_span.start..row.label_span.end.min(text_len);
                let text = fit(
                    &row.text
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
                            if (row.shortcut_start..text_len).contains(&index) {
                                subtle.clone()
                            } else if label_span.contains(&index) {
                                text_styles.clone()
                            } else {
                                styles.clone()
                            },
                            row.markdown.styles.get(index).copied().unwrap_or_default(),
                            style,
                            row.selected_agent,
                        ),
                    )
                }));
                if layout.border == 1 {
                    characters.push(TerminalCharacter::new_styled('│', border.clone()));
                }
                CharacterChunk::new(characters, rect.x, y)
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

    fn text(text: String) -> Self {
        Self::markdown(MdLine::plain(text))
    }

    fn heading(self) -> Self {
        Self {
            style: RowStyle::Heading,
            ..self
        }
    }

    fn selected(self, selected: bool) -> Self {
        Self {
            style: if selected {
                RowStyle::Selected
            } else {
                self.style
            },
            ..self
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

/// Cut `line` to `width` cells and mark the cut.
fn clip_line(mut line: MdLine, width: usize) -> MdLine {
    if terminal_width(&line.text) > width {
        line.text = take_columns(&line.text, width.saturating_sub(1));
        line.styles.truncate(line.text.chars().count());
        if width > 0 {
            append(&mut line, &MdLine::plain("…"));
        }
    }
    line
}

/// Wrap `text` into at most `limit` lines and mark what is cut.
fn clipped_lines(text: &str, width: usize, limit: usize) -> Vec<MdLine> {
    if width == 0 {
        return vec![MdLine::blank()];
    }
    let mut lines = if limit <= 1 {
        vec![MdLine::plain(text)]
    } else {
        wrap_inline(&MdLine::plain(text), width)
    };
    if lines.len() > limit.max(1) {
        lines.truncate(limit.max(1));
        if let Some(last) = lines.last_mut() {
            *last = MdLine::plain(format!(
                "{}…",
                take_columns(&last.text, width.saturating_sub(1))
            ));
        }
    }
    lines
        .into_iter()
        .map(|line| clip_line(line, width))
        .collect()
}

/// Text for a single row: line breaks and tabs become spaces.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect()
}

/// What an empty list says about its search.
pub fn no_matches(query: &str) -> String {
    format!("No matches for \"{}\"", one_line(query.trim()))
}

/// Move a scroll position by `lines` and keep it within `0..=end`.
fn moved(offset: usize, down: bool, lines: usize, end: usize) -> usize {
    let offset = offset.min(end);
    if down {
        offset.saturating_add(lines).min(end)
    } else {
        offset.saturating_sub(lines)
    }
}

/// Allocate in terminal cells. Collapse gaps first, then shrink preferred column widths so a
/// flexible subject retains a useful share of the row.
fn table_widths(columns: &[&Column], width: usize) -> (Vec<usize>, usize) {
    let count = columns.len();
    if count == 0 {
        return (vec![], 0);
    }
    let gap = usize::from(width >= count * 2 - 1);
    let available = width.saturating_sub(gap * (count - 1));
    if available == 0 {
        return (vec![0; count], gap);
    }
    let mut widths: Vec<_> = columns.iter().map(|c| c.width.unwrap_or(1)).collect();
    let flexible = columns.iter().position(|c| c.width.is_none());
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

#[cfg(test)]
#[path = "unit/command_palette_page_tests.rs"]
mod page_tests;

#[cfg(test)]
#[path = "unit/command_palette_table_tests.rs"]
mod table_tests;

#[cfg(test)]
#[path = "unit/command_palette_input_tests.rs"]
mod input_tests;
