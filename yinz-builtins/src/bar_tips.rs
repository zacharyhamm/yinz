//! Status-bar tip selection, persistence and presentation.

use serde_json::{json, Map, Number, Value};
use yinz_errors::prelude::*;
use yinz_plugin_sdk::{
    types::{
        data::{BareKey, InputMode, KeyWithModifier, ModeInfo, PaletteColor, StyleDeclaration},
        geometry::{Direction, Resize as ResizeKind},
        input::actions::Action,
        text::sanitize,
    },
    Host, PluginCommand, TypedReply,
};

use crate::{
    bar_hints::{action_keys, mode_bindings, new_pane, switch_mode},
    common_ui::{color_sgr_params, group_keys, ColorTarget},
};

const QUICKNAV: &str = "quicknav";
const TIP_NAMES: [&str; 10] = [
    QUICKNAV,
    "floating_panes_mouse",
    "send_mouse_clicks_to_terminal",
    "move_focus_hjkl_tab_switch",
    "yinz_setup_check",
    "use_mouse",
    "sync_tab",
    "edit_scrollbuffer",
    "compact_layout",
    "move_tabs",
];
const CACHE_PATH: &str = "/tmp/status-bar-tips.cache";
const MAX_COUNT: f64 = 9_007_199_254_740_991.0;
// Match the Steel bridge limits used by the status bar's load hook.
const INPUT_VISITS: usize = 4 * 1024 * 1024;
const INPUT_DEPTH: usize = 64;
const JSON_OUTPUT_VISITS: usize = 100_000;
// FsWrite costs 12 fixed visits, and a scoped client adds eight.
const SCOPED_WRITE_VISITS: usize = 12 + 8;

fn visit_input(value: &Value, depth: usize, remaining: &mut usize) -> Option<()> {
    if depth > INPUT_DEPTH {
        return None;
    }
    *remaining = remaining.checked_sub(1)?;
    match value {
        Value::Object(fields) => {
            *remaining = remaining.checked_sub(fields.len())?;
            for field in fields.values() {
                visit_input(field, depth + 1, remaining)?;
            }
        },
        Value::Array(items) => {
            for item in items {
                visit_input(item, depth + 1, remaining)?;
            }
        },
        Value::String(_) => *remaining = remaining.checked_sub(1)?,
        _ => (),
    }
    Some(())
}

fn count(value: &Value) -> Option<u64> {
    let n = value.as_f64()?;
    ((0.0..=MAX_COUNT).contains(&n) && n.fract() == 0.0).then_some(n as u64)
}

/// Consult the host's tip cache and increment the selected count once.
/// The chooser receives the number of available names in lexical order.
pub fn cached_tip(host: &mut Host<'_>, choose: impl FnOnce(usize) -> usize) -> String {
    update_cache(host, choose).unwrap_or_else(|_| QUICKNAV.to_owned())
}

fn update_cache(host: &mut Host<'_>, choose: impl FnOnce(usize) -> usize) -> Result<String> {
    let present = host
        .call(
            PluginCommand::FsMetadata {
                path: CACHE_PATH.into(),
                follow_symlinks: false,
            },
            |reply| match reply {
                TypedReply::FsMetadata(metadata) => Some(metadata.is_some()),
                _ => None,
            },
        )
        .context("read tip cache metadata")?;
    let source = if present {
        host.fs_read(CACHE_PATH, None, None)
            .context("read tip cache")?
    } else {
        Vec::new()
    };
    let version = host
        .call(PluginCommand::GetYinzVersion, |reply| match reply {
            TypedReply::String(version) => Some(version),
            _ => None,
        })
        .context("read Yinz version for tip cache")?;

    let mut counts = Map::new();
    if !source.is_empty() {
        let mut cache: Value = serde_json::from_str(&String::from_utf8_lossy(&source))
            .context("parse tip cache JSON")?;
        let mut remaining = INPUT_VISITS;
        visit_input(&cache, 0, &mut remaining).context("tip cache exceeds JSON input limits")?;
        let cache_version = cache
            .get("yinz_version")
            .and_then(Value::as_str)
            .context("missing tip cache version")?;
        let current = cache_version == version;
        let cached_counts = cache
            .get_mut("cached_data")
            .and_then(Value::as_object_mut)
            .context("missing tip cache counts")?;
        if cached_counts.values().any(|value| count(value).is_none()) {
            bail!("invalid tip cache count");
        }
        if current {
            counts = std::mem::take(cached_counts);
        }
    }
    if counts.is_empty() {
        counts.extend(TIP_NAMES.map(|name| (name.to_owned(), Value::from(1))));
    }

    let chosen = if counts.get(QUICKNAV).and_then(count).unwrap_or(0) <= 20 {
        QUICKNAV.to_owned()
    } else {
        let mut names: Vec<_> = counts.keys().collect();
        names.sort_unstable();
        (*names
            .get(choose(names.len()))
            .context("tip chooser index out of bounds")?)
        .clone()
    };
    let previous = counts.get(&chosen);
    let increment = previous
        .and_then(count)
        .unwrap_or(0)
        .checked_add(1)
        .context("tip cache count overflow")?;
    let increment = if previous.is_some_and(Value::is_f64) {
        Number::from_f64(increment as f64).context("encode integral floating tip count")?
    } else {
        Number::from(increment)
    };
    counts.insert(chosen.clone(), Value::Number(increment));

    if counts.len() > (JSON_OUTPUT_VISITS - 6) / 2 {
        bail!("tip cache exceeds JSON output visit limit");
    }
    let contents = serde_json::to_vec(&json!({"yinz_version": version, "cached_data": counts}))
        .context("encode tip cache")?;
    let write_visits = SCOPED_WRITE_VISITS + 3 * usize::from(host.actor().generation.is_some());
    if contents.len() > INPUT_VISITS - write_visits {
        bail!("tip cache exceeds FsWrite byte-list limit");
    }
    host.command(PluginCommand::FsWrite {
        path: CACHE_PATH.into(),
        contents,
        append: false,
        create_dirs: false,
    })
    .context("write tip cache")?;
    Ok(chosen)
}

fn paint(text: &str, foreground: Option<PaletteColor>, bold: bool) -> String {
    paint_ansi(text, foreground, None, if bold { "1" } else { "" })
}

pub(super) fn paint_ansi(
    text: &str,
    foreground: Option<PaletteColor>,
    background: Option<PaletteColor>,
    attributes: &str,
) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut codes = Vec::new();
    if !attributes.is_empty() {
        codes.push(attributes.to_owned());
    }
    for (color, target) in [
        (foreground, ColorTarget::Foreground),
        (background, ColorTarget::Background),
    ] {
        if let Some(color) = color {
            codes.extend(color_sgr_params(color, target).iter().map(u8::to_string));
        }
    }
    if codes.is_empty() {
        return text.to_owned();
    }
    format!("\x1b[{}m{text}\x1b[0m", codes.join(";"))
}

pub(super) fn classic_keys(
    keys: &[KeyWithModifier],
    colors: &StyleDeclaration,
    background: Option<PaletteColor>,
) -> String {
    if keys.is_empty() {
        return String::new();
    }
    let group = group_keys(keys);
    let modifiers = group
        .common_modifiers
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("-");
    let paint = |text, foreground, bold| {
        paint_ansi(text, foreground, background, if bold { "1" } else { "" })
    };
    let prefix = paint(&modifiers, Some(colors.emphasis_0), true);
    let bracket = paint(
        if modifiers.is_empty() { "<" } else { " + <" },
        Some(colors.base),
        false,
    );
    let separator = paint(group.separator, Some(colors.base), false);
    let labels = group
        .labels
        .iter()
        .map(|label| paint(label, Some(colors.emphasis_2), true))
        .collect::<Vec<_>>()
        .join(&separator);
    let end = paint(">", Some(colors.base), false);
    format!("{prefix}{bracket}{labels}{end}")
}

/// Render the first whole tip form that fits in sanitized UTF-8 bytes.
pub fn render_tip(mi: &ModeInfo, name: &str, maximum: usize) -> (String, usize) {
    tip_forms(mi, name)
        .into_iter()
        .find_map(|text| {
            let len = sanitize(&text).len();
            (len <= maximum).then_some((text, len))
        })
        .unwrap_or_default()
}

fn tip_forms(mi: &ModeInfo, name: &str) -> [String; 3] {
    use Action::*;
    use Direction::{Down, Left, Right, Up};

    let colors = &mi.style.colors.text_unselected;
    let emph = |text| paint(text, Some(colors.emphasis_0), true);
    let emph_alt = |text| paint(text, Some(colors.emphasis_2), true);
    let unbound = || paint("UNBOUND", None, true);
    let keys = |bindings: Vec<_>| {
        if bindings.is_empty() {
            unbound()
        } else {
            classic_keys(&bindings, colors, None)
        }
    };
    let keymap = mode_bindings(mi, mi.mode);
    let sequence = |mode, action| {
        let bindings = action_keys(
            &mode_bindings(mi, mode),
            &[action, switch_mode(InputMode::Normal)],
        );
        if bindings.is_empty() {
            unbound()
        } else {
            let enter = classic_keys(&action_keys(&keymap, &[switch_mode(mode)]), colors, None);
            let command = classic_keys(&bindings, colors, None);
            format!("{enter}, {command}")
        }
    };
    let navigation = |bindings: Vec<KeyWithModifier>| {
        if bindings.is_empty() {
            return unbound();
        }
        let (arrows, others): (Vec<_>, Vec<_>) = bindings
            .into_iter()
            .partition(|key| key.to_string().contains(['←', '↓', '↑', '→']));
        [arrows, others]
            .iter()
            .filter(|group| !group.is_empty())
            .map(|group| classic_keys(group, colors, None))
            .collect::<Vec<_>>()
            .join(" or ")
    };

    match name {
        "floating_panes_mouse" => {
            let key = sequence(InputMode::Pane, ToggleFloatingPanes);
            [
                format!(
                    " Tip: Toggle floating panes with {key} and move them with keyboard or mouse"
                ),
                format!(" Tip: Toggle floating panes with {key}"),
                format!("{key} => floating panes"),
            ]
        },
        "send_mouse_clicks_to_terminal" => {
            let key = format!(" Tip: {} + <{}>", emph("Shift"), emph_alt("mouse-click"));
            [
                format!("{key} bypasses Yinz and sends the mouse click directly to the terminal."),
                format!("{key} sends the click directly to the terminal."),
                format!("{key} => sends click to terminal."),
            ]
        },
        "move_focus_hjkl_tab_switch" => {
            let pane = mode_bindings(mi, InputMode::Pane);
            let key = navigation(
                [Left, Right]
                    .into_iter()
                    .flat_map(|direction| action_keys(&pane, &[MoveFocusOrTab { direction }]))
                    .collect(),
            );
            [
                format!(" Tip: When changing focus with {key} moving off screen left/right focuses the next tab."),
                format!(" Tip: Changing focus with {key} off screen focuses the next tab."),
                format!("{key} off screen edge focuses next tab."),
            ]
        },
        "yinz_setup_check" => {
            let command = emph("yinz setup --check");
            [
                format!(" Tip: Having issues with Yinz? Try running {command}"),
                format!(" Tip: Run {command} to find issues"),
                format!(" Run {command} to find issues"),
            ]
        },
        "use_mouse" => {
            let mouse = emph_alt("Use the mouse");
            [
                format!(" Tip: {mouse} to switch pane focus, scroll through the pane scrollbuffer, switch or scroll through the tabs."),
                format!(" Tip: {mouse} to switch pane/tabs or scroll through the pane scrollbuffer."),
                format!("{} to switch pane/tabs or scroll.", emph_alt(" Use the mouse")),
            ]
        },
        "sync_tab" => {
            let key = sequence(InputMode::Tab, ToggleActiveSyncTab);
            [
                format!(" Tip: Sync a tab and write keyboard input to all its panes with {key}"),
                format!(" Tip: Sync input to panes in a tab with {key}"),
                format!(" Sync input in a tab with {key}"),
            ]
        },
        "edit_scrollbuffer" => {
            let key = sequence(InputMode::Scroll, EditScrollback { ansi: false });
            let editor = emph("$EDITOR");
            [
                format!(
                    " Tip: Search through the scrollbuffer using your default {editor} with {key}"
                ),
                format!(" Tip: Search the scrollbuffer using your {editor} with {key}"),
                format!(" Search using {editor} with {key}"),
            ]
        },
        "compact_layout" => {
            let key = sequence(InputMode::Pane, TogglePaneFrames);
            let command = emph("yinz -l compact");
            [
                format!(" Tip: UI taking up too much space? Start Yinz with {command} or remove pane frames with {key}"),
                format!(" Tip: To save screen space, start Yinz with {command} or remove frames with {key}"),
                format!(" Save screen space, start with: {command} or remove frames with {key}"),
            ]
        },
        "move_tabs" => {
            let key = format!(
                "{} (left) and {} (right)",
                emph_alt("Alt + i"),
                emph_alt("Alt + o")
            );
            [
                format!(
                    " Tip: Wrong order of tabs? You can move them to left and right with: {key}"
                ),
                format!(" Tip: You can move tabs to left and right with: {key}"),
                format!(" Move tabs with: {key}"),
            ]
        },
        _ => {
            let pane = keys(action_keys(&keymap, &[new_pane(None)]));
            let mut resize: Vec<_> = [ResizeKind::Increase, ResizeKind::Decrease]
                .into_iter()
                .flat_map(|resize| {
                    action_keys(
                        &keymap,
                        &[Action::Resize {
                            resize,
                            direction: None,
                        }],
                    )
                })
                .collect();
            if resize.contains(&KeyWithModifier::new(BareKey::Char('+')).with_alt_modifier()) {
                let equal = KeyWithModifier::new(BareKey::Char('=')).with_alt_modifier();
                resize.retain(|key| key != &equal);
            }
            let size = keys(resize);
            let focus = navigation(
                [
                    MoveFocus { direction: Left },
                    MoveFocusOrTab { direction: Left },
                    MoveFocus { direction: Down },
                    MoveFocus { direction: Up },
                    MoveFocus { direction: Right },
                    MoveFocusOrTab { direction: Right },
                ]
                .into_iter()
                .flat_map(|action| action_keys(&keymap, &[action]))
                .collect(),
            );
            [
                format!(" Tip: {pane} => open new pane. {focus} => navigate between panes. {size} => increase/decrease pane size."),
                format!(" Tip: {pane} => new pane. {focus} => navigate. {size} => resize pane."),
                format!(" QuickNav: {pane} / {focus} / {size}"),
            ]
        },
    }
}

#[cfg(test)]
#[path = "unit/bar_tips.rs"]
mod tests;
