use super::*;

#[test]
fn overflow_preserves_targets_and_unicode_cell_geometry_at_every_width() {
    let labels = [" Agents │", " 任務 │", " e\u{301} │", " 👩‍💻 │"].map(str::to_owned);
    for width in 0..50 {
        for keep in 0..labels.len() {
            let cells = overflow(&labels, width, 0, Some(keep), keep);
            let mut x = 0;
            for cell in &cells {
                assert_eq!(cell.x, x);
                assert_eq!(
                    cell.width,
                    cell.text
                        .chars()
                        .map(|ch| ch.width().unwrap_or(0))
                        .sum::<usize>()
                );
                assert!(cell.width > 0);
                x += cell.width;
                assert!(x <= width);
            }
            assert_eq!(
                cells
                    .iter()
                    .any(|cell| cell.target == TabTarget::Tab(keep) && cell.focused),
                width > 0
            );
        }
    }
    let cells = overflow(&labels, 18, 0, None, 2);
    assert_eq!(cells.first().unwrap().target, TabTarget::Reveal(1));
    assert!(cells.iter().any(|cell| cell.target == TabTarget::Tab(2)));
}

fn cut(text: &str, columns: usize) -> String {
    if cell_width(text) <= columns {
        return text.to_owned();
    }
    let mut used = 1;
    let kept = text.chars().take_while(|ch| {
        used += ch.width().unwrap_or(0);
        used <= columns
    });
    kept.chain(['…']).collect()
}

#[test]
fn names_that_do_not_fit_are_counted() {
    let long = "n".repeat(41);
    let wide = "日本語".repeat(7);
    let cases: [(&[&str], usize, &str, &str); 12] = [
        (&["agent"], 40, "agent", "agent"),
        (&["p:a", "b", "c"], 11, "p:a + b + c", "p:a + b + c"),
        // One more name can fit in the columns of the count.
        (&["p:abc", "d"], 9, "p:abc + d", "p:abc + d"),
        (&["p:abc", "de"], 9, "p:abc +1", "p:abc +1"),
        (&["p:a", "b", "c"], 10, "p:a + b +1", "p:a + b +1"),
        (&["p:a", "b", "c"], 9, "p:a +2", "p:a +2"),
        // Two characters of a name say more than a count.
        (&["p:a", "branch"], 9, "p:a +1", "p:a + br…"),
        (&["p:a", "branch"], 8, "p:a +1", "p:a +1"),
        (&["p:a", "branch", "c"], 12, "p:a +2", "p:a + br… +1"),
        (&["p:abc", "b", "c"], 7, "p:a… +2", "p:a… +2"),
        (&["name"], 0, "…", "…"),
        (&[], 10, "", ""),
    ];
    for (names, columns, counted, filled) in cases {
        let title = TabTitle {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            ..TabTitle::default()
        };
        for (cut_last, expected) in [(false, counted), (true, filled)] {
            let text = title.names_within(columns, cut_last, cut);
            assert_eq!(text, expected, "{names:?} in {columns}");
        }
    }
    for (names, expected) in [
        (vec![long.clone()], format!("{}…", "n".repeat(39))),
        (vec![long; 12], format!("{}… +11", "n".repeat(35))),
        (
            vec![wide, "z".into()],
            format!("{}… +1", "日本語".repeat(6)),
        ),
    ] {
        let title = TabTitle {
            names,
            ..TabTitle::default()
        };
        assert_eq!(title.names_within(40, false, cut), expected);
    }
}

#[test]
fn labels_of_several_projects_split_into_their_names() {
    for names in [
        &["agent"][..],
        &["p:a", "b", "other:c++"],
        &["research + tools:main", "a + + b", "last"],
    ] {
        let names: Vec<_> = names.iter().map(|name| name.to_string()).collect();
        let label = TabTitle::label(&names);
        assert_eq!(TabTitle::split_names(&label), names);
    }
    let title = TabTitle {
        before: "[5] ".into(),
        names: vec!["p:a".into(), "b".into()],
        after: " #1".into(),
        after_short: " #2".into(),
    };
    assert_eq!(title.whole(), "[5] p:a + b #1");
}
