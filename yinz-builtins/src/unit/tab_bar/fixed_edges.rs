//! Beside a cutout, the edges of the tabs and groups depend on the window and the names alone.

use super::*;

/// The columns that the tiles, arrows and button of one row take on each side of a gap.
fn edges(bar: &Bar, row: usize, gap: &Range<usize>) -> [Option<Range<usize>>; 2] {
    let tiles = |on_left: bool| {
        let mut columns: Vec<_> = bar
            .regions()
            .iter()
            .filter(|region| region.row == row)
            .filter(|region| {
                matches!(
                    region.target,
                    Target::Tab(_) | Target::Group(_) | Target::NewTab | Target::NewGroup
                )
            })
            .map(|region| region.columns.clone())
            .filter(|columns| (columns.end <= gap.start) == on_left)
            .collect();
        columns.sort_by_key(|columns| columns.start);
        for pair in columns.windows(2) {
            assert_eq!(pair[0].end, pair[1].start, "a blank between tiles");
        }
        Some(columns.first()?.start..columns.last()?.end)
    };
    [tiles(true), tiles(false)]
}

/// Tabs with names of many lengths, and two more groups if there are any.
fn many_tabs(count: usize, active: usize, variant: usize, groups: bool) -> Vec<TabInfo> {
    let names = [
        "zsh",
        "a much longer title than most",
        "界界 build",
        "x",
        "api-server",
    ];
    let layouts = [
        None,
        Some("base"),
        Some("vertical"),
        Some("a-very-long-layout-name"),
    ];
    let mut tabs: Vec<_> = (0..count)
        .map(|index| {
            let mut tab = tab(
                index,
                names[(index + variant) % names.len()],
                index == active,
            );
            tab.active_swap_layout_name =
                layouts[(index + variant) % layouts.len()].map(Into::into);
            tab.has_bell_notification = (index + variant).is_multiple_of(7);
            tab.is_fullscreen_active = index == active && variant == 1;
            tab.focus_history_rank = (index != active && variant == 2).then_some(index);
            grouped(tab, 0, "work")
        })
        .collect();
    if groups {
        for id in 1..=(count as u32 / 2).max(1) {
            let name = names[(id as usize + variant) % names.len()];
            tabs.push(grouped(tab(tabs.len(), "elsewhere", false), id, name));
        }
    }
    tabs
}

/// Checks bars of this many columns beside a gap, which is empty for tall tabs without a notch.
fn check_edges(columns: usize, gap: Range<usize>) {
    let heights = [(1, false), (2, false), (3, false), (1, true), (2, true)];
    check_edges_of("yinz", &heights, columns, gap, |_| {});
}

/// The same for a session with this name, in bars of these heights, over SSH or not. `names` checks the
/// text of each bar's rows beside the gap.
fn check_edges_of(
    session: &str,
    heights: &[(usize, bool)],
    columns: usize,
    gap: Range<usize>,
    names: impl Fn(&[String]),
) {
    let mut keybinds = swap_keybinds();
    // Another mode has wider keys, and Locked has none.
    let mut tmux = keybinds[0].1.clone();
    let space = "Space".parse::<KeyWithModifier>().unwrap();
    tmux.push((space, vec![Action::NextSwapLayout]));
    keybinds.push((InputMode::Tmux, tmux));
    for &(height, over_ssh) in heights {
        // Tabs start at the same columns with groups above them, if the cutout crosses both.
        let mut expected = None;
        for groups in [false, true] {
            let mut expected_groups = None;
            let mut bar = Bar::on("fedora");
            for count in [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 14, 40] {
                for variant in 0..4 {
                    let mut info = tall_cutout(gap.start, gap.end, height);
                    info.session_name = Some(SessionName::from(session));
                    info.keybinds = keybinds.clone();
                    info.base_mode = Some(InputMode::Normal);
                    info.over_ssh = Some(over_ssh);
                    info.mode =
                        [InputMode::Normal, InputMode::Locked, InputMode::Tmux][variant % 3];
                    bar.mode(&info);
                    let scroll = [None, Some((2, 20)), Some((12345, 678901))][variant % 3];
                    bar.event(Event::ActivePaneScroll(scroll));
                    for active in [0, count / 2, count - 1] {
                        bar.tabs(&many_tabs(count, active, variant, groups));
                        for hint in [0, 8, 40] {
                            if hint > 0 {
                                bar.hint(hint, &"h".repeat(hint));
                            }
                            let lines = height.max(1 + usize::from(groups));
                            let rows = bar.cells(lines, columns);
                            let text: Vec<_> = rows.iter().map(|row| text(row)).collect();
                            let case = format!(
                                "{columns} columns, {gap:?}, {height} rows, SSH {over_ssh}, \
                                     groups {groups}, {active} of {count}, variant {variant}, \
                                     hint {hint}: {text:#?}"
                            );
                            names(&text[..height]);
                            for row in &rows[..height] {
                                assert!(row.len() < columns, "{case}");
                                let hidden = row[gap.clone()].iter();
                                assert!(hidden.into_iter().all(|cell| cell.0 == ' '), "{case}");
                            }
                            let one_side = gap.is_empty();
                            if groups {
                                let now = edges(&bar, 0, &gap);
                                assert!(one_side || now[0].is_some(), "{case}");
                                let expected = expected_groups.get_or_insert(now.clone());
                                assert_eq!(now, *expected, "{case}");
                            }
                            let row = usize::from(groups);
                            if row < height {
                                let now = edges(&bar, row, &gap);
                                assert!(one_side || now[0].is_some(), "{case}");
                                let expected = expected.get_or_insert(now.clone());
                                assert_eq!(now, *expected, "{case}");
                                if let Some(left) = &now[0] {
                                    assert_eq!(left.end, gap.start, "{case}");
                                    assert_eq!(now[1].as_ref().unwrap().start, gap.end);
                                }
                            }
                            if hint > 0 {
                                bar.timer();
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn cutout_edges_never_depend_on_the_tabs_beside_a_small_notch() {
    check_edges(100, 41..58);
}

#[test]
fn cutout_edges_never_depend_on_the_tabs_beside_a_wide_notch() {
    check_edges(120, 40..60);
}

#[test]
fn cutout_edges_never_depend_on_the_tabs_beside_an_uncentered_notch() {
    check_edges(140, 54..76);
}

#[test]
fn cutout_edges_never_depend_on_the_tabs_beside_a_notch_in_a_wide_window() {
    check_edges(240, 108..131);
}

#[test]
fn tall_tab_edges_never_depend_on_the_tabs() {
    check_edges(110, 0..0);
}

/// The mark has room only in the columns of the session name here, and shortens it.
#[test]
fn cutout_edges_never_depend_on_the_tabs_beside_a_shortened_session_name() {
    let heights = [(2, true), (3, true)];
    check_edges_of("gardens", &heights, 100, 30..47, |rows| {
        let shortened = rows.iter().any(|row| row.contains("SSH (ga…)"));
        assert!(shortened, "{rows:#?}");
    });
}
