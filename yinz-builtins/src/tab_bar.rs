//! The tab bar: a row of tabs, under a row of tab groups when there are several. Beside a display
//! cutout that crosses several text rows, the tabs take all of them that the groups leave. The host
//! name is then above the session name, and the swap layout's keys are above its name.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use yinz_plugin_sdk::{
    types::{
        data::{
            CutoutColumns, EventType, InputMode, KeyWithModifier, KeybindsVec, ModeInfo, Mouse,
            PaletteColor, PaneFrameStyle, StyledText, TabInfo,
        },
        graphemes::{clusters, strip_control_characters},
        input::actions::Action,
        internal_ids::{TabId, TabNumber, TabPosition},
        tab_bar::TabGroupInfo,
        ui_components::mark_button,
        units::FractionalSeconds,
    },
    ui::{serialize_ribbon, serialize_text, text::width, Text},
    Actor, Capabilities, Event, Host, Plugin, PluginCommand,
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
const MIN_TAB_WIDTH: usize = MIN_NAME_BUDGET + 2;
/// The fewest columns the active name keeps, not counting its flags, until its tile is cut: a wide
/// character and an ellipsis.
pub(crate) const SHORTEST_NAME: usize = 3;
const GROUP_NAME_CAP: usize = 40;
const HINT_SECONDS: f64 = 5.0;
/// Emphasis levels a text component accepts.
const TEXT_LEVELS: usize = 9;
/// Follows the host name for a client over SSH.
pub(crate) const SSH_MARK: &str = "SSH ";
/// Resets the style that a text component leaves on. Beside a cutout, the row after it can start with
/// a name that does not set all of its own.
const COMPONENT_END: &str = "\x1b[0m";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    /// The host name's label, without the SSH mark after it.
    HostName,
    HostSession,
    /// An index into the visible tabs. An overflow marker targets the nearest hidden tab.
    Tab(usize),
    NewTab,
    /// An index into the groups.
    Group(usize),
    NewGroup,
}

/// Where a target takes the pointer: every text row of its strip, even one that shows nothing of it.
/// The columns are the ones the terminal filled.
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

/// What a part shows: a line for each text row of its strip, all equally wide, or a single line
/// for the middle one.
#[derive(Clone)]
struct Block {
    lines: Vec<Line>,
    links: Vec<Link>,
}

/// Some columns of one of a block's lines that have a target of their own.
#[derive(Clone)]
struct Link {
    /// The text row of the line.
    row: usize,
    columns: Range<usize>,
    target: Target,
}

impl Block {
    fn new(lines: Vec<Line>) -> Self {
        Self {
            lines,
            links: vec![],
        }
    }

    fn cols(&self) -> usize {
        self.lines.iter().map(|line| line.cols).max().unwrap_or(0)
    }

    fn len(&self) -> usize {
        self.lines.iter().map(|line| line.len).max().unwrap_or(0)
    }

    fn room(&self) -> usize {
        self.cols().max(self.len())
    }

    /// The lines for a strip that has only these of the text rows.
    fn part(&self, rows: Range<usize>) -> Self {
        let links = self.links.iter().filter(|link| rows.contains(&link.row));
        let links = links.map(|link| Link {
            row: link.row - rows.start,
            ..link.clone()
        });
        let lines = self.lines.iter().take(rows.end).skip(rows.start);
        Self {
            lines: lines.cloned().collect(),
            links: links.collect(),
        }
    }
}

impl From<Line> for Block {
    fn from(line: Line) -> Self {
        Self::new(vec![line])
    }
}

struct Part {
    block: Block,
    target: Option<Target>,
    start: usize,
}

/// A strip as it is drawn. It can take several text rows.
struct Row {
    /// The first text row.
    index: usize,
    height: usize,
    parts: Vec<Part>,
    len: usize,
    cols: usize,
    /// Whether it shows the current hint.
    hinted: bool,
    /// The width of the names in front of its tiles beside a cutout.
    names: usize,
    /// Whether it shows the SSH mark after the host name, which must be whole for that.
    marked: bool,
    /// The tabs or groups it shows with a tile of their own, out of `count`.
    visible: Visible,
    count: usize,
}

impl Row {
    fn new(strip: &Strip) -> Self {
        Self {
            index: strip.row,
            height: strip.height,
            parts: vec![],
            len: 0,
            cols: 0,
            hinted: false,
            names: 0,
            marked: false,
            visible: Visible {
                tiles: 0..0,
                left_marker: false,
                right_marker: false,
            },
            count: strip.count,
        }
    }

    /// Whether it shows every tab or group.
    fn whole(&self) -> bool {
        self.visible.tiles.len() == self.count
    }

    fn has(&self, target: Target) -> bool {
        self.parts.iter().any(|part| {
            part.target == Some(target) || part.block.links.iter().any(|link| link.target == target)
        })
    }

    /// Whether it shows every tile and button that another layout of its strip shows, and a marker
    /// on each side where that one has a marker and this one still hides tiles. The targets do not
    /// tell, because a marker has the target of the nearest tab it hides.
    fn keeps(&self, other: &Row) -> bool {
        let (own, others) = (&self.visible, &other.visible);
        others.tiles.start >= own.tiles.start
            && others.tiles.end <= own.tiles.end
            && (!others.left_marker || own.left_marker || own.tiles.start == 0)
            && (!others.right_marker || own.right_marker || own.tiles.end == self.count)
            && [Target::NewTab, Target::NewGroup]
                .into_iter()
                .all(|button| self.has(button) || !other.has(button))
    }

    fn room(&self) -> usize {
        self.len.max(self.cols)
    }

    fn add(&mut self, line: Line) {
        self.push(line.into(), None);
    }

    fn target(&mut self, block: impl Into<Block>, target: Target) {
        self.push(block.into(), Some(target));
    }

    fn push(&mut self, block: Block, target: Option<Target>) {
        self.place(block, target, self.cols);
    }

    /// Adds a part at a column, which must not be before the end of the last one.
    fn place(&mut self, block: Block, target: Option<Target>, start: usize) {
        self.cols = start + block.cols();
        self.len += block.len();
        self.parts.push(Part {
            block,
            target,
            start,
        });
    }

    /// Moves the parts that would cross the cutout, and the ones after them, past it.
    fn flow(&mut self, gap: CutoutColumns) {
        self.cols = 0;
        for part in &mut self.parts {
            let cols = part.block.cols();
            if self.cols < gap.end && self.cols + cols > gap.start {
                self.cols = gap.end;
            }
            part.start = self.cols;
            self.cols += cols;
        }
    }
}

/// How a tile shows its name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Shown {
    /// Whole, on one line.
    OneLine,
    /// Whole, over several lines.
    Wrapped,
    /// Whole, but only because words are split where a wider tile would keep them together.
    Split,
    /// Shortened.
    Short,
}

enum TabWidth {
    NameBudget(usize),
    Button(usize),
}

/// A tab, group or marker between its two arrows.
struct Tile {
    left: Line,
    /// A line for each text row. They are centered in `width` only when the tile is drawn or cut:
    /// padding them more than once would add up the odd columns on one side.
    lines: Vec<Line>,
    /// The columns between the arrows.
    width: usize,
    right: Line,
    background: PaletteColor,
    name: Shown,
    /// Whether it was cut to fit, which leaves only a body.
    cut: bool,
    /// Whether it is drawn as a pressed button, as the active one is.
    pressed: bool,
}

impl Tile {
    fn cols(&self) -> usize {
        self.left.cols + self.width + self.right.cols
    }

    fn room(&self) -> usize {
        let lines = self.lines.iter();
        let len = lines.map(|line| line.len + self.width - line.cols).max();
        self.cols()
            .max(self.left.len + len.unwrap_or(0) + self.right.len)
    }

    /// The lines as they are drawn. Everything before the right arrow is the button's face.
    fn block(self) -> Block {
        let Self {
            left,
            lines,
            width,
            right,
            background,
            pressed,
            ..
        } = self;
        let lines = lines.into_iter().enumerate().map(|(row, body)| {
            let mut line = left.clone();
            line.add(center(body, width, background));
            line.ansi = mark_button(&line.ansi, pressed, row > 0);
            line.add(right.clone());
            line
        });
        Block::new(lines.collect())
    }

    fn clip(self, cols: usize) -> Self {
        if self.room() <= cols {
            return self;
        }
        let (background, pressed) = (self.background, self.pressed);
        let Self {
            left,
            lines,
            width,
            right,
            ..
        } = self;
        let lines: Vec<_> = lines
            .into_iter()
            .map(|body| {
                let mut line = left.clone();
                line.add(center(body, width, background));
                line.add(right.clone());
                line.clip(cols)
            })
            .collect();
        Self {
            left: Line::default(),
            right: Line::default(),
            background,
            name: Shown::Short,
            cut: true,
            pressed,
            width: widest(&lines),
            lines,
        }
    }

    /// Centers the label in this many more columns.
    fn widen(&mut self, columns: usize) {
        if !self.cut {
            self.width += columns;
        }
    }
}

fn widest(lines: &[Line]) -> usize {
    lines.iter().map(|line| line.cols).max().unwrap_or(0)
}

/// Centers a line in this many columns.
fn center(line: Line, width: usize, background: PaletteColor) -> Line {
    let columns = width.saturating_sub(line.cols);
    if columns == 0 {
        return line;
    }
    let blank = |count| paint(&" ".repeat(count), Some(background), background, "");
    let mut padded = blank(columns / 2);
    padded.add(line);
    padded.add(blank(columns - columns / 2));
    padded
}

/// Centers two lines in this many text rows, of which there are at least two, and on each other. An
/// odd number leaves the middle row blank between them, so that they are still centered.
fn stack(top: Line, bottom: Line, height: usize, background: PaletteColor) -> Block {
    let (above, below) = stacked_rows(height);
    let width = top.cols.max(bottom.cols);
    let line = |row| match row {
        row if row == above => top.clone(),
        row if row == below => bottom.clone(),
        _ => Line::default(),
    };
    let lines = (0..height).map(|row| center(line(row), width, background));
    Block::new(lines.collect())
}

/// The text rows of two lines that are centered in this many.
fn stacked_rows(height: usize) -> (usize, usize) {
    ((height / 2).saturating_sub(1), height.div_ceil(2))
}

/// The room for tiles on each side of a cutout. A row without one has only a left side. Tall rows
/// that hide nothing have only a right side: their cutout is empty and in front of everything.
#[derive(Clone, Copy)]
struct Spaces {
    left: usize,
    right: usize,
}

impl Spaces {
    fn capacity(self) -> usize {
        self.left / MIN_TAB_WIDTH + self.right / MIN_TAB_WIDTH
    }

    /// Round to the nearest proportional split, giving ties to the left.
    fn tabs_on_left(self, count: usize) -> usize {
        let left = self.left / MIN_TAB_WIDTH;
        let right = self.right / MIN_TAB_WIDTH;
        if count == 1 || left == 0 || right == 0 {
            return count.min(left);
        }
        let total = self.left + self.right;
        let share = (count * self.left + total / 2) / total;
        share.clamp(count.saturating_sub(right).max(1), left.min(count - 1))
    }

    /// How many of these tiles go on the left, and the room taken on each side. Tiles stay in
    /// order, and the left side takes as many as fit.
    fn split(self, widths: &[usize]) -> (usize, usize, usize) {
        let (mut count, mut left) = (0, 0);
        for width in widths {
            if left + width > self.left {
                break;
            }
            left += width;
            count += 1;
        }
        (count, left, widths[count..].iter().sum())
    }

    fn hold(self, widths: &[usize]) -> bool {
        self.split(widths).2 <= self.right
    }

    /// The room these tiles leave on one side, if they fit.
    fn spare(self, on_right: bool, widths: &[usize]) -> Option<usize> {
        let (_, left, right) = self.split(widths);
        let free = self.right.checked_sub(right)?;
        Some(if on_right { free } else { self.left - left })
    }

    fn reserve(self, on_right: bool, columns: usize) -> Option<Self> {
        let Self { left, right } = self;
        Some(if on_right {
            Self {
                left,
                right: right.checked_sub(columns)?,
            }
        } else {
            Self {
                left: left.checked_sub(columns)?,
                right,
            }
        })
    }

    fn widest(self) -> usize {
        self.left.max(self.right)
    }
}

/// What stands at an end of a strip, beside its tiles and the plus button.
enum End {
    /// The names, or the hint or indicator, as far as they fit in the strip's own text rows. Over
    /// several rows they can be `stacked` in two lines. If not, the session name is left out there,
    /// and so is the indicator, even one of a single line: keys beside the layout are wider still.
    Own {
        stacked: bool,
    },
    /// This strip's lines of a block that the groups and the tabs share.
    Shared(Block),
    Nothing,
}

impl End {
    fn own(&self) -> bool {
        matches!(self, Self::Own { .. })
    }

    fn stacked(&self) -> bool {
        matches!(self, Self::Own { stacked: true })
    }

    fn shared(&self) -> Option<&Block> {
        match self {
            Self::Shared(block) => Some(block),
            Self::Own { .. } | Self::Nothing => None,
        }
    }
}

struct Ends {
    left: End,
    /// What the names at the left end consist of.
    heading: Heading,
    right: End,
    status: Status,
}

/// What stands beside the host name if there is room.
#[derive(Clone, Copy)]
struct Heading {
    mark: Mark,
    /// The session name, with the breadcrumb of a nested session.
    session: bool,
}

impl Heading {
    const LOCAL: Self = Self {
        mark: Mark::None,
        session: true,
    };
    /// Takes exactly the room that `LOCAL` does.
    const MARK_FOR_SESSION: Self = Self {
        mark: Mark::ForSession,
        session: true,
    };
}

/// Where the SSH mark is.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Mark {
    None,
    /// After the host name, on its line.
    AfterHost,
    /// In the columns of the session name, wherever that is shown, with as much of the name after it
    /// as fits there. A name that would leave too little to read is left out. A breadcrumb stays as it
    /// is.
    ForSession,
}

/// What a right end of its own shows.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Status {
    /// The swap layout as it is without a scroll position and in the usual input mode. What is chosen
    /// with it does not change with those.
    Steady,
    /// The widest swap layout in the displayed group, with the current keys.
    Widest,
    /// The active tab's swap layout with the current keys: the indicator, but never a scroll position.
    Mode,
    /// The current indicator.
    Indicator,
    /// The current hint, or else the indicator.
    Hint,
}

/// The tabs or groups to lay out in a row.
struct Strip<'a> {
    row: usize,
    ends: Ends,
    /// How many text rows it takes, of which there are several only beside a cutout.
    height: usize,
    /// Whether its tiles have no arrows. That is so beside a cutout, where the window stretches the
    /// rows to its height: the arrows of a tall tile look like flags.
    flat: bool,
    count: usize,
    active: usize,
    name_cap: usize,
    /// The columns the plain row keeps free beside the longest name.
    slack: usize,
    /// Draws a tile, given its index and the columns for each line of its name.
    tile: &'a dyn Fn(usize, usize) -> Tile,
    target: fn(usize) -> Target,
    plus: Target,
}

impl Strip<'_> {
    /// Draws every tile, with names this long at most, around the active one.
    fn tiles(&self, budget: usize, active: Tile) -> Vec<Tile> {
        let mut tiles: Vec<_> = (0..self.count)
            .map(|index| (self.tile)(index, budget))
            .collect();
        tiles[self.active] = active;
        tiles
    }

    /// The narrowest budget that still shows a whole name without splitting words for it, or the
    /// most there is without one.
    fn least_budget(&self, index: usize, most: usize) -> usize {
        let widest = (self.tile)(index, most);
        if widest.name != Shown::OneLine {
            // A name that wraps is already as narrow as it gets.
            return most;
        }
        // The body has a blank on both sides, and each line break can drop another one.
        let name = widest.width.saturating_sub(self.height + 1);
        (name.div_ceil(self.height).clamp(MIN_NAME_BUDGET, most)..most)
            .find(|budget| {
                let shown = (self.tile)(index, *budget).name;
                matches!(shown, Shown::OneLine | Shown::Wrapped)
            })
            .unwrap_or(most)
    }

    /// Draws every tile over several lines. If all of them fit, the names wrap only as far as they
    /// must, the longest first. Otherwise every tile is as narrow as its whole name allows, around
    /// the active one.
    fn wrapped_tiles(&self, most: usize, active: Tile, spaces: Spaces) -> Vec<Tile> {
        let least: Vec<_> = (0..self.count)
            .map(|index| self.least_budget(index, most))
            .collect();
        let tiles = |budget: usize| -> Vec<Tile> {
            let budgets = least.iter().map(|least| budget.max(*least));
            budgets
                .enumerate()
                .map(|(index, budget)| (self.tile)(index, budget))
                .collect()
        };
        let fit = |tiles: &[Tile]| spaces.hold(&tiles.iter().map(Tile::room).collect::<Vec<_>>());
        let mut narrow = tiles(MIN_NAME_BUDGET);
        if fit(&narrow) {
            // Tiles that fit are few, so this draws each only a few times.
            return (MIN_NAME_BUDGET + 1..=most)
                .rev()
                .map(tiles)
                .find(|tiles| fit(tiles))
                .unwrap_or(narrow);
        }
        narrow[self.active] = active;
        narrow
    }

    /// Gives free columns to the names in a range that are not whole on one line.
    fn lengthen(&self, tiles: &mut [Tile], range: Range<usize>, free: usize) {
        let long: Vec<_> = range
            .filter(|index| tiles[*index].name != Shown::OneLine)
            .collect();
        if long.is_empty() || free == 0 {
            return;
        }
        let used: usize = long.iter().map(|index| tiles[*index].room()).sum();
        let longer = (MIN_NAME_BUDGET..=self.name_cap).rev().find_map(|budget| {
            let longer: Vec<_> = long
                .iter()
                .map(|index| {
                    let (tile, now) = ((self.tile)(*index, budget), &tiles[*index]);
                    // With long flags, a tile that shortens its name can be the wider one.
                    let shorter = tile.name == Shown::Short && now.name != Shown::Short;
                    (!shorter && tile.room() > now.room()).then_some(tile)
                })
                .collect();
            let room = long.iter().zip(&longer).map(|(index, longer)| {
                let tile = longer.as_ref().unwrap_or(&tiles[*index]);
                tile.room()
            });
            (room.sum::<usize>() <= used + free).then_some(longer)
        });
        for (index, tile) in long.into_iter().zip(longer.into_iter().flatten()) {
            if let Some(tile) = tile {
                tiles[index] = tile;
            }
        }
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

/// Room kept on one side of the active tile, for the only marker that fits.
#[derive(Clone, Copy)]
struct Beside {
    width: usize,
    left: bool,
}

impl Sides {
    /// The least room that leaves no tile hidden without a marker.
    fn both(&self) -> usize {
        self.left.width() + self.right.width()
    }

    /// The widths of the active tile and what stands beside it: both sides, or only one marker.
    fn around(&self, active_tile: usize, marker: Option<Beside>) -> [usize; 3] {
        match marker {
            None => [self.left.width(), active_tile, self.right.width()],
            Some(Beside { width, left: true }) => [width, active_tile, 0],
            Some(Beside { width, left: false }) => [0, active_tile, width],
        }
    }

    /// The markers of the sides with tiles, the narrower one first.
    fn markers(&self) -> impl Iterator<Item = Beside> {
        let left = Beside {
            width: self.left.marker,
            left: true,
        };
        let right = Beside {
            width: self.right.marker,
            left: false,
        };
        let markers = if left.width <= right.width {
            [left, right]
        } else {
            [right, left]
        };
        markers.into_iter().filter(|marker| marker.width > 0)
    }

    /// The only marker that stands beside the active tile when both do not fit. Beside a cutout the
    /// wider one can fit where the narrower one does not.
    fn one_marker(&self, active_tile: usize, spaces: Spaces) -> Option<Beside> {
        self.markers()
            .find(|marker| spaces.hold(&self.around(active_tile, Some(*marker))))
    }

    /// The least room that shows whether tiles are hidden, or none if the active tile leaves too
    /// little for it.
    fn least_beside(&self, active_tile: usize, spaces: Spaces) -> Beside {
        let least = self.markers().next().map(|marker| Beside {
            width: marker.width.min(self.both()),
            ..marker
        });
        least
            .filter(|least| spaces.hold(&self.around(active_tile, Some(*least))))
            .or_else(|| self.one_marker(active_tile, spaces))
            .unwrap_or(Beside {
                width: 0,
                left: true,
            })
    }
}

/// The tiles to draw, and whether a marker stands for the hidden ones on each side.
#[derive(Clone)]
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
    /// The highlighted target and the client that pointed at it last. Every client sees it.
    hovered: Option<Target>,
    hovered_by: Viewer,
    /// Shared bars can receive different focus orders for the same active tab.
    focus_history: BTreeMap<Viewer, Vec<(usize, TabPosition)>>,
    /// The clients that reached the session over SSH. A shared bar has one mode for all its clients,
    /// so that cannot hold it.
    over_ssh: BTreeSet<Viewer>,
    /// What each client was shown last. Clients can have bars of different widths.
    regions: BTreeMap<Viewer, Vec<Region>>,
}

/// A client attachment: its ID and generation.
pub(crate) type Viewer = (u32, Option<String>);

pub(crate) fn viewer(actor: &Actor) -> Viewer {
    (actor.id, actor.generation.clone())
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
            Event::TabUpdate(tabs) => self.tabs_changed(viewer(host.actor()), tabs),
            Event::ModeUpdate(mode) => self.mode_changed(viewer(host.actor()), mode),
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

    fn render(&mut self, rows: usize, columns: usize, host: &mut Host<'_>) -> String {
        let viewer = viewer(host.actor());
        let group_row = self.group_row_visible(rows);
        let mut frame = self.frame(&viewer, group_row, rows, columns);
        let shown = self.regions.get(&viewer);
        // A bar the pointer is not over can be too narrow for the target, or not drawn yet.
        // That says nothing about the bar it is over.
        if let Some(target) = self.hovered
            && (self.mode.capabilities.arrow_fonts
                || (self.hovered_by == viewer
                    && !frame.regions.iter().any(|region| {
                        region.target == target && shown.is_some_and(|shown| shown.contains(region))
                    })))
        {
            self.hovered = None;
            frame = self.frame(&viewer, group_row, rows, columns);
        }
        self.regions.insert(viewer, frame.regions);
        frame.output
    }

    fn retire_client(&mut self, actor: Actor) {
        let viewer = viewer(&actor);
        self.focus_history.remove(&viewer);
        self.over_ssh.remove(&viewer);
        self.regions.remove(&viewer);
        if self.hovered_by == viewer {
            self.hovered = None;
        }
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
            hovered_by: Viewer::default(),
            focus_history: BTreeMap::new(),
            over_ssh: BTreeSet::new(),
            regions: BTreeMap::new(),
        }
    }

    fn groups_enabled(&self) -> bool {
        self.mode.tab_groups != Some(false)
    }

    fn group_row_visible(&self, rows: usize) -> bool {
        self.groups_enabled() && rows > 1 && self.groups.len() > 1
    }

    fn mode_changed(&mut self, viewer: Viewer, mut mode: ModeInfo) -> bool {
        let reconnected = if mode.over_ssh.take() == Some(true) {
            self.over_ssh.insert(viewer)
        } else {
            self.over_ssh.remove(&viewer)
        };
        if mode.keybinds.is_empty() {
            mode.keybinds = self.keybinds.clone();
        } else {
            self.keybinds = mode.keybinds.clone();
        }
        if self.mode == mode {
            return reconnected;
        }
        let regroup = self.mode.tab_groups != mode.tab_groups;
        self.mode = mode;
        if regroup {
            self.show_tabs();
        }
        true
    }

    /// Keeps the last valid tabs if none is active, as happens while a client changes tabs.
    fn tabs_changed(&mut self, viewer: Viewer, mut tabs: Vec<TabInfo>) -> bool {
        if !tabs.iter().any(|tab| tab.active) {
            return false;
        }
        let mut history: Vec<_> = tabs
            .iter_mut()
            .filter_map(|tab| Some((tab.focus_history_rank.take()?, tab.position)))
            .collect();
        history.sort_unstable();
        let previous = self.focus_history.entry(viewer).or_default();
        let moved = *previous != history && self.mode.top_cutout.is_some();
        *previous = history;
        if self.all_tabs == tabs {
            return moved;
        }
        self.all_tabs = tabs;
        self.show_tabs() || moved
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
        let viewer = viewer(host.actor());
        let at = |row: isize, column| self.target_at(&viewer, row, column);
        match mouse {
            Mouse::Hover(row, column) => {
                self.hovered = at(row, column).filter(|target| {
                    !self.mode.capabilities.arrow_fonts && *target != Target::HostSession
                });
                self.hovered_by = viewer;
                return self.hovered != previous;
            },
            Mouse::LeftClick(row, column) => {
                if let Some(target) = at(row, column) {
                    self.activate(target, host);
                    // The palette that this opens takes the motion events, so none would end the
                    // hover once the pointer leaves the name.
                    if target == Target::HostName
                        && self.hovered == Some(target)
                        && self.hovered_by == viewer
                    {
                        self.hovered = None;
                    }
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

    fn target_at(&self, viewer: &Viewer, row: isize, column: usize) -> Option<Target> {
        let row = usize::try_from(row).ok()?;
        self.regions
            .get(viewer)?
            .iter()
            .find(|region| region.row == row && region.columns.contains(&column))
            .map(|region| region.target)
            // The active tab has nothing to do.
            .filter(|target| *target != Target::Tab(self.active))
    }

    fn activate(&self, target: Target, host: &mut Host<'_>) {
        let command = match target {
            Target::Tab(index) => return self.switch_to_tab(index + 1, host),
            Target::HostName => PluginCommand::RunAction(Action::OpenSessions, BTreeMap::new()),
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

    fn frame(&self, viewer: &Viewer, group_row: bool, rows: usize, columns: usize) -> Frame {
        if self.tabs.is_empty() {
            return Frame::default();
        }
        // The last column stays free.
        let cols = columns.saturating_sub(1);
        let mut frame = Frame::default();
        let gap = self.mode.top_cutout.and_then(|gap| gap.within(0, cols));
        let cutout_rows = gap.map_or(0, |gap| gap.rows.min(rows));
        let layout = |heading, status| {
            if group_row {
                self.group_and_tab_rows(viewer, cutout_rows, cols, gap, heading, status)
            } else {
                self.only_tab_row(viewer, cutout_rows.max(1), cols, gap, heading, status)
            }
        };
        let heading = if self.over_ssh.contains(viewer) {
            marked_heading(layout)
        } else {
            Heading::LOCAL
        };
        for (index, row) in layout(heading, Status::Hint).into_iter().enumerate() {
            if index > 0 {
                frame.output.push_str("\r\n");
            }
            self.draw(&mut frame, row);
        }
        frame
    }

    /// Lays out the tabs without a group row. Over several text rows, first the swap layout and then
    /// the session name are left out if that shows every tab.
    fn only_tab_row(
        &self,
        viewer: &Viewer,
        height: usize,
        cols: usize,
        gap: Option<CutoutColumns>,
        heading: Heading,
        status: Status,
    ) -> Vec<Row> {
        let layout = |(names, swap), status| {
            let ends = Ends {
                left: End::Own { stacked: names },
                heading,
                right: End::Own { stacked: swap },
                status,
            };
            Some(vec![self.tab_row(viewer, 0, height, cols, gap, ends)?])
        };
        // A swap layout without keys can give way even though it has only one line.
        let names = height > 1 && heading.session && !self.session_label(heading).is_empty();
        let swap = height > 1 && self.widest_swap_layout_name().is_some();
        let stacked = [(true, true), (true, false), (false, true), (false, false)]
            .into_iter()
            .filter(|stacked| (stacked.0 || names) && (stacked.1 || swap));
        // The current hint does not change which ends these are, so that it does not move the names, or
        // the tabs across the cutout, and back.
        let without_hint = match status {
            Status::Hint => Status::Indicator,
            status => status,
        };
        self.most_whole(cols, stacked, |ends| layout(ends, without_hint))
            .and_then(|(ends, rows)| match self.hint {
                Some(_) if status == Status::Hint => layout(ends, status),
                _ => Some(rows),
            })
            .unwrap_or_default()
    }

    /// Lays out the rows with the first of these ends that shows every tab and group, or else every
    /// tab, or else the first that fits. Returns those ends too.
    fn most_whole<T: Copy>(
        &self,
        cols: usize,
        ends: impl IntoIterator<Item = T>,
        layout: impl Fn(T) -> Option<Vec<Row>>,
    ) -> Option<(T, Vec<Row>)> {
        let mut best: Option<(usize, T, Vec<Row>)> = None;
        for ends in ends {
            let Some(rows) = layout(ends) else {
                continue;
            };
            // The tabs are in the last row.
            let whole = rows.iter().rev().take_while(|row| row.whole()).count();
            // With this many tabs some are always hidden.
            let last = whole == rows.len() || self.tabs.len() > cols;
            if best.as_ref().is_none_or(|(most, ..)| whole > *most) {
                best = Some((whole, ends, rows));
            }
            if last {
                break;
            }
        }
        best.map(|(_, ends, rows)| (ends, rows))
    }

    /// Lays out the groups and the tabs under them. If a cutout crosses both, the names and the swap
    /// layout with its keys take the ends of both. The swap layout gives way first, and then the
    /// names, if one of the two rows is too short or if that shows every tab. What gives way goes on
    /// one line beside the groups.
    ///
    /// A hint, the scroll position or a layout without keys has one line, which is beside the groups.
    /// The tabs still leave the swap layout's columns free then, so that they do not move.
    fn group_and_tab_rows(
        &self,
        viewer: &Viewer,
        cutout_rows: usize,
        cols: usize,
        gap: Option<CutoutColumns>,
        heading: Heading,
        status: Status,
    ) -> Vec<Row> {
        // The groups take the first of the cutout's rows, and the tabs the others.
        let height = cutout_rows.saturating_sub(1);
        let tab_gap = gap.filter(|_| height > 0);
        let ends = |rows: Range<usize>, names: Option<&Block>, swap: Option<&Block>, status| {
            let end = |shared: Option<&Block>| match shared {
                Some(block) => End::Shared(block.part(rows.clone())),
                None if rows.start == 0 => End::Own { stacked: false },
                None => End::Nothing,
            };
            Ends {
                left: end(names),
                heading,
                right: end(swap),
                status,
            }
        };
        let groups = |names: Option<&Block>, swap: Option<&Block>, status| {
            self.group_row(cols, gap, ends(0..1, names, swap, status))
        };
        let tabs = |names: Option<&Block>, swap: Option<&Block>| {
            let ends = ends(1..cutout_rows, names, swap, Status::Steady);
            self.tab_row(viewer, 1, height.max(1), cols, tab_gap, ends)
        };
        if height == 0 {
            let rows = [groups(None, None, status), tabs(None, None)];
            return rows.into_iter().flatten().collect();
        }

        let shared = |status| {
            let block = self.indicator(cutout_rows, status);
            block.filter(|block| block.lines.len() > 1)
        };
        let names = self.names(cutout_rows, heading);
        let names = names.as_ref();
        let steady = shared(Status::Steady);
        // Without a session name, the host name is beside the groups only. The swap layout also gives
        // way if that leaves more of the host name.
        let keeps_host = |rows: &[Row]| {
            let shown = rows.first().map_or(0, |groups| groups.names);
            names.is_some()
                || shown >= self.host_line(heading).len
                || groups(None, None, Status::Steady).is_none_or(|without| shown >= without.names)
        };
        let choices = [
            steady.as_ref().map(|swap| (names, Some(swap))),
            Some((names, None)),
            names.and(Some((None, None))),
        ];
        let best = self.most_whole(cols, choices.into_iter().flatten(), |(names, swap)| {
            let rows = vec![groups(names, swap, Status::Steady)?, tabs(names, swap)?];
            (swap.is_none() || keeps_host(&rows)).then_some(rows)
        });
        let Some(((names, reserved), rows)) = best else {
            return vec![];
        };
        if status == Status::Steady {
            return rows;
        }
        let with_status = || {
            let one_line = groups(names, None, status)?;
            let Some(reserved) = reserved else {
                return Some(vec![one_line, tabs(names, None)?]);
            };
            // In another input mode the keys can be wider. They are on one line then too.
            let swap = shared(status)
                .filter(|swap| !one_line.hinted && swap.room() <= reserved.room())
                .map(|swap| {
                    let lines = swap.lines.into_iter();
                    let widen = |line| center(line, reserved.cols(), self.background());
                    Block::new(lines.map(widen).collect())
                });
            Some(match &swap {
                Some(swap) => vec![groups(names, Some(swap), status)?, tabs(names, Some(swap))?],
                None => {
                    let blank = Block::new(vec![self.padding(reserved.room()); cutout_rows]);
                    vec![one_line, tabs(names, Some(&blank))?]
                },
            })
        };
        with_status().unwrap_or(rows)
    }

    fn draw(&self, frame: &mut Frame, row: Row) {
        let middle = middle(1, row.height);
        for line in 0..row.height {
            if line > 0 {
                frame.output.push_str("\r\n");
            }
            let mut cursor = 0;
            for part in &row.parts {
                // A native window can show a single line between two rows, so it takes all of them.
                if let Some(target) = part.target {
                    frame.regions.push(Region {
                        row: row.index + line,
                        columns: part.start..part.start + part.block.cols(),
                        target,
                    });
                }
                let shown = match part.block.lines.as_slice() {
                    [only] => (line == middle).then_some(only),
                    lines => lines.get(line),
                };
                let Some(shown) = shown else {
                    continue;
                };
                if part.start > cursor {
                    frame
                        .output
                        .push_str(&self.padding(part.start - cursor).ansi);
                }
                frame.output.push_str(&shown.ansi);
                cursor = part.start + shown.cols;
                for link in part.block.links.iter().filter(|link| link.row == line) {
                    let Range { start, end } = link.columns;
                    frame.regions.push(Region {
                        row: row.index + line,
                        columns: part.start + start..part.start + end,
                        target: link.target,
                    });
                }
            }
            frame.output.push_str(&self.fill().ansi);
        }
    }

    fn padding(&self, count: usize) -> Line {
        let background = self.background();
        paint(&" ".repeat(count), Some(background), background, "")
    }

    fn group_row(&self, cols: usize, gap: Option<CutoutColumns>, ends: Ends) -> Option<Row> {
        let flat = gap.is_some();
        let strip = Strip {
            row: 0,
            ends,
            // With a tab row under it, the group row has no more than one.
            height: 1,
            flat,
            count: self.groups.len(),
            active: self
                .groups
                .iter()
                .position(|group| group.id == self.focused_group)
                .unwrap_or(0),
            name_cap: GROUP_NAME_CAP,
            slack: 2 * self.edge_width(flat) + 3,
            tile: &|index, budget| self.group_tile(index, &self.groups[index], budget, flat),
            target: Target::Group,
            plus: Target::NewGroup,
        };
        self.row(&strip, cols, gap)
    }

    fn tab_row(
        &self,
        viewer: &Viewer,
        index: usize,
        height: usize,
        cols: usize,
        gap: Option<CutoutColumns>,
        ends: Ends,
    ) -> Option<Row> {
        let flat = gap.is_some();
        let strip = Strip {
            row: index,
            ends,
            height,
            flat,
            count: self.tabs.len(),
            active: self.active,
            name_cap: self.name_cap,
            slack: 4 * self.edge_width(flat) + 5,
            tile: &|tab, budget| {
                self.tab_tile(tab, TabWidth::NameBudget(budget), height, flat, index > 0)
            },
            target: Target::Tab,
            plus: Target::NewTab,
        };
        if let Some(gap) = gap {
            let row = self.notch_tabs(viewer, &strip, cols, gap);
            // Try moving the shared ends to the group row before using the compact layout.
            if row.is_some()
                || strip.ends.left.shared().is_some()
                || strip.ends.right.shared().is_some()
            {
                return row;
            }
        }
        // Keep the compact layout when the controls and minimum tab widths cannot fit.
        self.row(&strip, cols, gap)
    }

    /// Each tab has its own bar instance. Replay this group's focus history so even a newly
    /// activated bar knows which tabs were visible before the switch.
    fn notch_range(
        &self,
        viewer: &Viewer,
        strip: &Strip,
        spaces: Spaces,
    ) -> Option<(Range<usize>, Spaces)> {
        // Beside a notch the left side has room for a tab. Tall rows without one have no left side.
        let one_side = spaces.left == 0;
        let from = |start| {
            let left = spaces.reserve(one_side, self.marker_width(strip, start, true))?;
            let mut end = strip.count.min(start + left.capacity());
            // A narrower range can add a digit to the right marker.
            loop {
                let after = self.marker_width(strip, strip.count - end, false);
                let available = left.reserve(true, after)?;
                let fit = start + available.capacity();
                if end <= fit {
                    return (end > start).then_some((start..end, available));
                }
                end = fit;
            }
        };
        let mut shown = from(0)?;
        if shown.0.end == strip.count {
            return Some(shown);
        }
        // TabUpdate is in position order. Positions outside the current group have no match.
        let history = self.focus_history.get(viewer).into_iter().flatten();
        let order = history.filter_map(|(_, position)| {
            self.tabs
                .binary_search_by_key(position, |tab| tab.position)
                .ok()
        });
        for index in order.chain([strip.active]) {
            if index < shown.0.start {
                shown = from(index)?;
            } else if index >= shown.0.end {
                // Start with the earliest possible window. Each marker costs at most one tab.
                let first = (index + 1).saturating_sub(spaces.capacity());
                shown = (first..=index)
                    .filter_map(from)
                    .find(|(range, _)| range.contains(&index))?;
            }
        }
        Some(shown)
    }

    /// Reserve the ends and markers before measuring any titles.
    fn notch_tabs(
        &self,
        viewer: &Viewer,
        strip: &Strip,
        cols: usize,
        gap: CutoutColumns,
    ) -> Option<Row> {
        let mut row = Row::new(strip);
        let one_side = gap.hides_nothing();
        let button = self.button(strip, strip.count).cols();
        let limit = if one_side {
            cols.checked_sub(button)?
        } else {
            gap.start
        };
        if let Some(names) = strip.ends.left.shared() {
            row.push(names.clone(), None);
            row.marked = strip.ends.heading.mark == Mark::AfterHost;
        } else if strip.ends.left.own() {
            if self.host_line(strip.ends.heading).room() + MIN_TAB_WIDTH > limit {
                return None;
            }
            let names = (strip.height > 1 && strip.ends.left.stacked())
                .then(|| self.names(strip.height, strip.ends.heading))
                .flatten();
            self.prefix(&mut row, limit, strip.ends.heading, names.as_ref(), &|_| {
                MIN_TAB_WIDTH
            });
        }
        row.names = row.len;
        if limit.checked_sub(row.cols)? < MIN_TAB_WIDTH {
            return None;
        }
        let (left, start) = if one_side {
            (0, row.cols)
        } else {
            (gap.start - row.cols, gap.end)
        };
        let right = cols.checked_sub(start + button)?;
        let spaces = Spaces { left, right };
        // Whether a tab needs some of the right side.
        let tab_on_right = one_side || strip.count > 1;
        let (mut status, reserved) = if strip.ends.right.own() {
            let budget = if tab_on_right {
                right.saturating_sub(MIN_TAB_WIDTH)
            } else {
                right
            };
            let hint = (strip.ends.status == Status::Hint)
                .then(|| self.hint(budget, true))
                .flatten()
                .filter(|hint| hint.room() <= budget);
            row.hinted = hint.is_some();
            if let Some(hint) = hint {
                (Some(Block::from(hint)), 0)
            } else if strip.height == 1 || strip.ends.right.stacked() {
                self.notch_indicator(strip.height, spaces, strip.ends.status)
            } else {
                (None, 0)
            }
        } else {
            (strip.ends.right.shared().cloned(), 0)
        };
        let width = reserved.max(status.as_ref().map_or(0, Block::cols));
        let mut spaces = spaces.reserve(true, width)?;
        if strip.ends.right.shared().is_some() && tab_on_right && spaces.right < MIN_TAB_WIDTH {
            return None;
        }
        let (range, free) = self.notch_range(viewer, strip, spaces).or_else(|| {
            // Overflow controls take priority over an optional indicator.
            if reserved == 0 {
                return None;
            }
            status = None;
            spaces.right = right;
            self.notch_range(viewer, strip, spaces)
        })?;
        row.visible = Visible {
            tiles: range.clone(),
            left_marker: range.start > 0,
            right_marker: range.end < strip.count,
        };
        let middle = range.start + free.tabs_on_left(range.len());
        if range.start > 0 {
            let marker = self.marker(range.start, true, strip, range.start - 1);
            row.target(marker.block(), Target::Tab(range.start - 1));
        }
        for (indices, width) in [
            (range.start..middle, free.left),
            (middle..range.end, free.right),
        ] {
            let count = indices.len();
            for (offset, index) in indices.enumerate() {
                let cols = width / count + usize::from(offset < width % count);
                let mut tile =
                    self.tab_tile(index, TabWidth::Button(cols), strip.height, true, false);
                tile.width = cols;
                row.target(tile.block(), Target::Tab(index));
            }
            row.cols = row.cols.max(gap.end);
        }
        if range.end < strip.count {
            let marker = self.marker(strip.count - range.end, false, strip, range.end);
            row.target(marker.block(), Target::Tab(range.end));
        }
        let place = range.end + usize::from(range.end < strip.count);
        row.place(
            self.button(strip, place),
            Some(strip.plus),
            start + spaces.right,
        );
        if let Some(status) = status {
            let start = cols - status.cols();
            row.place(status, None, start);
        }
        Some(row)
    }

    /// Lays a strip out, or returns nothing if its shared ends leave it too little room.
    fn row(&self, strip: &Strip, cols: usize, gap: Option<CutoutColumns>) -> Option<Row> {
        let sides = self.sides(strip, &|index| (strip.tile)(index, strip.name_cap).room());
        if let Some(gap) = gap {
            return self.split_row(strip, &sides, cols, gap);
        }
        let mut row = Row::new(strip);
        let active_tile = |budget| (strip.tile)(strip.active, budget);
        let whole = Spaces {
            left: cols,
            right: 0,
        };
        let marker = sides.least_beside(active_tile(SHORTEST_NAME).room(), whole);
        if strip.ends.left.own() {
            let limit = cols.saturating_sub(marker.width);
            self.prefix(&mut row, limit, strip.ends.heading, None, &|budget| {
                active_tile(budget).room()
            });
        }
        let room = cols.saturating_sub(row.room());
        let budget = room
            .saturating_sub(strip.slack)
            .clamp(MIN_NAME_BUDGET, strip.name_cap);
        let spaces = Spaces {
            left: room,
            right: 0,
        };
        let active = fit(&active_tile, budget, spaces, &sides, marker);
        Some(self.finish(row, strip, strip.tiles(budget, active), cols))
    }

    /// Lays a row out around a cutout. The controls stay at the right edge, and the tabs on each
    /// side widen to fill it. Shared ends must leave room for the active tile, a marker on each side
    /// of it and the button.
    fn split_row(
        &self,
        strip: &Strip,
        sides: &Sides,
        cols: usize,
        gap: CutoutColumns,
    ) -> Option<Row> {
        let edge = cols;
        let (shared_left, shared_right) = (strip.ends.left.shared(), strip.ends.right.shared());
        let cols = cols
            .checked_sub(shared_right.map_or(0, Block::room))
            .filter(|cols| *cols >= gap.end)?;
        let whole = Spaces {
            left: gap.start,
            right: cols - gap.end,
        };
        let active_tile = |budget| (strip.tile)(strip.active, budget);
        // Over several rows, a name above its flags can take less room than a shorter one beside
        // them.
        let most = if strip.height > 1 {
            strip.name_cap
        } else {
            SHORTEST_NAME
        };
        let shortest = (SHORTEST_NAME..=most)
            .map(|budget| active_tile(budget).room())
            .min()
            .unwrap_or(0);
        let marker = sides.least_beside(shortest, whole);
        let button_room = self.button(strip, strip.count).room();
        let on_right = whole.right >= button_room;
        // Two tiles can straddle the gap where their single marker cannot fit.
        let all = std::cell::OnceCell::new();
        let spare_with_all = |spaces: Spaces| {
            if strip.count > spaces.left + spaces.right {
                return None;
            }
            let widths = all.get_or_init(|| {
                (0..strip.count)
                    .map(|index| (strip.tile)(index, strip.name_cap).room())
                    .collect::<Vec<_>>()
            });
            spaces.spare(on_right, widths)
        };
        // The names in front can waste room beside the cutout, or leave too little on both sides.
        // At first, names that go past it must leave room for the button.
        let both = whole.left + whole.right;
        let usual = active_tile(MIN_NAME_BUDGET).room();
        // Two lines of names go past the cutout only where the host name does so by itself.
        let names = Some(strip.height)
            .filter(|height| strip.ends.left.stacked() && *height > 1)
            .and_then(|height| self.names(height, strip.ends.heading))
            .filter(|names| {
                names.cols() <= gap.start || self.host_line(strip.ends.heading).cols > gap.start
            });
        let beside_own_names = || {
            [
                (both, usual, true),
                (whole.widest(), usual, true),
                (both, usual, false),
                (whole.widest(), usual, false),
                (both, shortest, false),
                (whole.widest(), shortest, false),
            ]
            .into_iter()
            // The session name goes before the host name gets any shorter.
            .flat_map(|limits| [(limits, true), (limits, false)])
            .find_map(|((limit, active, with_button), session)| {
                let mut row = Row::new(strip);
                if strip.ends.left.own() {
                    let limit = limit.saturating_sub(marker.width);
                    let heading = Heading {
                        session: session && strip.ends.heading.session,
                        ..strip.ends.heading
                    };
                    self.prefix(&mut row, limit, heading, names.as_ref(), &|budget| {
                        active_tile(budget).room()
                    });
                }
                row.flow(gap);
                let spaces = Spaces {
                    left: gap.start.saturating_sub(row.cols),
                    right: cols.checked_sub(row.cols.max(gap.end))?,
                };
                let (available, beside) = if with_button && row.cols > gap.start {
                    (spaces.reserve(on_right, button_room)?, None)
                } else {
                    (spaces, Some(marker))
                };
                let fits = available.hold(&sides.around(active, beside))
                    || spare_with_all(available).is_some();
                fits.then_some((row, spaces))
            })
            .unwrap_or_else(|| (Row::new(strip), whole))
        };
        let (mut row, spaces) = if let Some(names) = shared_left {
            let mut row = Row::new(strip);
            row.push(names.clone(), None);
            row.marked = strip.ends.heading.mark == Mark::AfterHost;
            (row, whole.reserve(gap.hides_nothing(), names.room())?)
        } else {
            beside_own_names()
        };
        if shared_left.or(shared_right).is_some() {
            let available = spaces.reserve(on_right, button_room)?;
            let fits =
                available.hold(&sides.around(usual, None)) || spare_with_all(available).is_some();
            if !fits || (shared_right.is_some() && !on_right) {
                return None;
            }
        }
        row.names = row.len;

        // Shorten the active name for the usual controls, but not for a hint, which soon goes.
        let own_status = strip.ends.right.own();
        let indicator = (own_status && (strip.height == 1 || strip.ends.right.stacked()))
            .then(|| self.indicator(strip.height, strip.ends.status))
            .flatten();
        let indicator_width = indicator.as_ref().map_or(0, Block::room);
        let beside_controls = [button_room + indicator_width, button_room]
            .into_iter()
            .filter_map(|width| spaces.reserve(on_right, width))
            .find(|spaces| spaces.hold(&sides.around(usual, None)));
        // A name that can wrap needs only its narrowest whole form for now.
        let budget = if strip.height > 1 {
            strip.least_budget(strip.active, strip.name_cap)
        } else {
            strip.name_cap
        };
        let (active, spare) = if beside_controls.is_none()
            && let Some(spare) = spare_with_all(spaces)
        {
            (active_tile(strip.name_cap), Some(spare))
        } else {
            let active = fit(
                &active_tile,
                budget,
                beside_controls.unwrap_or(spaces),
                sides,
                marker,
            );
            let spare = spaces.spare(on_right, &sides.around(active.room(), None));
            (active, spare)
        };
        let status = spare.and_then(|spare| {
            let widest = |room| {
                self.hint(room, true)
                    .filter(|_| own_status && strip.ends.status == Status::Hint)
                    .map(|hint| (hint.into(), true))
                    .into_iter()
                    .chain(indicator.clone().map(|indicator| (indicator, false)))
                    .find(|(status, _): &(Block, bool)| status.room() <= room)
            };
            spare
                .checked_sub(button_room)
                .and_then(widest)
                .or_else(|| widest(spare))
        });
        row.hinted = status.as_ref().is_some_and(|(_, hint)| *hint);
        let status_width = status.as_ref().map_or(0, |(status, _)| status.room());
        let with_button = spare.is_some_and(|spare| status_width + button_room <= spare);
        let width = status_width + if with_button { button_room } else { 0 };
        // The controls fit in the spare room, so there is always room to reserve.
        let spaces = spaces.reserve(on_right, width).unwrap_or(spaces);

        let budget = spaces
            .widest()
            .saturating_sub(2 * self.edge_width(strip.flat) + 2)
            .clamp(MIN_NAME_BUDGET, strip.name_cap);
        let mut tiles = if strip.height > 1 {
            strip.wrapped_tiles(budget, active, spaces)
        } else {
            strip.tiles(budget, active)
        };
        let sides = self.sides(strip, &|index| tiles[index].room());
        let visible = self.visible(strip, &tiles, &sides, spaces);
        let visible = self.use_both_sides(strip, &mut tiles, visible, spaces);
        row.visible = visible.clone();

        let (on_left, left, right) = spaces.split(&self.widths(strip, &tiles, &visible));
        if strip.height > 1 {
            let Range { start, end } = visible.tiles;
            let middle = start + self.tabs_beside(strip, &tiles, &visible, spaces).0;
            let free = [
                (start..middle, spaces.left.saturating_sub(left)),
                (middle..end, spaces.right.saturating_sub(right)),
            ];
            for (tabs, free) in free {
                strip.lengthen(&mut tiles, tabs, free);
            }
        }
        let mut left = self.shown(strip, tiles, visible);
        let right = left.split_off(on_left);
        // The button differs from the tab or marker before it.
        let before = if on_right { right.last() } else { left.last() };
        let place = match before {
            Some((_, Target::Tab(index) | Target::Group(index), _)) => index + 1,
            _ => strip.count,
        };
        let controls: Vec<_> = with_button
            .then(|| (self.button(strip, place), Some(strip.plus)))
            .into_iter()
            .chain(status.map(|(status, _)| (status, None)))
            .collect();
        let width: usize = controls.iter().map(|(block, _)| block.cols()).sum();
        let (left_width, right_width) = if on_right { (0, width) } else { (width, 0) };
        let (left_end, right_end) = (gap.start.saturating_sub(left_width), cols - right_width);
        let (left_controls, right_controls) = if on_right {
            (vec![], controls)
        } else {
            (controls, vec![])
        };
        for (tiles, end, controls) in [
            (left, left_end, left_controls),
            (right, right_end, right_controls),
        ] {
            self.stretch(&mut row, tiles, end);
            let mut start = end;
            for (block, target) in controls {
                let next = start + block.cols();
                row.place(block, target, start);
                start = next;
            }
            row.cols = row.cols.max(gap.end);
        }
        if let Some(block) = shared_right {
            row.place(block.clone(), None, edge - block.cols());
        }
        Some(row)
    }

    /// Shortens up to a tab for each side if that puts tabs on both sides of a cutout instead of
    /// one, or at least another one on a right side that would be empty.
    fn use_both_sides(
        &self,
        strip: &Strip,
        tiles: &mut [Tile],
        visible: Visible,
        spaces: Spaces,
    ) -> Visible {
        let Range { start, end } = visible.tiles;
        if visible.left_marker != (start > 0) || visible.right_marker != (end < tiles.len()) {
            // Not even the markers fit.
            return visible;
        }
        let mut long = vec![];
        let mut shared = visible.clone();
        for _ in 0..2 {
            let Some((index, room, shown, grow)) = self.empty_side(strip, tiles, &shared, spaces)
            else {
                break;
            };
            let Some(short) = (MIN_NAME_BUDGET..=strip.name_cap)
                .rev()
                .map(|budget| (strip.tile)(index, budget))
                .find(|tile| tile.room() <= room)
            else {
                break;
            };
            long.push((index, std::mem::replace(&mut tiles[index], short)));
            shared = self.grow(strip, tiles, shown, spaces, grow);
        }
        let (on_left, on_right) = self.tabs_beside(strip, tiles, &shared, spaces);
        let more = shared.tiles.len() > visible.tiles.len();
        if on_right > 0 && (on_left > 0 || more) && spaces.hold(&self.widths(strip, tiles, &shared))
        {
            return shared;
        }
        for (index, tile) in long.into_iter().rev() {
            tiles[index] = tile;
        }
        visible
    }

    /// How many of the visible tabs go on each side of a cutout.
    fn tabs_beside(
        &self,
        strip: &Strip,
        tiles: &[Tile],
        visible: &Visible,
        spaces: Spaces,
    ) -> (usize, usize) {
        let (count, _, _) = spaces.split(&self.widths(strip, tiles, visible));
        let count = count
            .saturating_sub(usize::from(visible.left_marker))
            .min(visible.tiles.len());
        (count, visible.tiles.len() - count)
    }

    /// The tab to shorten for the side that has none, if any: its index and room, the tabs to show
    /// with it, and the ends that can grow afterwards.
    #[expect(clippy::type_complexity, reason = "one caller takes it apart at once")]
    fn empty_side(
        &self,
        strip: &Strip,
        tiles: &[Tile],
        visible: &Visible,
        spaces: Spaces,
    ) -> Option<(usize, usize, Range<usize>, (bool, bool))> {
        let Range { start, end } = visible.tiles;
        let hidden = tiles.len() - end;
        match self.tabs_beside(strip, tiles, visible, spaces) {
            (0, _) if start > 0 => {
                let marker = self.marker_width(strip, start - 1, true);
                let room = spaces.left.saturating_sub(marker);
                Some((start - 1, room, start - 1..end, (false, true)))
            },
            (0, _) => Some((start, spaces.left, start..end, (false, true))),
            (_, 0) if hidden > 0 => {
                let marker = self.marker_width(strip, hidden - 1, false);
                let room = spaces.right.saturating_sub(marker);
                Some((end, room, start..end + 1, (false, true)))
            },
            (_, 0) if start > 0 && tiles[end - 1].room() > spaces.right => {
                Some((end - 1, spaces.right, start..end, (true, false)))
            },
            // The last tab can already move right, so the one before the visible ones is too long.
            (_, 0) if start > 0 => {
                let marker = self.marker_width(strip, start - 1, true);
                let (mut kept, mut moved) = (0, 0);
                for tile in tiles[start..end].iter().rev() {
                    if kept > 0 || moved + tile.room() > spaces.right {
                        kept += tile.room();
                    } else {
                        moved += tile.room();
                    }
                }
                let left = spaces.left.saturating_sub(marker + kept);
                let shortest = (strip.tile)(start - 1, MIN_NAME_BUDGET).room();
                let room = if left >= shortest {
                    left
                } else {
                    // Not even its shortest name fits there, so it goes right with the others.
                    spaces.right.saturating_sub(kept + moved)
                };
                Some((start - 1, room, start - 1..end, (true, false)))
            },
            _ => None,
        }
    }

    /// Adds the tiles on one side of a cutout. The tabs widen to end at a column. A
    /// marker without tabs stays as it is.
    fn stretch(&self, row: &mut Row, mut tiles: Vec<(Tile, Target, bool)>, end: usize) {
        let used: usize = tiles.iter().map(|(tile, ..)| tile.cols()).sum();
        let free = end.saturating_sub(row.cols + used);
        let tabs = tiles.iter().filter(|(.., tab)| *tab).count();
        let widths = (0..tabs).map(|index| free / tabs + usize::from(index < free % tabs));
        for ((tile, ..), width) in tiles.iter_mut().filter(|(.., tab)| *tab).zip(widths) {
            tile.widen(width);
        }
        for (tile, target, _) in tiles {
            row.target(tile.block(), target);
        }
    }

    /// The visible tiles and markers with their targets, and whether each is a tab or group.
    fn shown(
        &self,
        strip: &Strip,
        tiles: Vec<Tile>,
        visible: Visible,
    ) -> Vec<(Tile, Target, bool)> {
        let target = strip.target;
        let Range { start, end } = visible.tiles;
        let hidden = tiles.len() - end;
        let mut shown = vec![];
        if visible.left_marker {
            let marker = self.marker(start, true, strip, start - 1);
            shown.push((marker, target(start - 1), false));
        }
        let tabs = tiles.into_iter().enumerate().take(end).skip(start);
        shown.extend(tabs.map(|(index, tile)| (tile, target(index), true)));
        if visible.right_marker {
            let marker = self.marker(hidden, false, strip, end);
            shown.push((marker, target(end), false));
        }
        shown
    }

    /// The room each visible tile and marker takes.
    fn widths(&self, strip: &Strip, tiles: &[Tile], visible: &Visible) -> Vec<usize> {
        let Range { start, end } = visible.tiles;
        let before = visible
            .left_marker
            .then(|| self.marker_width(strip, start, true));
        let after = visible
            .right_marker
            .then(|| self.marker_width(strip, tiles.len() - end, false));
        before
            .into_iter()
            .chain(tiles[start..end].iter().map(Tile::room))
            .chain(after)
            .collect()
    }

    /// Adds the visible tiles, the plus button and, at the first row's right edge, the status.
    /// The active tile must already fit. The button and the status never take a marker's place.
    fn finish(&self, mut row: Row, strip: &Strip, tiles: Vec<Tile>, cols: usize) -> Row {
        let active = strip.active;
        let sides = self.sides(strip, &|index| tiles[index].room());
        let room = cols.saturating_sub(row.room());
        // What is left once every hidden tile has a marker. Without it, a marker is missing.
        let spare = room.checked_sub(tiles[active].room() + sides.both());
        let status = spare.filter(|_| strip.ends.right.own()).and_then(|spare| {
            Some(strip.ends.status)
                .filter(|status| *status == Status::Hint)
                .and_then(|_| self.hint(spare, false))
                .map(Block::from)
                .or_else(|| self.indicator(strip.height, strip.ends.status))
                .filter(|status| status.room() <= spare)
        });
        let status_width = status.as_ref().map_or(0, Block::room);
        let spaces = Spaces {
            left: room - status_width,
            right: 0,
        };
        let visible = self.visible(strip, &tiles, &sides, spaces);
        row.visible = visible.clone();
        for (tile, target, _) in self.shown(strip, tiles, visible) {
            row.target(tile.block(), target);
        }
        row.add(self.fill());

        let button = self.button(strip, strip.count);
        let free = cols.saturating_sub(row.room() + status_width);
        if spare.is_some() && free >= button.room() {
            row.target(button, strip.plus);
        }
        if let Some(status) = status {
            row.add(self.padding(cols.saturating_sub(row.room() + status_width)));
            row.push(status, None);
        }
        row
    }

    /// The plus button. `place` is its number in a row of tiles with alternating backgrounds.
    fn button(&self, strip: &Strip, place: usize) -> Block {
        let hovered = self.hovered == Some(strip.plus);
        let highlighted = if self.mode.capabilities.arrow_fonts {
            place % 2 == 1
        } else {
            hovered || (strip.flat && place % 2 == 1)
        };
        let colors = &self.mode.style.colors.ribbon_unselected;
        let background = if highlighted && !dimmed(&self.mode) {
            colors.emphasis_1
        } else {
            colors.background
        };
        let label = self.label(" + ", colors.base, background);
        let body = self.body(vec![label], strip.height);
        self.tile(body, Shown::OneLine, background, strip.flat, false)
            .block()
    }

    fn marker_width(&self, strip: &Strip, hidden: usize, left: bool) -> usize {
        if hidden == 0 {
            0
        } else {
            width(&marker_label(hidden, left)) + 2 * self.edge_width(strip.flat)
        }
    }

    /// Measures both sides of the active tile, given the width of each tile.
    fn sides(&self, strip: &Strip, width: &dyn Fn(usize) -> usize) -> Sides {
        let side = |mut tiles: Range<usize>, left| {
            let marker = self.marker_width(strip, tiles.len(), left);
            // Stop at the first tile that does not fit. A session can have thousands.
            let tiles = tiles.try_fold(0, |used, index| {
                Some(used + width(index)).filter(|used| *used <= marker)
            });
            Side { marker, tiles }
        };
        Sides {
            left: side(0..strip.active, true),
            right: side(strip.active + 1..strip.count, false),
        }
    }

    /// The tiles to draw around the active one, alternating sides, and the markers for the hidden
    /// ones. If both markers do not fit, one is kept. If none does, the active tile is alone.
    fn visible(&self, strip: &Strip, tiles: &[Tile], sides: &Sides, spaces: Spaces) -> Visible {
        let active = strip.active;
        let room = tiles[active].room();
        if !spaces.hold(&sides.around(room, None)) {
            if tiles.len() <= spaces.left + spaces.right
                && spaces.hold(&tiles.iter().map(Tile::room).collect::<Vec<_>>())
            {
                return Visible {
                    tiles: 0..tiles.len(),
                    left_marker: false,
                    right_marker: false,
                };
            }
            let marker = sides.one_marker(room, spaces);
            return Visible {
                tiles: active..active + 1,
                left_marker: marker.is_some_and(|marker| marker.left),
                right_marker: marker.is_some_and(|marker| !marker.left),
            };
        }
        // A side whose tiles need no more room than their marker is drawn whole.
        let start = sides.left.tiles.map_or(active, |_| 0);
        let end = sides.right.tiles.map_or(active + 1, |_| tiles.len());
        self.grow(strip, tiles, start..end, spaces, (true, true))
    }

    /// Adds tiles at the ends that can grow, while they fit.
    fn grow(
        &self,
        strip: &Strip,
        tiles: &[Tile],
        shown: Range<usize>,
        spaces: Spaces,
        (grow_left, grow_right): (bool, bool),
    ) -> Visible {
        let Range { mut start, mut end } = shown;
        let room = |tiles: &[Tile]| tiles.iter().map(Tile::room).sum::<usize>();
        let mut left = room(&tiles[start..strip.active]);
        let mut right = room(&tiles[strip.active + 1..end]);
        loop {
            let before = self.marker_width(strip, start, true);
            let after = self.marker_width(strip, tiles.len() - end, false);
            let fits = |before, shown: Range<usize>, after| {
                if shown.len() > spaces.left + spaces.right {
                    return false;
                }
                let shown = tiles[shown].iter().map(Tile::room);
                let widths: Vec<_> = [before].into_iter().chain(shown).chain([after]).collect();
                spaces.hold(&widths)
            };
            // The last few tiles together can be narrower than one tile and the marker. Beside a
            // cutout they replace it. A plain row keeps it, and with it the room for the button.
            let mut next_start = start;
            if grow_left && start > 0 {
                let marker = self.marker_width(strip, start - 1, true);
                if fits(marker, start - 1..end, after) {
                    next_start -= 1;
                } else if strip.flat && fits(0, 0..end, after) {
                    next_start = 0;
                }
            }
            let mut next_end = end;
            if grow_right && end < tiles.len() {
                let marker = self.marker_width(strip, tiles.len() - end - 1, false);
                if fits(before, start..end + 1, marker) {
                    next_end += 1;
                } else if strip.flat && fits(before, start..tiles.len(), 0) {
                    next_end = tiles.len();
                }
            }
            if next_start < start && (left <= right || next_end == end) {
                left += room(&tiles[next_start..start]);
                start = next_start;
            } else if next_end > end {
                right += room(&tiles[end..next_end]);
                end = next_end;
            } else {
                return Visible {
                    left_marker: start > 0,
                    right_marker: end < tiles.len(),
                    tiles: start..end,
                };
            }
        }
    }

    /// Adds the host and session names. `cols` excludes the room kept for an overflow marker. In a
    /// short row the session name goes first, as soon as the active tile would need a name below its
    /// usual minimum. The host name is shortened only once the active name cannot be, and goes when
    /// nothing of it would be left to read. A shortened one has no mark. Without a session name in
    /// `heading` only the host's line is shown. Over several text rows, `names` has both names, one
    /// above the other, if there is a session name that can be shown.
    fn prefix(
        &self,
        row: &mut Row,
        cols: usize,
        heading: Heading,
        names: Option<&Block>,
        active_width: &dyn Fn(usize) -> usize,
    ) {
        let hostname = self.host_name();
        let host = self.host_block(
            self.host_line(heading),
            self.host_label(hostname).cols,
            row.height,
        );
        let shortest = active_width(SHORTEST_NAME);
        if host.room() + shortest > cols {
            let name = ellipsize(hostname, cols.saturating_sub(shortest + 2));
            if !matches!(name.as_str(), "" | "…") {
                let label = self.host_label(&name);
                let cols = label.cols;
                row.push(self.host_block(label, cols, row.height), None);
            }
            return;
        }
        row.marked = heading.mark == Mark::AfterHost;
        if !heading.session {
            row.push(host, None);
            return;
        }
        let room = cols.saturating_sub(active_width(MIN_NAME_BUDGET));
        if row.height > 1 {
            let names = names.filter(|names| names.room() <= room);
            row.push(names.cloned().unwrap_or(host), None);
            return;
        }
        row.push(host, None);
        let session = self.session_label(heading);
        let width: usize = session.iter().map(|(line, _)| line.room()).sum();
        if width <= room.saturating_sub(row.room()) {
            for (line, target) in session {
                row.push(line.into(), target);
            }
        }
    }

    /// The host name above the session name, in the middle of this many text rows. There are none
    /// without a session name to show.
    fn names(&self, height: usize, heading: Heading) -> Option<Block> {
        let session = self.session_label(heading);
        if session.is_empty() || !heading.session {
            return None;
        }
        // The host name has a blank on both sides. So does this, to be centered under it.
        let mut bottom = self.padding(1);
        let mut breadcrumb = None;
        for (line, target) in session {
            let start = bottom.cols;
            bottom.add(line);
            breadcrumb = breadcrumb.or(target.map(|target| (start..bottom.cols, target)));
        }
        let top = self.host_line(heading);
        let host = 0..self.host_label(self.host_name()).cols;
        let (top_cols, bottom_cols) = (top.cols, bottom.cols);
        let mut block = stack(top, bottom, height, self.background());
        let (above, below) = stacked_rows(height);
        // A label with a shortened name is already where the whole name was.
        let named = bottom_cols.checked_sub(1).and_then(name_beside_mark);
        if heading.mark == Mark::ForSession && breadcrumb.is_none() && named.is_none() {
            // Centered like the name it stands for.
            let line = &mut block.lines[below];
            *line = self.mark_for(
                line,
                line.cols.saturating_sub(SSH_MARK.trim_end().len()) / 2,
            );
        }
        let cols = block.cols();
        let link = |row, line_cols, Range { start, end }: Range<usize>, target| {
            let before = (cols - line_cols) / 2;
            Link {
                row,
                columns: before + start..before + end,
                target,
            }
        };
        block
            .links
            .push(link(above, top_cols, host, Target::HostName));
        if let Some((columns, target)) = breadcrumb {
            block.links.push(link(below, bottom_cols, columns, target));
        }
        Some(block)
    }

    fn host_name(&self) -> &str {
        if self.hostname.is_empty() {
            "Yinz"
        } else {
            &self.hostname
        }
    }

    /// The whole host name and, with one, the mark after it.
    fn host_line(&self, heading: Heading) -> Line {
        let mut line = self.host_label(self.host_name());
        if heading.mark == Mark::AfterHost {
            line.add(self.mark());
        }
        line
    }

    fn mark(&self) -> Line {
        let color = self.mode.style.colors.text_unselected.base;
        self.name(SSH_MARK, color, "")
    }

    /// The mark after this many blank columns, measured like the line with the session name that it
    /// replaces, so that nothing else moves. A line that is too short for it stays.
    fn mark_for(&self, session: &Line, before: usize) -> Line {
        let mut line = self.padding(before);
        line.add(self.mark());
        let Some(after) = session.cols.checked_sub(line.cols) else {
            return session.clone();
        };
        line.add(self.padding(after));
        line.len = session.len;
        line
    }

    /// The mark and the start of this session name in the columns of the label with the whole name,
    /// and measured like it, so that nothing else moves. This is nothing if too little of the name
    /// would be left to read.
    fn mark_with_name(&self, name: &str, label: &Line) -> Option<Line> {
        let name = ellipsize(name, name_beside_mark(label.cols)?);
        let mut line = self.mark();
        line.add(self.session_name(&name));
        line.add(self.padding(label.cols.checked_sub(line.cols)?));
        line.len = label.len;
        Some(line)
    }

    /// The label of a session name without a breadcrumb.
    fn session_name(&self, name: &str) -> Line {
        let color = self.mode.style.colors.text_unselected.base;
        self.name(&format!("({name}) "), color, "1")
    }

    /// The host's line alone in this many text rows. The first `cols` columns are the name's label. Its
    /// target and highlight take all the rows, because a native window can show it between two.
    fn host_block(&self, line: Line, cols: usize, height: usize) -> Block {
        let mut blank = center(Line::default(), cols, self.host_background());
        blank.add(self.padding(line.cols - cols));
        // Measured like the name, so that it takes no more room than in a single row.
        blank.len = line.len;
        let mut lines = vec![blank; height];
        lines[middle(1, height)] = line;
        let links = (0..height).map(|row| Link {
            row,
            columns: 0..cols,
            target: Target::HostName,
        });
        Block {
            lines,
            links: links.collect(),
        }
    }

    fn host_label(&self, name: &str) -> Line {
        let name = format!(" {name} ");
        if self.host_highlighted() {
            let color = self.mode.style.colors.ribbon_unselected.base;
            return self.label(&name, color, self.host_background());
        }
        self.name(&name, self.mode.style.colors.text_unselected.base, "1")
    }

    fn host_highlighted(&self) -> bool {
        self.hovered == Some(Target::HostName) && !dimmed(&self.mode)
    }

    /// The host name has the bar's background, or that of a tab under the pointer.
    fn host_background(&self) -> PaletteColor {
        if self.host_highlighted() {
            self.mode.style.colors.ribbon_unselected.emphasis_1
        } else {
            self.background()
        }
    }

    /// The session name, after those of the sessions around it if it is nested and fullscreen. They
    /// have a target of their own. This is empty without a name to show. The mark can stand for a name
    /// without a breadcrumb, or for the end of a long one.
    fn session_label(&self, heading: Heading) -> Vec<(Line, Option<Target>)> {
        let colors = &self.mode.style.colors.text_unselected;
        let Some(name) = self
            .mode
            .session_name
            .as_ref()
            .filter(|_| !self.mode.style.hide_session_name)
        else {
            return vec![];
        };
        let name = strip_control_characters(name.as_str());
        if self.mode.host_fullscreen != Some(true) || self.mode.session_ancestry.is_empty() {
            let mut label = self.session_name(&name);
            if heading.mark == Mark::ForSession {
                label = self
                    .mark_with_name(&name, &label)
                    .unwrap_or_else(|| self.mark_for(&label, 0));
            }
            return vec![(label, None)];
        }
        let ancestors = self
            .mode
            .session_ancestry
            .iter()
            .map(|name| strip_control_characters(name.as_str()))
            .collect::<Vec<_>>()
            .join(" ▸ ");
        let ancestors = self.name(&format!("({ancestors} ▸ "), colors.base, "3");
        vec![
            (ancestors, Some(Target::HostSession)),
            (self.name(&name, colors.emphasis_0, "1"), None),
            (self.name(") ", colors.base, "1"), None),
        ]
    }

    /// Paints a part of the host and session names.
    fn name(&self, text: &str, color: PaletteColor, attributes: &str) -> Line {
        let (color, attributes) = if dimmed(&self.mode) {
            (None, "2")
        } else {
            (Some(color), attributes)
        };
        paint(text, color, self.background(), attributes)
    }

    fn group_tile(&self, index: usize, group: &TabGroupInfo, budget: usize, flat: bool) -> Tile {
        let colors = &self.mode.style.colors;
        let selected = group.id == self.focused_group;
        let dim = dimmed(&self.mode);
        let palette = if selected && !dim {
            &colors.ribbon_selected
        } else {
            &colors.ribbon_unselected
        };
        let highlighted = (flat && index % 2 == 1) || self.hovered == Some(Target::Group(index));
        let background = if !selected && !dim && highlighted {
            palette.emphasis_1
        } else {
            palette.background
        };
        let name = ellipsize(&strip_control_characters(&group.name), budget);
        let label = self.label(&format!(" {name} "), palette.base, background);
        Tile {
            pressed: selected && !dim,
            ..self.tile(vec![label], Shown::OneLine, background, flat, false)
        }
    }

    fn tab_tile(
        &self,
        index: usize,
        width: TabWidth,
        height: usize,
        flat: bool,
        below_groups: bool,
    ) -> Tile {
        let tab = &self.tabs[index];
        let colors = &self.mode.style.colors;
        let dim = dimmed(&self.mode);
        let palette = if tab.active && !dim {
            &colors.ribbon_selected
        } else {
            &colors.ribbon_unselected
        };
        let alternate = index % 2 == 1 && (flat || self.mode.capabilities.arrow_fonts);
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
        let flags = format!("{state}{bell}");
        let mut clients = (!tab.other_focused_clients.is_empty()).then(|| client_slots(tab));
        let (lines, shown) = match width {
            TabWidth::NameBudget(budget) => {
                let shortest = if tab.active { SHORTEST_NAME } else { 0 };
                wrap(&name, &flags, budget, height, shortest)
            },
            TabWidth::Button(cols) => {
                let mut budget = cols - 2;
                let shortest = room(&name).min(SHORTEST_NAME);
                let compact = match (tab.is_sync_panes_active, bell) {
                    (true, "") => " SYNC",
                    (true, _) => " S[!]",
                    _ => bell,
                };
                clients =
                    clients.filter(|slots| slots.len() + 2 + shortest + compact.len() <= budget);
                if let Some(slots) = &clients {
                    budget -= slots.len() + 2;
                }
                // Keep enough of the title to identify the tab even beside long flags.
                if shortest + flags.len() <= budget {
                    wrap(&name, &flags, budget, height, shortest)
                } else if height > 1 {
                    let (mut lines, shown) = wrap(&name, "", budget, height - 1, shortest);
                    let state = ellipsize(state.trim_start(), budget - bell.len());
                    lines.push(state + bell);
                    (lines, shown)
                } else {
                    wrap(&name, compact, budget, height, shortest)
                }
            },
        };
        let label = |text: &str| self.label(text, foreground, background);
        let mut lines: Vec<_> = lines
            .iter()
            .map(|text| label(&format!(" {text} ")))
            .collect();
        if let Some(slots) = clients
            && let Some(last) = lines.last_mut()
        {
            last.add(label("["));
            for slot in slots {
                let (color, text) = slot.colors(colors.multiplayer_user_colors);
                last.add(paint(" ", Some(text), color, ""));
            }
            last.add(label("]"));
        }
        let body = self.body(lines, height);
        Tile {
            pressed: tab.active && !dim,
            ..self.tile(body, shown, background, flat, below_groups && index == 0)
        }
    }

    /// Stands for the hidden tiles on one side, of which `nearest` is next to the visible ones.
    fn marker(&self, hidden: usize, left: bool, strip: &Strip, nearest: usize) -> Tile {
        let colors = &self.mode.style.colors.ribbon_unselected;
        // Like that tile, it differs from its visible neighbor.
        let background = if strip.flat && nearest % 2 == 1 && !dimmed(&self.mode) {
            colors.emphasis_1
        } else {
            colors.background
        };
        let label = self.label(&marker_label(hidden, left), colors.base, background);
        let body = self.body(vec![label], strip.height);
        self.tile(body, Shown::OneLine, background, strip.flat, false)
    }

    /// Centers a tile's lines in its strip's text rows. A line that cannot be in the middle goes
    /// above it. A native window then moves it down to the middle.
    fn body(&self, lines: Vec<Line>, height: usize) -> Vec<Line> {
        let above = middle(lines.len(), height);
        let below = height.saturating_sub(above + lines.len());
        let blank = |count| std::iter::repeat_n(Line::default(), count);
        blank(above).chain(lines).chain(blank(below)).collect()
    }

    fn label(&self, text: &str, foreground: PaletteColor, background: PaletteColor) -> Line {
        let attributes = if dimmed(&self.mode) { "3" } else { "1" };
        paint(text, Some(foreground), background, attributes)
    }

    /// Adds the arrows on both sides, which a flat tile does without. A tile that joins the one
    /// above it hides its first arrow.
    fn tile(
        &self,
        lines: Vec<Line>,
        name: Shown,
        background: PaletteColor,
        flat: bool,
        joined: bool,
    ) -> Tile {
        let outer = self.background();
        let arrow = self.edge(flat);
        let left = if joined { background } else { outer };
        Tile {
            left: paint(arrow, Some(left), background, ""),
            width: widest(&lines),
            lines,
            right: paint(arrow, Some(background), outer, ""),
            background,
            name,
            cut: false,
            pressed: false,
        }
    }

    /// The widest version of the current hint that fits. Full pane frames show hints themselves.
    /// Beside a cutout it is `filled` with the bar's color, because the window can move it into the
    /// next row, which has nothing else there.
    fn hint(&self, budget: usize, filled: bool) -> Option<Line> {
        if self.mode.pane_frame_style == Some(PaneFrameStyle::Full) {
            return None;
        }
        let (_, hint) = self.hint.as_ref()?.range(..=budget).next_back()?;
        let length = hint.text.chars().count();
        let mut text = Text::new(&hint.text);
        if filled {
            text = text.opaque();
        }
        if dimmed(&self.mode) {
            text = text.disabled();
        }
        for (level, indices) in hint.indices.iter().take(TEXT_LEVELS).enumerate() {
            let indices = indices.iter().copied().filter(|index| *index < length);
            text = text.color_indices(level, indices.collect());
        }
        let mut line = Line::encoded(
            serialize_text(&text),
            width(&hint.text),
            grid_width(&hint.text),
        );
        if filled {
            line.ansi.push_str(COMPONENT_END);
        }
        Some(line)
    }

    /// A pane's scroll position can change with focus. Fit it inside the group's layout slot.
    fn notch_indicator(
        &self,
        height: usize,
        spaces: Spaces,
        shown: Status,
    ) -> (Option<Block>, usize) {
        let right = spaces.right;
        // A single tab is on the left, if there is a left side.
        let free = if spaces.left == 0 {
            right.saturating_sub(MIN_TAB_WIDTH)
        } else {
            right
        };
        let status = self
            .indicator(height, shown)
            .filter(|block| block.room() <= free);
        if self.tabs.len() == 1 {
            return (status, 0);
        }
        let widest = match shown {
            Status::Steady => Status::Steady,
            _ => Status::Widest,
        };
        let Some(widest) = self.indicator(height, widest) else {
            return (status, 0);
        };
        let Some(buttons) = spaces.reserve(true, widest.room()) else {
            return (None, 0);
        };
        let mut reserved = widest.cols();
        // Preserve room for the right-hand tabs in the group's proportional split.
        let count = self.tabs.len();
        let spare = if buttons.capacity() >= count {
            right - (count - buttons.tabs_on_left(count)) * MIN_TAB_WIDTH
        } else {
            0
        };
        if spare >= "[ SCROLL 0/0 ]".len()
            && self
                .tabs
                .iter()
                .any(|tab| self.swap_layout_name(tab, true).is_none())
        {
            reserved = reserved.max(spare.min("[ SCROLL 00000/00000 ]".len()));
        }
        let status = status.filter(|block| block.cols() <= reserved);
        (status, reserved)
    }

    /// The swap layout and its keys, or the active pane's scroll position. Over several text rows, the
    /// keys are above the layout.
    fn indicator(&self, height: usize, status: Status) -> Option<Block> {
        let steady = status == Status::Steady;
        let scroll = self
            .scroll
            .filter(|_| matches!(status, Status::Indicator | Status::Hint));
        let tab = &self.tabs[self.active];
        let dim = dimmed(&self.mode);
        let name = if steady || status == Status::Widest {
            self.widest_swap_layout_name()
        } else {
            self.swap_layout_name(tab, scroll.is_some())
        };
        if let Some(name) = name {
            let keys = if steady {
                self.steady_swap_keys()
            } else {
                self.swap_keys(self.mode.mode)
            };
            let mut text = Text::new(&name);
            if dim {
                text = text.disabled();
            } else if !tab.is_swap_layout_dirty {
                text = text.selected();
            }
            let padding = 2 + 2 * self.edge_width(false);
            let layout = Line::encoded(
                serialize_ribbon(&text),
                width(&name) + padding,
                grid_width(&name) + padding,
            );
            if keys.is_empty() {
                return Some(layout.into());
            }
            let mut keys = component_keys(&keys, 0, dim);
            if height > 1 {
                keys.ansi.push_str(COMPONENT_END);
                return Some(stack(keys, layout, height, self.background()));
            }
            keys.add(layout);
            return Some(keys.into());
        }
        scroll.map(|position| self.scroll_indicator(position))
    }

    fn scroll_indicator(&self, (position, length): (usize, usize)) -> Block {
        let position = self.label(
            &format!("[ SCROLL {position}/{length} ]"),
            self.mode.style.colors.text_unselected.base,
            self.background(),
        );
        position.into()
    }

    fn widest_swap_layout_name(&self) -> Option<String> {
        self.tabs
            .iter()
            .filter_map(|tab| self.swap_layout_name(tab, false))
            .max_by_key(|name| room(name))
    }

    /// The tab's swap layout, unless this scroll position is shown instead.
    fn swap_layout_name(&self, tab: &TabInfo, scrolling: bool) -> Option<String> {
        tab.active_swap_layout_name
            .as_ref()
            .filter(|_| !self.hide_swap_layout)
            .map(|name| strip_control_characters(name).to_uppercase())
            // The default layout does not hide the scroll position.
            .filter(|name| !scrolling || name != "BASE")
    }

    /// The keys that change the swap layout in an input mode.
    fn swap_keys(&self, mode: InputMode) -> Vec<KeyWithModifier> {
        let bindings = mode_bindings(&self.mode, mode);
        let mut keys = action_keys(&bindings, &[Action::PreviousSwapLayout]);
        keys.extend(action_keys(&bindings, &[Action::NextSwapLayout]));
        keys
    }

    /// The swap layout's keys whatever the current input mode is: the wider ones of the normal and
    /// the base mode, because either can have none.
    fn steady_swap_keys(&self) -> Vec<KeyWithModifier> {
        [Some(InputMode::Normal), self.mode.base_mode]
            .into_iter()
            .flatten()
            .map(|mode| self.swap_keys(mode))
            .filter(|keys| !keys.is_empty())
            .max_by_key(|keys| component_keys(keys, 0, false).cols)
            .unwrap_or_default()
    }

    fn background(&self) -> PaletteColor {
        self.mode.style.colors.text_unselected.background
    }

    /// The arrow beside a tile. Flat tiles are told apart by their backgrounds alone, as they are
    /// all over the bar when the font has no arrows.
    fn edge(&self, flat: bool) -> &'static str {
        if flat {
            ""
        } else {
            edge(&self.mode)
        }
    }

    fn edge_width(&self, flat: bool) -> usize {
        width(self.edge(flat))
    }

    /// Clears the rest of the row in the bar's color.
    fn fill(&self) -> Line {
        Line::encoded(fill_line(self.background()), 0, 0)
    }
}

/// What stands beside the host name for a client over SSH, given how the bar is laid out with it.
/// The session name gives way before the mark. The mark gives way if it would cost anything that
/// the bar shows without it, except the status at the right end and the session name. It then takes
/// the columns of the session name if the bar without it shows that, so that the bar never looks like
/// a local client's while it has room for a session name.
///
/// This must hold for the steady layout, so that a hint or the scroll position does not decide it,
/// and for the one in the current input mode, whose keys can take fewer columns and so leave room
/// for more tabs.
fn marked_heading(layout: impl Fn(Heading, Status) -> Vec<Row>) -> Heading {
    let local =
        [Status::Steady, Status::Mode].map(|status| (status, layout(Heading::LOCAL, status)));
    let breadcrumb = |rows: &[Row]| rows.iter().any(|row| row.has(Target::HostSession));
    [true, false]
        .into_iter()
        .map(|session| Heading {
            mark: Mark::AfterHost,
            session,
        })
        .find(|heading| {
            local.iter().all(|(status, local)| {
                let rows = layout(*heading, *status);
                rows.iter().any(|row| row.marked)
                    && rows.len() == local.len()
                    && rows.iter().zip(local).all(|(row, local)| row.keeps(local))
                    && (breadcrumb(&rows) || !breadcrumb(local))
            })
        })
        .unwrap_or(Heading::MARK_FOR_SESSION)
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
    spaces: Spaces,
    sides: &Sides,
    marker: Beside,
) -> Tile {
    let usual = tile(MIN_NAME_BUDGET).room();
    let beside = if spaces.hold(&sides.around(usual, None)) {
        None
    } else {
        Some(marker)
    };
    (SHORTEST_NAME..=budget)
        .rev()
        .map(tile)
        .find(|tile| spaces.hold(&sides.around(tile.room(), beside)))
        .unwrap_or_else(|| tile(SHORTEST_NAME).clip(spaces.widest().saturating_sub(marker.width)))
}

/// How many of `height` text rows go above this many lines that are centered in them.
fn middle(lines: usize, height: usize) -> usize {
    height.saturating_sub(lines) / 2
}

/// The columns left for a session name beside the mark in the columns of its own label, if that is
/// enough to read some of it.
fn name_beside_mark(label_cols: usize) -> Option<usize> {
    label_cols
        .checked_sub(SSH_MARK.len() + "() ".len())
        .filter(|&cols| cols >= SHORTEST_NAME)
}

/// The columns to leave for a text, so that it fits by both widths.
fn room(text: &str) -> usize {
    width(text).max(grid_width(text))
}

/// Where a name can break into lines.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Break {
    /// After a blank or punctuation.
    Words,
    /// There, or inside a word that is too long for a line of its own.
    LongWords,
    /// Wherever a line is full.
    Anywhere,
}

/// A name and its flags in at most this many lines, and how much of the name they show. A name too
/// long for one line takes the narrowest lines that hold all of it, between words if it can. The
/// flags stay together at the end. When nothing holds the whole name, it is shortened to the
/// budget, but not below `shortest` on its last line.
fn wrap(
    name: &str,
    flags: &str,
    budget: usize,
    height: usize,
    shortest: usize,
) -> (Vec<String>, Shown) {
    let beside_flags = budget.saturating_sub(room(flags)).max(shortest);
    if height <= 1 || room(name) <= beside_flags {
        let short = ellipsize(name, beside_flags);
        let shown = if short == name {
            Shown::OneLine
        } else {
            Shown::Short
        };
        return (vec![short + flags], shown);
    }
    // No line can be narrower than an even share. Each break can drop a blank.
    let least = room(name).saturating_sub(height - 1).div_ceil(height);
    let whole = |breaks| {
        (least.max(1)..=budget).find_map(|columns| {
            let mut lines = vec![];
            let mut rest = name.trim();
            while room(rest) > columns {
                // The last line is still to come.
                if lines.len() + 2 > height {
                    return None;
                }
                let (line, after) = break_line(rest, columns, breaks)?;
                lines.push(line.to_owned());
                rest = after;
            }
            lines.push(rest.to_owned());
            if let Some(last) = lines.last_mut()
                && room(last) + room(flags) <= columns
            {
                last.push_str(flags);
            } else if lines.len() < height && room(flags) <= columns {
                lines.push(flags.trim_start().to_owned());
            } else {
                return None;
            }
            Some(lines)
        })
    };
    if let Some(lines) = whole(Break::Words).or_else(|| whole(Break::LongWords)) {
        return (lines, Shown::Wrapped);
    }
    if let Some(lines) = whole(Break::Anywhere) {
        return (lines, Shown::Split);
    }
    let mut lines = vec![];
    let mut rest = name.trim();
    while lines.len() + 1 < height
        && let Some((line, after)) = break_line(rest, budget, Break::LongWords)
    {
        lines.push(line.to_owned());
        rest = after;
    }
    lines.push(ellipsize(rest, beside_flags) + flags);
    (lines, Shown::Short)
}

/// Splits off a first line of at most this many columns. Returns nothing without a place to split,
/// or if everything fits.
fn break_line(text: &str, columns: usize, breaks: Break) -> Option<(&str, &str)> {
    let (mut used, mut end, mut word) = (0, 0, 0);
    for (cluster, _) in clusters(text) {
        if cluster == " " {
            // A blank at the end of a line needs no room.
            word = end;
        }
        used += room(cluster).max(1);
        if used > columns {
            let end = match breaks {
                Break::Anywhere => end,
                _ if word > 0 => word,
                Break::LongWords => end,
                Break::Words => 0,
            };
            let (line, rest) = text.split_at(end);
            return (end > 0).then(|| (line.trim_end(), rest.trim_start()));
        }
        end += cluster.len();
        if matches!(cluster, "-" | "_" | "/" | "." | ":") {
            word = end;
        }
    }
    None
}

/// Shortens by character, counting at least one column for each.
fn ellipsize(text: &str, budget: usize) -> String {
    if width(text).max(grid_width(text)) <= budget {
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
