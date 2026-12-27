use yinz_plugin_sdk::{
    types::{
        data::{BareKey, InputMode, KeyWithModifier, ModeInfo},
        geometry::{Direction, Resize},
        input::{
            actions::{Action, ActionKind, SearchDirection, SearchOption},
            layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias},
        },
        tab_bar::cell_width,
    },
    ui::{
        serialize_table_with_coordinates, serialize_text, serialize_text_with_coordinates, Table,
        Text,
    },
};

use crate::{bar_hints::mode_bindings, common_ui::effective_default_mode};

use super::{clip, key_label, literal, ribbon, Run};

#[derive(Clone, Copy)]
enum BindingAction<'a> {
    Action(&'a Action),
    Palette,
}

impl<'a> BindingAction<'a> {
    fn from_sequence(actions: &'a [Action], base: InputMode) -> Option<Self> {
        Some(match actions {
            [Action::SwitchToMode { input_mode }, Action::ToggleCommandPalette]
                if *input_mode == base =>
            {
                Self::Palette
            },
            [Action::SwitchToMode { input_mode }, opened @ (Action::OpenAgents | Action::OpenSessions)]
                if *input_mode == base =>
            {
                Self::Action(opened)
            },
            [first, ..] => Self::Action(first),
            [] => return None,
        })
    }

    fn launch(self) -> Option<Launch<'a>> {
        match self {
            Self::Action(Action::LaunchPlugin {
                plugin,
                should_float,
                should_open_in_place,
                skip_cache,
                ..
            }) => Some(Launch {
                plugin,
                should_float: *should_float,
                should_open_in_place: *should_open_in_place,
                skip_cache: *skip_cache,
                move_to_focused_tab: None,
            }),
            Self::Action(Action::LaunchOrFocusPlugin {
                plugin,
                should_float,
                should_open_in_place,
                skip_cache,
                move_to_focused_tab,
                ..
            }) => Some(Launch {
                plugin,
                should_float: *should_float,
                should_open_in_place: *should_open_in_place,
                skip_cache: *skip_cache,
                move_to_focused_tab: Some(*move_to_focused_tab),
            }),
            _ => None,
        }
    }

    fn launches(self, name: &str) -> bool {
        self.launch().is_some_and(|launch| {
            !matches!(
                launch.plugin,
                RunPluginOrAlias::RunPlugin(RunPlugin {
                    location: RunPluginLocation::Git(_),
                    ..
                })
            ) && launch.plugin.location_string() == name
        })
    }

    fn identity(self) -> Identity<'a> {
        use Action::*;
        let Self::Action(action) = self else {
            return Identity::Named("Command palette");
        };
        Identity::Named(match action {
            SwitchToMode { input_mode } => return Identity::Mode(*input_mode),
            MovePane { direction } => return Identity::MovePane(direction.is_some()),
            MoveFocus { .. } => "Move focus",
            Resize {
                direction: None, ..
            } => "Increase or decrease size",
            Resize {
                resize: yinz_plugin_sdk::types::geometry::Resize::Increase,
                ..
            } => "Increase size in direction",
            Resize { .. } => "Decrease size in direction",
            NewPane {
                direction: None, ..
            } => "New pane",
            NewPane { .. } => "Split right/down",
            Search { .. } => "Search",
            PanPane { .. } => "Pan pane",
            FollowPaneCursor => "Follow cursor",
            MovePaneToPreviousTabGroup | MovePaneToNextTabGroup => "Move pane to adjacent group",
            BreakPaneLeft | BreakPaneRight => "Break pane to adjacent tab",
            GoToPreviousTab | GoToNextTab => "Move tab focus",
            ScrollUp | ScrollDown => "Scroll",
            PageScrollUp | PageScrollDown => "Scroll page",
            HalfPageScrollUp | HalfPageScrollDown => "Scroll half Page",
            OpenAgents => "Agents",
            OpenSessions => "Switch session",
            TogglePaneEmbedOrFloating => "Float or embed",
            NewStackedPane { .. } => "New stacked pane",
            ToggleFocusFullscreen => "Toggle fullscreen",
            ToggleFloatingPanes => "Show/hide floating panes",
            CloseFocus => "Close pane",
            CloseTab => "Close tab",
            ToggleActiveSyncTab => "Sync panes in tab",
            ToggleTab => "Circle tab focus",
            BreakPane => "Break pane to new tab",
            EditScrollback { .. } => "Open pane scrollback in editor",
            NewTab { .. } => "New tab",
            Detach => "Detach",
            Quit => "Quit",
            _ if self.launches("session-manager") => "Session manager",
            _ if self.launches("configuration") => "Configuration",
            _ if self.launches("plugin-manager") => "Plugin manager",
            _ => {
                return match self.launch() {
                    Some(launch) if matches!(launch.plugin, RunPluginOrAlias::Alias(_)) => {
                        Identity::Alias(launch)
                    },
                    _ => Identity::Other(action),
                };
            },
        })
    }
}

// PluginAlias equality compares its name and configuration.
#[derive(PartialEq, Eq)]
struct Launch<'a> {
    plugin: &'a RunPluginOrAlias,
    should_float: bool,
    should_open_in_place: bool,
    skip_cache: bool,
    // The presence of this field also distinguishes LaunchOrFocusPlugin.
    move_to_focused_tab: Option<bool>,
}

#[derive(PartialEq, Eq)]
enum Identity<'a> {
    Named(&'static str),
    Mode(InputMode),
    MovePane(bool),
    Alias(Launch<'a>),
    Other(&'a Action),
}

impl Identity<'_> {
    fn description(&self) -> String {
        match self {
            Self::Named(label) => (*label).into(),
            Self::Mode(mode) => match mode {
                InputMode::RenamePane => "Rename pane".into(),
                InputMode::RenameTab => "Rename tab".into(),
                InputMode::EnterSearch => "Search".into(),
                InputMode::Locked => "Lock".into(),
                InputMode::Normal => "Unlock".into(),
                _ => format!("{mode:?}"),
            },
            Self::MovePane(_) => "Move pane".into(),
            Self::Alias(_) | Self::Other(_) => "Other action".into(),
        }
    }
}

enum Predicate {
    Kind(ActionKind),
    Mode(InputMode),
    NewPane(Option<Direction>),
    NewTab,
    Direction(ActionKind, Direction),
    Resize(Resize, Option<Direction>),
    Search(SearchDirection),
    SearchOption(SearchOption),
    Plugin(&'static str),
    Palette,
}

impl Predicate {
    fn matches(&self, binding: BindingAction<'_>) -> bool {
        let BindingAction::Action(action) = binding else {
            return matches!(self, Self::Palette);
        };
        match (self, action) {
            (Self::Kind(kind), action) => *kind == ActionKind::from(action),
            (Self::Mode(mode), Action::SwitchToMode { input_mode }) => mode == input_mode,
            (
                Self::NewPane(expected),
                Action::NewPane {
                    direction,
                    pane_name: None,
                    ..
                },
            ) => expected == direction,
            (
                Self::NewTab,
                Action::NewTab {
                    layout_source: None,
                    unresolved_layout_dir: None,
                    tiled_layout: None,
                    swap_tiled_layouts: None,
                    swap_floating_layouts: None,
                    tab_name: None,
                    should_change_focus_to_new_tab: true,
                    cwd: None,
                    ..
                },
            ) => true,
            (
                Self::Direction(kind, expected),
                Action::MoveFocus { direction }
                | Action::MovePane {
                    direction: Some(direction),
                }
                | Action::MoveTextSelection { direction }
                | Action::MoveNotificationSelection { direction },
            ) => *kind == ActionKind::from(action) && expected == direction,
            (Self::Resize(size, expected), Action::Resize { resize, direction }) => {
                size == resize && expected == direction
            },
            (Self::Search(expected), Action::Search { direction }) => expected == direction,
            (Self::SearchOption(expected), Action::SearchToggleOption { option }) => {
                expected == option
            },
            (Self::Plugin(name), _) => binding.launches(name),
            _ => false,
        }
    }
}

fn predicates(mode: InputMode) -> Vec<Predicate> {
    use ActionKind as Kind;
    use Direction::{Down, Left, Right, Up};
    use InputMode::*;
    use Predicate as P;

    let directions = [Left, Down, Up, Right];
    let directed = |kind| directions.map(|direction| P::Direction(kind, direction));
    match mode {
        Locked => vec![P::Mode(Normal)],
        Normal => [Locked, Pane, Tab, Resize, Move, Scroll, Session, Agent]
            .into_iter()
            .map(P::Mode)
            .chain([P::Kind(Kind::Quit)])
            .collect(),
        Pane => [P::NewPane(None)]
            .into_iter()
            .chain(directed(Kind::MoveFocus))
            .chain([
                P::Kind(Kind::CloseFocus),
                P::Mode(RenamePane),
                P::Kind(Kind::ToggleFocusFullscreen),
                P::Kind(Kind::ToggleFloatingPanes),
                P::Kind(Kind::TogglePaneEmbedOrFloating),
                P::Kind(Kind::NewStackedPane),
                P::NewPane(Some(Right)),
                P::NewPane(Some(Down)),
            ])
            .collect(),
        Tab => vec![
            P::Kind(Kind::GoToPreviousTab),
            P::Kind(Kind::GoToNextTab),
            P::NewTab,
            P::Kind(Kind::CloseTab),
            P::Mode(RenameTab),
            P::Kind(Kind::TabNameInput),
            P::Kind(Kind::ToggleActiveSyncTab),
            P::Kind(Kind::BreakPane),
            P::Kind(Kind::BreakPaneLeft),
            P::Kind(Kind::BreakPaneRight),
            P::Kind(Kind::MovePaneToPreviousTabGroup),
            P::Kind(Kind::MovePaneToNextTabGroup),
            P::Kind(Kind::ToggleTab),
        ],
        Resize => {
            use yinz_plugin_sdk::types::geometry::Resize::{Decrease, Increase};
            [P::Resize(Increase, None), P::Resize(Decrease, None)]
                .into_iter()
                .chain(
                    [Increase, Decrease].into_iter().flat_map(|size| {
                        directions.map(|direction| P::Resize(size, Some(direction)))
                    }),
                )
                .collect()
        },
        Move => directed(Kind::MovePane).into(),
        Scroll => vec![
            P::Kind(Kind::ScrollDown),
            P::Kind(Kind::ScrollUp),
            P::Kind(Kind::HalfPageScrollDown),
            P::Kind(Kind::HalfPageScrollUp),
            P::Kind(Kind::PageScrollDown),
            P::Kind(Kind::PageScrollUp),
            P::Mode(EnterSearch),
            P::Kind(Kind::EditScrollback),
            P::Kind(Kind::PanPane),
            P::Kind(Kind::FollowPaneCursor),
        ],
        Search => vec![
            P::Mode(EnterSearch),
            P::Kind(Kind::SearchInput),
            P::Kind(Kind::ScrollDown),
            P::Kind(Kind::ScrollUp),
            P::Kind(Kind::PageScrollDown),
            P::Kind(Kind::PageScrollUp),
            P::Kind(Kind::HalfPageScrollDown),
            P::Kind(Kind::HalfPageScrollUp),
            P::Search(SearchDirection::Down),
            P::Search(SearchDirection::Up),
            P::SearchOption(SearchOption::CaseSensitivity),
            P::SearchOption(SearchOption::Wrap),
            P::SearchOption(SearchOption::WholeWord),
            P::Kind(Kind::PanPane),
            P::Kind(Kind::FollowPaneCursor),
        ],
        Select => directed(Kind::MoveTextSelection)
            .into_iter()
            .chain([P::Kind(Kind::SwapTextSelectionEnds)])
            .collect(),
        Session => vec![
            P::Kind(Kind::Detach),
            P::Palette,
            P::Kind(Kind::OpenSessions),
            P::Plugin("session-manager"),
            P::Plugin("plugin-manager"),
            P::Plugin("configuration"),
        ],
        Notifications => vec![
            P::Direction(Kind::MoveNotificationSelection, Down),
            P::Direction(Kind::MoveNotificationSelection, Up),
            P::Kind(Kind::ActivateNotification),
            P::Kind(Kind::ToggleNotificationDetail),
        ],
        Agent => vec![P::Plugin("new-agent"), P::Kind(Kind::OpenAgents)],
        _ => Vec::new(),
    }
}

fn unmodified(key: &KeyWithModifier) -> Option<BareKey> {
    use BareKey::*;
    key.key_modifiers.is_empty().then_some(match key.bare_key {
        Char('←') => Left,
        Char('↓') => Down,
        Char('↑') => Up,
        Char('→') => Right,
        bare => bare,
    })
}

pub(super) struct ShortcutKeys {
    groups: Vec<String>,
    shortest: String,
}

impl ShortcutKeys {
    pub(super) fn display(&self) -> String {
        self.groups.join("/")
    }

    fn width(&self) -> usize {
        self.groups
            .iter()
            .map(|group| cell_width(group))
            .sum::<usize>()
            + self.groups.len().saturating_sub(1)
    }

    fn fit(&self, mut width: usize) -> String {
        let mut keys = String::new();
        for group in &self.groups {
            let separator = !keys.is_empty();
            let needed = cell_width(group) + usize::from(separator);
            if needed <= width {
                if separator {
                    keys.push('/');
                }
                keys.push_str(group);
                width -= needed;
            }
        }
        if keys.is_empty() {
            // A combined group can be wider than each of its individual bindings.
            clip(&self.shortest, width).into_owned()
        } else {
            keys
        }
    }
}

fn grouped_keys(keys: &[&KeyWithModifier], brackets: bool, lock: bool) -> ShortcutKeys {
    use BareKey::*;
    let wrap = |text: String| if brackets { format!("<{text}>") } else { text };
    let is_exit = |key: &KeyWithModifier| matches!(unmodified(key), Some(Esc | Enter));
    let filter_exit = lock && keys.iter().any(|key| !is_exit(key));
    let keys: Vec<_> = keys
        .iter()
        .copied()
        .filter(|key| !filter_exit || !is_exit(key))
        .collect();
    if let [key] = keys.as_slice() {
        let label = wrap(key_label(key));
        return ShortcutKeys {
            groups: vec![label.clone()],
            shortest: label,
        };
    }
    let orders: &[&[BareKey]] = &[
        &[Char('h'), Char('j'), Char('k'), Char('l')],
        &[Char('H'), Char('J'), Char('K'), Char('L')],
        &[Left, Down, Up, Right],
        &[Char('['), Char(']')],
        &[Char('+'), Char('-'), Char('=')],
        &[PageUp, PageDown],
    ];
    let has_plus = keys.iter().any(|key| unmodified(key) == Some(Char('+')));
    let mut groups = Vec::new();
    for order in orders {
        let mut labels = Vec::new();
        for &bare in *order {
            if has_plus && bare == Char('=') {
                continue;
            }
            let matching = keys.iter().filter(|key| unmodified(key) == Some(bare));
            if matches!(bare, Left | Down | Up | Right) {
                labels.extend(matching.take(1).map(|key| key_label(key)));
            } else {
                labels.extend(matching.map(|key| key_label(key)));
            }
        }
        if !labels.is_empty() {
            groups.push(wrap(labels.join(if *order == [PageUp, PageDown] {
                "|"
            } else {
                ""
            })));
        }
    }
    groups.extend(keys.iter().copied().filter_map(|key| {
        let grouped =
            unmodified(key).is_some_and(|bare| orders.iter().any(|order| order.contains(&bare)));
        (!grouped).then(|| wrap(key_label(key)))
    }));
    let shortest = keys
        .iter()
        .filter(|key| !has_plus || unmodified(key) != Some(Char('=')))
        .map(|key| key_label(key))
        .min_by_key(|label| cell_width(label))
        .map(wrap)
        .unwrap_or_default();
    ShortcutKeys { groups, shortest }
}

pub(super) fn shortcut_rows(mode: &ModeInfo) -> Vec<(ShortcutKeys, String)> {
    let base = effective_default_mode(mode);
    let bindings: Vec<_> = mode_bindings(mode, mode.mode)
        .into_iter()
        .filter_map(|(key, actions)| {
            let action = BindingAction::from_sequence(actions, base)?;
            Some((key, action, action.identity()))
        })
        .collect();
    let mut seen = Vec::new();
    let mut rows = Vec::new();
    for predicate in predicates(mode.mode) {
        // A default binding admits the row. Every binding of that identity can supply its keys.
        if let Some((_, _, identity)) = bindings
            .iter()
            .find(|(_, action, _)| predicate.matches(*action))
            && !seen.contains(&identity)
        {
            let keys: Vec<_> = bindings
                .iter()
                .filter(|(_, _, candidate)| candidate == identity)
                .map(|(key, _, _)| *key)
                .collect();
            let label = if matches!(predicate, Predicate::Plugin("new-agent")) {
                "New agent".into()
            } else {
                identity.description()
            };
            rows.push((
                grouped_keys(
                    &keys,
                    mode.mode != InputMode::Normal,
                    *identity == Identity::Mode(InputMode::Locked),
                ),
                label,
            ));
            seen.push(identity);
        }
    }
    rows
}

enum Content {
    Normal(Vec<Run>),
    Table(Vec<(ShortcutKeys, String)>),
    Fallback(String),
}

/// Prepared compact tooltip. Preferred size and rendering share the same ordered rows.
pub struct TooltipLayout {
    content: Content,
}

impl TooltipLayout {
    pub fn new(mode: &ModeInfo) -> Self {
        let rows = shortcut_rows(mode);
        let content = if mode.mode == InputMode::Normal {
            Content::Normal(
                rows.into_iter()
                    .enumerate()
                    .map(|(index, (key, label))| {
                        let key = key.display();
                        let key = if index == 0 {
                            format!("{key} ")
                        } else {
                            format!(" {key} ")
                        };
                        let mut run = Run {
                            width: cell_width(&key),
                            text: serialize_text(&Text::new(key).opaque().color_all(3)),
                        };
                        run.append(ribbon(mode, &label, false));
                        run
                    })
                    .collect(),
            )
        } else if rows.is_empty() {
            let label = match mode.mode {
                InputMode::EnterSearch => "Entering search term...".into(),
                InputMode::RenameTab => "Renaming tab...".into(),
                InputMode::RenamePane => "Renaming pane...".into(),
                other => format!("{other:?}"),
            };
            Content::Fallback(literal(&label).into_owned())
        } else {
            Content::Table(
                rows.into_iter()
                    .map(|(key, label)| (key, format!("- {label}")))
                    .collect(),
            )
        };
        Self { content }
    }

    /// Preferred (rows, columns), including the extra reserved row outside Normal mode.
    pub fn preferred_size(&self) -> (usize, usize) {
        match &self.content {
            Content::Normal(runs) => (1, runs.iter().map(|run| run.width).sum()),
            Content::Table(rows) => {
                let (keys, labels) = table_widths(rows);
                (rows.len() + 2, keys + 1 + labels)
            },
            Content::Fallback(label) => (3, cell_width(label)),
        }
    }

    /// Render within the provided pane-local viewport.
    pub fn render(&self, rows: usize, cols: usize) -> String {
        if rows == 0 || cols == 0 {
            return String::new();
        }
        match &self.content {
            Content::Normal(runs) => {
                if runs.is_empty() {
                    return String::new();
                }
                let (_, preferred_width) = self.preferred_size();
                let mut x = cols.saturating_sub(preferred_width) / 2;
                let y = (rows - 1) / 2;
                let mut output = format!("\x1b[{};{}H", y + 1, x + 1);
                for run in runs {
                    if run.width > cols - x {
                        let ellipsis = &"..."[..(cols - x).min(3)];
                        if !ellipsis.is_empty() {
                            output.push_str(&serialize_text_with_coordinates(
                                &Text::new(ellipsis).opaque(),
                                x,
                                y,
                                None,
                                None,
                            ));
                        }
                        break;
                    }
                    output.push_str(&run.text);
                    x += run.width;
                }
                output
            },
            Content::Table(entries) => {
                let entries = &entries[..entries.len().min(if rows == 1 { 1 } else { rows - 1 })];
                let (key_width, label_width) = table_widths(entries);
                let aligned = key_width + 1 + label_width <= cols;
                let mut table = Table::new();
                if rows > 1 {
                    table = table.add_row(if aligned { vec![" ", " "] } else { vec![" "] });
                }
                let mut width = 0;
                for (key, label) in entries {
                    if aligned {
                        table = table.add_styled_row(vec![
                            Text::new(key.display()).color_all(3),
                            Text::new(label),
                        ]);
                        width = key_width + 1 + label_width;
                    } else {
                        // Let each row spend its remaining cells on complete bindings.
                        let label = clip(label, cols.saturating_sub(cell_width(&key.shortest) + 1));
                        let key =
                            key.fit(cols - cell_width(&label) - usize::from(!label.is_empty()));
                        let key_chars = key.chars().count();
                        let row = if label.is_empty() {
                            key
                        } else {
                            format!("{key} {label}")
                        };
                        width = width.max(cell_width(&row));
                        table =
                            table.add_styled_row(vec![Text::new(row).color_range(3, ..key_chars)]);
                    }
                }
                positioned_table(
                    &table,
                    width,
                    entries.len() + usize::from(rows > 1),
                    rows,
                    cols,
                )
            },
            Content::Fallback(label) => {
                let label = clip(label, cols);
                let mut table = Table::new();
                if rows > 1 {
                    table = table.add_row(vec![" "]);
                }
                table = table.add_styled_row(vec![Text::new(&label).color_all(0)]);
                positioned_table(&table, cell_width(&label), rows.min(2), rows, cols)
            },
        }
    }
}

fn table_widths(rows: &[(ShortcutKeys, String)]) -> (usize, usize) {
    rows.iter().fold((0, 0), |(keys, labels), (key, label)| {
        (keys.max(key.width()), labels.max(cell_width(label)))
    })
}

fn positioned_table(
    table: &Table,
    width: usize,
    height: usize,
    rows: usize,
    cols: usize,
) -> String {
    // The fitted cells already include inter-column space. The parser's width
    // admission also charges a separator after the last column.
    serialize_table_with_coordinates(
        table,
        (cols - width) / 2,
        (rows - height) / 2,
        None,
        Some(height),
    )
}
