use super::*;

const BARS: [HintBar; 2] = [HintBar::Plain, HintBar::BesideCutout];

#[test]
fn disabled_resize_hint_variants_omit_mouse_scroll_at_every_tier() {
    for is_floating in [false, true] {
        for hint in resize_hint_variants(is_floating, false, HintBar::Plain).into_values() {
            assert!(!hint.text.contains("MouseScroll"));
            assert!(hint.text.contains("drag borders"));
        }
    }
}

#[test]
fn enabled_resize_hint_variants_include_mouse_scroll_at_every_tier() {
    for is_floating in [false, true] {
        for hint in resize_hint_variants(is_floating, true, HintBar::Plain).into_values() {
            assert!(hint.text.contains("MouseScroll"));
            assert!(hint.text.contains("drag borders"));
        }
    }
}

/// A drag that starts inside a pane selects text or goes to its program.
#[test]
fn every_resize_hint_says_to_drag_the_edge_of_a_pane() {
    for is_floating in [false, true] {
        for scroll in [false, true] {
            for bar in BARS {
                for hint in resize_hint_variants(is_floating, scroll, bar).into_values() {
                    let text = &hint.text;
                    assert!(text.contains("drag"), "{text}");
                    assert!(text.contains("border") || text.contains("edge"), "{text}");
                    // Without it, a drag of a floating pane's border moves the pane.
                    assert_eq!(
                        text.contains("Ctrl"),
                        is_floating || scroll && !is_compact(&hint)
                    );
                }
            }
        }
    }
}

fn is_compact(hint: &StyledText) -> bool {
    hint.text.width() <= COMPACT_HINT_COLUMNS
}

/// Every hint there is, for a bar.
fn hints(bar: HintBar) -> Vec<BTreeMap<usize, StyledText>> {
    let mut hints = vec![hover_hint_variants(bar), suspended_hint_variants(bar)];
    for flag in [false, true] {
        for scroll in [false, true] {
            hints.push(resize_hint_variants(flag, scroll, bar));
        }
        for status in [
            None,
            Some(HintExitStatus::Exited),
            Some(HintExitStatus::Code(0)),
            Some(HintExitStatus::Code(137)),
        ] {
            hints.push(held_hint_variants(flag, status, bar));
        }
    }
    hints
}

#[test]
fn every_hint_has_a_version_for_the_columns_beside_a_notch() {
    for variants in hints(HintBar::BesideCutout) {
        let (columns, shortest) = variants.first_key_value().unwrap();
        assert!(*columns <= COMPACT_HINT_COLUMNS, "{}", shortest.text);
        assert_eq!(*columns, shortest.text.width());
    }
}

/// A plain bar takes the columns of a hint from its tabs, so what fits there must not change.
#[test]
fn hint_text_for_a_plain_bar_is_as_long_as_without_a_notch() {
    let shortest = |variants: BTreeMap<usize, StyledText>| variants.into_values().next().unwrap();
    for (hint, expected) in [
        (
            suspended_hint_variants(HintBar::Plain),
            " [ SUSPENDED ] <ENTER> resume",
        ),
        (
            held_hint_variants(false, Some(HintExitStatus::Code(1)), HintBar::Plain),
            " [ EXIT CODE: 1 ] <ENTER> re-run",
        ),
        // This one has always been short.
        (
            held_hint_variants(true, None, HintBar::Plain),
            "<ENTER> run",
        ),
        (hover_hint_variants(HintBar::Plain), "Alt <Click> group"),
        (
            resize_hint_variants(false, false, HintBar::Plain),
            " <drag borders> ",
        ),
        (
            resize_hint_variants(true, false, HintBar::Plain),
            " <Ctrl drag borders> ",
        ),
    ] {
        assert_eq!(shortest(hint).text, expected);
    }
    for (plain, beside_cutout) in hints(HintBar::Plain)
        .into_iter()
        .zip(hints(HintBar::BesideCutout))
    {
        let more: Vec<_> = beside_cutout
            .iter()
            .filter(|(columns, _)| !plain.contains_key(columns))
            .collect();
        assert!(more.iter().all(|(_, hint)| is_compact(hint)), "{more:?}");
        assert!(plain
            .iter()
            .all(|(columns, hint)| beside_cutout.get(columns) == Some(hint)));
    }
}
