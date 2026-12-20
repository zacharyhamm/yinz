use yinz_types::data::{InputMode, ModeInfo};
pub(super) const NOW: u64 = 1_757_078_399_750; // Just before a UTC minute, with a deterministic offset.

pub(super) fn shipped(mode: InputMode) -> ModeInfo {
    let mut info = ModeInfo {
        mode,
        ..Default::default()
    };
    info.keybinds = super::reference_trace::legacy_keybinds();
    // Default keybindings originate in maps, whose iteration order changes
    // between test processes. Supply the same ordered input to every guest.
    info.keybinds
        .sort_by_key(|(mode, _)| serde_json::to_string(mode).unwrap());
    for (_, bindings) in &mut info.keybinds {
        // Replay the defaults captured before the latest-notification shortcut existed.
        bindings.retain(|(_, actions)| {
            !actions.contains(&yinz_types::input::actions::Action::ActivateLastNotification)
        });
        bindings.sort_by_key(|(key, _)| serde_json::to_string(key).unwrap());
    }
    info
}

pub(super) fn rgb_theme(info: &mut ModeInfo) {
    // Give every role a distinct RGB value so mismatched emphasis cannot hide.
    use yinz_types::{colors::PaletteColor, style::StyleDeclaration};
    for (index, declaration) in [
        &mut info.style.colors.text_unselected,
        &mut info.style.colors.ribbon_unselected,
        &mut info.style.colors.ribbon_selected,
        &mut info.style.colors.text_selected,
    ]
    .into_iter()
    .enumerate()
    {
        let n = (index * 40) as u8;
        *declaration = StyleDeclaration {
            base: PaletteColor::Rgb((n + 1, 2, 3)),
            background: PaletteColor::Rgb((n + 4, 5, 6)),
            emphasis_0: PaletteColor::Rgb((n + 7, 8, 9)),
            emphasis_1: PaletteColor::Rgb((n + 10, 11, 12)),
            emphasis_2: PaletteColor::Rgb((n + 13, 14, 15)),
            emphasis_3: PaletteColor::Rgb((n + 16, 17, 18)),
        };
    }
}
