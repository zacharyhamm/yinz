use super::*;
use yinz_plugin_sdk::types::{data::Style, input::actions::Action};

#[test]
fn default_mode_and_binding_lookup_are_independent_of_current_mode() {
    use InputMode::{Locked, Normal, Pane};

    let startup = ModeInfo::default();
    assert_eq!(startup.mode, Normal);
    assert_eq!(effective_default_mode(&startup), Normal);
    assert!(startup.get_keybinds_for_mode(Normal).is_empty());

    let normal_bindings = vec![
        ("Alt n".parse().unwrap(), vec![Action::NoOp]),
        ("Alt a".parse().unwrap(), vec![Action::NoOp]),
    ];
    for (current, base, expected, bindings) in [
        (Locked, Some(Normal), Normal, normal_bindings.as_slice()),
        (Normal, Some(Locked), Locked, &[]),
        (Locked, None, Normal, normal_bindings.as_slice()),
    ] {
        let mode_info = ModeInfo {
            mode: current,
            base_mode: base,
            keybinds: vec![(Locked, vec![]), (Normal, normal_bindings.clone())],
            ..ModeInfo::default()
        };
        assert_eq!(effective_default_mode(&mode_info), expected);
        assert_eq!(mode_info.get_keybinds_for_mode(expected), bindings);
        assert!(mode_info.get_keybinds_for_mode(Pane).is_empty());
    }
}

#[test]
fn key_labels_use_the_stored_modifiers_and_readable_bare_keys() {
    for (key, label) in [
        ("Super Shift Alt Ctrl F12", "Ctrl Alt Shift Super F12"),
        ("PageDown", "PgDn"),
        ("PageUp", "PgUp"),
        ("Left", "←"),
        ("Down", "↓"),
        ("Up", "↑"),
        ("Right", "→"),
        ("Space", "SPACE"),
        ("Shift a", "Shift a"),
        ("A", "A"),
    ] {
        let key: KeyWithModifier = key.parse().unwrap();
        assert_eq!(key.to_string(), label);
    }
}

#[test]
fn groups_preserve_key_order_and_use_the_ordinary_bar_separator() {
    use KeyModifier::{Alt, Ctrl, Shift, Super};

    for (keys, common, labels, separator) in [
        (&[][..], &[][..], &[][..], "|"),
        (
            &["Super Shift Alt Ctrl F12"][..],
            &[Ctrl, Alt, Shift, Super][..],
            &["F12"][..],
            "|",
        ),
        (
            &["Alt h", "Alt j", "Alt k", "Alt l"],
            &[Alt],
            &["h", "j", "k", "l"],
            "",
        ),
        (&["H", "J", "K", "L"], &[], &["H", "J", "K", "L"], ""),
        (
            &["Left", "Down", "Up", "Right"],
            &[],
            &["←", "↓", "↑", "→"],
            "",
        ),
        (&["Left", "Right"], &[], &["←", "→"], ""),
        (&["Down", "Up"], &[], &["↓", "↑"], ""),
        (&["Right", "Left"], &[], &["→", "←"], "|"),
        (&["[", "]"], &[], &["[", "]"], ""),
        (&["+", "-"], &[], &["+", "-"], "|"),
        (
            &["Ctrl Alt a", "Ctrl Super Space"],
            &[Ctrl],
            &["Alt a", "Super SPACE"],
            "|",
        ),
        (&["Shift a", "A"], &[], &["Shift a", "A"], "|"),
    ] {
        let keys: Vec<_> = keys.iter().map(|key| key.parse().unwrap()).collect();
        let group = group_keys(&keys);
        assert_eq!(group.common_modifiers, common, "{keys:?}");
        assert_eq!(group.labels, labels, "{keys:?}");
        assert_eq!(group.separator, separator, "{keys:?}");
    }
}

#[test]
fn color_parameters_use_the_current_theme() {
    let mut mode_info = ModeInfo::default();
    for (color, foreground, background) in [
        (
            PaletteColor::EightBit(201),
            &[38, 5, 201][..],
            &[48, 5, 201][..],
        ),
        (
            PaletteColor::Rgb((4, 80, 160)),
            &[38, 2, 4, 80, 160],
            &[48, 2, 4, 80, 160],
        ),
    ] {
        let mut style = Style::default();
        style.colors.text_unselected.base = color;
        mode_info.style = style;
        let current = mode_info.style.colors.text_unselected.base;
        assert_eq!(
            color_sgr_params(current, ColorTarget::Foreground),
            foreground
        );
        assert_eq!(
            color_sgr_params(current, ColorTarget::Background),
            background
        );
    }
}

#[test]
fn fitted_text_reports_whole_grapheme_columns() {
    assert_eq!(text::width("\u{ad}"), 0);
    for (line, budget, content, width) in [
        ("", 3, "", 0),
        ("abc", 3, "abc", 3),
        ("abc", 0, "", 0),
        ("a", 1, "a", 1),
        ("日", 1, "…", 1),
        ("日", 2, "日", 2),
        ("e\u{301}ab", 2, "e\u{301}…", 2),
        ("👩‍💻ab", 3, "👩‍💻…", 3),
        ("👩‍💻", 1, "…", 1),
        ("\u{ad}", 1, "", 0),
    ] {
        let (widget, used) = fit_text(line, budget);
        assert_eq!(widget.content(), content, "{line:?} at {budget}");
        assert_eq!(used, width, "{line:?} at {budget}");
    }
}
