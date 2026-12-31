//! Panes that close because another pane takes their place, or because a new layout has no room
//! for them. `yinz subscribe`, plugins and hidden panes depend on hearing about it.

use super::*;
use yinz_bus::plugins::PluginInstruction;
use yinz_bus::pty::{PtyInstruction, ReplacedPane};
use yinz_bus::screen::ScreenInstruction;
use yinz_types::data::Event;
use yinz_types::diagnostics::ErrorContext;
use yinz_types::input::layout::Run;

const CLIENT: ClientId = TEST_TAB_CLIENT;

fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn plugin(id: u32) -> PaneId {
    PaneId::Plugin(crate::PluginId::new(id))
}

/// Who a tab tells about its panes.
struct Listeners {
    plugins: Receiver<(PluginInstruction, ErrorContext)>,
    screen: Receiver<(ScreenInstruction, ErrorContext)>,
    pty: Receiver<(PtyInstruction, ErrorContext)>,
}

impl Listeners {
    fn new() -> (ThreadSenders, Self) {
        let (to_plugin, plugins) = unbounded();
        let (to_screen, screen) = unbounded();
        let (to_pty, pty) = unbounded();
        let mut senders = ThreadSenders {
            context: Some(crate::test_context()),
            ..Default::default()
        }
        .or_sink();
        senders.replace_to_plugin(SenderWithContext::new(to_plugin));
        senders.to_screen = Some(SenderWithContext::new(to_screen));
        senders.to_pty = Some(SenderWithContext::new(to_pty));
        let listeners = Listeners {
            plugins,
            screen,
            pty,
        };
        (senders, listeners)
    }

    /// The panes that plugins were told have closed.
    fn plugin_events(&self) -> Vec<PaneId> {
        self.plugins
            .try_iter()
            .flat_map(|(instruction, _)| match instruction {
                PluginInstruction::Update(events) => events,
                _ => vec![],
            })
            .filter_map(|(_, _, event)| match event {
                Event::PaneClosed(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    /// The panes that `yinz subscribe` was told have closed.
    fn subscriber_events(&self) -> Vec<PaneId> {
        self.screen
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ScreenInstruction::NotifyPaneClosedToSubscribers { pane_id } => Some(pane_id),
                _ => None,
            })
            .collect()
    }

    /// The panes whose process the pty thread was asked to end.
    fn ended(&self) -> Vec<PaneId> {
        self.pty
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PtyInstruction::ClosePane(id, _) => Some(id),
                _ => None,
            })
            .collect()
    }
}

const SIZE: Size = Size {
    cols: 120,
    rows: 40,
};

fn replace(tab: &mut Tab, old: PaneId, new: PaneId, replaced: ReplacedPane) {
    tab.suppress_pane_and_replace_with_pid(old, new, replaced, None, None, None)
        .unwrap();
}

#[test]
fn a_pane_closed_by_its_replacement_is_announced_once() {
    for replacement in [terminal(2), plugin(2)] {
        for floating in [false, true] {
            let (senders, listeners) = Listeners::new();
            let mut tab = create_new_tab_with_senders(SIZE, true, senders);
            let replaced = if floating {
                let id = terminal(7);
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
                id
            } else {
                terminal(1)
            };
            let context = format!("{replaced} replaced with {replacement}");
            replace(&mut tab, replaced, replacement, ReplacedPane::Close);
            assert!(!tab.has_pane_with_pid(&replaced));
            assert_eq!(listeners.ended(), [replaced], "{context}: its process ends");
            assert_eq!(
                listeners.subscriber_events(),
                [replaced],
                "{context}: `yinz subscribe` waits for this"
            );
            assert_eq!(
                listeners.plugin_events(),
                [replaced],
                "{context}: PaneClosed for plugins"
            );
        }
    }
}

#[test]
fn output_queued_for_a_pane_goes_with_it_when_its_replacement_closes_it() {
    let mut tab = create_new_tab(SIZE, true);
    let id = TerminalId::new(1);
    tab.handle_pty_bytes(id, b"line\r\n".repeat(100)).unwrap();
    tab.scroll_up_by_pane_id(terminal(1)).unwrap();
    tab.handle_pty_bytes(id, b"queued".to_vec()).unwrap();
    assert!(tab.pending_vte_events.contains_key(&id));
    replace(&mut tab, terminal(1), terminal(2), ReplacedPane::Close);
    assert!(
        !tab.pending_vte_events.contains_key(&id),
        "the queue of a pane that is gone blocks a session update"
    );
}

#[test]
fn panes_closed_by_a_new_layout_are_announced_once() {
    let (senders, listeners) = Listeners::new();
    let mut tab = create_new_tab_with_senders(SIZE, true, senders);
    let floating = terminal(3);
    for (id, placement) in [
        (terminal(2), NewPanePlacement::default()),
        (plugin(5), NewPanePlacement::default()),
        (floating, NewPanePlacement::Floating(None)),
    ] {
        tab.new_pane(id, None, None, false, true, placement, Some(CLIENT), None)
            .unwrap();
    }
    listeners.plugin_events();
    listeners.subscriber_events();
    let before: std::collections::BTreeSet<_> = tab.get_all_pane_ids().into_iter().collect();
    assert_eq!(before.len(), 4);

    let (retain_terminals, retain_plugins) = (false, false);
    tab.override_layout(
        TiledPaneLayout::default(),
        vec![],
        None,
        None,
        vec![(TerminalId::new(9), None)],
        vec![],
        HashMap::new(),
        retain_terminals,
        retain_plugins,
        CLIENT,
        None,
    )
    .unwrap();

    let after: std::collections::BTreeSet<_> = tab.get_all_pane_ids().into_iter().collect();
    let gone: Vec<_> = before.difference(&after).copied().collect();
    assert!(gone.contains(&floating) && gone.len() >= 3, "{gone:?}");
    for (listener, mut told) in [
        ("yinz subscribe", listeners.subscriber_events()),
        ("plugins", listeners.plugin_events()),
    ] {
        told.sort_unstable();
        assert_eq!(told, gone, "{listener}");
    }
}

/// A shell, an in-place pane over it, and a third pane that takes the place of the second for good.
fn shell_behind_a_replaced_replacement(third: PaneId, first: ReplacedPane) -> Tab {
    let mut tab = create_new_tab(SIZE, true);
    replace(&mut tab, terminal(1), terminal(2), first);
    replace(&mut tab, terminal(2), third, ReplacedPane::Close);
    assert!(!tab.has_pane_with_pid(&terminal(2)));
    tab
}

#[test]
fn a_shell_comes_back_when_the_pane_that_replaced_its_stand_in_exits() {
    for third in [terminal(3), plugin(3)] {
        for first in [ReplacedPane::Suppress, ReplacedPane::Lend] {
            let mut tab = shell_behind_a_replaced_replacement(third, first);
            assert_eq!(tab.stands_in_for_a_pane(third), Some(terminal(1)));
            tab.close_pane(third, false, Some(0));
            assert!(
                tab.tiled_panes.panes_contain(&terminal(1)),
                "{first:?} then {third}: the shell stays hidden"
            );
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(terminal(1)));
            tab.assert_invariants();
        }
    }
}

#[test]
fn an_explicit_close_ends_the_shell_behind_a_replaced_stand_in_unless_it_lent_its_place() {
    for third in [terminal(3), plugin(3)] {
        for (first, survivors) in [
            (ReplacedPane::Suppress, vec![]),
            (ReplacedPane::Lend, vec![terminal(1)]),
        ] {
            let mut tab = shell_behind_a_replaced_replacement(third, first);
            tab.close_pane_explicitly(third, None);
            assert_eq!(tab.get_all_pane_ids(), survivors, "{first:?}, {third}");
            tab.assert_invariants();
        }
    }
}

/// The plugin command `replace_pane_with_existing_pane` closes the replaced pane as well.
#[test]
fn a_shell_comes_back_when_an_existing_pane_that_replaced_its_stand_in_exits() {
    let mut tab = create_new_tab(SIZE, true);
    replace(&mut tab, terminal(1), terminal(2), ReplacedPane::Suppress);
    let existing = tab.build_pane(terminal(3), None, None, None).unwrap();
    tab.close_pane_and_replace_with_other_pane(terminal(2), existing, None);
    tab.close_pane(terminal(3), false, Some(0));
    assert!(
        tab.tiled_panes.panes_contain(&terminal(1)),
        "the shell stays hidden"
    );
    tab.assert_invariants();
}

#[test]
fn a_command_queued_for_a_pane_goes_with_it_when_its_replacement_closes_it() {
    let mut tab = create_new_tab(SIZE, true);
    tab.restore_pending_respawn(terminal(1), (RunCommand::default(), true));
    replace(&mut tab, terminal(1), terminal(2), ReplacedPane::Close);
    assert!(
        !tab.migration_pending(),
        "a command for a pane that is gone blocks a session update"
    );
    tab.prepare_migration().unwrap();
    tab.migration_state().unwrap();
}

/// Both the replaced and the replacing pane can stand in for another one. The pane that the slot
/// belongs to comes back first.
#[test]
fn a_stand_in_that_replaces_another_stand_in_gives_back_both_hidden_panes_in_turn() {
    let mut tab = create_new_tab(SIZE, true);
    let [slots_own, other, replaced, replacement] = [1, 2, 3, 4].map(terminal);
    tab.new_pane(
        other,
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(CLIENT),
        None,
    )
    .unwrap();
    replace(&mut tab, slots_own, replaced, ReplacedPane::Suppress);
    replace(&mut tab, other, replacement, ReplacedPane::Lend);
    let moved = tab.extract_pane(replacement, true).unwrap();
    tab.close_pane_and_replace_with_other_pane(replaced, moved, None);
    for (exits, comes_back) in [(replacement, slots_own), (slots_own, other)] {
        tab.close_pane(exits, false, Some(0));
        assert!(
            tab.tiled_panes.panes_contain(&comes_back),
            "{comes_back} stays hidden after {exits} exits"
        );
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(comes_back));
        tab.assert_invariants();
    }
}

#[test]
fn two_panes_behind_one_stand_in_both_come_back() {
    let mut tab = create_new_tab(SIZE, true);
    replace(&mut tab, terminal(1), terminal(2), ReplacedPane::Suppress);
    let second = tab.build_pane(terminal(5), None, None, None).unwrap();
    tab.suppress_pane_behind(second, terminal(2), false, false);
    let mut shown = vec![];
    for _ in 0..2 {
        tab.close_pane(tab.get_active_pane_id(CLIENT).unwrap(), false, Some(0));
        shown.extend(tab.get_active_pane_id(CLIENT));
        tab.assert_invariants();
    }
    shown.sort_unstable();
    assert_eq!(shown, [terminal(1), terminal(5)]);
}

/// As above, but the stand-in exits as a hidden member of a stack list, where only one of the two
/// can take its place.
#[test]
fn two_panes_behind_a_hidden_stack_member_both_come_back() {
    for lent in [ReplacedPane::Suppress, ReplacedPane::Lend] {
        let mut tab = create_new_tab(SIZE, true);
        let [shell, stand_in, front, other_shell, moved, open] =
            [1, 101, 102, 103, 104, 105].map(terminal);
        stack_list(&mut tab, shell, &[open], shell);
        replace(&mut tab, shell, stand_in, lent);
        replace(&mut tab, stand_in, front, ReplacedPane::Suppress);
        tab.new_pane(
            other_shell,
            None,
            None,
            false,
            true,
            NewPanePlacement::Floating(None),
            Some(CLIENT),
            None,
        )
        .unwrap();
        replace(&mut tab, other_shell, moved, lent);
        let pane = tab.extract_pane(moved, true).unwrap();
        tab.close_pane_and_replace_with_other_pane(front, pane, None);
        for hidden in [shell, other_shell] {
            let link = tab.suppressed_panes[&hidden].restored_by.unwrap();
            assert_eq!(link.pane_id, stand_in, "{hidden}");
        }

        tab.focus_pane_with_id(open, false, false, CLIENT).unwrap();
        for exits in [moved, stand_in] {
            assert!(tab.pane_is_hidden_stack_list_member(&exits));
            tab.close_pane(exits, false, Some(0));
            for (id, hidden) in &tab.suppressed_panes {
                if let Some(link) = hidden.restored_by {
                    assert!(
                        tab.has_pane_with_pid(&link.pane_id),
                        "{id} waits for {}, which is gone",
                        link.pane_id
                    );
                }
            }
            tab.assert_invariants();
        }

        let mut shown = vec![];
        for _ in 0..2 {
            tab.close_pane(tab.get_active_pane_id(CLIENT).unwrap(), false, Some(0));
            shown.extend(tab.get_active_pane_id(CLIENT));
            tab.assert_invariants();
        }
        shown.sort_unstable();
        assert_eq!(shown, [shell, other_shell], "{lent:?}");
    }
}

/// A layout of one pane with a command that none of the panes here runs, so that none of them is
/// taken for it.
fn layout_of_a_new_pane() -> TiledPaneLayout {
    TiledPaneLayout {
        run: Some(Run::Command(RunCommand {
            command: "new".into(),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// Replace the layout of `tab` with one that has a single new pane, 9.
fn override_layout(tab: &mut Tab, retain_terminals: bool, retain_plugins: bool) {
    tab.override_layout(
        layout_of_a_new_pane(),
        vec![],
        None,
        None,
        vec![(TerminalId::new(9), None)],
        vec![],
        HashMap::new(),
        retain_terminals,
        retain_plugins,
        CLIENT,
        None,
    )
    .unwrap();
}

#[test]
fn panes_that_a_new_layout_keeps_are_not_announced() {
    let (senders, listeners) = Listeners::new();
    let mut tab = create_new_tab_with_senders(SIZE, true, senders);
    tab.new_pane(
        terminal(3),
        None,
        None,
        false,
        true,
        NewPanePlacement::Floating(None),
        Some(CLIENT),
        None,
    )
    .unwrap();
    tab.new_pane(
        plugin(5),
        None,
        None,
        false,
        true,
        NewPanePlacement::default(),
        Some(CLIENT),
        None,
    )
    .unwrap();
    override_layout(&mut tab, true, false);
    assert!([1, 3]
        .iter()
        .all(|id| tab.has_pane_with_pid(&terminal(*id))));
    assert_eq!(listeners.subscriber_events(), [plugin(5)]);
    assert_eq!(listeners.plugin_events(), [plugin(5)]);
}

#[test]
fn a_refused_layout_announces_nothing() {
    let (senders, listeners) = Listeners::new();
    let mut tab = create_new_tab_with_senders(SIZE, true, senders);
    // One of the panes is higher than the tab.
    let too_high = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                split_size: Some(SplitSize::Fixed(100)),
                ..Default::default()
            },
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    tab.override_layout(
        too_high,
        vec![],
        None,
        None,
        vec![(TerminalId::new(8), None), (TerminalId::new(9), None)],
        vec![],
        HashMap::new(),
        false,
        false,
        CLIENT,
        None,
    )
    .unwrap_err();
    assert!(tab.tiled_panes.panes_contain(&terminal(1)));
    assert_eq!(listeners.subscriber_events(), []);
    assert_eq!(listeners.plugin_events(), []);
}

#[test]
fn a_pane_behind_a_stand_in_that_a_new_layout_closes_can_be_shown_again() {
    for how in [ReplacedPane::Suppress, ReplacedPane::Lend] {
        for by_id in [false, true] {
            let mut tab = create_new_tab(SIZE, true);
            replace(&mut tab, terminal(1), terminal(2), how);
            override_layout(&mut tab, false, false);
            assert!(!tab.has_pane_with_pid(&terminal(2)));
            assert_eq!(tab.suppressed_panes[&terminal(1)].restored_by, None);
            if by_id {
                tab.focus_pane_with_id(terminal(1), false, false, CLIENT)
                    .unwrap();
            } else {
                tab.close_pane_explicitly(terminal(9), None);
                assert!(tab
                    .recover_suppressed_terminal_for_navigation(CLIENT)
                    .unwrap());
            }
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(terminal(1)), "{how:?}");
            tab.assert_invariants();
        }
    }
}

/// Pane `under` with `ids` stacked on it, as a stack list whose open member is `open`.
fn stack_list(tab: &mut Tab, under: PaneId, ids: &[PaneId], open: PaneId) {
    tab.stacked_pane_list.set(true);
    for id in ids {
        tab.new_pane(
            *id,
            None,
            None,
            false,
            true,
            NewPanePlacement::Stacked {
                pane_id_to_stack_under: Some(under),
                borderless: None,
            },
            Some(CLIENT),
            None,
        )
        .unwrap();
    }
    tab.sync_stacked_pane_list_mode();
    tab.focus_pane_with_id(open, false, false, CLIENT).unwrap();
    assert_eq!(tab.stack_lists.values().next().unwrap().visible, open);
}

#[test]
fn stacked_panes_stay_reachable_when_a_new_layout_closes_the_open_one() {
    let mut tab = create_new_tab(SIZE, true);
    let hidden = [terminal(1), terminal(2)];
    stack_list(
        &mut tab,
        terminal(1),
        &[terminal(2), terminal(3)],
        terminal(3),
    );
    override_layout(&mut tab, false, false);
    assert!(!tab.has_pane_with_pid(&terminal(3)));
    assert!(tab.stack_lists.is_empty() && tab.stack_list_of_member.is_empty());
    for id in hidden {
        tab.focus_pane_with_id(id, false, false, CLIENT).unwrap();
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(id));
        assert!(tab.has_non_suppressed_pane_with_pid(&id));
        tab.assert_invariants();
    }
}

/// Pane tabs of terminal 1, which is displayed, and plugin 41.
fn terminal_with_a_plugin_tab(tab: &mut Tab) -> yinz_types::pane_tabs::PaneTabsId {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};
    let layout = PaneTabsLayout {
        active: 0,
        tabs: ["First", "Second"]
            .map(|label| PaneTabDescriptor {
                metadata: Default::default(),
                label: label.into(),
                location: "yinz:fixture-plugin-for-tests".into(),
                initial_cwd: None,
                configuration: Default::default(),
            })
            .to_vec(),
    };
    let id = tab
        .mount_pane_tabs(terminal(1), layout, 0, CLIENT)
        .unwrap()
        .id;
    tab.select_pane_tab(id, 1, CLIENT).unwrap();
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:fixture-plugin-for-tests",
        &None,
        None,
        None,
    )
    .unwrap();
    tab.pane_tab_loaded(id, 1, 1, Ok((crate::PluginId::new(41), run)))
        .unwrap();
    tab.select_pane_tab(id, 0, CLIENT).unwrap();
    assert_eq!(tab.pane_tabs_info(id).unwrap().pane_id, terminal(1));
    id
}

#[test]
fn a_new_layout_that_closes_the_displayed_pane_tab_takes_its_siblings_unless_they_are_kept() {
    for keep in [false, true] {
        let (senders, listeners) = Listeners::new();
        let mut tab = create_new_tab_with_senders(SIZE, true, senders);
        let id = terminal_with_a_plugin_tab(&mut tab);
        listeners.ended();
        override_layout(&mut tab, false, keep);
        assert!(!tab.has_pane_with_pid(&terminal(1)));
        assert_eq!(tab.pane_tabs_info(id), None);
        assert_eq!(tab.has_pane_with_pid(&plugin(41)), keep);
        let closed = if keep {
            vec![terminal(1)]
        } else {
            vec![terminal(1), plugin(41)]
        };
        for (listener, mut told) in [
            ("yinz subscribe", listeners.subscriber_events()),
            ("plugins", listeners.plugin_events()),
            ("pty", listeners.ended()),
        ] {
            told.sort_unstable();
            assert_eq!(told, closed, "{listener}, keep={keep}");
        }
        if keep {
            let pane = tab.get_pane_with_id(plugin(41)).unwrap();
            assert!(pane.pane_tabs().is_none(), "it still shows the old tabs");
            assert!(tab.pane_tabs_layout_for_warp(pane).is_none());
            tab.focus_pane_with_id(plugin(41), false, false, CLIENT)
                .unwrap();
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(plugin(41)));
        }
        tab.assert_invariants();
    }
}

/// How the panes of a chain are linked, from the bottom to the front.
use ReplacedPane::{Close as C, Lend as L, Suppress as S};

/// An explicit close in a chain of in-place panes. The panes are numbered from the bottom, 1.
struct ExplicitClose<'a> {
    links: &'a [ReplacedPane],
    close: u32,
    /// The pane that is back in the slot afterwards, and the panes still hidden behind it.
    back: Option<u32>,
    hidden: &'a [u32],
    closed: &'a [u32],
}

fn assert_explicit_close(case: ExplicitClose) {
    for floating in [false, true] {
        let ExplicitClose {
            links,
            close,
            back,
            hidden,
            closed,
        } = case;
        let what = format!("{links:?}, close {close}, floating={floating}");
        let (senders, listeners) = Listeners::new();
        let mut tab = create_new_tab_with_senders(SIZE, true, senders);
        // On the floating layer the chain starts from pane 50 instead of the shell.
        let id = |n: u32| terminal(if n == 1 && floating { 50 } else { n });
        if floating {
            tab.new_pane(
                id(1),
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
        let mut front = 1;
        for link in links {
            replace(&mut tab, id(front), id(front + 1), *link);
            front += 1;
        }
        tab.focus_pane_with_id(id(front), false, false, CLIENT)
            .unwrap();
        listeners.plugin_events();
        listeners.subscriber_events();
        listeners.ended();
        let mut expected: Vec<_> = closed.iter().map(|n| id(*n)).collect();
        expected.sort_unstable();
        let preview = tab.explicit_close_pane_ids(id(close));
        let mut removed = tab.close_pane_explicitly(id(close), None);
        assert_eq!(preview, removed, "{what}: a close guard sees what closes");
        removed.sort_unstable();
        assert_eq!(removed, expected, "{what}");
        for (listener, mut told) in [
            ("yinz subscribe", listeners.subscriber_events()),
            ("plugins", listeners.plugin_events()),
            ("pty", listeners.ended()),
        ] {
            told.sort_unstable();
            assert_eq!(told, expected, "{what}: {listener}");
        }
        if let Some(back) = back {
            assert!(
                tab.has_non_suppressed_pane_with_pid(&id(back)),
                "{what}: pane {back} stays hidden"
            );
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(id(back)), "{what}");
            assert_eq!(tab.pane_id_is_floating(&id(back)), floating, "{what}");
        }
        for hidden in hidden {
            assert!(tab.suppressed_panes.contains_key(&id(*hidden)), "{what}");
        }
        tab.assert_invariants();
    }
}

#[test]
fn an_explicit_close_gives_the_slot_back_to_the_nearest_pane_that_lent_it() {
    /// Links from the bottom, pane to close, pane that is back, hidden behind it, closed.
    type Case = (
        &'static [ReplacedPane],
        u32,
        u32,
        &'static [u32],
        &'static [u32],
    );
    #[rustfmt::skip]
    let cases: &[Case] = &[
        (&[L, S], 3, 1, &[], &[2, 3]),
        (&[L, S, C], 4, 1, &[], &[2, 4]),
        (&[L, S, S], 4, 1, &[], &[2, 3, 4]),
        (&[L, S, S, C], 5, 1, &[], &[2, 3, 5]),
        // Something hidden behind the lender stays there.
        (&[S, L, S], 4, 2, &[1], &[3, 4]),
        (&[L, L, S], 4, 2, &[1], &[3, 4]),
        (&[S, L, S, C], 5, 2, &[1], &[3, 5]),
        // The pane that is asked to close is hidden itself.
        (&[L, S], 2, 1, &[], &[2, 3]),
        (&[L, S, S], 3, 1, &[], &[2, 3, 4]),
        (&[L, S, L], 2, 1, &[], &[2, 3, 4]),
    ];
    for (links, close, back, hidden, closed) in cases {
        assert_explicit_close(ExplicitClose {
            links,
            close: *close,
            back: Some(*back),
            hidden,
            closed,
        });
    }
}

#[test]
fn an_explicit_close_of_the_bottom_of_a_chain_closes_all_of_it() {
    for (links, close, closed) in [
        (&[L, S][..], 1, &[1, 2, 3][..]),
        (&[S, S], 3, &[1, 2, 3]),
        (&[S, S, C], 4, &[1, 2, 4]),
    ] {
        assert_explicit_close(ExplicitClose {
            links,
            close,
            back: None,
            hidden: &[],
            closed,
        });
    }
}

#[test]
fn a_lender_stays_one_when_a_hidden_pane_between_it_and_the_slot_exits() {
    let mut tab = create_new_tab(SIZE, true);
    replace(&mut tab, terminal(1), terminal(2), L);
    replace(&mut tab, terminal(2), terminal(3), S);
    tab.close_pane(terminal(2), false, Some(0));
    let link = tab.suppressed_panes[&terminal(1)].restored_by.unwrap();
    assert_eq!((link.pane_id, link.lent), (terminal(3), true));
    assert_eq!(tab.explicit_close_pane_ids(terminal(3)), [terminal(3)]);
    tab.close_pane_explicitly(terminal(3), None);
    assert!(tab.tiled_panes.panes_contain(&terminal(1)));
    tab.assert_invariants();
}

#[test]
fn a_lender_takes_the_place_of_a_closed_chain_in_a_stack_list() {
    for hidden in [false, true] {
        let mut tab = create_new_tab(SIZE, true);
        let other = terminal(9);
        stack_list(&mut tab, terminal(1), &[other], terminal(1));
        replace(&mut tab, terminal(1), terminal(2), L);
        replace(&mut tab, terminal(2), terminal(3), S);
        if hidden {
            tab.focus_pane_with_id(other, false, false, CLIENT).unwrap();
        }
        tab.close_pane_explicitly(terminal(3), None);
        let list = tab.stack_lists.values().next().unwrap();
        let mut members = list.members.clone();
        members.sort_unstable();
        assert_eq!(members, [terminal(1), other], "hidden={hidden}");
        assert_eq!(list.visible, if hidden { other } else { terminal(1) });
        for id in [other, terminal(1)] {
            tab.focus_pane_with_id(id, false, false, CLIENT).unwrap();
            assert!(tab.tiled_panes.panes_contain(&id), "hidden={hidden}: {id}");
            assert_eq!(tab.get_active_pane_id(CLIENT), Some(id));
        }
        tab.assert_invariants();
    }
}

/// Panes 1 and 23 as the only content of a tab, in one multipane.
fn multipane_tab(senders: ThreadSenders) -> Tab {
    use yinz_types::multipane::{MultipaneDirection, MultipaneSplit};
    let mut tab = create_new_tab_with_senders(SIZE, true, senders);
    let children = [terminal(1), terminal(23)];
    tab.vertical_split(children[1], None, None, CLIENT, None, None)
        .unwrap();
    tab.create_multipane(
        children,
        MultipaneSplit {
            direction: MultipaneDirection::LeftRight,
            ratio: 5000,
        },
        0,
        OverlayPlacement::dismissible(None),
    )
    .unwrap();
    tab
}

#[test]
fn a_pane_that_lent_its_place_in_a_multipane_takes_over_when_the_multipane_closes() {
    /// Replacements as (old, new, how), pane to close, lenders that stay.
    type Case = (&'static [(u32, u32, ReplacedPane)], u32, &'static [u32]);
    #[rustfmt::skip]
    let cases: &[Case] = &[
        (&[(1, 24, L)], 24, &[1]),
        (&[(1, 24, L)], 23, &[1]),
        (&[(1, 24, L), (24, 25, C)], 25, &[1]),
        (&[(1, 24, L), (24, 25, S)], 25, &[1]),
        (&[(1, 24, L), (24, 25, S)], 23, &[1]),
        (&[(1, 24, L), (23, 26, S)], 26, &[1]),
        (&[(1, 24, L), (23, 26, L)], 24, &[1, 23]),
        // Without a lender, and when the lender itself is closed, the whole multipane goes.
        (&[(1, 24, S)], 24, &[]),
        (&[(1, 24, S)], 23, &[]),
        (&[(1, 24, L)], 1, &[]),
    ];
    for (replacements, close, stay) in cases {
        let what = format!("{replacements:?}, close {close}");
        let (senders, listeners) = Listeners::new();
        let mut tab = multipane_tab(senders);
        for (old, new, how) in *replacements {
            replace(&mut tab, terminal(*old), terminal(*new), *how);
        }
        let front = replacements.last().unwrap().1;
        tab.focus_pane_with_id(terminal(front), false, false, CLIENT)
            .unwrap();
        let stay: Vec<_> = stay.iter().map(|id| terminal(*id)).collect();
        let mut closed: Vec<_> = tab.get_all_pane_ids();
        closed.retain(|id| !stay.contains(id));
        closed.sort_unstable();
        listeners.plugin_events();
        listeners.subscriber_events();
        listeners.ended();
        let mut removed = tab.close_pane_explicitly(terminal(*close), None);
        removed.sort_unstable();
        assert_eq!(removed, closed, "{what}");
        for (listener, mut told) in [
            ("yinz subscribe", listeners.subscriber_events()),
            ("plugins", listeners.plugin_events()),
            ("pty", listeners.ended()),
        ] {
            told.sort_unstable();
            assert_eq!(told, closed, "{what}: {listener}");
        }
        let mut left = tab.get_all_pane_ids();
        left.sort_unstable();
        assert_eq!(left, stay, "{what}");
        for id in &stay {
            assert!(tab.overlay_panes.panes_contain(id), "{what}: {id}");
        }
        assert_eq!(
            stay.first()
                .and_then(|id| tab.multipane_info(*id))
                .map(|info| info.children.to_vec()),
            (stay.len() == 2).then(|| stay.clone()),
            "{what}: one lender is the only pane, two are a multipane again"
        );
        assert_eq!(
            tab.get_active_pane_id(CLIENT)
                .is_some_and(|id| stay.contains(&id)),
            !stay.is_empty(),
            "{what}: focus"
        );
        tab.assert_invariants();
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Replace(ReplacedPane),
    /// The plugin command that closes a pane in favor of an existing one.
    ReplaceWithExisting,
    /// The pane at this place in the chain exits by itself.
    Exit(usize),
    /// The user closes the pane at this place in the chain.
    Close(usize),
}

/// Every sequence of up to four in-place replacements, exits and explicit closes in one slot,
/// against a model: the chain from the bottom to the front, each pane with whether it lent its
/// place to the next one.
#[test]
fn every_short_sequence_of_replacements_and_closes_agrees_with_the_model() {
    const STEPS: usize = 4;
    let mut todo: Vec<Vec<Step>> = vec![vec![]];
    while let Some(steps) = todo.pop() {
        let (senders, listeners) = Listeners::new();
        let mut tab = create_new_tab_with_senders(SIZE, true, senders);
        let mut chain: Vec<(PaneId, bool)> = vec![(terminal(1), false)];
        for (next, step) in (2..).zip(&steps) {
            listeners.plugin_events();
            listeners.subscriber_events();
            listeners.ended();
            let front = chain.last().unwrap().0;
            let next = terminal(next);
            let mut gone = vec![];
            match *step {
                Step::Replace(how) => {
                    replace(&mut tab, front, next, how);
                    if how.closes() {
                        gone.extend(chain.pop().map(|(id, _)| id));
                    } else {
                        chain.last_mut().unwrap().1 = how == L;
                    }
                    chain.push((next, false));
                },
                Step::ReplaceWithExisting => {
                    let pane = tab.build_pane(next, None, None, None).unwrap();
                    tab.close_pane_and_replace_with_other_pane(front, pane, None);
                    gone.extend(chain.pop().map(|(id, _)| id));
                    chain.push((next, false));
                },
                Step::Exit(at) => {
                    let (id, lent) = chain.remove(at);
                    tab.close_pane(id, false, Some(0));
                    if at > 0 && at < chain.len() {
                        chain[at - 1].1 |= lent;
                    }
                    gone.push(id);
                },
                Step::Close(at) => {
                    let mut from = at;
                    while from > 0 && !chain[from - 1].1 {
                        from -= 1;
                    }
                    tab.close_pane_explicitly(chain[at].0, None);
                    gone.extend(chain.drain(from..).map(|(id, _)| id));
                },
            }
            let what = format!("{steps:?} at {step:?}");
            gone.sort_unstable();
            for (listener, mut told) in [
                ("yinz subscribe", listeners.subscriber_events()),
                ("plugins", listeners.plugin_events()),
            ] {
                told.sort_unstable();
                assert_eq!(told, gone, "{what}: {listener}");
            }
            let mut ended = listeners.ended();
            ended.sort_unstable();
            // The process of a pane that exited has ended already.
            let to_end = if matches!(step, Step::Exit(_)) {
                vec![]
            } else {
                gone
            };
            assert_eq!(ended, to_end, "{what}: pty");
            let mut left = tab.get_all_pane_ids();
            left.sort_unstable();
            let mut expected: Vec<_> = chain.iter().map(|(id, _)| *id).collect();
            expected.sort_unstable();
            assert_eq!(left, expected, "{what}");
            if let Some((front, _)) = chain.last() {
                assert!(tab.has_non_suppressed_pane_with_pid(front), "{what}");
                assert_eq!(tab.get_active_pane_id(CLIENT), Some(*front), "{what}");
            }
            for pair in chain.windows(2) {
                let link = tab.suppressed_panes[&pair[0].0].restored_by.unwrap();
                assert_eq!((link.pane_id, link.lent), (pair[1].0, pair[0].1), "{what}");
            }
            tab.assert_invariants();
        }
        if steps.len() < STEPS && !chain.is_empty() {
            // The model does not tell the two closing replacements apart, so take turns.
            let closing = if steps.len().is_multiple_of(2) {
                Step::Replace(C)
            } else {
                Step::ReplaceWithExisting
            };
            let options = [Step::Replace(L), Step::Replace(S), closing]
                .into_iter()
                .chain((0..chain.len()).flat_map(|at| [Step::Exit(at), Step::Close(at)]));
            todo.extend(options.map(|option| {
                let mut steps = steps.clone();
                steps.push(option);
                steps
            }));
        }
    }
}
