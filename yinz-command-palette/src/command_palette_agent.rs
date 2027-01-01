//! Agent-only presentation; ordinary command rows and plugin palettes remain single-line.
use super::*;
use std::ops::Range;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use yinz_bus::command_palette::{HistoryEvent, HistoryHeader};
use yinz_tile_markdown::{self as md, MdBlock, MdLine, MdStyle};
use yinz_types::structured_render::ButtonCell;

#[path = "command_palette_reader.rs"]
mod reader;

#[path = "command_palette_timeline.rs"]
mod timeline;

#[path = "command_palette_prompt.rs"]
mod prompt;
use prompt::PromptLayout;

const OFFLINE: &str = "Offline · Retrying";
const OFFLINE_PREFIX: &str = "Offline · Retrying · ";

// Borderless views share a row with the pane tag or, at one row, an event.
// Shorten the warning before taking space away from either.
fn offline_prefix(room: usize) -> &'static str {
    [OFFLINE_PREFIX, "Offline ↻ ", "Offline ", "↻ ", "↻"]
        .into_iter()
        .find(|prefix| prefix.width() <= room)
        .unwrap_or("")
}

struct Document {
    blocks: Vec<MdBlock>,
    width: Option<usize>,
    lines: Vec<MdLine>,
    blocks_at: Vec<reader::BlockStart>,
}
impl Document {
    fn markdown(text: &str) -> Self {
        Self {
            blocks: md::parse(text),
            width: None,
            lines: vec![],
            blocks_at: vec![],
        }
    }
    fn literal(text: &str, code: bool) -> Self {
        Self {
            blocks: vec![MdBlock {
                chars: text
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                    .map(|ch| md::StyledChar {
                        ch,
                        style: MdStyle {
                            color: code.then_some(0),
                            ..Default::default()
                        },
                    })
                    .collect(),
                hard_wrap: code,
                ..Default::default()
            }],
            width: None,
            lines: vec![],
            blocks_at: vec![],
        }
    }
    fn lines(&mut self, width: usize) -> &[MdLine] {
        if self.width != Some(width) {
            self.lines.clear();
            self.blocks_at.clear();
            if width > 0 {
                reader::wrap_blocks(
                    &self.blocks,
                    width,
                    false,
                    &mut self.lines,
                    &mut self.blocks_at,
                );
            }
            self.width = Some(width);
        }
        &self.lines
    }
}
struct Event {
    data: HistoryEvent,
    document: agent_proto::agents::EntryPresentation,
}
struct Reader {
    header: String,
    source: String,
    find: Option<reader::Find>,
    loading: bool,
    document: Document,
    offset: usize,
    sections: Vec<agent_proto::envelope::Section>,
    section_blocks: Vec<Vec<MdBlock>>,
    fold: usize,
    width: Option<usize>,
    lines: Vec<MdLine>,
    blocks_at: Vec<reader::BlockStart>,
    starts: Vec<usize>,
    raw: bool,
    other_offset: usize,
}
impl Reader {
    fn new(
        header: String,
        source: String,
        document: Document,
        sections: Vec<agent_proto::envelope::Section>,
    ) -> Self {
        let section_blocks = sections
            .iter()
            .map(agent_proto::envelope::section_blocks)
            .collect();
        Self {
            header,
            source,
            find: None,
            loading: false,
            document,
            offset: 0,
            sections,
            section_blocks,
            fold: 0,
            width: None,
            lines: vec![],
            blocks_at: vec![],
            starts: vec![],
            raw: false,
            other_offset: 0,
        }
    }
    fn toggle_fold(&mut self, index: usize) {
        self.sections[index].open = !self.sections[index].open;
        self.section_blocks[index] = agent_proto::envelope::section_blocks(&self.sections[index]);
        self.width = None;
    }
}

struct BrowsePosition {
    revision: Option<u64>,
    anchor: Option<(u64, usize)>,
    offset: usize,
    following: bool,
    reveal: bool,
}

/// `Ctrl r` on the prompt field: asks the screen to open the past-prompt picker.
pub const PROMPT_LIBRARY_ACTION: &str = "history-prompt-library";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Search,
    Messages,
    Prompt,
    Action(usize),
}

pub(super) struct AgentView {
    pub(super) header: HistoryHeader,
    pub(super) live_id: Option<String>,
    pub(super) hook_flash: bool,
    events: Vec<Event>,
    actions: Vec<Entry>,
    status: String,
    selected: usize,
    focus: Focus,
    action_covered: bool,
    search_expanded: bool,
    prompt: TextInput,
    prompt_width: usize,
    prompt_column: Option<usize>,
    prompt_available: bool,
    pub following: bool,
    pub target_lost: bool,
    pub newest: bool,
    anchor: Option<(u64, usize)>,
    reveal: bool,
    reader: Option<Reader>,
    spans: Vec<Range<usize>>,
    offset: usize,
    total: usize,
    page: usize,
    searching: bool,
    saved_position: Option<BrowsePosition>,
}

struct Plan {
    height: usize,
    width: usize,
    padding: usize,
    reader: bool,
    footer: usize,
    search_rows: usize,
    prompt_rows: usize,
    prompt: Option<PromptLayout>,
    separator: usize,
    buttons: Vec<ButtonRow>,
    message_rows: usize,
    action_rows: usize,
    bottom_rows: usize,
}

pub(super) struct AgentLayout {
    pub(super) lines: Vec<MdLine>,
    hits: Vec<Option<Hit>>,
    selected: Vec<bool>,
    widgets: Vec<Widget>,
    arrow_fonts: bool,
    pub(super) cursor: Option<(usize, usize)>,
    pub(super) padding: usize,
    title: String,
    bottom_label: &'static str,
    pub(super) quota: Option<super::QuotaPlacement>,
    pub(super) graphical_header: Option<Vec<MdLine>>,
}
struct Widget {
    rect: CellRect,
    hit: Hit,
    focused: bool,
}

impl AgentLayout {
    pub(super) fn mouse_control(&self, column: usize, row: usize) -> bool {
        if self
            .widgets
            .iter()
            .any(|widget| widget.rect.contains(column, row))
        {
            return true;
        }
        // Body rows retain their fold-on-click behavior, but only the visible toggle
        // captures drags. The reader text around it remains selectable.
        column == 0
            && matches!(self.hits.get(row), Some(Some(Hit::Fold(_))))
            && self
                .lines
                .get(row)
                .is_some_and(|line| line.text.starts_with(['▸', '▾']))
    }

    /// Cover the last rows with an error or a result. What is under it cannot be used.
    fn show_message(&mut self, message: &[MdLine]) {
        if message.is_empty() {
            return;
        }
        let first = self.lines.len().saturating_sub(message.len());
        self.lines.truncate(first);
        self.lines.extend_from_slice(message);
        self.hits.truncate(first);
        self.selected.truncate(first);
        self.widgets.retain(|widget| widget.rect.y < first);
        self.cursor = self.cursor.filter(|(_, row)| *row < first);
        let header = self.graphical_header.as_ref().map_or(0, Vec::len);
        if first < header {
            self.graphical_header = None;
            self.quota = None;
        }
    }
}
#[derive(Clone, Copy)]
enum Hit {
    Search,
    Find,
    Prompt(usize),
    Event(usize),
    Action(usize),
    Fold(usize),
}

impl AgentView {
    pub(super) fn shows_header(&self) -> bool {
        self.reader.is_none()
    }

    pub fn new(header: HistoryHeader) -> Self {
        Self {
            header,
            live_id: None,
            hook_flash: false,
            events: vec![],
            actions: vec![],
            status: String::new(),
            selected: 0,
            focus: Focus::Search,
            action_covered: false,
            search_expanded: false,
            prompt: TextInput::default(),
            prompt_width: 0,
            prompt_column: None,
            prompt_available: false,
            following: true,
            target_lost: false,
            newest: true,
            anchor: None,
            reveal: true,
            reader: None,
            spans: vec![],
            offset: 0,
            total: 0,
            page: 1,
            searching: false,
            saved_position: None,
        }
    }
    pub fn search_mode(&mut self, searching: bool) {
        if searching && !self.searching && self.saved_position.is_none() {
            self.saved_position = Some(BrowsePosition {
                revision: self.events.get(self.selected).map(|e| e.data.revision),
                anchor: self.anchor,
                offset: self.offset,
                following: self.following,
                reveal: self.reveal,
            });
        }
        self.searching = searching;
    }
    pub fn search_pending(&mut self, searching: bool) {
        self.search_mode(searching);
        self.events.clear();
        self.spans.clear();
        self.selected = 0;
        self.anchor = None;
        self.offset = 0;
        self.newest = false;
        self.following = false;
        self.actions
            .retain(|a| matches!(a.id.as_str(), "history-focus" | "history-details"));
        if matches!(self.focus, Focus::Action(_)) {
            self.focus = Focus::Messages;
        }
        self.status = if searching {
            "Searching history…"
        } else {
            "Loading history…"
        }
        .into();
    }
    pub fn history_failed(&mut self) {
        if let Some(reader) = self.reader.as_mut().filter(|reader| reader.loading) {
            reader.header = "Event unavailable".into();
            reader.loading = false;
        } else if self.events.is_empty() {
            self.status = "History unavailable".into();
        }
    }
    pub fn update(
        &mut self,
        header: HistoryHeader,
        events: Vec<HistoryEvent>,
        actions: Vec<Entry>,
        status: String,
    ) {
        let revision = self.events.get(self.selected).map(|e| e.data.revision);
        let mut old: std::collections::BTreeMap<_, _> = std::mem::take(&mut self.events)
            .into_iter()
            .map(|event| (event.data.revision, event))
            .collect();
        self.events = events
            .into_iter()
            .map(|data| {
                if let Some(event) = old.remove(&data.revision).filter(|e| e.data == data) {
                    event
                } else {
                    let document = agent_proto::agents::EntryPresentation::new(
                        &data.kind,
                        &data.markdown,
                        data.truncated,
                    );
                    Event { data, document }
                }
            })
            .collect();
        self.selected = if self.following {
            self.events.len().saturating_sub(1)
        } else {
            revision
                .and_then(|r| self.events.iter().position(|e| e.data.revision == r))
                .unwrap_or_else(|| {
                    self.reveal = true;
                    0
                })
        };
        if !self.searching
            && let Some(saved) = self.saved_position.take()
        {
            self.following = saved.following;
            self.anchor = saved.anchor;
            self.offset = saved.offset;
            // The query may have arrived before a newly opened hit was drawn.
            self.reveal = saved.reveal;
            self.selected = if self.following {
                self.events.len().saturating_sub(1)
            } else {
                saved
                    .revision
                    .and_then(|revision| {
                        self.events.iter().position(|e| e.data.revision == revision)
                    })
                    .unwrap_or_else(|| {
                        self.anchor = None;
                        self.reveal = true;
                        0
                    })
            };
        }
        self.following &= self.newest;
        self.header = header;
        self.prompt_available = actions.iter().any(|a| a.id == "history-prompt");
        let actions: Vec<_> = actions
            .into_iter()
            .filter(|a| a.id != "history-prompt")
            .collect();
        if let Focus::Action(index) = self.focus {
            // A refresh can remove the focused button. Don't let the next
            // Enter invoke a different action in its place.
            self.focus = self
                .actions
                .get(index)
                .and_then(|old| actions.iter().position(|new| new.id == old.id))
                .map(Focus::Action)
                .unwrap_or(Focus::Search);
        } else if self.focus == Focus::Prompt && !self.prompt_available {
            self.focus = Focus::Search;
        }
        self.actions = actions;
        self.status = status;
    }
    pub fn read_only_reader(&self) -> bool {
        self.reader.as_ref().is_some_and(|r| r.find.is_none())
    }
    pub fn first_revision(&self) -> Option<u64> {
        self.events.first().map(|e| e.data.revision)
    }
    pub fn select_revision(&mut self, revision: u64) {
        self.following = false;
        if let Some(i) = self.events.iter().position(|e| e.data.revision == revision) {
            self.selected = i;
            self.reveal = true;
        }
    }
    pub fn page_request(&mut self, following: bool) {
        if following || self.searching {
            self.reset_page(following);
        } else {
            self.following = false;
            self.reveal = false;
            self.remember_anchor();
        }
        self.focus = Focus::Messages;
        self.search_expanded = false;
    }
    pub fn retarget_run(&mut self) {
        self.reset_page(true);
    }
    fn reset_page(&mut self, following: bool) {
        self.saved_position = None;
        self.following = following;
        self.anchor = None;
        self.reveal = true;
    }
    pub fn loading_reader(&mut self) {
        let mut reader = Reader::new(
            "Loading…".into(),
            String::new(),
            Document::literal("", false),
            vec![],
        );
        reader.loading = true;
        self.reader = Some(reader);
    }
    pub fn reader(&mut self, header: String, mut markdown: String, tool: String) {
        let sections = if header == "prompt" {
            agent_proto::envelope::sections(&markdown)
        } else {
            vec![]
        };
        let mut document = if !sections.is_empty()
            || matches!(header.as_str(), "tool_call" | "tool_result" | "Details")
        {
            Document::literal(&markdown, false)
        } else {
            Document::markdown(&markdown)
        };
        if !tool.is_empty() {
            document
                .blocks
                .extend(Document::literal(&tool, true).blocks);
            markdown.push_str("\n\n");
            markdown.push_str(&tool);
        }
        markdown.retain(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'));
        if markdown.contains('\t') {
            markdown = markdown.replace('\t', " ");
        }
        let mut reader = Reader::new(header, markdown, document, sections);
        if let Some(pending) = self.reader.take().filter(|r| r.loading)
            && let Some(find) = pending.find
        {
            reader.find = Some(find.on_source(&reader.source));
        }
        self.reader = Some(reader);
    }
    pub fn back(&mut self, input: &mut TextInput) -> bool {
        if let Some(reader) = &mut self.reader
            && let Some(find) = reader.find.take()
        {
            reader.offset = find.original_offset;
            return true;
        }
        // Only event readers have their own palette history entry.
        if self
            .reader
            .as_ref()
            .is_some_and(|r| matches!(r.header.as_str(), "Details" | "Agent keys"))
        {
            self.reader = None;
            return true;
        }
        if self.reader.is_none() && self.search_expanded {
            input.clear();
            self.search_expanded = false;
            self.focus = Focus::Search;
            return true;
        }
        false
    }
    pub fn prompt_sent(&mut self) {
        self.prompt.clear();
        self.prompt_column = None;
    }

    pub fn prompt_text(&self) -> Option<&str> {
        self.prompt_available.then(|| self.prompt.get_text())
    }

    /// Recall and paste both preserve line breaks and drop rejected controls.
    pub fn set_prompt(&mut self, text: &str) {
        self.prompt_column = None;
        self.prompt.clear();
        self.prompt.insert_text(text);
    }

    pub fn insert_text(&mut self, input: &mut TextInput, text: &str) {
        if let Some(reader) = &mut self.reader {
            if let Some(find) = &mut reader.find {
                find.insert_text(text);
            }
            return;
        }
        match self.focus {
            Focus::Search if self.search_expanded => input.insert_text(&one_line(text)),
            Focus::Prompt if self.prompt_available => {
                self.prompt_column = None;
                self.prompt.insert_text(text);
            },
            _ => {},
        }
    }

    fn tab(&mut self, reverse: bool) {
        let mut targets = vec![Focus::Search, Focus::Messages];
        if self.prompt_available {
            targets.push(Focus::Prompt);
        }
        targets.extend((0..self.actions.len()).map(Focus::Action));
        let current = targets.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if reverse {
            current + targets.len() - 1
        } else {
            current + 1
        };
        self.focus = targets[next % targets.len()];
    }

    fn activate_action(&mut self, index: usize) -> Outcome {
        if let Some(action) = self.actions.get(index) {
            if action.id == "history-details" {
                let mut lines = session_lines(&self.header, 0, false);
                lines.push(self.header.details_text());
                self.reader("Details".into(), lines.join("\n"), String::new());
            } else {
                return Outcome::Activate(action.id.clone());
            }
        }
        Outcome::None
    }
    fn remember_anchor(&mut self) {
        self.anchor = self
            .spans
            .iter()
            .position(|s| s.contains(&self.offset))
            .and_then(|i| {
                self.events
                    .get(i)
                    .map(|e| (e.data.revision, self.offset - self.spans[i].start))
            });
    }
    fn keep_selection_visible(&mut self) {
        // A partially visible event remains selectable.
        let first = self.spans.partition_point(|s| s.end <= self.offset);
        let past = self
            .spans
            .partition_point(|s| s.start < self.offset + self.page)
            .min(self.events.len());
        if first < past {
            self.selected = self.selected.clamp(first, past - 1);
        }
    }
    pub fn scroll(&mut self, down: bool, amount: usize) {
        let end = self.total.saturating_sub(self.page);
        if let Some(reader) = &mut self.reader {
            reader.offset = moved(reader.offset, down, amount, end);
        } else {
            self.offset = if down {
                self.offset.saturating_add(amount).min(end)
            } else {
                self.offset.saturating_sub(amount)
            };
            self.following = self.newest && down && self.offset == end;
            if self.following {
                self.selected = self.events.len().saturating_sub(1);
            } else {
                self.keep_selection_visible();
            }
            self.reveal = false;
            self.remember_anchor();
        }
    }
    pub fn key(&mut self, key: &KeyWithModifier, view: u64, input: &mut TextInput) -> Outcome {
        let bare = key.bare_key;
        if let Some(reader) = &mut self.reader {
            reader.key(key, self.page, self.total);
            return Outcome::None;
        }
        if bare == BareKey::Tab {
            self.tab(key.has_modifiers(&[KeyModifier::Shift]));
            return Outcome::None;
        }
        if let Some(outcome) = self.shortcut(key) {
            return outcome;
        }
        match self.focus {
            Focus::Search => {
                if self.search_expanded && bare == BareKey::Enter && key.has_no_modifiers() {
                    self.focus = Focus::Messages;
                } else if self.search_expanded {
                    input.handle_key(key.clone());
                } else if key.has_no_modifiers()
                    && matches!(bare, BareKey::Enter | BareKey::Char(' '))
                {
                    self.search_expanded = true;
                }
            },
            Focus::Prompt => {
                if !self.prompt_available {
                    return Outcome::None;
                }
                if matches!(bare, BareKey::Up | BareKey::Down) && key.has_no_modifiers() {
                    let draft = PromptLayout::new(&self.prompt, self.prompt_width);
                    draft.move_vertical(
                        &mut self.prompt,
                        bare == BareKey::Down,
                        &mut self.prompt_column,
                    );
                    return Outcome::None;
                }
                self.prompt_column = None;
                if bare == BareKey::Enter {
                    if key.has_only_modifiers(&[KeyModifier::Shift])
                        || key.has_only_modifiers(&[KeyModifier::Alt])
                    {
                        self.prompt.insert_text("\n");
                    } else if key.has_no_modifiers() && !self.prompt.get_text().trim().is_empty() {
                        return Outcome::Submit {
                            id: "history-prompt".into(),
                            values: vec![self.prompt.get_text().into()],
                        };
                    }
                } else if bare == BareKey::Char('r') && key.has_only_modifiers(&[KeyModifier::Ctrl])
                {
                    return Outcome::Activate(PROMPT_LIBRARY_ACTION.into());
                } else {
                    self.prompt.handle_key(key.clone());
                }
            },
            Focus::Action(index) => match bare {
                BareKey::Enter | BareKey::Char(' ')
                    if key.has_no_modifiers() && !self.action_covered =>
                {
                    return self.activate_action(index)
                },
                BareKey::Left | BareKey::Up => self.focus = Focus::Action(index.saturating_sub(1)),
                BareKey::Right | BareKey::Down => {
                    self.focus =
                        Focus::Action((index + 1).min(self.actions.len().saturating_sub(1)))
                },
                BareKey::Home => self.focus = Focus::Action(0),
                BareKey::End => self.focus = Focus::Action(self.actions.len().saturating_sub(1)),
                _ => {},
            },
            Focus::Messages => {
                let navigation = match bare {
                    BareKey::Char('k') if key.has_no_modifiers() => BareKey::Up,
                    BareKey::Char('j') if key.has_no_modifiers() => BareKey::Down,
                    BareKey::Char('p') if key.has_only_modifiers(&[KeyModifier::Ctrl]) => {
                        BareKey::Up
                    },
                    BareKey::Char('n') if key.has_only_modifiers(&[KeyModifier::Ctrl]) => {
                        BareKey::Down
                    },
                    _ => bare,
                };
                match navigation {
                    BareKey::Enter => {
                        if let Some(event) = self.events.get(self.selected) {
                            return Outcome::Activate(format!(
                                "history:{view}:event:{}",
                                event.data.revision
                            ));
                        }
                    },
                    BareKey::Up | BareKey::Down | BareKey::Home | BareKey::End => {
                        self.selected = match navigation {
                            BareKey::Up => self.selected.saturating_sub(1),
                            BareKey::Down => {
                                (self.selected + 1).min(self.events.len().saturating_sub(1))
                            },
                            BareKey::Home => 0,
                            _ => self.events.len().saturating_sub(1),
                        };
                        self.following = self.newest
                            && matches!(navigation, BareKey::Down | BareKey::End)
                            && self.selected + 1 == self.events.len();
                        self.reveal = true;
                    },
                    BareKey::PageUp => self.scroll(false, self.page.max(1)),
                    BareKey::PageDown => self.scroll(true, self.page.max(1)),
                    _ => {},
                }
            },
        }
        Outcome::None
    }
    pub fn click(
        &mut self,
        layout: &AgentLayout,
        column: usize,
        row: usize,
        input: &mut TextInput,
    ) -> Outcome {
        let widget = layout.widgets.iter().find(|w| w.rect.contains(column, row));
        let hit = widget
            .map(|w| w.hit)
            .or_else(|| layout.hits.get(row).copied().flatten());
        match hit {
            Some(Hit::Find) => {
                if let Some(find) = self.reader.as_mut().and_then(|reader| reader.find.as_mut())
                    && let Some(widget) = widget
                {
                    find.place_cursor(widget.rect.cols, column.saturating_sub(widget.rect.x));
                }
            },
            Some(Hit::Search) => {
                self.focus = Focus::Search;
                self.search_expanded = true;
                if let Some(widget) = widget {
                    let width = widget.rect.cols;
                    let (prefix, cols) = input_window(search_label(width), width);
                    input.move_to_position(column_to_cursor(
                        &prefix,
                        input.get_text(),
                        input.get_cursor_position(),
                        cols,
                        column.saturating_sub(widget.rect.x),
                    ));
                }
            },
            Some(Hit::Prompt(index)) if self.prompt_available => {
                self.focus = Focus::Prompt;
                self.prompt_column = None;
                if let Some(widget) = widget {
                    let draft = PromptLayout::new(&self.prompt, widget.rect.cols);
                    draft.place_cursor(
                        &mut self.prompt,
                        index,
                        column.saturating_sub(widget.rect.x),
                    );
                }
            },
            Some(Hit::Event(i)) => {
                self.following = false;
                self.selected = i;
                self.focus = Focus::Messages;
            },
            Some(Hit::Action(i)) => {
                self.focus = Focus::Action(i);
                return self.activate_action(i);
            },
            Some(Hit::Fold(i)) => {
                if let Some(reader) = &mut self.reader
                    && !reader.raw
                    && reader.find.is_none()
                    && let Some(section) = reader.sections.get(i)
                {
                    reader.fold = i;
                    if section.foldable() {
                        reader.toggle_fold(i);
                    }
                }
            },
            _ => {},
        }
        Outcome::None
    }
    /// Row budget shared by `layout` and the pure flash check, so both agree on the header.
    fn plan(&self, rect: CellRect, border: usize, arrow_fonts: bool) -> Plan {
        let height = rect.rows.saturating_sub(border * 2);
        let inner = rect.cols.saturating_sub(border * 2);
        let padding = padding(inner);
        let width = inner.saturating_sub(padding * 2);
        let reader = self.reader.is_some();
        let footer = usize::from(has_footer(height));
        let editing_search = self.focus == Focus::Search && self.search_expanded;
        let search_rows = usize::from(!reader && (height >= 4 || (height > 0 && editing_search)));
        // Never type into a hidden composer, even when the window shrinks.
        let show_prompt = !reader && (height >= 5 || (height > 0 && self.focus == Focus::Prompt));
        let prompt =
            (show_prompt && self.prompt_available).then(|| PromptLayout::new(&self.prompt, width));
        // Expand only while composing. Keep room for the timeline and controls.
        let prompt_rows = match &prompt {
            Some(draft) if self.focus == Focus::Prompt => draft.len().min((height / 5).clamp(1, 4)),
            _ => usize::from(show_prompt),
        };
        let separator = usize::from(height >= 10);
        let buttons = if reader {
            vec![]
        } else {
            button_rows(&self.actions, width, arrow_fonts)
        };
        // Even constrained windows keep a message visible; larger windows reserve three.
        let message_rows = if height >= 10 { 3 } else { 1 };
        // At action focus, give the selected button the last row before
        // reserving a header or (at one row high) a message.
        let minimum = usize::from(matches!(self.focus, Focus::Action(_)) && height > 0);
        let action_rows = buttons.len().min(
            height
                .saturating_sub(footer + search_rows + prompt_rows + separator + message_rows + 1)
                .max(minimum),
        );
        Plan {
            height,
            width,
            padding,
            reader,
            footer,
            search_rows,
            prompt_rows,
            prompt,
            separator,
            buttons,
            message_rows,
            action_rows,
            bottom_rows: footer + prompt_rows + action_rows,
        }
    }

    fn header_layout(&self, plan: &Plan, border: usize) -> HeaderLayout {
        let available = plan
            .height
            .saturating_sub(plan.bottom_rows + plan.search_rows + plan.separator);
        let full = plan.width >= 44 && available.saturating_sub(1) >= 10;
        let budget = if full {
            available.saturating_sub(3)
        } else {
            available
                .saturating_sub(plan.message_rows)
                .min(plan.height / 2)
        };
        agent_header(
            &self.header,
            plan.width,
            budget,
            full,
            self.hook_flash,
            if !self.target_lost || plan.separator > 0 {
                HeaderWarning::None
            } else if border == 0 {
                HeaderWarning::Inline
            } else {
                HeaderWarning::CanUseBorder
            },
        )
    }

    /// Whether the header row `layout` would draw first starts with the hook flash marker.
    /// Very short windows can reserve all available space for the timeline or editor.
    pub(super) fn header_flashes(&self, rect: CellRect, border: usize, arrow_fonts: bool) -> bool {
        let plan = self.plan(rect, border, arrow_fonts);
        if plan.height == 0 || plan.width == 0 || plan.reader {
            return false;
        }
        self.header_layout(&plan, border)
            .lines
            .first()
            .is_some_and(|line| line.text.starts_with('●'))
    }

    pub fn layout(
        &mut self,
        rect: CellRect,
        border: usize,
        input: &TextInput,
        message: &[MdLine],
        busy: bool,
        arrow_fonts: bool,
    ) -> AgentLayout {
        let plan = self.plan(rect, border, arrow_fonts);
        let mut layout = AgentLayout {
            lines: vec![],
            hits: vec![],
            selected: vec![],
            widgets: vec![],
            arrow_fonts,
            cursor: None,
            padding: plan.padding,
            quota: None,
            graphical_header: None,
            bottom_label: "",
            title: if self.reader.is_some() {
                " Agent info · Reader ".into()
            } else if let Some(worker) = &self.header.worker {
                format!(
                    " Worker {} · Read only ",
                    worker.replace(char::is_control, " ")
                )
            } else {
                " Agent info ".into()
            },
        };
        self.action_covered = matches!(self.focus, Focus::Action(_)) && !plan.reader;
        if plan.height == 0 || plan.width == 0 {
            return layout;
        }
        let add = |layout: &mut AgentLayout, line: MdLine, hit: Option<Hit>, selected: bool| {
            layout.lines.push(line);
            layout.hits.push(hit);
            layout.selected.push(selected);
        };
        let header = (!plan.reader).then(|| self.header_layout(&plan, border));
        let Plan {
            height,
            width,
            padding,
            reader,
            footer,
            search_rows,
            prompt_rows,
            prompt,
            separator,
            buttons,
            action_rows,
            bottom_rows,
            ..
        } = plan;

        let mut warn_on_timeline = false;
        if let Some(find) = self.reader.as_ref().and_then(|r| r.find.as_ref()) {
            let (line, cursor) = find.field(width);
            layout.cursor = cursor.map(|x| (x, 0));
            layout.widgets.push(Widget {
                rect: CellRect {
                    x: 0,
                    y: 0,
                    cols: width,
                    rows: 1,
                },
                hit: Hit::Find,
                focused: true,
            });
            add(&mut layout, line, None, false);
        } else if reader && height >= 3 {
            add(
                &mut layout,
                MdLine::plain(
                    self.reader
                        .as_ref()
                        .map(|r| r.header.clone())
                        .unwrap_or_default(),
                ),
                None,
                false,
            );
        } else if let Some(header) = header {
            if header.deferred_warning {
                if border == 0 {
                    warn_on_timeline = true;
                } else {
                    let title = format!(" {OFFLINE} ·{}", layout.title);
                    let room = rect.cols.saturating_sub(2 * border);
                    // Preserve the title, including the worker's name and read-only state.
                    if terminal_width(&title) <= room {
                        layout.title = title;
                    } else if OFFLINE.width() <= room {
                        layout.bottom_label = OFFLINE;
                    } else {
                        layout.bottom_label = "Offline";
                    }
                }
            }
            for line in header.lines {
                add(&mut layout, line, None, false);
            }
            layout.graphical_header = header.graphical;
            if let Some(display) = header.quota {
                layout.quota = Some(super::QuotaPlacement {
                    rect: CellRect {
                        x: rect.x + border + padding + width - 18,
                        y: rect.y + border + 1,
                        cols: 18,
                        rows: 2,
                    },
                    display,
                });
            }
        }

        if search_rows > 0 {
            let focused = self.focus == Focus::Search;
            let row = layout.lines.len();
            let (line, cursor) = if self.search_expanded {
                input_line(search_label(width), input, "Search this run…", width)
            } else {
                (MdLine::plain("[ Search ]"), None)
            };
            let cols = if self.search_expanded {
                width
            } else {
                10.min(width)
            };
            layout.widgets.push(Widget {
                rect: CellRect {
                    x: 0,
                    y: row,
                    cols,
                    rows: 1,
                },
                hit: Hit::Search,
                focused,
            });
            if focused {
                layout.cursor = cursor.map(|column| (column, row));
            }
            add(&mut layout, line, None, false);
        }
        if separator > 0 {
            add(&mut layout, dim("─".repeat(width)), None, false);
        }
        let page = height.saturating_sub(layout.lines.len() + bottom_rows);
        self.page = page;
        let mut lines = vec![];
        self.spans.clear();
        if let Some(reader) = &mut self.reader {
            self.total = reader.draw(width, page, &mut layout);
            self.offset = reader.offset;
        } else {
            let now = agent_proto::agents::now_ms();
            for (i, event) in self.events.iter_mut().enumerate() {
                let start = lines.len();
                let hit = Some(Hit::Event(i));
                let preview = if event.data.kind == "tools" {
                    let count = event.data.tool_calls;
                    vec![clipped(
                        &dim(if count == 0 {
                            "tool activity".into()
                        } else {
                            format!("tools x{count}")
                        }),
                        width.saturating_sub(1),
                    )]
                } else {
                    event.document.lines(
                        &event.data.kind,
                        width.saturating_sub(1),
                        &agent_proto::agents::age_gutter(now, event.data.created_at_ms),
                    )
                };
                lines.extend(preview.into_iter().map(|line| (line, hit)));
                self.spans.push(start..lines.len());
            }
            self.total = lines.len();
            if self.following {
                self.offset = self.total.saturating_sub(page);
            } else if let Some((revision, line)) = self.anchor
                && let Some(i) = self.events.iter().position(|e| e.data.revision == revision)
            {
                self.offset = self.spans[i].start + line.min(self.spans[i].len().saturating_sub(1));
            }
            if self.reveal
                && !self.following
                && let Some(span) = self.spans.get(self.selected)
            {
                if span.start < self.offset || span.start >= self.offset + page {
                    self.offset = span.start;
                } else if span.end > self.offset + page {
                    self.offset = span.end.saturating_sub(page).min(span.start);
                }
            }
            // A preceding page must keep the anchored line in place even when
            // the old timeline was shorter than the viewport. Blank trailing
            // rows are preferable to moving the reader's selected text.
            let end = if !self.following && self.anchor.is_some() {
                self.total.saturating_sub(1)
            } else {
                self.total.saturating_sub(page)
            };
            self.offset = self.offset.min(end);
            self.keep_selection_visible();
            if separator > 0
                && let Some(rule) = layout.lines.last_mut()
            {
                *rule = self.timeline_rule(width);
            }
            self.reveal = false;
            self.remember_anchor();
            if lines.is_empty() {
                lines.push((
                    dim(
                        if self.searching && self.status == "Matching retained events" {
                            "No matching events · Esc clears search"
                        } else if self.status.is_empty() {
                            "No retained events"
                        } else {
                            &self.status
                        },
                    ),
                    None,
                ));
            }
        }
        for (mut line, hit) in lines.into_iter().skip(self.offset).take(page) {
            let selected = matches!(hit, Some(Hit::Event(i)) if i == self.selected && self.focus == Focus::Messages);
            if warn_on_timeline {
                warn_on_timeline = false;
                let room = width.saturating_sub(usize::from(hit.is_some()));
                let prefix = if hit.is_some() {
                    offline_prefix(room.saturating_sub(terminal_width(&line.text)).max(1))
                } else {
                    OFFLINE_PREFIX
                };
                line = line.prepend(prefix, MdStyle::default());
                line = clipped(&line, room);
            }
            if hit.is_some() {
                line = line.prepend(if selected { "┃" } else { " " }, MdStyle::default());
            }
            layout.lines.push(line);
            layout.hits.push(hit);
            layout.selected.push(selected);
        }
        while layout.lines.len() < height.saturating_sub(bottom_rows) {
            add(&mut layout, MdLine::blank(), None, false);
        }
        if let Some(draft) = prompt {
            if self.prompt_width != width {
                self.prompt_column = None;
                self.prompt_width = width;
            }
            let focused = self.focus == Focus::Prompt;
            let visible = draft.visible(prompt_rows);
            for index in visible.clone() {
                let row = layout.lines.len();
                layout.widgets.push(Widget {
                    rect: CellRect {
                        x: 0,
                        y: row,
                        cols: width,
                        rows: 1,
                    },
                    hit: Hit::Prompt(index),
                    focused,
                });
                if focused && let Some(column) = draft.cursor(index) {
                    layout.cursor = Some((column, row));
                }
                add(&mut layout, draft.line(index, &visible), None, false);
            }
        } else if prompt_rows > 0 {
            add(
                &mut layout,
                dim(if self.header.worker.is_some() {
                    "Read only · Return to the parent agent to send"
                } else {
                    "Prompt unavailable"
                }),
                None,
                false,
            );
        }
        let focused_row = if let Focus::Action(index) = self.focus {
            buttons
                .iter()
                .position(|(_, spans)| spans.iter().any(|(_, _, i)| *i == index))
                .unwrap_or(0)
        } else {
            0
        };
        let first = (focused_row + 1).saturating_sub(action_rows);
        for (line, spans) in buttons.into_iter().skip(first).take(action_rows) {
            let row = layout.lines.len();
            for (x, cols, index) in spans {
                layout.widgets.push(Widget {
                    rect: CellRect {
                        x,
                        y: row,
                        cols,
                        rows: 1,
                    },
                    hit: Hit::Action(index),
                    focused: self.focus == Focus::Action(index),
                });
            }
            add(&mut layout, line, None, false);
        }
        if footer > 0 {
            layout.lines.push(if busy {
                dim("Esc stops waiting")
            } else if let Some(reader) = &self.reader {
                reader.footer(width, page, self.total)
            } else {
                self.timeline_footer(width)
            });
            layout.hits.push(None);
            layout.selected.push(false);
        }
        layout.show_message(message);
        // The first key dismisses a notice covering the focused action.
        self.action_covered &= !layout.widgets.iter().any(|widget| widget.focused);
        layout
    }
}

/// Read errors can stay on screen only when the agent reserves a footer row.
pub(super) fn has_footer(inner_rows: usize) -> bool {
    inner_rows >= 5
}

/// The blank columns beside the contents of an agent page with `inner` cells inside its border.
pub(super) fn padding(inner: usize) -> usize {
    usize::from(inner >= 6)
}

fn search_label(width: usize) -> Option<&'static str> {
    (width >= 16).then_some("Search")
}

/// Both search fields drop the frame on narrow screens. Use the same
/// viewport when placing the cursor by mouse as when drawing it.
fn input_window(label: Option<&str>, width: usize) -> (String, usize) {
    match label {
        Some(label) => (format!("{label}: [ "), width.saturating_sub(2)),
        None => ("/".into(), width),
    }
}

fn input_line(
    label: Option<&str>,
    input: &TextInput,
    placeholder: &str,
    width: usize,
) -> (MdLine, Option<usize>) {
    let (prefix, cols) = input_window(label, width);
    // One char for one char, so the cursor's char index still holds.
    let visible = form::show_breaks(input.get_text());
    let (text, cursor) = viewport(&prefix, &visible, input.get_cursor_position(), cols);
    let mut line = MdLine::plain(text);
    if label.is_none() {
        return (line, Some(cursor));
    }
    if input.is_empty() {
        let room = width.saturating_sub(2 + line.text.width());
        append(&mut line, &dim(take_columns(placeholder, room)));
    }
    line.text = fit(&line.text, width.saturating_sub(2), ' ');
    line.styles
        .resize(line.text.chars().count(), MdStyle::default());
    let room = width.saturating_sub(line.text.width());
    append(&mut line, &MdLine::plain(take_columns(" ]", room)));
    (
        line,
        (width > 0).then_some(cursor.min(width.saturating_sub(1))),
    )
}

type ButtonRow = (MdLine, Vec<(usize, usize, usize)>);

fn button_rows(actions: &[Entry], width: usize, arrow_fonts: bool) -> Vec<ButtonRow> {
    let mut rows: Vec<ButtonRow> = vec![];
    for (index, action) in actions.iter().enumerate() {
        let chrome = if arrow_fonts { 4 } else { 2 };
        let label = plain_text(&action.label);
        let button = if width <= chrome {
            MdLine::plain(take_columns(&label, width))
        } else {
            let label = take_columns(&label, width - chrome);
            let arrow = if arrow_fonts { "" } else { "" };
            MdLine::plain(format!("{arrow} {label} {arrow}"))
        };
        let cols = button.text.width();
        if rows
            .last()
            .is_none_or(|(line, _)| line.text.width() + 2 + cols > width)
        {
            rows.push((MdLine::blank(), vec![]));
        }
        if let Some((line, spans)) = rows.last_mut() {
            if !spans.is_empty() {
                append(line, &MdLine::plain("  "));
            }
            spans.push((line.text.width(), cols, index));
            append(line, &button);
        }
    }
    rows
}

pub(super) fn clipped(line: &MdLine, width: usize) -> MdLine {
    let text = take_columns(&line.text, width);
    let styles = line
        .styles
        .iter()
        .copied()
        .take(text.chars().count())
        .collect();
    MdLine { text, styles }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderWarning {
    None,
    Inline,
    CanUseBorder,
}

impl HeaderWarning {
    // Return the identity and whether the warning still needs another row.
    fn identity(
        self,
        live: Option<&AgentPresentation>,
        status: &str,
        width: usize,
        budget: usize,
    ) -> (MdLine, bool) {
        if budget == 0 {
            return (MdLine::blank(), self != Self::None);
        }
        let bold = MdStyle {
            bold: true,
            ..Default::default()
        };
        let prefix = if self == Self::None {
            ""
        } else {
            OFFLINE_PREFIX
        };
        let remaining = width.saturating_sub(prefix.width());
        let Some(pane) = live else {
            let status = if status.is_empty() {
                "Agent · —"
            } else {
                status
            };
            return (MdLine::plain(status).prepend(prefix, bold), false);
        };
        if self != Self::None {
            let tag = pane.pane_tag(width);
            let tag_width = terminal_width(&tag.text);
            if tag_width > remaining || tag.text != pane.pane_tag(remaining).text {
                // Keep the original tag. With no border, replace the cached
                // agent status so the visible event keeps its entire row.
                if self == Self::Inline && tag_width < width {
                    let room = width - tag_width;
                    let short = offline_prefix(room);
                    return (tag.indent(room - short.width()).prepend(short, bold), false);
                }
                return (pane.lines(width, 1).remove(0), true);
            }
        }
        (
            pane.lines(remaining, 1).remove(0).prepend(prefix, bold),
            false,
        )
    }
}

struct HeaderLayout {
    lines: Vec<MdLine>,
    deferred_warning: bool,
    graphical: Option<Vec<MdLine>>,
    quota: Option<agent_proto::quota::Display>,
}

// Details uses one exact field per line. Pack the same fields into the header.
fn session_lines(header: &HistoryHeader, width: usize, compact: bool) -> Vec<String> {
    let Some(usage) = header.session_usage() else {
        return vec![];
    };
    let mut lines = Vec::<String>::new();
    let mut push = |field: String| {
        if let Some(last) = lines.last_mut()
            && last.len() + 2 + field.len() <= width
        {
            last.push_str("  ");
            last.push_str(&field);
        } else {
            lines.push(field);
        }
    };
    for (label, count) in [
        ("Tokens", Some(usage.total_tokens)),
        ("In", usage.input_tokens),
        ("Out", usage.output_tokens),
    ] {
        if let Some(mut count) = count {
            let mut suffix = "";
            if compact || (width > 0 && label.len() + 2 + count.to_string().len() > width) {
                for unit in ["K", "M", "B", "T", "P", "E"] {
                    if count < 1000 {
                        break;
                    }
                    count /= 1000;
                    suffix = unit;
                }
            }
            push(format!("{label}: {count}{suffix}"));
        }
    }
    if let Some(cost) = &usage.cost {
        let whole = cost.micros / 1_000_000;
        let amount = format!("{whole}.{:06}", cost.micros % 1_000_000);
        let amount = amount.trim_end_matches('0').trim_end_matches('.');
        let estimate = if cost.estimated { "~" } else { "" };
        let short = format!("{estimate}{} {amount}", cost.currency);
        if !compact && (width == 0 || "Cost: ".len() + short.len() <= width) {
            push(format!("Cost: {short}"));
        } else if short.len() > width && whole == 0 && cost.micros > 0 {
            push(format!("{estimate}{} <1", cost.currency));
        } else {
            push(short);
        }
    }
    lines
}

/// Both render modes share one grid, so changing graphics support cannot move hit targets.
fn agent_header(
    header: &HistoryHeader,
    width: usize,
    budget: usize,
    full: bool,
    hook_flash: bool,
    warning: HeaderWarning,
) -> HeaderLayout {
    let now = agent_proto::agents::now_ms().max(0) as u64;
    let quota = header
        .usage
        .as_ref()
        .map(|usage| agent_proto::quota::Display::new(usage, now));
    let unavailable = if header.session_usage().is_some() {
        "Quota unavailable"
    } else {
        "Usage unavailable"
    };
    let full = full && width >= 44 && budget >= 6;
    let left_width = if full { width - 21 } else { width };
    let settings = header.settings();
    let mut session = session_lines(header, left_width, false);
    if session.len() > budget.saturating_sub(1) {
        let compact = session_lines(header, left_width, true);
        if compact.len() < session.len() {
            session = compact;
        }
    }
    let usage_rows = usize::from(quota.is_some())
        + usize::from(quota.as_ref().is_some_and(|q| !q.reset.is_empty()));
    let show_settings = !settings.is_empty() && budget >= if full { 7 } else { 3 + usage_rows };
    let live = header
        .live
        .as_ref()
        .and_then(AgentPresentation::from_pane)
        .map(|mut live| {
            if show_settings {
                live.settings.clear();
            }
            live.hook_flash = hook_flash;
            live.peer_session.clone_from(&header.peer_session);
            live
        });
    let field = |label: &str, value: &str| {
        let value = value.trim().replace(char::is_control, " ");
        MdLine::plain(format!(
            "{label}: {}",
            if value.is_empty() { "—" } else { &value }
        ))
    };
    let (identity, deferred_warning) =
        warning.identity(live.as_ref(), &header.status, left_width, budget);
    let activity = live
        .as_ref()
        .map(|p| p.activity.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&header.task);
    let branch = if header.branch == "no branch" {
        ""
    } else {
        &header.branch
    };
    let project = [header.project.as_str(), branch]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let (id_label, id) = header
        .session_id
        .strip_prefix("run ")
        .map(|id| ("Run", id))
        .unwrap_or((
            "Session",
            header
                .session_id
                .strip_prefix("session ")
                .unwrap_or(&header.session_id),
        ));
    let mut details = vec![
        identity,
        field("Task", activity),
        field("Project", &project),
        field("Location", &header.location),
        field("Started", &header.started),
        field(id_label, id),
    ];
    details[1].styles = vec![
        MdStyle {
            bold: true,
            ..Default::default()
        };
        details[1].text.chars().count()
    ];
    if show_settings {
        let text = header.settings_text(" · ");
        details.insert(
            2,
            MdLine::plain(
                if text.width() <= left_width {
                    text
                } else {
                    settings.summary()
                }
                .replace(char::is_control, " "),
            ),
        );
    }
    let reserved = if full { 0 } else { usage_rows };
    let detail_budget = budget
        .saturating_sub(reserved)
        .max(1 + session.len())
        .min(budget);
    if !session.is_empty() {
        let at = if detail_budget >= 2 + session.len() {
            2
        } else {
            1
        };
        details.splice(at..at, session.into_iter().map(MdLine::plain));
    }
    details.truncate(detail_budget);
    if !full {
        if let Some(q) = quota {
            for text in [&q.compact, &q.reset].into_iter().filter(|s| !s.is_empty()) {
                if details.len() < budget {
                    let mut line = ellipsized(&MdLine::plain(text), width);
                    let gap = width.saturating_sub(line.text.width());
                    line = line.prepend(&" ".repeat(gap), MdStyle::default());
                    details.push(line);
                }
            }
        }
        return HeaderLayout {
            lines: details.iter().map(|line| ellipsized(line, width)).collect(),
            deferred_warning,
            graphical: None,
            quota: None,
        };
    }

    let mut right = vec![];
    let mut graphical_right = None;
    if let Some(q) = &quota {
        right.push(q.weekly_label.clone());
        right.push(
            q.value
                .map(|v| format!("{v}%"))
                .unwrap_or_else(|| "—".into()),
        );
        let mut tail = vec![if q.short.is_empty() {
            "5hr · —".into()
        } else {
            q.short.clone()
        }];
        // Leave room for reset even with many custom windows.
        tail.extend(q.other.iter().take(budget.saturating_sub(5)).cloned());
        tail.push(if q.reset.is_empty() {
            "Reset —".into()
        } else {
            q.reset.clone()
        });
        if q.value.is_some() {
            let mut graphical = right.clone();
            graphical[1].clear();
            graphical.push(String::new()); // The raster covers both of these cells' rows.
            graphical.extend(tail.clone());
            graphical_right = Some(graphical);
        }
        right.extend(tail);
        if q.value.is_none() && q.short.is_empty() && q.other.is_empty() {
            right[0] = unavailable.into();
            right[1] = q.compact.clone();
        }
    } else {
        right = vec![
            unavailable.into(),
            "—".into(),
            "5hr · —".into(),
            "Reset —".into(),
        ];
    }
    let height = graphical_right
        .as_ref()
        .map_or(right.len(), Vec::len)
        .max(details.len())
        .min(budget);
    // Extra windows can use extra detail rows for long tasks and locations.
    let mut extra = height - details.len();
    for index in [details.len() - 3, 1] {
        if extra == 0 {
            break;
        }
        let wrapped = wrap_inline(&details[index], left_width);
        let count = wrapped.len().min(extra + 1);
        if count > 1 {
            let mut lines = wrapped[..count].to_vec();
            if wrapped.len() > count {
                lines[count - 1] = ellipsized(
                    &MdLine::plain(format!("{}…", lines[count - 1].text)),
                    left_width,
                );
            }
            details.splice(index..=index, lines);
            extra -= count - 1;
        }
    }
    let compose = |right: &[String]| {
        (0..height)
            .map(|row| {
                let mut line = details
                    .get(row)
                    .map(|line| ellipsized(line, left_width))
                    .unwrap_or_else(|| MdLine::plain("—"));
                let gap = left_width.saturating_sub(line.text.width());
                append(&mut line, &MdLine::plain(format!("{} │ ", " ".repeat(gap))));
                let text = right.get(row).map(String::as_str).unwrap_or("");
                // Preserve percentages when custom window names exceed the usage column.
                let text = if let Some((label, value)) = text.rsplit_once(" · ") {
                    let suffix = format!(" · {value}");
                    format!(
                        "{}{suffix}",
                        take_columns(label, 18usize.saturating_sub(suffix.width()))
                    )
                } else {
                    ellipsized(&MdLine::plain(text), 18).text
                };
                append(
                    &mut line,
                    &MdLine::plain(format!(
                        "{}{}",
                        " ".repeat(18usize.saturating_sub(text.width())),
                        text
                    )),
                );
                line
            })
            .collect()
    };
    HeaderLayout {
        lines: compose(&right),
        deferred_warning,
        graphical: graphical_right.as_ref().map(|right| compose(right)),
        quota: quota.filter(|q| q.value.is_some()),
    }
}

fn ellipsized(line: &MdLine, width: usize) -> MdLine {
    if line.text.width() <= width {
        let mut line = line.clone();
        line.styles
            .resize(line.text.chars().count(), MdStyle::default());
        return line;
    }
    if width == 0 {
        return MdLine::blank();
    }
    let mut line = clipped(line, width - 1);
    append(&mut line, &MdLine::plain("…"));
    line
}

fn dim(text: impl Into<String>) -> MdLine {
    let text = text.into();
    let styles = vec![
        MdStyle {
            dim: true,
            ..Default::default()
        };
        text.chars().count()
    ];
    MdLine { text, styles }
}

pub(super) fn chunks(
    layout: &CommandPaletteLayout,
    agent: &AgentLayout,
    style: &Style,
) -> Vec<CharacterChunk> {
    let rect = layout.rect;
    if rect.is_empty() {
        return vec![];
    }
    let colors = style.colors.text_unselected;
    let border: RcCharacterStyles = RESET_STYLES
        .foreground(Some(colors.emphasis_0.into()))
        .into();
    (0..rect.rows)
        .map(|row| {
            let mut chars = vec![];
            if layout.border == 1 && (row == 0 || row + 1 == rect.rows) {
                let text = if row == 0 {
                    format!("╭{}╮", fit(&agent.title, rect.cols - 2, '─'))
                } else {
                    format!("╰{}╯", fit(agent.bottom_label, rect.cols - 2, '─'))
                };
                chars.extend(
                    text.chars()
                        .map(|c| TerminalCharacter::new_styled(c, border.clone())),
                );
            } else {
                if layout.border == 1 {
                    chars.push(TerminalCharacter::new_styled('│', border.clone()));
                }
                let index = row.saturating_sub(layout.border);
                let selected = agent.selected.get(index).copied().unwrap_or(false);
                let base = |selected| {
                    if selected {
                        RESET_STYLES
                            .foreground(Some(style.colors.text_selected.base.into()))
                            .background(Some(style.colors.text_selected.background.into()))
                    } else {
                        RESET_STYLES.foreground(Some(colors.base.into()))
                    }
                };
                let line = agent.lines.get(index);
                let width = rect.cols.saturating_sub(layout.border * 2);
                let content = format!(
                    "{}{}",
                    " ".repeat(agent.padding),
                    line.map(|l| l.text.as_str()).unwrap_or("")
                );
                let text = fit(
                    &content
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect::<String>(),
                    width.saturating_sub(agent.padding),
                    ' ',
                ) + &" ".repeat(agent.padding);
                let mut column: usize = 0;
                for (i, c) in text.chars().enumerate() {
                    let widget = column.checked_sub(agent.padding).and_then(|x| {
                        agent
                            .widgets
                            .iter()
                            .find(|widget| widget.rect.contains(x, index))
                    });
                    let selected = selected || widget.is_some_and(|widget| widget.focused);
                    if let Some(widget) =
                        widget.filter(|widget| matches!(widget.hit, Hit::Action(_)))
                    {
                        let declaration = if widget.focused {
                            style.colors.ribbon_selected
                        } else {
                            style.colors.ribbon_unselected
                        };
                        let x = column - agent.padding - widget.rect.x;
                        let arrows = agent.arrow_fonts && widget.rect.cols >= 4;
                        let (foreground, background) = if arrows && x == 0 {
                            (colors.background, declaration.background)
                        } else if arrows && x + 1 == widget.rect.cols {
                            (declaration.background, colors.background)
                        } else {
                            (declaration.base, declaration.background)
                        };
                        let mut styles = RESET_STYLES
                            .foreground(Some(foreground.into()))
                            .background(Some(background.into()))
                            .bold(Some(AnsiCode::On));
                        // The right arrow is beside the button's face.
                        styles.button =
                            (!arrows || x + 1 != widget.rect.cols).then_some(ButtonCell {
                                pressed: widget.focused,
                                ..Default::default()
                            });
                        chars.push(TerminalCharacter::new_styled(c, styles.into()));
                        column += c.width().unwrap_or(0);
                        continue;
                    }
                    let mut md = i
                        .checked_sub(agent.padding)
                        .and_then(|i| line.and_then(|l| l.styles.get(i)))
                        .copied()
                        .unwrap_or_default();
                    // Keep event text legible against the selection background.
                    if matches!(agent.hits.get(index), Some(Some(Hit::Event(_)))) {
                        md.dim = false;
                    }
                    chars.push(TerminalCharacter::new_styled(
                        c,
                        super::paint_markdown_with_selection(
                            base(selected).into(),
                            md,
                            style,
                            selected,
                        ),
                    ));
                    column += c.width().unwrap_or(0);
                }
                if layout.border == 1 {
                    chars.push(TerminalCharacter::new_styled('│', border.clone()));
                }
            }
            CharacterChunk::new(chars, rect.x, rect.y + row)
        })
        .collect()
}

#[cfg(test)]
#[path = "unit/command_palette_agent_tests.rs"]
mod tests;
