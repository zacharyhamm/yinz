//! Compact bar frames and tooltip layout for a client appearance and keymap.

use std::{borrow::Cow, ops::Range};

use yinz_plugin_sdk::{
    types::{
        data::{BareKey, InputMode, KeyWithModifier, ModeInfo, PaletteColor, TabInfo},
        graphemes::{clusters, strip_control_characters},
        internal_ids::TabPosition,
        multiplayer::ColorSlot,
        tab_bar::cell_width,
    },
    ui::{serialize_text, Text},
};

use crate::common_ui::{color_sgr_params, ColorTarget};

#[path = "compact_tooltip.rs"]
mod tooltip;
pub use tooltip::TooltipLayout;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    Tab(TabPosition),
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

#[derive(Default)]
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

fn dimmed(mode: &ModeInfo) -> bool {
    mode.session_dimmed == Some(true) || mode.session_ascended == Some(true)
}

fn edge(mode: &ModeInfo) -> &'static str {
    if mode.capabilities.arrow_fonts {
        ""
    } else {
        ""
    }
}

fn tile(mode: &ModeInfo, body: Run, background: PaletteColor, edge_attrs: &[u8]) -> Run {
    let outer = mode.style.colors.text_unselected.background;
    let mut run = paint(edge(mode), Some(outer), background, edge_attrs);
    run.append(body);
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
    )
}

fn prefix(
    mode: &ModeInfo,
    hostname: &str,
    mut fits: impl FnMut(usize) -> bool,
    regions: &mut Vec<Region>,
) -> Run {
    let palette = mode.style.colors.text_unselected;
    let dim = dimmed(mode);
    let attrs = if dim { [3] } else { [1] };
    let mut run = paint(hostname, Some(palette.base), palette.background, &attrs);
    if !mode.style.hide_session_name
        && let Some(name) = &mode.session_name
    {
        let name = literal(name.as_str());
        if mode.host_fullscreen == Some(true) && !mode.session_ancestry.is_empty() {
            let ancestors = mode
                .session_ancestry
                .iter()
                .map(|name| literal(name.as_str()))
                .collect::<Vec<_>>()
                .join(" ▸ ");
            let ancestor = format!("({ancestors} ▸ ");
            if fits(run.width + cell_width(&ancestor) + cell_width(&name) + 2) {
                let base = (!dim).then_some(palette.base);
                run.target(
                    paint(
                        &ancestor,
                        base,
                        palette.background,
                        if dim { &[2] } else { &[3] },
                    ),
                    Target::HostSession,
                    regions,
                );
                let name_color = (!dim).then_some(palette.emphasis_0);
                let attrs = if dim { [2] } else { [1] };
                run.append(paint(&name, name_color, palette.background, &attrs));
                run.append(paint(") ", base, palette.background, &attrs));
            }
        } else if fits(run.width + cell_width(&name) + 2) {
            run.append(paint(
                &format!("({name})"),
                Some(palette.base),
                palette.background,
                &attrs,
            ));
        }
    }
    let label = format!(" {:?} ", mode.mode).to_ascii_uppercase();
    if fits(run.width + cell_width(&label)) {
        let color = match mode.mode {
            _ if dim => palette.base,
            InputMode::Locked => palette.emphasis_3,
            InputMode::Normal => palette.emphasis_2,
            _ => palette.emphasis_0,
        };
        run.append(paint(&label, Some(color), palette.background, &attrs));
    }
    run
}

fn tab_title<'a>(mode: &ModeInfo, tab: &'a TabInfo) -> Cow<'a, str> {
    if tab.active && mode.mode == InputMode::RenameTab && tab.name.is_empty() {
        "Enter name...".into()
    } else {
        literal(&tab.name)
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
        let slots = if tab.other_focused_client_slots.is_empty() {
            tab.other_focused_clients
                .iter()
                .filter_map(|id| u8::try_from(id.get()).ok().and_then(ColorSlot::new))
                .collect()
        } else {
            tab.other_focused_client_slots
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>()
        };
        for slot in slots {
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
    tile(mode, body, bg, &[])
}

fn marker_label(count: usize, left: bool) -> String {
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
        // Replacing a marker can fit even when the next tab plus that marker cannot.
        let left_candidate = if start == 0 {
            None
        } else if used + widths[start - 1] + marker_width(start - 1, true) + after <= cols {
            Some((start - 1, left + widths[start - 1]))
        } else if widths[active] + full_left + right + after <= cols {
            Some((0, full_left))
        } else {
            None
        };
        let right_candidate = if end == widths.len() {
            None
        } else if used + widths[end] + before + marker_width(widths.len() - end - 1, false) <= cols
        {
            Some((end + 1, right + widths[end]))
        } else if widths[active] + left + full_right + before <= cols {
            Some((widths.len(), full_right))
        } else {
            None
        };
        match (left_candidate, right_candidate) {
            (Some(candidate), _) if left <= right || right_candidate.is_none() => {
                (start, left) = candidate;
            },
            (_, Some(candidate)) => (end, right) = candidate,
            _ => return (start..end, used + before + after <= cols),
        }
    }
}

fn tab_targets(visible: &Range<usize>, markers: bool, count: usize) -> Range<usize> {
    if markers {
        visible.start.saturating_sub(1)..(visible.end + 1).min(count)
    } else {
        visible.clone()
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
            let palette = if locked || active.is_swap_layout_dirty {
                colors.ribbon_unselected
            } else {
                colors.ribbon_selected
            };
            let body = paint(
                &name,
                Some(colors.text_unselected.background),
                palette.background,
                if locked { &[3] } else { &[1] },
            );
            right.append(tile(mode, body, palette.background, &[]));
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
    let Some(active) = tabs.iter().position(|tab| tab.active).filter(|_| cols > 0) else {
        return BarFrame::default();
    };
    let min_title_budget = 8;
    let edge_width = cell_width(edge(mode));
    let tile_padding = 2 + 2 * edge_width;
    let title = tab_title(mode, &tabs[active]);
    let name_width = clusters(&title).next().map_or(1, |(first, _)| {
        cell_width(first) + usize::from(first.len() < title.len())
    });
    let active_width = tile_padding + name_width;
    let hostname = literal(hostname);
    let hostname = if hostname.is_empty() {
        "Yinz"
    } else {
        &hostname
    };
    let hostname = format!(" {hostname} ");
    let host_width = cell_width(&hostname);
    let left_marker = marker_width(active, true, edge_width);
    let right_marker = marker_width(tabs.len() - active - 1, false, edge_width);
    let mut reserved = active_width;
    if host_width + active_width + left_marker + right_marker > cols {
        // Each side can fit either its overflow marker or all its short tiles.
        let side_width = |side: &[TabInfo], marker: usize| {
            side.iter()
                .map(|info| tab(mode, info, false, min_title_budget, usize::MAX).width)
                .sum::<usize>()
                .min(marker)
        };
        let with_neighbors = active_width
            + side_width(&tabs[..active], left_marker)
            + side_width(&tabs[active + 1..], right_marker);
        if with_neighbors <= cols {
            reserved = with_neighbors;
        }
    }
    let host_budget = cols.checked_sub(reserved).unwrap_or(cols);
    let hostname = clip(&hostname, host_budget);
    let layout = |available: usize| {
        let title_budget = available
            .saturating_sub(tile_padding)
            .clamp(min_title_budget, 40);
        let tiles: Vec<_> = tabs
            .iter()
            .enumerate()
            .map(|(index, info)| {
                let limit = if index == active {
                    available
                } else {
                    usize::MAX
                };
                tab(mode, info, index % 2 == 1, title_budget, limit)
            })
            .collect();
        let (visible, markers) = if available > tile_padding && tiles[active].width <= available {
            let widths: Vec<_> = tiles.iter().map(|tile| tile.width).collect();
            visible_tabs(&widths, active, available, edge_width)
        } else {
            (active..active, false)
        };
        (tiles, visible, markers)
    };
    let (mut tiles, mut visible, mut markers) = layout(cols - cell_width(&hostname));
    let mut regions = Vec::new();
    let mut row = prefix(
        mode,
        &hostname,
        |width| {
            let Some(available) = cols.checked_sub(width).filter(|&room| room >= active_width)
            else {
                return false;
            };
            let (next_tiles, next_visible, next_markers) = layout(available);
            let current = tab_targets(&visible, markers, tabs.len());
            let next = tab_targets(&next_visible, next_markers, tabs.len());
            if next.start > current.start || next.end < current.end {
                return false;
            }
            (tiles, visible, markers) = (next_tiles, next_visible, next_markers);
            true
        },
        &mut regions,
    );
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
            tile(mode, body, bg, &[])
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

#[cfg(test)]
#[path = "unit/compact_bar.rs"]
mod tests;
