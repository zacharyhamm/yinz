//! A plugin running a command, or another plugin, in a pane's slot: the merge-queue stack of an
//! exited agent behind its `agent_exit` hook, with a held CI gate the hook ran in its own place.
//! The gate only borrows the hook's slot, so closing it however the user likes gives the slot
//! back; and nothing opens in place of a pane that has no slot to give.

use super::*;
use crate::route::NotificationEnd;
use crate::screen::thread_main::PendingEvents;
use yinz_bus::pty::ReplacedPane;
use yinz_types::input::layout::RunPluginOrAlias;
use yinz_types::internal_ids::{PluginId, TabId, TabNumber};

const TAB: TabId = TabId::new(0);
const CLIENT: ClientId = ClientId::new(1);
const AGENT: PaneId = PaneId::Terminal(TerminalId::new(1));
const HOOK: PaneId = PaneId::Plugin(PluginId::new(2));
const GATE: PaneId = PaneId::Terminal(TerminalId::new(3));

struct Captured {
    pty: Receiver<(PtyInstruction, ErrorContext)>,
    plugins: Receiver<(PluginInstruction, ErrorContext)>,
}

fn screen() -> (Screen, Captured) {
    let mut screen = create_new_screen(
        Size {
            cols: 121,
            rows: 20,
        },
        false,
        false,
    );
    let (to_pty, pty) = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    let (to_plugin, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    new_tab(&mut screen, 1, TAB);
    (screen, Captured { pty, plugins })
}

fn plugin_run() -> Run {
    Run::Plugin(RunPluginOrAlias::RunPlugin(
        yinz_runtime::plugin_location::run_plugin_from_url("file:/hook/plugin.kdl").unwrap(),
    ))
}

fn held_gate() -> RunCommand {
    RunCommand {
        command: "ci".into(),
        hold_on_close: true,
        ..Default::default()
    }
}

/// An in-place request's completion, and what it will answer.
fn completion() -> (
    Option<NotificationEnd>,
    tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    (Some(NotificationEnd::new(tx)), rx)
}

/// The agent exits and its hook opens over it, as `ShowPane::in_place_of_hooked_pane` asks;
/// then the hook runs its gate in its own place, as `OpenCommandPaneInPlaceOfPlugin` asks.
fn merge_queue_stack(screen: &mut Screen) {
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    tab.hold_pane(AGENT, Some(0), false, RunCommand::default());
    assert!(screen.replace_pane(
        HOOK,
        None,
        Some(plugin_run()),
        None,
        ReplacedPane::Suppress,
        ClientTabIndexOrPaneId::PaneId(AGENT),
        &mut None,
    ));
    let (mut done, _) = completion();
    assert!(screen.replace_pane(
        GATE,
        Some(held_gate()),
        None,
        None,
        ReplacedPane::Lend,
        ClientTabIndexOrPaneId::PaneId(HOOK),
        &mut done,
    ));
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    tab.hold_pane(GATE, Some(1), false, held_gate());
    tab.focus_pane_with_id(GATE, false, false, CLIENT).unwrap();
}

fn suppressed(screen: &Screen, id: PaneId) -> Option<bool> {
    screen
        .get_pane_info(id)
        .map(|info| info.focus.is_suppressed)
}

fn closed_by_pty(captured: &Captured) -> Vec<PaneId> {
    captured
        .pty
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PtyInstruction::ClosePane(id, _) => Some(id),
            _ => None,
        })
        .collect()
}

#[test]
fn ctrl_c_on_the_held_gate_leaves_the_hook_in_the_slot_over_its_suppressed_agent() {
    let (mut screen, captured) = screen();
    merge_queue_stack(&mut screen);
    let (to_screen, from_tab) = channels::unbounded();
    screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .senders_mut()
        .to_screen = Some(SenderWithContext::new(to_screen));
    closed_by_pty(&captured);

    screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .write_to_active_terminal(&None, vec![3], false, CLIENT, None)
        .unwrap();
    let Some((closing, done)) =
        from_tab
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::CloseFocus {
                    target: PaneTarget::Pane(id),
                    completion: done,
                } => Some((id, done)),
                _ => None,
            })
    else {
        panic!("Ctrl-C on a held pane did not ask to close it");
    };
    assert_eq!(closing, GATE);
    // What `CloseFocus` with a `Pane` target does on the screen thread.
    screen.close_pane_explicitly(closing, done);

    assert_eq!(suppressed(&screen, GATE), None, "the gate is closed");
    assert_eq!(suppressed(&screen, HOOK), Some(false), "the hook is back");
    assert_eq!(
        suppressed(&screen, AGENT),
        Some(true),
        "the agent is still behind it"
    );
    let tab = screen.core.tabs.get(&TAB).unwrap();
    assert_eq!(tab.stands_in_for_a_pane(HOOK), Some(AGENT));
    assert_eq!(closed_by_pty(&captured), vec![GATE]);
    assert!(!screen.core.destroyed_panes.contains(&HOOK));
    assert!(!screen.core.destroyed_panes.contains(&AGENT));
}

#[test]
fn opening_in_place_of_a_suppressed_or_missing_pane_closes_the_new_pane_and_says_why() {
    for (new_pane, target, why) in [
        (GATE, AGENT, "suppressed"),
        (GATE, PaneId::Terminal(TerminalId::new(99)), "not found"),
        // The plugin side: a hook opening over an agent that went into hiding meanwhile.
        (PaneId::Plugin(PluginId::new(7)), AGENT, "suppressed"),
    ] {
        let (mut screen, captured) = screen();
        let tab = screen.core.tabs.get_mut(&TAB).unwrap();
        tab.suppress_pane_and_replace_with_pid(
            AGENT,
            HOOK,
            ReplacedPane::Suppress,
            None,
            None,
            None,
        )
        .unwrap();
        closed_by_pty(&captured);
        let (mut done, answer) = completion();
        let run = matches!(new_pane, PaneId::Plugin(_)).then(plugin_run);
        assert!(!screen.replace_pane(
            new_pane,
            None,
            run,
            None,
            ReplacedPane::Lend,
            ClientTabIndexOrPaneId::PaneId(target),
            &mut done,
        ));
        drop(done);
        let answer = answer.blocking_recv().unwrap();
        assert!(
            answer.error_message.as_deref().unwrap().contains(why),
            "{answer:?}"
        );
        assert_eq!(answer.affected_pane_id, None);
        // Closing a plugin pane on the pty thread unloads the plugin: nothing is orphaned.
        assert_eq!(closed_by_pty(&captured), vec![new_pane]);
        assert_eq!(suppressed(&screen, new_pane), None);
        assert_eq!(suppressed(&screen, AGENT), Some(true));
        assert_eq!(suppressed(&screen, HOOK), Some(false));
    }
}

#[test]
fn a_plugin_opened_in_place_of_a_pane_id_is_checked_before_loading_and_lent_the_slot() {
    let cover = PaneId::Plugin(PluginId::new(9));
    // Refused before the plugin thread loads anything.
    for (target, why) in [
        (AGENT, "suppressed"),
        (PaneId::Terminal(TerminalId::new(99)), "not found"),
    ] {
        let (mut screen, captured) = screen();
        merge_queue_stack(&mut screen);
        let (done, answer) = completion();
        screen.open_plugin_pane_in_place_of_pane_id(
            target,
            "file:/hook/plugin.kdl".into(),
            BTreeMap::new(),
            PathBuf::from("/"),
            CLIENT,
            done.unwrap(),
        );
        let answer = answer.blocking_recv().unwrap();
        assert!(
            answer.error_message.as_deref().unwrap().contains(why),
            "{answer:?}"
        );
        assert!(captured
            .plugins
            .try_iter()
            .all(|(instruction, _)| !matches!(
                instruction,
                PluginInstruction::OpenPluginPaneInPlaceOfPaneId { .. }
            )));
    }

    // A visible pane: the plugin thread is asked to load into this tab, and the pane it adds
    // covers the target without taking it - closing the cover explicitly brings it back.
    let (mut screen, captured) = screen();
    let (done, _answer) = completion();
    screen.open_plugin_pane_in_place_of_pane_id(
        AGENT,
        "file:/hook/plugin.kdl".into(),
        BTreeMap::from([("job".into(), "42".into())]),
        PathBuf::from("/"),
        CLIENT,
        done.unwrap(),
    );
    let forwarded = captured
        .plugins
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::OpenPluginPaneInPlaceOfPaneId {
                pane_id,
                tab_id,
                configuration,
                completion,
                ..
            } => Some((pane_id, tab_id, configuration, completion)),
            _ => None,
        });
    let Some((pane_id, tab_id, configuration, completion)) = forwarded else {
        panic!("the plugin thread was not asked to load the cover");
    };
    assert_eq!((pane_id, tab_id), (AGENT, TAB));
    assert_eq!(configuration["job"], "42");
    // What the plugin thread answers with once it has loaded the plugin.
    let mut pending = PendingEvents::default();
    screen
        .add_plugin(
            false,
            Some(false),
            true,
            ReplacedPane::Lend,
            RunPluginOrAlias::RunPlugin(
                yinz_runtime::plugin_location::run_plugin_from_url("file:/hook/plugin.kdl")
                    .unwrap(),
            ),
            None,
            Some(TAB),
            PluginId::new(9),
            Some(AGENT),
            None,
            false,
            None,
            Some(false),
            Some(CLIENT),
            Some(completion),
            None,
            &mut pending,
        )
        .unwrap();
    assert_eq!(suppressed(&screen, cover), Some(false));
    assert_eq!(suppressed(&screen, AGENT), Some(true));
    closed_by_pty(&captured);
    screen.close_pane_explicitly(cover, None);
    assert_eq!(
        suppressed(&screen, AGENT),
        Some(false),
        "the agent survives"
    );
    assert_eq!(closed_by_pty(&captured), vec![cover]);
}

#[test]
fn replacing_with_an_existing_pane_refuses_a_target_without_a_slot_and_moves_nothing() {
    let (mut screen, captured) = screen();
    merge_queue_stack(&mut screen);
    let elsewhere = PaneId::Terminal(TerminalId::new(5));
    screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .vertical_split(elsewhere, None, None, CLIENT, None, None)
        .unwrap();
    closed_by_pty(&captured);
    for (target, existing, why) in [
        (AGENT, elsewhere, "suppressed"),
        (HOOK, elsewhere, "suppressed"),
        (GATE, GATE, "itself"),
        (
            PaneId::Terminal(TerminalId::new(99)),
            elsewhere,
            "not found",
        ),
    ] {
        let (done, answer) = completion();
        let refused = screen
            .replace_pane_with_existing_pane(target, existing, false, done)
            .unwrap_err();
        assert!(format!("{refused:#}").contains(why), "{refused:#}");
        assert!(answer
            .blocking_recv()
            .unwrap()
            .error_message
            .unwrap()
            .contains(why));
        assert_eq!(suppressed(&screen, elsewhere), Some(false));
        assert_eq!(suppressed(&screen, GATE), Some(false));
        assert_eq!(suppressed(&screen, HOOK), Some(true));
        assert_eq!(suppressed(&screen, AGENT), Some(true));
    }
    assert!(closed_by_pty(&captured).is_empty());

    // The hook taking its slot back from an exited gate still works, and the agent stays
    // behind the hook.
    screen
        .replace_pane_with_existing_pane(GATE, HOOK, false, None)
        .unwrap();
    assert_eq!(suppressed(&screen, GATE), None);
    assert_eq!(suppressed(&screen, HOOK), Some(false));
    assert_eq!(suppressed(&screen, AGENT), Some(true));
    assert_eq!(
        screen
            .core
            .tabs
            .get(&TAB)
            .unwrap()
            .stands_in_for_a_pane(HOOK),
        Some(AGENT)
    );
    assert_eq!(closed_by_pty(&captured), vec![GATE]);
}

#[test]
fn a_new_in_place_pane_whose_target_holds_no_slot_is_refused_without_stopping_the_screen() {
    let mut mock_screen = MockScreen::new(Size {
        cols: 121,
        rows: 20,
    });
    let screen_thread = mock_screen.run(None, vec![]);
    let (done, answer) = completion();
    mock_screen
        .to_screen
        .send(ScreenInstruction::NewPane(Box::new(NewPaneRequest {
            pane_id: PaneId::Terminal(TerminalId::new(5)),
            initial_pane_title: None,
            hold_for_command: None,
            invoked_with: None,
            new_pane_placement: NewPanePlacement::InPlace {
                pane_id_to_replace: Some(PaneId::Terminal(TerminalId::new(99))),
                close_replaced_pane: false,
                borderless: None,
            },
            start_suppressed: false,
            // As `new-pane --in-place --tab-id`: the client path already logs and carries on.
            client_or_tab_index: ClientTabIndexOrPaneId::TabIndex(TAB),
            completion_tx: done,
            set_blocking: false,
        })))
        .unwrap();
    let answer = answer
        .blocking_recv()
        .expect("the screen answers the refused placement");
    assert!(answer.error_message.is_some(), "{answer:?}");
    // A screen thread that returned the refusal as an error panics here.
    mock_screen.teardown(vec![screen_thread]);
}

const OTHER_TAB: TabId = TabId::new(1);
const fn terminal(id: u32) -> PaneId {
    PaneId::Terminal(TerminalId::new(id))
}

fn cover(screen: &mut Screen, pane: PaneId, with: PaneId, replaced: ReplacedPane) {
    let run = matches!(with, PaneId::Plugin(_)).then(plugin_run);
    assert!(screen.replace_pane(
        with,
        None,
        run,
        None,
        replaced,
        ClientTabIndexOrPaneId::PaneId(pane),
        &mut None,
    ));
}

fn open_floating(screen: &mut Screen, tab: TabId, id: PaneId) {
    screen
        .core
        .tabs
        .get_mut(&tab)
        .unwrap()
        .new_pane(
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

/// Two tabs with a shell each, 1 and 2, and the client on the first.
fn two_tabs() -> (Screen, Captured) {
    let (mut screen, captured) = screen();
    new_tab(&mut screen, 2, OTHER_TAB);
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    (screen, captured)
}

/// The ways a pane leaves its tab without the pane that is hidden behind it.
#[derive(Clone, Copy, Debug)]
enum Leaves {
    /// Takes the slot of a pane in the other tab, which closes or is hidden.
    IntoSlot {
        suppress: bool,
    },
    ToTab,
    ToNewTab,
    /// A running plugin that is asked for from the other tab, and moves there.
    FocusedPlugin {
        in_place: bool,
    },
}

fn leave(screen: &mut Screen, id: PaneId, how: Leaves) {
    match how {
        Leaves::IntoSlot { suppress } => screen
            .replace_pane_with_existing_pane(terminal(2), id, suppress, None)
            .unwrap(),
        Leaves::ToTab => {
            screen
                .break_multiple_panes_to_tab_with_id(vec![id], OTHER_TAB, false, CLIENT)
                .unwrap();
        },
        Leaves::ToNewTab => {
            screen
                .break_multiple_panes_to_new_tab(vec![id], None, false, None, CLIENT)
                .unwrap();
            for tab in screen.core.tabs.values_mut() {
                if tab.is_pending() {
                    tab.finish_pending_layout();
                }
            }
        },
        Leaves::FocusedPlugin { in_place } => {
            screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
            let Run::Plugin(run) = plugin_run() else {
                unreachable!()
            };
            assert!(screen
                .focus_plugin_pane(&run, false, true, in_place, CLIENT, &mut None)
                .unwrap());
        },
    }
    assert!(!screen.core.tabs[&TAB].has_pane_with_pid(&id));
}

/// The pane behind it would wait for a pane of another tab, and its tab could close with it.
#[test]
fn a_stand_in_that_leaves_its_tab_gives_the_slot_back() {
    let ways = [
        Leaves::IntoSlot { suppress: false },
        Leaves::IntoSlot { suppress: true },
        Leaves::ToTab,
        Leaves::ToNewTab,
        Leaves::FocusedPlugin { in_place: false },
        Leaves::FocusedPlugin { in_place: true },
    ];
    let mut failures = vec![];
    for how in ways {
        for replaced in [ReplacedPane::Suppress, ReplacedPane::Lend] {
            for (floating, beside) in [(false, false), (false, true), (true, false), (true, true)] {
                let (mut screen, captured) = two_tabs();
                let shell = if floating {
                    open_floating(&mut screen, TAB, terminal(50));
                    screen.close_pane_explicitly(terminal(1), None);
                    terminal(50)
                } else {
                    terminal(1)
                };
                if beside {
                    open_floating(&mut screen, TAB, terminal(60));
                }
                let stand_in = match how {
                    Leaves::FocusedPlugin { .. } => HOOK,
                    _ => GATE,
                };
                cover(&mut screen, shell, stand_in, replaced);
                leave(&mut screen, stand_in, how);
                let tab = &screen.core.tabs[&TAB];
                let in_slot = tab.has_non_suppressed_pane_with_pid(&shell);
                let on_its_layer = tab.pane_id_is_floating(&shell) == floating;
                for tab in screen.core.tabs.values() {
                    tab.assert_invariants();
                }
                // With everything else gone, the session lasts as long as the shell does.
                for id in [stand_in, terminal(2), terminal(60)] {
                    if screen.tab_containing_pane(id).is_some() {
                        screen.close_pane_explicitly(id, None);
                    }
                }
                screen.settle_tabs().unwrap();
                let lives = screen.tab_containing_pane(shell).is_some()
                    && !closed_by_pty(&captured).contains(&shell);
                if !(in_slot && on_its_layer && lives) {
                    failures.push(format!(
                        "{how:?} {replaced:?} floating={floating} beside={beside}: \
                         in_slot={in_slot} on_its_layer={on_its_layer} lives={lives}"
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn moving_a_stand_in_within_its_tab_keeps_the_pane_it_will_restore() {
    for suppress in [false, true] {
        let (mut screen, _captured) = screen();
        cover(&mut screen, AGENT, HOOK, ReplacedPane::Lend);
        open_floating(&mut screen, TAB, GATE);
        screen
            .replace_pane_with_existing_pane(GATE, HOOK, suppress, None)
            .unwrap();
        assert_eq!(suppressed(&screen, AGENT), Some(true));
        assert_eq!(suppressed(&screen, GATE), suppress.then_some(true));

        let tab = screen.core.tabs.get_mut(&TAB).unwrap();
        assert_eq!(tab.stands_in_for_a_pane(HOOK), Some(AGENT));
        tab.close_pane(HOOK, false, Some(0));
        assert!(tab.has_non_suppressed_pane_with_pid(&AGENT));
        tab.assert_invariants();
    }
}

#[test]
fn a_hidden_stand_in_that_leaves_its_tab_leaves_the_chain_together() {
    for suppress in [false, true] {
        let (mut screen, _captured) = two_tabs();
        cover(&mut screen, AGENT, HOOK, ReplacedPane::Lend);
        cover(&mut screen, HOOK, GATE, ReplacedPane::Suppress);
        leave(&mut screen, HOOK, Leaves::IntoSlot { suppress });
        assert_eq!(suppressed(&screen, GATE), Some(false));
        assert_eq!(suppressed(&screen, AGENT), Some(true));
        let tab = screen.core.tabs.get_mut(&TAB).unwrap();
        tab.close_pane(GATE, false, Some(0));
        assert!(tab.has_non_suppressed_pane_with_pid(&AGENT));
        tab.assert_invariants();
    }
}

#[test]
fn a_stacked_stand_in_that_leaves_its_tab_gives_its_place_in_the_stack_back() {
    let other = terminal(9);
    for replaced in [ReplacedPane::Suppress, ReplacedPane::Lend] {
        for hidden in [false, true] {
            let (mut screen, _captured) = two_tabs();
            screen.core.stacked_pane_list.set(true);
            let tab = screen.core.tabs.get_mut(&TAB).unwrap();
            tab.new_pane(
                other,
                None,
                None,
                false,
                true,
                NewPanePlacement::Stacked {
                    pane_id_to_stack_under: Some(AGENT),
                    borderless: None,
                },
                Some(CLIENT),
                None,
            )
            .unwrap();
            assert!(tab.pane_is_stack_list_member(&AGENT));
            tab.focus_pane_with_id(AGENT, false, false, CLIENT).unwrap();
            cover(&mut screen, AGENT, GATE, replaced);
            if hidden {
                let tab = screen.core.tabs.get_mut(&TAB).unwrap();
                tab.focus_pane_with_id(other, false, false, CLIENT).unwrap();
            }
            leave(&mut screen, GATE, Leaves::IntoSlot { suppress: false });
            let tab = screen.core.tabs.get_mut(&TAB).unwrap();
            let what = format!("{replaced:?} hidden={hidden}");
            for id in [other, AGENT] {
                assert!(tab.pane_is_stack_list_member(&id), "{what}: {id}");
                tab.focus_pane_with_id(id, false, false, CLIENT).unwrap();
                assert!(tab.has_non_suppressed_pane_with_pid(&id), "{what}: {id}");
                assert!(!tab.pane_id_is_floating(&id), "{what}: {id}");
            }
            tab.assert_invariants();
        }
    }
}

const FIRST: PaneId = PaneId::Plugin(PluginId::new(40));
const SECOND: PaneId = PaneId::Plugin(PluginId::new(41));

/// A tiled pane of the first tab with two loaded pane tabs, `FIRST` and `SECOND`, and the second
/// of them displayed.
fn open_pane_tabs(screen: &mut Screen) -> yinz_types::pane_tabs::PaneTabsId {
    use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabsLayout};
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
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
                configuration: Default::default(),
            })
            .to_vec(),
    };
    let id = tab.mount_pane_tabs(FIRST, layout, 0, CLIENT).unwrap().id;
    tab.select_pane_tab(id, 1, CLIENT).unwrap();
    let run = yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "yinz:fixture-plugin-for-tests",
        &None,
        None,
        None,
    )
    .unwrap();
    tab.pane_tab_loaded(id, 1, 1, Ok((PluginId::new(41), run)))
        .unwrap();
    assert_eq!(tab.pane_tabs_info(id).unwrap().pane_id, SECOND);
    id
}

/// The tab used to learn about the hidden pane tabs of a pane that was moved into a slot only
/// when it rendered.
#[test]
fn an_existing_pane_that_is_moved_into_a_slot_keeps_its_pane_tabs() {
    for suppress in [false, true] {
        for from_another_tab in [false, true] {
            let (mut screen, captured) = two_tabs();
            let id = open_pane_tabs(&mut screen);
            let (target, tab_id) = if from_another_tab {
                (terminal(2), OTHER_TAB)
            } else {
                (terminal(1), TAB)
            };
            screen
                .replace_pane_with_existing_pane(target, SECOND, suppress, None)
                .unwrap();
            let what = format!("suppress={suppress} from_another_tab={from_another_tab}");
            let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
            assert!(tab.pane_tabs_info(id).is_some(), "{what}");
            assert!(tab.has_pane_with_pid(&FIRST), "{what}");
            tab.select_pane_tab(id, 0, CLIENT).unwrap();
            assert!(tab.has_non_suppressed_pane_with_pid(&FIRST), "{what}");
            tab.assert_invariants();
            closed_by_pty(&captured);
            screen.close_pane_explicitly(FIRST, None);
            let mut ended = closed_by_pty(&captured);
            ended.sort_unstable();
            assert_eq!(ended, [FIRST, SECOND], "{what}");
            assert!(screen.tab_containing_pane(SECOND).is_none(), "{what}");
        }
    }
}

#[test]
fn a_tabbed_stand_in_that_leaves_its_tab_takes_its_pane_tabs_and_gives_the_slot_back() {
    for suppress in [false, true] {
        for displayed in [FIRST, SECOND] {
            let (mut screen, _captured) = two_tabs();
            let id = open_pane_tabs(&mut screen);
            cover(&mut screen, AGENT, GATE, ReplacedPane::Suppress);
            screen
                .replace_pane_with_existing_pane(GATE, SECOND, false, None)
                .unwrap();
            let tab = screen.core.tabs.get_mut(&TAB).unwrap();
            if displayed == FIRST {
                tab.select_pane_tab(id, 0, CLIENT).unwrap();
            }
            assert_eq!(tab.stands_in_for_a_pane(displayed), Some(AGENT));
            leave(&mut screen, displayed, Leaves::IntoSlot { suppress });
            let tab = &screen.core.tabs[&TAB];
            assert!(tab.has_non_suppressed_pane_with_pid(&AGENT));
            assert_eq!(tab.get_all_pane_ids(), [AGENT]);
            tab.assert_invariants();
            let tab = &screen.core.tabs[&OTHER_TAB];
            assert_eq!(tab.pane_tabs_info(id).unwrap().pane_id, displayed);
            assert!([FIRST, SECOND].iter().all(|id| tab.has_pane_with_pid(id)));
            tab.assert_invariants();
        }
    }
}

#[test]
fn the_only_tab_stays_while_a_shell_waits_behind_its_last_visible_pane() {
    let last = terminal(5);
    for lent in [false, true] {
        for explicit in [false, true] {
            let (mut screen, captured) = screen();
            let how = if lent {
                ReplacedPane::Lend
            } else {
                ReplacedPane::Suppress
            };
            cover(&mut screen, AGENT, HOOK, how);
            cover(&mut screen, HOOK, GATE, ReplacedPane::Suppress);
            cover(&mut screen, GATE, last, ReplacedPane::Close);
            closed_by_pty(&captured);
            if explicit {
                screen.close_pane_explicitly(last, None);
            } else {
                // The front exits, and then what comes back for it.
                let tab = screen.core.tabs.get_mut(&TAB).unwrap();
                for id in [last, HOOK] {
                    assert!(tab.has_non_suppressed_pane_with_pid(&id));
                    tab.close_pane(id, false, Some(0));
                }
            }
            screen.settle_tabs().unwrap();
            let stays = lent || !explicit;
            assert_eq!(screen.core.tabs.len(), usize::from(stays));
            assert_eq!(suppressed(&screen, AGENT), stays.then_some(false));
            assert_eq!(closed_by_pty(&captured).contains(&AGENT), !stays);
        }
    }
}

#[test]
fn the_only_tab_stays_when_a_lender_takes_the_place_of_its_multipane() {
    use yinz_types::multipane::{MultipaneDirection, MultipaneOperation, MultipaneSplit};
    let sibling = terminal(23);
    for (replaced, close, stays) in [
        (ReplacedPane::Lend, GATE, true),
        (ReplacedPane::Lend, sibling, true),
        (ReplacedPane::Suppress, GATE, false),
        (ReplacedPane::Suppress, sibling, false),
    ] {
        let (mut screen, _captured) = screen();
        screen
            .core
            .tabs
            .get_mut(&TAB)
            .unwrap()
            .vertical_split(sibling, None, None, CLIENT, None, None)
            .unwrap();
        screen
            .multipane_command(
                MultipaneOperation::Create {
                    children: [AGENT, sibling],
                    split: MultipaneSplit {
                        direction: MultipaneDirection::LeftRight,
                        ratio: 5000,
                    },
                    placement: OverlayPlacement::dismissible(None),
                    focus: Some(0),
                    min_cells: 0,
                },
                CLIENT,
            )
            .unwrap();
        cover(&mut screen, AGENT, GATE, replaced);
        screen.close_pane_explicitly(close, None);
        screen.settle_tabs().unwrap();
        let what = format!("{replaced:?}, close {close}");
        assert_eq!(screen.core.tabs.len(), usize::from(stays), "{what}");
        assert_eq!(suppressed(&screen, AGENT), stays.then_some(false), "{what}");
        if stays {
            assert_eq!(screen.active_pane_id(CLIENT), Some(AGENT), "{what}");
            screen.core.tabs[&TAB].assert_invariants();
        }
    }
}
