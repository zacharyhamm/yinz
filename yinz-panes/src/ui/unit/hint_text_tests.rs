use super::*;

#[test]
fn disabled_resize_hint_variants_omit_mouse_scroll_at_every_tier() {
    for is_floating in [false, true] {
        for (columns, hint) in resize_hint_variants(is_floating, false) {
            assert!(!hint.text.contains("MouseScroll"));
            let compact = columns <= COMPACT_HINT_COLUMNS;
            assert!(compact || hint.text.contains("drag borders"));
        }
    }
}

#[test]
fn enabled_resize_hint_variants_include_mouse_scroll_at_every_tier() {
    for is_floating in [false, true] {
        for (columns, hint) in resize_hint_variants(is_floating, true) {
            if columns <= COMPACT_HINT_COLUMNS {
                continue;
            }
            assert!(hint.text.contains("MouseScroll"));
            assert!(hint.text.contains("drag borders"));
        }
    }
}

#[test]
fn every_hint_has_a_version_for_the_columns_beside_a_notch() {
    let mut hints = vec![hover_hint_variants(), suspended_hint_variants()];
    for flag in [false, true] {
        for scroll in [false, true] {
            hints.push(resize_hint_variants(flag, scroll));
        }
        for status in [
            None,
            Some(HintExitStatus::Exited),
            Some(HintExitStatus::Code(0)),
            Some(HintExitStatus::Code(137)),
        ] {
            hints.push(held_hint_variants(flag, status));
        }
    }
    for variants in hints {
        let (columns, shortest) = variants.first_key_value().unwrap();
        assert!(*columns <= COMPACT_HINT_COLUMNS, "{}", shortest.text);
        assert_eq!(*columns, shortest.text.width());
    }
}
