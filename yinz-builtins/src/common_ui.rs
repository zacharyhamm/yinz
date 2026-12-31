//! Shared presentation helpers for Rust builtin panes.
//!
//! Before the first mode update, use [ModeInfo::default]. Select the binding
//! mode explicitly and pass it to [ModeInfo::get_keybinds_for_mode], which keeps
//! binding order and returns an empty list for a missing or empty keymap.

use yinz_plugin_sdk::{
    types::{
        data::{InputMode, KeyModifier, KeyWithModifier, ModeInfo, PaletteColor},
        style::Styling,
    },
    ui::{text, Text},
};

/// The configured base mode, with Normal as the fallback.
pub fn effective_default_mode(mode_info: &ModeInfo) -> InputMode {
    mode_info.base_mode.unwrap_or(InputMode::Normal)
}

/// Bars subscribe to InitialKeybinds. Compare ordinary mode updates without copying the keymap.
pub(crate) fn update_mode(current: &mut ModeInfo, next: ModeInfo) -> bool {
    let keys = next
        .keybinds
        .is_empty()
        .then(|| std::mem::take(&mut current.keybinds));
    let changed = *current != next;
    *current = next;
    if let Some(keys) = keys {
        current.keybinds = keys;
    }
    changed
}

/// Whether a mode update brings other theme colors. The host resolves component colors as it
/// draws a frame, so a plugin that shows components redraws when they change.
pub(crate) fn theme_changed(current: &mut Option<Styling>, next: &ModeInfo) -> bool {
    let colors = next.style.colors;
    current.replace(colors) != Some(colors)
}

/// The parts of an ordinary bar key group, ready for the caller to style.
pub struct KeyGroup {
    /// Modifiers explicitly present on every key, in Ctrl, Alt, Shift, Super order.
    pub common_modifiers: Vec<KeyModifier>,
    /// Key labels in input order, with the common modifiers removed.
    pub labels: Vec<String>,
    /// Separator between labels under the ordinary bar convention.
    pub separator: &'static str,
}

/// Prepare the parts of a group. For a standalone key label, use [KeyWithModifier]'s
/// display formatting directly.
pub fn group_keys(keys: &[KeyWithModifier]) -> KeyGroup {
    let common_modifiers = keys.split_first().map_or_else(Vec::new, |(first, rest)| {
        first
            .key_modifiers
            .iter()
            .copied()
            .filter(|modifier| rest.iter().all(|key| key.key_modifiers.contains(modifier)))
            .collect()
    });
    let labels: Vec<_> = keys
        .iter()
        .map(|key| key.strip_common_modifiers(&common_modifiers).to_string())
        .collect();
    let separator = match labels.concat().as_str() {
        "hjkl" | "HJKL" | "←↓↑→" | "←→" | "↓↑" | "[]" => "",
        _ => "|",
    };
    KeyGroup {
        common_modifiers,
        labels,
        separator,
    }
}

/// Select which terminal color to set.
pub enum ColorTarget {
    Foreground,
    Background,
}

/// Encode a current palette color as SGR parameters for the selected target.
pub fn color_sgr_params(color: PaletteColor, target: ColorTarget) -> Vec<u8> {
    let target = match target {
        ColorTarget::Foreground => 38,
        ColorTarget::Background => 48,
    };
    match color {
        PaletteColor::Rgb((r, g, b)) => vec![target, 2, r, g, b],
        PaletteColor::EightBit(index) => vec![target, 5, index],
    }
}

/// Fill the rest of the line with a background color.
pub(crate) fn fill_line(background: PaletteColor) -> String {
    let sgr: Vec<_> = color_sgr_params(background, ColorTarget::Background)
        .iter()
        .map(u8::to_string)
        .collect();
    format!("\x1b[{}m\x1b[0K", sgr.join(";"))
}

/// Fit a display-ready single line using the SDK's ellipsis truncation.
/// Returns an unstyled widget and its measured columns. Zero columns yield
/// empty widget content.
pub fn fit_text(line: &str, columns: usize) -> (Text, usize) {
    let mut fitted = text::truncate(line, columns);
    let width = text::width(&fitted);
    if width == 0 {
        fitted.clear();
    }
    (Text::new(fitted), width)
}

#[cfg(test)]
#[path = "unit/common_ui.rs"]
mod tests;
