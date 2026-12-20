//! The tab bar: a row of tabs, under a row of tab groups when there are several.

use std::{borrow::Cow, collections::BTreeMap, ops::Range};

use yinz_plugin_sdk::{
    types::{
        data::{
            CutoutColumns, EventType, InputMode, KeybindsVec, ModeInfo, Mouse, PaletteColor,
            PaneFrameStyle, StyledText, TabInfo,
        },
        graphemes::{clusters, strip_control_characters},
        input::actions::Action,
        internal_ids::{TabId, TabNumber, TabPosition},
        tab_bar::TabGroupInfo,
        units::FractionalSeconds,
    },
    ui::{serialize_ribbon, serialize_text, text::width, Text},
    Capabilities, Event, Host, Plugin, PluginCommand,
};

use crate::{
    bar_hints::{action_keys, mode_bindings},
    bar_tips::paint_ansi,
    common_ui::fill_line,
    compact_bar::{client_slots, dimmed, edge, marker_label},
    status_render::{component_keys, grid_width, Line},
};

const NAME_CAP: usize = 45;
/// The fewest columns a name and its flags keep while the session name is shown. Long flags add to
/// this, because the active name keeps `SHORTEST_NAME` columns beside them.
const MIN_NAME_BUDGET: usize = 8;
/// The fewest columns the active name keeps, not counting its flags, until its tile is cut: a wide
/// character and an ellipsis.
const SHORTEST_NAME: usize = 3;
/// The fewest columns that names wrap to, beside a tall cutout, before tabs collapse instead.
const WRAPPED_NAME_FLOOR: usize = 10;
const GROUP_NAME_CAP: usize = 40;
const HINT_SECONDS: f64 = 5.0;
/// Emphasis levels a text component accepts.
const TEXT_LEVELS: usize = 9;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    HostSession,
    /// An index into the visible tabs. An overflow marker targets the nearest hidden tab.
    Tab(usize),
    NewTab,
    /// An index into the groups.
    Group(usize),
    NewGroup,
}

/// Where a target was drawn. The columns are the ones the terminal filled.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Region {
    row: usize,
    columns: Range<usize>,
    target: Target,
}

#[derive(Default)]
struct Frame {
    output: String,
    regions: Vec<Region>,
}

/// One item of a row. It can be taller than one line beside a display cutout, and shorter than its
/// row, which leaves the lines under it blank.
#[derive(Clone)]
struct Tile {
    lines: Vec<Line>,
}

impl From<Line> for Tile {
    fn from(line: Line) -> Self {
        Self { lines: vec![line] }
    }
}

impl Tile {
    fn len(&self) -> usize {
        self.lines.iter().map(|line| line.len).max().unwrap_or(0)
    }

    fn cols(&self) -> usize {
        self.lines.iter().map(|line| line.cols).max().unwrap_or(0)
    }

    fn room(&self) -> usize {
        self.len().max(self.cols())
    }

    fn clip(self, cols: usize) -> Self {
        Self {
            lines: self.lines.into_iter().map(|line| line.clip(cols)).collect(),
        }
    }
}

struct Part {
    tile: Tile,
    cols: usize,
    target: Option<Target>,
    start: usize,
}

/// The host name centered over the session name, equally wide.
struct Names {
    host: Line,
    session: Line,
    /// The columns of the session's ancestors, which return to the host session.
    ancestors: Option<Range<usize>>,
}

/// The shape that every row of a frame shares.
#[derive(Clone, Copy)]
struct Shape<'a> {
    group_row: bool,
    /// How many lines each tab has. More than one only beside a display cutout.
    tab_lines: usize,
    /// The names to stack over two lines, or `None` to write them on one.
    names: Option<&'a Names>,
}

struct Row {
    /// The first line's row in the pane.
    index: usize,
    lines: usize,
    parts: Vec<Part>,
    len: usize,
    cols: usize,
    suffix: usize,
    padding: Option<usize>,
    /// Whether the first part is the stacked names.
    stacked: bool,
}

impl Row {
    fn new(index: usize, lines: usize) -> Self {
        Self {
            index,
            lines,
            parts: vec![],
            len: 0,
            cols: 0,
            suffix: 0,
            padding: None,
            stacked: false,
        }
    }

    /// Whether the stacked names start the row, where the other row's names line up with them.
    fn starts_with_names(&self) -> bool {
        self.stacked && self.parts.first().is_some_and(|part| part.start == 0)
    }

    fn room(&self) -> usize {
        self.len.max(self.cols)
    }

    fn add(&mut self, tile: impl Into<Tile>) {
        self.push(tile.into(), None);
    }

    fn target(&mut self, tile: impl Into<Tile>, target: Target) {
        self.push(tile.into(), Some(target));
    }

    fn push(&mut self, tile: Tile, target: Option<Target>) {
        let start = self.cols;
        let cols = tile.cols();
        self.cols += cols;
        self.len += tile.len();
        self.parts.push(Part {
            tile,
            cols,
            target,
            start,
        });
    }

    // Flow tiles forward and pack controls backward. The space between them is flexible.
    fn flow(&mut self, left: usize, right: usize, gap: CutoutColumns) -> usize {
        if let Some(index) = self.padding.take() {
            self.parts.remove(index);
        }
        let (tiles, controls) = self.parts.split_at_mut(self.suffix);
        let mut cursor = left;
        for part in tiles {
            if cursor < gap.end && cursor + part.cols > gap.start {
                cursor = gap.end;
            }
            part.start = cursor;
            cursor += part.cols;
        }
        let mut end = right;
        for part in controls.iter_mut().rev() {
            if end > gap.start && end.saturating_sub(part.cols) < gap.end {
                end = gap.start;
            }
            let Some(start) = end.checked_sub(part.cols) else {
                return cursor + part.cols - end;
            };
            part.start = start;
            end = start;
        }
        cursor.saturating_sub(end)
    }
}

/// What one side of the active tile needs.
struct Side {
    /// The width of the marker that hides every tile, or 0 without tiles.
    marker: usize,
    /// The width of the tiles, if they need no more room than the marker.
    tiles: Option<usize>,
}

impl Side {
    fn width(&self) -> usize {
        self.tiles.unwrap_or(self.marker)
    }
}

struct Sides {
    left: Side,
    right: Side,
}

impl Sides {
    /// The least room that leaves no tile hidden without a marker.
    fn both(&self) -> usize {
        self.left.width() + self.right.width()
    }

    /// The narrower marker's width, and whether it is the left one.
    fn narrow_marker(&self) -> (usize, bool) {
        let (left, right) = (self.left.marker, self.right.marker);
        if right == 0 || (left > 0 && left <= right) {
            (left, true)
        } else {
            (right, false)
        }
    }

    /// The least room that shows whether tiles are hidden, or 0 if the active tile leaves too
    /// little for it.
    fn least_beside(&self, active_tile: usize, cols: usize) -> usize {
        let least = self.both().min(self.narrow_marker().0);
        if active_tile + least <= cols {
            least
        } else {
            0
        }
    }
}

/// The tiles to draw, and whether a marker stands for the hidden ones on each side.
struct Visible {
    tiles: Range<usize>,
    left_marker: bool,
    right_marker: bool,
}

pub struct TabBar {
    name_cap: usize,
    hostname: String,
    hide_swap_layout: bool,
    mode: ModeInfo,
    /// The last keymap that was not empty. Mode updates can leave theirs out.
    keybinds: KeybindsVec,
    /// Every tab in the session, from the last update that had an active one.
    all_tabs: Vec<TabInfo>,
    /// The tabs to show. Their positions are global, so they differ from the indexes here.
    tabs: Vec<TabInfo>,
    /// The active tab's index in `tabs`.
    active: usize,
    groups: Vec<TabGroupInfo>,
    /// The active tab's group.
    focused_group: u32,
    scroll: Option<(usize, usize)>,
    /// The current hint, in versions keyed by the columns they need.
    hint: Option<BTreeMap<usize, StyledText>>,
    /// Hint timers still to fire. Only the last one clears the hint.
    hint_timers: usize,
    hovered: Option<Target>,
    regions: Vec<Region>,
}

impl Default for TabBar {
    fn default() -> Self {
        Self::with_name_cap(NAME_CAP)
    }
}

impl Plugin for TabBar {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, configuration: BTreeMap<String, String>, host: &mut Host<'_>) {
        match host.get_plugin_ids() {
            Ok(ids) => self.hostname = strip_control_characters(&ids.hostname).into_owned(),
            Err(error) => host.log(&error.to_string()),
        }
        self.hide_swap_layout = configuration
            .get("hide_swap_layout_indication")
            .is_some_and(|value| value == "true");
        send(host, PluginCommand::SetSelectable(false));
        send(
            host,
            PluginCommand::Subscribe(
                [
                    EventType::TabUpdate,
                    EventType::ModeUpdate,
                    EventType::Mouse,
                    EventType::InitialKeybinds,
                    EventType::ActivePaneScroll,
                    EventType::HintText,
                    EventType::Timer,
                    EventType::InputReceived,
                ]
                .into(),
            ),
        );
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let changed = match event {
            Event::TabUpdate(tabs) => self.tabs_changed(tabs),
            Event::ModeUpdate(mode) => self.mode_changed(mode),
            Event::InitialKeybinds(keybinds) => {
                if !keybinds.is_empty() {
                    self.mode.keybinds = keybinds.clone();
                }
                self.keybinds = keybinds;
                true
            },
            Event::ActivePaneScroll(scroll) => {
                std::mem::replace(&mut self.scroll, scroll) != scroll
            },
            Event::HintText(hint) if hint.is_empty() => self.hint.take().is_some(),
            Event::HintText(hint) => {
                self.hint = Some(hint);
                self.hint_timers += 1;
                send(
                    host,
                    PluginCommand::SetTimeout(FractionalSeconds::new(HINT_SECONDS)),
                );
                true
            },
            Event::Timer(_) => {
                self.hint_timers = self.hint_timers.saturating_sub(1);
                self.hint_timers == 0 && self.hint.take().is_some()
            },
            Event::InputReceived => self.hint.take().is_some(),
            Event::Mouse(mouse) => self.mouse(mouse, host),
            _ => false,
        };
        changed && !self.tabs.is_empty()
    }

    fn render(&mut self, rows: usize, columns: usize, _: &mut Host<'_>) -> String {
        let mut frame = self.frame(rows, columns);
        if let Some(target) = self.hovered
            && (self.mode.capabilities.arrow_fonts
                || !frame
                    .regions
                    .iter()
                    .any(|region| region.target == target && self.regions.contains(region)))
        {
            self.hovered = None;
            frame = self.frame(rows, columns);
        }
        self.regions = frame.regions;
        frame.output
    }
}

impl TabBar {
    /// The frozen recordings used a narrower tab name cap.
    #[doc(hidden)]
    pub fn with_name_cap(name_cap: usize) -> Self {
        Self {
            name_cap: name_cap.max(MIN_NAME_BUDGET),
            hostname: String::new(),
            hide_swap_layout: false,
            mode: ModeInfo::default(),
            keybinds: vec![],
            all_tabs: vec![],
            tabs: vec![],
            active: 0,
            groups: vec![],
            focused_group: 0,
            scroll: None,
            hint: None,
            hint_timers: 0,
            hovered: None,
            regions: vec![],
        }
    }

    fn groups_enabled(&self) -> bool {
        self.mode.tab_groups != Some(false)
    }

    fn group_row_visible(&self, rows: usize) -> bool {
        self.groups_enabled() && rows > 1 && self.groups.len() > 1
    }

    fn mode_changed(&mut self, mut mode: ModeInfo) -> bool {
        if mode.keybinds.is_empty() {
            mode.keybinds = self.keybinds.clone();
        } else {
            self.keybinds = mode.keybinds.clone();
        }
        if self.mode == mode {
            return false;
        }
        let regroup = self.mode.tab_groups != mode.tab_groups;
        self.mode = mode;
        if regroup {
            self.show_tabs();
        }
        true
    }

    /// Keeps the last valid tabs if none is active, as happens while a client changes tabs.
    fn tabs_changed(&mut self, tabs: Vec<TabInfo>) -> bool {
        if self.all_tabs == tabs || !tabs.iter().any(|tab| tab.active) {
            return false;
        }
        self.all_tabs = tabs;
        self.show_tabs()
    }

    /// Derives the groups and the tabs to show. Returns whether any of them changed.
    fn show_tabs(&mut self) -> bool {
        fn destination(tab: &TabInfo) -> (TabPosition, bool, TabId, Option<&str>) {
            (
                tab.position,
                tab.active,
                tab.tab_id,
                tab.incarnation.as_deref(),
            )
        }

        let Some(active) = self.all_tabs.iter().find(|tab| tab.active) else {
            return false;
        };
        let focused_group = group(active).id;
        let mut groups = BTreeMap::new();
        for tab in &self.all_tabs {
            let group = group(tab);
            groups.entry(group.id).or_insert(group);
        }
        let groups: Vec<_> = groups.into_values().collect();
        let tabs: Vec<_> = self
            .all_tabs
            .iter()
            .filter(|tab| !self.groups_enabled() || group(tab).id == focused_group)
            .cloned()
            .collect();
        let changed =
            self.focused_group != focused_group || self.groups != groups || self.tabs != tabs;
        // Before repaint, a position can already belong to another tab, even with a reused ID.
        if self.groups != groups
            || self
                .tabs
                .iter()
                .map(destination)
                .ne(tabs.iter().map(destination))
        {
            self.regions.clear();
            self.hovered = None;
        }
        self.active = tabs.iter().position(|tab| tab.active).unwrap_or(0);
        self.focused_group = focused_group;
        self.groups = groups;
        self.tabs = tabs;
        changed
    }

    fn mouse(&mut self, mouse: Mouse, host: &mut Host<'_>) -> bool {
        let previous = self.hovered;
        let at = |row: isize, column| self.target_at(row, column);
        match mouse {
            Mouse::Hover(row, column) => {
                self.hovered = at(row, column).filter(|target| {
                    !self.mode.capabilities.arrow_fonts && *target != Target::HostSession
                });
                return self.hovered != previous;
            },
            Mouse::LeftClick(row, column) => {
                if let Some(target) = at(row, column) {
                    self.activate(target, host);
                }
            },
            Mouse::ScrollUp(_) => {
                // Before the first tabs arrive this asks for tab 0, as it always has.
                self.switch_to_tab((self.active_number() + 1).min(self.tabs.len()), host);
            },
            Mouse::ScrollDown(_) => {
                self.switch_to_tab(self.active_number().saturating_sub(1).max(1), host);
            },
            _ => {},
        }
        // The group row reacts only to clicks and hovering, so anything else ends its hover.
        let on_group_row = mouse.position().is_some_and(|(row, _)| row == 0);
        if !on_group_row && matches!(previous, Some(Target::Group(_) | Target::NewGroup)) {
            self.hovered = None;
        }
        self.hovered != previous
    }

    fn target_at(&self, row: isize, column: usize) -> Option<Target> {
        let row = usize::try_from(row).ok()?;
        self.regions
            .iter()
            .find(|region| region.row == row && region.columns.contains(&column))
            .map(|region| region.target)
            // The active tab has nothing to do.
            .filter(|target| *target != Target::Tab(self.active))
    }

    fn activate(&self, target: Target, host: &mut Host<'_>) {
        let command = match target {
            Target::Tab(index) => return self.switch_to_tab(index + 1, host),
            Target::HostSession => PluginCommand::FocusHostSession,
            Target::NewTab => PluginCommand::NewTab {
                name: None,
                cwd: None,
            },
            Target::Group(index) => {
                let Some(group) = self.groups.get(index) else {
                    return;
                };
                PluginCommand::RunAction(Action::SwitchTabGroup { id: group.id }, BTreeMap::new())
            },
            Target::NewGroup => PluginCommand::RunAction(Action::NewTabGroup, BTreeMap::new()),
        };
        send(host, command);
    }

    /// The active tab's number in the bar, or 0 before the first tabs arrive.
    fn active_number(&self) -> usize {
        if self.tabs.is_empty() {
            0
        } else {
            self.active + 1
        }
    }

    /// Switches to a tab by its number in the bar, which a group can make differ from its
    /// number in the session. Without any tabs there is nothing to translate.
    fn switch_to_tab(&self, number: usize, host: &mut Host<'_>) {
        let number = if self.tabs.is_empty() {
            number
        } else if let Some(tab) = number.checked_sub(1).and_then(|index| self.tabs.get(index)) {
            tab.position.get() + 1
        } else {
            return;
        };
        if let Ok(number) = u32::try_from(number) {
            send(host, PluginCommand::SwitchTabTo(TabNumber::new(number)));
        }
    }

    fn frame(&self, rows: usize, columns: usize) -> Frame {
        if self.tabs.is_empty() {
            return Frame::default();
        }
        // The last column stays free.
        let cols = columns.saturating_sub(1);
        let group_row = self.group_row_visible(rows);
        // How many of the bar's rows the cutout crosses.
        let beside = self.mode.top_cutout.map_or(0, |gap| gap.rows).min(rows);
        let shape = Shape {
            group_row,
            tab_lines: beside.saturating_sub(usize::from(group_row)).max(1),
            names: None,
        };
        if beside > 1 {
            for names in self.stacked_names() {
                let shape = Shape {
                    names: Some(&names),
                    ..shape
                };
                let rows = self.rows(shape, beside, cols);
                if rows.iter().all(Row::starts_with_names) {
                    let mut frame = self.draw(rows);
                    if let Some(columns) = names.ancestors {
                        frame.regions.push(Region {
                            row: 1,
                            columns,
                            target: Target::HostSession,
                        });
                    }
                    return frame;
                }
            }
        }
        self.draw(self.rows(shape, beside, cols))
    }

    /// Lays out the rows of a frame, those that the cutout crosses around it.
    fn rows(&self, shape: Shape<'_>, beside: usize, cols: usize) -> Vec<Row> {
        let gap = self.mode.top_cutout.and_then(|gap| gap.within(0, cols));
        let tabs = |index| {
            let gap = gap.filter(|_| index == 0 || beside > index);
            let empty = Row::new(index, shape.tab_lines);
            Self::fit_row(cols, gap, empty, |width| self.tab_row(index, width, shape))
        };
        if !shape.group_row {
            return vec![tabs(0)];
        }
        let groups = Self::fit_row(cols, gap, Row::new(0, 1), |width| {
            self.group_row(width, shape.names)
        });
        vec![groups, tabs(1)]
    }

    /// Lays a row out around `gap`, or returns `empty` if the gap covers all of it.
    fn fit_row(
        cols: usize,
        gap: Option<CutoutColumns>,
        empty: Row,
        layout: impl Fn(usize) -> Row,
    ) -> Row {
        let Some(gap) = gap else {
            return layout(cols);
        };
        let mut budget = cols - (gap.end - gap.start);
        if budget == 0 {
            return empty;
        }
        // Wrapped names shrink a column at a time, so they can take more tries.
        let tries = if empty.lines > 1 { 12 } else { 4 };
        for _ in 0..tries {
            let mut row = layout(budget);
            let overflow = row.flow(0, cols, gap);
            if overflow == 0 {
                return row;
            }
            budget = budget.saturating_sub(overflow);
            // The larger side alone can fit more than the next retry.
            if budget < gap.start.max(cols - gap.end) {
                break;
            }
        }
        // A whole tile can waste most of one side. Fit everything on the larger side.
        let (left, right) = if gap.start >= cols - gap.end {
            (0, gap.start)
        } else {
            (gap.end, cols)
        };
        let mut row = layout(right - left);
        let overflow = row.flow(left, right, gap);
        debug_assert_eq!(overflow, 0);
        row
    }

    fn draw(&self, rows: Vec<Row>) -> Frame {
        let mut frame = Frame::default();
        for row in rows {
            for index in 0..row.lines {
                if row.index + index > 0 {
                    frame.output.push_str("\r\n");
                }
                self.draw_line(&mut frame, &row, index);
            }
        }
        frame
    }

    fn draw_line(&self, frame: &mut Frame, row: &Row, index: usize) {
        let mut cursor = 0;
        for part in &row.parts {
            let Some(line) = part.tile.lines.get(index) else {
                continue;
            };
            if part.start > cursor {
                frame
                    .output
                    .push_str(&self.padding(part.start - cursor).ansi);
            }
            frame.output.push_str(&line.ansi);
            cursor = part.start + line.cols;
            if let Some(target) = part.target {
                frame.regions.push(Region {
                    row: row.index + index,
                    columns: part.start..part.start + part.cols,
                    target,
                });
            }
        }
        frame.output.push_str(&self.fill().ansi);
    }

    fn padding(&self, count: usize) -> Line {
        let background = self.background();
        paint(&" ".repeat(count), Some(background), background, "")
    }

    fn group_row(&self, cols: usize, names: Option<&Names>) -> Row {
        let mut row = Row::new(0, 1);
        let active = self
            .groups
            .iter()
            .position(|group| group.id == self.focused_group)
            .unwrap_or(0);
        let tile = |index: usize, budget| self.group_tile(index, &self.groups[index], budget);
        let sides = self.sides(self.groups.len(), active, &|index| {
            tile(index, GROUP_NAME_CAP).room()
        });
        let active_tile = |budget| tile(active, budget);
        let marker = sides.least_beside(active_tile(SHORTEST_NAME).room(), cols);
        let names = names.map(|names| names.host.clone().into());
        self.prefix(&mut row, names, cols.saturating_sub(marker), &active_tile);
        let room = cols.saturating_sub(row.room());
        let budget = room
            .saturating_sub(2 * self.edge_width() + 3)
            .clamp(MIN_NAME_BUDGET, GROUP_NAME_CAP);
        let mut tiles: Vec<_> = (0..self.groups.len())
            .map(|index| tile(index, budget))
            .collect();
        tiles[active] = fit(&active_tile, budget, room, &sides, marker);
        self.finish(row, tiles, active, (Target::Group, Target::NewGroup), cols)
    }

    fn tab_row(&self, index: usize, cols: usize, shape: Shape<'_>) -> Row {
        let below_groups = index > 0;
        let lines = shape.tab_lines;
        let mut row = Row::new(index, lines);
        let flat_left = below_groups && shape.names.is_none();
        let tile = |index: usize, budget| {
            let flat_left = flat_left && index == 0;
            self.tab_tile(index, &self.tabs[index], budget, lines, flat_left)
        };
        let sides = self.sides(self.tabs.len(), self.active, &|index| {
            tile(index, self.name_cap).room()
        });
        let active_tile = |budget| tile(self.active, budget);
        let marker = sides.least_beside(active_tile(SHORTEST_NAME).room(), cols);
        if !flat_left {
            let names = shape.names.map(|names| {
                let mut lines = vec![names.host.clone(), names.session.clone()];
                // The group row above has the host name.
                Tile {
                    lines: lines.split_off(usize::from(below_groups)),
                }
            });
            self.prefix(&mut row, names, cols.saturating_sub(marker), &active_tile);
        }
        let room = cols.saturating_sub(row.room());
        let mut budget = room
            .saturating_sub(4 * self.edge_width() + 5)
            .clamp(MIN_NAME_BUDGET, self.name_cap);
        if lines > 1 {
            let free = room.saturating_sub(3 + 2 * self.edge_width());
            let status = (index == 0)
                .then(|| {
                    let active = active_tile(WRAPPED_NAME_FLOOR).room();
                    self.hint(free.saturating_sub(active))
                        .or_else(|| self.indicator())
                })
                .flatten()
                .map_or(0, |status| status.room());
            budget = self.wrapped_budget(budget, free.saturating_sub(status), &|index, budget| {
                tile(index, budget).room()
            });
        }
        let mut tiles: Vec<_> = (0..self.tabs.len())
            .map(|index| tile(index, budget))
            .collect();
        tiles[self.active] = fit(&active_tile, budget, room, &sides, marker);
        self.finish(row, tiles, self.active, (Target::Tab, Target::NewTab), cols)
    }

    /// The longest name lines, up to `cap` columns, that show every tab in `cols`. Names wrap to
    /// more lines as these get shorter. The shortest if the tabs do not all fit anyway.
    fn wrapped_budget(
        &self,
        cap: usize,
        cols: usize,
        width: &dyn Fn(usize, usize) -> usize,
    ) -> usize {
        let fits = |budget| {
            // Stop at the first tab that does not fit. A session can have thousands.
            (0..self.tabs.len())
                .try_fold(0, |used, index| {
                    Some(used + width(index, budget)).filter(|used| *used <= cols)
                })
                .is_some()
        };
        let floor = WRAPPED_NAME_FLOOR.min(cap);
        if fits(cap) {
            return cap;
        }
        if !fits(floor) {
            return floor;
        }
        let (mut low, mut high) = (floor, cap);
        while high - low > 1 {
            let middle = (low + high) / 2;
            if fits(middle) {
                low = middle;
            } else {
                high = middle;
            }
        }
        low
    }

    /// Adds the visible tiles, the plus button and, at the first row's right edge, the status.
    /// The active tile must already fit. The button and the status never take a marker's place.
    fn finish(
        &self,
        mut row: Row,
        tiles: Vec<Tile>,
        active: usize,
        (target, plus): (fn(usize) -> Target, Target),
        cols: usize,
    ) -> Row {
        let count = tiles.len();
        let sides = self.sides(count, active, &|index| tiles[index].room());
        let room = cols.saturating_sub(row.room());
        // What is left once every hidden tile has a marker. Without it, a marker is missing.
        let spare = room.checked_sub(tiles[active].room() + sides.both());
        let status = spare.filter(|_| row.index == 0).and_then(|spare| {
            self.hint(spare)
                .or_else(|| self.indicator())
                .filter(|status| status.room() <= spare)
        });
        let status_width = status.as_ref().map_or(0, Line::room);
        let visible = self.visible(&tiles, active, &sides, room - status_width);
        let lines = row.lines;
        let tabs = visible.tiles;
        if visible.left_marker {
            row.target(self.marker(tabs.start, true, lines), target(tabs.start - 1));
        }
        for (index, tile) in tiles
            .into_iter()
            .enumerate()
            .take(tabs.end)
            .skip(tabs.start)
        {
            row.target(tile, target(index));
        }
        if visible.right_marker {
            row.target(
                self.marker(count - tabs.end, false, lines),
                target(tabs.end),
            );
        }
        row.add(self.fill());
        row.suffix = row.parts.len();

        let highlighted = if self.mode.capabilities.arrow_fonts {
            count % 2 == 1
        } else {
            self.hovered == Some(plus)
        };
        let colors = &self.mode.style.colors.ribbon_unselected;
        let background = if highlighted && !dimmed(&self.mode) {
            colors.emphasis_1
        } else {
            colors.background
        };
        let button = self.tile(
            self.label(" + ", colors.base, background),
            background,
            false,
        );
        let free = cols.saturating_sub(row.room() + status_width);
        if spare.is_some() && free >= button.room() {
            row.target(button, plus);
        }
        if let Some(status) = status {
            row.padding = Some(row.parts.len());
            row.add(self.padding(cols.saturating_sub(row.room() + status_width)));
            row.add(status);
        }
        row
    }

    fn marker_width(&self, hidden: usize, left: bool) -> usize {
        if hidden == 0 {
            0
        } else {
            width(&marker_label(hidden, left)) + 2 * self.edge_width()
        }
    }

    /// Measures both sides of the active tile, given the width of each tile.
    fn sides(&self, count: usize, active: usize, width: &dyn Fn(usize) -> usize) -> Sides {
        let side = |mut tiles: Range<usize>, left| {
            let marker = self.marker_width(tiles.len(), left);
            // Stop at the first tile that does not fit. A session can have thousands.
            let tiles = tiles.try_fold(0, |used, index| {
                Some(used + width(index)).filter(|used| *used <= marker)
            });
            Side { marker, tiles }
        };
        Sides {
            left: side(0..active, true),
            right: side(active + 1..count, false),
        }
    }

    /// The tiles to draw around the active one, alternating sides, and the markers for the hidden
    /// ones. If both markers do not fit, one is kept. If none does, the active tile is alone.
    fn visible(&self, tiles: &[Tile], active: usize, sides: &Sides, cols: usize) -> Visible {
        let room = cols.saturating_sub(tiles[active].room());
        if sides.both() > room {
            let (narrow, left) = sides.narrow_marker();
            let marker = narrow <= room;
            return Visible {
                tiles: active..active + 1,
                left_marker: marker && left,
                right_marker: marker && !left,
            };
        }
        // A side whose tiles need no more room than their marker is drawn whole.
        let (mut start, mut left) = sides.left.tiles.map_or((active, 0), |used| (0, used));
        let (mut end, mut right) = sides
            .right
            .tiles
            .map_or((active + 1, 0), |used| (tiles.len(), used));
        loop {
            let before = self.marker_width(start, true);
            let after = self.marker_width(tiles.len() - end, false);
            let used = left + tiles[active].room() + right + before + after;
            // A side's marker goes away with its last hidden tile.
            let fits = |index: usize, marker| used - marker + tiles[index].room() <= cols;
            let left_fits = start > 0 && fits(start - 1, if start == 1 { before } else { 0 });
            let right_fits =
                end < tiles.len() && fits(end, if end + 1 == tiles.len() { after } else { 0 });
            if left_fits && (left <= right || !right_fits) {
                start -= 1;
                left += tiles[start].room();
            } else if right_fits {
                right += tiles[end].room();
                end += 1;
            } else {
                return Visible {
                    left_marker: start > 0,
                    right_marker: end < tiles.len(),
                    tiles: start..end,
                };
            }
        }
    }

    fn name_label(&self, text: &str, color: PaletteColor, attributes: &str) -> Line {
        let (color, attributes) = if dimmed(&self.mode) {
            (None, "2")
        } else {
            (Some(color), attributes)
        };
        paint(text, color, self.background(), attributes)
    }

    fn host_name(&self) -> &str {
        if self.hostname.is_empty() {
            "Yinz"
        } else {
            &self.hostname
        }
    }

    fn session_name(&self) -> Option<Cow<'_, str>> {
        let name = self.mode.session_name.as_ref()?;
        (!self.mode.style.hide_session_name).then(|| strip_control_characters(name.as_str()))
    }

    /// The sessions around this one, while it fills its host's screen.
    fn ancestors(&self) -> Option<String> {
        if self.mode.host_fullscreen != Some(true) || self.mode.session_ancestry.is_empty() {
            return None;
        }
        let names = self.mode.session_ancestry.iter();
        let names: Vec<_> = names
            .map(|name| strip_control_characters(name.as_str()))
            .collect();
        Some(names.join(" ▸ "))
    }

    /// The ways to stack the host name over the session name, best first: with the session's
    /// ancestors, if it has any, then without.
    fn stacked_names(&self) -> Vec<Names> {
        let colors = &self.mode.style.colors.text_unselected;
        let Some(name) = self.session_name().filter(|name| !name.is_empty()) else {
            return vec![];
        };
        let stack = |ancestors: Option<Line>, name: Line| {
            let host = self.name_label(self.host_name(), colors.base, "1");
            let nested = ancestors.as_ref().map(|ancestors| ancestors.cols);
            let mut session = ancestors.unwrap_or_default();
            session.add(name);
            let inner = host.room().max(session.room());
            let left = |line: &Line| 1 + (inner - line.cols) / 2;
            let center = |line: Line| {
                let space = |count| self.name_label(&" ".repeat(count), colors.base, "1");
                let (before, after) = (left(&line), inner + 2 - left(&line) - line.cols);
                let mut centered = space(before);
                centered.add(line);
                centered.add(space(after));
                centered
            };
            let start = left(&session);
            Names {
                ancestors: nested.map(|cols| start..start + cols),
                host: center(host),
                session: center(session),
            }
        };
        let nested = self.ancestors().map(|ancestors| {
            stack(
                Some(self.name_label(&format!("{ancestors} ▸ "), colors.base, "3")),
                self.name_label(&name, colors.emphasis_0, "1"),
            )
        });
        let plain = stack(None, self.name_label(&name, colors.base, "1"));
        nested.into_iter().chain([plain]).collect()
    }

    /// Adds the host and session names. `cols` excludes the room kept for an overflow marker. In a
    /// short row the session name goes first, as soon as the active tile would need a name below its
    /// usual minimum. The host name is shortened only once the active name cannot be, and goes when
    /// nothing of it would be left to read. `stacked` names are added whole or not at all.
    fn prefix(
        &self,
        row: &mut Row,
        stacked: Option<Tile>,
        cols: usize,
        active_tile: &dyn Fn(usize) -> Tile,
    ) {
        if let Some(names) = stacked {
            if names.room() + active_tile(MIN_NAME_BUDGET).room() <= cols {
                row.stacked = true;
                row.add(names);
            }
            return;
        }
        let colors = &self.mode.style.colors.text_unselected;
        let hostname = self.host_name();
        let label = |name: &str| self.name_label(&format!(" {name} "), colors.base, "1");
        let host = label(hostname);
        let shortest = active_tile(SHORTEST_NAME).room();
        if host.room() + shortest > cols {
            let name = ellipsize(hostname, cols.saturating_sub(shortest + 2));
            if !matches!(name.as_str(), "" | "…") {
                row.add(label(&name));
            }
            return;
        }
        row.add(host);
        let Some(name) = self.session_name() else {
            return;
        };
        let room = cols.saturating_sub(row.room() + active_tile(MIN_NAME_BUDGET).room());
        let Some(ancestors) = self.ancestors() else {
            let name = self.name_label(&format!("({name}) "), colors.base, "1");
            if name.room() <= room {
                row.add(name);
            }
            return;
        };
        let ancestors = self.name_label(&format!("({ancestors} ▸ "), colors.base, "3");
        let name = self.name_label(&name, colors.emphasis_0, "1");
        let end = self.name_label(") ", colors.base, "1");
        if ancestors.room() + name.room() + end.room() <= room {
            row.target(ancestors, Target::HostSession);
            row.add(name);
            row.add(end);
        }
    }

    fn group_tile(&self, index: usize, group: &TabGroupInfo, budget: usize) -> Tile {
        let colors = &self.mode.style.colors;
        let selected = group.id == self.focused_group;
        let dim = dimmed(&self.mode);
        let palette = if selected && !dim {
            &colors.ribbon_selected
        } else {
            &colors.ribbon_unselected
        };
        let background = if !selected && !dim && self.hovered == Some(Target::Group(index)) {
            palette.emphasis_1
        } else {
            palette.background
        };
        let name = ellipsize(&strip_control_characters(&group.name), budget);
        self.tile(
            self.label(&format!(" {name} "), palette.base, background),
            background,
            false,
        )
        .into()
    }

    /// A tab with its name on up to `lines` lines. It is `lines` tall either way.
    fn tab_tile(
        &self,
        index: usize,
        tab: &TabInfo,
        budget: usize,
        lines: usize,
        flat_left: bool,
    ) -> Tile {
        let colors = &self.mode.style.colors;
        let dim = dimmed(&self.mode);
        let palette = if tab.active && !dim {
            &colors.ribbon_selected
        } else {
            &colors.ribbon_unselected
        };
        let alternate = index % 2 == 1 && self.mode.capabilities.arrow_fonts;
        let highlighted = alternate || self.hovered == Some(Target::Tab(index));
        let background = if highlighted && !tab.active && !dim {
            palette.emphasis_1
        } else {
            palette.background
        };
        let foreground = if tab.is_flashing_bell && !dim {
            palette.emphasis_3
        } else {
            palette.base
        };
        let state = if tab.is_fullscreen_active {
            " (FULLSCREEN)"
        } else if tab.is_sync_panes_active {
            " (SYNC)"
        } else {
            ""
        };
        let bell = if tab.has_bell_notification || tab.is_flashing_bell {
            " [!]"
        } else {
            ""
        };
        let name = if tab.active && self.mode.mode == InputMode::RenameTab && tab.name.is_empty() {
            "Enter name...".into()
        } else {
            strip_control_characters(&tab.name)
        };
        // Flags can use up the budget by themselves, but must not hide which tab is active.
        let shortest = if tab.active { SHORTEST_NAME } else { 0 };
        let titles = wrap_title(&name, &format!("{state}{bell}"), budget, shortest, lines);
        let widest = titles.iter().map(|title| grid_width(title)).max();
        let widest = widest.unwrap_or(0);
        let label = |text: &str| self.label(text, foreground, background);
        let padded = |title: &str, cols: usize| {
            let padding = " ".repeat(cols.saturating_sub(grid_width(title)));
            label(&format!(" {title}{padding} "))
        };
        let mut body = padded(&titles[0], widest);
        if !tab.other_focused_clients.is_empty() {
            body.add(label("["));
            for slot in client_slots(tab) {
                let (color, text) = slot.colors(colors.multiplayer_user_colors);
                body.add(paint(" ", Some(text), color, ""));
            }
            body.add(label("]"));
        }
        let inner = body.cols - 2;
        let mut bodies = vec![body];
        bodies.extend((1..lines).map(|line| {
            let title = titles.get(line).map_or("", String::as_str);
            padded(title, inner)
        }));
        let bodies = bodies.into_iter();
        Tile {
            lines: bodies
                .map(|body| self.tile(body, background, flat_left))
                .collect(),
        }
    }

    fn marker(&self, hidden: usize, left: bool, lines: usize) -> Tile {
        let colors = &self.mode.style.colors.ribbon_unselected;
        let text = marker_label(hidden, left);
        let blank = " ".repeat(grid_width(&text));
        let texts = std::iter::once(text.as_str()).chain(std::iter::repeat(blank.as_str()));
        let line = |text| {
            let label = self.label(text, colors.base, colors.background);
            self.tile(label, colors.background, false)
        };
        Tile {
            lines: texts.take(lines).map(line).collect(),
        }
    }

    fn label(&self, text: &str, foreground: PaletteColor, background: PaletteColor) -> Line {
        let attributes = if dimmed(&self.mode) { "3" } else { "1" };
        paint(text, Some(foreground), background, attributes)
    }

    /// Adds the arrows on both sides. A flat left edge hides the first one.
    fn tile(&self, body: Line, background: PaletteColor, flat_left: bool) -> Line {
        let outer = self.background();
        let arrow = edge(&self.mode);
        let left = if flat_left { background } else { outer };
        let mut tile = paint(arrow, Some(left), background, "");
        tile.add(body);
        tile.add(paint(arrow, Some(background), outer, ""));
        tile
    }

    /// The widest version of the current hint that fits. Full pane frames show hints themselves.
    fn hint(&self, budget: usize) -> Option<Line> {
        if self.mode.pane_frame_style == Some(PaneFrameStyle::Full) {
            return None;
        }
        let (_, hint) = self.hint.as_ref()?.range(..=budget).next_back()?;
        let length = hint.text.chars().count();
        let mut text = Text::new(&hint.text);
        if dimmed(&self.mode) {
            text = text.disabled();
        }
        for (level, indices) in hint.indices.iter().take(TEXT_LEVELS).enumerate() {
            let indices = indices.iter().copied().filter(|index| *index < length);
            text = text.color_indices(level, indices.collect());
        }
        Some(Line::encoded(
            serialize_text(&text),
            width(&hint.text),
            grid_width(&hint.text),
        ))
    }

    /// The swap layout and its keys, or the active pane's scroll position.
    fn indicator(&self) -> Option<Line> {
        let tab = &self.tabs[self.active];
        let dim = dimmed(&self.mode);
        let layout = tab
            .active_swap_layout_name
            .as_ref()
            .filter(|_| !self.hide_swap_layout)
            .map(|name| strip_control_characters(name).to_uppercase())
            // The default layout does not hide the scroll position.
            .filter(|name| self.scroll.is_none() || name != "BASE");
        if let Some(name) = layout {
            let bindings = mode_bindings(&self.mode, self.mode.mode);
            let mut keys = action_keys(&bindings, &[Action::PreviousSwapLayout]);
            keys.extend(action_keys(&bindings, &[Action::NextSwapLayout]));
            let mut line = if keys.is_empty() {
                Line::default()
            } else {
                component_keys(&keys, 0, dim)
            };
            let mut text = Text::new(&name);
            if dim {
                text = text.disabled();
            } else if !tab.is_swap_layout_dirty {
                text = text.selected();
            }
            let padding = 2 + 2 * self.edge_width();
            line.add(Line::encoded(
                serialize_ribbon(&text),
                width(&name) + padding,
                grid_width(&name) + padding,
            ));
            return Some(line);
        }
        let (position, length) = self.scroll?;
        Some(self.label(
            &format!("[ SCROLL {position}/{length} ]"),
            self.mode.style.colors.text_unselected.base,
            self.background(),
        ))
    }

    fn background(&self) -> PaletteColor {
        self.mode.style.colors.text_unselected.background
    }

    fn edge_width(&self) -> usize {
        width(edge(&self.mode))
    }

    /// Clears the rest of the row in the bar's color.
    fn fill(&self) -> Line {
        Line::encoded(fill_line(self.background()), 0, 0)
    }
}

fn send(host: &mut Host<'_>, command: PluginCommand) {
    if let Err(error) = host.command(command) {
        host.log(&error.to_string());
    }
}

/// A host without groups puts every tab in the default one.
fn group(tab: &TabInfo) -> TabGroupInfo {
    tab.group.clone().unwrap_or_else(|| TabGroupInfo {
        id: 0,
        name: "Default".into(),
    })
}

fn paint(
    text: &str,
    foreground: Option<PaletteColor>,
    background: PaletteColor,
    attributes: &str,
) -> Line {
    Line::encoded(
        paint_ansi(text, foreground, Some(background), attributes),
        width(text),
        grid_width(text),
    )
}

/// The active tile with the longest name that fits, within the budget. The name gets shorter to
/// leave room for both sides, but not below its usual minimum. After that it only has to leave the
/// least room for a marker. When not even the shortest name fits, the row has nothing else left to
/// give up, so the tile is cut.
fn fit(
    tile: &dyn Fn(usize) -> Tile,
    budget: usize,
    cols: usize,
    sides: &Sides,
    marker: usize,
) -> Tile {
    let both = sides.both();
    let beside = if tile(MIN_NAME_BUDGET).room() + both <= cols {
        both
    } else {
        marker
    };
    let cols = cols.saturating_sub(beside);
    (SHORTEST_NAME..=budget)
        .rev()
        .map(tile)
        .find(|tile| tile.room() <= cols)
        .unwrap_or_else(|| tile(SHORTEST_NAME).clip(cols))
}

/// The columns to leave for text, so that it fits by both widths.
fn measure(text: &str) -> usize {
    width(text).max(grid_width(text))
}

/// `name` and its `flags` on at most `lines` lines of `cols` columns. Only the last line is cut,
/// and it keeps `shortest` columns of the name beside long flags.
fn wrap_title(name: &str, flags: &str, cols: usize, shortest: usize, lines: usize) -> Vec<String> {
    let mut titles = vec![];
    let mut name = name;
    loop {
        if titles.len() + 1 >= lines || measure(name) + measure(flags) <= cols {
            let room = cols.saturating_sub(measure(flags)).max(shortest);
            titles.push(ellipsize(name, room) + flags);
            return titles;
        }
        if measure(name) <= cols {
            titles.push(name.to_owned());
            titles.push(flags.trim_start().to_owned());
            return titles;
        }
        let (line, rest) = split_line(name, cols);
        titles.push(line.to_owned());
        name = rest;
    }
}

/// Splits text after as much as fits, at a space if there is one. The line always takes a
/// character, so wrapping ends.
fn split_line(text: &str, cols: usize) -> (&str, &str) {
    let (mut at, mut used, mut space) = (0, 0, None);
    for (cluster, _) in clusters(text) {
        if cluster == " " && at > 0 {
            space = Some(at);
        }
        used += measure(cluster).max(1);
        if used > cols && at > 0 {
            let (line, rest) = text.split_at(space.unwrap_or(at));
            return (line.trim_end(), rest.trim_start());
        }
        at += cluster.len();
    }
    (text, "")
}

/// Shortens by character, counting at least one column for each.
fn ellipsize(text: &str, budget: usize) -> String {
    if measure(text) <= budget {
        return text.to_owned();
    }
    let Some(mut room) = budget.checked_sub(1) else {
        return String::new();
    };
    let mut short = String::new();
    for character in text.chars() {
        let columns = grid_width(character.encode_utf8(&mut [0; 4])).max(1);
        if columns > room {
            break;
        }
        room -= columns;
        short.push(character);
    }
    short + "…"
}

#[cfg(test)]
#[path = "unit/tab_bar.rs"]
mod tests;
