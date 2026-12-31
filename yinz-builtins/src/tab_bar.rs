//! The tab bar: a row of tabs, under a row of tab groups when there are several. Beside a display
//! cutout that crosses several text rows, the tabs take all of them that the groups leave. The host
//! name is then above the session name, and the swap layout's keys are above its name.

use std::{collections::BTreeMap, ops::Range};

use yinz_plugin_sdk::{
    types::{
        data::{
            CutoutColumns, EventType, InputMode, KeyWithModifier, ModeInfo, Mouse, PaletteColor,
            PaneFrameStyle, StyledText, TabInfo,
        },
        graphemes::{clusters, strip_control_characters},
        input::actions::Action,
        internal_ids::{TabId, TabNumber, TabPosition},
        tab_bar::{QuicStats, TabGroupInfo, TabTitle},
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
    connection::{move_to, tooltip_start, Connection, ICON_COLS, MARK, MARK_COLS},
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
/// The columns kept beside a cutout for the name of a swap layout. Longer ones are shortened.
const SWAP_NAME_COLUMNS: usize = "HORIZONTAL".len();
/// The least columns kept there for whatever stands at the right end.
const MIN_SLOT: usize = "[ SCROLL 2/20 ]".len();
const HINT_SECONDS: f64 = 5.0;
/// Emphasis levels a text component accepts.
const TEXT_LEVELS: usize = 9;
/// Resets the style that a text component leaves on. Beside a cutout, the row after it can start with
/// a name that does not set all of its own.
const COMPONENT_END: &str = "\x1b[0m";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Target {
    /// The host name's label, without the SSH mark after it.
    HostName,
    /// The SSH mark. It has a tooltip and does nothing on a click.
    Connection,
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
    connection_tooltip: bool,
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
            marked: false,
            visible: Visible {
                tiles: 0..0,
                left_marker: false,
                right_marker: false,
            },
            count: strip.count,
        }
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
    /// The most columns for each line of the title.
    NameBudget(usize),
    /// The same for the name that a plain row shows.
    PlainName(usize),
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

/// Centers two lines on each other, and as a block in this many text rows, of which there are at least
/// two. Like the lines of a tile, they go above the middle if they cannot be in it. A native window
/// then moves them down.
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
    let above = middle(2, height);
    (above, above + 1)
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
    /// The names, or the hint or indicator, as far as they fit in the strip's own text rows.
    Own,
    /// This strip's lines of a block with a fixed width, which the groups and the tabs can share.
    Shared(Block),
    Nothing,
}

impl End {
    fn own(&self) -> bool {
        matches!(self, Self::Own)
    }

    fn shared(&self) -> Option<&Block> {
        match self {
            Self::Shared(block) => Some(block),
            Self::Own | Self::Nothing => None,
        }
    }
}

/// The ends of all rows beside a cutout. Their widths do not depend on the tabs.
struct FixedEnds {
    names: Block,
    status: Block,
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
    /// The active tab's swap layout with the current keys: the indicator, but never a scroll position.
    Mode,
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
    /// The same with the name that a plain row shows.
    plain: &'a dyn Fn(usize, usize) -> Tile,
    /// Draws a flat tile with this many columns, given its index.
    button: &'a dyn Fn(usize, usize) -> Tile,
    /// The index of the tile that a tab at this position belongs to.
    index_at: &'a dyn Fn(&TabPosition) -> Option<usize>,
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

    /// The narrowest budget that still shows a whole title without splitting words for it. A long one
    /// gets no more columns than the name that is cut from it, so that it does not hide other tabs.
    fn least_budget(&self, index: usize, most: usize) -> usize {
        let budget = self.whole_budget(self.tile, index, most);
        let plain = (self.plain)(index, self.whole_budget(self.plain, index, most)).width;
        if (self.tile)(index, budget).width <= plain {
            return budget;
        }
        // The body has a blank on both sides. The slots of other clients can take more columns.
        let most = plain.saturating_sub(2).clamp(MIN_NAME_BUDGET, budget);
        let width = |budget: &usize| (self.tile)(index, *budget).width;
        let budgets = (MIN_NAME_BUDGET..=most).rev();
        // Beside a very short name, even the narrowest title can be wider.
        budgets
            .clone()
            .find(|budget| width(budget) <= plain)
            .or_else(|| budgets.min_by_key(width))
            .unwrap_or(most)
    }

    /// The narrowest budget with which this draws a whole name without splitting words for it, or the
    /// most there is without one.
    fn whole_budget(
        &self,
        tile: &dyn Fn(usize, usize) -> Tile,
        index: usize,
        most: usize,
    ) -> usize {
        let widest = tile(index, most);
        if widest.name != Shown::OneLine {
            // A name that wraps is already as narrow as it gets.
            return most;
        }
        // The body has a blank on both sides, and each line break can drop another one.
        let name = widest.width.saturating_sub(self.height + 1);
        (name.div_ceil(self.height).clamp(MIN_NAME_BUDGET, most)..most)
            .find(|budget| {
                let shown = tile(index, *budget).name;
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
    report_layout: bool,
    name_cap: usize,
    hostname: String,
    hide_swap_layout: bool,
    mode: ModeInfo,
    /// An empty InitialKeybinds clears the displayed keys on the next mode update.
    clear_keybinds: bool,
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
    /// The row and column of each client's pointer, for the tooltip that only that client sees.
    pointers: BTreeMap<Viewer, (isize, usize)>,
    /// Shared bars can receive different focus orders for the same active tab.
    focus_history: BTreeMap<Viewer, Vec<(usize, TabPosition)>>,
    /// The connections of the clients that reached the session over SSH.
    connections: BTreeMap<Viewer, Connection>,
    /// What each client was shown last. Clients can have bars of different widths.
    regions: BTreeMap<Viewer, Vec<Region>>,
}

/// A client attachment: its ID and generation.
pub(crate) type Viewer = (u32, Option<String>);

pub(crate) fn viewer(actor: &Actor) -> Viewer {
    (actor.id, actor.generation.clone())
}

pub(crate) fn with_layout<'a>(
    output: String,
    size: (usize, usize),
    tabs: &[TabInfo],
    group: Option<&[TabInfo]>,
    quic_tooltip: bool,
    hits: impl Iterator<Item = (usize, Range<usize>, &'a TabInfo)>,
) -> String {
    use yinz_plugin_sdk::types::tab_bar::{BarLayout, TabHit};
    let Some(active) = tabs
        .iter()
        .find(|t| t.active)
        .and_then(|t| t.incarnation.clone())
    else {
        return output;
    };
    let Some(positions) = tabs
        .iter()
        .map(|t| Some((t.position.get(), t.incarnation.clone()?)))
        .collect::<Option<Vec<_>>>()
    else {
        return output;
    };
    let hits = hits
        .filter(|(_, _, tab)| !tab.active)
        .filter_map(|(row, columns, tab)| {
            Some(TabHit {
                row,
                columns,
                target: tab.incarnation.clone()?,
            })
        })
        .collect();
    let group_order = group.map(|tabs| {
        tabs.iter()
            .filter_map(|tab| tab.incarnation.clone())
            .collect()
    });
    BarLayout {
        size,
        active,
        positions,
        group_order,
        hits,
        quic_tooltip,
    }
    .wrap(output)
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
                .into_iter()
                .chain(self.report_layout.then_some(EventType::CustomMessage))
                .collect(),
            ),
        );
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        let changed = match event {
            Event::TabUpdate(tabs) => self.tabs_changed(viewer(host.actor()), tabs),
            Event::ModeUpdate(mode) => self.mode_changed(viewer(host.actor()), mode),
            Event::CustomMessage(name, payload) if name == QuicStats::MESSAGE => self
                .connections
                .get_mut(&viewer(host.actor()))
                .is_some_and(|connection| connection.receive_stats(&payload)),
            Event::InitialKeybinds(mut keybinds) => {
                self.clear_keybinds = keybinds.is_empty();
                if !self.clear_keybinds {
                    // Only swap_keys uses the keymap. Keep every mode, even an empty
                    // one, and the binding order within it. An empty replacement
                    // has different timing from a map with no swap shortcuts.
                    for (_, bindings) in &mut keybinds {
                        bindings.retain(|(_, actions)| {
                            matches!(
                                actions.as_slice(),
                                [Action::PreviousSwapLayout | Action::NextSwapLayout]
                            )
                        });
                        bindings.shrink_to_fit();
                    }
                    self.mode.keybinds = keybinds;
                }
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
        if self.report_layout {
            let quic_tooltip = self
                .connections
                .get_mut(&viewer)
                .is_some_and(|connection| connection.request_stats(frame.connection_tooltip));
            let hits = frame.regions.iter().filter_map(|region| {
                let Target::Tab(index) = region.target else {
                    return None;
                };
                Some((region.row, region.columns.clone(), self.tabs.get(index)?))
            });
            frame.output = with_layout(
                frame.output,
                (columns, rows),
                &self.all_tabs,
                Some(&self.tabs),
                quic_tooltip,
                hits,
            );
        }
        self.regions.insert(viewer, frame.regions);
        frame.output
    }

    fn retire_client(&mut self, actor: Actor) {
        let viewer = viewer(&actor);
        self.focus_history.remove(&viewer);
        self.connections.remove(&viewer);
        self.regions.remove(&viewer);
        self.pointers.remove(&viewer);
        if self.hovered_by == viewer {
            self.hovered = None;
        }
    }
}

impl TabBar {
    pub fn bundled() -> Self {
        Self {
            report_layout: true,
            ..Self::default()
        }
    }

    /// The frozen recordings used a narrower tab name cap.
    #[doc(hidden)]
    pub fn with_name_cap(name_cap: usize) -> Self {
        Self {
            report_layout: false,
            name_cap: name_cap.max(MIN_NAME_BUDGET),
            hostname: String::new(),
            hide_swap_layout: false,
            mode: ModeInfo::default(),
            clear_keybinds: false,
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
            pointers: BTreeMap::new(),
            focus_history: BTreeMap::new(),
            connections: BTreeMap::new(),
            regions: BTreeMap::new(),
        }
    }

    fn groups_enabled(&self) -> bool {
        self.mode.tab_groups != Some(false)
    }

    fn group_row_visible(&self, rows: usize) -> bool {
        self.groups_enabled() && rows > 1 && self.groups.len() > 1
    }

    fn cutout(&self, viewer: &Viewer) -> Option<CutoutColumns> {
        self.connections
            .get(viewer)
            .map_or(self.mode.top_cutout, |connection| connection.top_cutout)
    }

    fn mode_changed(&mut self, viewer: Viewer, mut mode: ModeInfo) -> bool {
        let lost_cutout = mode.top_cutout.is_none() && self.cutout(&viewer).is_some();
        let reconnected = Connection::update(&mut self.connections, viewer, &mut mode);
        let regroup = self.mode.tab_groups != mode.tab_groups;
        let changed = if std::mem::take(&mut self.clear_keybinds) {
            std::mem::replace(&mut self.mode, mode) != self.mode
        } else {
            crate::common_ui::update_mode(&mut self.mode, mode)
        };
        if !changed && !reconnected {
            return false;
        }
        if lost_cutout
            && let Some(hint) = &mut self.hint
            && hint.keys().any(|columns| *columns > MIN_SLOT)
        {
            // The versions for the columns beside a cutout would cost tabs in a plain row.
            hint.retain(|columns, _| *columns > MIN_SLOT);
        }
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
        let has_cutout = self.cutout(&viewer).is_some();
        let previous = self.focus_history.entry(viewer).or_default();
        let moved = *previous != history && has_cutout;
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
                let target = at(row, column);
                let pointer = self.pointers.get(&viewer);
                let was = pointer.and_then(|(row, column)| at(*row, *column));
                let on_mark = |target| target == Some(Target::Connection);
                let tooltip_changed = on_mark(was) != on_mark(target);
                self.hovered = target.filter(|target| {
                    !matches!(target, Target::Connection | Target::HostSession)
                        && !self.mode.capabilities.arrow_fonts
                });
                self.pointers.insert(viewer.clone(), (row, column));
                self.hovered_by = viewer;
                return tooltip_changed || self.hovered != previous;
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
        target_in(self.regions.get(viewer)?, row, column)
            // The active tab has nothing to do.
            .filter(|target| *target != Target::Tab(self.active))
    }

    fn activate(&self, target: Target, host: &mut Host<'_>) {
        let command = match target {
            Target::Tab(index) => return self.switch_to_tab(index + 1, host),
            Target::HostName => PluginCommand::RunAction(Action::OpenSessions, BTreeMap::new()),
            Target::HostSession => PluginCommand::FocusHostSession,
            Target::Connection => return,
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
        let gap = self.cutout(viewer).and_then(|gap| gap.within(0, cols));
        let cutout_rows = gap.map_or(0, |gap| gap.rows.min(rows));
        let connection = self.connections.get(viewer);
        let over_ssh = connection.is_some();
        let fixed = gap.and_then(|gap| {
            let ends = self.fixed_ends(gap, cols, cutout_rows.max(1), group_row, over_ssh)?;
            Some(self.fixed_rows(
                viewer,
                group_row,
                cutout_rows.max(1),
                cols,
                Some(gap),
                &ends,
            ))
        });
        let rows = fixed.unwrap_or_else(|| {
            let layout = |heading, status| {
                if group_row {
                    self.group_and_tab_rows(viewer, cutout_rows, cols, gap, heading, status)
                } else {
                    let height = cutout_rows.max(1);
                    self.only_tab_row(viewer, height, cols, gap, heading, status)
                }
            };
            let heading = if over_ssh {
                marked_heading(layout)
            } else {
                Heading::LOCAL
            };
            layout(heading, Status::Hint)
        });
        for (index, row) in rows.into_iter().enumerate() {
            if index > 0 {
                frame.output.push_str("\r\n");
            }
            self.draw(&mut frame, row);
        }
        if let Some(connection) = connection
            && let Some((row, column)) = self.pointers.get(viewer)
            && target_in(&frame.regions, *row, *column) == Some(Target::Connection)
        {
            self.draw_tooltip(&mut frame, *connection, cutout_rows, cols);
        }
        frame
    }

    /// Draws what the SSH mark stands for over the parts beside it, which stay where they are. It keeps
    /// to the mark's side of a cutout, and takes all of the cutout's rows as a tile does.
    fn draw_tooltip(
        &self,
        frame: &mut Frame,
        connection: Connection,
        cutout_rows: usize,
        cols: usize,
    ) {
        let mut regions = frame.regions.iter();
        let Some(mark) = regions.find(|region| region.target == Target::Connection) else {
            return;
        };
        let Some(within) = connection.tooltip_columns(&mark.columns, cols) else {
            return;
        };
        let colors = self.mode.style.colors.ribbon_unselected;
        frame.connection_tooltip = true;
        let text = ellipsize(&connection.tooltip(within.len()), within.len());
        let text = self.label(&text, colors.base, colors.emphasis_1);
        let start = tooltip_start(&mark.columns, text.cols, &within);
        let rows = if mark.row < cutout_rows {
            0..cutout_rows
        } else {
            mark.row..mark.row + 1
        };
        let middle = rows.start + middle(1, rows.len());
        for row in rows {
            let line = if row == middle {
                text.clone()
            } else {
                center(Line::default(), text.cols, colors.emphasis_1)
            };
            frame.output.push_str(&move_to(row, start));
            frame.output.push_str(&line.ansi);
        }
    }

    /// What stands at both ends beside a cutout. Only the window, the names and the configured keys
    /// decide it, never the tabs, so that the tabs always have the same columns on each side. Returns
    /// nothing if the window is too narrow for that even without the ends.
    ///
    /// Each side keeps room for a tab and an overflow marker, and the right one for the button too. If
    /// it is short, the right end shrinks to its least columns, which have no room for keys beside the
    /// swap layout, and then goes. On the left the session name goes first. Over several rows the SSH
    /// mark takes its columns if it only fits there. In one row it fits after the host name wherever the
    /// session name does. Then the host name is shortened, and the mark goes last.
    fn fixed_ends(
        &self,
        gap: CutoutColumns,
        cols: usize,
        rows: usize,
        group_row: bool,
        over_ssh: bool,
    ) -> Option<FixedEnds> {
        let marker = room(&marker_label(usize::MAX, true));
        let button = " + ".len();
        let one_side = gap.hides_nothing();
        // The columns that the names and the slot can take.
        let (left, right) = if one_side {
            let free = cols.checked_sub(MIN_TAB_WIDTH + 2 * marker + button)?;
            (free, free)
        } else {
            (
                gap.start.checked_sub(MIN_TAB_WIDTH + marker)?,
                cols.checked_sub(gap.end + MIN_TAB_WIDTH + marker + button)?,
            )
        };
        let heading = |mark, session| Heading { mark, session };
        let mut headings = vec![];
        if over_ssh {
            headings.push(heading(Mark::AfterHost, true));
            if self.has_breadcrumb() {
                // It is a way back to the outer session, so it stays longer than the mark.
                headings.push(Heading::LOCAL);
            }
            headings.push(heading(Mark::AfterHost, false));
            if !self.session_label(Heading::LOCAL).is_empty() {
                headings.push(Heading::MARK_FOR_SESSION);
            }
        } else {
            headings.push(Heading::LOCAL);
        }
        // A shortened host name, with the mark if there is one.
        let short = |marked: bool| {
            let mark = if marked { self.mark() } else { Line::default() };
            let name = ellipsize(self.host_name(), left.saturating_sub(2 + mark.room()));
            if matches!(name.as_str(), "" | "…") {
                return None;
            }
            let mut line = self.host_label(&name);
            let label = line.cols;
            line.add(mark);
            Some(self.host_lines(line, label, rows, group_row))
        };
        let names = headings
            .into_iter()
            .map(|heading| self.fixed_names(heading, rows, group_row))
            .find(|names| names.room() <= left)
            .or_else(|| short(true).filter(|_| over_ssh))
            .or_else(|| {
                Some(self.fixed_names(heading(Mark::None, false), rows, group_row))
                    .filter(|names| names.room() <= left)
            })
            .or_else(|| short(false))
            .unwrap_or_else(|| Block::new(vec![Line::default(); rows]));
        let right = if one_side {
            right - names.room()
        } else {
            right
        };
        let slot = [self.slot_width(rows), MIN_SLOT]
            .into_iter()
            .find(|slot| *slot <= right)
            .unwrap_or(0);
        let status = self.slot(slot, rows, group_row);
        Some(FixedEnds { names, status })
    }

    /// Lays out the rows between these ends. If the cutout crosses the groups and the tabs, the ends
    /// span both.
    fn fixed_rows(
        &self,
        viewer: &Viewer,
        group_row: bool,
        height: usize,
        cols: usize,
        gap: Option<CutoutColumns>,
        ends: &FixedEnds,
    ) -> Vec<Row> {
        let part = |rows: Range<usize>| Ends {
            left: End::Shared(ends.names.part(rows.clone())),
            heading: Heading::LOCAL,
            right: End::Shared(ends.status.part(rows)),
            status: Status::Steady,
        };
        if !group_row {
            let ends = Ends {
                left: End::Shared(ends.names.clone()),
                right: End::Shared(ends.status.clone()),
                ..part(0..0)
            };
            let row = self.tab_row(viewer, 0, height, cols, gap, ends);
            return row.into_iter().collect();
        }
        let groups = self.group_row(viewer, cols, gap, part(0..1));
        let tabs = if height > 1 {
            self.tab_row(viewer, 1, height - 1, cols, gap, part(1..height))
        } else {
            let ends = Ends {
                left: End::Nothing,
                right: End::Nothing,
                ..part(0..0)
            };
            self.tab_row(viewer, 1, 1, cols, None, ends)
        };
        groups.into_iter().chain(tabs).collect()
    }

    /// The names at the left end, in as many lines as there are text rows.
    fn fixed_names(&self, heading: Heading, rows: usize, group_row: bool) -> Block {
        if rows > 1
            && let Some(names) = self.names(rows, heading)
        {
            return names;
        }
        let label = self.host_label(self.host_name()).cols;
        let mut block = self.host_lines(self.host_line(heading), label, rows, group_row);
        if rows == 1 && heading.session {
            for (line, target) in self.session_label(heading) {
                let start = block.lines[0].cols;
                block.lines[0].add(line);
                block.links.extend(target.map(|target| Link {
                    row: 0,
                    columns: start..block.lines[0].cols,
                    target,
                }));
            }
        }
        block
    }

    /// The host's line alone, whose first `label` columns are its label. It is in the middle, but
    /// beside the groups if there are only one row of them and one of tabs.
    fn host_lines(&self, line: Line, label: usize, rows: usize, group_row: bool) -> Block {
        if !group_row || rows > 2 {
            return self.host_block(line, label, rows);
        }
        let blank = self.padding(line.cols);
        let mut block = self.host_block(line, label, 1);
        block.lines.resize(rows, blank);
        block
    }

    fn has_breadcrumb(&self) -> bool {
        let session = self.session_label(Heading::LOCAL);
        session
            .iter()
            .any(|(_, target)| *target == Some(Target::HostSession))
    }

    /// The columns kept at the right end beside a cutout, whatever is shown there.
    fn slot_width(&self, rows: usize) -> usize {
        if self.hide_swap_layout {
            return MIN_SLOT;
        }
        let layout = SWAP_NAME_COLUMNS + self.ribbon_padding();
        let keys = self.steady_swap_keys();
        let keys = if keys.is_empty() {
            0
        } else {
            component_keys(&keys, 0, false).room()
        };
        let width = if rows > 1 {
            layout.max(keys)
        } else {
            layout + keys
        };
        width.max(MIN_SLOT)
    }

    /// The hint, swap layout or scroll position at the right edge of this many columns. A single line
    /// is where [`Self::host_lines`] has one.
    fn slot(&self, width: usize, rows: usize, group_row: bool) -> Block {
        let content = self.slot_content(width, rows);
        let mut lines = content.map_or_else(|| vec![Line::default()], |content| content.lines);
        if lines.len() < rows && group_row {
            lines = self.body(lines, rows);
        }
        let lines = lines.into_iter().map(|line| {
            let mut padded = self.padding(width.saturating_sub(line.cols));
            padded.add(line);
            padded
        });
        Block::new(lines.collect())
    }

    /// The first of the hint, the swap layout with its keys, that without them and the scroll position
    /// that fits.
    fn slot_content(&self, width: usize, rows: usize) -> Option<Block> {
        if let Some(hint) = self.hint(width, true).filter(|hint| hint.room() <= width) {
            return Some(hint.into());
        }
        if let Some(name) = self.swap_layout_name(&self.tabs[self.active], self.scroll.is_some()) {
            let keys = self.swap_keys(self.mode.mode);
            return [keys.as_slice(), &[]].into_iter().find_map(|keys| {
                let beside = if rows > 1 || keys.is_empty() {
                    0
                } else {
                    component_keys(keys, 0, false).room()
                };
                let budget = width.checked_sub(self.ribbon_padding() + beside)?;
                if budget < room(&name).min(SWAP_NAME_COLUMNS) {
                    return None;
                }
                Some(self.swap_indicator(&ellipsize(&name, budget), keys, rows))
                    .filter(|block| block.room() <= width)
            });
        }
        let (position, length) = self.scroll?;
        [
            format!("[ SCROLL {position}/{length} ]"),
            format!("[ {position}/{length} ]"),
            format!("{position}/{length}"),
        ]
        .into_iter()
        .find(|text| text.len() <= width)
        .map(|text| self.scroll_label(&text))
    }

    /// Lays out the tabs without a group row.
    fn only_tab_row(
        &self,
        viewer: &Viewer,
        height: usize,
        cols: usize,
        gap: Option<CutoutColumns>,
        heading: Heading,
        status: Status,
    ) -> Vec<Row> {
        let ends = Ends {
            left: End::Own,
            heading,
            right: End::Own,
            status,
        };
        let row = self.tab_row(viewer, 0, height, cols, gap, ends);
        row.into_iter().collect()
    }

    /// Lays out the groups, with the names and the status beside them, and the tabs under them.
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
        let ends = |end: fn() -> End| Ends {
            left: end(),
            heading,
            right: end(),
            status,
        };
        let groups = self.group_row(viewer, cols, gap, ends(|| End::Own));
        let tabs = ends(|| End::Nothing);
        let tabs = self.tab_row(viewer, 1, height.max(1), cols, tab_gap, tabs);
        groups.into_iter().chain(tabs).collect()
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

    fn group_row(
        &self,
        viewer: &Viewer,
        cols: usize,
        gap: Option<CutoutColumns>,
        ends: Ends,
    ) -> Option<Row> {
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
            plain: &|index, budget| self.group_tile(index, &self.groups[index], budget, flat),
            button: &|index, cols| {
                self.group_tile(index, &self.groups[index], cols.saturating_sub(2), true)
            },
            index_at: &|position| {
                let index = self
                    .all_tabs
                    .binary_search_by_key(position, |tab| tab.position)
                    .ok()?;
                let id = group(&self.all_tabs[index]).id;
                self.groups.iter().position(|group| group.id == id)
            },
            target: Target::Group,
            plus: Target::NewGroup,
        };
        self.row(viewer, &strip, cols, gap)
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
            plain: &|tab, budget| {
                self.tab_tile(tab, TabWidth::PlainName(budget), height, flat, index > 0)
            },
            button: &|tab, cols| self.tab_tile(tab, TabWidth::Button(cols), height, true, false),
            // Positions outside the current group have no match.
            index_at: &|position| {
                self.tabs
                    .binary_search_by_key(position, |tab| tab.position)
                    .ok()
            },
            target: Target::Tab,
            plus: Target::NewTab,
        };
        self.row(viewer, &strip, cols, gap)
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
        let history = self.focus_history.get(viewer).into_iter().flatten();
        let order = history.filter_map(|(_, position)| (strip.index_at)(position));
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

    /// Lays the tabs or groups out between fixed ends. Reserves the markers before measuring any titles.
    fn fixed_row(
        &self,
        viewer: &Viewer,
        strip: &Strip,
        cols: usize,
        gap: CutoutColumns,
        names: &Block,
        status: &Block,
    ) -> Option<Row> {
        let mut row = Row::new(strip);
        row.push(names.clone(), None);
        let (left, start) = if gap.hides_nothing() {
            (0, row.cols)
        } else {
            (gap.start.checked_sub(row.cols)?, gap.end)
        };
        let button = self.button(strip).cols();
        let right = cols.checked_sub(start + button + status.cols())?;
        let spaces = Spaces { left, right };
        let (range, free) = self.notch_range(viewer, strip, spaces)?;
        row.visible = Visible {
            tiles: range.clone(),
            left_marker: range.start > 0,
            right_marker: range.end < strip.count,
        };
        let middle = range.start + free.tabs_on_left(range.len());
        if range.start > 0 {
            let marker = self.marker(range.start, true, strip);
            row.target(marker.block(), (strip.target)(range.start - 1));
        }
        for (indices, width) in [
            (range.start..middle, free.left),
            (middle..range.end, free.right),
        ] {
            let count = indices.len();
            for (offset, index) in indices.enumerate() {
                let cols = width / count + usize::from(offset < width % count);
                let mut tile = (strip.button)(index, cols);
                tile.width = cols;
                row.target(tile.block(), (strip.target)(index));
            }
            row.cols = row.cols.max(gap.end);
        }
        if range.end < strip.count {
            let marker = self.marker(strip.count - range.end, false, strip);
            row.target(marker.block(), (strip.target)(range.end));
        }
        row.place(self.button(strip), Some(strip.plus), start + spaces.right);
        row.place(status.clone(), None, cols - status.cols());
        Some(row)
    }

    /// Lays a strip out, or returns nothing if the cutout leaves it no room.
    fn row(
        &self,
        viewer: &Viewer,
        strip: &Strip,
        cols: usize,
        gap: Option<CutoutColumns>,
    ) -> Option<Row> {
        if let (Some(gap), Some(names), Some(status)) =
            (gap, strip.ends.left.shared(), strip.ends.right.shared())
        {
            return self.fixed_row(viewer, strip, cols, gap, names, status);
        }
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
    /// side widen to fill it. This is for windows too narrow for fixed ends.
    fn split_row(
        &self,
        strip: &Strip,
        sides: &Sides,
        cols: usize,
        gap: CutoutColumns,
    ) -> Option<Row> {
        let right_columns = cols.checked_sub(gap.end)?;
        let whole = Spaces {
            left: gap.start,
            right: right_columns,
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
        let button_room = self.button(strip).room();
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
            .filter(|height| strip.ends.left.own() && *height > 1)
            .and_then(|height| self.names(height, strip.ends.heading))
            .filter(|names| {
                names.cols() <= gap.start || self.host_line(strip.ends.heading).cols > gap.start
            });
        let (mut row, spaces) = [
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
        .unwrap_or_else(|| (Row::new(strip), whole));

        // Shorten the active name for the usual controls, but not for a hint, which soon goes.
        let own_status = strip.ends.right.own();
        let indicator = own_status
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
        // As in wider windows, the button does not give way to the status.
        let beside_button = spare.and_then(|spare| spare.checked_sub(button_room));
        let status = beside_button.and_then(|room| {
            self.hint(room, true)
                .filter(|_| own_status && strip.ends.status == Status::Hint)
                .map(Block::from)
                .into_iter()
                .chain(indicator)
                .find(|status| status.room() <= room)
        });
        let status_width = status.as_ref().map_or(0, Block::room);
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
        let controls: Vec<_> = with_button
            .then(|| (self.button(strip), Some(strip.plus)))
            .into_iter()
            .chain(status.map(|status| (status, None)))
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
            let marker = self.marker(start, true, strip);
            shown.push((marker, target(start - 1), false));
        }
        let tabs = tiles.into_iter().enumerate().take(end).skip(start);
        shown.extend(tabs.map(|(index, tile)| (tile, target(index), true)));
        if visible.right_marker {
            let marker = self.marker(hidden, false, strip);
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

        let button = self.button(strip);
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

    /// The plus button. It continues the alternating backgrounds of tabs without arrow fonts.
    fn button(&self, strip: &Strip) -> Block {
        let highlighted = if self.mode.capabilities.arrow_fonts {
            strip.count % 2 == 1
        } else {
            self.hovered == Some(strip.plus)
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
        let mut below_host = vec![];
        for (line, target) in session {
            let start = bottom.cols;
            bottom.add(line);
            below_host.extend(target.map(|target| (start..bottom.cols, target)));
        }
        let top = self.host_line(heading);
        let host = self.host_label(self.host_name()).cols;
        let (top_cols, bottom_cols) = (top.cols, bottom.cols);
        let mut block = stack(top, bottom, height, self.background());
        let (above, below) = stacked_rows(height);
        // A label with a shortened name is already where the whole name was.
        let named = bottom_cols.checked_sub(1).and_then(name_beside_mark);
        let marked = |(_, target): &(_, Target)| *target == Target::Connection;
        if named.is_none() && below_host.iter().any(marked) {
            // Centered like the name it stands for.
            let line = &mut block.lines[below];
            let start = line.cols.saturating_sub(ICON_COLS) / 2;
            *line = self.mark_for(line, start);
            below_host.clear();
            block.links.push(Link {
                row: below,
                columns: start..start + MARK_COLS,
                target: Target::Connection,
            });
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
            .push(link(above, top_cols, 0..host, Target::HostName));
        if top_cols > host {
            let mark = link(above, top_cols, host..top_cols, Target::Connection);
            block.links.push(mark);
        }
        let below_host = below_host.into_iter();
        block
            .links
            .extend(below_host.map(|(columns, target)| link(below, bottom_cols, columns, target)));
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
        self.name(MARK, color, "")
    }

    /// The mark after this many blank columns, in the place of this line with the session name and
    /// measured like it, so that nothing else moves. A line that is too short for it stays.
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

    /// What follows the mark in the columns of the label with the whole session name: the start of the
    /// name, or blanks if too little of it would be left to read. With the mark it is measured like the
    /// label, so that nothing else moves. This is nothing if the label has no room for the mark.
    fn beside_mark(&self, name: &str, label: &Line) -> Option<Line> {
        let cols = label.cols.checked_sub(MARK_COLS)?;
        let mut line = name_beside_mark(label.cols).map_or_else(Line::default, |room| {
            self.session_name(&ellipsize(name, room))
        });
        line.add(self.padding(cols.checked_sub(line.cols)?));
        line.len = label.len.checked_sub(MARK_COLS)?;
        Some(line)
    }

    /// The label of a session name without a breadcrumb.
    fn session_name(&self, name: &str) -> Line {
        let color = self.mode.style.colors.text_unselected.base;
        self.name(&format!("({name}) "), color, "1")
    }

    /// The host's line alone in this many text rows. The first `cols` columns are the name's label, and
    /// the others the mark. Their targets and the highlight take all the rows, because a native window
    /// can show the line between two.
    fn host_block(&self, line: Line, cols: usize, height: usize) -> Block {
        let mut blank = center(Line::default(), cols, self.host_background());
        blank.add(self.padding(line.cols - cols));
        // Measured like the name, so that it takes no more room than in a single row.
        blank.len = line.len;
        let targets = [
            (0..cols, Target::HostName),
            (cols..line.cols, Target::Connection),
        ];
        let mut lines = vec![blank; height];
        lines[middle(1, height)] = line;
        let links = (0..height).flat_map(|row| {
            let targets = targets.iter().filter(|(columns, _)| !columns.is_empty());
            targets.map(move |(columns, target)| Link {
                row,
                columns: columns.clone(),
                target: *target,
            })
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
            let label = self.session_name(&name);
            if heading.mark == Mark::ForSession
                && let Some(rest) = self.beside_mark(&name, &label)
            {
                return vec![(self.mark(), Some(Target::Connection)), (rest, None)];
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
        let background = if !selected && !dim && self.hovered == Some(Target::Group(index)) {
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
        // Beside a cutout the colors are the same: the window draws edges between flat tiles.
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
        let title = if tab.active && self.mode.mode == InputMode::RenameTab && tab.name.is_empty() {
            TabTitle::of("Enter name...".into())
        } else {
            // The name is cut for a plain row. Beside a cutout there can be room for more, but
            // tabs of different widths have it only over several rows.
            let roomy = match width {
                TabWidth::NameBudget(_) => flat && height > 1,
                TabWidth::PlainName(_) => false,
                TabWidth::Button(_) => true,
            };
            match tab.title.as_ref().filter(|_| roomy) {
                Some(title) => clean(title),
                None => TabTitle::of(strip_control_characters(&tab.name).into_owned()),
            }
        };
        let flags = format!("{state}{bell}");
        let mut clients = (!tab.other_focused_clients.is_empty()).then(|| client_slots(tab));
        let (lines, shown) = match width {
            TabWidth::NameBudget(budget) | TabWidth::PlainName(budget) => {
                let shortest = if tab.active { SHORTEST_NAME } else { 0 };
                wrap(&title, &flags, budget, height, shortest)
            },
            TabWidth::Button(cols) => {
                let mut budget = cols - 2;
                let shortest = room(&title.whole()).min(SHORTEST_NAME);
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
                    wrap(&title, &flags, budget, height, shortest)
                } else if height > 1 {
                    let (mut lines, shown) = wrap(&title, "", budget, height - 1, shortest);
                    let state = ellipsize(state.trim_start(), budget - bell.len());
                    lines.push(state + bell);
                    (lines, shown)
                } else {
                    wrap(&title, compact, budget, height, shortest)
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

    /// Stands for the hidden tiles on one side.
    fn marker(&self, hidden: usize, left: bool, strip: &Strip) -> Tile {
        let colors = &self.mode.style.colors.ribbon_unselected;
        let background = colors.background;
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

    /// The swap layout and its keys, or the active pane's scroll position. Over several text rows, the
    /// keys are above the layout.
    fn indicator(&self, height: usize, status: Status) -> Option<Block> {
        let steady = status == Status::Steady;
        let scroll = self.scroll.filter(|_| status == Status::Hint);
        let tab = &self.tabs[self.active];
        let name = if steady {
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
            return Some(self.swap_indicator(&name, &keys, height));
        }
        scroll.map(|position| self.scroll_indicator(position))
    }

    fn ribbon_padding(&self) -> usize {
        2 + 2 * self.edge_width(false)
    }

    fn swap_indicator(&self, name: &str, keys: &[KeyWithModifier], height: usize) -> Block {
        let dim = dimmed(&self.mode);
        let mut text = Text::new(name);
        if dim {
            text = text.disabled();
        } else if !self.tabs[self.active].is_swap_layout_dirty {
            text = text.selected();
        }
        let padding = self.ribbon_padding();
        let layout = if height > 1 {
            self.flat_ribbon(name)
        } else {
            Line::encoded(
                serialize_ribbon(&text),
                width(name) + padding,
                grid_width(name) + padding,
            )
        };
        if keys.is_empty() {
            return layout.into();
        }
        let mut keys = component_keys(keys, 0, dim);
        if height > 1 {
            keys.ansi.push_str(COMPONENT_END);
            return stack(keys, layout, height, self.background());
        }
        keys.add(layout);
        keys.into()
    }

    /// Looks like a ribbon, but is not marked as a button. Among several text rows a native window
    /// would keep a lower button in its row, and moves other text to the middle of the bar.
    fn flat_ribbon(&self, name: &str) -> Line {
        let colors = &self.mode.style.colors;
        let selected = !dimmed(&self.mode) && !self.tabs[self.active].is_swap_layout_dirty;
        let palette = if selected {
            &colors.ribbon_selected
        } else {
            &colors.ribbon_unselected
        };
        let (face, outer) = (palette.background, self.background());
        let arrow = self.edge(false);
        let mut line = paint(arrow, Some(outer), face, "");
        line.add(self.label(&format!(" {name} "), palette.base, face));
        line.add(paint(arrow, Some(face), outer, ""));
        line
    }

    fn scroll_indicator(&self, (position, length): (usize, usize)) -> Block {
        self.scroll_label(&format!("[ SCROLL {position}/{length} ]"))
    }

    fn scroll_label(&self, text: &str) -> Block {
        let position = self.label(
            text,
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

fn target_in(regions: &[Region], row: isize, column: usize) -> Option<Target> {
    let row = usize::try_from(row).ok()?;
    regions
        .iter()
        .find(|region| region.row == row && region.columns.contains(&column))
        .map(|region| region.target)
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
        .checked_sub(MARK_COLS + "() ".len())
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

/// A title as the bar can show it.
fn clean(title: &TabTitle) -> TabTitle {
    let clean = |text: &str| strip_control_characters(text).into_owned();
    TabTitle {
        before: clean(&title.before),
        names: title.names.iter().map(|name| clean(name)).collect(),
        // Some end in a blank, which would take a column from the name.
        after: clean(title.after.trim_end()),
        after_short: clean(title.after_short.trim_end()),
    }
}

/// A title in at most this many columns. What stands around the name stays whole while that leaves
/// enough of the name to read.
fn shorten(title: &TabTitle, columns: usize) -> String {
    let whole = title.whole();
    if room(&whole) <= columns {
        return whole;
    }
    let around = room(&title.before) + room(&title.after_short);
    match columns.checked_sub(around) {
        Some(left) if left >= MIN_NAME_BUDGET => {
            let names = title.names_within(left, true, ellipsize);
            format!("{}{names}{}", title.before, title.after_short)
        },
        _ => ellipsize(&whole, columns),
    }
}

/// A title and its flags in at most this many lines, and how much of the title they show. A title too
/// long for one line takes the narrowest lines that hold all of it, between words if it can. The
/// flags stay together at the end. When nothing holds the whole title, the lines show as much of it as
/// they can. Beside flags that are too wide for that, the last one keeps `shortest` columns of it.
fn wrap(
    title: &TabTitle,
    flags: &str,
    budget: usize,
    height: usize,
    shortest: usize,
) -> (Vec<String>, Shown) {
    let name = title.whole();
    let beside_flags = budget.saturating_sub(room(flags)).max(shortest);
    if height <= 1 || room(&name) <= beside_flags {
        let short = shorten(title, beside_flags);
        let shown = if short == name {
            Shown::OneLine
        } else {
            Shown::Short
        };
        return (vec![short + flags], shown);
    }
    // No line can be narrower than an even share. Each break can drop a blank.
    let least = room(&name).saturating_sub(height - 1).div_ceil(height);
    let whole = |breaks| {
        (least.max(1)..=budget).find_map(|columns| lines(&name, flags, columns, height, breaks))
    };
    if let Some(lines) = whole(Break::Words).or_else(|| whole(Break::LongWords)) {
        return (lines, Shown::Wrapped);
    }
    if let Some(lines) = whole(Break::Anywhere) {
        return (lines, Shown::Split);
    }
    if room(flags) <= budget {
        let most = (budget * height + height - 1).saturating_sub(room(flags));
        let short = (1..=most).rev().find_map(|columns| {
            let short = shorten(title, columns);
            let fill = |breaks| lines(&short, flags, budget, height, breaks);
            // Breaks between words never hold more than these.
            let anywhere = fill(Break::Anywhere)?;
            let words = fill(Break::Words).or_else(|| fill(Break::LongWords));
            Some(words.unwrap_or(anywhere))
        });
        if let Some(lines) = short {
            return (lines, Shown::Short);
        }
    }
    // The flags alone are too wide.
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

/// The lines, of at most this many columns, that hold all of a text with these breaks and the flags
/// after it.
fn lines(
    text: &str,
    flags: &str,
    columns: usize,
    height: usize,
    breaks: Break,
) -> Option<Vec<String>> {
    let mut lines = vec![];
    let mut rest = text.trim();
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
