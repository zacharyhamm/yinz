//! A pane that changes its id in place, by a tab switch or a replacement, while it is the open
//! member of a stack list. The other members are hidden behind it and must stay reachable.

use super::*;
use yinz_types::internal_ids::PluginId;
use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsId, PaneTabsLayout};

const CLIENT: ClientId = ClientId::new(1);
const SHELL: PaneId = PaneId::Terminal(TerminalId::new(1));
const FIRST: PaneId = PaneId::Plugin(PluginId::new(100));
const SECOND: PaneId = PaneId::Plugin(PluginId::new(101));

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn stacking_tab() -> Tab {
    create_new_tab_with_stacked_pane_list(
        Size {
            cols: 120,
            rows: 40,
        },
        ModeInfo::default(),
        true,
        None,
    )
}

/// Stack a new pane on the shell and focus it, in two steps as a session does.
fn stack_on_shell(tab: &mut Tab, id: PaneId) {
    tab.new_pane(
        id,
        None,
        None,
        false,
        false,
        NewPanePlacement::Stacked {
            pane_id_to_stack_under: Some(SHELL),
            borderless: None,
        },
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.focus_pane_with_id(id, false, false, CLIENT).unwrap();
}

/// A new tiled pane with two tabs. The first is loaded and shown, the second is still loading.
fn pane_with_a_loading_tab(tab: &mut Tab) -> PaneTabsId {
    tab.new_pane(
        FIRST,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(CLIENT),
        None,
    )
    .unwrap();
    let layout = PaneTabsLayout {
        active: 0,
        tabs: ["First", "Second"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: BTreeMap::new(),
            })
            .to_vec(),
    };
    let tabs = tab.mount_pane_tabs(FIRST, layout, 0, CLIENT).unwrap().id;
    tab.select_pane_tab(tabs, 1, CLIENT).unwrap();
    tabs
}

fn finish_loading(tab: &mut Tab, tabs: PaneTabsId) {
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:fixture-plugin-for-tests",
        &None,
        None,
        None,
    )
    .unwrap();
    tab.pane_tab_loaded(tabs, 1, 1, Ok((PluginId::new(101), run)))
        .unwrap();
}

/// A new tiled pane with two loaded tabs, the first of them shown.
fn tabbed_pane(tab: &mut Tab) -> PaneTabsId {
    let tabs = pane_with_a_loading_tab(tab);
    finish_loading(tab, tabs);
    tab.select_pane_tab(tabs, 0, CLIENT).unwrap();
    tabs
}

/// A stack list of the shell and of a pane with two loaded tabs, whose first tab is open and has
/// the focus.
fn tabbed_pane_stacked_with_shell() -> (Tab, PaneTabsId) {
    let mut tab = stacking_tab();
    let tabs = tabbed_pane(&mut tab);
    let shell = tab.extract_pane(SHELL, true).unwrap();
    tab.stack_panes(FIRST, vec![shell]);
    tab.sync_stacked_pane_list_mode();
    tab.focus_pane_with_id(FIRST, false, false, CLIENT).unwrap();
    assert_eq!(tab.stack_lists.len(), 1);
    assert_open_member(&tab, FIRST);
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(FIRST));
    (tab, tabs)
}

/// The list has `open` in its slot, and every other member parked behind it.
fn assert_open_member(tab: &Tab, open: PaneId) {
    let list = tab.stack_lists.values().next().expect("the stack is gone");
    assert_eq!(list.visible, open);
    assert!(list.members.contains(&open));
    for member in &list.members {
        assert_eq!(
            tab.has_non_suppressed_pane_with_pid(member),
            *member == open,
            "{member:?} of {list:?}"
        );
        assert_eq!(
            tab.suppressed_panes.contains_key(member),
            *member != open,
            "{member:?} of {list:?}"
        );
    }
    tab.assert_invariants();
}

fn all_panes(tab: &Tab) -> Vec<PaneId> {
    let mut ids = tab.get_all_pane_ids();
    ids.sort_unstable();
    ids
}

#[test]
fn a_stack_shows_the_tab_that_its_open_pane_switches_to() {
    let (mut tab, tabs) = tabbed_pane_stacked_with_shell();
    for (index, open) in [(1, SECOND), (0, FIRST)] {
        tab.select_pane_tab(tabs, index, CLIENT).unwrap();
        assert_open_member(&tab, open);
        assert_eq!(all_panes(&tab), [SHELL, FIRST, SECOND]);
    }
}

#[test]
fn focusing_a_stacked_pane_by_id_after_a_tab_switch_keeps_it_in_the_session() {
    let (mut tab, tabs) = tabbed_pane_stacked_with_shell();
    tab.select_pane_tab(tabs, 1, CLIENT).unwrap();
    tab.focus_pane_with_id(SHELL, false, false, CLIENT).unwrap();
    assert!(
        tab.has_pane_with_pid(&SHELL),
        "focusing the shell dropped it from the tab, with its process still running"
    );
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(SHELL));
    assert_open_member(&tab, SHELL);
    assert_eq!(all_panes(&tab), [SHELL, FIRST, SECOND]);
    // The tabbed pane is hidden with its second tab in front, and comes back with it.
    tab.focus_pane_with_id(SECOND, false, false, CLIENT)
        .unwrap();
    assert_open_member(&tab, SECOND);
}

#[test]
fn moving_the_focus_reaches_every_stacked_pane_after_a_tab_switch() {
    let (mut tab, tabs) = tabbed_pane_stacked_with_shell();
    tab.select_pane_tab(tabs, 1, CLIENT).unwrap();
    for expected in [SHELL, SECOND] {
        tab.move_focus_down(CLIENT).unwrap();
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(expected));
        assert_open_member(&tab, expected);
    }
}

#[test]
fn closing_a_stacked_tabbed_pane_after_a_tab_switch_shows_the_pane_behind_it() {
    let (mut tab, tabs) = tabbed_pane_stacked_with_shell();
    tab.select_pane_tab(tabs, 1, CLIENT).unwrap();
    let closed = tab.close_pane_explicitly(SECOND, None);
    assert_eq!(closed.len(), 2, "both tabs close with their pane");
    assert_eq!(
        all_panes(&tab),
        [SHELL],
        "closing the tabbed pane dropped the shell, with its process still running"
    );
    assert!(tab.tiled_panes.panes_contain(&SHELL));
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(SHELL));
    tab.assert_invariants();
}

/// The plugin command `replace_pane_with_existing_pane` with the replaced pane kept.
#[test]
fn replacing_the_open_pane_of_a_stack_with_a_parked_pane_keeps_the_stack_together() {
    let mut tab = stacking_tab();
    let [open, parked] = [2, 3].map(|id| PaneId::Terminal(TerminalId::new(id)));
    stack_on_shell(&mut tab, open);
    assert_open_member(&tab, open);
    let replacement = tab.build_pane(parked, None, None, None).unwrap();
    tab.suppress_pane_and_replace_with_other_pane(open, replacement, None);
    assert_open_member(&tab, parked);
    tab.focus_pane_with_id(SHELL, false, false, CLIENT).unwrap();
    assert!(
        tab.has_pane_with_pid(&SHELL),
        "focusing the shell dropped it from the tab, with its process still running"
    );
    assert_eq!(all_panes(&tab), [SHELL, open, parked]);
    assert_open_member(&tab, SHELL);
}

#[test]
fn a_floating_stack_follows_the_tab_switches_of_its_open_pane() {
    let mut tab = stack_list_headers::stack_tab(
        Size {
            cols: 120,
            rows: 40,
        },
        true,
        PaneFrameStyle::default(),
    );
    let tabs = tabbed_pane(&mut tab);
    let open = tab.stack_lists.values().next().unwrap().visible;
    let others: Vec<_> = [1, 2, 3]
        .map(terminal)
        .into_iter()
        .filter(|id| *id != open)
        .collect();
    let moved = tab.extract_pane(FIRST, true).unwrap();
    tab.close_pane_and_replace_with_other_pane(open, moved, None);
    for (index, open) in [(1, SECOND), (0, FIRST), (1, SECOND)] {
        tab.select_pane_tab(tabs, index, CLIENT).unwrap();
        assert_open_member(&tab, open);
        assert!(tab.floating_panes.panes_contain(&open));
    }
    for id in others.into_iter().chain([SECOND]) {
        tab.focus_pane_with_id(id, true, false, CLIENT).unwrap();
        assert_open_member(&tab, id);
        assert!(tab.floating_panes.panes_contain(&id));
    }
}

#[test]
fn a_hidden_stack_member_can_switch_its_tab() {
    let (mut tab, tabs) = tabbed_pane_stacked_with_shell();
    tab.focus_pane_with_id(SHELL, false, false, CLIENT).unwrap();
    assert_open_member(&tab, SHELL);
    tab.select_pane_tab(tabs, 1, CLIENT).unwrap();
    let list = tab.stack_lists.values().next().unwrap();
    assert!(
        list.members.contains(&SECOND) && !list.members.contains(&FIRST),
        "{list:?}"
    );
    for id in [SHELL, SECOND] {
        tab.focus_pane_with_id(id, false, false, CLIENT).unwrap();
        assert_open_member(&tab, id);
        assert_eq!(all_panes(&tab), [SHELL, FIRST, SECOND]);
    }
}

#[test]
fn pane_tabs_covered_while_a_tab_loads_come_back_when_the_cover_exits() {
    let mut tab = stacking_tab();
    let tabs = pane_with_a_loading_tab(&mut tab);
    let shown = tab.pane_tabs_info(tabs).unwrap().pane_id;
    let cover = terminal(5);
    tab.suppress_pane_and_replace_with_pid(
        shown,
        cover,
        yinz_bus::pty::ReplacedPane::Lend,
        None,
        None,
        None,
    )
    .unwrap();
    let link = tab.suppressed_panes[&shown].restored_by;
    finish_loading(&mut tab, tabs);
    assert_eq!(tab.pane_tabs_info(tabs).unwrap().pane_id, SECOND);
    assert_eq!(tab.suppressed_panes[&SECOND].restored_by, link);
    tab.assert_invariants();
    tab.close_pane(cover, false, Some(0));
    assert!(
        tab.tiled_panes.panes_contain(&SECOND),
        "the pane tabs stay hidden"
    );
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(SECOND));
    tab.assert_invariants();
}

#[test]
fn a_pane_behind_pane_tabs_that_switch_and_are_then_replaced_comes_back() {
    use yinz_bus::pty::ReplacedPane::{Close, Suppress};
    let mut tab = stacking_tab();
    let tabs = tabbed_pane(&mut tab);
    let [editor, last] = [2, 3].map(terminal);
    tab.suppress_pane_and_replace_with_pid(SHELL, editor, Suppress, None, None, None)
        .unwrap();
    let moved = tab.extract_pane(FIRST, true).unwrap();
    tab.close_pane_and_replace_with_other_pane(editor, moved, None);
    tab.select_pane_tab(tabs, 1, CLIENT).unwrap();
    assert_eq!(tab.stands_in_for_a_pane(SECOND), Some(SHELL));
    tab.suppress_pane_and_replace_with_pid(SECOND, last, Close, None, None, None)
        .unwrap();
    assert_eq!(all_panes(&tab), [SHELL, last], "both tabs close");
    tab.close_pane(last, false, Some(0));
    assert!(tab.tiled_panes.panes_contain(&SHELL));
    tab.assert_invariants();
}

/// Nothing should leave a list like this, but if something does, no pane may be lost over it.
#[test]
fn a_stack_whose_open_member_has_no_slot_loses_no_pane() {
    let [second, open] = [2, 3].map(terminal);
    for close in [None, Some(SHELL), Some(second)] {
        let mut tab = stacking_tab();
        for id in [second, open] {
            stack_on_shell(&mut tab, id);
        }
        assert_open_member(&tab, open);
        tab.stack_lists.values_mut().next().unwrap().visible = second;
        let mut expected = vec![SHELL, second, open];
        if let Some(id) = close {
            tab.close_pane(id, false, Some(0));
            expected.retain(|other| *other != id);
        } else {
            tab.focus_pane_with_id(SHELL, false, false, CLIENT).unwrap();
            assert!(tab.has_non_suppressed_pane_with_pid(&SHELL));
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(SHELL));
        }
        assert_eq!(all_panes(&tab), expected, "close={close:?}");
        assert!(tab.stack_lists.is_empty(), "close={close:?}");
        assert!(tab.has_non_suppressed_pane_with_pid(&open));
        tab.assert_invariants();
    }
}

#[test]
fn a_tabbed_pane_moved_into_the_open_slot_of_a_stack_keeps_its_tabs() {
    for suppress in [false, true] {
        let mut tab = stacking_tab();
        let tabs = tabbed_pane(&mut tab);
        let [other, open] = [2, 3].map(terminal);
        for id in [other, open] {
            stack_on_shell(&mut tab, id);
        }
        assert_open_member(&tab, open);
        let moved = tab.extract_pane(FIRST, true).unwrap();
        assert!(tab.pane_tabs_info(tabs).is_none());
        if suppress {
            tab.suppress_pane_and_replace_with_other_pane(open, moved, None);
        } else {
            tab.close_pane_and_replace_with_other_pane(open, moved, None);
        }
        assert!(
            tab.pane_tabs_info(tabs).is_some() && tab.has_pane_with_pid(&SECOND),
            "suppress={suppress}: the tab lost the hidden pane tab"
        );
        for (index, open) in [(1, SECOND), (0, FIRST)] {
            tab.select_pane_tab(tabs, index, CLIENT).unwrap();
            assert_open_member(&tab, open);
        }
        tab.focus_pane_with_id(SHELL, false, false, CLIENT).unwrap();
        assert_open_member(&tab, SHELL);
        let mut closed = tab.close_pane_explicitly(FIRST, None);
        closed.sort_unstable();
        assert_eq!(closed, [FIRST, SECOND]);
        assert_eq!(tab.has_pane_with_pid(&open), suppress);
        assert!(tab.has_pane_with_pid(&other));
        tab.assert_invariants();
    }
}

#[test]
fn a_tabbed_pane_moved_into_a_multipane_keeps_its_tabs() {
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};
    for suppress in [false, true] {
        let mut tab = stacking_tab();
        let tabs = tabbed_pane(&mut tab);
        let [replaced, sibling] = [2, 3].map(terminal);
        for id in [replaced, sibling] {
            tab.new_pane(
                id,
                None,
                None,
                false,
                true,
                NewPanePlacement::Floating(None),
                Some(CLIENT),
                None,
            )
            .unwrap();
        }
        tab.create_multipane(
            [replaced, sibling],
            MultipaneSplit {
                direction: MultipaneDirection::LeftRight,
                ratio: 5000,
            },
            0,
            OverlayPlacement::dismissible(None),
        )
        .unwrap();
        let moved = tab.extract_pane(FIRST, true).unwrap();
        if suppress {
            tab.suppress_pane_and_replace_with_other_pane(replaced, moved, None);
        } else {
            tab.close_pane_and_replace_with_other_pane(replaced, moved, None);
        }
        assert!(tab.pane_tabs_info(tabs).is_some() && tab.has_pane_with_pid(&SECOND));
        assert_eq!(tab.has_pane_with_pid(&replaced), suppress);
        for (index, shown) in [(1, SECOND), (0, FIRST), (1, SECOND)] {
            tab.select_pane_tab(tabs, index, CLIENT).unwrap();
            assert_eq!(
                tab.multipane_info(sibling).unwrap().children,
                [shown, sibling]
            );
            tab.assert_invariants();
        }
        let mut closed = tab.close_pane_explicitly(SECOND, None);
        closed.sort_unstable();
        assert_eq!(closed, [sibling, FIRST, SECOND]);
        tab.assert_invariants();
    }
}
