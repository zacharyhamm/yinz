//! Agent placement and lifecycle in tabs.

use super::*;
use crate::route::NotificationEnd;
use crate::screen::thread_main::PendingEvents;
use std::collections::BTreeMap;
use yinz_types::geometry::{Resize, ResizeStrategy};
use yinz_types::internal_ids::TabId;
use yinz_types::internal_ids::TabPosition;
use {yinz_types::data::OriginatingPlugin, yinz_types::data::AGENT_PANE_CONTEXT};

const SURFACE: Size = Size { cols: 80, rows: 20 };
const CLIENT: ClientId = crate::ClientId::new(1);

fn run(command: &str) -> Run {
    Run::Command(RunCommand {
        command: PathBuf::from(command),
        ..Default::default()
    })
}

/// A command a plugin opened as an agent pane, whatever the program is called.
fn marked_run(command: &str) -> Run {
    Run::Command(RunCommand {
        command: PathBuf::from(command),
        originating_plugin: Some(OriginatingPlugin::new(
            yinz_types::internal_ids::PluginId::new(2),
            crate::ClientId::new(1),
            BTreeMap::from([(AGENT_PANE_CONTEXT.to_owned(), "true".to_owned())]),
        )),
        ..Default::default()
    })
}

fn tiled() -> NewPanePlacement {
    NewPanePlacement::Tiled {
        direction: None,
        borderless: None,
    }
}

fn small_screen() -> Screen {
    create_new_screen(SURFACE, false, false)
}

/// A tab holding `count` tiled panes, numbered from `first_pid`.
fn tab_with_panes(screen: &mut Screen, tab_id: TabId, first_pid: u32, count: u32) {
    new_tab(screen, first_pid, tab_id);
    for pid in first_pid + 1..first_pid + count {
        add_pane_to_tab(
            screen,
            tab_id,
            PaneId::Terminal(crate::TerminalId::new(pid)),
            false,
        );
    }
}

pub(super) fn plugin_capture(screen: &mut Screen) -> Receiver<(PluginInstruction, ErrorContext)> {
    let (to_plugin, plugin_receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    plugin_receiver
}

/// Every `NewTab` the plugin thread was asked for: its tab id, whether the client follows, and
/// the run instructions its layout is told to leave alone.
pub(super) fn new_tabs_asked_for(
    receiver: &Receiver<(PluginInstruction, ErrorContext)>,
) -> Vec<(TabId, bool, Vec<Option<Run>>)> {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::NewTab(_, _, Some(layout), _, tab_id, _, _, focus, _, _) => {
                Some((tab_id, focus, layout.run_instructions_to_ignore))
            },
            _ => None,
        })
        .collect()
}

#[test]
fn a_failed_layout_override_preserves_pending_state_for_caller_cleanup() {
    use yinz_types::geometry::SplitSize;

    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    screen
        .new_tab(TabId::new(1), (vec![], vec![]), None, Some(CLIENT))
        .expect("TEST");
    assert!(screen.has_pending_tabs());

    let layout = TiledPaneLayout {
        children_split_direction: SplitDirection::Horizontal,
        children: vec![TiledPaneLayout {
            split_size: Some(SplitSize::Fixed(SURFACE.rows + 1)),
            ..Default::default()
        }],
        ..Default::default()
    };
    // Fixed sizes fail even on the layout applier's retry ignoring percentages.
    for ignore_percentages in [false, true] {
        assert!(layout
            .position_panes_in_space(&(&SURFACE).into(), None, ignore_percentages, true)
            .is_err());
    }

    let tab = screen.core.tabs.get_mut(&TabId::new(1)).expect("TEST");
    assert!(tab.is_pending());
    tab.override_layout(
        layout,
        vec![],
        None,
        None,
        vec![],
        vec![],
        HashMap::new(),
        false,
        false,
        CLIENT,
        None,
    )
    .expect_err("the screen must receive the failure to report it and clean up spawned panes");
    assert!(tab.is_pending(), "rejected layouts leave the tab unchanged");
    assert!(
        screen.has_pending_tabs(),
        "the screen still owns settlement"
    );
}

fn place_reserved_agent(
    screen: &mut Screen,
    pid: u32,
    destination: yinz_bus::route::AgentTabPlacement,
) -> tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut completion = NotificationEnd::new(tx);
    completion.wait_for_agent_start = true;
    completion.created_tab_id = destination.created.then_some(destination.tab_id);
    let tab_id = destination.tab_id;
    completion.agent_tab = Some(destination);
    screen
        .place_new_pane(
            NewPaneRequest {
                invoked_with: Some(run("claude")),
                new_pane_placement: tiled(),
                completion_tx: Some(completion),
                ..new_pane_request(
                    PaneId::Terminal(crate::TerminalId::new(pid)),
                    ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
                )
            },
            &mut Default::default(),
        )
        .unwrap();
    rx
}

#[test]
fn explicit_agent_tab_survives_reordering_but_not_close_and_id_reuse() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    tab_with_panes(&mut screen, TabId::new(1), 10, 4);
    let first = screen
        .resolve_agent_tab(AgentPlacement::Tab(TabId::new(1)), None, CLIENT)
        .unwrap();
    let delayed = first.clone();
    screen
        .core
        .tabs
        .get_mut(&TabId::new(1))
        .unwrap()
        .set_position(TabPosition::new(0));
    let result = place_reserved_agent(&mut screen, 20, first)
        .blocking_recv()
        .unwrap();
    assert_eq!(result.affected_tab_id, Some(TabId::new(1)));
    assert!(result.error_message.is_none());
    assert!(result.created_tab_id.is_none());
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    assert_eq!(screen.get_new_tab_id(), TabId::new(1));
    tab_with_panes(&mut screen, TabId::new(1), 30, 1);
    let result = place_reserved_agent(&mut screen, 21, delayed)
        .blocking_recv()
        .unwrap();
    assert!(result.error_message.unwrap().contains("closed"));
    assert!(result.affected_tab_id.is_none());
    assert!(!screen
        .core
        .tabs
        .values()
        .any(|tab| tab.has_pane_with_pid(&PaneId::Terminal(crate::TerminalId::new(21)))));
    assert!(screen
        .resolve_agent_tab(AgentPlacement::Tab(TabId::new(99)), None, CLIENT)
        .is_err());
}

#[test]
fn web_agent_tabs_use_the_requested_group_or_the_acting_clients_group() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};

    let mut screen = small_screen();
    let plugins = plugin_capture(&mut screen);
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    tab_with_panes(&mut screen, TabId::new(1), 2, 1);
    let selected = screen.next_group_id().unwrap();
    screen.start_tab_group(selected, TabId::new(0), None);
    let active = screen.group_for_client(Some(CLIENT));
    assert_ne!(active, selected);
    let focus = screen.core.active_tab_ids.clone();
    for (placement, group) in [
        (AgentPlacement::NewTabInGroup(selected), selected),
        (AgentPlacement::NewTabInGroup(selected), selected),
        (AgentPlacement::NewTab(None), active),
    ] {
        let gate = LaunchGate::new("test.web".into(), false);
        let destination = screen
            .resolve_launch_tab(placement, None, CLIENT, None, &gate)
            .unwrap();
        assert!(destination.created);
        assert_eq!(screen.core.tab_group_ids[&destination.tab_id], group);
    }
    let gate = LaunchGate::new("test.stale".into(), false);
    assert!(screen
        .resolve_launch_tab(
            AgentPlacement::NewTabInGroup(selected + 1),
            None,
            CLIENT,
            None,
            &gate
        )
        .is_err());
    assert_eq!(
        gate.snapshot().revoked,
        Some(LaunchReason::RequestedGroupClosed)
    );
    assert_eq!(new_tabs_asked_for(&plugins).len(), 3);
    assert_eq!(screen.core.tabs.len(), 5);
    assert_eq!(screen.core.active_tab_ids, focus);
}

#[test]
fn new_agent_group_is_reserved_with_its_tab_and_removed_if_launch_fails() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};

    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let plugins = plugin_capture(&mut screen);
    let focus = screen.core.active_tab_ids.clone();
    let group = screen.next_group_id().unwrap();
    let gate = LaunchGate::new("palette".into(), false);
    let target = screen
        .resolve_launch_tab(AgentPlacement::NewTabGroup, None, CLIENT, None, &gate)
        .unwrap();
    assert_eq!(screen.group_tabs(group), [target.tab_id]);
    assert_eq!(screen.core.active_tab_ids, focus);
    screen
        .core
        .tabs
        .get_mut(&target.tab_id)
        .unwrap()
        .finish_pending_layout();
    assert!(screen.cleanup_agent_tab(&target));
    assert!(!screen.core.tab_groups.contains_key(&group));

    screen.core.default_mode_info.tab_groups = Some(false);
    let gate = LaunchGate::new("disabled".into(), false);
    assert!(screen
        .resolve_launch_tab(AgentPlacement::NewTabGroup, None, CLIENT, None, &gate)
        .is_err());
    assert_eq!(gate.snapshot().revoked, Some(LaunchReason::InvalidRequest));
    assert_eq!(new_tabs_asked_for(&plugins).len(), 1);
}

#[test]
fn web_agent_layout_does_not_register_client_before_initial_layout_lands() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::control::AgentPlacement;

    let mut screen = small_screen();
    let _plugins = plugin_capture(&mut screen);
    screen.core.bus.senders.session.register_attachment(CLIENT);
    let initial = TabId::new(0);
    screen
        .new_tab(initial, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    let group = screen.core.tab_group_ids[&initial];
    for placement in [
        AgentPlacement::NewTab(None),
        AgentPlacement::NewTabInGroup(group),
    ] {
        let gate = LaunchGate::new("test.web".into(), false);
        let target = screen
            .resolve_launch_tab(placement, None, CLIENT, None, &gate)
            .unwrap();
        screen
            .land_layout(
                TiledPaneLayout::default(),
                vec![],
                vec![],
                vec![],
                vec![],
                HashMap::new(),
                target.tab_id,
                false,
                CLIENT,
                Some(NotificationEnd::for_agent_layout(target.clone())),
                None,
                &mut Default::default(),
            )
            .unwrap();
        assert!(!screen.core.tabs[&target.tab_id].is_pending());
        assert!(screen.core.tabs[&target.tab_id].has_no_connected_clients());
        assert!(!screen.core.connected_clients.borrow().contains(&CLIENT));
        assert!(!screen.core.active_tab_ids.contains_key(&CLIENT));
    }
}

#[test]
fn web_agent_launch_requires_a_group_member_that_is_not_closing() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};

    let mut screen = small_screen();
    let plugins = plugin_capture(&mut screen);
    let closing = TabId::new(0);
    let pending = TabId::new(1);
    tab_with_panes(&mut screen, closing, 1, 1);
    screen
        .new_tab(pending, (vec![], vec![]), None, None)
        .unwrap();
    let group = screen.core.tab_group_ids[&closing];
    let other_group = screen.next_group_id().unwrap();
    screen.start_tab_group(other_group, pending, None);
    screen.close_tab_by_id(closing).unwrap();
    assert!(screen.core.deferred_tab_closes.contains(&closing));
    let gate = LaunchGate::new("test.closing".into(), false);
    assert!(screen
        .resolve_launch_tab(
            AgentPlacement::NewTabInGroup(group),
            None,
            CLIENT,
            None,
            &gate
        )
        .is_err());
    assert_eq!(
        gate.snapshot().revoked,
        Some(LaunchReason::RequestedGroupClosed)
    );
    assert!(new_tabs_asked_for(&plugins).is_empty());

    // A pending member in the same group is a valid destination.
    screen.core.tab_group_ids.insert(pending, group);
    let gate = LaunchGate::new("test.surviving".into(), false);
    assert!(screen
        .resolve_launch_tab(
            AgentPlacement::NewTabInGroup(group),
            None,
            CLIENT,
            None,
            &gate
        )
        .is_ok());
}

#[test]
fn new_agent_tab_completion_waits_for_layout_and_does_not_change_focus() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let _plugins = plugin_capture(&mut screen);
    let focus = screen.core.active_tab_ids.clone();
    let target = screen
        .resolve_agent_tab(
            AgentPlacement::NewTab(Some("review".into())),
            Some(run("claude")),
            CLIENT,
        )
        .unwrap();
    let tab_id = target.tab_id;
    assert_eq!(screen.core.tabs[&tab_id].name(), "review");
    let mut completion = place_reserved_agent(&mut screen, 20, target.clone());
    assert!(matches!(
        completion.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert!(
        !screen.cleanup_agent_tab(&target),
        "pending work prevents cleanup"
    );
    screen
        .core
        .tabs
        .get_mut(&tab_id)
        .unwrap()
        .finish_pending_layout();
    let result = completion.blocking_recv().unwrap();
    assert!(result.error_message.is_none());
    assert_eq!(result.affected_tab_id, Some(tab_id));
    assert_eq!(result.created_tab_id, Some(tab_id));
    assert_eq!(screen.core.active_tab_ids, focus);
    assert!(
        !screen.cleanup_agent_tab(&target),
        "populated tabs must survive"
    );
}

#[test]
fn launch_transaction_empty_created_tab_cleanup_requires_exclusive_activity() {
    use yinz_types::agent::control::AgentPlacement;
    for shared in [false, true] {
        let mut screen = small_screen();
        tab_with_panes(&mut screen, TabId::new(0), 1, 1);
        let _plugins = plugin_capture(&mut screen);
        let target = screen
            .resolve_agent_tab(AgentPlacement::NewTab(None), None, CLIENT)
            .unwrap();
        screen
            .core
            .tabs
            .get_mut(&target.tab_id)
            .unwrap()
            .finish_pending_layout();
        let result = place_reserved_agent(&mut screen, 20, target.clone())
            .blocking_recv()
            .unwrap();
        assert!(result.error_message.is_none(), "{result:?}");
        let owned = PaneId::Terminal(crate::TerminalId::new(20));
        if shared {
            // Another launch used the tab, even if its own reservation was later released.
            let other = PaneId::Terminal(crate::TerminalId::new(21));
            screen
                .core
                .tabs
                .get_mut(&target.tab_id)
                .unwrap()
                .admit_worker_pane(other, None, None, owned, false)
                .unwrap();
            screen.close_pane_explicitly(other, None);
        }
        screen.close_pane_explicitly(owned, None);
        assert_eq!(screen.cleanup_agent_tab(&target), !shared);
        assert_eq!(screen.core.tabs.contains_key(&target.tab_id), shared);
        if !shared {
            tab_with_panes(&mut screen, target.tab_id, 30, 1);
            assert!(screen.cleanup_agent_tab(&target));
            assert!(
                screen.core.tabs.contains_key(&target.tab_id),
                "idempotent cleanup must preserve a replacement tab"
            );
        }
    }
}

#[test]
fn closing_pending_agent_destination_fails_all_launches_and_cleanup_cannot_delete_replacement() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let _plugins = plugin_capture(&mut screen);
    let target = screen
        .resolve_agent_tab(AgentPlacement::NewTab(None), Some(run("claude")), CLIENT)
        .unwrap();
    let first = place_reserved_agent(&mut screen, 20, target.clone());
    let second = place_reserved_agent(&mut screen, 21, target.clone());
    screen.close_tab_by_id(target.tab_id).unwrap();
    for completion in [first, second] {
        let result = completion.blocking_recv().unwrap();
        assert!(result.error_message.is_some());
        assert!(result.affected_tab_id.is_none());
    }
    tab_with_panes(&mut screen, target.tab_id, 30, 1);
    assert!(
        screen.cleanup_agent_tab(&target),
        "the launch-owned incarnation is already gone"
    );
    assert!(screen.core.tabs.contains_key(&target.tab_id));
}

#[test]
fn only_drained_empty_launch_created_tabs_are_cleaned_up() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let _plugins = plugin_capture(&mut screen);
    let target = screen
        .resolve_agent_tab(AgentPlacement::NewTab(None), None, CLIENT)
        .unwrap();
    assert!(!screen.cleanup_agent_tab(&target));
    screen
        .core
        .tabs
        .get_mut(&target.tab_id)
        .unwrap()
        .finish_pending_layout();
    assert!(screen.cleanup_agent_tab(&target));
    assert!(!screen.core.tabs.contains_key(&target.tab_id));
    let existing = screen
        .resolve_agent_tab(AgentPlacement::Tab(TabId::new(0)), None, CLIENT)
        .unwrap();
    assert!(!screen.cleanup_agent_tab(&existing));
}

#[test]
fn late_agent_layout_cannot_land_in_recreated_tab() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let _plugins = plugin_capture(&mut screen);
    let target = screen
        .resolve_agent_tab(AgentPlacement::NewTab(None), Some(run("claude")), CLIENT)
        .unwrap();
    screen.close_tab_by_id(target.tab_id).unwrap();
    tab_with_panes(&mut screen, target.tab_id, 30, 1);
    let before = screen.core.tabs[&target.tab_id].get_all_pane_ids();
    screen
        .land_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(crate::TerminalId::new(40), None)],
            vec![],
            vec![],
            HashMap::new(),
            target.tab_id,
            false,
            CLIENT,
            Some(NotificationEnd::for_agent_layout(target)),
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.tabs[&TabId::new(1)].get_all_pane_ids(), before);
}

#[test]
fn failed_pending_agent_layout_reports_failure_without_deleting_the_pane() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let _plugins = plugin_capture(&mut screen);
    let target = screen
        .resolve_agent_tab(AgentPlacement::NewTab(None), Some(run("claude")), CLIENT)
        .unwrap();
    let completion = place_reserved_agent(&mut screen, 20, target.clone());
    screen.recover_pending_tab(target.tab_id, None).unwrap();
    let result = completion.blocking_recv().unwrap();
    assert!(result.error_message.unwrap().contains("layout failed"));
    assert!(result.affected_tab_id.is_none());
    assert!(screen.core.tabs[&target.tab_id]
        .has_pane_with_pid(&PaneId::Terminal(crate::TerminalId::new(20))));
    assert!(!screen.cleanup_agent_tab(&target));
}

#[test]
fn empty_new_agent_tab_survives_layout_before_delayed_startup() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let _plugins = plugin_capture(&mut screen);
    let target = screen
        .resolve_agent_tab(
            AgentPlacement::NewTab(Some("review".into())),
            Some(run("claude")),
            CLIENT,
        )
        .unwrap();
    screen
        .land_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![],
            vec![],
            vec![],
            HashMap::new(),
            target.tab_id,
            false,
            CLIENT,
            Some(NotificationEnd::for_agent_layout(target.clone())),
            None,
            &mut Default::default(),
        )
        .unwrap();
    screen.settle_tabs().unwrap();
    assert!(screen.core.tabs.contains_key(&target.tab_id));
    let result = place_reserved_agent(&mut screen, 20, target.clone())
        .blocking_recv()
        .unwrap();
    assert!(result.error_message.is_none(), "{result:?}");
    assert_eq!(result.affected_tab_id, Some(target.tab_id));
    assert_eq!(screen.core.tabs[&target.tab_id].name(), "review");
    assert!(screen.core.tabs[&target.tab_id].is_user_named());
}

#[test]
fn a_deferred_tab_close_already_rejects_agent_arrivals() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = small_screen();
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let target = screen
        .resolve_agent_tab(AgentPlacement::Tab(TabId::new(0)), None, CLIENT)
        .unwrap();
    screen
        .new_tab(TabId::new(1), (vec![], vec![]), None, None)
        .unwrap();
    screen.close_tab_by_id(TabId::new(0)).unwrap();
    assert!(
        screen.core.tabs.contains_key(&TabId::new(0)),
        "close waits for the other pending layout"
    );
    assert!(screen
        .resolve_agent_tab(AgentPlacement::Tab(TabId::new(0)), None, CLIENT)
        .is_err());
    let result = place_reserved_agent(&mut screen, 20, target)
        .blocking_recv()
        .unwrap();
    assert!(result.error_message.unwrap().contains("closed"));
    assert!(result.affected_tab_id.is_none());
}

#[test]
fn suppressed_launch_resolution_prefers_the_originating_plugins_current_tab() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};

    let mut screen = small_screen();
    let _plugins = plugin_capture(&mut screen);
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let plugin = PaneId::Plugin(yinz_types::internal_ids::PluginId::new(42));
    add_pane_to_tab(&mut screen, TabId::new(0), plugin, false);
    tab_with_panes(&mut screen, TabId::new(1), 10, 1);
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    let focus = screen.core.active_tab_ids.clone();

    for (originating_pane, requested, expected) in [
        (Some(plugin), None, TabId::new(0)),
        (None, None, TabId::new(1)),
        (
            Some(PaneId::Plugin(yinz_types::internal_ids::PluginId::new(999))),
            None,
            TabId::new(1),
        ),
        (Some(plugin), Some(TabId::new(1)), TabId::new(1)),
        (None, Some(TabId::new(0)), TabId::new(0)),
    ] {
        let gate = LaunchGate::new("test.suppressed".into(), true);
        let destination = screen
            .resolve_launch_tab(
                AgentPlacement::Suppressed(requested),
                None,
                CLIENT,
                originating_pane,
                &gate,
            )
            .unwrap();
        assert_eq!(destination.tab_id, expected);
        assert_eq!(gate.snapshot().destination.unwrap().tab_id, expected);
        assert!(!destination.created);
        assert_eq!(screen.core.active_tab_ids, focus);
    }

    // Resolving a supplied tab still validates it instead of choosing the plugin's tab.
    let gate = LaunchGate::new("test.suppressed.missing".into(), true);
    assert!(screen
        .resolve_launch_tab(
            AgentPlacement::Suppressed(Some(TabId::new(99))),
            None,
            CLIENT,
            Some(plugin),
            &gate,
        )
        .is_err());
    assert_eq!(
        gate.snapshot().revoked,
        Some(LaunchReason::DestinationClosed)
    );
    assert!(gate.snapshot().destination.is_none());

    // A present origin whose tab is closing must fail, even with another active client tab.
    screen.core.deferred_tab_closes.insert(TabId::new(0));
    let gate = LaunchGate::new("test.suppressed.closing".into(), true);
    assert!(screen
        .resolve_launch_tab(
            AgentPlacement::Suppressed(None),
            None,
            CLIENT,
            Some(plugin),
            &gate,
        )
        .is_err());
    assert_eq!(
        gate.snapshot().revoked,
        Some(LaunchReason::DestinationClosed)
    );
    assert!(gate.snapshot().destination.is_none());
}

#[test]
fn suppressed_agent_launch_completes_in_the_reserved_tab_without_layout_or_focus_changes() {
    use yinz_types::agent::control::AgentPlacement;
    for requested in [None, Some(TabId::new(0)), Some(TabId::new(1))] {
        let mut screen = small_screen();
        tab_with_panes(&mut screen, TabId::new(0), 1, 4);
        tab_with_panes(&mut screen, TabId::new(1), 10, 1);
        let active_tabs = screen.core.active_tab_ids.clone();
        let destination = screen
            .resolve_agent_tab(AgentPlacement::Suppressed(requested), None, CLIENT)
            .unwrap();
        let tab_id = destination.tab_id;
        assert_eq!(tab_id, requested.unwrap_or(active_tabs[&CLIENT]));
        let tab = &screen.core.tabs[&tab_id];
        let focus = tab.get_active_pane_id(CLIENT);
        let geometry: Vec<_> = tab
            .get_all_pane_ids()
            .into_iter()
            .map(|id| (id, tab.get_pane_with_id(id).unwrap().current_geom()))
            .collect();
        let pane = PaneId::Terminal(crate::TerminalId::new(20));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.wait_for_agent_start = true;
        completion.agent_tab = Some(destination);
        screen
            .place_new_pane(
                NewPaneRequest {
                    invoked_with: Some(run("claude")),
                    new_pane_placement: tiled(),
                    start_suppressed: true,
                    completion_tx: Some(completion),
                    ..new_pane_request(pane, ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id))
                },
                &mut Default::default(),
            )
            .unwrap();
        let result = rx.blocking_recv().unwrap();
        assert_eq!(result.affected_pane_id, Some(pane));
        assert_eq!(result.affected_tab_id, Some(tab_id));
        assert!(result.error_message.is_none());
        assert!(result.created_tab_id.is_none());
        assert_eq!(screen.core.tabs.len(), 2);
        assert_eq!(screen.core.active_tab_ids, active_tabs);
        let tab = &screen.core.tabs[&tab_id];
        assert!(tab.get_pane_info(pane).unwrap().focus.is_suppressed);
        assert_eq!(tab.get_active_pane_id(CLIENT), focus);
        for (id, geom) in geometry {
            assert_eq!(tab.get_pane_with_id(id).unwrap().current_geom(), geom);
        }
    }
}

// A tab opened for an agent pane with the shipped default layout: the pane arrives after the
// layout lands (a managed launch is queued while its tab is pending), and must take the content
// slot between the tab bar and the status bar whenever it arrives relative to the UI plugins
// loading.

const TAB_BAR: PaneId = PaneId::Plugin(yinz_types::internal_ids::PluginId::new(1));
const STATUS_BAR: PaneId = PaneId::Plugin(yinz_types::internal_ids::PluginId::new(2));

/// The shipped default layout and swap layouts, with the plugin aliases resolved as the default
/// config resolves them: the tab bar is the builtin one, whose height follows the tab groups.
fn shipped_default_layout() -> Layout {
    let resolve = |kdl: &[u8]| {
        String::from_utf8(kdl.to_vec())
            .unwrap()
            .replace(r#"location="tab-bar""#, r#"location="yinz:tab-bar""#)
            .replace(r#"location="status-bar""#, r#"location="yinz:status-bar""#)
    };
    let layout = resolve(yinz_config::assets::DEFAULT_LAYOUT);
    let swap = resolve(yinz_config::assets::DEFAULT_SWAP_LAYOUT);
    let layout = yinz_config::kdl::layout::from_kdl(
        &layout,
        Some("default.kdl".into()),
        Some(("default.swap.kdl", &swap)),
        None,
    )
    .unwrap();
    assert!(layout
        .swap_tiled_layouts
        .iter()
        .any(|(_, name)| name.as_deref() == Some("vertical")));
    layout
}

fn ui_plugin_ids() -> yinz_bus::plugins::LayoutPlugins {
    [("yinz:tab-bar", 1), ("yinz:status-bar", 2)]
        .into_iter()
        .map(|(url, id)| {
            let run =
                yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, None)
                    .unwrap();
            (
                run,
                vec![(yinz_types::internal_ids::PluginId::new(id), CLIENT)],
            )
        })
        .collect()
}

fn screen_with_default_layout() -> Screen {
    let mut screen = small_screen();
    screen.core.default_layout = Box::new(shipped_default_layout());
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    screen
}

/// A `NewTab` the plugin thread was asked for, as it is handed back to land.
struct AskedLayout {
    tab_id: TabId,
    layout: TiledPaneLayout,
    floating: Vec<FloatingPaneLayout>,
    focus: bool,
    completion: Option<NotificationEnd>,
}

fn layouts_asked_for(receiver: &Receiver<(PluginInstruction, ErrorContext)>) -> Vec<AskedLayout> {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::NewTab(
                _,
                _,
                Some(layout),
                floating,
                tab_id,
                _,
                _,
                focus,
                _,
                completion,
            ) => Some(AskedLayout {
                tab_id,
                layout,
                floating: floating.unwrap_or_default(),
                focus,
                completion,
            }),
            _ => None,
        })
        .collect()
}

fn land_asked_layout(screen: &mut Screen, asked: AskedLayout, pending: &mut PendingEvents) {
    screen
        .land_layout(
            asked.layout,
            asked.floating,
            vec![],
            vec![],
            vec![],
            ui_plugin_ids(),
            asked.tab_id,
            asked.focus,
            CLIENT,
            asked.completion,
            None,
            pending,
        )
        .unwrap();
}

/// Places an agent pane as the launcher sends it: a managed launch with a real gate.
fn place_managed_agent(
    screen: &mut Screen,
    pid: u32,
    target: ClientTabIndexOrPaneId,
    destination: Option<yinz_bus::route::AgentTabPlacement>,
    pending: &mut PendingEvents,
) -> (
    tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>,
    Arc<yinz_bus::agent_launch::LaunchGate>,
) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut completion = NotificationEnd::new(tx);
    completion.wait_for_agent_start = true;
    completion.created_tab_id = destination
        .as_ref()
        .filter(|destination| destination.created)
        .map(|destination| destination.tab_id);
    completion.agent_tab = destination;
    let gate = Arc::new(yinz_bus::agent_launch::LaunchGate::new(
        format!("test.default-layout.{pid}"),
        false,
    ));
    completion.launch = Some(gate.clone());
    screen
        .place_new_pane(
            NewPaneRequest {
                invoked_with: Some(run("claude")),
                new_pane_placement: tiled(),
                completion_tx: Some(completion),
                ..new_pane_request(PaneId::Terminal(crate::TerminalId::new(pid)), target)
            },
            pending,
        )
        .unwrap();
    (rx, gate)
}

/// As the screen's reflow lays a tab out for its viewers.
fn resize_tab(screen: &mut Screen, tab_id: TabId, rows: usize) {
    screen
        .core
        .tabs
        .get_mut(&tab_id)
        .unwrap()
        .resize_whole_tab_to(Size {
            cols: SURFACE.cols,
            rows,
        })
        .unwrap();
}

fn load_ui_plugins(screen: &mut Screen, tab_id: TabId) {
    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    tab.set_pane_selectable(TAB_BAR, false);
    tab.set_pane_selectable(STATUS_BAR, false);
}

fn assert_agent_fills_default_layout(
    screen: &Screen,
    tab_id: TabId,
    pid: u32,
    rows: usize,
    completion: tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>,
    gate: &yinz_bus::agent_launch::LaunchGate,
    case: &str,
) {
    let pane = PaneId::Terminal(crate::TerminalId::new(pid));
    let result = completion.blocking_recv().unwrap();
    assert!(result.error_message.is_none(), "{case}: {result:?}");
    assert_eq!(result.affected_tab_id, Some(tab_id), "{case}");
    let snapshot = gate.snapshot();
    assert_eq!(snapshot.revoked, None, "{case}");
    assert_eq!(snapshot.slot.map(|slot| slot.pane_id), Some(pane), "{case}");
    assert_pane_fills_default_layout(screen, tab_id, pane, rows, case);
}

fn assert_pane_fills_default_layout(
    screen: &Screen,
    tab_id: TabId,
    pane: PaneId,
    rows: usize,
    case: &str,
) {
    let tab = &screen.core.tabs[&tab_id];
    let geom = |id: PaneId| {
        let geom = tab.get_pane_with_id(id).unwrap().position_and_size();
        (geom.x, geom.y, geom.cols.as_usize(), geom.rows.as_usize())
    };
    let cols = SURFACE.cols;
    assert!(tab.get_pane_with_id(TAB_BAR).unwrap().is_builtin_tab_bar());
    assert_eq!(geom(TAB_BAR), (0, 0, cols, 1), "{case}: tab bar");
    assert_eq!(geom(pane), (0, 1, cols, rows - 2), "{case}: pane");
    assert_eq!(
        geom(STATUS_BAR),
        (0, rows - 1, cols, 1),
        "{case}: status bar"
    );
    let viewport = tab.get_viewport();
    assert_eq!(
        (viewport.x, viewport.y, viewport.cols, viewport.rows),
        (0, 1, cols, rows - 2),
        "{case}: viewport"
    );
    assert!(tab.get_tiled_pane_ids().contains(&pane), "{case}: tiled");
    assert_eq!(tab.get_suppressed_panes().count(), 0, "{case}: suppressed");
    assert!(!tab.has_reserved_layout_slot(), "{case}: reservation");
    assert_eq!(
        tab.swap_layout_info(),
        (Some("BASE".into()), false),
        "{case}: swap layout"
    );
}

/// When the managed pane arrives relative to its tab's layout and UI plugins.
#[derive(Clone, Copy, Debug)]
enum Arrival {
    /// Queued while the tab is pending, replayed as the layout lands.
    Queued,
    BeforePluginsLoad,
    AfterPluginsLoad,
    AfterPluginsLoadAndResize,
}

#[test]
fn an_explicit_new_agent_tab_gives_its_pane_the_default_layouts_content_slot() {
    use yinz_types::agent::control::AgentPlacement;
    for arrival in [
        Arrival::Queued,
        Arrival::BeforePluginsLoad,
        Arrival::AfterPluginsLoad,
        Arrival::AfterPluginsLoadAndResize,
    ] {
        let case = format!("{arrival:?}");
        let mut screen = screen_with_default_layout();
        let plugins = plugin_capture(&mut screen);
        let target = screen
            .resolve_agent_tab(AgentPlacement::NewTab(None), None, CLIENT)
            .unwrap();
        let tab_id = target.tab_id;
        let mut asked = layouts_asked_for(&plugins);
        assert_eq!(asked.len(), 1, "{case}");
        let asked = asked.remove(0);
        assert_eq!(asked.tab_id, tab_id, "{case}");
        assert_eq!(
            asked.layout.run_instructions_to_ignore,
            vec![None],
            "{case}"
        );

        let mut pending = PendingEvents::default();
        let target_tab = ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id);
        let mut rows = SURFACE.rows;
        let (completion, gate) = if let Arrival::Queued = arrival {
            let (mut completion, gate) =
                place_managed_agent(&mut screen, 20, target_tab, Some(target), &mut pending);
            assert_eq!(pending.waiting_for_tab.len(), 1, "{case}: queued");
            assert!(matches!(
                completion.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            land_asked_layout(&mut screen, asked, &mut pending);
            assert!(pending.waiting_for_tab.is_empty(), "{case}: replayed");
            load_ui_plugins(&mut screen, tab_id);
            (completion, gate)
        } else {
            land_asked_layout(&mut screen, asked, &mut pending);
            assert!(
                screen.core.tabs[&tab_id].has_reserved_layout_slot(),
                "{case}"
            );
            if !matches!(arrival, Arrival::BeforePluginsLoad) {
                load_ui_plugins(&mut screen, tab_id);
            }
            if let Arrival::AfterPluginsLoadAndResize = arrival {
                rows = 30;
                resize_tab(&mut screen, tab_id, rows);
            }
            let placed =
                place_managed_agent(&mut screen, 20, target_tab, Some(target), &mut pending);
            if let Arrival::BeforePluginsLoad = arrival {
                load_ui_plugins(&mut screen, tab_id);
            }
            placed
        };
        assert_agent_fills_default_layout(&screen, tab_id, 20, rows, completion, &gate, &case);
    }
}

/// `NewPane` for a warped pane usually reaches the screen while the new tab is pending, but the
/// tab's layout can land first. The pane must be visible and focused either way.
#[test]
fn a_pane_warped_to_a_new_tab_fills_the_content_slot_in_either_order() {
    for (layout_first, plugins_first, shell, held) in [
        (false, false, false, false),
        (true, false, false, false),
        (true, true, false, false),
        (false, false, true, false),
        (true, false, true, false),
        (true, true, true, false),
        (false, false, true, true),
        (true, false, true, true),
        (true, true, true, true),
    ] {
        let case = format!(
            "layout_first={layout_first}, plugins_first={plugins_first}, shell={shell}, held={held}"
        );
        let mut screen = screen_with_default_layout();
        let plugins = plugin_capture(&mut screen);
        let command = if shell {
            RunCommand {
                command: screen.core.default_shell.clone(),
                use_terminal_title: true,
                ..Default::default()
            }
        } else {
            RunCommand {
                command: "worker".into(),
                ..Default::default()
            }
        };
        let (invoked_with, placement, target) = adopted_pane_new_pane(
            &mut screen,
            yinz_types::data::WarpPlacement::NewTab,
            CLIENT,
            command.clone(),
        );
        let asked = layouts_asked_for(&plugins).remove(0);
        let tab_id = asked.tab_id;
        assert_eq!(target, ClientTabIndexOrPaneId::TabIndex(tab_id), "{case}");
        let mut pending = PendingEvents::default();
        let pane = PaneId::Terminal(crate::TerminalId::new(50));
        let place = |screen: &mut Screen, pending: &mut PendingEvents| {
            screen
                .place_new_pane(
                    NewPaneRequest {
                        invoked_with,
                        new_pane_placement: placement,
                        ..new_pane_request(pane, target)
                    },
                    pending,
                )
                .unwrap();
            if held {
                // Follows the `NewPane` at once, also into a tab that is still pending.
                assert!(screen.restore_held_pane(
                    pane,
                    &yinz_types::data::HeldTerminal {
                        launch_settings: Default::default(),
                        command,
                        first_run: false,
                        exit_status: Some(0),
                        app: None,
                    },
                ));
            }
        };
        if layout_first {
            land_asked_layout(&mut screen, asked, &mut pending);
            if plugins_first {
                load_ui_plugins(&mut screen, tab_id);
            }
            // As after every instruction: the tab is empty, but not abandoned.
            screen.settle_tabs().unwrap();
            place(&mut screen, &mut pending);
        } else {
            place(&mut screen, &mut pending);
            screen.settle_tabs().unwrap();
            land_asked_layout(&mut screen, asked, &mut pending);
        }
        screen.settle_tabs().unwrap();
        if !plugins_first {
            load_ui_plugins(&mut screen, tab_id);
        }

        assert_pane_fills_default_layout(&screen, tab_id, pane, SURFACE.rows, &case);
        assert_eq!(
            screen.core.active_tab_ids.get(&CLIENT),
            Some(&tab_id),
            "{case}: active tab"
        );
        assert_eq!(
            screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
            Some(pane),
            "{case}: focused pane"
        );
    }
}

/// A layout without bars leaves the new tab with no panes at all until the warped one arrives.
#[test]
fn a_new_tab_without_bars_waits_for_its_warped_pane_and_no_longer() {
    for refused in [false, true] {
        let mut screen = small_screen();
        tab_with_panes(&mut screen, TabId::new(0), 1, 1);
        let plugins = plugin_capture(&mut screen);
        let (invoked_with, placement, target) = adopted_pane_new_pane(
            &mut screen,
            yinz_types::data::WarpPlacement::NewTab,
            CLIENT,
            RunCommand::default(),
        );
        let asked = layouts_asked_for(&plugins).remove(0);
        let tab_id = asked.tab_id;
        let mut pending = PendingEvents::default();
        screen
            .land_layout(
                asked.layout,
                asked.floating,
                vec![],
                vec![],
                vec![],
                Default::default(),
                tab_id,
                asked.focus,
                CLIENT,
                asked.completion,
                None,
                &mut pending,
            )
            .unwrap();
        assert!(screen.core.tabs[&tab_id].get_all_pane_ids().is_empty());
        screen.settle_tabs().unwrap();
        assert!(screen.core.tabs.contains_key(&tab_id), "refused={refused}");

        let pane = PaneId::Terminal(crate::TerminalId::new(50));
        // The arrival ends the wait even when the pane is refused: it names no tab.
        let target = if refused {
            ClientTabIndexOrPaneId::TabIndex(TabId::new(99))
        } else {
            target
        };
        let placed = screen.place_new_pane(
            NewPaneRequest {
                invoked_with,
                new_pane_placement: placement,
                ..new_pane_request(pane, target)
            },
            &mut pending,
        );
        assert_eq!(placed.is_err(), refused);
        screen.settle_tabs().unwrap();
        assert_eq!(screen.core.tabs.contains_key(&tab_id), !refused);
        if !refused {
            assert_eq!(screen.core.tabs[&tab_id].get_tiled_pane_ids(), vec![pane]);
            assert_eq!(
                screen.core.tabs[&tab_id].get_active_pane_id(CLIENT),
                Some(pane)
            );
            assert_eq!(screen.core.active_tab_ids.get(&CLIENT), Some(&tab_id));
        }
    }
}

#[test]
fn only_tabs_that_expect_a_pane_hold_a_layout_slot() {
    use yinz_types::agent::control::AgentPlacement;
    // Opening the tab holds nothing by itself: a web move opens one the same way, but puts its
    // pane there before the layout lands. Launches and warps ask for the slot.
    let mut screen = screen_with_default_layout();
    let plugins = plugin_capture(&mut screen);
    let tab_id = screen
        .new_tab_for_adopted_pane(Some(run("claude")), CLIENT, false, true)
        .unwrap();
    assert!(!screen.core.tabs[&tab_id].agent_layout_slot_expected());
    let asked = layouts_asked_for(&plugins).remove(0);
    land_asked_layout(&mut screen, asked, &mut PendingEvents::default());
    assert!(!screen.core.tabs[&tab_id].has_reserved_layout_slot());

    // A populated ordinary tab admits an agent beside its existing pane.
    let mut screen = screen_with_default_layout();
    let _plugins = plugin_capture(&mut screen);
    let tab_id = screen.get_new_tab_id();
    screen
        .new_tab(tab_id, (vec![], vec![]), None, None)
        .unwrap();
    let (layout, floating) = screen.core.default_layout.new_tab();
    let existing = crate::TerminalId::new(2);
    screen
        .land_layout(
            layout,
            floating,
            vec![(existing, None)],
            vec![],
            vec![],
            ui_plugin_ids(),
            tab_id,
            false,
            CLIENT,
            None,
            None,
            &mut PendingEvents::default(),
        )
        .unwrap();
    load_ui_plugins(&mut screen, tab_id);
    assert!(!screen.core.tabs[&tab_id].has_reserved_layout_slot());
    assert_eq!(screen.core.tabs[&tab_id].tiled_content_pane_count(), 1);
    let destination = screen
        .resolve_agent_tab(AgentPlacement::Tab(tab_id), None, CLIENT)
        .unwrap();
    let (completion, gate) = place_managed_agent(
        &mut screen,
        20,
        ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id),
        Some(destination),
        &mut PendingEvents::default(),
    );
    let result = completion.blocking_recv().unwrap();
    assert!(result.error_message.is_none(), "{result:?}");
    assert!(gate.snapshot().slot.is_some());
    let tab = &screen.core.tabs[&tab_id];
    assert_eq!(tab.tiled_content_pane_count(), 2);
    // This tab was opened without swap layouts, so no layout can hold the agent: worker
    // admission splits the existing pane and leaves the layout to the user.
    assert!(tab.swap_layout_info().1);
    let viewport = tab.get_viewport();
    let agent = tab
        .get_pane_with_id(PaneId::Terminal(crate::TerminalId::new(20)))
        .unwrap()
        .position_and_size();
    let existing = tab
        .get_pane_with_id(PaneId::Terminal(existing))
        .unwrap()
        .position_and_size();
    assert_eq!(agent.y, viewport.y);
    assert_eq!(existing.y, viewport.y);
    assert_eq!(
        agent.cols.as_usize() + existing.cols.as_usize(),
        viewport.cols
    );
}

/// The distinct left edges of a tab's content panes: one per column of a columnar layout.
fn content_columns(screen: &Screen, tab_id: TabId) -> Vec<usize> {
    let tab = &screen.core.tabs[&tab_id];
    let mut columns: Vec<usize> = tab
        .get_tiled_pane_ids()
        .into_iter()
        .filter(|id| *id != TAB_BAR && *id != STATUS_BAR)
        .map(|id| tab.get_pane_with_id(id).unwrap().position_and_size().x)
        .collect();
    columns.sort_unstable();
    columns.dedup();
    columns
}

fn assert_managed_agent_placed(
    completion: tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>,
    gate: &yinz_bus::agent_launch::LaunchGate,
    tab_id: TabId,
    case: &str,
) {
    let result = completion.blocking_recv().unwrap();
    assert!(result.error_message.is_none(), "{case}: {result:?}");
    assert_eq!(result.affected_tab_id, Some(tab_id), "{case}");
    assert_eq!(gate.snapshot().revoked, None, "{case}");
}

#[test]
fn managed_and_direct_agents_restore_the_selected_three_columns_after_resize() {
    use yinz_types::agent::control::AgentPlacement;
    let mut screen = screen_with_default_layout();
    let plugins = plugin_capture(&mut screen);
    let target = screen
        .resolve_agent_tab(AgentPlacement::NewTab(None), None, CLIENT)
        .unwrap();
    let tab_id = target.tab_id;
    let mut pending = PendingEvents::default();
    land_asked_layout(
        &mut screen,
        layouts_asked_for(&plugins).remove(0),
        &mut pending,
    );
    load_ui_plugins(&mut screen, tab_id);
    let to_tab = ClientTabIndexOrPaneId::TabIndexNoFocus(tab_id);
    let (completion, gate) =
        place_managed_agent(&mut screen, 20, to_tab, Some(target.clone()), &mut pending);
    assert_agent_fills_default_layout(
        &screen,
        tab_id,
        20,
        SURFACE.rows,
        completion,
        &gate,
        "first",
    );

    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    for _ in 0..10 {
        if tab.swap_layout_info().0.as_deref() == Some("three-columns") {
            break;
        }
        tab.next_swap_layout().unwrap();
    }
    assert_eq!(
        tab.swap_layout_info(),
        (Some("three-columns".into()), false),
        "the three-columns swap layout became current"
    );
    let later = yinz_bus::route::AgentTabPlacement {
        created: false,
        ..target
    };
    for (pid, columns) in [(21, 2), (22, 3)] {
        let case = format!("agent {pid}");
        let (completion, gate) =
            place_managed_agent(&mut screen, pid, to_tab, Some(later.clone()), &mut pending);
        assert_managed_agent_placed(completion, &gate, tab_id, &case);
        assert_eq!(
            screen.core.tabs[&tab_id].swap_layout_info(),
            (Some("three-columns".into()), false),
            "{case}"
        );
        assert_eq!(content_columns(&screen, tab_id).len(), columns, "{case}");
    }

    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    tab.close_pane(PaneId::Terminal(crate::TerminalId::new(22)), false, None);
    assert_eq!(
        tab.swap_layout_info(),
        (Some("three-columns".into()), false),
        "close"
    );
    assert_eq!(content_columns(&screen, tab_id).len(), 2, "close");

    let tab = screen.core.tabs.get_mut(&tab_id).unwrap();
    tab.resize_pane_with_id(
        ResizeStrategy::new(Resize::Increase, Some(Direction::Right)),
        PaneId::Terminal(crate::TerminalId::new(20)),
    )
    .unwrap();
    assert!(tab.swap_layout_info().1, "resized");
    let direct_agent = PaneId::Terminal(crate::TerminalId::new(23));
    screen
        .place_new_pane(
            NewPaneRequest {
                invoked_with: Some(marked_run("env")),
                new_pane_placement: tiled(),
                ..new_pane_request(
                    direct_agent,
                    ClientTabIndexOrPaneId::PaneId(PaneId::Terminal(crate::TerminalId::new(20))),
                )
            },
            &mut pending,
        )
        .unwrap();
    assert_eq!(screen.tab_id_containing_pane(direct_agent), Some(tab_id));
    assert_eq!(
        screen.core.tabs[&tab_id].swap_layout_info(),
        (Some("three-columns".into()), false)
    );
    assert_eq!(content_columns(&screen, tab_id).len(), 3);
    assert_eq!(
        screen.core.active_tab_ids.get(&CLIENT),
        Some(&TabId::new(0))
    );
}

#[test]
fn controller_ref_placement_rechecks_identity_at_admission_and_claim() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_bus::os_input_output::{TerminalSource, TerminalSourceRef};
    use yinz_types::agent::{control::AgentPlacement, launch::LaunchReason};
    let reference = "123456abcdef";
    for stack in [false, true] {
        for (state, at_claim) in ["moved", "closed", "reused"]
            .into_iter()
            .flat_map(|state| [(state, false), (state, true)])
        {
            let mut screen = small_screen();
            let initial = TabId::new(0);
            let moved = TabId::new(1);
            tab_with_panes(&mut screen, initial, 1, 2);
            tab_with_panes(&mut screen, moved, 10, 1);
            let terminal_id = crate::TerminalId::new(1);
            let controller = PaneId::Terminal(terminal_id);
            let source = Arc::new(Mutex::new(Some(TerminalSource {
                terminal_id,
                reference: TerminalSourceRef::Supervisor(reference.into()),
            })));
            screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
                pane_source: source.clone(),
                ..Default::default()
            }));
            let destination = screen
                .resolve_launch_tab(
                    AgentPlacement::ControllerRef {
                        reference: reference.into(),
                        stack,
                    },
                    None,
                    CLIENT,
                    None,
                    &LaunchGate::new("test".into(), false),
                )
                .unwrap();
            let change_controller = |screen: &mut Screen| match state {
                "moved" => {
                    screen
                        .break_multiple_panes_to_tab_with_id(vec![controller], moved, false, CLIENT)
                        .unwrap();
                },
                "closed" => {
                    screen
                        .core
                        .tabs
                        .get_mut(&initial)
                        .unwrap()
                        .close_pane(controller, false, None);
                },
                _ => {
                    source.lock().unwrap().as_mut().unwrap().reference =
                        TerminalSourceRef::Supervisor("000000000000".into())
                },
            };
            if !at_claim {
                change_controller(&mut screen);
            }
            let (_completion, gate) = place_managed_agent(
                &mut screen,
                20,
                ClientTabIndexOrPaneId::TabIndexNoFocus(initial),
                Some(destination),
                &mut PendingEvents::default(),
            );
            let worker_tab =
                screen.tab_id_containing_pane(PaneId::Terminal(crate::TerminalId::new(20)));
            if at_claim {
                assert_eq!(worker_tab, Some(initial));
                let worker = crate::TerminalId::new(20);
                screen
                    .core
                    .bus
                    .senders
                    .launches
                    .gates
                    .lock()
                    .unwrap()
                    .insert(worker, gate);
                assert!(screen.validate_launch_slot(worker).is_ok());
                change_controller(&mut screen);
                let expected = if state == "moved" {
                    LaunchReason::ControllerMoved
                } else {
                    LaunchReason::ControllerClosed
                };
                assert_eq!(screen.validate_launch_slot(worker).unwrap_err(), expected);
            } else if state == "moved" {
                assert_eq!(worker_tab, Some(moved));
            } else {
                assert_eq!(worker_tab, None);
                assert_eq!(
                    gate.snapshot().revoked,
                    Some(LaunchReason::ControllerClosed)
                );
            }
        }
    }
}

#[test]
fn source_based_launches_follow_the_source_and_clean_up_if_it_disappears() {
    use yinz_bus::os_input_output::{TerminalSource, TerminalSourceRef};

    for managed in [false, true] {
        for source_state in ["live", "moved", "closed", "foreign", "rerun", "missing"] {
            if source_state == "missing" && !managed {
                continue;
            }
            let source_unavailable = !matches!(source_state, "live" | "moved");
            let mut screen = small_screen();
            let source_tab = TabId::new(0);
            let moved_tab = TabId::new(1);
            let active_tab = TabId::new(2);
            tab_with_panes(&mut screen, source_tab, 1, 3);
            tab_with_panes(&mut screen, moved_tab, 10, 1);
            tab_with_panes(&mut screen, active_tab, 11, 1);
            assert_eq!(screen.core.active_tab_ids[&CLIENT], active_tab);
            let terminal_id = crate::TerminalId::new(1);
            let source = PaneId::Terminal(terminal_id);
            let pane_source = Arc::new(Mutex::new(Some(TerminalSource {
                terminal_id,
                reference: TerminalSourceRef::new_opaque(),
            })));
            screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
                pane_source: pane_source.clone(),
                ..Default::default()
            }));
            let mut captured = screen.core.terminal_source(source);
            let target = ClientTabIndexOrPaneId::PaneId(source);
            if source_state == "moved" {
                screen
                    .break_multiple_panes_to_tab_with_id(vec![source], moved_tab, false, CLIENT)
                    .unwrap();
                assert_eq!(screen.tab_id_containing_pane(source), Some(moved_tab));
            }
            if source_state == "closed" {
                screen
                    .core
                    .tabs
                    .get_mut(&source_tab)
                    .unwrap()
                    .close_pane(source, false, None);
                *pane_source.lock().unwrap() = None;
            }
            if source_state == "rerun" {
                pane_source.lock().unwrap().as_mut().unwrap().reference =
                    TerminalSourceRef::new_opaque();
                assert_ne!(screen.core.terminal_source(source), captured);
            }
            if source_state == "foreign" {
                captured.as_mut().unwrap().reference =
                    TerminalSourceRef::Supervisor("012345abcdef".into());
            }
            if source_state == "missing" {
                captured = None;
            }
            let pane_layout = |screen: &Screen| {
                screen
                    .core
                    .tabs
                    .values()
                    .map(|tab| {
                        let mut panes = tab.pane_infos();
                        panes.sort_by_key(|pane| pane.id);
                        panes
                    })
                    .collect::<Vec<_>>()
            };
            let before = pane_layout(&screen);
            let focused_before = screen.get_active_pane_id(&CLIENT);
            let (to_pty, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
            screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
            let (tx, rx) = tokio::sync::oneshot::channel();
            let gate = Arc::new(yinz_bus::agent_launch::LaunchGate::new(
                "source".into(),
                false,
            ));
            let mut completion = NotificationEnd::new(tx);
            completion.launch = managed.then_some(gate.clone());
            completion.agent_source = captured;
            let newcomer = PaneId::Terminal(crate::TerminalId::new(20));
            let mut pending = PendingEvents::default();
            if source_unavailable {
                pending.waiting_for_pane.insert(newcomer, vec![]);
            }
            screen
                .place_new_pane(
                    NewPaneRequest {
                        invoked_with: Some(marked_run("env")),
                        new_pane_placement: tiled(),
                        completion_tx: Some(completion),
                        ..new_pane_request(newcomer, target)
                    },
                    &mut pending,
                )
                .unwrap();
            let completion = rx.blocking_recv().unwrap();
            if source_unavailable {
                assert!(completion.error_message.unwrap().contains("source pane"));
                assert_eq!(pane_layout(&screen), before);
                assert_eq!(screen.get_active_pane_id(&CLIENT), focused_before);
                assert_eq!(screen.tab_id_containing_pane(newcomer), None);
                assert!(!pending.waiting_for_pane.contains_key(&newcomer));
                assert!(pty.try_iter().any(|(instruction, _)| {
                    matches!(instruction, PtyInstruction::ClosePane(id, _) if id == newcomer)
                }));
                if managed {
                    assert!(gate.snapshot().slot.is_none());
                    assert_eq!(
                        gate.snapshot().revoked,
                        Some(yinz_types::agent::launch::LaunchReason::SourceChanged)
                    );
                }
            } else {
                assert!(completion.error_message.is_none());
                let expected_tab = if source_state == "moved" {
                    moved_tab
                } else {
                    source_tab
                };
                assert_eq!(screen.tab_id_containing_pane(newcomer), Some(expected_tab));
            }
            assert_eq!(screen.core.tabs.len(), 3);
            assert_eq!(screen.core.active_tab_ids[&CLIENT], active_tab);
        }
    }
}

#[test]
fn managed_launch_claim_requires_the_admitted_source_reference() {
    use yinz_bus::agent_launch::LaunchGate;
    use yinz_bus::os_input_output::{TerminalSource, TerminalSourceRef};
    use yinz_types::agent::launch::LaunchReason;

    for source_state in ["matching", "changed", "missing"] {
        let mut screen = small_screen();
        let tab = TabId::new(0);
        tab_with_panes(&mut screen, tab, 1, 1);
        let source = TerminalSource {
            terminal_id: TerminalId::new(1),
            reference: TerminalSourceRef::new_opaque(),
        };
        let pane_source = Arc::new(Mutex::new(Some(source.clone())));
        screen.core.bus.os_input = Some(Box::new(FakeInputOutput {
            pane_source: pane_source.clone(),
            ..Default::default()
        }));
        let terminal = TerminalId::new(20);
        let worker = PaneId::Terminal(terminal);
        let gate = Arc::new(LaunchGate::new("source".into(), false));
        screen
            .core
            .bus
            .senders
            .launches
            .gates
            .lock()
            .unwrap()
            .insert(terminal, gate.clone());
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut completion = NotificationEnd::new(tx);
        completion.launch = Some(gate.clone());
        completion.agent_source = Some(source.clone());
        let placeholder = marked_run("env");
        screen
            .place_new_pane(
                NewPaneRequest {
                    invoked_with: Some(placeholder.clone()),
                    new_pane_placement: tiled(),
                    completion_tx: Some(completion),
                    ..new_pane_request(worker, ClientTabIndexOrPaneId::PaneId(source.pane_id()))
                },
                &mut PendingEvents::default(),
            )
            .unwrap();
        assert!(rx.blocking_recv().unwrap().error_message.is_none());
        assert_eq!(gate.snapshot().slot.unwrap().pane_id, worker);

        *pane_source.lock().unwrap() = match source_state {
            "changed" => Some(TerminalSource {
                reference: TerminalSourceRef::new_opaque(),
                ..source
            }),
            "missing" => None,
            _ => Some(source),
        };
        let Run::Command(command) = run("claude") else {
            unreachable!()
        };
        let size = screen.claim_agent_launch(terminal, command.clone());
        let invoked_with = screen.core.tabs[&tab]
            .get_pane_with_id(worker)
            .unwrap()
            .invoked_with();
        if source_state == "matching" {
            assert!(size.is_some_and(|size| size.is_positive()));
            assert_eq!(gate.snapshot().revoked, None);
            assert!(gate.claim());
            assert_eq!(invoked_with, &Some(Run::Command(command)));
        } else {
            assert_eq!(size, None, "{source_state}");
            assert_eq!(gate.snapshot().revoked, Some(LaunchReason::SourceChanged));
            assert!(!gate.claim());
            assert_eq!(invoked_with, &Some(placeholder));
        }
    }
}

#[test]
fn rejected_blocking_held_agent_reports_the_error_and_closes_its_reservation() {
    let size = Size {
        cols: yinz_types::pane_size::MIN_TERMINAL_WIDTH,
        rows: yinz_types::pane_size::MIN_TERMINAL_HEIGHT,
    };
    let mut screen = create_new_screen(size, false, false);
    tab_with_panes(&mut screen, TabId::new(0), 1, 1);
    let (to_pty, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));

    let Run::Command(mut command) = run("claude") else {
        unreachable!()
    };
    command.hold_on_start = true;
    let pid = PaneId::Terminal(TerminalId::new(2));
    let mut pending = PendingEvents::default();
    pending.waiting_for_pane.insert(pid, vec![]);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let error = screen
        .place_new_pane(
            NewPaneRequest {
                hold_for_command: Some(command.clone()),
                invoked_with: Some(Run::Command(command)),
                new_pane_placement: tiled(),
                completion_tx: Some(NotificationEnd::new(tx)),
                set_blocking: true,
                ..new_pane_request(pid, ClientTabIndexOrPaneId::ClientId(CLIENT))
            },
            &mut pending,
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("InsufficientRoom"));
    assert!(rx
        .blocking_recv()
        .unwrap()
        .error_message
        .unwrap()
        .contains("InsufficientRoom"));
    assert!(screen.tab_id_containing_pane(pid).is_none());
    assert!(!pending.waiting_for_pane.contains_key(&pid));
    assert!(pty.try_iter().any(|(instruction, _)| {
        matches!(instruction, PtyInstruction::ClosePane(id, _) if id == pid)
    }));
}

#[test]
fn direct_agent_replaces_a_pane_at_the_limit_in_the_requested_tab() {
    let mut screen = small_screen();
    screen.core.max_panes = Some(1);
    let target = TabId::new(0);
    let active = TabId::new(1);
    let (to_pty, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
    tab_with_panes(&mut screen, target, 1, 1);
    tab_with_panes(&mut screen, active, 2, 1);

    let pid = PaneId::Terminal(TerminalId::new(3));
    let replaced = PaneId::Terminal(TerminalId::new(1));
    let (tx, rx) = tokio::sync::oneshot::channel();
    screen
        .place_new_pane(
            NewPaneRequest {
                invoked_with: Some(run("claude")),
                new_pane_placement: tiled(),
                completion_tx: Some(NotificationEnd::new(tx)),
                ..new_pane_request(pid, ClientTabIndexOrPaneId::TabIndexNoFocus(target))
            },
            &mut PendingEvents::default(),
        )
        .unwrap();
    assert!(rx.blocking_recv().unwrap().error_message.is_none());
    assert_eq!(screen.core.tabs[&target].get_all_pane_ids(), vec![pid]);
    assert_eq!(screen.core.active_tab_ids[&CLIENT], active);
    assert!(pty.try_iter().any(|(instruction, _)| {
        matches!(instruction, PtyInstruction::ClosePane(id, _) if id == replaced)
    }));
}
