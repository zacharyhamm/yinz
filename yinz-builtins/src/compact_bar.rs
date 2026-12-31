//! Compact bar frames and tooltip layout for a client appearance and keymap.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    ops::Range,
};

use yinz_plugin_sdk::{
    types::{
        data::{
            BareKey, ClientId, CopyDestination, EventType, InputMode, KeyWithModifier,
            MessageToPlugin, ModeInfo, Mouse, NewPluginArgs, PaletteColor, PaneId, TabInfo,
        },
        geometry::{FloatingPaneCoordinates, PercentOrFixed::Fixed},
        graphemes::{clusters, strip_control_characters},
        input::actions::Action,
        internal_ids::{PluginId, TabNumber, TabPosition},
        multiplayer::ColorSlot,
        tab_bar::{cell_width, QuicStats},
        ui_components::mark_button,
    },
    ui::{serialize_text, Text},
    Actor, Capabilities, Event, Host, PipeMessage, Plugin, PluginCommand,
};

use crate::{
    common_ui::{color_sgr_params, ColorTarget},
    connection::{move_to, tooltip_start, Connection, ICON, MARK, MARK_COLS},
    tab_bar::{viewer, Viewer, SHORTEST_NAME},
};

#[path = "compact_tooltip.rs"]
mod tooltip;
pub use tooltip::TooltipLayout;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Tab(TabPosition),
    /// The host name's label as it is drawn, without the SSH mark after it.
    HostName,
    /// The SSH mark. It has a tooltip and does nothing on a click.
    Connection,
    HostSession,
}

/// Pane-local input region on row zero.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Region {
    pub columns: Range<usize>,
    pub target: Target,
}

#[derive(Debug, Default)]
pub struct BarFrame {
    pub output: String,
    pub regions: Vec<Region>,
}

#[derive(Clone, Default)]
struct Run {
    text: String,
    width: usize,
}

impl Run {
    fn append(&mut self, next: Self) {
        self.width += next.width;
        self.text.push_str(&next.text);
    }

    fn target(&mut self, next: Self, target: Target, regions: &mut Vec<Region>) {
        let start = self.width;
        self.append(next);
        regions.push(Region {
            columns: start..self.width,
            target,
        });
    }
}

fn paint(text: &str, fg: Option<PaletteColor>, bg: PaletteColor, attrs: &[u8]) -> Run {
    if text.is_empty() {
        return Run::default();
    }
    let mut codes = attrs.to_vec();
    if let Some(fg) = fg {
        codes.extend(color_sgr_params(fg, ColorTarget::Foreground));
    }
    codes.extend(color_sgr_params(bg, ColorTarget::Background));
    let codes = codes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(";");
    Run {
        text: format!("\x1b[{codes}m{text}\x1b[0m"),
        width: cell_width(text),
    }
}

fn zero_cell(ch: char) -> bool {
    cell_width(ch.encode_utf8(&mut [0; 4])) == 0
}

fn literal(text: &str) -> Cow<'_, str> {
    let text = strip_control_characters(text);
    if text.starts_with(zero_cell) {
        // Give a leading combining mark a base inside its own segment.
        Cow::Owned(format!("◌{text}"))
    } else {
        text
    }
}

fn key_label(key: &KeyWithModifier) -> String {
    let mut label = key.to_string();
    if let BareKey::Char(ch) = key.bare_key
        && (zero_cell(ch) || strip_control_characters(ch.encode_utf8(&mut [0; 4])).is_empty())
    {
        label.truncate(label.len() - ch.len_utf8());
        label.extend(ch.escape_unicode());
    }
    label
}

fn clip(text: &str, cols: usize) -> Cow<'_, str> {
    if cols == 0 {
        return "".into();
    }
    if cell_width(text) <= cols {
        return text.into();
    }
    let mut remaining = cols - cell_width("…");
    let mut end = 0;
    for (cluster, _) in clusters(text) {
        let width = cell_width(cluster);
        if width > remaining {
            break;
        }
        remaining -= width;
        end += cluster.len();
    }
    format!("{}…", &text[..end]).into()
}

pub(super) fn dimmed(mode: &ModeInfo) -> bool {
    mode.session_dimmed == Some(true) || mode.session_ascended == Some(true)
}

pub(super) fn edge(mode: &ModeInfo) -> &'static str {
    if mode.capabilities.arrow_fonts {
        ""
    } else {
        ""
    }
}

/// A button between its two arrows. Everything before the right arrow is its face.
fn tile(
    mode: &ModeInfo,
    body: Run,
    background: PaletteColor,
    edge_attrs: &[u8],
    pressed: bool,
) -> Run {
    let outer = mode.style.colors.text_unselected.background;
    let mut run = paint(edge(mode), Some(outer), background, edge_attrs);
    run.append(body);
    run.text = mark_button(&run.text, pressed, false);
    run.append(paint(edge(mode), Some(background), outer, edge_attrs));
    run
}

fn ribbon(mode: &ModeInfo, label: &str, selected: bool) -> Run {
    let colors = mode.style.colors;
    let palette = if selected {
        colors.ribbon_selected
    } else {
        colors.ribbon_unselected
    };
    tile(
        mode,
        paint(
            &format!(" {label} "),
            Some(palette.base),
            palette.background,
            &[1],
        ),
        palette.background,
        &[1],
        selected,
    )
}

fn breadcrumb(mode: &ModeInfo, cols: usize) -> Option<(Run, Run)> {
    if mode.style.hide_session_name
        || mode.host_fullscreen != Some(true)
        || mode.session_ancestry.is_empty()
    {
        return None;
    }
    let name = literal(mode.session_name.as_ref()?.as_str());
    let ancestors = mode
        .session_ancestry
        .iter()
        .map(|name| literal(name.as_str()))
        .collect::<Vec<_>>()
        .join(" ▸ ");
    let palette = mode.style.colors.text_unselected;
    let dim = dimmed(mode);
    let base = (!dim).then_some(palette.base);
    let ancestor = paint(
        &format!("({ancestors} ▸ "),
        base,
        palette.background,
        if dim { &[2] } else { &[3] },
    );
    let child_budget = cols.checked_sub(ancestor.width + cell_width(") "))?;
    if child_budget == 0 && !name.is_empty() {
        return None;
    }
    let attrs = if dim { [2] } else { [1] };
    let mut child = paint(
        &clip(&name, child_budget),
        (!dim).then_some(palette.emphasis_0),
        palette.background,
        &attrs,
    );
    child.append(paint(") ", base, palette.background, &attrs));
    Some((ancestor, child))
}

/// Where the SSH mark is.
#[derive(Clone, Copy)]
enum Mark<'a> {
    /// Also beside a shortened host name, with or without a session name after it.
    None,
    /// After the host name, if the tabs keep the tiles they have in this layout.
    AfterHost(&'a TabLayout),
    /// In the columns of the session name, if that is shown, with as much of the name after it as fits
    /// there. A name that would leave too little to read is left out. A breadcrumb stays as it is.
    ForSession,
}

/// The host name, breadcrumb or session name and mode label. This is nothing if the SSH mark should
/// be after the host name and does not fit there together with the breadcrumb and the mode label.
fn prefix(
    mode: &ModeInfo,
    hostname: &str,
    mark: Mark,
    breadcrumb: Option<(Run, Run)>,
    mut locked_session_budget: Option<usize>,
    mut fits: impl FnMut(usize) -> bool,
    regions: &mut Vec<Region>,
) -> Option<Run> {
    let palette = mode.style.colors.text_unselected;
    let dim = dimmed(mode);
    let attrs = if dim { [3] } else { [1] };
    let label = format!(" {:?} ", mode.mode).to_ascii_uppercase();
    let mut run = Run::default();
    let host = paint(hostname, Some(palette.base), palette.background, &attrs);
    if host.width > 0 {
        run.target(host, Target::HostName, regions);
    }
    // The session name may not take the label's room from the mark.
    let mut beside_session = 0;
    let paint_mark = |text: &str| {
        let attrs: &[u8] = if dim { &[3] } else { &[] };
        paint(text, Some(palette.base), palette.background, attrs)
    };
    if let Mark::AfterHost(_) = mark {
        let mark = paint_mark(MARK);
        if let Some(budget) = &mut locked_session_budget {
            *budget = budget.checked_sub(mark.width)?;
        } else {
            beside_session = cell_width(&label);
            let breadcrumb = breadcrumb
                .as_ref()
                .map_or(0, |(ancestor, child)| ancestor.width + child.width);
            if !fits(run.width + mark.width + breadcrumb + beside_session) {
                return None;
            }
        }
        run.target(mark, Target::Connection, regions);
    }
    if let Some((ancestor, child)) = breadcrumb {
        run.target(ancestor, Target::HostSession, regions);
        run.append(child);
    } else if !mode.style.hide_session_name
        && let Some(name) = &mode.session_name
        && !(mode.host_fullscreen == Some(true) && !mode.session_ancestry.is_empty())
    {
        let name = literal(name.as_str());
        let name = match locked_session_budget {
            Some(budget) if budget >= 2 + usize::from(!name.is_empty()) => {
                Some(clip(&name, budget - 2))
            },
            Some(_) => None,
            None => fits(run.width + cell_width(&name) + 2 + beside_session).then_some(name),
        };
        if let Some(name) = name {
            let paint_name = |name: &str| {
                let name = format!("({name})");
                paint(&name, Some(palette.base), palette.background, &attrs)
            };
            let whole = paint_name(&name);
            // As wide as the name, so that nothing else moves.
            let end = run.width + whole.width;
            let mark = match mark {
                Mark::ForSession if whole.width >= MARK_COLS => Some(MARK),
                Mark::ForSession if whole.width >= cell_width(ICON) => Some(ICON),
                _ => None,
            };
            if let Some(mark) = mark {
                run.target(paint_mark(mark), Target::Connection, regions);
                let room = (end - run.width).saturating_sub("()".len());
                if room >= SHORTEST_NAME {
                    run.append(paint_name(&clip(&name, room)));
                }
                // A wide character can leave a column unused.
                run.append(paint_mark(&" ".repeat(end - run.width)));
            } else {
                run.append(whole);
            }
        }
    }
    if locked_session_budget.is_some() || fits(run.width + cell_width(&label)) {
        let color = match mode.mode {
            _ if dim => palette.base,
            InputMode::Locked => palette.emphasis_3,
            InputMode::Normal => palette.emphasis_2,
            _ => palette.emphasis_0,
        };
        run.append(paint(&label, Some(color), palette.background, &attrs));
    }
    Some(run)
}

fn tab_title<'a>(mode: &ModeInfo, tab: &'a TabInfo) -> Cow<'a, str> {
    if tab.active && mode.mode == InputMode::RenameTab && tab.name.is_empty() {
        "Enter name...".into()
    } else {
        literal(&tab.name)
    }
}

/// The color slots of the other clients focused on a tab. An older host sends no slots, and
/// its client IDs are the slots.
pub(super) fn client_slots(tab: &TabInfo) -> Vec<ColorSlot> {
    if tab.other_focused_client_slots.is_empty() {
        tab.other_focused_clients
            .iter()
            .filter_map(|id| u8::try_from(id.get()).ok().and_then(ColorSlot::new))
            .collect()
    } else {
        tab.other_focused_client_slots
            .iter()
            .flatten()
            .copied()
            .collect()
    }
}

fn tab(mode: &ModeInfo, tab: &TabInfo, alternate: bool, title_budget: usize, cols: usize) -> Run {
    let colors = mode.style.colors;
    let dim = dimmed(mode);
    let palette = if tab.active && !dim {
        colors.ribbon_selected
    } else {
        colors.ribbon_unselected
    };
    let bg = if !dim && !tab.active && alternate && mode.capabilities.arrow_fonts {
        palette.emphasis_1
    } else {
        palette.background
    };
    let fg = if !dim && tab.is_flashing_bell {
        palette.emphasis_3
    } else {
        palette.base
    };
    let attrs = if dim { [3] } else { [1] };
    let flag = if tab.is_fullscreen_active {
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
    let mut flags = format!("{flag}{bell}");
    let name = tab_title(mode, tab);

    let mut players = Run::default();
    if !tab.other_focused_clients.is_empty() {
        players.append(paint("[", Some(fg), bg, &attrs));
        for slot in client_slots(tab) {
            let (primary, secondary) = slot.colors(colors.multiplayer_user_colors);
            players.append(paint(" ", Some(secondary), primary, &[]));
        }
        players.append(paint("]", Some(fg), bg, &attrs));
    }
    let body_cols = cols.saturating_sub(2 + 2 * cell_width(edge(mode)));
    let budget = title_budget
        .min(body_cols.saturating_sub(players.width))
        .saturating_sub(cell_width(&flags));
    let mut title = clip(&name, budget);
    if tab.active && title != name && matches!(title.as_ref(), "" | "…") {
        title = clip(&name, title_budget.min(body_cols));
        let spare = body_cols - cell_width(&title);
        if cell_width(&flags) > spare {
            flags.clear();
        }
        if players.width > spare - cell_width(&flags) {
            players = Run::default();
        }
    }
    let mut body = paint(&format!(" {title}{flags} "), Some(fg), bg, &attrs);
    body.append(players);
    tile(mode, body, bg, &[], tab.active && !dim)
}

pub(super) fn marker_label(count: usize, left: bool) -> String {
    let count = if count < 10_000 {
        count.to_string()
    } else {
        "many".into()
    };
    if left {
        format!(" ← +{count} ")
    } else {
        format!(" +{count} → ")
    }
}

fn marker_width(hidden: usize, left: bool, edge_width: usize) -> usize {
    if hidden == 0 {
        0
    } else {
        cell_width(&marker_label(hidden, left)) + 2 * edge_width
    }
}

fn visible_tabs(
    widths: &[usize],
    active: usize,
    cols: usize,
    edge_width: usize,
) -> (Range<usize>, bool) {
    let total = widths.iter().sum::<usize>();
    if total <= cols {
        return (0..widths.len(), false);
    }
    let full_left = widths[..active].iter().sum::<usize>();
    let full_right = total - full_left - widths[active];
    let marker_width = |hidden, left| marker_width(hidden, left, edge_width);
    let (mut start, mut end) = (active, active + 1);
    let (mut left, mut right) = (0, 0);
    loop {
        let used = widths[active] + left + right;
        let before = marker_width(start, true);
        let after = marker_width(widths.len() - end, false);
        // A whole side can fit by removing its marker, or expose more than the next tile.
        let left_candidate = if start == 0 {
            None
        } else {
            let next = start - 1;
            let adjacent_fits = used + widths[next] + marker_width(next, true) + after <= cols;
            let full_fits = widths[active] + full_left + right + after <= cols;
            if full_fits && (!adjacent_fits || start > 2) {
                Some((0, full_left))
            } else {
                adjacent_fits.then_some((next, left + widths[next]))
            }
        };
        let right_candidate = if end == widths.len() {
            None
        } else {
            let hidden = widths.len() - end;
            let adjacent_fits =
                used + widths[end] + before + marker_width(hidden - 1, false) <= cols;
            let full_fits = widths[active] + left + full_right + before <= cols;
            if full_fits && (!adjacent_fits || hidden > 2) {
                Some((widths.len(), full_right))
            } else {
                adjacent_fits.then_some((end + 1, right + widths[end]))
            }
        };
        match (left_candidate, right_candidate) {
            // Each surviving marker already exposes the nearest hidden tab.
            (Some(candidate), _)
                if right_candidate.is_none_or(|(next, _)| {
                    let left_gain = start - candidate.0 - usize::from(candidate.0 == 0);
                    let right_gain = next - end - usize::from(next == widths.len());
                    left_gain > right_gain || (left_gain == right_gain && left <= right)
                }) =>
            {
                (start, left) = candidate;
            },
            (_, Some(candidate)) => (end, right) = candidate,
            _ => return (start..end, used + before + after <= cols),
        }
    }
}

#[derive(Clone)]
struct TabLayout {
    tiles: Vec<Run>,
    visible: Range<usize>,
    markers: bool,
    width: usize,
}

impl TabLayout {
    fn targets(&self) -> Range<usize> {
        if self.markers {
            self.visible.start.saturating_sub(1)..(self.visible.end + 1).min(self.tiles.len())
        } else {
            self.visible.clone()
        }
    }

    fn keeps_targets(&self, required: &Self) -> bool {
        let current = self.targets();
        let required = required.targets();
        current.start <= required.start && current.end >= required.end
    }

    /// Whether each tab with its own tile in the other layout has one here too, with the markers
    /// kept unless nothing is hidden. For `keeps_targets` a marker is enough.
    fn keeps_tiles(&self, required: &Self) -> bool {
        self.visible.start <= required.visible.start
            && self.visible.end >= required.visible.end
            && (self.markers || !required.markers || self.visible.len() == self.tiles.len())
    }
}

fn nested_hint(mode: &ModeInfo, budget: usize) -> Run {
    let ascend = mode.session_dimmed == Some(true);
    let (keys, label, fallback) = if ascend {
        (&mode.nested_ascend_keys, " Ascend: ", " nested session")
    } else {
        (&mode.nested_descend_keys, " Descend: ", " host session")
    };
    let palette = mode.style.colors.text_unselected;
    let bg = palette.background;
    let mut hint = paint(label, None, bg, &[2, 3]);
    if keys.is_empty() {
        hint.append(paint("<unbound>", None, bg, &[2, 3]));
    } else {
        for (index, key) in keys.iter().enumerate() {
            if index > 0 {
                hint.append(paint(" + ", Some(palette.base), bg, &[]));
            }
            hint.append(paint(
                &format!("<{}>", key_label(key)),
                Some(palette.emphasis_0),
                bg,
                &[1],
            ));
        }
    }
    if hint.width <= budget {
        hint
    } else if cell_width(fallback) <= budget {
        paint(fallback, None, bg, &[2, 3])
    } else {
        Run::default()
    }
}

fn right_hints(
    mode: &ModeInfo,
    active: &TabInfo,
    key: Option<&str>,
    selected: bool,
    cols: usize,
) -> Run {
    if dimmed(mode) {
        return nested_hint(mode, cols);
    }
    let mut right = Run::default();
    if let Some(key) = key {
        let key = literal(key);
        let hint = ribbon(mode, "Tooltip", selected);
        let width = cell_width(&key) + 1;
        if width + hint.width <= cols {
            right.append(Run {
                text: format!("{} ", serialize_text(&Text::new(key).opaque().color_all(3))),
                width,
            });
            right.append(hint);
        }
    }
    if mode.mode != InputMode::RenameTab
        && let Some(swap) = &active.active_swap_layout_name
    {
        let name = format!(" {} ", literal(swap).to_ascii_uppercase());
        if cell_width(&name) + 2 * cell_width(edge(mode)) <= cols - right.width {
            let colors = mode.style.colors;
            let locked = mode.mode == InputMode::Locked;
            let selected = !locked && !active.is_swap_layout_dirty;
            let palette = if selected {
                colors.ribbon_selected
            } else {
                colors.ribbon_unselected
            };
            let body = paint(
                &name,
                Some(colors.text_unselected.background),
                palette.background,
                if locked { &[3] } else { &[1] },
            );
            right.append(tile(mode, body, palette.background, &[], selected));
        }
    }
    right
}

/// Render one compact bar row and its input regions for an ordered tab list.
pub fn render_bar(
    mode: &ModeInfo,
    tabs: &[TabInfo],
    hostname: &str,
    tooltip_key: Option<&str>,
    tooltip_selected: bool,
    cols: usize,
) -> BarFrame {
    bar_frame(
        mode,
        tabs,
        hostname,
        tooltip_key,
        tooltip_selected,
        cols,
        false,
    )
}

/// The same for a client that reached the session over SSH. The mark is after the host name if that
/// hides nothing of the bar but the session name and the hints at the right. If not, it takes the
/// columns of the session name, if the bar shows that. A shortened host name has no mark, even with a
/// session name beside it, and the bar is then a local client's.
fn bar_frame(
    mode: &ModeInfo,
    tabs: &[TabInfo],
    hostname: &str,
    tooltip_key: Option<&str>,
    tooltip_selected: bool,
    cols: usize,
    over_ssh: bool,
) -> BarFrame {
    let Some(active) = tabs.iter().position(|tab| tab.active).filter(|_| cols > 0) else {
        return BarFrame::default();
    };
    let min_title_budget = 8;
    let max_title_budget = 40;
    let edge_width = cell_width(edge(mode));
    let tile_padding = 2 + 2 * edge_width;
    let title = tab_title(mode, &tabs[active]);
    let name_width = clusters(&title).next().map_or(1, |(first, _)| {
        cell_width(first) + usize::from(first.len() < title.len())
    });
    let min_active_width = tile_padding + name_width;
    let hostname = literal(hostname);
    let hostname = if hostname.is_empty() {
        "Yinz"
    } else {
        &hostname
    };
    let hostname = format!(" {hostname} ");
    let host_width = cell_width(&hostname);
    let measure = |title_budget, active_limit| {
        tabs.iter()
            .enumerate()
            .map(|(index, info)| {
                let limit = if index == active {
                    active_limit
                } else {
                    usize::MAX
                };
                tab(mode, info, index % 2 == 1, title_budget, limit)
            })
            .collect::<Vec<_>>()
    };
    let layout = |tiles: Vec<Run>, available: usize| {
        let (visible, markers) = if available > tile_padding && tiles[active].width <= available {
            let widths: Vec<_> = tiles.iter().map(|tile| tile.width).collect();
            visible_tabs(&widths, active, available, edge_width)
        } else {
            (active..active, false)
        };
        let mut width = tiles[visible.clone()].iter().map(|tile| tile.width).sum();
        if markers {
            width += marker_width(visible.start, true, edge_width)
                + marker_width(tabs.len() - visible.end, false, edge_width);
        }
        TabLayout {
            tiles,
            visible,
            markers,
            width,
        }
    };
    let natural_layout = |available: usize| {
        let title_budget = available
            .saturating_sub(tile_padding)
            .clamp(min_title_budget, max_title_budget);
        layout(measure(title_budget, available), available)
    };
    let compact_title = clip(
        &title,
        cols.saturating_sub(tile_padding).min(min_title_budget),
    );
    let mut compact_tiles = measure(min_title_budget, tile_padding + cell_width(&compact_title));
    // Each side can fit through its overflow marker or a complete group of short tiles.
    let side_width = |tiles: &[Run], left| {
        tiles
            .iter()
            .map(|tile| tile.width)
            .sum::<usize>()
            .min(marker_width(tiles.len(), left, edge_width))
    };
    let side_reserve = side_width(&compact_tiles[..active], true)
        + side_width(&compact_tiles[active + 1..], false);
    let lock_width = if mode.mode == InputMode::Locked {
        cell_width(" LOCKED ")
    } else {
        0
    };
    // Admit the breadcrumb with a recognizable active title and fitting side routes.
    let breadcrumb_budget = cols.saturating_sub(min_active_width + side_reserve);
    let breadcrumb = breadcrumb(mode, breadcrumb_budget.saturating_sub(lock_width)).or_else(|| {
        if lock_width > 0 {
            breadcrumb(mode, breadcrumb_budget)
        } else {
            None
        }
    });
    let breadcrumb_width = breadcrumb
        .as_ref()
        .map_or(0, |(ancestor, child)| ancestor.width + child.width);
    let mut available = cols - breadcrumb_width;
    let locked = lock_width > 0 && available >= min_active_width + lock_width;
    if locked {
        available -= lock_width;
    }
    let active_limit = if available >= min_active_width + side_reserve {
        available - side_reserve
    } else {
        available
    };
    if compact_tiles[active].width > active_limit {
        compact_tiles[active] = tab(
            mode,
            &tabs[active],
            active % 2 == 1,
            min_title_budget,
            active_limit,
        );
    }
    let reserve = compact_tiles[active].width + side_reserve;
    let compact = layout(compact_tiles, available.min(reserve));
    let tab_budget = available.saturating_sub(host_width).max(compact.width);
    let mut tabs_layout = natural_layout(tab_budget);
    if !tabs_layout.keeps_targets(&compact) {
        tabs_layout = compact;
    }
    let host_budget = (available - tab_budget).min(host_width);
    let hostname = clip(&hostname, host_budget);
    // A wide grapheme can leave part of the hostname budget unused.
    let host_slack = host_budget - cell_width(&hostname);
    let locked_session_budget = locked.then_some(available - host_budget - tabs_layout.width);
    // Lays out the names and then the tabs in the room that is left. With the mark after the host name,
    // the tabs must keep the tiles of the finished bar without it there, whose session name can hide
    // tabs already.
    let finish = |mut tabs_layout: TabLayout, mark: Mark| {
        let mut regions = Vec::new();
        let row = prefix(
            mode,
            &hostname,
            mark,
            breadcrumb.clone(),
            locked_session_budget,
            |width| {
                let Some(available) = cols
                    .checked_sub(width + host_slack)
                    .filter(|&room| room >= min_active_width)
                else {
                    return false;
                };
                let next = natural_layout(available);
                let fits = match mark {
                    Mark::AfterHost(unmarked) => next.keeps_tiles(unmarked),
                    Mark::None | Mark::ForSession => next.keeps_targets(&tabs_layout),
                };
                if fits {
                    tabs_layout = next;
                }
                fits
            },
            &mut regions,
        )?;
        Some((row, regions, tabs_layout))
    };
    let marked = (over_ssh && host_budget == host_width).then(|| tabs_layout.clone());
    let mark = match marked {
        Some(_) => Mark::ForSession,
        None => Mark::None,
    };
    let Some(mut finished) = finish(tabs_layout, mark) else {
        return BarFrame::default();
    };
    if let Some(marked) = marked.and_then(|layout| finish(layout, Mark::AfterHost(&finished.2))) {
        finished = marked;
    }
    let (
        mut row,
        mut regions,
        TabLayout {
            tiles,
            visible,
            markers,
            ..
        },
    ) = finished;
    let mut right = Run::default();
    if !visible.is_empty() {
        let colors = mode.style.colors;
        let bg = colors.text_selected.emphasis_0;
        let marker = |count, left| {
            let body = paint(
                &marker_label(count, left),
                Some(colors.ribbon_unselected.base),
                bg,
                if dimmed(mode) { &[3] } else { &[1] },
            );
            tile(mode, body, bg, &[], false)
        };
        if markers && visible.start > 0 {
            row.target(
                marker(visible.start, true),
                Target::Tab(tabs[visible.start - 1].position),
                &mut regions,
            );
        }
        for (index, tile) in tiles
            .into_iter()
            .enumerate()
            .take(visible.end)
            .skip(visible.start)
        {
            row.target(tile, Target::Tab(tabs[index].position), &mut regions);
        }
        if markers && visible.end < tabs.len() {
            row.target(
                marker(tabs.len() - visible.end, false),
                Target::Tab(tabs[visible.end].position),
                &mut regions,
            );
        }
        right = right_hints(
            mode,
            &tabs[active],
            tooltip_key,
            tooltip_selected,
            cols - row.width,
        );
    }
    let padding = cols - row.width - right.width;
    let bg = mode.style.colors.text_unselected.background;
    row.append(paint(&" ".repeat(padding), Some(bg), bg, &[]));
    row.append(right);
    BarFrame {
        output: row.text,
        regions,
    }
}

#[derive(Default)]
struct View {
    mode: ModeInfo,
    tabs: Vec<TabInfo>,
    // A shared bar without a tooltip has one view for all its clients, so these are by client.
    /// The connections of the clients over SSH.
    connections: BTreeMap<Viewer, Connection>,
    /// The columns of the pointers in the bar's row.
    pointers: BTreeMap<Viewer, usize>,
    regions: BTreeMap<Viewer, Vec<Region>>,
    installed: bool,
}

impl View {
    fn active(&self) -> Option<&TabInfo> {
        self.tabs.iter().find(|tab| tab.active)
    }

    fn preferred_size(&self) -> (usize, usize) {
        TooltipLayout::new(&self.mode).preferred_size()
    }

    fn coordinates(&self, (rows, cols): (usize, usize)) -> FloatingPaneCoordinates {
        let height = self.active().map_or(0, |tab| tab.display_area_rows.get());
        FloatingPaneCoordinates {
            x: Some(Fixed(2)),
            y: Some(Fixed(height.saturating_sub(rows + 4))),
            width: Some(Fixed(cols + 4)),
            height: Some(Fixed(rows + 2)),
            pinned: Some(true),
            borderless: Some(false),
        }
    }

    fn reposition(&self, id: PluginId, size: (usize, usize), host: &mut Host<'_>) {
        send(
            host,
            PluginCommand::ChangeFloatingPanesCoordinates(vec![(
                PaneId::Plugin(id),
                self.coordinates(size),
            )]),
        );
    }

    fn launch(&self, config: &BTreeMap<String, String>, persist: bool, host: &mut Host<'_>) {
        let mut message = MessageToPlugin::new(if persist {
            "toggle_persisted_tooltip"
        } else {
            "launch_tooltip_if_not_launched"
        })
        .with_plugin_url("yinz:OWN_URL")
        .with_plugin_config(config.clone());
        message
            .plugin_config
            .insert("is_tooltip".into(), "true".into());
        if persist {
            message.message_args.insert("persist".into(), String::new());
        }
        message.new_plugin_args = Some(NewPluginArgs {
            pane_title: Some(format!("{:?}", self.mode.mode)),
            ..Default::default()
        });
        message.floating_pane_coordinates = Some(self.coordinates(self.preferred_size()));
        send(host, PluginCommand::MessageToPlugin(message));
    }

    /// The columns of the SSH mark, if the client's pointer is there.
    fn hovered_mark(&self, viewer: &Viewer) -> Option<&Range<usize>> {
        let pointer = self.pointers.get(viewer)?;
        let mut regions = self.regions.get(viewer)?.iter();
        let mark = regions.find(|region| region.target == Target::Connection)?;
        Some(&mark.columns).filter(|columns| columns.contains(pointer))
    }

    /// What the SSH mark stands for, drawn over the parts of the bar beside it.
    fn tooltip(&self, viewer: &Viewer, cols: usize) -> Option<String> {
        let mark = self.hovered_mark(viewer)?;
        let connection = self.connections.get(viewer)?;
        let within = connection.tooltip_columns(mark, cols)?;
        let colors = self.mode.style.colors.ribbon_unselected;
        let text = connection.tooltip(within.len());
        let text = clip(&text, within.len());
        let attrs = if dimmed(&self.mode) { [3] } else { [1] };
        let text = paint(&text, Some(colors.base), colors.emphasis_1, &attrs);
        let start = tooltip_start(mark, text.width, &within);
        Some(move_to(0, start) + &text.text)
    }

    /// Returns whether the bar changes.
    fn mouse(&mut self, mouse: Mouse, host: &mut Host<'_>) -> bool {
        if let Mouse::Hover(row, column) = mouse {
            let viewer = viewer(host.actor());
            let before = self.hovered_mark(&viewer).is_some();
            if row == 0 {
                self.pointers.insert(viewer.clone(), column);
            } else {
                self.pointers.remove(&viewer);
            }
            return self.hovered_mark(&viewer).is_some() != before;
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.active) else {
            return false;
        };
        let target = match mouse {
            Mouse::LeftClick(0, col) => self
                .regions
                .get(&viewer(host.actor()))
                .into_iter()
                .flatten()
                .find(|r| r.columns.contains(&col))
                .map(|r| r.target)
                .filter(|t| *t != Target::Tab(self.tabs[index].position)),
            Mouse::ScrollUp(_) => Some(Target::Tab(
                self.tabs[(index + 1).min(self.tabs.len() - 1)].position,
            )),
            Mouse::ScrollDown(_) => Some(Target::Tab(self.tabs[index.saturating_sub(1)].position)),
            _ => None,
        };
        match target {
            Some(Target::HostName) => send(
                host,
                PluginCommand::RunAction(Action::OpenSessions, BTreeMap::new()),
            ),
            Some(Target::HostSession) => send(host, PluginCommand::FocusHostSession),
            Some(Target::Tab(position)) => {
                if let Ok(n) = u32::try_from(position.get())
                    && let Some(n) = n.checked_add(1)
                {
                    send(host, PluginCommand::SwitchTabTo(TabNumber::new(n)));
                }
            },
            Some(Target::Connection) | None => {},
        }
        false
    }
}

#[derive(Default)]
pub struct CompactBar {
    report_layout: bool,
    id: PluginId,
    client: ClientId,
    hostname: String,
    config: BTreeMap<String, String>,
    views: HashMap<ClientId, View>,
    // Clipboard results are broadcast once for the whole bar.
    copied: Option<CopyDestination>,
    failed: bool,
    tooltip_size: Option<(usize, usize)>,
    own_tab: Option<TabPosition>,
    selected: bool,
    tooltip: bool,
    first: bool,
    persisted: bool,
}

fn send(host: &mut Host<'_>, command: PluginCommand) {
    if let Err(error) = host.command(command) {
        host.log(&error.to_string());
    }
}

impl CompactBar {
    pub fn bundled() -> Self {
        Self {
            report_layout: true,
            ..Self::default()
        }
    }

    fn shared(&self) -> bool {
        !self.tooltip
            && self.config.contains_key("tooltip")
            && self
                .config
                .get("shared")
                .is_some_and(|v| v.trim() == "true")
    }

    fn actor(&self, host: &mut Host<'_>) -> Option<ClientId> {
        if !self.shared() {
            return Some(self.client);
        }
        host.get_plugin_ids()
            .map(|ids| ids.client_id)
            .map_err(|e| host.log(&e.to_string()))
            .ok()
    }

    fn install(&mut self, actor: ClientId, host: &mut Host<'_>) {
        let Some(key) = self.config.get("tooltip") else {
            return;
        };
        let view = self.views.entry(actor).or_default();
        if view.installed {
            return;
        }
        let key = serde_json::Value::String(key.clone());
        let binding = format!(
            r#"
        keybinds {{
            shared {{
                bind {key} {{
                  MessagePlugin "compact-bar" {{
                      name "toggle_tooltip"
                      tooltip {key}
                      payload "{actor}"
                  }}
                }}
            }}
        }}
    "#
        );
        match host.command(PluginCommand::Reconfigure(binding, false)) {
            Ok(_) => view.installed = true,
            Err(e) => host.log(&e.to_string()),
        }
    }
}

impl Plugin for CompactBar {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        let ids = match host.get_plugin_ids() {
            Ok(ids) => ids,
            Err(e) => {
                host.log(&e.to_string());
                return;
            },
        };
        self.id = ids.plugin_id;
        self.client = ids.client_id;
        self.hostname = ids.hostname;
        self.config = config;
        self.tooltip = self.config.get("is_tooltip").is_some_and(|v| v == "true");
        self.first = self.tooltip;
        send(host, PluginCommand::SetSelectable(false));
        let mut events = vec![
            EventType::TabUpdate,
            EventType::ModeUpdate,
            EventType::InitialKeybinds,
        ];
        if !self.tooltip {
            events.extend([
                EventType::PaneUpdate,
                EventType::Mouse,
                EventType::CopyToClipboard,
                EventType::InputReceived,
                EventType::SystemClipboardFailure,
            ]);
            if self.report_layout {
                events.push(EventType::CustomMessage);
            }
        }
        send(host, PluginCommand::Subscribe(events.into_iter().collect()));
        if !self.tooltip {
            self.install(self.client, host);
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        self.first = false;
        if let Event::PaneUpdate(manifest) = event {
            if self.tooltip || !self.config.contains_key("tooltip") {
                return false;
            }
            self.own_tab = manifest
                .panes
                .iter()
                .filter_map(|(tab, panes)| {
                    panes
                        .iter()
                        .any(|p| p.id == PaneId::Plugin(self.id))
                        .then_some(*tab)
                })
                .min();
            let selected = manifest.panes.values().flatten().any(|p| {
                p.process.plugin_url.as_deref() == Some("yinz:compact-bar")
                    && p.geometry.outer.x != p.geometry.content.x
            });
            return std::mem::replace(&mut self.selected, selected) != selected;
        }
        let Some(actor) = self.actor(host) else {
            return false;
        };
        let view = self.views.entry(actor).or_default();
        let changed = match event {
            Event::InitialKeybinds(keys) => {
                if !keys.is_empty() {
                    view.mode.keybinds = keys;
                    if let Some(previous) = &mut self.tooltip_size {
                        let size = view.preferred_size();
                        if size != *previous {
                            view.reposition(self.id, size, host);
                            *previous = size;
                        }
                    }
                }
                true
            },
            Event::TabUpdate(tabs) => {
                let Some(tab) = tabs.iter().find(|t| t.active) else {
                    return false;
                };
                if self.tooltip && view.active().map(|t| t.position) != Some(tab.position) {
                    send(
                        host,
                        PluginCommand::BreakPanesToTabWithIndex(
                            vec![PaneId::Plugin(self.id)],
                            tab.position,
                            false,
                        ),
                    );
                }
                if view.tabs == tabs {
                    return false;
                }
                view.tabs = tabs;
                true
            },
            Event::ModeUpdate(mut info) => {
                let viewer = viewer(host.actor());
                let reconnected = Connection::update(&mut view.connections, viewer, &mut info);
                let mode = info.mode;
                let previous = view.mode.mode;
                let transient = mode != info.base_mode.unwrap_or(InputMode::Normal)
                    && !matches!(
                        mode,
                        InputMode::Locked
                            | InputMode::EnterSearch
                            | InputMode::RenameTab
                            | InputMode::RenamePane
                            | InputMode::Prompt
                            | InputMode::Tmux
                            | InputMode::Select
                    );
                let changed = crate::common_ui::update_mode(&mut view.mode, info) || reconnected;
                if self.tooltip {
                    if !self.persisted && !transient {
                        send(host, PluginCommand::CloseSelf);
                    } else if self.persisted || previous != mode {
                        let size = view.preferred_size();
                        self.tooltip_size = Some(size);
                        view.reposition(self.id, size, host);
                        send(
                            host,
                            PluginCommand::RenamePluginPane(self.id, format!("{mode:?}")),
                        );
                    }
                } else if transient && self.config.contains_key("tooltip") {
                    view.launch(&self.config, false, host);
                }
                changed
            },
            _ if self.tooltip => false,
            // The regions stay, because nothing moves.
            Event::Mouse(mouse) => return view.mouse(mouse, host),
            Event::CustomMessage(name, payload) if name == QuicStats::MESSAGE => {
                return view
                    .connections
                    .get_mut(&viewer(host.actor()))
                    .is_some_and(|connection| connection.receive_stats(&payload));
            },
            Event::CopyToClipboard(dest) => self.copied.replace(dest) != Some(dest),
            Event::SystemClipboardFailure => {
                self.failed = true;
                true
            },
            Event::InputReceived => {
                let changed = self.copied.is_some() || self.failed;
                self.failed = false;
                self.copied = None;
                changed
            },
            _ => false,
        };
        // Input may arrive before the replacement frame.
        if changed && (self.failed || self.copied.is_some()) {
            for view in self.views.values_mut() {
                view.regions.clear();
                for connection in view.connections.values_mut() {
                    connection.request_stats(false);
                }
            }
        } else if changed {
            view.regions.clear();
        }
        changed
    }

    fn pipe(&mut self, msg: PipeMessage, host: &mut Host<'_>) -> bool {
        if !msg.is_private {
            return false;
        }
        if self.tooltip {
            if msg.name == "toggle_persisted_tooltip" {
                if self.first && !msg.args.contains_key("compact_dismiss") {
                    self.persisted = true;
                    self.first = !msg.args.contains_key("compact_open");
                } else {
                    self.first = false;
                    send(host, PluginCommand::CloseSelf);
                }
            }
            return false;
        }
        if !self.config.contains_key("tooltip") {
            return false;
        }
        if self.shared() && msg.name == "compact_detach" {
            if let Some(id) = msg.payload.and_then(|s| s.parse().ok()) {
                self.views.remove(&ClientId::new(id));
            }
            return false;
        }
        let Some(actor) = self.actor(host) else {
            return false;
        };
        match msg.name.as_str() {
            "compact_attach" if self.shared() => self.install(actor, host),
            "toggle_tooltip" if msg.payload == Some(actor.to_string()) => {
                if let Some(view) = self.views.get(&actor)
                    && let Some(tab) = view.active()
                    && self.own_tab == Some(tab.position)
                {
                    view.launch(&self.config, true, host);
                }
            },
            _ => {},
        }
        false
    }

    fn render(&mut self, rows: usize, cols: usize, host: &mut Host<'_>) -> String {
        let Some(actor) = self.actor(host) else {
            return String::new();
        };
        let viewer = viewer(host.actor());
        let view = self.views.entry(actor).or_default();
        view.regions.remove(&viewer);
        if rows == 0 || cols == 0 {
            return String::new();
        }
        if self.tooltip {
            return TooltipLayout::new(&view.mode).render(rows, cols);
        }
        if self.failed || self.copied.is_some() {
            let text = match self.copied {
                Some(CopyDestination::Command) => "Text piped to external command",
                Some(CopyDestination::Primary) => "Text copied to system primary selection",
                Some(CopyDestination::System) => "Text copied to system clipboard",
                None => " Error using the system clipboard.",
            };
            return serialize_text(
                &Text::new(clip(text, cols).into_owned())
                    .opaque()
                    .color_all(2),
            ) + &crate::common_ui::fill_line(
                view.mode.style.colors.text_unselected.background,
            );
        }
        let frame = bar_frame(
            &view.mode,
            &view.tabs,
            &self.hostname,
            self.config.get("tooltip").map(String::as_str),
            self.selected,
            cols,
            view.connections.contains_key(&viewer),
        );
        view.regions.insert(viewer.clone(), frame.regions);
        let tooltip = view.tooltip(&viewer, cols);
        let output = if self.report_layout {
            let quic_tooltip = view
                .connections
                .get_mut(&viewer)
                .is_some_and(|connection| connection.request_stats(tooltip.is_some()));
            let hits = view.regions[&viewer].iter().filter_map(|region| {
                let Target::Tab(position) = region.target else {
                    return None;
                };
                Some((
                    0,
                    region.columns.clone(),
                    view.tabs.iter().find(|tab| tab.position == position)?,
                ))
            });
            crate::tab_bar::with_layout(
                frame.output,
                (cols, rows),
                &view.tabs,
                None,
                quic_tooltip,
                hits,
            )
        } else {
            frame.output
        };
        output + &tooltip.unwrap_or_default()
    }

    fn retire_client(&mut self, actor: Actor) {
        let viewer = viewer(&actor);
        for view in self.views.values_mut() {
            view.connections.remove(&viewer);
            view.pointers.remove(&viewer);
            view.regions.remove(&viewer);
        }
    }
}

#[cfg(test)]
#[path = "unit/compact_bar.rs"]
mod tests;
