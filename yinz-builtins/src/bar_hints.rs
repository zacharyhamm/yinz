//! Status-bar shortcuts and their width fallback, shared by future bar renderers.

use serde_json::{json, Value};
use yinz_plugin_sdk::types::{
    data::{BareKey, InputMode, KeyWithModifier, ModeInfo},
    geometry::{Direction, Resize as ResizeKind},
    input::{
        actions::{Action, SearchDirection, SearchOption},
        layout::{RunPlugin, RunPluginLocation, RunPluginOrAlias},
    },
};

use crate::common_ui::effective_default_mode;

type Binding = (KeyWithModifier, Vec<Action>);

/// Long label, short label and ordered keys. An empty key list hides the hint.
pub type Hint = (&'static str, &'static str, Vec<KeyWithModifier>);

pub(super) fn mode_bindings(mi: &ModeInfo, mode: InputMode) -> Vec<&Binding> {
    mi.keybinds
        .iter()
        .find(|(candidate, _)| *candidate == mode)
        .into_iter()
        .flat_map(|(_, bindings)| bindings)
        .filter(|(_, actions)| {
            mi.tab_groups != Some(false)
                || !actions.iter().any(|action| {
                    matches!(
                        action,
                        Action::NewTabGroup
                            | Action::NewNamedTabGroup { .. }
                            | Action::SwitchTabGroup { .. }
                            | Action::GoToTabGroupName { .. }
                            | Action::GoToPreviousTabGroup
                            | Action::GoToNextTabGroup
                            | Action::RenameTabGroup { .. }
                            | Action::RenameCurrentTabGroup { .. }
                            | Action::CloseTabGroup { .. }
                            | Action::CloseCurrentTabGroup
                            | Action::MovePaneToPreviousTabGroup
                            | Action::MovePaneToNextTabGroup
                    )
                })
        })
        .collect()
}

pub(super) fn action_keys(bindings: &[&Binding], actions: &[Action]) -> Vec<KeyWithModifier> {
    matching_keys(bindings, |actual| {
        actual.len() == actions.len() && actual.iter().zip(actions).all(|(a, b)| a.shallow_eq(b))
    })
}

fn matching_keys(
    bindings: &[&Binding],
    matches: impl Fn(&[Action]) -> bool,
) -> Vec<KeyWithModifier> {
    bindings
        .iter()
        .filter(|(_, actions)| matches(actions))
        .map(|(key, _)| key.clone())
        .collect()
}

fn starting_keys(bindings: &[&Binding], action: &Action) -> Vec<KeyWithModifier> {
    matching_keys(bindings, |actions| {
        actions
            .first()
            .is_some_and(|first| first.shallow_eq(action))
    })
}

pub(super) fn own_key(keys: Vec<KeyWithModifier>) -> Vec<KeyWithModifier> {
    keys.into_iter()
        .min_by(|a, b| {
            a.key_modifiers
                .len()
                .cmp(&b.key_modifiers.len())
                .then_with(|| a.cmp(b))
        })
        .into_iter()
        .collect()
}

fn prefer(keys: &[KeyWithModifier], bare: BareKey) -> Option<KeyWithModifier> {
    let key = KeyWithModifier::new(bare);
    keys.contains(&key).then_some(key)
}

fn plugin_keys(bindings: &[&Binding], name: &str) -> Vec<KeyWithModifier> {
    own_key(matching_keys(bindings, |actions| {
        actions.iter().any(|action| match action {
            Action::LaunchPlugin { plugin, .. } | Action::LaunchOrFocusPlugin { plugin, .. } => {
                !matches!(
                    plugin,
                    RunPluginOrAlias::RunPlugin(RunPlugin {
                        location: RunPluginLocation::Git(_),
                        ..
                    })
                ) && plugin.location_string() == name
            },
            _ => false,
        })
    }))
}

fn canonicalize_keys(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            let uppercase = fields
                .get("bare_key")
                .and_then(|key| key.get("Char"))
                .and_then(Value::as_str)
                .filter(|s| s.len() == 1 && s.as_bytes()[0].is_ascii_uppercase());
            if let Some(character) = uppercase
                && let Some(modifiers) = fields.get("key_modifiers").and_then(Value::as_array)
            {
                let modifiers: Vec<_> = ["Ctrl", "Alt", "Shift", "Super"]
                    .into_iter()
                    .filter(|modifier| {
                        *modifier == "Shift" || modifiers.iter().any(|m| m == *modifier)
                    })
                    .collect();
                fields.insert(
                    "bare_key".into(),
                    json!({"Char": character.to_ascii_lowercase()}),
                );
                fields.insert("key_modifiers".into(), json!(modifiers));
            }
            for field in fields.values_mut() {
                canonicalize_keys(field);
            }
        },
        Value::Array(values) => values.iter_mut().for_each(canonicalize_keys),
        _ => (),
    }
}

pub(super) fn switch_mode(input_mode: InputMode) -> Action {
    Action::SwitchToMode { input_mode }
}

pub(super) fn new_pane(direction: Option<Direction>) -> Action {
    Action::NewPane {
        direction,
        pane_name: None,
        start_suppressed: false,
    }
}

/// Resolve the status hints in presentation order for the current mode.
pub fn hints_for_mode(mi: &ModeInfo, show_group_navigation: bool) -> Vec<Hint> {
    use Action::*;
    use Direction::{Down, Left, Right, Up};

    if matches!(
        mi.mode,
        InputMode::Normal | InputMode::Locked | InputMode::Prompt
    ) {
        return Vec::new();
    }

    let original = mode_bindings(mi, mi.mode);
    let base = switch_mode(effective_default_mode(mi));
    let exits = action_keys(&original, std::slice::from_ref(&base));
    let back = |bare| {
        prefer(&exits, bare)
            .or_else(|| exits.first().cloned())
            .into_iter()
            .collect::<Vec<_>>()
    };
    let to_base = back(BareKey::Enter);
    let select = ("Select pane", "Select", to_base.clone());
    let preferring = |action, bare| {
        let keys = starting_keys(&original, &action);
        prefer(&keys, bare).map_or_else(|| own_key(keys), |key| vec![key])
    };

    let mut bindings = original.clone();
    bindings.sort_by(|a, b| a.0.cmp(&b.0));
    let mut known = Vec::new();
    bindings.retain(|(_, actions)| {
        // The wire includes fields ignored by Action equality, such as a plugin's cwd.
        let Ok(mut identity) = serde_json::to_value(actions) else {
            return true;
        };
        canonicalize_keys(&mut identity);
        if known.contains(&identity) {
            return false;
        }
        known.push(identity);
        true
    });

    let doing = |action| own_key(starting_keys(&bindings, &action));
    let each = |actions: Vec<Action>| actions.into_iter().flat_map(doing).collect();
    let exact = |actions: &[Action]| action_keys(&bindings, actions);
    let group = |actions: Vec<Action>| {
        actions
            .into_iter()
            .flat_map(|action| exact(&[action]))
            .collect()
    };
    let plugin = |name| plugin_keys(&bindings, name);
    let directions = [Left, Down, Up, Right];
    let focus = || each(directions.map(|direction| MoveFocus { direction }).into());
    let search = || {
        exact(&[
            switch_mode(InputMode::EnterSearch),
            SearchInput { input: vec![0] },
        ])
    };
    let new_tab = || {
        doing(NewTab {
            layout_source: None,
            unresolved_layout_dir: None,
            tiled_layout: None,
            floating_layouts: vec![],
            swap_tiled_layouts: None,
            swap_floating_layouts: None,
            tab_name: None,
            should_change_focus_to_new_tab: false,
            cwd: None,
            initial_panes: None,
            first_pane_unblock_condition: None,
        })
    };

    match mi.mode {
        InputMode::Pane => vec![
            ("New", "New", doing(new_pane(None))),
            ("Change Focus", "Move", focus()),
            ("Close", "Close", doing(CloseFocus)),
            (
                "Rename",
                "Rename",
                doing(switch_mode(InputMode::RenamePane)),
            ),
            (
                "Toggle Fullscreen",
                "Fullscreen",
                doing(ToggleFocusFullscreen),
            ),
            ("Toggle Floating", "Floating", doing(ToggleFloatingPanes)),
            ("Toggle Embed", "Embed", doing(TogglePaneEmbedOrFloating)),
            ("Split Right", "Right", doing(new_pane(Some(Right)))),
            ("Split Down", "Down", doing(new_pane(Some(Down)))),
            (
                "Stack",
                "Stack",
                doing(NewStackedPane {
                    command: None,
                    pane_name: None,
                    near_current_pane: false,
                    no_focus: false,
                    tab_id: None,
                }),
            ),
            ("Select text", "Text", doing(switch_mode(InputMode::Select))),
            select,
        ],
        InputMode::Tab => vec![
            ("New", "New", new_tab()),
            ("New group", "Group", doing(NewTabGroup)),
            (
                "Switch group",
                "Groups",
                if show_group_navigation {
                    each(vec![GoToPreviousTabGroup, GoToNextTabGroup])
                } else {
                    vec![]
                },
            ),
            (
                "Change focus",
                "Move",
                [
                    preferring(GoToPreviousTab, BareKey::Left),
                    preferring(GoToNextTab, BareKey::Right),
                ]
                .concat(),
            ),
            ("Close", "Close", doing(CloseTab)),
            ("Rename", "Rename", doing(switch_mode(InputMode::RenameTab))),
            ("Sync", "Sync", doing(ToggleActiveSyncTab)),
            ("Break pane to new tab", "Break out", doing(BreakPane)),
            (
                "Move pane to group",
                "Group",
                each(vec![MovePaneToPreviousTabGroup, MovePaneToNextTabGroup]),
            ),
            (
                "Break pane left/right",
                "Break",
                each(vec![BreakPaneLeft, BreakPaneRight]),
            ),
            ("Toggle", "Toggle", doing(ToggleTab)),
            select,
        ],
        InputMode::Resize => {
            let directional = |resize| {
                group(
                    directions
                        .map(|direction| Resize {
                            resize,
                            direction: Some(direction),
                        })
                        .into(),
                )
            };
            vec![
                (
                    "Increase/Decrease size",
                    "Increase/Decrease",
                    group(vec![
                        Resize {
                            resize: ResizeKind::Increase,
                            direction: None,
                        },
                        Resize {
                            resize: ResizeKind::Decrease,
                            direction: None,
                        },
                    ]),
                ),
                ("Increase to", "Increase", directional(ResizeKind::Increase)),
                (
                    "Decrease from",
                    "Decrease",
                    directional(ResizeKind::Decrease),
                ),
                select,
            ]
        },
        InputMode::Move => vec![
            (
                "Switch Location",
                "Move",
                group(
                    directions
                        .map(|direction| MovePane {
                            direction: Some(direction),
                        })
                        .into(),
                ),
            ),
            ("When done", "Back", to_base),
        ],
        InputMode::Scroll => vec![
            ("Enter search term", "Search", search()),
            (
                "Scroll",
                "Scroll",
                group(vec![
                    ScrollDown,
                    ScrollUp,
                    PageScrollDown,
                    PageScrollUp,
                    HalfPageScrollDown,
                    HalfPageScrollUp,
                ]),
            ),
            (
                "Edit scrollback in default editor",
                "Edit",
                doing(EditScrollback { ansi: false }),
            ),
            select,
            (
                "Scroll commands",
                "Commands",
                group(vec![ScrollToPreviousPrompt, ScrollToNextPrompt]),
            ),
        ],
        InputMode::Select => {
            let copy = own_key(starting_keys(&original, &Copy));
            vec![
                (
                    "Move selection",
                    "Move",
                    group(
                        directions
                            .map(|direction| MoveTextSelection { direction })
                            .into(),
                    ),
                ),
                ("Swap ends", "Swap", doing(SwapTextSelectionEnds)),
                (
                    "Copy and exit",
                    "Copy",
                    if copy.is_empty() { to_base } else { copy },
                ),
            ]
        },
        InputMode::EnterSearch => vec![
            (
                "When done",
                "Done",
                exact(&[switch_mode(InputMode::Search)]),
            ),
            (
                "Cancel",
                "Cancel",
                exact(&[
                    SearchInput { input: vec![27] },
                    switch_mode(InputMode::Scroll),
                ]),
            ),
        ],
        InputMode::Search => vec![
            ("Enter Search term", "Search", search()),
            ("Scroll", "Scroll", group(vec![ScrollDown, ScrollUp])),
            (
                "Scroll page",
                "Scroll",
                group(vec![PageScrollDown, PageScrollUp]),
            ),
            (
                "Scroll half page",
                "Scroll",
                group(vec![HalfPageScrollDown, HalfPageScrollUp]),
            ),
            (
                "Search down",
                "Down",
                exact(&[Search {
                    direction: SearchDirection::Down,
                }]),
            ),
            (
                "Search up",
                "Up",
                exact(&[Search {
                    direction: SearchDirection::Up,
                }]),
            ),
            (
                "Case sensitive",
                "Case",
                exact(&[SearchToggleOption {
                    option: SearchOption::CaseSensitivity,
                }]),
            ),
            (
                "Wrap",
                "Wrap",
                exact(&[SearchToggleOption {
                    option: SearchOption::Wrap,
                }]),
            ),
            (
                "Whole words",
                "Whole",
                exact(&[SearchToggleOption {
                    option: SearchOption::WholeWord,
                }]),
            ),
        ],
        InputMode::Session => vec![
            ("Detach", "Detach", exact(&[Detach])),
            (
                "Command palette",
                "Commands",
                exact(&[base, ToggleCommandPalette]),
            ),
            (
                "Switch session",
                "Switch",
                own_key(matching_keys(&bindings, |actions| {
                    actions.contains(&OpenSessions)
                })),
            ),
            ("Session Manager", "Manager", plugin("session-manager")),
            ("Configure", "Config", plugin("configuration")),
            ("Layout Manager", "Layouts", plugin("yinz:layout-manager")),
            ("Plugin Manager", "Plugins", plugin("plugin-manager")),
            (
                "Notifications",
                "Notif",
                exact(&[switch_mode(InputMode::Notifications)]),
            ),
            select,
        ],
        InputMode::Notifications => vec![
            (
                "Select",
                "Select",
                group(vec![
                    MoveNotificationSelection { direction: Down },
                    MoveNotificationSelection { direction: Up },
                ]),
            ),
            ("Open", "Open", doing(ActivateNotification)),
            ("Full text", "Full", doing(ToggleNotificationDetail)),
            ("Exit", "Exit", back(BareKey::Esc)),
        ],
        InputMode::Agent => vec![
            ("New agent", "New", plugin("new-agent")),
            ("Duplicate agent", "Duplicate", plugin("duplicate-agent")),
            ("Fork agent", "Fork", plugin("fork-agent")),
            (
                "Agents",
                "Agents",
                own_key(matching_keys(&bindings, |actions| {
                    actions.contains(&OpenAgents)
                })),
            ),
            select,
        ],
        InputMode::Tmux => vec![
            ("Move focus", "Move", focus()),
            ("Split down", "Down", doing(new_pane(Some(Down)))),
            ("Split right", "Right", doing(new_pane(Some(Right)))),
            ("Fullscreen", "Fullscreen", doing(ToggleFocusFullscreen)),
            ("New tab", "New", new_tab()),
            (
                "Rename tab",
                "Rename",
                doing(switch_mode(InputMode::RenameTab)),
            ),
            ("Previous Tab", "Previous", doing(GoToPreviousTab)),
            ("Next Tab", "Next", doing(GoToNextTab)),
            select,
        ],
        InputMode::RenamePane | InputMode::RenameTab => vec![
            ("When done", "Done", to_base),
            ("Select pane", "Select", focus()),
        ],
        InputMode::Normal | InputMode::Locked | InputMode::Prompt => vec![],
    }
}

/// Fit complete long or short hints, then a prefix with a five-unit overflow marker.
/// The renderer supplies both the fragment and its width in the caller's units.
pub fn render_hints(
    mi: &ModeInfo,
    maximum: usize,
    show_group_navigation: bool,
    render: impl Fn(bool, &str, &[KeyWithModifier]) -> (String, usize),
) -> (String, usize) {
    let (text, len, _) = render_hints_with_columns(
        mi,
        maximum,
        maximum,
        show_group_navigation,
        |first, label, keys| {
            let (text, len) = render(first, label, keys);
            (text, len, len)
        },
    );
    (text, len)
}

pub(super) fn render_hints_with_columns(
    mi: &ModeInfo,
    maximum: usize,
    columns: usize,
    show_group_navigation: bool,
    render: impl Fn(bool, &str, &[KeyWithModifier]) -> (String, usize, usize),
) -> (String, usize, usize) {
    let hints = hints_for_mode(mi, show_group_navigation);
    let fit = |short, reserve| {
        let mut text = String::new();
        let mut len = 0;
        let mut cols = 0;
        for (long_label, short_label, keys) in &hints {
            if keys.is_empty() {
                continue;
            }
            let label = if short { *short_label } else { *long_label };
            let (fragment, legacy_width, display_width) = render(len == 0, label, keys);
            if legacy_width
                .checked_add(reserve)
                .is_none_or(|needed| needed > maximum - len)
                || display_width
                    .checked_add(reserve)
                    .is_none_or(|needed| needed > columns - cols)
            {
                return (text, len, cols, false);
            }
            text.push_str(&fragment);
            len += legacy_width;
            cols += display_width;
        }
        (text, len, cols, true)
    };

    for short in [false, true] {
        let (text, len, cols, complete) = fit(short, 0);
        if complete {
            return (text, len, cols);
        }
    }
    let (mut text, mut len, mut cols, _) = fit(true, 5);
    if maximum - len >= 5 && columns - cols >= 5 {
        text.push_str(" ... ");
        len += 5;
        cols += 5;
    }
    (text, len, cols)
}

#[cfg(test)]
#[path = "unit/bar_hints.rs"]
mod tests;
