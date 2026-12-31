//! Plugins without a pane: one that declares none runs headless (`PluginPaneless`), and one the
//! plugin thread unloaded is gone (`PluginUnloaded`). Neither may keep or regain a pane record,
//! and removing a record must never ask the pty thread to close it, since that unloads.

use super::*;
use crate::route::NotificationEnd;
use crate::screen::thread_main::PendingEvents;
use crate::PluginId;
use yinz_bus::pty::ReplacedPane;
use yinz_types::pane_tabs::{PaneTabDescriptor, PaneTabLoadState, PaneTabsCommand, PaneTabsLayout};

const SIZE: Size = Size {
    cols: 100,
    rows: 30,
};
pub(super) const CLIENT: ClientId = ClientId::new(1);
pub(super) const PLUGIN: PluginId = PluginId::new(7);
const LAYOUT_TAB: TabId = TabId::new(1);

pub(super) type Completion =
    tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>;

fn run(url: &str) -> RunPluginOrAlias {
    yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, None).unwrap()
}

pub(super) fn headless_run() -> RunPluginOrAlias {
    run("file:/path/to/headless/plugin")
}

pub(super) fn completion() -> (NotificationEnd, Completion) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    (NotificationEnd::new(tx), rx)
}

pub(super) fn answer(mut rx: Completion) -> yinz_bus::route::ActionCompletionResult {
    rx.try_recv().expect("the completion must be answered")
}

/// A screen with one tab holding terminal 1, whose pty and plugin instructions land in the
/// returned receivers instead of going nowhere.
pub(super) struct Harness {
    pub(super) screen: Screen,
    pty: Receiver<(PtyInstruction, ErrorContext)>,
    plugin: Receiver<(PluginInstruction, ErrorContext)>,
    pub(super) pending: PendingEvents,
}

impl Harness {
    pub(super) fn new() -> Self {
        let mut screen = create_new_screen(SIZE, false, false);
        let (to_pty, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
        screen.core.bus.senders.to_pty = Some(SenderWithContext::new(to_pty));
        let (to_plugin, plugin): ChannelWithContext<PluginInstruction> = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        new_tab(&mut screen, 1, TabId::new(0));
        Harness {
            screen,
            pty,
            plugin,
            pending: PendingEvents::default(),
        }
    }

    pub(super) fn pty_instructions(&self) -> Vec<PtyInstruction> {
        self.pty
            .try_iter()
            .map(|(instruction, _)| instruction)
            .collect()
    }

    pub(super) fn plugin_instructions(&self) -> Vec<PluginInstruction> {
        self.plugin
            .try_iter()
            .map(|(instruction, _)| instruction)
            .collect()
    }

    pub(super) fn has_pane(&self, plugin: PluginId) -> bool {
        self.screen
            .tab_containing_pane(PaneId::Plugin(plugin))
            .is_some()
    }

    pub(super) fn paneless(&mut self, plugin: PluginId) {
        self.screen
            .plugin_paneless(plugin, headless_run(), None, &mut self.pending)
            .unwrap();
    }

    pub(super) fn unloaded(
        &mut self,
        plugin: PluginId,
        intercepts: &mut HashMap<ClientId, PluginId>,
    ) {
        self.screen
            .plugin_unloaded(plugin, intercepts, &mut self.pending)
            .unwrap();
    }

    /// Lands a new tab whose layout holds a terminal beside a slot for `plugin`, the way
    /// `ApplyLayout` does.
    fn land_layout_with(&mut self, plugin: PluginId) {
        self.land_layout_for(plugin, CLIENT);
    }

    fn land_layout_for(&mut self, plugin: PluginId, requester: ClientId) {
        self.screen
            .new_tab(LAYOUT_TAB, (vec![], vec![]), None, Some(requester))
            .unwrap();
        self.screen
            .land_layout(
                layout_with_plugin_slot(),
                vec![],
                vec![(TerminalId::new(2), None)],
                vec![],
                vec![],
                HashMap::from([(headless_run(), vec![(plugin, CLIENT)])]),
                LAYOUT_TAB,
                true,
                requester,
                None,
                None,
                &mut self.pending,
            )
            .unwrap();
    }

    /// `AddPlugin` for `plugin` as a floating pane in tab 0, answered through the returned
    /// completion. Returns whether the screen placed (or parked) it.
    pub(super) fn add_plugin(&mut self, plugin: PluginId) -> (bool, Completion) {
        self.add_plugin_at(plugin, Some(TabId::new(0)), Some(CLIENT))
    }

    fn add_plugin_at(
        &mut self,
        plugin: PluginId,
        tab: Option<TabId>,
        client: Option<ClientId>,
    ) -> (bool, Completion) {
        let (completion, rx) = completion();
        let placed = self
            .screen
            .add_plugin(
                false,
                Some(true),
                false,
                ReplacedPane::Suppress,
                headless_run(),
                None,
                tab,
                plugin,
                None,
                None,
                false,
                None,
                Some(false),
                client,
                Some(completion),
                None,
                &mut self.pending,
            )
            .unwrap();
        (placed, rx)
    }
}

/// A terminal beside a slot for `headless_run()`.
fn layout_with_plugin_slot() -> TiledPaneLayout {
    TiledPaneLayout {
        children_split_direction: SplitDirection::Vertical,
        children: vec![
            TiledPaneLayout::default(),
            TiledPaneLayout {
                run: Some(Run::Plugin(headless_run())),
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

fn closes_pty_pane(instructions: &[PtyInstruction], plugin: PluginId) -> bool {
    instructions.iter().any(|instruction| {
        matches!(instruction, PtyInstruction::ClosePane(PaneId::Plugin(id), _) if *id == plugin)
    })
}

#[test]
fn a_paneless_plugin_loses_its_layout_slot_without_a_pty_close() {
    let mut harness = Harness::new();
    harness.land_layout_with(PLUGIN);
    assert!(harness.has_pane(PLUGIN));
    assert!(
        harness
            .screen
            .core
            .render_blocker
            .blocking_plugins
            .contains_key(&(PLUGIN, CLIENT)),
        "a landed layout plugin blocks the first render until it renders"
    );
    harness.pty_instructions();

    harness.paneless(PLUGIN);

    assert!(!harness.has_pane(PLUGIN), "the slot must be removed");
    assert!(
        !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
        "a pty close would unload the plugin that runs headless"
    );
    assert!(!harness
        .screen
        .core
        .render_blocker
        .blocking_plugins
        .contains_key(&(PLUGIN, CLIENT)));
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(harness
        .screen
        .core
        .tabs
        .get(&LAYOUT_TAB)
        .is_some_and(|tab| tab.has_pane_with_pid(&PaneId::Terminal(TerminalId::new(2)))));
}

#[test]
fn a_layout_landing_after_the_plugin_went_paneless_drops_its_slot() {
    for unloaded in [false, true] {
        let mut harness = Harness::new();
        if unloaded {
            harness.unloaded(PLUGIN, &mut HashMap::new());
        } else {
            harness.paneless(PLUGIN);
        }
        harness.land_layout_with(PLUGIN);

        assert!(!harness.has_pane(PLUGIN), "unloaded: {unloaded}");
        assert!(
            !harness
                .screen
                .core
                .render_blocker
                .blocking_plugins
                .contains_key(&(PLUGIN, CLIENT)),
            "nothing will ever release a blocker registered for it (unloaded: {unloaded})"
        );
        assert!(
            !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
            "unloaded: {unloaded}"
        );
    }
}

#[test]
fn an_override_layout_drops_the_slot_of_a_paneless_plugin() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    // Override dispatch reserves the tab before loading its plugins.
    harness
        .screen
        .new_tab(LAYOUT_TAB, (vec![], vec![]), None, None)
        .unwrap();

    harness
        .screen
        .complete_override_layout(
            vec![crate::screen::TabOverrideResult {
                tab_index: LAYOUT_TAB,
                tab_name: None,
                tiled_layout: layout_with_plugin_slot(),
                floating_layouts: vec![],
                swap_tiled_layouts: None,
                swap_floating_layouts: None,
                new_terminal_pids: vec![(TerminalId::new(2), None)],
                new_floating_pane_pids: vec![],
                plugin_ids: HashMap::from([(headless_run(), vec![PLUGIN])]),
            }],
            vec![],
            harness
                .screen
                .override_tab_cleanup([LAYOUT_TAB], vec![LAYOUT_TAB], vec![])
                .unwrap(),
            true,
            true,
            CLIENT,
            &mut harness.pending,
        )
        .unwrap();

    assert!(harness
        .screen
        .core
        .tabs
        .get(&LAYOUT_TAB)
        .is_some_and(|tab| tab.has_pane_with_pid(&PaneId::Terminal(TerminalId::new(2)))));
    assert!(!harness.has_pane(PLUGIN));
    assert!(!closes_pty_pane(&harness.pty_instructions(), PLUGIN));
}

#[test]
fn output_parked_for_a_paneless_plugin_is_dropped() {
    let mut harness = Harness::new();
    let pane = PaneId::Plugin(PLUGIN);
    harness.pending.waiting_for_pane.insert(
        pane,
        vec![
            ScreenInstruction::PluginBytes(vec![PluginRenderAsset::new(
                PLUGIN,
                CLIENT,
                b"parked".to_vec(),
            )]),
            ScreenInstruction::ShowPluginCursor(PLUGIN, CLIENT, Some((1, 1))),
        ],
    );

    harness.paneless(PLUGIN);

    assert!(!harness.pending.waiting_for_pane.contains_key(&pane));
    assert!(harness.screen.core.destroyed_panes.contains(&pane));
    assert!(
        !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
        "parked output is no request to close the plugin"
    );
}

#[test]
fn closing_a_paneless_plugin_unloads_it_and_answers() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    let (completion, rx) = completion();

    harness
        .screen
        .close_pane_from_instruction(
            PaneId::Plugin(PLUGIN),
            Some(CLIENT),
            Some(completion),
            None,
            &mut harness.pending,
        )
        .unwrap();

    assert!(closes_pty_pane(&harness.pty_instructions(), PLUGIN));
    let result = answer(rx);
    assert_eq!(result.exit_status, None);
    assert_eq!(result.error_message, None);
    assert!(
        !harness
            .pending
            .waiting_for_pane
            .contains_key(&PaneId::Plugin(PLUGIN)),
        "the close must not wait for a pane that never comes"
    );

    // The unload is on its way: a launch before `PluginUnloaded` starts a new instance.
    harness
        .screen
        .launch_or_focus_plugin(
            headless_run(),
            true,
            false,
            false,
            false,
            None,
            false,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    assert!(harness
        .pty_instructions()
        .iter()
        .any(|instruction| matches!(instruction, PtyInstruction::FillPluginCwd(..))));
}

#[test]
fn a_close_waiting_for_the_pane_unloads_a_plugin_that_turns_out_paneless() {
    let mut harness = Harness::new();
    let (completion, rx) = completion();
    harness
        .screen
        .close_pane_from_instruction(
            PaneId::Plugin(PLUGIN),
            Some(CLIENT),
            Some(completion),
            None,
            &mut harness.pending,
        )
        .unwrap();
    assert!(harness
        .pending
        .waiting_for_pane
        .contains_key(&PaneId::Plugin(PLUGIN)));
    // The close asks for an unload of its own. Drop it, so that only the report can satisfy
    // the assertion below.
    harness.pty_instructions();

    harness.paneless(PLUGIN);

    assert!(closes_pty_pane(&harness.pty_instructions(), PLUGIN));
    assert_eq!(answer(rx).error_message, None);
}

#[test]
fn focusing_a_paneless_plugin_says_it_runs_headless() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    let (completion, rx) = completion();

    harness
        .screen
        .focus_pane_by_request(
            PaneId::Plugin(PLUGIN),
            false,
            false,
            CLIENT,
            Some(completion),
            &mut harness.pending,
        )
        .unwrap();

    let result = answer(rx);
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(
        result.error_message.as_deref(),
        Some("plugin 7 runs headless: it declares no pane")
    );
}

#[test]
fn unloading_a_headless_plugin_clears_only_its_quit_notice() {
    for other_guard in [false, true] {
        let mut harness = Harness::new();
        let other = PluginId::new(8);
        for plugin in [PLUGIN, other] {
            harness.paneless(plugin);
        }
        assert!(harness
            .screen
            .core
            .destroyed_panes
            .contains(&PaneId::Plugin(PLUGIN)));
        harness
            .screen
            .set_quit_notice(PLUGIN, Some("unloaded work".into()), true);
        harness
            .screen
            .set_quit_notice(other, Some("remaining work".into()), other_guard);
        assert!(harness.screen.quit_is_guarded());

        for _ in 0..2 {
            harness.unloaded(PLUGIN, &mut HashMap::new());
            assert_eq!(harness.screen.quit_is_guarded(), other_guard);
            assert_eq!(
                harness.screen.quit_notice_text().as_deref(),
                Some("remaining work")
            );
        }

        harness.unloaded(other, &mut HashMap::new());
        assert!(!harness.screen.quit_is_guarded());
        assert_eq!(harness.screen.quit_notice_text(), None);
    }
}

#[test]
fn an_unloaded_plugin_loses_its_orphan_pane_subscriptions_and_intercepts() {
    let mut harness = Harness::new();
    let other = PluginId::new(8);
    let other_client = ClientId::new(2);
    let (placed, _rx) = harness.add_plugin(PLUGIN);
    assert!(placed && harness.has_pane(PLUGIN));
    for plugin in [PLUGIN, other] {
        harness.screen.core.background_plugin_subscriptions.insert(
            (plugin, CLIENT),
            HashSet::from([yinz_types::data::EventType::PaneUpdate]),
        );
    }
    let mut intercepts = HashMap::from([(CLIENT, PLUGIN), (other_client, other)]);
    harness.pty_instructions();

    harness.unloaded(PLUGIN, &mut intercepts);

    assert!(!harness.has_pane(PLUGIN), "the orphaned pane must go");
    assert!(
        !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
        "the plugin is already unloaded"
    );
    assert!(harness.screen.core.unloaded_plugins.contains(&PLUGIN));
    assert_eq!(
        harness
            .screen
            .core
            .background_plugin_subscriptions
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        vec![(other, CLIENT)]
    );
    assert_eq!(intercepts, HashMap::from([(other_client, other)]));
}

#[test]
fn an_add_plugin_after_the_unload_is_dropped_with_an_error() {
    let mut harness = Harness::new();
    harness.unloaded(PLUGIN, &mut HashMap::new());

    let (placed, rx) = harness.add_plugin(PLUGIN);

    assert!(!placed);
    assert!(!harness.has_pane(PLUGIN));
    let result = answer(rx);
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(
        result.error_message.as_deref(),
        Some("plugin unloaded before its pane was placed")
    );
}

#[test]
fn an_add_plugin_after_paneless_restores_the_pane() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);

    let (placed, rx) = harness.add_plugin(PLUGIN);

    assert!(placed && harness.has_pane(PLUGIN));
    assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(!harness
        .screen
        .core
        .destroyed_panes
        .contains(&PaneId::Plugin(PLUGIN)));
    assert_eq!(answer(rx).affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
}

#[test]
fn a_headless_reload_without_a_client_falls_back_to_a_surviving_tab() {
    for (attached, client) in [(true, None), (false, None), (false, Some(CLIENT))] {
        for origin in [Some(TabId::new(0)), None] {
            let mut harness = Harness::new();
            harness.paneless(PLUGIN);
            new_tab(&mut harness.screen, 2, TabId::new(1));
            new_tab(&mut harness.screen, 3, TabId::new(2));
            harness.screen.close_tab_by_id(TabId::new(0)).unwrap();
            if !attached {
                harness.screen.remove_client(CLIENT).unwrap();
            }
            let focused = harness.screen.get_active_pane_id(&CLIENT);

            let (placed, rx) = harness.add_plugin_at(PLUGIN, origin, client);

            assert!(placed && harness.has_pane(PLUGIN));
            let tab = harness.screen.core.tabs.get(&TabId::new(1)).unwrap();
            assert!(tab
                .get_floating_panes()
                .any(|(id, _)| *id == PaneId::Plugin(PLUGIN)));
            assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
            assert!(harness.pending.waiting_for_client.is_empty());
            assert_eq!(harness.screen.get_active_pane_id(&CLIENT), focused);
            assert_eq!(answer(rx).affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
        }
    }
}

#[test]
fn a_headless_reload_without_a_client_keeps_a_live_original_tab() {
    for (attached, client) in [(true, None), (false, None), (false, Some(CLIENT))] {
        let mut harness = Harness::new();
        new_tab(&mut harness.screen, 2, LAYOUT_TAB);
        harness.paneless(PLUGIN);
        if !attached {
            harness.screen.remove_client(CLIENT).unwrap();
        }

        let (placed, rx) = harness.add_plugin_at(PLUGIN, Some(LAYOUT_TAB), client);

        assert!(placed && harness.has_pane(PLUGIN));
        assert!(harness
            .screen
            .core
            .tabs
            .get(&LAYOUT_TAB)
            .unwrap()
            .has_plugin(PLUGIN));
        assert!(!harness
            .screen
            .core
            .tabs
            .get(&TabId::new(0))
            .unwrap()
            .has_plugin(PLUGIN));
        assert_eq!(answer(rx).affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    }
}

#[test]
fn a_headless_reload_without_a_client_waits_when_no_tab_survives() {
    for client in [None, Some(CLIENT)] {
        assert_reload_waits_when_no_tab_survives(client);
    }
}

fn assert_reload_waits_when_no_tab_survives(client: Option<ClientId>) {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    harness.screen.remove_client(CLIENT).unwrap();
    harness.screen.close_tab_by_id(TabId::new(0)).unwrap();
    harness.screen.plugin_failed(PLUGIN);
    harness
        .screen
        .plugin_resolving(PLUGIN, headless_run(), None);
    harness
        .screen
        .core
        .destroyed_panes
        .insert(PaneId::Plugin(PLUGIN));
    harness
        .screen
        .core
        .background_plugin_subscriptions
        .insert((PLUGIN, CLIENT), HashSet::from([EventType::PaneUpdate]));

    let (placed, mut rx) = harness.add_plugin_at(PLUGIN, Some(TabId::new(0)), client);

    assert!(!placed && !harness.has_pane(PLUGIN));
    assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(!harness
        .screen
        .core
        .failed_paneless_plugins
        .contains(&PLUGIN));
    assert!(!harness.screen.core.resolving_plugins.contains_key(&PLUGIN));
    assert!(!harness
        .screen
        .core
        .destroyed_panes
        .contains(&PaneId::Plugin(PLUGIN)));
    assert!(!harness
        .screen
        .core
        .background_plugin_subscriptions
        .contains_key(&(PLUGIN, CLIENT)));
    assert!(matches!(
        harness.pending.waiting_for_client.as_slice(),
        [ScreenInstruction::AddPlugin(request)] if request.tab_id.is_none() && request.plugin_id == PLUGIN
    ));
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    new_tab(&mut harness.screen, 2, LAYOUT_TAB);
    let ScreenInstruction::AddPlugin(request) = harness.pending.waiting_for_client.pop().unwrap()
    else {
        panic!("expected the deferred AddPlugin");
    };
    let AddPluginRequest {
        should_float,
        should_be_in_place: in_place,
        replaced,
        run_plugin_or_alias: run,
        pane_title: title,
        tab_id: tab,
        plugin_id: plugin,
        pane_id_to_replace: pane_to_replace,
        cwd,
        start_suppressed: suppressed,
        floating_pane_coordinates: coordinates,
        should_focus_plugin: focus,
        client_id: client,
        completion_tx: completion,
        owned_tooltip: _,
        stated_overlay_placement: overlay,
    } = *request;
    assert!(harness
        .screen
        .add_plugin(
            false,
            should_float,
            in_place,
            replaced,
            run,
            title,
            tab,
            plugin,
            pane_to_replace,
            cwd,
            suppressed,
            coordinates,
            focus,
            client,
            completion,
            overlay,
            &mut harness.pending,
        )
        .unwrap());
    assert!(harness.has_pane(PLUGIN));
    assert!(harness.screen.core.tabs[&LAYOUT_TAB]
        .get_floating_panes()
        .any(|(id, _)| *id == PaneId::Plugin(PLUGIN)));
    assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(harness.pending.waiting_for_client.is_empty());
    assert_eq!(answer(rx).affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
}

#[test]
fn a_deferred_reload_preserves_initialization_and_errors_until_reattachment() {
    for (launch_client, attached_client) in [
        (None, CLIENT),
        (Some(CLIENT), CLIENT),
        (Some(CLIENT), ClientId::new(2)),
    ] {
        assert_deferred_reload_preserves_initialization_and_errors(launch_client, attached_client);
    }
}

fn assert_deferred_reload_preserves_initialization_and_errors(
    launch_client: Option<ClientId>,
    attached_client: ClientId,
) {
    use crate::ui::loading_indication::LoadingIndication;

    let mut mock = MockScreen::new(SIZE);
    let renders = Watched::new(vec![]);
    let receiver = mock.server_receiver.take().unwrap();
    let logger = log_actions_in_thread!(renders, ServerInstruction::KillSession, receiver);
    let screen_thread = mock.run(None, vec![]);
    let pane_id = PaneId::Plugin(PLUGIN);
    let (completion, mut rx) = completion();
    let mut error = LoadingIndication::new("reloaded plugin".into());
    error.indicate_loading_error("RELOAD FAILED BEFORE ATTACH".into());
    for event in [
        ScreenInstruction::PluginPaneless {
            plugin_id: PLUGIN,
            run: Box::new(headless_run()),
            completion: None,
        },
        ScreenInstruction::RemoveClient(CLIENT),
        ScreenInstruction::CloseTab {
            tab: TabTarget::Id(TabId::new(0)),
            completion: None,
        },
        ScreenInstruction::AddPlugin(Box::new(AddPluginRequest {
            should_float: Some(true),
            should_be_in_place: false,
            replaced: ReplacedPane::Suppress,
            run_plugin_or_alias: headless_run(),
            pane_title: Some("Deferred reload".into()),
            tab_id: Some(TabId::new(0)),
            plugin_id: PLUGIN,
            pane_id_to_replace: None,
            cwd: None,
            start_suppressed: false,
            floating_pane_coordinates: Some(
                FloatingPaneCoordinates::default()
                    .with_x_fixed(3)
                    .with_y_fixed(4)
                    .with_width_fixed(60)
                    .with_height_fixed(15),
            ),
            should_focus_plugin: Some(false),
            client_id: launch_client,
            completion_tx: Some(completion),
            owned_tooltip: false,
            stated_overlay_placement: Some(OverlayPlacement::dismissible(None)),
        })),
        ScreenInstruction::SetSelectable(pane_id, false),
        ScreenInstruction::StartPluginLoadingIndication(
            PLUGIN,
            LoadingIndication::new("reloaded plugin".into()),
        ),
        ScreenInstruction::UpdatePluginLoadingStage(PLUGIN, error),
        ScreenInstruction::PluginFailed(PLUGIN),
    ] {
        mock.to_screen.send(event).unwrap();
    }
    let (info_tx, info_rx) = crossbeam::channel::bounded(1);
    mock.to_screen
        .send(ScreenInstruction::GetPaneInfo {
            pane_id,
            response_channel: info_tx,
        })
        .unwrap();
    assert_eq!(
        info_rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap(),
        None,
    );
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    mock.main_client_id = attached_client;
    mock.new_tab(TiledPaneLayout::default());
    mock.to_screen
        .send(ScreenInstruction::AddClient(
            attached_client,
            SIZE,
            None,
            None,
            None,
        ))
        .unwrap();
    renders.wait_until(
        "the deferred reload's error after reattachment",
        yinz_test_support::default_timeout(),
        |events| {
            let mut grid = grid_for_render_snapshot(SIZE);
            events
                .iter()
                .filter_map(|event| match event {
                    ServerInstruction::Render(Some(output)) => output.get(&attached_client),
                    _ => None,
                })
                .any(|output| {
                    take_snapshot_and_cursor_coordinates(output, &mut grid)
                        .1
                        .contains("RELOAD FAILED BEFORE ATTACH")
                })
                .then_some(())
        },
    );
    let (info_tx, info_rx) = crossbeam::channel::bounded(1);
    mock.to_screen
        .send(ScreenInstruction::GetPaneInfo {
            pane_id,
            response_channel: info_tx,
        })
        .unwrap();
    let info = info_rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
        .expect("the reloaded plugin must have a pane");
    mock.teardown(vec![screen_thread, logger]);

    assert!(
        !info.focus.is_selectable,
        "initialization must reach the eventual pane"
    );
    assert!(info.focus.is_floating);
    assert!(!info.focus.is_suppressed);
    assert!(!info.focus.is_focused);
    assert_eq!(info.title, "Deferred reload");
    assert_eq!(
        (info.geometry.outer.x.get(), info.geometry.outer.y.get()),
        (3, 4)
    );
    assert_eq!(
        (
            info.geometry.outer.columns.get(),
            info.geometry.outer.rows.get()
        ),
        (60, 15)
    );
    let result = answer(rx);
    assert_eq!(result.affected_pane_id, Some(pane_id));
    assert_eq!(result.error_message, None);
}

#[test]
fn a_deferred_reload_is_cancelled_when_the_plugin_becomes_headless_again() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    harness.screen.remove_client(CLIENT).unwrap();
    harness.screen.close_tab_by_id(TabId::new(0)).unwrap();

    let (placed, mut rx) = harness.add_plugin_at(PLUGIN, Some(TabId::new(0)), None);

    assert!(!placed && !harness.has_pane(PLUGIN));
    assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(matches!(
        harness.pending.waiting_for_client.as_slice(),
        [ScreenInstruction::AddPlugin(request)] if request.tab_id.is_none() && request.plugin_id == PLUGIN
    ));
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    harness.paneless(PLUGIN);

    assert!(harness.pending.waiting_for_client.is_empty());
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    let result = answer(rx);
    assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    assert_eq!(
        result.stdout_message.as_deref(),
        Some("file:/path/to/headless/plugin runs headless: it declares no pane")
    );

    new_tab(&mut harness.screen, 2, LAYOUT_TAB);
    harness
        .screen
        .attach_client(
            CLIENT,
            SIZE,
            None,
            None,
            None,
            &mut HashMap::new(),
            &mut harness.pending,
        )
        .unwrap();

    assert!(!harness.has_pane(PLUGIN));
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(harness.pending.waiting_for_client.is_empty());
}

#[test]
fn an_add_plugin_parked_for_a_client_is_dropped_when_the_plugin_goes_paneless() {
    let mut harness = Harness::new();
    let (completion, rx) = completion();
    harness
        .pending
        .waiting_for_client
        .push(ScreenInstruction::AddPlugin(Box::new(AddPluginRequest {
            should_float: Some(true),
            should_be_in_place: false,
            replaced: ReplacedPane::Suppress,
            run_plugin_or_alias: headless_run(),
            pane_title: None,
            tab_id: None,
            plugin_id: PLUGIN,
            pane_id_to_replace: None,
            cwd: None,
            start_suppressed: false,
            floating_pane_coordinates: None,
            should_focus_plugin: None,
            client_id: None,
            completion_tx: Some(completion),
            owned_tooltip: false,
            stated_overlay_placement: None,
        })));

    harness.paneless(PLUGIN);

    assert!(harness.pending.waiting_for_client.is_empty());
    let result = answer(rx);
    assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    assert_eq!(
        result.stdout_message.as_deref(),
        Some("file:/path/to/headless/plugin runs headless: it declares no pane")
    );
}

#[test]
fn manifest_identity_precedes_floating_and_layout_placement() {
    for layout in [false, true] {
        let mut harness = Harness::new();
        harness
            .screen
            .core
            .manifest_identities
            .insert(PLUGIN, "/selected/plugin.kdl".into());
        if layout {
            harness.land_layout_with(PLUGIN);
        } else {
            assert!(harness.add_plugin(PLUGIN).0);
        }
        let pane = PaneId::Plugin(PLUGIN);
        let info = harness
            .screen
            .tab_containing_pane(pane)
            .unwrap()
            .get_pane_info(pane)
            .unwrap();
        assert_eq!(
            info.process.plugin_url.as_deref(),
            Some("file:///selected/plugin.kdl")
        );
    }
}

#[test]
fn reload_retargets_the_existing_pane_for_floating_and_layout_plugins() {
    for layout in [false, true] {
        let mut harness = Harness::new();
        if layout {
            harness.land_layout_with(PLUGIN);
        } else {
            assert!(harness.add_plugin(PLUGIN).0);
        }
        let pane = PaneId::Plugin(PLUGIN);
        for path in ["/first/plugin.kdl", "/second/plugin.kdl"] {
            harness
                .screen
                .update_plugin_location(PLUGIN, RunPluginLocation::File(path.into()));
            let info = harness
                .screen
                .tab_containing_pane(pane)
                .unwrap()
                .get_pane_info(pane)
                .unwrap();
            assert_eq!(info.process.plugin_url, Some(format!("file://{path}")));
        }
    }
}

#[test]
fn manifest_focus_uses_site_until_shadowed_by_user_install() {
    let mut harness = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let user = root.join("user");
    let site = root.join("site");
    let install = |base: &std::path::Path| {
        let tools = base.join("focus-tools");
        std::fs::create_dir_all(&tools).unwrap();
        let manifest = tools.join("plugin.kdl");
        std::fs::write(&manifest, "runner \"exec\"\ncommand \"./peer\"\n").unwrap();
        manifest
    };
    let site_manifest = install(&site);
    harness.screen.core.plugin_search_directories = vec![user.clone(), site];
    harness
        .screen
        .core
        .manifest_identities
        .insert(PLUGIN, site_manifest);
    harness
        .screen
        .plugin_paneless(PLUGIN, run("file:focus-tools"), None, &mut harness.pending)
        .unwrap();
    harness.pty_instructions();
    for url in ["file:focus-tools/plugin.kdl", "file:focus-tools"] {
        let result = answer(launch_or_focus(&mut harness, run(url)));
        assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    }
    assert!(!loads_another(&harness.pty_instructions()));

    // The original spelling now selects another plugin. The running site
    // instance keeps the identity the host published for it.
    install(&user);
    let _pending = launch_or_focus(&mut harness, run("file:focus-tools"));
    assert!(loads_another(&harness.pty_instructions()));
    harness.unloaded(PLUGIN, &mut HashMap::new());
    assert!(!harness
        .screen
        .core
        .manifest_identities
        .contains_key(&PLUGIN));
}

#[test]
fn launch_or_focus_answers_with_the_running_headless_instance() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    harness.pty_instructions();
    let (completion, rx) = completion();

    harness
        .screen
        .launch_or_focus_plugin(
            headless_run(),
            true,
            false,
            false,
            false,
            None,
            false,
            CLIENT,
            Some(completion),
            None,
        )
        .unwrap();

    assert!(
        !harness
            .pty_instructions()
            .iter()
            .any(|instruction| matches!(instruction, PtyInstruction::FillPluginCwd(..))),
        "a second instance must not be loaded"
    );
    let result = answer(rx);
    assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    assert_eq!(
        result.stdout_message.as_deref(),
        Some("file:/path/to/headless/plugin is already running headless")
    );
    // With nothing to focus, the instance hears it was asked for again, from this client.
    assert_eq!(relaunches(&harness), [(PLUGIN, CLIENT)]);

    // Another plugin is not deduplicated against it.
    harness
        .screen
        .launch_or_focus_plugin(
            run("file:/path/to/another/plugin"),
            true,
            false,
            false,
            false,
            None,
            false,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    assert!(harness
        .pty_instructions()
        .iter()
        .any(|instruction| matches!(instruction, PtyInstruction::FillPluginCwd(..))));
}

/// The private pipe messages that told a headless plugin it was launched again.
fn relaunches(harness: &Harness) -> Vec<(PluginId, ClientId)> {
    harness
        .plugin
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::KeybindPipe {
                name,
                plugin_and_client_id,
                ..
            } if name == crate::screen::plugins::RELAUNCH_PIPE => plugin_and_client_id,
            _ => None,
        })
        .collect()
}

fn launch_or_focus(harness: &mut Harness, run: RunPluginOrAlias) -> Completion {
    let (completion, rx) = completion();
    harness
        .screen
        .launch_or_focus_plugin(
            run,
            true,
            false,
            false,
            false,
            None,
            false,
            CLIENT,
            Some(completion),
            None,
        )
        .unwrap();
    rx
}

fn loads_another(instructions: &[PtyInstruction]) -> bool {
    instructions
        .iter()
        .any(|instruction| matches!(instruction, PtyInstruction::FillPluginCwd(..)))
}

/// A headless launch is answered by the screen once it has recorded the plugin, so the
/// launcher's next action, which reaches the screen on another channel, always finds it.
#[test]
fn a_headless_launch_is_answered_once_the_screen_records_the_plugin() {
    let mut harness = Harness::new();
    let (mut launch, rx) = completion();
    launch.set_affected_pane_id(PaneId::Plugin(PLUGIN));
    harness
        .screen
        .plugin_paneless(PLUGIN, headless_run(), Some(launch), &mut harness.pending)
        .unwrap();
    assert_eq!(answer(rx).affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    harness.pty_instructions();
    let again = launch_or_focus(&mut harness, headless_run());
    assert!(!loads_another(&harness.pty_instructions()));
    assert_eq!(answer(again).affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
}

/// A git plugin has no pane and no declaration while its repository resolves. A second launch
/// finds it loading rather than starting another, and closing it unloads it.
#[test]
fn a_plugin_resolving_its_repository_is_not_loaded_twice() {
    let mut harness = Harness::new();
    let (mut launch, rx) = completion();
    launch.set_affected_pane_id(PaneId::Plugin(PLUGIN));
    harness
        .screen
        .plugin_resolving(PLUGIN, headless_run(), Some(launch));
    assert_eq!(
        answer(rx).affected_pane_id,
        Some(PaneId::Plugin(PLUGIN)),
        "the launch has the plugin's id before its clone ends"
    );
    harness.pty_instructions();

    let again = launch_or_focus(&mut harness, headless_run());
    assert!(
        !loads_another(&harness.pty_instructions()),
        "a second press must not start a second instance"
    );
    let result = answer(again);
    assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
    assert_eq!(
        result.stdout_message.as_deref(),
        Some("file:/path/to/headless/plugin is still loading")
    );
    assert!(relaunches(&harness).is_empty());

    // Closing it by id unloads it.
    let (close, closed) = completion();
    harness
        .screen
        .close_pane_from_instruction(
            PaneId::Plugin(PLUGIN),
            Some(CLIENT),
            Some(close),
            None,
            &mut harness.pending,
        )
        .unwrap();
    assert!(closes_pty_pane(&harness.pty_instructions(), PLUGIN));
    assert_eq!(answer(closed).error_message, None);
    assert!(!harness.screen.core.resolving_plugins.contains_key(&PLUGIN));

    // Whatever it turns out to be ends the record: a pane, no pane, or a failure.
    for outcome in ["pane", "paneless", "failed"] {
        let plugin = PluginId::new(20);
        let mut harness = Harness::new();
        harness
            .screen
            .plugin_resolving(plugin, headless_run(), None);
        match outcome {
            "pane" => assert!(harness.add_plugin(plugin).0),
            "paneless" => harness.paneless(plugin),
            _ => harness.screen.plugin_failed(plugin),
        }
        assert!(
            !harness.screen.core.resolving_plugins.contains_key(&plugin),
            "{outcome}"
        );
        harness.pty_instructions();
        launch_or_focus(&mut harness, headless_run());
        assert_eq!(
            loads_another(&harness.pty_instructions()),
            outcome == "failed",
            "{outcome}"
        );
    }
}

/// A headless instance whose load failed or that crashed runs no more: a launch replaces it,
/// unloading it, instead of answering that it is already running.
#[test]
fn a_launch_replaces_a_failed_headless_instance() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    harness.screen.plugin_failed(PLUGIN);
    harness.pty_instructions();

    let rx = launch_or_focus(&mut harness, headless_run());

    let instructions = harness.pty_instructions();
    assert!(loads_another(&instructions), "{instructions:?}");
    assert!(
        closes_pty_pane(&instructions, PLUGIN),
        "the failed instance is unloaded"
    );
    assert!(relaunches(&harness).is_empty());
    // The launch travels with the new load, which answers it.
    drop(instructions);
    assert_ne!(
        answer(rx).stdout_message.as_deref(),
        Some("file:/path/to/headless/plugin is already running headless")
    );

    // A reload that runs it again counts it as running again.
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    harness.screen.plugin_failed(PLUGIN);
    harness.paneless(PLUGIN);
    harness.pty_instructions();
    launch_or_focus(&mut harness, headless_run());
    assert!(!loads_another(&harness.pty_instructions()));
    assert_eq!(relaunches(&harness), [(PLUGIN, CLIENT)]);
}

#[test]
fn headless_recovery_preserves_only_a_registered_instance_on_launch() {
    for state in ["failed", "unloaded", "unknown"] {
        let mut mock = MockScreen::new(SIZE);
        let ptys = mock.pty_receiver.take().unwrap();
        let plugins = mock.plugin_receiver.take().unwrap();
        let screen_thread = mock.run(None, vec![]);
        if state != "unknown" {
            mock.to_screen
                .send(ScreenInstruction::PluginPaneless {
                    plugin_id: PLUGIN,
                    run: Box::new(headless_run()),
                    completion: None,
                })
                .unwrap();
            mock.to_screen
                .send(ScreenInstruction::PluginFailed(PLUGIN))
                .unwrap();
        }
        if state == "unloaded" {
            mock.to_screen
                .send(ScreenInstruction::PluginUnloaded(PLUGIN))
                .unwrap();
        }
        let (completion, rx) = completion();
        mock.to_screen
            .send(ScreenInstruction::PluginRecovered(PLUGIN))
            .unwrap();
        mock.to_screen
            .send(ScreenInstruction::LaunchOrFocusPlugin(Box::new(
                LaunchOrFocusPluginRequest {
                    run_plugin: headless_run(),
                    should_float: true,
                    move_to_focused_tab: false,
                    should_open_in_place: false,
                    close_replaced_pane: false,
                    pane_id_to_replace: None,
                    skip_cache: false,
                    client_id: CLIENT,
                    completion_tx: Some(completion),
                    explicit_tab_id: None,
                },
            )))
            .unwrap();
        // The reply follows recovery and launch, so all their instructions are observable.
        let (info_tx, info_rx) = crossbeam::channel::bounded(1);
        mock.to_screen
            .send(ScreenInstruction::GetPaneInfo {
                pane_id: PaneId::Plugin(PLUGIN),
                response_channel: info_tx,
            })
            .unwrap();
        assert!(info_rx
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap()
            .is_none());
        let instructions: Vec<_> = ptys
            .try_iter()
            .map(|(instruction, _)| instruction)
            .collect();
        let relaunches: Vec<_> = plugins
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::KeybindPipe {
                    name,
                    plugin_and_client_id,
                    ..
                } if name == crate::screen::plugins::RELAUNCH_PIPE => plugin_and_client_id,
                _ => None,
            })
            .collect();
        let recovered = state == "failed";
        assert_eq!(loads_another(&instructions), !recovered, "{state}");
        assert!(!closes_pty_pane(&instructions, PLUGIN), "{state}");
        assert_eq!(
            relaunches,
            if recovered {
                vec![(PLUGIN, CLIENT)]
            } else {
                vec![]
            },
            "{state}"
        );
        if recovered {
            let result = answer(rx);
            assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
            assert_eq!(result.error_message, None);
        }
        mock.teardown(vec![screen_thread]);
    }
}

#[test]
fn a_paneless_pane_tab_child_takes_the_failure_path() {
    let mut harness = Harness::new();
    let descriptor = |label: &str| PaneTabDescriptor {
        metadata: Default::default(),
        label: label.into(),
        location: "file:/path/to/headless/plugin".into(),
        initial_cwd: None,
        configuration: BTreeMap::new(),
    };
    let info = harness
        .screen
        .pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: PaneId::Terminal(TerminalId::new(1)),
                layout: PaneTabsLayout {
                    active: 1,
                    tabs: vec![descriptor("Terminal"), descriptor("Headless")],
                },
                existing: 0,
            },
            CLIENT,
        )
        .unwrap()
        .unwrap();
    let generation = harness
        .plugin
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::LoadPaneTab {
                id,
                index: 1,
                generation,
                ..
            } if id == info.id => Some(generation),
            _ => None,
        })
        .expect("selecting the unloaded slot loads it");
    harness.paneless(PLUGIN);

    harness
        .screen
        .pane_tab_loaded(info.id, 1, generation, Ok((PLUGIN, headless_run())))
        .unwrap();

    assert!(!harness.has_pane(PLUGIN));
    let slot = harness
        .screen
        .core
        .tabs
        .get(&TabId::new(0))
        .and_then(|tab| tab.pane_tabs_info(info.id))
        .map(|info| info.tabs[1].clone())
        .unwrap();
    assert_eq!(slot.plugin_id, None);
    assert_eq!(
        slot.state,
        PaneTabLoadState::Failed("file:/path/to/headless/plugin declares no pane".into())
    );
}

/// Through the screen thread: the intercept table lives in its loop, so only a real
/// `PluginUnloaded` can show that the unload ends the plugin's intercept.
#[test]
fn plugin_unloaded_ends_the_plugins_key_intercept() {
    use yinz_types::keys::{BareKey, KeyWithModifier};
    let typed = |key: char| {
        ScreenInstruction::WriteCharacter(
            Some(KeyWithModifier::new(BareKey::Char(key))),
            key.to_string().into_bytes(),
            false,
            CLIENT,
            None,
        )
    };
    let mut mock = MockScreen::new(SIZE);
    let plugin_receiver = mock.plugin_receiver.take().unwrap();
    let screen_thread = mock.run(None, vec![]);
    let received = Watched::new(vec![]);
    let plugin_thread = log_actions_in_thread!(received, PluginInstruction::Exit, plugin_receiver);
    let other = PluginId::new(8);
    for step in [
        ScreenInstruction::InterceptKeyPresses(PLUGIN, CLIENT),
        ScreenInstruction::PluginUnloaded(PLUGIN),
        typed('x'),
        ScreenInstruction::InterceptKeyPresses(other, CLIENT),
        typed('y'),
    ] {
        mock.to_screen.send(step).unwrap();
    }
    let intercepted = |instructions: &[PluginInstruction]| -> Vec<(PluginId, char)> {
        instructions
            .iter()
            .filter_map(|instruction| match instruction {
                PluginInstruction::Update(updates) => Some(updates),
                _ => None,
            })
            .flatten()
            .filter_map(|(plugin, _, event)| match (plugin, event) {
                (Some(plugin), Event::InterceptedKeyPress(key)) => match key.bare_key {
                    BareKey::Char(c) => Some((*plugin, c)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    received.wait_until(
        "the key typed under the later intercept",
        yinz_test_support::default_timeout(),
        |instructions| {
            intercepted(instructions)
                .contains(&(other, 'y'))
                .then_some(())
        },
    );
    mock.teardown(vec![plugin_thread, screen_thread]);

    assert_eq!(intercepted(&received.lock()), vec![(other, 'y')]);
}

/// Through the screen thread, the `background_permissions` way: a headless plugin's permission
/// request is a screen modal and needs no pane of its own.
#[test]
fn a_paneless_plugin_still_gets_its_permission_prompt() {
    use yinz_types::data::{PermissionType, PluginPermission};
    let mut mock = MockScreen::new(SIZE);
    let renders = Watched::new(vec![]);
    let receiver = mock.server_receiver.take().unwrap();
    let logger = log_actions_in_thread!(renders, ServerInstruction::KillSession, receiver);
    let screen_thread = mock.run(None, vec![]);
    mock.to_screen
        .send(ScreenInstruction::PluginPaneless {
            plugin_id: PLUGIN,
            run: Box::new(headless_run()),
            completion: None,
        })
        .unwrap();
    mock.to_screen
        .send(ScreenInstruction::RequestPluginPermissions(
            PLUGIN,
            PluginPermission::new(
                "headless-permission-fixture".into(),
                vec![PermissionType::ReadApplicationState],
            ),
        ))
        .unwrap();

    wait_for_settled_render(
        &renders,
        SIZE,
        "a permission prompt for a plugin without a pane",
        |frame| frame.contains("Plugin permissions"),
    );
    mock.teardown(vec![screen_thread, logger]);
}

/// With no client attached an `AddPlugin` waits for one. If the plugin is unloaded meanwhile, the
/// caller hears so now, not whenever a client happens to attach.
#[test]
fn a_deferred_reload_is_cancelled_when_the_plugin_unloads() {
    let mut harness = Harness::new();
    harness.paneless(PLUGIN);
    harness.screen.remove_client(CLIENT).unwrap();
    harness.screen.close_tab_by_id(TabId::new(0)).unwrap();

    let (placed, mut rx) = harness.add_plugin_at(PLUGIN, Some(TabId::new(0)), None);
    assert!(!placed && !harness.has_pane(PLUGIN));
    assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert_eq!(harness.pending.waiting_for_client.len(), 1);
    assert!(matches!(
        rx.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    harness.unloaded(PLUGIN, &mut HashMap::new());

    assert!(harness.pending.waiting_for_client.is_empty());
    assert!(!harness.has_pane(PLUGIN));
    let result = answer(rx);
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(
        result.error_message.as_deref(),
        Some("plugin unloaded before its pane was placed")
    );
}

/// A git plugin's declaration is sent from its repository thread, so `PluginPaneless` can arrive
/// after the plugin thread reported the unload. The gone plugin must not count as running.
#[test]
fn a_paneless_report_after_the_unload_is_ignored() {
    let mut harness = Harness::new();
    harness.unloaded(PLUGIN, &mut HashMap::new());

    harness.paneless(PLUGIN);

    assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    harness.pty_instructions();
    harness
        .screen
        .launch_or_focus_plugin(
            headless_run(),
            true,
            false,
            false,
            false,
            None,
            false,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    assert!(
        harness
            .pty_instructions()
            .iter()
            .any(|instruction| matches!(instruction, PtyInstruction::FillPluginCwd(..))),
        "a launch must start a new instance instead of naming the gone one"
    );
    let (completion, rx) = completion();
    harness
        .screen
        .close_pane_from_instruction(
            PaneId::Plugin(PLUGIN),
            Some(CLIENT),
            Some(completion),
            None,
            &mut harness.pending,
        )
        .unwrap();
    assert!(
        !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
        "a gone plugin is not unloaded again"
    );
    assert_eq!(answer(rx).error_message, None);
}

/// Unloading the shown plugin must preserve the container, whether it follows a stop request
/// or closing the pane tab. The blank slot belongs to the container, not the plugin.
#[test]
fn an_unload_of_the_shown_pane_tab_keeps_the_container_usable() {
    for close_before_unload in [false, true] {
        let mut harness = Harness::new();
        let descriptor = |label: &str| PaneTabDescriptor {
            metadata: Default::default(),
            label: label.into(),
            location: "file:/path/to/headless/plugin".into(),
            initial_cwd: None,
            configuration: BTreeMap::new(),
        };
        let info = harness
            .screen
            .pane_tabs_command(
                PaneTabsCommand::Mount {
                    pane_id: PaneId::Terminal(TerminalId::new(1)),
                    layout: PaneTabsLayout {
                        active: 1,
                        tabs: vec![descriptor("Terminal"), descriptor("Plugin")],
                    },
                    existing: 0,
                },
                CLIENT,
            )
            .unwrap()
            .unwrap();
        let generation = harness
            .plugin
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::LoadPaneTab {
                    id,
                    index: 1,
                    generation,
                    ..
                } if id == info.id => Some(generation),
                _ => None,
            })
            .expect("selecting the unloaded slot loads it");
        harness
            .screen
            .pane_tab_loaded(info.id, 1, generation, Ok((PLUGIN, headless_run())))
            .unwrap();
        let shown = |harness: &Harness| {
            harness
                .screen
                .core
                .tabs
                .get(&TabId::new(0))
                .and_then(|tab| tab.pane_tabs_info(info.id))
                .map(|info| info.pane_id)
        };
        assert_eq!(shown(&harness), Some(PaneId::Plugin(PLUGIN)));
        if close_before_unload {
            harness
                .screen
                .core
                .tabs
                .get_mut(&TabId::new(0))
                .unwrap()
                .close_pane_tab_child(info.id, 1)
                .unwrap();
            assert!(harness.has_pane(PLUGIN), "the blank slot keeps the pane");
        }

        harness.unloaded(PLUGIN, &mut HashMap::new());

        assert_eq!(
            shown(&harness),
            Some(PaneId::Plugin(PLUGIN)),
            "the container must survive"
        );
        assert!(
            harness.has_pane(PLUGIN),
            "the container's blank slot must not be removed"
        );
        let selected = harness
            .screen
            .pane_tabs_command(
                PaneTabsCommand::Select {
                    id: info.id,
                    index: 0,
                },
                CLIENT,
            )
            .unwrap()
            .unwrap();
        assert_eq!(selected.active, 0);
        assert_eq!(selected.pane_id, PaneId::Terminal(TerminalId::new(1)));
    }
}

fn unloads_of(harness: &Harness, plugin: PluginId) -> usize {
    harness
        .plugin
        .try_iter()
        .filter(|(instruction, _)| matches!(instruction, PluginInstruction::Unload(id) if *id == plugin))
        .count()
}

/// Any plugin pane can be mounted into pane tabs (`PaneTabsCommand::Mount`), not only one a
/// layout placed: here, one a launch opened. When it reloads without its declaration it keeps
/// running headless, so it leaves its pane tab without the unload that closing the pane tab
/// sends.
#[test]
fn a_mounted_plugin_pane_that_goes_paneless_leaves_its_pane_tab_and_keeps_running() {
    let mut harness = Harness::new();
    let (placed, _answer) = harness.add_plugin(PLUGIN);
    assert!(placed && harness.has_pane(PLUGIN));
    let descriptor = |label: &str| PaneTabDescriptor {
        metadata: Default::default(),
        label: label.into(),
        location: "file:/path/to/headless/plugin".into(),
        initial_cwd: None,
        configuration: BTreeMap::new(),
    };
    let info = harness
        .screen
        .pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: PaneId::Plugin(PLUGIN),
                layout: PaneTabsLayout {
                    active: 0,
                    tabs: vec![descriptor("Plugin"), descriptor("Other")],
                },
                existing: 0,
            },
            CLIENT,
        )
        .unwrap()
        .unwrap();
    unloads_of(&harness, PLUGIN);
    harness.pty_instructions();

    harness.paneless(PLUGIN);

    assert_eq!(
        unloads_of(&harness, PLUGIN),
        0,
        "a headless plugin is not unloaded"
    );
    assert!(!closes_pty_pane(&harness.pty_instructions(), PLUGIN));
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    let tabs = harness
        .screen
        .core
        .tabs
        .get(&TabId::new(0))
        .and_then(|tab| tab.pane_tabs_info(info.id))
        .expect("the pane tabs survive");
    assert!(tabs
        .tabs
        .iter()
        .all(|slot| slot.pane_id() != Some(PaneId::Plugin(PLUGIN))));
}

/// The pane tabs container that showed a plugin keeps its id as a blank slot after the plugin
/// goes headless. That pane is the container's: an instruction naming the id acts on it, and
/// closing it by id must not be taken for unloading the headless plugin.
#[test]
fn a_blank_pane_tab_slot_keeps_its_id_for_the_container_after_the_plugin_goes_headless() {
    let mut harness = Harness::new();
    let (placed, _answer) = harness.add_plugin(PLUGIN);
    assert!(placed && harness.has_pane(PLUGIN));
    let descriptor = |label: &str| PaneTabDescriptor {
        metadata: Default::default(),
        label: label.into(),
        location: "file:/path/to/headless/plugin".into(),
        initial_cwd: None,
        configuration: BTreeMap::new(),
    };
    harness
        .screen
        .pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: PaneId::Plugin(PLUGIN),
                layout: PaneTabsLayout {
                    active: 0,
                    tabs: vec![descriptor("Plugin"), descriptor("Other")],
                },
                existing: 0,
            },
            CLIENT,
        )
        .unwrap()
        .unwrap();

    harness.paneless(PLUGIN);

    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(harness.has_pane(PLUGIN), "the container keeps the id");
    assert!(
        !harness.screen.closes_by_unloading(PLUGIN),
        "closing the container's pane is not unloading the plugin"
    );
    assert_eq!(harness.screen.headless_plugin_error(PLUGIN), None);
}

#[test]
fn a_reload_reclaims_its_blank_tiled_pane_tab_without_creating_a_duplicate() {
    let mut harness = Harness::new();
    harness.land_layout_with(PLUGIN);
    let pane = PaneId::Plugin(PLUGIN);
    let sibling = PluginId::new(8);
    let descriptor = |label: &str| PaneTabDescriptor {
        metadata: Default::default(),
        label: label.into(),
        location: "file:/path/to/headless/plugin".into(),
        initial_cwd: None,
        configuration: BTreeMap::new(),
    };
    let mounted = harness
        .screen
        .pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: pane,
                layout: PaneTabsLayout {
                    active: 0,
                    tabs: vec![descriptor("Plugin"), descriptor("Sibling")],
                },
                existing: 0,
            },
            CLIENT,
        )
        .unwrap()
        .unwrap();
    harness
        .screen
        .pane_tab_loaded(mounted.id, 1, 0, Ok((sibling, headless_run())))
        .unwrap();
    let tab = harness.screen.core.tabs.get_mut(&LAYOUT_TAB).unwrap();
    tab.focus_pane_with_id(pane, false, false, CLIENT).unwrap();
    let geometry = tab.get_pane_with_id(pane).unwrap().current_geom();
    let original = tab.pane_tabs_info(mounted.id).unwrap();
    harness.paneless(PLUGIN);

    // The ledger asks for a floating pane in the launch tab; the surviving slot wins.
    let (placed, rx) = harness.add_plugin(PLUGIN);
    assert!(placed);
    assert_eq!(answer(rx).error_message, None);
    assert_eq!(
        harness
            .screen
            .core
            .tabs
            .values()
            .flat_map(|tab| tab.get_all_pane_ids())
            .filter(|id| *id == pane)
            .count(),
        1
    );
    let tab = harness.screen.core.tabs.get_mut(&LAYOUT_TAB).unwrap();
    let restored = tab.pane_tabs_info(mounted.id).unwrap();
    assert_eq!(restored.pane_id, pane);
    assert_eq!(restored.active, original.active);
    assert_eq!(restored.tabs[0].plugin_id, Some(PLUGIN));
    assert_eq!(restored.tabs[0].state, PaneTabLoadState::Loading);
    assert_eq!(restored.tabs[1], original.tabs[1]);
    assert_eq!(tab.get_pane_with_id(pane).unwrap().current_geom(), geometry);
    assert_eq!(tab.get_active_pane_id(CLIENT), Some(pane));
    assert!(tab.get_tiled_panes().any(|(id, _)| *id == pane));
    tab.pane_tab_load_state(PLUGIN, PaneTabLoadState::Ready)
        .unwrap();
    assert_eq!(
        tab.pane_tabs_info(mounted.id).unwrap().tabs[0].state,
        PaneTabLoadState::Ready
    );
    tab.close_pane_tab_child(mounted.id, 0).unwrap();
    let closed = tab.pane_tabs_info(mounted.id).unwrap();
    assert_eq!(closed.tabs[0].plugin_id, None);
    assert_eq!(closed.tabs[1], original.tabs[1]);
    assert!(tab.has_pane_with_pid(&PaneId::Plugin(sibling)));
    let unloaded: Vec<_> = harness
        .plugin
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Unload(id) => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(unloaded, [PLUGIN]);
}

/// A reload that declares a pane again takes the plugin out of the background registry: with a
/// pane in a tab it hears pane and tab events as any plugin pane does, and a registration left
/// behind would keep it hearing every other tab's too.
#[test]
fn a_reload_that_declares_a_pane_again_leaves_the_background_registry() {
    let mut harness = Harness::new();
    let other = PluginId::new(8);
    harness.paneless(PLUGIN);
    for plugin in [PLUGIN, other] {
        harness.screen.core.background_plugin_subscriptions.insert(
            (plugin, CLIENT),
            HashSet::from([yinz_types::data::EventType::PaneUpdate]),
        );
    }

    let (placed, _rx) = harness.add_plugin(PLUGIN);

    assert!(placed && harness.has_pane(PLUGIN));
    assert_eq!(
        harness
            .screen
            .core
            .background_plugin_subscriptions
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        vec![(other, CLIENT)],
        "only the reloaded plugin leaves the registry"
    );
}

/// An `AddPlugin` for a plugin that never ran headless leaves its registration alone: a plugin
/// with no tab hears pane and tab events through the registry whether it has a pane or not.
#[test]
fn an_add_plugin_for_a_plugin_that_was_never_headless_keeps_its_registration() {
    let mut harness = Harness::new();
    harness.screen.core.background_plugin_subscriptions.insert(
        (PLUGIN, CLIENT),
        HashSet::from([yinz_types::data::EventType::PaneUpdate]),
    );

    let (placed, _rx) = harness.add_plugin(PLUGIN);

    assert!(placed);
    assert!(harness
        .screen
        .core
        .background_plugin_subscriptions
        .contains_key(&(PLUGIN, CLIENT)));
}

const OWNER: PluginId = PluginId::new(3);

impl Harness {
    /// A left/right multipane in tab 0 of the plugin `OWNER` and `child`, the way a plugin
    /// composes itself with a slot, with the client's keyboard on `child`.
    fn compose_with(&mut self, child: PaneId) -> [PaneId; 2] {
        use yinz_types::multipane::*;
        let children = [PaneId::Plugin(OWNER), child];
        let placement = OverlayPlacement::dismissible(None);
        let tab = self.screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
        for pane in children {
            tab.new_pane(
                pane,
                None,
                None,
                false,
                true,
                NewPanePlacement::Overlay(placement.clone()),
                Some(CLIENT),
                None,
            )
            .unwrap();
        }
        self.screen
            .multipane_command(
                MultipaneOperation::Create {
                    children,
                    split: MultipaneSplit {
                        direction: MultipaneDirection::LeftRight,
                        ratio: 5000,
                    },
                    placement,
                    focus: Some(1),
                    min_cells: 0,
                },
                CLIENT,
            )
            .unwrap();
        assert_eq!(self.screen.active_pane_id(CLIENT), Some(child));
        self.pty_instructions();
        children
    }

    fn multipane_of(&self, pane: PaneId) -> Option<yinz_types::multipane::MultipaneInfo> {
        self.screen
            .tab_containing_pane(pane)
            .and_then(|tab| tab.multipane_info(pane))
    }
}

/// A slot held for a multipane child that will not have a pane there is given up: it leaves the
/// container, whose owner stays as its only pane and gets the keyboard the slot had. The pty frees
/// the held terminal, and nothing asks it to close a plugin.
#[test]
fn a_given_up_multipane_slot_leaves_its_owner_alone_in_the_container() {
    let mut harness = Harness::new();
    let slot = PaneId::Terminal(TerminalId::new(5));
    let [owner, _] = harness.compose_with(slot);
    let id = harness.multipane_of(owner).unwrap().id;

    harness
        .screen
        .give_up_slot(slot, &mut harness.pending)
        .unwrap();

    assert!(harness
        .screen
        .multipane_command(yinz_types::multipane::MultipaneOperation::Get(id), CLIENT)
        .unwrap()
        .is_none());
    assert!(harness.screen.tab_containing_pane(slot).is_none());
    assert!(harness.has_pane(OWNER), "the owner stays");
    assert_eq!(
        harness.multipane_of(owner),
        None,
        "one pane is no multipane"
    );
    assert!(harness
        .screen
        .core
        .tabs
        .get(&TabId::new(0))
        .unwrap()
        .pane_is_overlay(owner));
    assert_eq!(harness.screen.active_pane_id(CLIENT), Some(owner));
    assert!(harness.screen.core.destroyed_panes.contains(&slot));
    let pty = harness.pty_instructions();
    assert!(
        matches!(pty.as_slice(), [PtyInstruction::ClosePane(closed, _)] if *closed == slot),
        "only the held terminal is freed: {pty:?}"
    );
    assert!(!closes_pty_pane(&pty, OWNER));
}

/// A plugin in a multipane slot that reloads without a pane gives the slot up the same way, and
/// keeps running: nothing is sent to the pty, which would unload it.
#[test]
fn a_multipane_child_that_goes_paneless_leaves_its_container_without_a_pty_close() {
    let mut harness = Harness::new();
    let [owner, child] = harness.compose_with(PaneId::Plugin(PLUGIN));

    harness.paneless(PLUGIN);

    assert!(!harness.has_pane(PLUGIN));
    assert!(harness.has_pane(OWNER));
    assert_eq!(harness.multipane_of(owner), None);
    assert_eq!(harness.screen.active_pane_id(CLIENT), Some(owner));
    assert!(harness.screen.core.destroyed_panes.contains(&child));
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(
        harness.pty_instructions().is_empty(),
        "a headless plugin is not unloaded"
    );
}

/// A slot whose container is gone by the time it is given up closes as any `ClosePane` closes
/// it, freeing what it held.
#[test]
fn a_given_up_slot_outside_a_multipane_closes_as_usual() {
    let mut harness = Harness::new();
    let slot = PaneId::Terminal(TerminalId::new(5));
    // What `multipanes::reserve` holds a slot with: the default shell, held before it starts.
    let held_shell = RunCommand {
        command: PathBuf::from("/bin/sh"),
        hold_on_start: true,
        hold_on_close: true,
        ..Default::default()
    };
    harness
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .new_pane(
            slot,
            None,
            Some(Run::Command(held_shell)),
            false,
            true,
            NewPanePlacement::Overlay(OverlayPlacement::dismissible(None)),
            Some(CLIENT),
            None,
        )
        .unwrap();
    harness.pty_instructions();

    harness
        .screen
        .give_up_slot(slot, &mut harness.pending)
        .unwrap();

    assert!(harness.screen.tab_containing_pane(slot).is_none());
    assert!(matches!(
        harness.pty_instructions().as_slice(),
        [PtyInstruction::ClosePane(closed, _)] if *closed == slot
    ));
    // The held shell never ran, so nothing exited: no `pane_exit` hook.
    let hooks: Vec<_> = harness
        .plugin
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::RunHook { point, pane_id, .. } => Some((point, pane_id)),
            _ => None,
        })
        .collect();
    assert!(hooks.is_empty(), "{hooks:?}");
}

/// A plugin shown as a pane tab in a multipane slot that goes paneless closes its pane tab, as it
/// does outside a multipane: the pane tabs container keeps its blank slot and its place in the
/// multipane. Taking the member out would leave the pane tabs naming a pane that is gone.
#[test]
fn a_pane_tab_child_in_a_multipane_slot_that_goes_paneless_keeps_the_container() {
    let mut harness = Harness::new();
    let [owner, child] = harness.compose_with(PaneId::Plugin(PLUGIN));
    let descriptor = |label: &str| PaneTabDescriptor {
        metadata: Default::default(),
        label: label.into(),
        location: "file:/path/to/headless/plugin".into(),
        initial_cwd: None,
        configuration: BTreeMap::new(),
    };
    let info = harness
        .screen
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .mount_pane_tabs(
            child,
            PaneTabsLayout {
                active: 0,
                tabs: vec![descriptor("Plugin"), descriptor("Other")],
            },
            0,
            CLIENT,
        )
        .unwrap();
    harness.pty_instructions();

    harness.paneless(PLUGIN);

    let tab = harness.screen.core.tabs.get(&TabId::new(0)).unwrap();
    let tabs = tab.pane_tabs_info(info.id).expect("the pane tabs survive");
    assert_eq!(
        tabs.pane_id, child,
        "the blank slot keeps the container's pane"
    );
    assert!(tabs.tabs.iter().all(|slot| slot.pane_id() != Some(child)));
    assert!(tab.has_pane_with_pid(&child));
    assert_eq!(
        harness.multipane_of(owner).map(|info| info.children),
        Some([owner, child]),
        "the container keeps its place in the multipane"
    );
    assert!(harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    assert!(
        !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
        "a headless plugin is not unloaded"
    );
    assert_eq!(
        unloads_of(&harness, PLUGIN),
        0,
        "nor is it unloaded with its pane tab"
    );
}

/// Answers arriving through the screen thread, each under the label of the request it ends.
pub(super) struct Answers(Watched<Vec<(String, yinz_bus::route::ActionCompletionResult)>>);

impl Answers {
    pub(super) fn new() -> Self {
        Answers(Watched::new(vec![]))
    }

    /// A completion whose answer is recorded under `label` once the screen gives it.
    pub(super) fn completion(&self, label: &str) -> Option<NotificationEnd> {
        let (completion, rx) = completion();
        let answers = self.0.clone();
        let label = label.to_owned();
        std::thread::spawn(move || {
            if let Ok(result) = rx.blocking_recv() {
                answers.lock().push((label, result));
            }
        });
        Some(completion)
    }

    pub(super) fn wait_for(
        &self,
        count: usize,
    ) -> Vec<(String, yinz_bus::route::ActionCompletionResult)> {
        self.0.wait_until(
            &format!("{count} answers"),
            yinz_test_support::default_timeout(),
            |answers| (answers.len() >= count).then(|| answers.clone()),
        )
    }
}

/// `yinz action close-pane --pane-id plugin_N` sends `CloseFocus` with a `Pane` target. For a headless
/// plugin it unloads the plugin and answers, as `ClosePane` does, through the screen thread's
/// dispatch rather than only through `close_pane_from_instruction`.
#[test]
fn closing_a_headless_plugin_by_id_through_the_screen_thread_unloads_it() {
    let mut mock = MockScreen::new(SIZE);
    let pty_receiver = mock.pty_receiver.take().unwrap();
    let pty = Watched::new(vec![]);
    let pty_thread = log_actions_in_thread!(pty, PtyInstruction::Exit, pty_receiver);
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    mock.to_screen
        .send(ScreenInstruction::PluginPaneless {
            plugin_id: PLUGIN,
            run: Box::new(headless_run()),
            completion: None,
        })
        .unwrap();
    mock.to_screen
        .send(ScreenInstruction::CloseFocus {
            target: PaneTarget::Pane(PaneId::Plugin(PLUGIN)),
            completion: answers.completion("close"),
        })
        .unwrap();

    let answered = answers.wait_for(1);
    pty.wait_until(
        "the headless plugin's unload",
        yinz_test_support::default_timeout(),
        |instructions| closes_pty_pane(instructions, PLUGIN).then_some(()),
    );
    mock.teardown(vec![pty_thread, screen_thread]);
    assert_eq!(answered[0].1.exit_status, None, "{answered:?}");
    assert_eq!(answered[0].1.error_message, None, "{answered:?}");
}

/// A close by id for a pane that never existed says so, instead of succeeding.
#[test]
fn closing_a_pane_id_that_never_existed_is_an_error() {
    let mut mock = MockScreen::new(SIZE);
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    for pane_id in [
        PaneId::Plugin(PLUGIN),
        PaneId::Terminal(TerminalId::new(99)),
    ] {
        mock.to_screen
            .send(ScreenInstruction::CloseFocus {
                target: PaneTarget::Pane(pane_id),
                completion: answers.completion(&format!("{pane_id:?}")),
            })
            .unwrap();
    }
    let answered = answers.wait_for(2);
    mock.teardown(vec![screen_thread]);
    for (label, result) in answered {
        assert_eq!(result.exit_status, Some(1), "{label}");
        assert!(
            result
                .error_message
                .as_deref()
                .is_some_and(|error| error.contains("not found")),
            "{label}: {result:?}"
        );
    }
}

/// A pane-targeted instruction whose (operation, target kind) pair no producer sends is refused
/// with an error naming both, instead of reaching a handler written for another kind.
#[test]
fn unsent_pane_target_combinations_are_refused_naming_the_operation_and_kind() {
    let mut mock = MockScreen::new(SIZE);
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    let target = PaneTarget::PaneUnreported(PaneId::Terminal(TerminalId::new(0)));
    let c = |operation: &str| answers.completion(operation);
    let refused = vec![
        ScreenInstruction::Scroll {
            target,
            motion: ScrollMotion::HalfPageUp,
            completion: c("Scroll HalfPageUp"),
        },
        ScreenInstruction::Scroll {
            target,
            motion: ScrollMotion::HalfPageDown,
            completion: c("Scroll HalfPageDown"),
        },
        ScreenInstruction::MovePane {
            target,
            movement: PaneMovement::Previous,
            completion: c("MovePane Previous"),
        },
        ScreenInstruction::EditScrollback {
            target,
            ansi: true,
            completion: c("EditScrollback with ANSI"),
        },
        ScreenInstruction::UndoRenamePane {
            target,
            completion: c("UndoRenamePane"),
        },
        ScreenInstruction::TogglePanePinned {
            target,
            completion: c("TogglePanePinned"),
        },
        ScreenInstruction::ToggleFullscreen {
            target,
            no_ui: true,
            completion: c("ToggleFullscreen without UI"),
        },
        ScreenInstruction::CloseFocus {
            target,
            completion: c("CloseFocus"),
        },
    ];
    let count = refused.len();
    for instruction in refused {
        mock.to_screen.send(instruction).unwrap();
    }
    let answered = answers.wait_for(count);
    mock.teardown(vec![screen_thread]);
    assert_eq!(answered.len(), count, "{answered:?}");
    for (operation, result) in answered {
        assert_eq!(result.exit_status, Some(1), "{operation}");
        assert_eq!(
            result.error_message,
            Some(format!(
                "{operation} does not accept a PaneUnreported target"
            )),
            "{operation}"
        );
    }
}

/// A tab-targeted instruction whose (operation, target kind) pair no producer sends is refused
/// with an error naming both, instead of reaching a handler that reads another index type.
#[test]
fn unsent_tab_target_combinations_are_refused_naming_the_operation_and_kind() {
    use yinz_types::geometry::Direction;
    use yinz_types::internal_ids::{TabNumber, TabPosition};
    let mut mock = MockScreen::new(SIZE);
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    let client = ClientId::new(1);
    let c = |label: &str| answers.completion(label);
    let refused = vec![
        (
            "GoToTab does not accept a Focused target",
            ScreenInstruction::GoToTab {
                tab: TabTarget::Focused(client),
                client: Some(client),
                completion: c("GoToTab does not accept a Focused target"),
            },
        ),
        (
            "CloseTab does not accept a Number target",
            ScreenInstruction::CloseTab {
                tab: TabTarget::Number(TabNumber::new(1)),
                completion: c("CloseTab does not accept a Number target"),
            },
        ),
        (
            "RenameTab does not accept a Position target",
            ScreenInstruction::RenameTab {
                tab: TabTarget::Position(TabPosition::new(0)),
                name: b"name".to_vec(),
                completion: c("RenameTab does not accept a Position target"),
            },
        ),
        (
            "UndoRenameTab does not accept a Number target",
            ScreenInstruction::UndoRenameTab {
                tab: TabTarget::Number(TabNumber::new(1)),
                completion: c("UndoRenameTab does not accept a Number target"),
            },
        ),
        (
            "ToggleActiveSyncTab does not accept a Position target",
            ScreenInstruction::ToggleActiveSyncTab {
                tab: TabTarget::Position(TabPosition::new(0)),
                completion: c("ToggleActiveSyncTab does not accept a Position target"),
            },
        ),
        (
            "ToggleFloatingPanes does not accept a Number target",
            ScreenInstruction::ToggleFloatingPanes {
                tab: TabTarget::Number(TabNumber::new(1)),
                default_shell: None,
                completion: c("ToggleFloatingPanes does not accept a Number target"),
            },
        ),
        (
            "SwapLayout does not accept a Position target",
            ScreenInstruction::SwapLayout {
                tab: TabTarget::Position(TabPosition::new(0)),
                direction: SwapDirection::Next,
                completion: c("SwapLayout does not accept a Position target"),
            },
        ),
        (
            "MoveTab Up does not accept a Focused target",
            ScreenInstruction::MoveTab {
                tab: TabTarget::Focused(client),
                direction: Direction::Up,
                completion: c("MoveTab Up does not accept a Focused target"),
            },
        ),
        (
            "BreakPanesToTab does not accept a Number target",
            ScreenInstruction::BreakPanesToTab {
                pane_ids: vec![PaneId::Terminal(TerminalId::new(0))],
                tab: TabTarget::Number(TabNumber::new(1)),
                should_change_focus_to_target_tab: false,
                client_id: client,
                completion_tx: c("BreakPanesToTab does not accept a Number target"),
            },
        ),
    ];
    let count = refused.len();
    for (_, instruction) in refused {
        mock.to_screen.send(instruction).unwrap();
    }
    let answered = answers.wait_for(count);
    mock.teardown(vec![screen_thread]);
    assert_eq!(answered.len(), count, "{answered:?}");
    for (expected, result) in answered {
        assert_eq!(result.exit_status, Some(1), "{expected}");
        assert_eq!(result.error_message.as_deref(), Some(expected.as_str()));
    }
}

/// Every request that needs a headless plugin's pane is refused with the reason: none succeeds
/// as if the pane had been acted on, and none waits for a pane that never comes.
#[test]
fn requests_for_a_headless_plugins_pane_say_it_runs_headless() {
    use yinz_types::data::PaneTree;
    use yinz_types::geometry::{Direction, FloatingPaneCoordinates, ResizeStrategy};
    let mut mock = MockScreen::new(SIZE);
    let screen_thread = mock.run(None, vec![]);
    let answers = Answers::new();
    let headless = PaneId::Plugin(PLUGIN);
    let terminal = PaneId::Terminal(TerminalId::new(0));
    mock.to_screen
        .send(ScreenInstruction::PluginPaneless {
            plugin_id: PLUGIN,
            run: Box::new(headless_run()),
            completion: None,
        })
        .unwrap();
    let c = |label: &str| answers.completion(label);
    let requests = vec![
        ScreenInstruction::RenamePane {
            target: PaneTarget::PaneUnreported(headless),
            name: b"name".to_vec(),
            completion: c("rename"),
        },
        ScreenInstruction::RenamePane {
            target: PaneTarget::Pane(headless),
            name: b"name".to_vec(),
            completion: c("rename by id"),
        },
        ScreenInstruction::UndoRenamePane {
            target: PaneTarget::Pane(headless),
            completion: c("undo rename"),
        },
        ScreenInstruction::TogglePanePinned {
            target: PaneTarget::Pane(headless),
            completion: c("pin"),
        },
        ScreenInstruction::TogglePaneEmbedOrFloating {
            target: PaneTarget::Pane(headless),
            completion: c("float"),
        },
        ScreenInstruction::ToggleFullscreen {
            target: PaneTarget::Pane(headless),
            no_ui: false,
            completion: c("fullscreen"),
        },
        ScreenInstruction::Scroll {
            target: PaneTarget::Pane(headless),
            motion: ScrollMotion::Up,
            completion: c("scroll"),
        },
        ScreenInstruction::ResizePane {
            target: PaneTarget::Pane(headless),
            strategy: ResizeStrategy::new(Resize::Increase, None),
            completion: c("resize"),
        },
        ScreenInstruction::MovePane {
            target: PaneTarget::Pane(headless),
            movement: PaneMovement::next_or(Some(Direction::Left)),
            completion: c("move"),
        },
        ScreenInstruction::EditScrollback {
            target: PaneTarget::Pane(headless),
            ansi: false,
            completion: c("edit scrollback"),
        },
        ScreenInstruction::WriteToPaneId(b"x".to_vec(), headless, c("write")),
        ScreenInstruction::TogglePaneBorderless(headless, c("borderless")),
        ScreenInstruction::SetPaneAgent(headless, None, c("agent")),
        ScreenInstruction::StackPanes(vec![terminal, headless], CLIENT, c("stack")),
        ScreenInstruction::ArrangePanes(
            PaneTree::Row(vec![
                (1, PaneTree::Pane(terminal)),
                (1, PaneTree::Column(vec![(1, PaneTree::Pane(headless))])),
            ]),
            c("arrange"),
        ),
        ScreenInstruction::BreakPanesToNewTab {
            pane_ids: vec![headless],
            default_shell: None,
            should_change_focus_to_new_tab: true,
            new_tab_name: None,
            client_id: CLIENT,
            completion_tx: c("break to a new tab"),
        },
        ScreenInstruction::ChangeFloatingPanesCoordinates(
            vec![(headless, FloatingPaneCoordinates::default())],
            false,
            c("coordinates"),
        ),
        ScreenInstruction::ReplacePaneWithExistingPane(terminal, headless, false, c("replace")),
    ];
    let count = requests.len();
    for request in requests {
        mock.to_screen.send(request).unwrap();
    }

    let answered = answers.wait_for(count);
    mock.teardown(vec![screen_thread]);
    for (label, result) in answered {
        assert_eq!(result.exit_status, Some(1), "{label}: {result:?}");
        assert_eq!(
            result.error_message.as_deref(),
            Some("plugin 7 runs headless: it declares no pane"),
            "{label}"
        );
    }
}

/// A request parked for a plugin pane still being placed is refused once the plugin turns out
/// to be headless, instead of ending as if it had been done.
#[test]
fn a_request_parked_for_the_pane_is_refused_when_the_plugin_turns_out_headless() {
    let mut harness = Harness::new();
    let (completion, rx) = completion();
    harness
        .pending
        .waiting_for_pane
        .entry(PaneId::Plugin(PLUGIN))
        .or_default()
        .push(ScreenInstruction::SetPaneAgent(
            PaneId::Plugin(PLUGIN),
            None,
            Some(completion),
        ));

    harness.paneless(PLUGIN);

    let result = answer(rx);
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(
        result.error_message.as_deref(),
        Some("plugin 7 runs headless: it declares no pane")
    );
    assert!(
        !closes_pty_pane(&harness.pty_instructions(), PLUGIN),
        "a refused request must not unload the plugin"
    );
}

#[test]
fn successful_reload_refreshes_headless_locations_without_losing_alias_metadata() {
    use yinz_types::input::layout::PluginAlias;

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("v1");
    let second = dir.path().join("v2");
    let current = dir.path().join("current");
    for root in [&first, &second] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(
            root.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"/usr/bin/true\"",
        )
        .unwrap();
    }
    std::os::unix::fs::symlink(&first, &current).unwrap();
    let url = format!("file:{}", current.join("plugin.kdl").display());
    let original = run(&url).get_run_plugin().unwrap();
    std::fs::remove_file(&current).unwrap();
    std::os::unix::fs::symlink(&second, &current).unwrap();
    let resolved = run(&url).get_run_plugin().unwrap();

    for alias in [false, true] {
        let mut harness = Harness::new();
        let recorded = if alias {
            RunPluginOrAlias::Alias(PluginAlias {
                name: "current".into(),
                configuration: Some(original.configuration.clone()),
                initial_cwd: Some(dir.path().to_owned()),
                run_plugin: Some(original.clone()),
            })
        } else {
            RunPluginOrAlias::RunPlugin(original.clone())
        };
        harness
            .screen
            .plugin_paneless(PLUGIN, recorded.clone(), None, &mut harness.pending)
            .unwrap();
        harness
            .screen
            .update_plugin_location(PLUGIN, resolved.location.clone());
        let updated = &harness.screen.core.paneless_plugins[&PLUGIN];
        let mut expected = original.clone();
        expected.location = resolved.location.clone();
        assert_eq!(updated.get_run_plugin().unwrap(), expected);
        if let (RunPluginOrAlias::Alias(before), RunPluginOrAlias::Alias(after)) =
            (&recorded, updated)
        {
            assert_eq!(before.name, after.name);
            assert_eq!(before.configuration, after.configuration);
            assert_eq!(before.initial_cwd, after.initial_cwd);
        }
        let result = answer(launch_or_focus(&mut harness, recorded));
        assert_eq!(result.affected_pane_id, Some(PaneId::Plugin(PLUGIN)));
        assert!(!loads_another(&harness.pty_instructions()));
        assert_eq!(relaunches(&harness), vec![(PLUGIN, CLIENT)]);

        harness.unloaded(PLUGIN, &mut HashMap::new());
        harness
            .screen
            .update_plugin_location(PLUGIN, resolved.location.clone());
        assert!(!harness.screen.core.paneless_plugins.contains_key(&PLUGIN));
    }
}

#[test]
fn attachment_generation_layout_lands_after_requester_departure() {
    use yinz_types::render_negotiation::AttachmentGeneration;
    let mut harness = Harness::new();
    let old = ClientId::for_attachment(2, AttachmentGeneration([1; 16]));
    let owners = harness.screen.core.bus.senders.session.clone();
    owners.register_attachment(CLIENT);
    owners.register_attachment(old);
    harness.screen.add_client(old).unwrap();
    owners.retire_attachment(old);
    harness.screen.remove_client(old).unwrap();
    let other = ClientId::new(3);
    owners.register_attachment(other);
    harness.screen.add_client(other).unwrap();
    harness.land_layout_for(PLUGIN, old);
    for client in [old, other, CLIENT] {
        harness
            .screen
            .handle_plugin_render_assets(vec![PluginRenderAsset::new(
                PLUGIN,
                client,
                b"ready".to_vec(),
            )])
            .unwrap();
        assert_eq!(
            harness
                .screen
                .core
                .render_blocker
                .blocking_plugins
                .contains_key(&(PLUGIN, CLIENT)),
            client != CLIENT
        );
    }
}

fn add_compact_tooltip(harness: &mut Harness, actor: ClientId) -> bool {
    harness
        .screen
        .add_plugin(
            true,
            Some(true),
            false,
            ReplacedPane::Suppress,
            run("yinz:compact-bar"),
            Some("Normal".into()),
            None,
            PLUGIN,
            None,
            None,
            false,
            None,
            Some(false),
            Some(actor),
            None,
            None,
            &mut harness.pending,
        )
        .unwrap()
}

#[test]
fn compact_tooltip_rejects_recycled_attachment_before_placement() {
    let mut harness = Harness::new();
    let stale =
        ClientId::for_attachment(1, yinz_types::internal_ids::AttachmentGeneration([7; 16]));
    let peer = ClientId::new(2);
    harness.screen.add_client(peer).unwrap();
    harness.screen.remove_client(CLIENT).unwrap();
    harness.screen.add_client(stale).unwrap();
    harness.screen.remove_client(stale).unwrap();
    harness.screen.add_client(CLIENT).unwrap();
    assert!(!add_compact_tooltip(&mut harness, stale));
    assert!(!harness.has_pane(PLUGIN));
    assert!(harness.pending.waiting_for_client.is_empty());
    assert!(closes_pty_pane(&harness.pty_instructions(), PLUGIN));
}

#[test]
fn compact_tooltip_is_local_across_tabs_and_absent_from_persistent_slots() {
    let mut harness = Harness::new();
    let peer = ClientId::new(2);
    harness.screen.add_client(peer).unwrap();
    assert!(add_compact_tooltip(&mut harness, CLIENT));
    let screen = &mut harness.screen;
    let id = PaneId::Plugin(PLUGIN);
    let tab_id = TabId::new(0);
    let tab = &screen.core.tabs[&tab_id];
    let run = tab.get_pane_with_id(id).unwrap().invoked_with().clone();
    assert_eq!(tab.find_plugin_by(|_, r| r == &run), None);
    for purpose in [
        crate::screen::LayoutPurpose::Dump,
        crate::screen::LayoutPurpose::SessionSave,
        crate::screen::LayoutPurpose::Warp,
    ] {
        let (tiled, floating, _) = screen.tab_panes_for_layout(tab_id, tab, false, purpose);
        assert!(floating.is_empty());
        assert_eq!(tiled.len(), 1);
    }
    assert!(
        matches!(screen.prepare_pane_group(Some(id),CLIENT),Err(reason) if reason.contains("attachment"))
    );
    let (_, terminals, warp) = screen
        .check_tab_can_be_warped(Some(tab_id), CLIENT)
        .unwrap();
    assert_eq!(terminals, vec![TerminalId::new(1)]);
    assert!(!warp.slots.contains(&id));
    assert!(!screen
        .targeted_plugin_ids(peer, EventType::TabUpdate)
        .contains(&PLUGIN));
    new_tab(screen, 2, LAYOUT_TAB);
    assert_eq!(
        screen
            .targeted_plugin_ids(CLIENT, EventType::TabUpdate)
            .iter()
            .filter(|p| **p == PLUGIN)
            .count(),
        1
    );
    screen.remove_client(CLIENT).unwrap();
    assert!(!harness.has_pane(PLUGIN));
}

#[test]
fn compact_tooltip_retires_before_migration_inventory() {
    let mut harness = Harness::new();
    assert!(add_compact_tooltip(&mut harness, CLIENT));
    let (reply, _result) = crossbeam::channel::bounded(1);
    harness
        .screen
        .session_migration(yinz_bus::migration::ScreenRequest::PrepareUpdate {
            operation: uuid::Uuid::new_v4().to_string(),
            client: CLIENT,
            reply,
        });
    assert!(!harness.has_pane(PLUGIN));
    let (_, _, terminals, _) = harness.screen.migration_inventory(CLIENT).unwrap();
    assert_eq!(terminals, vec![TerminalId::new(1)]);
}

#[test]
fn compact_tooltip_override_requires_an_ordinary_allocation_then_reuses_it() {
    let mut harness = Harness::new();
    assert!(add_compact_tooltip(&mut harness, CLIENT));
    let tab = harness.screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    let owned = PaneId::Plugin(PLUGIN);
    let ordinary = PluginId::new(9);
    let plugin = run("yinz:compact-bar");
    let layout = TiledPaneLayout::default();
    let slot = yinz_types::input::layout::FloatingPaneLayout {
        run: Some(Run::Plugin(plugin.clone())),
        ..Default::default()
    };
    let slots = vec![slot.clone()];
    let focus = tab.get_active_pane_id(CLIENT);
    assert!(
        crate::screen::find_already_running_panes(&layout, &slots, tab)
            .1
            .is_empty()
    );
    assert!(tab
        .validate_override_layout(
            &layout,
            &slots,
            &[],
            &[],
            &HashMap::new(),
            true,
            true,
            CLIENT
        )
        .is_err());
    assert_eq!(tab.get_active_pane_id(CLIENT), focus);
    for (retain, allocations) in [
        (true, HashMap::from([(plugin.clone(), vec![ordinary])])),
        (true, HashMap::new()),
        (false, HashMap::new()),
    ] {
        tab.override_layout(
            layout.clone(),
            slots.clone(),
            None,
            None,
            vec![],
            vec![],
            allocations,
            true,
            retain,
            CLIENT,
            None,
        )
        .unwrap();
        assert_eq!(tab.find_plugin(&plugin), Some(PaneId::Plugin(ordinary)));
        assert_eq!(tab.get_pane_with_id(owned).is_some(), retain);
        assert_eq!(
            crate::screen::find_already_running_panes(&layout, &[slot.clone(), slot.clone()], tab)
                .1,
            vec![0]
        );
    }
}

#[test]
fn compact_tooltip_hidden_companion_rejects_group_warp_and_keeps_terminal() {
    use yinz_types::data::{WarpHiddenPane, WarpRelationships};
    let mut harness = Harness::new();
    assert!(add_compact_tooltip(&mut harness, CLIENT));
    let root = PaneId::Terminal(TerminalId::new(1));
    let child = PaneId::Plugin(PLUGIN);
    let tab = TabId::new(0);
    harness
        .screen
        .core
        .tabs
        .get_mut(&tab)
        .unwrap()
        .restore_warp_relationships(
            &[root, child],
            &WarpRelationships {
                hidden: vec![WarpHiddenPane {
                    pane: 1,
                    restored_by: Some(0),
                    is_scrollback_editor: false,
                }],
                stacks: vec![],
            },
        )
        .unwrap();
    harness.pty_instructions();
    assert!(
        matches!(harness.screen.prepare_pane_group(Some(root),CLIENT),Err(reason) if reason.contains("attachment"))
    );
    assert!(harness.pty_instructions().is_empty());
    let (_, terminals, prepared) = harness
        .screen
        .check_tab_can_be_warped(Some(tab), CLIENT)
        .unwrap();
    assert_eq!(terminals, vec![TerminalId::new(1)]);
    assert_eq!(prepared.slots, vec![root]);
    assert!(harness.has_pane(PLUGIN));
    harness.screen.retire_tooltips(Some(CLIENT));
    assert!(!harness.has_pane(PLUGIN));
    assert!(harness.screen.core.tabs[&tab]
        .get_pane_with_id(root)
        .is_some());
}

pub(super) fn mount_compact_tooltip(
    harness: &mut Harness,
    active: usize,
    slots: usize,
) -> yinz_types::pane_tabs::PaneTabsId {
    harness.screen.add_client(ClientId::new(2)).unwrap();
    assert!(add_compact_tooltip(harness, CLIENT));
    let descriptor = |label: &str, url: &str| PaneTabDescriptor {
        label: label.into(),
        location: url.into(),
        metadata: Default::default(),
        initial_cwd: None,
        configuration: BTreeMap::new(),
    };
    let mut tabs = vec![
        descriptor("Help", "yinz:compact-bar"),
        descriptor("Files", "yinz:strider"),
        descriptor("Other", "yinz:status-bar"),
    ];
    tabs[1].metadata.insert("saved".into(), true.into());
    tabs[1].configuration.insert("view".into(), "tree".into());
    tabs[1].initial_cwd = Some("/files".into());
    tabs.truncate(slots);
    harness
        .screen
        .pane_tabs_command(
            PaneTabsCommand::Mount {
                pane_id: PaneId::Plugin(PLUGIN),
                layout: PaneTabsLayout { active, tabs },
                existing: 0,
            },
            CLIENT,
        )
        .unwrap()
        .unwrap()
        .id
}

#[test]
fn compact_tooltip_mounted_retirement_promotes_an_unloaded_or_pending_sibling() {
    for migrate in [false, true] {
        let mut harness = Harness::new();
        let id = mount_compact_tooltip(&mut harness, usize::from(!migrate), 3);
        if migrate {
            let (reply, _result) = crossbeam::channel::bounded(1);
            harness
                .screen
                .session_migration(yinz_bus::migration::ScreenRequest::PrepareUpdate {
                    operation: uuid::Uuid::new_v4().to_string(),
                    client: CLIENT,
                    reply,
                });
        } else {
            harness.screen.remove_client(CLIENT).unwrap();
        }
        assert!(!harness.has_pane(PLUGIN));
        let peer = ClientId::new(2);
        let (_, _, terminals, _) = harness.screen.migration_inventory(peer).unwrap();
        assert_eq!(terminals, vec![TerminalId::new(1)]);
        let tab = &harness.screen.core.tabs[&TabId::new(0)];
        let info = tab.pane_tabs_info(id).unwrap();
        assert_eq!(info.active, 0);
        assert_eq!(info.tabs.len(), 2);
        assert_eq!(info.tabs[0].descriptor.label, "Files");
        assert_eq!(info.tabs[0].state, PaneTabLoadState::Loading);
        let loads: Vec<_> = harness
            .plugin
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::LoadPaneTab {
                    index, generation, ..
                } => Some((index, generation)),
                _ => None,
            })
            .collect();
        assert_eq!(loads, [(1, 1)]);
        let files = PluginId::new(8);
        harness
            .screen
            .pane_tab_loaded(id, 1, 1, Ok((files, run("yinz:strider"))))
            .unwrap();
        let tab = &harness.screen.core.tabs[&TabId::new(0)];
        assert!(tab.get_pane_with_id(info.pane_id).is_none());
        assert_eq!(
            tab.pane_tabs_info(id).unwrap().pane_id,
            PaneId::Plugin(files)
        );
        assert_eq!(tab.blank_pane_tab_slot(id), None);
    }
}

#[test]
fn compact_tooltip_last_slot_retirement_returns_absence_once() {
    for retry in [false, true] {
        let mut harness = Harness::new();
        let id = mount_compact_tooltip(&mut harness, 0, 1);
        let command = if retry {
            PaneTabsCommand::Retry { id, index: 0 }
        } else {
            PaneTabsCommand::CloseChild { id, index: 0 }
        };
        assert!(harness
            .screen
            .pane_tabs_command(command.clone(), CLIENT)
            .unwrap()
            .is_none());
        assert!(!harness.has_pane(PLUGIN));
        assert!(harness
            .plugin
            .try_iter()
            .any(|(op, _)| matches!(op, PluginInstruction::Unload(PLUGIN))));
        assert!(harness
            .screen
            .pane_tabs_command(command, CLIENT)
            .unwrap_err()
            .to_string()
            .contains("unknown pane tabs"));
    }
}

pub(super) fn release_tooltip_tab_terminals(
    terminals: Vec<TerminalId>,
) -> Vec<(
    TerminalId,
    Result<yinz_bus::warp::ReleasedPaneForWarp, String>,
)> {
    use yinz_types::internal_ids::SupervisorId;
    terminals
        .into_iter()
        .map(|id| {
            (
                id,
                Ok(released_for_warp(ReleasedPane::Local(ReleasedPtyHost {
                    host_id: SupervisorId::new("terminal"),
                    host_pid: ProcessId::new(1),
                    control_socket: Some("/tmp/terminal.sock".into()),
                }))),
            )
        })
        .collect()
}

#[test]
fn compact_tooltip_displayed_preserves_siblings_on_save_dump_and_warp() {
    use yinz_session::session_serialization::serialize_session_layout;

    let mut harness = Harness::new();
    let id = mount_compact_tooltip(&mut harness, 2, 3);
    let other = PluginId::new(8);
    let screen = &mut harness.screen;
    screen
        .pane_tab_loaded(id, 2, 1, Ok((other, run("yinz:status-bar"))))
        .unwrap();
    screen
        .update_pane_metadata(PaneId::Plugin(other), "live".into(), Some(true.into()))
        .unwrap();
    screen
        .pane_tabs_command(PaneTabsCommand::Select { id, index: 0 }, CLIENT)
        .unwrap();
    screen
        .update_pane_metadata(PaneId::Plugin(PLUGIN), "private".into(), Some(true.into()))
        .unwrap();
    let tab = TabId::new(0);
    let mut expected = screen.core.tabs[&tab]
        .pane_tabs_info(id)
        .unwrap()
        .tabs
        .into_iter()
        .skip(1)
        .map(|slot| slot.descriptor)
        .collect::<Vec<_>>();
    expected[1].metadata = [("live".into(), true.into())].into();
    let mut expected = PaneTabsLayout {
        active: 0,
        tabs: expected,
    };
    for mut metadata in [
        screen.session_save_layout_metadata(None),
        screen.get_layout_metadata(None, Some(tab)),
    ] {
        metadata.update_plugin_cmds(
            [(PLUGIN, run("yinz:compact-bar").get_run_plugin().unwrap())].into(),
        );
        let (kdl, _) = serialize_session_layout(metadata.into()).unwrap();
        let layout = yinz_config::kdl::layout::from_kdl(&kdl, None, None, None).unwrap();
        let float = &layout.tabs[0].2[0];
        assert_eq!(float.pane_tabs.as_ref(), Some(&expected));
        assert!(float.metadata.is_empty());
    }
    harness.plugin.try_iter().for_each(drop);
    let (_, terminals, prepared) = screen.check_tab_can_be_warped(Some(tab), CLIENT).unwrap();
    let moved = screen
        .take_released_tab_for_warp(
            None,
            tab,
            release_tooltip_tab_terminals(terminals),
            prepared,
        )
        .unwrap();
    let float = &moved.floating_layout[0];
    assert_eq!(
        float.metadata,
        std::mem::take(&mut expected.tabs[0].metadata)
    );
    assert_eq!(float.pane_tabs.as_ref(), Some(&expected));
    let Some(Run::Plugin(plugin)) = &float.run else {
        panic!("missing projected plugin")
    };
    assert_eq!(plugin.location_string(), "yinz:strider");
    assert_eq!(plugin.get_initial_cwd(), Some("/files".into()));
    assert_eq!(plugin.get_configuration().unwrap().inner()["view"], "tree");
    assert!(!harness
        .plugin
        .try_iter()
        .any(|(op, _)| matches!(op, PluginInstruction::LoadPaneTab { .. })));
}

#[test]
fn compact_tooltip_whole_tab_departure_does_not_load_a_dormant_sibling() {
    for active in [0, 2] {
        let mut harness = Harness::new();
        mount_compact_tooltip(&mut harness, active, 3);
        if active == 2 {
            // Other was requested before departure and has not landed.
            assert!(harness
                .plugin
                .try_iter()
                .any(|(op, _)| matches!(op, PluginInstruction::LoadPaneTab { index: 2, .. })));
        }
        let screen = &mut harness.screen;
        let (tab, terminals, prepared) = screen.check_tab_can_be_warped(None, CLIENT).unwrap();
        assert_eq!(terminals, [TerminalId::new(1)]);
        let released = release_tooltip_tab_terminals(terminals);
        let moved = screen
            .take_released_tab_for_warp(None, tab, released, prepared)
            .unwrap();
        let float = &moved.floating_layout[0];
        let tabs = float.pane_tabs.as_ref().unwrap();
        assert_eq!(tabs.active, active.saturating_sub(1));
        let Some(Run::Plugin(plugin)) = &float.run else {
            panic!("missing sibling")
        };
        assert_eq!(plugin.location_string(), tabs.tabs[tabs.active].location);
        assert!(!harness.has_pane(PLUGIN));
        assert!(closes_pty_pane(&harness.pty_instructions(), PLUGIN));
        assert!(!harness
            .plugin
            .try_iter()
            .any(|(op, _)| matches!(op, PluginInstruction::LoadPaneTab { .. })));
    }
}

#[test]
fn compact_tooltip_parked_member_blocks_direct_transfer_and_is_omitted_on_save_and_warp() {
    let mut harness = Harness::new();
    let id = mount_compact_tooltip(&mut harness, 2, 3);
    let other = PluginId::new(8);
    let screen = &mut harness.screen;
    screen
        .pane_tab_loaded(id, 2, 1, Ok((other, run("yinz:status-bar"))))
        .unwrap();
    let pane = PaneId::Plugin(other);
    assert!(
        matches!(screen.prepare_pane_group(Some(pane), CLIENT), Err(reason) if reason.contains("attachment"))
    );
    let tab_id = TabId::new(0);
    let tab = &screen.core.tabs[&tab_id];
    let check = |layout: &PaneTabsLayout| {
        assert_eq!(layout.active, 1);
        assert_eq!(layout.tabs.len(), 2);
        assert_eq!(layout.tabs[0].label, "Files");
        assert_eq!(layout.tabs[1].label, "Other");
    };
    for purpose in [
        crate::screen::LayoutPurpose::SessionSave,
        crate::screen::LayoutPurpose::Dump,
    ] {
        let (_, floating, _) = screen.tab_panes_for_layout(tab_id, tab, false, purpose);
        check(floating[0].1.pane_tabs.as_ref().unwrap());
    }
    assert_eq!(tab.pane_tabs_info(id).unwrap().tabs.len(), 3);
    let (_, terminals, mut prepared) = screen
        .check_tab_can_be_warped(Some(tab_id), CLIENT)
        .unwrap();
    prepared.capture_pane_metadata(&screen.core.tabs[&tab_id]);
    check(prepared.floating_layout[0].pane_tabs.as_ref().unwrap());
    let released = release_tooltip_tab_terminals(terminals);
    let moved = screen
        .take_released_tab_for_warp(None, tab_id, released, prepared)
        .unwrap();
    check(moved.floating_layout[0].pane_tabs.as_ref().unwrap());
    assert!(closes_pty_pane(&harness.pty_instructions(), PLUGIN));
}

#[test]
fn compact_tooltip_retirement_preserves_a_loaded_sibling_and_its_selection() {
    for displayed in [false, true] {
        let mut harness = Harness::new();
        let id = mount_compact_tooltip(&mut harness, 2, 3);
        let other = PluginId::new(8);
        let screen = &mut harness.screen;
        screen
            .pane_tab_loaded(id, 2, 1, Ok((other, run("yinz:status-bar"))))
            .unwrap();
        if displayed {
            screen
                .pane_tabs_command(PaneTabsCommand::Select { id, index: 0 }, CLIENT)
                .unwrap();
            screen.remove_client(CLIENT).unwrap();
        } else {
            screen
                .pane_tabs_command(PaneTabsCommand::Retry { id, index: 0 }, CLIENT)
                .unwrap();
        }
        let tab = &screen.core.tabs[&TabId::new(0)];
        let info = tab.pane_tabs_info(id).unwrap();
        assert_eq!(info.pane_id, PaneId::Plugin(other));
        assert_eq!(info.tabs.len(), 2);
        assert_eq!(info.active, 1);
        assert_eq!(info.tabs[0].state, PaneTabLoadState::Unloaded);
        assert_eq!(tab.blank_pane_tab_slot(id), None);
        assert!(!harness.has_pane(PLUGIN));
    }
}

#[test]
fn caller_metadata_cannot_hide_a_plugin_or_match_a_different_configuration() {
    use crate::screen::plugins::matches_focus;
    use yinz_types::input::layout::{PluginAlias, Run, RunPlugin, RunPluginLocation};

    let manifest = std::path::PathBuf::from("/plugins/tools/plugin.kdl");
    let mut stored = RunPlugin {
        location: RunPluginLocation::File(manifest.clone()),
        ..Default::default()
    };
    stored.configuration.insert("mode", "search");
    let mut requested = stored.clone();
    stored.configuration.insert("caller_cwd", "/original");
    stored.configuration.insert("caller_terminal_pane_id", "1");
    stored
        .configuration
        .insert("caller_terminal_pane_ref", "original");
    requested.configuration.insert("caller_cwd", "/elsewhere");
    let running = Some(Run::Plugin(RunPluginOrAlias::RunPlugin(stored)));

    for matches in [true, false] {
        if !matches {
            requested.configuration.insert("mode", "edit");
        }
        let alias = RunPluginOrAlias::Alias(PluginAlias {
            name: "tools".to_owned(),
            run_plugin: Some(requested.clone()),
            ..Default::default()
        });
        let request = RunPluginOrAlias::RunPlugin(requested.clone());
        for launch in [alias, request] {
            for sites in [HashMap::new(), HashMap::from([(PLUGIN, manifest.clone())])] {
                assert_eq!(
                    matches_focus(&sites, &launch, PaneId::Plugin(PLUGIN), &running),
                    matches
                );
            }
        }
    }
}
