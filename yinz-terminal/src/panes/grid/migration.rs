//! Versioned semantic terminal state. This is independent of the bounded ANSI warp preview.
use super::*;
use crate::agent_theme::SourcePalette;
use crate::panes::terminal_character::LinkAnchor;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::num::NonZeroU32;
use yinz_host_protocol::program_status::ProgramStatusRecords;
use yinz_types::agent::theme::AgentThemeSnapshot;

const FORMAT: u32 = yinz_types::data::WARP_TERMINAL_STATE_VERSION;

#[derive(Serialize, Deserialize)]
struct Snapshot {
    format: u32,
    #[serde(default)]
    program_status: Vec<yinz_types::program_status::ProgramStatusRecord>,
    #[serde(default)]
    applicable_program_status: Vec<yinz_types::program_status::ProgramStatusRecord>,
    #[serde(default)]
    lock_renders: bool,
    #[serde(default)]
    completed_text: Option<Vec<Vec<ChunkState>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_cursor: Option<FrameCursor>,
    #[serde(default)]
    ui_component_bytes: Option<Vec<u8>>,
    #[serde(default)]
    nested_frame_bytes: Option<Vec<u8>>,
    #[serde(default)]
    xtgettcap_bytes: Option<Vec<u8>>,
    lines_above: Vec<RowState>,
    // Older servers ignore this and send none.
    #[serde(default)]
    scrollback_cells_per_line: usize,
    viewport: Vec<RowState>,
    lines_below: Vec<RowState>,
    alternate: Option<AlternateState>,
    palettes: Vec<Option<AgentThemeSnapshot>>,
    active_palette: usize,
    #[serde(default)]
    paused_themes: Vec<yinz_types::agent::theme::HandoffLaunch>,
    links: LinkHandler,
    changed_colors: Option<Vec<Option<AnsiCode>>>,
    horizontal_tabstops: BTreeSet<usize>,
    cursor: Cursor,
    cursor_is_hidden: bool,
    saved_cursor_position: Option<Cursor>,
    scroll_region: (usize, usize),
    active_charset: CharsetIndex,
    preceding_char: Option<TerminalCharacter>,
    title_stack: Vec<String>,
    cursor_key_mode: bool,
    bracketed_paste_mode: bool,
    // Preserve the field name used by earlier snapshots.
    #[serde(rename = "erasure_mode")]
    origin_mode: bool,
    sixel_scrolling: bool,
    insert_mode: bool,
    disable_linewrap: bool,
    new_line_mode: bool,
    width: usize,
    height: usize,
    selection: Selection,
    agent_launch: Option<yinz_types::agent::theme::AgentThemeLaunch>,
    detected_theme_interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    deferred_detection: Option<yinz_types::agent::theme::DetectedAgentTheme>,
    copied_text_selection: Option<Selection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_selection_text: Option<String>,
    text_selection_active: bool,
    title: Option<String>,
    is_scrolled: bool,
    ring_bell: bool,
    scrollback_buffer_lines: usize,
    mouse_mode: MouseMode,
    // Mode 1016 is on, in place of `mouse_mode`. Older servers ignore this or only record it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pixel_mouse_requested: bool,
    mouse_tracking: MouseTracking,
    focus_event_tracking: bool,
    color_palette_notification_enabled: bool,
    // Present while the mode is on. Older servers ignore this and send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_band_resize: Option<yinz_types::in_band_resize::InBandResizeSnapshot>,
    // Likewise, but also present once the program was told its visibility.
    #[serde(default, skip_serializing_if = "VisibilityReports::is_unused")]
    visibility_reports: VisibilityReports,
    search_results: SearchResult,
    notification_tracker: NotificationTracker,
    style: Style,
    debug: bool,
    arrow_fonts: bool,
    styled_underlines: bool,
    osc8_hyperlinks: bool,
    supports_kitty_keyboard_protocol: bool,
    explicitly_disable_kitty_keyboard_protocol: bool,
    #[serde(skip_deserializing)]
    hyperlink_tracker: RetiredHyperlinkTracker,
    pane_default_fg: Option<(u8, u8, u8)>,
    pane_default_bg: Option<(u8, u8, u8)>,
    application_fg: Option<(u8, u8, u8)>,
    application_bg: Option<(u8, u8, u8)>,
    osc133_markers_seen: bool,
    osc133_command_selection: bool,
    word_separators: String,
    osc7_payload: Option<String>,
}

/// State of the link detection that followed printed text. Links now come from the rows
/// themselves, but older servers of the same format still require the field.
#[derive(Default, Serialize)]
struct RetiredHyperlinkTracker {
    buffer: String,
    cursor_positions: [(); 0],
    start_position: Option<()>,
    last_cursor: Option<()>,
}

#[derive(Serialize, Deserialize)]
struct AlternateState {
    lines_above: Vec<RowState>,
    viewport: Vec<RowState>,
    cursor: Cursor,
    #[serde(default)]
    tabstops: Option<ScreenTabStops>,
    supports_kitty_keyboard_protocol: bool,
}

#[derive(Serialize, Deserialize)]
struct ScreenTabStops {
    normal_width: usize,
    normal_stops: BTreeSet<usize>,
    widest_alternate_width: usize,
}

type PlaceholderState = (usize, Option<u16>, Option<u16>, Option<u16>);

// Completed chunks can differ from the live viewport during synchronized output.
// Keep their pane-relative coordinates and resolve shared palettes and links just
// like the live rows, including palettes no longer present in those rows.
#[derive(Serialize, Deserialize)]
struct ChunkState {
    terminal_characters: Vec<TerminalCharacter>,
    x: usize,
    y: usize,
    changed_colors: Option<Vec<Option<AnsiCode>>>,
    pane_default_fg: Option<AnsiCode>,
    pane_default_bg: Option<AnsiCode>,
    theme_background: bool,
    agent_theme: Option<usize>,
    selection_and_colors: Vec<crate::output::HighlightSelection>,
}

impl ChunkState {
    fn capture(chunk: &CharacterChunk, palettes: &mut Vec<Rc<SourcePalette>>) -> Self {
        Self {
            terminal_characters: chunk.terminal_characters.clone(),
            x: chunk.x,
            y: chunk.y,
            changed_colors: chunk.changed_colors.map(|colors| colors.to_vec()),
            pane_default_fg: chunk.pane_default_fg,
            pane_default_bg: chunk.pane_default_bg,
            theme_background: chunk.theme_background,
            agent_theme: chunk
                .agent_theme
                .as_ref()
                .map(|palette| palette_id(palette, palettes)),
            selection_and_colors: chunk.selection_and_colors().to_vec(),
        }
    }

    fn restore(mut self, palettes: &[Rc<SourcePalette>], links: &[u32]) -> Result<CharacterChunk> {
        for character in &mut self.terminal_characters {
            remap_styles(&mut character.styles, links)?;
        }
        let mut chunk = CharacterChunk::new(self.terminal_characters, self.x, self.y);
        chunk.changed_colors = self
            .changed_colors
            .map(|colors| {
                colors
                    .try_into()
                    .map_err(|_| anyhow!("invalid completed frame palette length"))
            })
            .transpose()?;
        chunk.pane_default_fg = self.pane_default_fg;
        chunk.pane_default_bg = self.pane_default_bg;
        chunk.theme_background = self.theme_background;
        chunk.agent_theme = self
            .agent_theme
            .map(|index| {
                palettes
                    .get(index)
                    .cloned()
                    .context("unknown completed frame source palette")
            })
            .transpose()?;
        for highlight in self.selection_and_colors {
            chunk.add_selection_and_colors(highlight, 0, 0);
        }
        Ok(chunk)
    }
}

#[derive(Serialize, Deserialize)]
struct RowState {
    columns: Vec<CharacterRun>,
    canonical: bool,
    // Older servers ignore these and send rows without them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    begins_screen: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    continues_line: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continues_url: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    printed_width: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    goes_on: bool,
    bg_color: Option<AnsiCode>,
    markers: Vec<row::Osc133Marker>,
    placeholders: Vec<PlaceholderState>,
    palettes: Vec<(std::ops::Range<usize>, usize)>,
    write_palette: Option<usize>,
}
// Store text separately from a shared character template, preserving even widths
// that differ from Unicode's default and implicit versus explicit blanks.
#[derive(Serialize, Deserialize)]
struct CharacterRun {
    template: TerminalCharacter,
    text: String,
}
fn character_runs(columns: &VecDeque<TerminalCharacter>) -> Vec<CharacterRun> {
    let mut runs: Vec<CharacterRun> = Vec::new();
    for character in columns {
        let mut template = character.clone();
        template.character = '\0';
        if let Some(run) = runs.last_mut().filter(|run| run.template == template) {
            run.text.push(character.character);
        } else {
            runs.push(CharacterRun {
                template,
                text: character.character.to_string(),
            });
        }
    }
    runs
}
fn palette_id(palette: &Rc<SourcePalette>, palettes: &mut Vec<Rc<SourcePalette>>) -> usize {
    if let Some(index) = palettes
        .iter()
        .position(|existing| Rc::ptr_eq(existing, palette))
    {
        return index;
    }
    palettes.push(palette.clone());
    palettes.len() - 1
}
impl RowState {
    fn capture(row: &Row, palettes: &mut Vec<Rc<SourcePalette>>) -> Self {
        Self {
            columns: character_runs(&row.columns),
            canonical: row.is_canonical,
            begins_screen: row.begins_screen,
            continues_line: row.continues_line,
            continues_url: row.continues_url,
            printed_width: row.printed_width.map(NonZeroU32::get),
            goes_on: row.edge == row::RowEdge::GoesOn,
            bg_color: row.bg_color,
            markers: row.osc133_markers.clone(),
            placeholders: row
                .placeholder_marks
                .iter()
                .map(|mark| {
                    (
                        mark.column,
                        mark.row_in_image,
                        mark.column_in_image,
                        mark.id_most_significant_byte,
                    )
                })
                .collect(),
            palettes: row
                .palettes
                .migration_spans()
                .map(|(range, palette)| (range, palette_id(palette, palettes)))
                .collect(),
            write_palette: row
                .write_palette
                .as_ref()
                .map(|palette| palette_id(palette, palettes)),
        }
    }
    fn restore(mut self, palettes: &[Rc<SourcePalette>], links: &[u32]) -> Result<Row> {
        let mut columns = VecDeque::new();
        for run in &mut self.columns {
            remap_styles(&mut run.template.styles, links)?;
            columns.extend(run.text.chars().map(|character| {
                let mut cell = run.template.clone();
                cell.character = character;
                cell
            }));
        }
        let mut row = Row::new();
        row.columns = columns;
        row.is_canonical = self.canonical;
        row.begins_screen = self.begins_screen;
        row.continues_line = self.continues_line;
        row.continues_url = self.continues_url;
        row.printed_width = self.printed_width.and_then(NonZeroU32::new);
        if self.goes_on {
            row.edge = row::RowEdge::GoesOn;
        }
        row.bg_color = self.bg_color;
        for marker in self.markers {
            row.add_osc133_marker(marker.column, marker.kind);
        }
        row.placeholder_marks = self
            .placeholders
            .into_iter()
            .map(
                |(column, row_in_image, column_in_image, id_most_significant_byte)| {
                    super::super::kitty_graphics::PlaceholderMark {
                        column,
                        row_in_image,
                        column_in_image,
                        id_most_significant_byte,
                    }
                },
            )
            .collect();
        for (range, index) in self.palettes {
            row.palettes.set(
                range,
                Some(
                    palettes
                        .get(index)
                        .context("unknown terminal source palette")?,
                ),
            );
        }
        row.write_palette = self
            .write_palette
            .map(|index| {
                palettes
                    .get(index)
                    .cloned()
                    .context("unknown terminal write palette")
            })
            .transpose()?;
        Ok(row)
    }
}
fn remap_styles(styles: &mut RcCharacterStyles, links: &[u32]) -> Result<()> {
    if let Some(LinkAnchor::Start(index)) = styles.link_anchor {
        let destination = *links
            .get(index as usize)
            .context("unknown terminal hyperlink")?;
        styles.update(|styles| styles.link_anchor = Some(LinkAnchor::Start(destination)));
    }
    Ok(())
}
fn rows(source: &VecDeque<Row>, palettes: &mut Vec<Rc<SourcePalette>>) -> Vec<RowState> {
    source
        .iter()
        .map(|row| RowState::capture(row, palettes))
        .collect()
}
/// The rows outside the viewport. An older server shows their links without detecting them again,
/// so they must not carry an index that has since been given to another URL.
fn hidden_rows(
    source: &VecDeque<Row>,
    palettes: &mut Vec<Rc<SourcePalette>>,
    links: &LinkHandler,
) -> Vec<RowState> {
    let mut rows = rows(source, palettes);
    for run in rows.iter_mut().flat_map(|row| &mut row.columns) {
        let styles = &mut run.template.styles;
        if matches!(styles.link_anchor, Some(LinkAnchor::Start(index)) if links.is_reused(index)) {
            styles.update(|styles| styles.link_anchor = Some(LinkAnchor::End));
        }
    }
    rows
}
/// The links of a snapshot that do not say whether a program set their id.
fn links_of_unknown_origin(snapshot: &serde_json::Value) -> Vec<usize> {
    snapshot["links"]["links"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, link)| link.get("explicit_id").is_none())
        .map(|(index, _)| index)
        .collect()
}
impl Snapshot {
    fn restore_link_origins(&mut self, unmarked: &[usize]) {
        if unmarked.is_empty() {
            return;
        }
        let mut shown: HashMap<u32, String> = HashMap::new();
        let alternate = self
            .alternate
            .iter()
            .flat_map(|alternate| alternate.lines_above.iter().chain(&alternate.viewport));
        let rows = self
            .lines_above
            .iter()
            .chain(&self.viewport)
            .chain(&self.lines_below)
            .chain(alternate);
        for run in rows.flat_map(|row| &row.columns) {
            if let Some(LinkAnchor::Start(index)) = run.template.styles.link_anchor {
                shown.entry(index).or_default().push_str(&run.text);
            }
        }
        // A link that text printed from now on will get, which only a program can have opened.
        let open: Vec<_> = std::iter::once(&self.cursor)
            .chain(&self.saved_cursor_position)
            .chain(self.alternate.iter().map(|alternate| &alternate.cursor))
            .filter_map(|cursor| cursor.pending_styles.link_anchor)
            .collect();
        self.links.restore_explicit_ids(unmarked, &shown, |index| {
            open.contains(&LinkAnchor::Start(index))
        });
    }
}
fn restore_rows(
    rows: Vec<RowState>,
    palettes: &[Rc<SourcePalette>],
    links: &[u32],
) -> Result<VecDeque<Row>> {
    rows.into_iter()
        .map(|row| row.restore(palettes, links))
        .collect()
}
fn no_graphics(sixel: &SixelGrid, kitty: &KittyGrid) -> bool {
    !sixel.is_parsing() && sixel.image_coordinates().next().is_none() && kitty.is_migration_empty()
}
impl Grid {
    pub fn validate_terminal_state(state: &str) -> Result<()> {
        Self::validate_terminal_states([state])
    }

    /// Validate the complete tab against one shared hyperlink table before any
    /// supervisor is attached. Individually valid snapshots can exceed its budget together.
    pub fn validate_terminal_states<'a>(states: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let links = Rc::new(std::cell::RefCell::new(LinkHandler::new()));
        for state in states {
            Self::reserve_terminal_state_links(state, links.clone())?;
        }
        Ok(())
    }

    /// Validate and reserve hyperlink indices in the destination tab. Later
    /// restoration cannot fail because unrelated panes filled the table in between.
    pub fn reserve_terminal_state_links(
        state: &str,
        links: Rc<std::cell::RefCell<LinkHandler>>,
    ) -> Result<()> {
        let value = serde_json::from_str(state).context("decode transferred terminal state")?;
        let mut grid = Self::new(
            1,
            1,
            Default::default(),
            Default::default(),
            links,
            Default::default(),
            Default::default(),
            Default::default(),
            Style::default(),
            false,
            true,
            true,
            true,
            false,
        );
        grid.restore_migration_state(value)
            .context("validate transferred terminal state")
    }

    pub fn validate_migration(&self) -> Result<()> {
        anyhow::ensure!(
            no_graphics(&self.sixel_grid, &self.kitty.grid)
                && self
                    .alternate_screen_state
                    .as_ref()
                    .is_none_or(|alternate| no_graphics(
                        &alternate.sixel_grid,
                        &alternate.kitty_grid
                    ))
                && !self.kitty.parser.has_pending(),
            "terminal has graphics that this migration format cannot transfer"
        );
        anyhow::ensure!(
            self.pending_forwarded_queries.is_empty()
                && self.pending_messages_to_pty.is_empty()
                && self.pending_nested_session_messages.is_empty()
                && self.pending_clipboard_updates.is_empty()
                && self.pending_desktop_notifications.is_empty()
                && self.agent_theme.pending_updates.is_empty()
                && self.pending_osc7_cwd.is_none()
                && self.agent_theme.history_replay.is_none(),
            "terminal has pending effects or host replies; retry after they are delivered"
        );
        Ok(())
    }
    pub fn migration_state(&self) -> Result<serde_json::Value> {
        self.validate_migration()?;
        let mut palettes = vec![];
        let active_palette = palette_id(&self.agent_theme.active, &mut palettes);
        let paused_themes = self
            .agent_theme
            .paused
            .iter()
            .map(
                |(launch, palette)| yinz_types::agent::theme::HandoffLaunch {
                    launch_id: launch.launch_id.clone(),
                    palette: palette_id(palette, &mut palettes),
                },
            )
            .collect();
        let links = self.link_handler.borrow();
        let lines_above = hidden_rows(&self.lines_above, &mut palettes, &links);
        let viewport = rows(&self.viewport, &mut palettes);
        let lines_below = hidden_rows(&self.lines_below, &mut palettes, &links);
        let alternate = self
            .alternate_screen_state
            .as_ref()
            .map(|alternate| AlternateState {
                lines_above: hidden_rows(&alternate.lines_above, &mut palettes, &links),
                viewport: hidden_rows(&alternate.viewport, &mut palettes, &links),
                cursor: alternate.cursor.clone(),
                tabstops: Some(ScreenTabStops {
                    normal_width: alternate.horizontal_tabstops.columns,
                    normal_stops: alternate.horizontal_tabstops.iter().collect(),
                    widest_alternate_width: self.horizontal_tabstops.columns,
                }),
                supports_kitty_keyboard_protocol: alternate.supports_kitty_keyboard_protocol,
            });
        let lock_renders = self.is_mid_frame();
        let completed_text = lock_renders.then(|| {
            self.completed_text
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|chunk| ChunkState::capture(chunk, &mut palettes))
                        .collect()
                })
                .collect()
        });
        let snapshot = Snapshot {
            format: FORMAT,
            program_status: self.program_status.snapshot(),
            applicable_program_status: self.applicable_program_status.snapshot(),
            lock_renders,
            completed_text,
            completed_cursor: self.completed_cursor.filter(|_| lock_renders),
            ui_component_bytes: self.ui_component_bytes.clone(),
            nested_frame_bytes: self.nested_frame_bytes.clone(),
            xtgettcap_bytes: self.xtgettcap_bytes.clone(),
            lines_above,
            scrollback_cells_per_line: self.lines_above.cells_per_line(),
            viewport,
            lines_below,
            alternate,
            palettes: palettes
                .iter()
                .map(|palette| palette.snapshot().map(|snapshot| snapshot.clone()))
                .collect(),
            active_palette,
            paused_themes,
            links: links.clone(),
            changed_colors: self.changed_colors.map(|colors| colors.to_vec()),
            horizontal_tabstops: self.horizontal_tabstops.iter().collect(),
            cursor: self.cursor.clone(),
            cursor_is_hidden: self.cursor_is_hidden,
            saved_cursor_position: self.saved_cursor_position.clone(),
            scroll_region: self.scroll_region,
            active_charset: self.active_charset,
            preceding_char: self.preceding_char.clone(),
            title_stack: self.title_stack.clone(),
            cursor_key_mode: self.cursor_key_mode,
            bracketed_paste_mode: self.bracketed_paste_mode,
            origin_mode: self.origin_mode,
            sixel_scrolling: self.sixel_scrolling,
            insert_mode: self.insert_mode,
            disable_linewrap: self.disable_linewrap,
            new_line_mode: self.new_line_mode,
            width: self.width,
            height: self.height,
            selection: self.selection,
            agent_launch: self.agent_theme.launch.clone(),
            detected_theme_interval: self.agent_theme.detected_interval.clone(),
            deferred_detection: self.agent_theme.deferred_detection.clone(),
            copied_text_selection: self.copied_text_selection,
            finished_selection_text: self.finished_selection_text.clone(),
            text_selection_active: self.text_selection_active,
            title: self.title.clone(),
            is_scrolled: self.is_scrolled,
            ring_bell: self.ring_bell,
            scrollback_buffer_lines: self.scrollback_buffer_lines,
            mouse_mode: match self.mouse_mode {
                MouseMode::SgrPixels => MouseMode::Sgr,
                ref mode => mode.clone(),
            },
            pixel_mouse_requested: matches!(self.mouse_mode, MouseMode::SgrPixels),
            mouse_tracking: self.mouse_tracking.clone(),
            focus_event_tracking: self.focus_event_tracking,
            color_palette_notification_enabled: self.color_palette_notification_enabled,
            in_band_resize: self.in_band_resize.snapshot(),
            visibility_reports: self.visibility_reports,
            search_results: self.search_results.clone(),
            notification_tracker: self.notification_tracker.clone(),
            style: self.style,
            debug: self.debug,
            arrow_fonts: self.arrow_fonts,
            styled_underlines: self.styled_underlines,
            osc8_hyperlinks: self.osc8_hyperlinks,
            supports_kitty_keyboard_protocol: self.supports_kitty_keyboard_protocol,
            explicitly_disable_kitty_keyboard_protocol: self
                .explicitly_disable_kitty_keyboard_protocol,
            hyperlink_tracker: Default::default(),
            pane_default_fg: self.pane_default_fg,
            pane_default_bg: self.pane_default_bg,
            application_fg: self.application_fg,
            application_bg: self.application_bg,
            osc133_markers_seen: self.osc133_markers_seen,
            osc133_command_selection: self.osc133_command_selection,
            word_separators: self.word_separators.clone(),
            osc7_payload: self.osc7_payload.clone(),
        };
        serde_json::to_value(snapshot).context("encode semantic terminal snapshot")
    }
    pub fn restore_migration_state(&mut self, value: serde_json::Value) -> Result<()> {
        let unmarked = links_of_unknown_origin(&value);
        let mut state: Snapshot =
            serde_json::from_value(value).context("decode semantic terminal snapshot")?;
        anyhow::ensure!(
            state.format == FORMAT,
            "unsupported terminal migration format"
        );
        anyhow::ensure!(
            state.width > 0
                && state.height > 0
                && state.scroll_region.0 <= state.scroll_region.1
                && state.scroll_region.1 < state.height,
            "invalid terminal snapshot dimensions"
        );
        // Older servers left the cursor outside an alternate screen that shrank.
        state.cursor.clamp_to(state.height, state.width);
        state.restore_link_origins(&unmarked);
        let palettes: Vec<_> = state
            .palettes
            .into_iter()
            .map(|snapshot| Rc::new(SourcePalette::new(snapshot, self.style)))
            .collect();
        let active = palettes
            .get(state.active_palette)
            .cloned()
            .context("unknown active terminal palette")?;
        anyhow::ensure!(
            yinz_types::agent::theme::HandoffLaunch::valid_owners(
                state
                    .agent_launch
                    .as_ref()
                    .map(|a| (a.launch_id.as_str(), state.active_palette)),
                &state.paused_themes,
                palettes.len(),
            ),
            "invalid terminal theme ownership"
        );
        let mut paused = Vec::new();
        let skip = state
            .paused_themes
            .len()
            .saturating_sub(super::agent_theme::MAX_PAUSED_THEMES);
        for owner in state.paused_themes.into_iter().skip(skip) {
            let palette = palettes
                .get(owner.palette)
                .context("unknown paused terminal palette")?;
            let snapshot = palette.snapshot().context("missing paused theme")?.clone();
            let launch = yinz_types::agent::theme::AgentThemeLaunch {
                launch_id: owner.launch_id,
                snapshot,
            };
            paused.push((launch, palette.clone()));
        }
        let mut merged_links = self.link_handler.borrow().clone();
        let links = merged_links
            .merge_migration(&state.links)
            .map_err(anyhow::Error::msg)?;
        remap_styles(&mut state.cursor.pending_styles, &links)?;
        if let Some(cursor) = &mut state.saved_cursor_position {
            remap_styles(&mut cursor.pending_styles, &links)?;
        }
        if let Some(character) = &mut state.preceding_char {
            remap_styles(&mut character.styles, &links)?;
        }
        let lines_above = restore_rows(state.lines_above, &palettes, &links)?;
        let mut empty_scrollback = self.lines_above.with_rows(VecDeque::new());
        empty_scrollback.fit_width(state.scrollback_cells_per_line);
        let lines_above = empty_scrollback.restore(lines_above, state.width);
        let viewport = restore_rows(state.viewport, &palettes, &links)?;
        let lines_below = restore_rows(state.lines_below, &palettes, &links)?;
        let mut tabstop_width = state.width;
        let alternate = state
            .alternate
            .map(|mut alternate| -> Result<AlternateScreenState> {
                remap_styles(&mut alternate.cursor.pending_styles, &links)?;
                let normal_stops = if let Some(stops) = alternate.tabstops {
                    anyhow::ensure!(
                        stops.normal_width > 0
                            && stops.widest_alternate_width >= stops.normal_width.max(state.width),
                        "invalid terminal tab stop widths"
                    );
                    tabstop_width = stops.widest_alternate_width;
                    TabStops::restore(stops.normal_width, stops.normal_stops)
                } else {
                    // Older snapshots only saved the active stops and reset to defaults on exit.
                    if let Some(&last) = state.horizontal_tabstops.last() {
                        tabstop_width = tabstop_width.max(last);
                    }
                    TabStops::new(state.width)
                };
                let (sixel_grid, kitty_grid) = self.new_image_grids();
                Ok(AlternateScreenState::new(
                    empty_scrollback.restore(
                        restore_rows(alternate.lines_above, &palettes, &links)?,
                        state.width,
                    ),
                    restore_rows(alternate.viewport, &palettes, &links)?,
                    alternate.cursor,
                    normal_stops,
                    sixel_grid,
                    kitty_grid,
                    alternate.supports_kitty_keyboard_protocol,
                ))
            })
            .transpose()?;
        let changed_colors = state
            .changed_colors
            .map(|colors| {
                colors
                    .try_into()
                    .map_err(|_| anyhow!("invalid terminal palette length"))
            })
            .transpose()?;
        let completed_text = state
            .completed_text
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|chunk| {
                        let mut chunk = chunk.restore(&palettes, &links)?;
                        chunk.links = Some(self.link_handler.clone());
                        Ok(chunk)
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .collect::<Result<Vec<_>>>()?;
        let program_status = ProgramStatusRecords::restore(state.program_status)
            .map_err(anyhow::Error::msg)
            .context("restore program status")?;
        let applicable_program_status =
            ProgramStatusRecords::restore(state.applicable_program_status)
                .map_err(anyhow::Error::msg)
                .context("restore applicable program status")?;
        // All validation and shared-link allocation above precede mutation of the live grid.
        *self.link_handler.borrow_mut() = merged_links;
        // The source's deadline is not transferred. A restored lock starts a fresh one, so the
        // application can still end its frame on the destination, and a lock it never ends
        // lapses there as it would have here.
        self.render_lock_deadline = state
            .lock_renders
            .then(|| std::time::Instant::now() + SYNCHRONIZED_OUTPUT_TIMEOUT);
        // No viewer has seen this grid yet, so the first frame that is complete has to be kept.
        self.deferred_sync_render = true;
        self.provisional_inherited = state.lock_renders;
        self.ui_component_bytes = state.ui_component_bytes;
        self.nested_frame_bytes = state.nested_frame_bytes;
        self.xtgettcap_bytes = state.xtgettcap_bytes;
        self.lines_above = lines_above;
        self.viewport = viewport;
        self.lines_below = lines_below;
        self.alternate_screen_state = alternate;
        self.changed_colors = changed_colors;
        self.agent_theme.active = active;
        self.agent_theme.palettes = palettes.iter().map(Rc::downgrade).collect();
        self.horizontal_tabstops = TabStops::restore(tabstop_width, state.horizontal_tabstops);
        self.cursor = state.cursor;
        self.cursor_before_shrink = None;
        self.cursor_is_hidden = state.cursor_is_hidden;
        self.saved_cursor_position = state.saved_cursor_position;
        self.scroll_region = state.scroll_region;
        self.active_charset = state.active_charset;
        self.preceding_char = state.preceding_char;
        let first = state.title_stack.len().saturating_sub(MAX_TITLE_STACK_SIZE);
        self.title_stack = state.title_stack[first..]
            .iter()
            .map(|title| bounded_title(title))
            .collect();
        self.cursor_key_mode = state.cursor_key_mode;
        self.bracketed_paste_mode = state.bracketed_paste_mode;
        self.origin_mode = state.origin_mode;
        self.sixel_scrolling = state.sixel_scrolling;
        self.insert_mode = state.insert_mode;
        self.disable_linewrap = state.disable_linewrap;
        self.new_line_mode = state.new_line_mode;
        self.width = state.width;
        self.height = state.height;
        self.selection = state.selection;
        self.agent_theme.launch = state.agent_launch;
        self.agent_theme.paused = paused;
        self.agent_theme.request_pending_theme();
        self.agent_theme.detected_interval = state.detected_theme_interval;
        self.agent_theme.deferred_detection = state.deferred_detection;
        self.copied_text_selection = state.copied_text_selection;
        self.finished_selection_text = state.finished_selection_text;
        self.text_selection_active = state.text_selection_active;
        self.program_status = program_status;
        self.applicable_program_status = applicable_program_status;
        self.advance_program_status_revision();
        self.title = state.title.as_deref().map(bounded_title);
        self.is_scrolled = state.is_scrolled;
        self.ring_bell = state.ring_bell;
        // The snapshot counts rows that are left out here if they are too many.
        self.scrollback_buffer_lines = self.recalculate_scrollback_buffer_count();
        self.mouse_mode = if state.pixel_mouse_requested {
            MouseMode::SgrPixels
        } else {
            state.mouse_mode
        };
        self.mouse_tracking = state.mouse_tracking;
        self.focus_event_tracking = state.focus_event_tracking;
        self.color_palette_notification_enabled = state.color_palette_notification_enabled;
        self.in_band_resize.restore(state.in_band_resize);
        self.visibility_reports = state.visibility_reports;
        self.search_results = state.search_results;
        self.notification_tracker = state.notification_tracker;
        // `style` stays the receiving session's: its theme paints the pane from here on.
        self.debug = state.debug;
        self.arrow_fonts = state.arrow_fonts;
        // `styled_underlines` stays the receiving session's: its output renders the pane, and
        // XTGETTCAP reports it to the application.
        self.osc8_hyperlinks = state.osc8_hyperlinks;
        self.supports_kitty_keyboard_protocol = state.supports_kitty_keyboard_protocol;
        self.explicitly_disable_kitty_keyboard_protocol =
            state.explicitly_disable_kitty_keyboard_protocol;
        self.pane_default_fg = state.pane_default_fg;
        self.pane_default_bg = state.pane_default_bg;
        self.application_fg = state.application_fg;
        self.application_bg = state.application_bg;
        self.osc133_markers_seen = state.osc133_markers_seen;
        self.osc133_command_selection = state.osc133_command_selection;
        // The source's short-lived feedback timer is not transferred. Keeping its
        // highlight would otherwise leave a permanent flash in the replacement.
        self.command_output_flash = None;
        self.word_separators = state.word_separators;
        self.osc7_payload = state.osc7_payload;
        self.output_buffer = Default::default();
        self.completed_text = completed_text;
        self.repaint_completed_text_colors();
        self.completed_cursor = state.completed_cursor.filter(|_| state.lock_renders);
        self.clear_completed_sixel();
        self.completed_kitty.clear();
        self.clear_viewport_before_rendering = true;
        self.should_render = true;
        self.render_full_viewport();
        Ok(())
    }
}

#[cfg(test)]
#[path = "../unit/grid_migration.rs"]
mod tests;
