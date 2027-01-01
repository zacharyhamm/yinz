//! Snapshot-based presentation for the status bar.

use std::{borrow::Cow, ops::Range};

use yinz_plugin_sdk::{
    types::{
        agent::{SessionCost, SessionUsage},
        data::{
            BareKey, CopyDestination, InputMode, KeyModifier, KeyWithModifier, ModeInfo,
            PaletteColor, StyleDeclaration, TabInfo,
        },
        geometry::{Direction, Resize as ResizeKind},
        graphemes::{cluster_width, clusters, strip_control_characters},
        input::actions::Action,
        text::{ansi_len, sanitize},
        ui_components::mark_button,
    },
    ui::{serialize_ribbon, serialize_text, Text},
    StatusSegmentView, StatusStyle,
};

use crate::{
    bar_hints::{
        action_keys, mode_bindings, new_pane, own_key, render_hints_with_columns, switch_mode,
    },
    bar_tips::{classic_keys, paint_ansi, render_tip},
    common_ui::{fill_line, group_keys},
};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AgentCounts {
    pub busy: usize,
    pub waiting: usize,
    pub idle: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WeeklyUsage {
    Unknown,
    Percent(u8),
}

#[derive(Clone, Copy, Debug)]
pub struct StatusSnapshot<'a> {
    pub mode_info: &'a ModeInfo,
    pub tabs: &'a [TabInfo],
    pub segments: &'a [StatusSegmentView],
    pub classic: bool,
    pub hint_revealed: bool,
    pub tip_name: &'a str,
    pub counts: AgentCounts,
    pub time: &'a str,
    pub date: &'a str,
    pub session_usage: Option<&'a SessionUsage>,
    pub usage: Option<WeeklyUsage>,
    pub usage_stale: bool,
    pub copied: Option<CopyDestination>,
    pub clipboard_failure: bool,
    pub new_pane_hovered: bool,
    pub floating_hovered: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StatusFrame {
    /// Styled rows, each starting at column zero when displayed.
    pub rows: Vec<String>,
    /// Half-open columns on row zero.
    pub new_pane: Option<Range<usize>>,
    /// Half-open columns on row zero.
    pub floating: Option<Range<usize>>,
    /// Half-open columns on row zero and the index in this attachment's snapshot.
    pub segment_actions: Vec<(Range<usize>, usize)>,
}

pub fn render(snapshot: &StatusSnapshot<'_>, rows: usize, cols: usize) -> StatusFrame {
    let mut frame = StatusFrame::default();
    if rows == 0 || cols == 0 {
        return frame;
    }
    let mode = display_mode(snapshot.mode_info);
    let bar = Bar {
        mode: &mode,
        tab: snapshot.tabs.iter().find(|tab| tab.active),
        arrow: if mode.capabilities.arrow_fonts {
            ""
        } else {
            ""
        },
        dimmed: mode.session_dimmed == Some(true),
    };
    if rows > 1 || snapshot.classic {
        if rows > 1 || (!bar.nested() && mode.mode == InputMode::Normal) {
            let strip = bar.classic_strip(cols, snapshot.segments, &mut frame);
            frame.rows.push(bar.fill(strip));
        }
        if rows > 1 || bar.nested() || mode.mode != InputMode::Normal {
            let mut second = bar.classic_message(snapshot, cols);
            if frame.rows.is_empty()
                && !bar.nested()
                && snapshot.copied.is_none()
                && !snapshot.clipboard_failure
            {
                let space = cols.saturating_sub(second.room());
                bar.segments(&mut second, space, snapshot.segments, &mut frame);
            }
            frame.rows.push(format!("\x1b[m{}\x1b[0K", second.ansi));
        }
    } else {
        let (line, new_pane, floating) = bar.adaptive(snapshot, cols, &mut frame);
        frame.rows.push(bar.fill(line));
        frame.new_pane = new_pane;
        frame.floating = floating;
    }
    frame
}

fn compact_tokens(total: u64) -> String {
    if total < 1000 {
        return format!("{total} tok");
    }
    let mut scale = 1000_u128;
    for unit in ["k", "M", "G", "T", "P", "E"] {
        let tenths = (u128::from(total) * 10 + scale / 2) / scale;
        if tenths < 10_000 {
            return format!("{}.{}{unit} tok", tenths / 10, tenths % 10);
        }
        scale *= 1000;
    }
    unreachable!("u64 token totals fit in exatokens")
}

fn compact_cost(cost: &SessionCost) -> String {
    let mark = if cost.estimated { "~" } else { "" };
    let cents = (u128::from(cost.micros) + 5000) / 10000;
    let amount = if cost.micros > 0 && cents == 0 {
        "<0.01".to_owned()
    } else {
        format!("{}.{:02}", cents / 100, cents % 100)
    };
    format!("{mark}{amount} {}", cost.currency)
}

fn display_mode(mode: &ModeInfo) -> Cow<'_, ModeInfo> {
    let unsafe_key = |key: &KeyWithModifier| matches!(key.bare_key, BareKey::Char(ch) if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'));
    let mut keys = mode
        .keybinds
        .iter()
        .flat_map(|(_, bindings)| bindings.iter().map(|(key, _)| key))
        .chain(&mode.nested_ascend_keys)
        .chain(&mode.nested_descend_keys);
    if !keys.any(unsafe_key) {
        return Cow::Borrowed(mode);
    }
    // Key labels can reach the Grid through the classic ANSI painter.
    let mut mode = mode.clone();
    let keys = mode
        .keybinds
        .iter_mut()
        .flat_map(|(_, bindings)| bindings.iter_mut().map(|(key, _)| key))
        .chain(&mut mode.nested_ascend_keys)
        .chain(&mut mode.nested_descend_keys);
    for key in keys {
        if unsafe_key(key) {
            key.bare_key = BareKey::Char('�');
        }
    }
    Cow::Owned(mode)
}

struct Bar<'a> {
    mode: &'a ModeInfo,
    tab: Option<&'a TabInfo>,
    arrow: &'static str,
    dimmed: bool,
}

#[derive(Clone, Default)]
pub(super) struct Line {
    pub(super) ansi: String,
    // Select candidates using scalars, bytes or text width depending on the component.
    pub(super) len: usize,
    /// The columns the terminal fills when it draws this.
    pub(super) cols: usize,
}

impl Line {
    pub(super) fn encoded(ansi: String, len: usize, cols: usize) -> Self {
        Self { ansi, len, cols }
    }

    fn classic(ansi: String) -> Self {
        let visible = sanitize(&ansi);
        Self::encoded(ansi, visible.chars().count(), grid_width(&visible))
    }

    pub(super) fn add(&mut self, other: Self) {
        self.ansi.push_str(&other.ansi);
        self.len += other.len;
        self.cols += other.cols;
    }

    /// The columns to leave for this, so that it fits by both widths.
    pub(super) fn room(&self) -> usize {
        self.len.max(self.cols)
    }

    /// Cuts painted text so that it fits by both widths, keeping whole characters. Any bar can use
    /// this as its last resort. It does not cut serialized text or ribbon components.
    pub(super) fn clip(self, cols: usize) -> Self {
        if self.room() <= cols {
            return self;
        }
        let mut clipped = Self::default();
        let mut full = false;
        for (index, piece) in self.ansi.split("\x1b[").enumerate() {
            // Every style stays, so a cut piece still resets its own.
            let (style, text) = match piece.split_once('m') {
                Some((codes, text)) if index > 0 => (format!("\x1b[{codes}m"), text),
                _ => (String::new(), piece),
            };
            clipped.ansi.push_str(&style);
            for (cluster, len) in clusters(text) {
                let next = Self::encoded(cluster.to_owned(), len, grid_width(cluster));
                full |= clipped.len + next.len > cols || clipped.cols + next.cols > cols;
                if full {
                    break;
                }
                clipped.add(next);
            }
        }
        clipped
    }

    fn fits(&self, legacy: usize, cols: usize) -> bool {
        self.len <= legacy && self.cols <= cols
    }
}

// Grid advances by code point even when a whole grapheme takes fewer columns.
pub(super) fn grid_width(text: &str) -> usize {
    text.chars()
        .map(|ch| cluster_width(ch.encode_utf8(&mut [0; 4])))
        .sum()
}

fn prefix(text: &str, cols: usize) -> &str {
    let mut used = 0;
    let mut end = 0;
    for (cluster, _) in clusters(text) {
        used += grid_width(cluster);
        if used > cols {
            break;
        }
        end += cluster.len();
    }
    &text[..end]
}

fn paint(text: &str, fg: Option<PaletteColor>, bg: Option<PaletteColor>, attrs: &str) -> Line {
    Line::encoded(
        paint_ansi(text, fg, bg, attrs),
        text.chars().count(),
        grid_width(text),
    )
}

fn text_component(text: Text, level: Option<usize>, dimmed: bool) -> Text {
    let text = text.opaque();
    if dimmed {
        text.disabled()
    } else if let Some(level) = level {
        text.color_all(level)
    } else {
        text
    }
}

fn text_part(content: &str, emphasis: Option<usize>, dimmed: bool) -> Line {
    Line::encoded(
        serialize_text(&text_component(Text::new(content), emphasis, dimmed)),
        ansi_len(content),
        grid_width(content),
    )
}

fn generic(key: &KeyWithModifier) -> bool {
    matches!(
        key.bare_key,
        BareKey::Enter | BareKey::Esc | BareKey::Char(' ')
    )
}

fn bound(mode: &ModeInfo, from: InputMode, to: Option<InputMode>) -> Option<KeyWithModifier> {
    let keys = action_keys(
        &mode_bindings(mode, from),
        &[to.map_or(Action::Quit, switch_mode)],
    );
    keys.iter()
        .find(|key| !generic(key))
        .cloned()
        .or_else(|| keys.into_iter().next())
}

fn modifiers(keys: &[KeyWithModifier]) -> Vec<KeyModifier> {
    group_keys(keys).common_modifiers
}

fn modifier_label(modifiers: &[KeyModifier]) -> String {
    modifiers
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("-")
}

fn key_label(key: &KeyWithModifier) -> String {
    strip_control_characters(&key.to_string()).into_owned()
}

pub(super) fn component_keys(keys: &[KeyWithModifier], emphasis: usize, dimmed: bool) -> Line {
    let group = group_keys(keys);
    let common = modifier_label(&group.common_modifiers);
    if keys.len() == 1 || common.is_empty() {
        let labels = if keys.len() == 1 {
            key_label(&keys[0])
        } else {
            group.labels.join(group.separator)
        };
        return text_part(&format!(" {labels} "), Some(emphasis), dimmed);
    }
    let joined = group.labels.join(group.separator);
    let content = format!(" {common} <{joined}> ");
    let text = Text::new(&content).opaque();
    let text = if dimmed {
        text.disabled()
    } else {
        text.color_range(emphasis, ..common.len() + 1).color_range(
            emphasis,
            common.len() + 3..common.len() + 3 + joined.chars().count(),
        )
    };
    Line::encoded(
        serialize_text(&text),
        ansi_len(&content),
        grid_width(&content),
    )
}

#[derive(Clone, Copy)]
enum ShortcutKind {
    Standalone,
    Inline,
    KeyOnly,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum TileStyle {
    Selected,
    Unselected,
    Alternate,
    Disabled,
}

#[derive(Clone, Copy)]
enum ClassicForm {
    Full,
    Abbreviated,
    KeyOnly,
}

const MODE_TILES: [Option<InputMode>; 9] = [
    Some(InputMode::Locked),
    Some(InputMode::Agent),
    Some(InputMode::Pane),
    Some(InputMode::Tab),
    Some(InputMode::Resize),
    Some(InputMode::Move),
    Some(InputMode::Scroll),
    Some(InputMode::Session),
    None,
];

fn tile_label(mode: Option<InputMode>) -> (&'static str, &'static str) {
    use InputMode::*;
    match mode {
        Some(Locked) => ("LOCK", "Lo"),
        Some(Normal) => ("UNLOCK", "Un"),
        Some(Pane) => ("PANE", "Pa"),
        Some(Tab) => ("TAB", "Ta"),
        Some(Resize) => ("SIZE", "Re"),
        Some(Scroll) => ("SEARCH", "Se"),
        Some(Session) => ("SESS", "Se"),
        Some(Move) => ("MOVE", "Mo"),
        Some(Tmux) => ("TMUX", "Tm"),
        Some(Agent) => ("AGENT", "Ag"),
        Some(Notifications) => ("NOTIFY", "No"),
        _ => ("QUIT", "Qu"),
    }
}

struct Tile {
    label: Option<InputMode>,
    key: Option<KeyWithModifier>,
    style: TileStyle,
}

impl Bar<'_> {
    fn colors(&self) -> &StyleDeclaration {
        &self.mode.style.colors.text_unselected
    }

    fn plain(&self) -> bool {
        self.arrow.is_empty()
    }

    fn nested(&self) -> bool {
        self.dimmed || self.mode.session_ascended == Some(true)
    }

    fn fill(&self, line: Line) -> String {
        format!("{}{}", line.ansi, fill_line(self.colors().background))
    }

    fn padding(&self, count: usize, dimmed: bool) -> Line {
        let colors = self.colors();
        paint(
            &" ".repeat(count),
            Some(colors.base),
            Some(colors.background),
            if dimmed { "3" } else { "1" },
        )
    }

    fn modifier_prefix(&self, common: &[KeyModifier]) -> String {
        format!(
            " {} +{}",
            modifier_label(common),
            if self.plain() { " " } else { "" }
        )
    }

    fn prefix_suffix(&self) -> Line {
        let bg = Some(self.colors().background);
        paint(self.arrow, bg, bg, "")
    }

    fn shortcut(
        &self,
        label: &str,
        keys: &[KeyWithModifier],
        selected: bool,
        emphasis: usize,
        kind: ShortcutKind,
        hovered: bool,
    ) -> Line {
        if keys.is_empty() {
            return Line::default();
        }
        let labels: Vec<_> = keys.iter().map(key_label).collect();
        let joined = labels.join(match kind {
            ShortcutKind::KeyOnly => "-",
            _ if matches!(
                labels.concat().as_str(),
                "hjkl" | "HJKL" | "←↓↑→" | "←→" | "↓↑" | "[]" | "+-"
            ) =>
            {
                ""
            },
            _ => "|",
        });
        let content = match kind {
            ShortcutKind::KeyOnly => joined.clone(),
            ShortcutKind::Inline => format!("<{joined}> {label}"),
            ShortcutKind::Standalone => label.to_owned(),
        };
        let padding = if self.plain() { 2 } else { 4 };
        let ansi = if hovered && !self.dimmed {
            let colors = &self.mode.style.colors.ribbon_unselected;
            let outer = Some(self.colors().background);
            let bg = Some(colors.emphasis_1);
            let base = |text| paint_ansi(text, Some(colors.base), bg, "1");
            let body = match kind {
                ShortcutKind::Inline => format!(
                    "{}{}{}",
                    base(" <"),
                    paint_ansi(&joined, Some(colors.emphasis_0), bg, "1"),
                    base(&format!("> {label} ")),
                ),
                _ => base(&format!(" {label} ")),
            };
            let face = format!("{}{body}", paint_ansi(self.arrow, outer, bg, ""));
            format!(
                "{}{}",
                mark_button(&face, selected, false),
                paint_ansi(self.arrow, bg, outer, "")
            )
        } else {
            let text = Text::new(&content);
            let text = if self.dimmed {
                text.disabled()
            } else {
                let text = if selected { text.selected() } else { text };
                match kind {
                    ShortcutKind::KeyOnly => text.color_all(0),
                    ShortcutKind::Inline => text.color_range(0, 1..joined.chars().count() + 1),
                    ShortcutKind::Standalone => text,
                }
            };
            serialize_ribbon(&text)
        };
        let ribbon = Line::encoded(
            ansi,
            ansi_len(&content) + padding,
            grid_width(&content) + padding,
        );
        if matches!(kind, ShortcutKind::Standalone) {
            let mut keys = component_keys(keys, emphasis, self.dimmed);
            keys.add(ribbon);
            keys
        } else {
            ribbon
        }
    }

    fn classic_tile(
        &self,
        style: TileStyle,
        lead_arrow: bool,
        label: &str,
        key: Option<(&str, ClassicForm)>,
    ) -> Line {
        let colors = &self.mode.style.colors;
        let outer = Some(self.colors().background);
        let ribbon = if style == TileStyle::Selected {
            &colors.ribbon_selected
        } else {
            &colors.ribbon_unselected
        };
        let bg = Some(if style == TileStyle::Alternate && self.plain() {
            ribbon.base
        } else {
            ribbon.background
        });
        let fg = if style == TileStyle::Alternate {
            outer
        } else {
            Some(ribbon.base)
        };
        let disabled = style == TileStyle::Disabled;
        let attrs = if disabled { "2;3" } else { "1" };
        let mut line = Line::default();
        if lead_arrow {
            line.add(paint(self.arrow, outer, bg, ""));
        }
        if let Some((key, form)) = key {
            let key_fg = Some(if disabled {
                ribbon.base
            } else {
                ribbon.emphasis_0
            });
            if matches!(form, ClassicForm::KeyOnly) {
                line.add(paint(&format!(" {key} "), key_fg, bg, attrs));
            } else {
                line.add(paint(" <", fg, bg, attrs));
                line.add(paint(key, key_fg, bg, attrs));
                line.add(paint("> ", fg, bg, attrs));
            }
        }
        if !matches!(key, Some((_, ClassicForm::KeyOnly))) {
            let text = if key.is_none() {
                format!(" {label} ")
            } else {
                format!("{label} ")
            };
            line.add(paint(&text, Some(ribbon.base), bg, attrs));
        }
        line.ansi = mark_button(&line.ansi, style == TileStyle::Selected, false);
        line.add(paint(
            self.arrow,
            bg,
            outer,
            if disabled { "" } else { "1" },
        ));
        line
    }
}

impl Bar<'_> {
    // Use only spare cells. Keep a gap on either side and skip labels that
    // cannot fit whole, in the priority order already chosen by the host.
    fn segments(
        &self,
        line: &mut Line,
        space: usize,
        segments: &[StatusSegmentView],
        frame: &mut StatusFrame,
    ) {
        let colors = self.colors();
        let mut left = space;
        for (index, segment) in segments.iter().enumerate() {
            if left < 3 {
                break;
            }
            let text = strip_control_characters(&segment.text);
            let width = grid_width(&text);
            let room = width.max(ansi_len(&text));
            let button = segment.handle.is_some();
            if width == 0 || room + 2 > left {
                continue;
            }
            let (fg, attrs) = match segment.style {
                StatusStyle::Plain => (colors.base, if button { "4" } else { "" }),
                StatusStyle::Emphasis => (colors.emphasis_1, if button { "1;4" } else { "1" }),
                StatusStyle::Warning => (colors.emphasis_3, if button { "1;4" } else { "1" }),
            };
            line.add(self.padding(1, false));
            if button {
                frame
                    .segment_actions
                    .push((line.cols..line.cols + width, index));
            }
            line.add(paint(&text, Some(fg), Some(colors.background), attrs));
            left -= room + 1;
        }
    }

    fn classic_strip(
        &self,
        cols: usize,
        segments: &[StatusSegmentView],
        frame: &mut StatusFrame,
    ) -> Line {
        use InputMode::*;
        let cols = cols.min(10_000);
        let mode = self.mode.mode;
        let current = match mode {
            RenamePane | Select => Pane,
            RenameTab => Tab,
            Search | EnterSearch => Scroll,
            mode => mode,
        };
        let mut tiles: Vec<_> = MODE_TILES
            .iter()
            .enumerate()
            .map(|(index, &target)| {
                let selected = target == Some(current);
                let style = if selected {
                    TileStyle::Selected
                } else if mode == Locked {
                    TileStyle::Disabled
                } else if index % 2 == 1 {
                    TileStyle::Alternate
                } else {
                    TileStyle::Unselected
                };
                Tile {
                    label: target,
                    key: bound(
                        self.mode,
                        mode,
                        if selected { Some(Normal) } else { target },
                    ),
                    style,
                }
            })
            .collect();
        if matches!(mode, Tmux | Notifications) {
            tiles.push(Tile {
                label: Some(mode),
                key: bound(self.mode, mode, Some(Normal)),
                style: TileStyle::Selected,
            });
        }
        let bindings = mode_bindings(self.mode, mode);
        let switch_keys: Vec<_> = bindings
            .iter()
            .filter_map(|(key, actions)| {
                (!generic(key)
                    && match actions.first() {
                        Some(Action::Quit) => true,
                        Some(Action::SwitchToMode { input_mode }) => {
                            *input_mode == Normal || MODE_TILES.contains(&Some(*input_mode))
                        },
                        _ => false,
                    })
                .then_some(key.clone())
            })
            .collect();
        let common = modifiers(&switch_keys);
        let mut initial = Line::default();
        if !common.is_empty() {
            let colors = self.colors();
            initial.add(paint(
                &self.modifier_prefix(&common),
                Some(colors.base),
                Some(colors.background),
                "1",
            ));
            initial.add(self.prefix_suffix());
        }
        let mut line = [
            ClassicForm::Full,
            ClassicForm::Abbreviated,
            ClassicForm::KeyOnly,
        ]
        .into_iter()
        .find_map(|form| {
            let mut line = initial.clone();
            for tile in &tiles {
                if tile.key.is_none() && tile.style != TileStyle::Disabled {
                    continue;
                }
                let key = tile
                    .key
                    .as_ref()
                    .map(|key| {
                        let key = key.strip_common_modifiers(&common);
                        if matches!(form, ClassicForm::Abbreviated) {
                            let mut label = String::new();
                            for modifier in &key.key_modifiers {
                                if !label.is_empty() {
                                    label.push('-');
                                }
                                label.push_str(match modifier {
                                    KeyModifier::Ctrl => "^C",
                                    KeyModifier::Alt => "^A",
                                    KeyModifier::Shift => "^Sh",
                                    KeyModifier::Super => "^Su",
                                });
                            }
                            if !label.is_empty() {
                                label.push(' ');
                            }
                            label.push_str(&key_label(&KeyWithModifier::new(key.bare_key)));
                            label
                        } else {
                            key_label(&key)
                        }
                    })
                    .unwrap_or_default();
                line.add(self.classic_tile(
                    tile.style,
                    !common.is_empty() || line.len != 0,
                    tile_label(tile.label).0,
                    Some((&key, form)),
                ));
            }
            (line.len < cols && line.cols <= cols).then_some(line)
        })
        .unwrap_or_default();
        if let Some(name) = self
            .tab
            .and_then(|tab| tab.active_swap_layout_name.as_deref())
        {
            let name = strip_control_characters(&sanitize(name)).to_ascii_uppercase();
            let style = if mode == Locked {
                TileStyle::Disabled
            } else if self.tab.is_some_and(|tab| tab.is_swap_layout_dirty) {
                TileStyle::Unselected
            } else {
                TileStyle::Selected
            };
            let indicator = self.classic_tile(style, true, &name, None);
            let mut with_keys = Line::default();
            if mode != Locked {
                let keys: Vec<_> = [Action::PreviousSwapLayout, Action::NextSwapLayout]
                    .into_iter()
                    .flat_map(|action| action_keys(&bindings, &[action]))
                    .collect();
                let ansi = classic_keys(&keys, self.colors(), Some(self.colors().background));
                with_keys = Line::classic(ansi);
                with_keys.len = sanitize(&with_keys.ansi).len();
                with_keys.add(self.padding(1, false));
                with_keys.add(indicator.clone());
                with_keys.add(self.padding(1, false));
            }
            let legacy = cols - line.len;
            let remaining = cols - line.cols;
            let fitted = if mode != Locked && with_keys.fits(legacy, remaining) {
                Some(with_keys)
            } else if indicator.fits(legacy, remaining) {
                Some(indicator)
            } else {
                None
            };
            if let Some(fitted) = fitted {
                let space = (legacy - fitted.len).min(remaining - fitted.cols);
                let end = line.cols + space;
                self.segments(&mut line, space, segments, frame);
                line.add(self.padding(end - line.cols, false));
                line.add(fitted);
                return line;
            }
        }
        let space = cols.saturating_sub(line.room());
        self.segments(&mut line, space, segments, frame);
        line
    }

    fn mode_indicators(&self, cols: usize) -> Option<Line> {
        use InputMode::*;
        let locked = self.mode.base_mode == Some(Locked);
        let tile = |mode, label, target, style| Tile {
            label,
            key: bound(self.mode, mode, target),
            style,
        };
        let mut all = vec![
            (
                Locked,
                vec![tile(
                    Locked,
                    Some(if locked { Normal } else { Locked }),
                    Some(Normal),
                    if locked {
                        TileStyle::Unselected
                    } else {
                        TileStyle::Selected
                    },
                )],
            ),
            (
                Normal,
                MODE_TILES
                    .into_iter()
                    .map(|target| {
                        let unlock = target == Some(Locked) && locked;
                        tile(
                            Normal,
                            if unlock { Some(Normal) } else { target },
                            target,
                            if unlock {
                                TileStyle::Selected
                            } else {
                                TileStyle::Unselected
                            },
                        )
                    })
                    .collect(),
            ),
        ];
        for (mode, label) in [
            (Agent, Agent),
            (Pane, Pane),
            (Notifications, Notifications),
            (Select, Pane),
            (Tab, Tab),
            (Resize, Resize),
            (Move, Move),
            (Scroll, Scroll),
            (Session, Session),
        ] {
            let mut tiles = Vec::new();
            if locked || mode == Notifications {
                tiles.push(tile(mode, Some(Normal), Some(Locked), TileStyle::Selected));
            }
            tiles.push(tile(mode, Some(label), Some(Normal), TileStyle::Selected));
            all.push((mode, tiles));
        }
        let keys: Vec<_> = all
            .iter()
            .flat_map(|(_, tiles)| tiles)
            .filter_map(|tile| tile.key.as_ref())
            .filter(|key| !generic(key))
            .cloned()
            .collect();
        let common = modifiers(&keys);
        let mut left = Line::default();
        if let Some((_, tiles)) = all.into_iter().find(|(mode, _)| *mode == self.mode.mode) {
            if !common.is_empty() {
                left = text_part(&self.modifier_prefix(&common), None, self.dimmed);
                left.add(self.prefix_suffix());
            }
            for short in [false, true] {
                let mut candidate = left.clone();
                for tile in &tiles {
                    let Some(key) = &tile.key else { continue };
                    let labels = tile_label(tile.label);
                    let key = key.strip_common_modifiers(&common);
                    let kind = if common.is_empty() {
                        ShortcutKind::Standalone
                    } else if short {
                        ShortcutKind::KeyOnly
                    } else {
                        ShortcutKind::Inline
                    };
                    candidate.add(self.shortcut(
                        if short { labels.1 } else { labels.0 },
                        &[key],
                        tile.style == TileStyle::Selected,
                        3,
                        kind,
                        false,
                    ));
                }
                if candidate.fits(cols, cols) {
                    return Some(candidate);
                }
            }
        }
        left.fits(cols, cols).then_some(left)
    }

    fn group_separator(&self) -> Line {
        use InputMode::*;
        let label = match self.mode.mode {
            RenamePane => " RENAMING PANE ",
            RenameTab => " RENAMING TAB ",
            EnterSearch => " ENTERING SEARCH TERM ",
            Search => " SEARCHING ",
            _ => "",
        };
        let sep = if self.plain() { " " } else { self.arrow };
        let fg = Some(self.colors().emphasis_0);
        let bg = Some(self.mode.style.colors.ribbon_selected.base);
        let mut line = paint(label, fg, bg, "1");
        line.add(paint(sep, bg, fg, "1"));
        line.add(paint(" ", fg, fg, "1"));
        line.add(paint(sep, fg, bg, "1"));
        line
    }
}

type AdaptiveLine = (Line, Option<Range<usize>>, Option<Range<usize>>);

fn choose(
    keys: Vec<KeyWithModifier>,
    preferred: impl Fn(&KeyWithModifier) -> bool,
) -> Vec<KeyWithModifier> {
    keys.iter()
        .find(|key| preferred(key))
        .cloned()
        .or_else(|| keys.into_iter().next())
        .into_iter()
        .collect()
}

impl Bar<'_> {
    fn secondary(
        &self,
        state: &StatusSnapshot<'_>,
        legacy: usize,
        cols: usize,
    ) -> Option<AdaptiveLine> {
        use Action::*;
        use Direction::{Down, Left, Right, Up};

        let bindings = mode_bindings(self.mode, self.mode.mode);
        let lookup = |action| action_keys(&bindings, &[action]);
        let preferred_alt = |letter, action| {
            choose(lookup(action), |key| {
                *key == KeyWithModifier::new(BareKey::Char(letter)).with_alt_modifier()
            })
        };
        let new_pane = preferred_alt('n', new_pane(None));
        let floating = preferred_alt('f', ToggleFloatingPanes);
        let increase = lookup(Resize {
            resize: ResizeKind::Increase,
            direction: None,
        });
        let fallback = increase.first().cloned();
        let mut sizes = choose(increase, |key| key.bare_key == BareKey::Char('+'));
        let decrease = lookup(Resize {
            resize: ResizeKind::Decrease,
            direction: None,
        });
        sizes.extend(
            decrease
                .into_iter()
                .find(|key| key.bare_key == BareKey::Char('-'))
                .or(fallback),
        );
        let focus: Vec<_> = [
            (Left, BareKey::Left),
            (Down, BareKey::Down),
            (Up, BareKey::Up),
            (Right, BareKey::Right),
        ]
        .into_iter()
        .flat_map(|(direction, bare)| {
            let action = if matches!(direction, Left | Right) {
                MoveFocusOrTab { direction }
            } else {
                MoveFocus { direction }
            };
            choose(lookup(action), |key| key.bare_key == bare)
        })
        .collect();
        let group_id = |tab: &TabInfo| tab.group.as_ref().map_or(0, |group| group.id);
        let multiple_groups = state
            .tabs
            .split_first()
            .is_some_and(|(first, rest)| rest.iter().any(|tab| group_id(tab) != group_id(first)));
        let groups: Vec<_> = if !focus.is_empty() && multiple_groups {
            [GoToPreviousTabGroup, GoToNextTabGroup]
                .into_iter()
                .flat_map(|action| own_key(lookup(action)))
                .collect()
        } else {
            Vec::new()
        };
        let keys: Vec<_> = [&new_pane, &focus, &sizes, &groups, &floating]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let common = modifiers(&keys);
        let selected = self.tab.is_some_and(|tab| tab.are_floating_panes_visible);
        let multi = self.tab.is_some_and(|tab| {
            if selected {
                tab.selectable_floating_panes_count > 1
            } else {
                tab.selectable_tiled_panes_count > 1
            }
        });
        for short in [false, true] {
            let (mut line, kind) = if common.is_empty() {
                (Line::default(), ShortcutKind::Standalone)
            } else {
                (
                    text_part(
                        &format!("{} + ", modifier_label(&common)),
                        Some(0),
                        self.dimmed,
                    ),
                    ShortcutKind::Inline,
                )
            };
            let mut add = |label, keys: &[KeyWithModifier], selected, hovered| {
                let keys: Vec<_> = keys
                    .iter()
                    .map(|key| key.strip_common_modifiers(&common))
                    .collect();
                let start = line.cols;
                line.add(self.shortcut(label, &keys, selected, 0, kind, hovered));
                (start < line.cols).then_some(start..line.cols)
            };
            let new_pane_range = add(
                if short { "New" } else { "New Pane" },
                &new_pane,
                false,
                state.new_pane_hovered,
            );
            if multi {
                add(
                    if short { "Focus" } else { "Change Focus" },
                    &focus,
                    false,
                    false,
                );
                add("Resize", &sizes, false, false);
            }
            add(
                if short { "Groups" } else { "Switch group" },
                &groups,
                false,
                false,
            );
            let floating_range = add("Floating", &floating, selected, state.floating_hovered);
            if line.fits(legacy, cols) {
                return (line.len != 0).then_some((line, new_pane_range, floating_range));
            }
        }
        None
    }

    fn status(&self, state: &StatusSnapshot<'_>, legacy: usize, cols: usize) -> Line {
        let colors = self.colors();
        let counts = state.counts;
        let dim = (colors.base, "2");
        let clock = (colors.emphasis_1, "1");
        let mut counts_line = Line::encoded("\x1b[0m".into(), 0, 0);
        let part = |text: &str, (fg, attrs)| {
            let (fg, attrs) = if self.dimmed {
                (colors.base, "3")
            } else {
                (fg, attrs)
            };
            Line::encoded(
                paint_ansi(text, Some(fg), Some(colors.background), attrs),
                ansi_len(text),
                grid_width(text),
            )
        };
        for (count, simple, glyph, fg) in [
            (
                counts.waiting,
                "w",
                "◆",
                self.mode.style.colors.exit_code_error.base,
            ),
            (counts.busy, "b", "●", colors.emphasis_2),
            (counts.idle, "i", "·", colors.base),
        ] {
            if count > 0 {
                if counts_line.len > 0 {
                    counts_line.add(part(" ", dim));
                }
                let mark = if self.plain() {
                    format!("{count}{simple}")
                } else {
                    format!("{glyph}{count}")
                };
                counts_line.add(part(&mark, if simple == "i" { dim } else { (fg, "1") }));
            }
        }
        let time = strip_control_characters(state.time);
        let date = strip_control_characters(state.date);
        let tokens = state.session_usage.map(|u| compact_tokens(u.total_tokens));
        let cost = state
            .session_usage
            .and_then(|u| u.cost.as_ref())
            .map(compact_cost);
        for (with_time, with_date, with_usage, fields) in [
            (true, true, true, 2),
            (true, false, true, 2),
            (true, false, true, 1),
            (true, false, true, 0),
            (true, false, false, 0),
            (false, false, false, 0),
        ] {
            let mut line = counts_line.clone();
            if let Some(usage) = state.usage.filter(|_| with_usage) {
                if line.len > 0 {
                    line.add(part(" ", dim));
                }
                let usage = match usage {
                    WeeklyUsage::Unknown => "?".into(),
                    WeeklyUsage::Percent(value) => format!("{value}%"),
                };
                let text = format!("◔ {usage}{}", if state.usage_stale { " stale" } else { "" });
                line.add(part(&text, if state.usage_stale { dim } else { clock }));
            }
            for field in [tokens.as_ref(), cost.as_ref()]
                .into_iter()
                .take(fields)
                .flatten()
            {
                if line.len > 0 {
                    line.add(part(" ", dim));
                }
                line.add(part(field, clock));
            }
            if with_time {
                if line.len > 0 {
                    line.add(part("   ", dim));
                }
                line.add(part(&time, clock));
            }
            if with_date {
                line.add(part("  ", dim));
                line.add(part(&date, dim));
            }
            if line.fits(legacy, cols) {
                return line;
            }
        }
        Line::default()
    }

    fn adaptive(
        &self,
        state: &StatusSnapshot<'_>,
        cols: usize,
        frame: &mut StatusFrame,
    ) -> AdaptiveLine {
        if let Some(message) = self.override_message(state, cols) {
            return (message, None, None);
        }
        let Some(mut left) = self.mode_indicators(cols) else {
            return (Line::default(), None, None);
        };
        let legacy = cols - left.len;
        let remaining = cols - left.cols;
        if matches!(self.mode.mode, InputMode::Normal | InputMode::Locked) {
            let (right, new_pane, floating) = state
                .hint_revealed
                .then(|| self.secondary(state, legacy, remaining))
                .flatten()
                .unwrap_or_else(|| (self.status(state, legacy, remaining), None, None));
            let padding = legacy
                .saturating_sub(right.len + 1)
                .min(remaining - right.cols);
            let end = left.cols + padding;
            self.segments(&mut left, padding, state.segments, frame);
            left.add(self.padding(end - left.cols, self.dimmed));
            let shift = |range: Range<usize>| range.start + left.cols..range.end + left.cols;
            let new_pane = new_pane.map(shift);
            let floating = floating.map(shift);
            left.add(right);
            return (left, new_pane, floating);
        }
        let separator = self.group_separator();
        if separator.fits(legacy, remaining) {
            left.add(separator);
            let (ansi, len, width) = render_hints_with_columns(
                self.mode,
                cols - left.len,
                cols - left.cols,
                false,
                |_, label, keys| {
                    let line =
                        self.shortcut(label, keys, false, 2, ShortcutKind::Standalone, false);
                    (line.ansi, line.len, line.cols)
                },
            );
            left.add(Line::encoded(ansi, len, width));
        }
        let space = cols.saturating_sub(left.room());
        self.segments(&mut left, space, state.segments, frame);
        (left, None, None)
    }
}

impl Bar<'_> {
    fn override_message(&self, state: &StatusSnapshot<'_>, cols: usize) -> Option<Line> {
        let colors = self.colors();
        if self.nested() {
            let (label, keys) = if self.dimmed {
                (" Ascend: ", &self.mode.nested_ascend_keys)
            } else {
                (" Descend: ", &self.mode.nested_descend_keys)
            };
            let keys = if keys.is_empty() {
                paint("<unbound>", None, None, "2;3")
            } else {
                let sep = paint_ansi(" + ", Some(colors.base), None, "");
                Line::classic(
                    keys.iter()
                        .map(|key| classic_keys(std::slice::from_ref(key), colors, None))
                        .collect::<Vec<_>>()
                        .join(&sep),
                )
            };
            let mut full = paint(label, None, None, "2;3");
            full.add(keys.clone());
            return Some(if full.fits(cols, cols) {
                full
            } else if keys.fits(cols, cols) {
                keys
            } else {
                Line::default()
            });
        }
        if let Some(destination) = state.copied {
            let text = match destination {
                CopyDestination::Command => "Text piped to external command",
                CopyDestination::Primary => "Text copied to system primary selection",
                CopyDestination::System => "Text copied to system clipboard",
            };
            return Some(text_part(prefix(text, cols), Some(2), false));
        }
        state.clipboard_failure.then(|| {
            paint(
                prefix(" Error using the system clipboard.", cols),
                Some(colors.emphasis_3),
                None,
                "1",
            )
        })
    }

    fn classic_message(&self, state: &StatusSnapshot<'_>, cols: usize) -> Line {
        if let Some(message) = self.override_message(state, cols) {
            return message;
        }
        let Some(tab) = self.tab else {
            return Line::default();
        };
        let mode = self.mode.mode;
        let colors = self.colors();
        if !matches!(mode, InputMode::Normal | InputMode::Locked) {
            let (ansi, len, width) =
                render_hints_with_columns(self.mode, cols, cols, true, |first, label, keys| {
                    let mut line =
                        paint(if first { " " } else { " / " }, Some(colors.base), None, "");
                    line.add(Line::classic(classic_keys(keys, colors, None)));
                    line.add(paint(&format!(" {label}"), Some(colors.base), None, "1"));
                    (line.ansi, line.len, line.cols)
                });
            return Line::encoded(ansi, len, width);
        }
        let locked = if mode == InputMode::Locked {
            " -- INTERFACE LOCKED -- "
        } else {
            ""
        };
        if !tab.is_fullscreen_active && !tab.are_floating_panes_visible {
            if mode == InputMode::Normal {
                let (ansi, _) = render_tip(self.mode, state.tip_name, cols);
                return Line::classic(ansi);
            }
            return if locked.len() <= cols {
                paint(locked, Some(colors.base), None, "1")
            } else {
                Line::default()
            };
        }

        let base = colors.base;
        let mut line = Line::default();
        let mut add = |text: &str, fg| {
            let clipped = prefix(text, cols - line.cols);
            line.add(paint(clipped, Some(fg), None, "1"));
            clipped.len() == text.len()
        };
        if !add(locked, base) || !add(" (", base) {
            return line;
        }
        if tab.is_fullscreen_active {
            if !add("FULLSCREEN", colors.emphasis_0) {
                return line;
            }
            let count = tab.panes_to_hide.to_string();
            let count_prefix = "): + ";
            if count_prefix.len() + count.len() <= cols - line.cols {
                line.add(paint(count_prefix, Some(base), None, "1"));
                line.add(paint(&count, Some(colors.emphasis_2), None, "1"));
                let suffix = prefix(" hidden panes", cols - line.cols);
                line.add(paint(suffix, Some(base), None, "1"));
            } else {
                line.add(paint(prefix(")", cols - line.cols), Some(base), None, "1"));
            }
        } else if add("FLOATING PANES VISIBLE", colors.emphasis_0) {
            if mode == InputMode::Normal {
                let first_key = |mode, actions: &[Action]| {
                    action_keys(&mode_bindings(self.mode, mode), actions)
                        .first()
                        .map_or_else(|| "?".to_owned(), key_label)
                };
                let pane = first_key(mode, &[switch_mode(InputMode::Pane)]);
                let toggle = first_key(
                    InputMode::Pane,
                    &[Action::ToggleFloatingPanes, switch_mode(InputMode::Normal)],
                );
                let instruction = [
                    ("): Press ", base),
                    (&pane, colors.emphasis_2),
                    (", <", base),
                    (&toggle, colors.emphasis_2),
                    ("> to hide.", base),
                ];
                // Keep both keys and adjacent punctuation together across style changes.
                let width: usize = instruction.iter().map(|(text, _)| grid_width(text)).sum();
                if width <= cols - line.cols {
                    for (text, fg) in instruction {
                        line.add(paint(text, Some(fg), None, "1"));
                    }
                    return line;
                }
            }
            line.add(paint(prefix(")", cols - line.cols), Some(base), None, "1"));
        }
        line
    }
}

#[cfg(test)]
#[path = "unit/status_render.rs"]
mod tests;
