use super::*;
use crate::route::NotificationEnd;
use yinz_bus::pty::ReplacedPane;
use yinz_types::{data::PaneInfo, internal_ids::PluginId};

const FIRST: ClientId = ClientId::new(1);
const SECOND: ClientId = ClientId::new(2);
const UNKNOWN: ClientId = ClientId::new(99);
const FIRST_TAB: TabId = TabId::new(0);
const SECOND_TAB: TabId = TabId::new(1);

fn plugin() -> RunPluginOrAlias {
    yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
        "file:/path/to/fake/plugin",
        &None,
        None,
        None,
    )
    .unwrap()
}

fn two_client_screen() -> (
    MockScreen,
    Receiver<(PtyInstruction, ErrorContext)>,
    std::thread::JoinHandle<()>,
) {
    let size = Size {
        cols: 120,
        rows: 24,
    };
    let mut mock = MockScreen::new(size);
    mock.config.plugins.aliases.insert(
        "current".into(),
        yinz_runtime::plugin_location::run_plugin_from_url("file:/current/plugin.kdl").unwrap(),
    );
    mock.config.options.mirror_session = Some(false);
    let ptys = mock.pty_receiver.take().unwrap();
    let thread = mock.run(None, vec![]);
    mock.to_screen
        .send(ScreenInstruction::AddClient(SECOND, size, None, None, None))
        .unwrap();
    mock.to_screen
        .send(ScreenInstruction::NewTab(Box::new(NewTabRequest {
            cwd: None,
            default_shell: None,
            layout: Some(TiledPaneLayout::default()),
            floating_panes_layout: vec![],
            tab_name: None,
            swap_layouts: (Some(vec![]), Some(vec![])),
            initial_panes: None,
            block_on_first_terminal: false,
            should_change_focus_to_new_tab: true,
            client_id: SECOND,
            completion_tx: None,
        })))
        .unwrap();
    mock.to_screen
        .send(ScreenInstruction::ApplyLayout(Box::new(
            ApplyLayoutRequest {
                layout: TiledPaneLayout::default(),
                floating_panes_layout: vec![],
                new_pane_pids: vec![(TerminalId::new(1), None)],
                new_floating_pane_pids: vec![],
                adopted_terminals: vec![],
                new_plugin_ids: HashMap::new(),
                tab_id: SECOND_TAB,
                should_change_focus_to_new_tab: true,
                client_id: SECOND,
                completion_tx: None,
                blocking_terminal: None,
            },
        )))
        .unwrap();
    assert_eq!(
        focused_pane(&mock, FIRST),
        (FIRST_TAB, PaneId::Terminal(TerminalId::new(0)))
    );
    assert_eq!(
        focused_pane(&mock, SECOND),
        (SECOND_TAB, PaneId::Terminal(TerminalId::new(1)))
    );
    ptys.try_iter().for_each(drop);
    (mock, ptys, thread)
}

fn focused_pane(mock: &MockScreen, client_id: ClientId) -> (TabId, PaneId) {
    let (tx, rx) = crossbeam::channel::bounded(1);
    mock.to_screen
        .send(ScreenInstruction::GetFocusedPaneInfo {
            client_id,
            response_channel: tx,
        })
        .unwrap();
    match rx
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
    {
        yinz_types::data::GetFocusedPaneInfoResponse::Ok { tab_id, pane_id } => (tab_id, pane_id),
        other => panic!("unexpected focused pane response: {other:?}"),
    }
}

fn pane_info(mock: &MockScreen, pane_id: PaneId) -> Option<PaneInfo> {
    let (tx, rx) = crossbeam::channel::bounded(1);
    mock.to_screen
        .send(ScreenInstruction::GetPaneInfo {
            pane_id,
            response_channel: tx,
        })
        .unwrap();
    rx.recv_timeout(yinz_test_support::default_timeout())
        .unwrap()
}

fn pane_launches(client: ClientId, tab: Option<TabId>, no_focus: bool) -> Vec<ScreenInstruction> {
    vec![
        ScreenInstruction::NewTiledPluginPane(Box::new(NewTiledPluginPaneRequest {
            run_plugin: plugin(),
            pane_title: Some("launch-title".into()),
            skip_cache: true,
            cwd: Some("/launch-cwd".into()),
            client_id: client,
            completion_tx: None,
            explicit_tab_id: tab,
            no_focus,
        })),
        ScreenInstruction::NewFloatingPluginPane(Box::new(NewFloatingPluginPaneRequest {
            run_plugin: plugin(),
            pane_title: Some("launch-title".into()),
            skip_cache: true,
            cwd: Some("/launch-cwd".into()),
            placement: NewPanePlacement::Floating(Some(FloatingPaneCoordinates {
                width: Some(PercentOrFixed::Fixed(40)),
                ..Default::default()
            })),
            client_id: client,
            completion_tx: None,
            explicit_tab_id: tab,
            no_focus,
        })),
    ]
}

fn in_place_launches(client: ClientId, tab: Option<TabId>, pane: PaneId) -> Vec<ScreenInstruction> {
    vec![
        ScreenInstruction::NewInPlacePluginPane(Box::new(NewInPlacePluginPaneRequest {
            run_plugin: plugin(),
            pane_title: Some("replacement".into()),
            pane_id_to_replace: pane,
            skip_cache: true,
            close_replaced_pane: true,
            client_id: client,
            completion_tx: None,
            explicit_tab_id: tab,
            no_focus: true,
        })),
        ScreenInstruction::LaunchPlugin(Box::new(LaunchPluginRequest {
            run_plugin: plugin(),
            should_float: false,
            should_open_in_place: true,
            close_replaced_pane: true,
            pane_id_to_replace: Some(pane),
            skip_cache: true,
            cwd: Some("/launch-cwd".into()),
            client_id: client,
            completion_tx: None,
            explicit_tab_id: tab,
            no_focus: true,
            overlay_placement: None,
        })),
        ScreenInstruction::LaunchOrFocusPlugin(Box::new(LaunchOrFocusPluginRequest {
            run_plugin: plugin(),
            should_float: false,
            move_to_focused_tab: false,
            should_open_in_place: true,
            close_replaced_pane: true,
            pane_id_to_replace: Some(pane),
            skip_cache: true,
            client_id: client,
            completion_tx: None,
            explicit_tab_id: tab,
        })),
    ]
}

fn dispatch(
    mock: &MockScreen,
    ptys: &Receiver<(PtyInstruction, ErrorContext)>,
    instruction: ScreenInstruction,
) -> Option<PtyInstruction> {
    mock.to_screen.send(instruction).unwrap();
    // The reply follows the launch instruction, including failures that send nothing to PTY.
    pane_info(mock, PaneId::Terminal(TerminalId::new(0)));
    let mut launches = ptys
        .try_iter()
        .map(|(instruction, _)| instruction)
        .filter(|instruction| {
            matches!(
                instruction,
                PtyInstruction::FillPluginCwd(..) | PtyInstruction::ReloadPlugin { .. }
            )
        });
    let launch = launches.next();
    assert!(
        launches.next().is_none(),
        "one request must not launch twice"
    );
    launch
}

fn assert_rejected(
    mock: &MockScreen,
    ptys: &Receiver<(PtyInstruction, ErrorContext)>,
    mut instruction: ScreenInstruction,
    message: &str,
) {
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let completion = match &mut instruction {
        ScreenInstruction::NewTiledPluginPane(request) => &mut request.completion_tx,
        ScreenInstruction::NewFloatingPluginPane(request) => &mut request.completion_tx,
        ScreenInstruction::NewInPlacePluginPane(request) => &mut request.completion_tx,
        ScreenInstruction::LaunchPlugin(request) => &mut request.completion_tx,
        ScreenInstruction::LaunchOrFocusPlugin(request) => &mut request.completion_tx,
        ScreenInstruction::StartOrReloadPluginPane(_, _, _, completion) => completion,
        _ => panic!("unexpected launch instruction"),
    };
    *completion = Some(NotificationEnd::new(tx));
    assert!(dispatch(mock, ptys, instruction).is_none());
    let result = rx.try_recv().expect("failed launch must complete");
    assert_eq!(result.exit_status, Some(1));
    assert_eq!(result.affected_pane_id, None);
    if message == "old.scm" {
        assert!(result
            .error_message
            .as_deref()
            .unwrap()
            .contains("plugin.kdl"));
    }
    assert!(
        result
            .error_message
            .as_deref()
            .is_some_and(|error| error.contains(message)),
        "{result:?}"
    );
}

#[test]
fn tiled_and_floating_plugin_launches_follow_the_requesting_client_and_explicit_tab() {
    let (mut mock, ptys, thread) = two_client_screen();
    for no_focus in [false, true] {
        for (client, explicit, expected) in [
            (SECOND, None, SECOND_TAB),
            (SECOND, Some(FIRST_TAB), FIRST_TAB),
            (UNKNOWN, None, FIRST_TAB),
        ] {
            for instruction in pane_launches(client, explicit, no_focus) {
                let Some(PtyInstruction::FillPluginCwd(request)) =
                    dispatch(&mock, &ptys, instruction)
                else {
                    panic!("launch did not reach PTY");
                };
                let FillPluginCwdRequest {
                    should_float: floating,
                    should_be_open_in_place: in_place,
                    close_replaced_pane: close,
                    pane_title: title,
                    tab_id: tab,
                    pane_id_to_replace: replacement,
                    client_id: acting_client,
                    skip_cache,
                    cwd,
                    should_focus_plugin: focus,
                    floating_pane_coordinates: coordinates,
                    overlay_placement: overlay,
                    ..
                } = *request;
                assert_eq!(tab, expected);
                assert_eq!(acting_client, client);
                assert!(!in_place && !close && skip_cache);
                assert_eq!(title.as_deref(), Some("launch-title"));
                assert_eq!(cwd, Some(PathBuf::from("/launch-cwd")));
                assert_eq!(replacement, None);
                assert_eq!(focus, no_focus.then_some(false));
                assert_eq!(coordinates.is_some(), floating == Some(true));
                assert_eq!(overlay, None);
            }
        }
    }
    mock.teardown(vec![thread]);
}

#[test]
fn in_place_plugin_launch_metadata_and_placement_follow_the_replacement() {
    for explicit in [None, Some(FIRST_TAB), Some(TabId::new(99))] {
        for path in 0..3 {
            let (mut mock, ptys, thread) = two_client_screen();
            let target = PaneId::Terminal(TerminalId::new(1));
            let instruction = in_place_launches(FIRST, explicit, target).remove(path);
            let Some(PtyInstruction::FillPluginCwd(request)) = dispatch(&mock, &ptys, instruction)
            else {
                panic!("replacement did not reach PTY");
            };
            let FillPluginCwdRequest {
                should_float: floating,
                should_be_open_in_place: in_place,
                close_replaced_pane: close,
                pane_title: title,
                run,
                tab_id: tab,
                pane_id_to_replace: replacement,
                client_id: client,
                skip_cache,
                cwd,
                should_focus_plugin: focus,
                floating_pane_coordinates: coordinates,
                completion_tx: completion,
                overlay_placement: overlay,
                ..
            } = *request;
            assert_eq!(tab, SECOND_TAB);
            assert_eq!(replacement, Some(target));
            assert_eq!(client, FIRST);
            assert!(in_place && close && skip_cache);
            assert_eq!(focus, (path != 2).then_some(false));
            let id = PluginId::new(42);
            mock.to_screen
                .send(ScreenInstruction::AddPlugin(Box::new(AddPluginRequest {
                    should_float: floating,
                    should_be_in_place: in_place,
                    replaced: ReplacedPane::closed_if(close),
                    run_plugin_or_alias: run,
                    pane_title: title,
                    tab_id: Some(tab),
                    plugin_id: id,
                    pane_id_to_replace: replacement,
                    cwd,
                    start_suppressed: false,
                    floating_pane_coordinates: coordinates,
                    should_focus_plugin: focus,
                    client_id: Some(client),
                    completion_tx: completion,
                    owned_tooltip: false,
                    stated_overlay_placement: overlay,
                })))
                .unwrap();
            assert_eq!(
                focused_pane(&mock, SECOND),
                (SECOND_TAB, PaneId::Plugin(id))
            );
            assert!(pane_info(&mock, target).is_none());
            assert_eq!(focused_pane(&mock, FIRST).0, FIRST_TAB);
            mock.teardown(vec![thread]);
        }
    }
}

#[test]
fn plugin_launches_reject_missing_replacements_and_invalid_explicit_tabs() {
    let (mut mock, ptys, thread) = two_client_screen();
    for instruction in pane_launches(SECOND, Some(TabId::new(99)), false) {
        assert_rejected(&mock, &ptys, instruction, "Tab with id 99 not found");
    }
    for instruction in in_place_launches(
        SECOND,
        Some(FIRST_TAB),
        PaneId::Terminal(TerminalId::new(99)),
    ) {
        assert_rejected(&mock, &ptys, instruction, "not found");
    }
    mock.teardown(vec![thread]);
}

#[test]
fn detached_plugin_launches_require_an_explicit_destination_or_replacement() {
    let (mut mock, ptys, thread) = two_client_screen();
    for client in [FIRST, SECOND] {
        mock.to_screen
            .send(ScreenInstruction::RemoveClient(client))
            .unwrap();
    }
    for instruction in pane_launches(SECOND, Some(SECOND_TAB), true)
        .into_iter()
        .chain(in_place_launches(
            SECOND,
            Some(FIRST_TAB),
            PaneId::Terminal(TerminalId::new(1)),
        ))
    {
        assert!(
            matches!(dispatch(&mock, &ptys, instruction), Some(PtyInstruction::FillPluginCwd(request)) if request.tab_id == SECOND_TAB)
        );
    }
    for instruction in pane_launches(SECOND, None, false) {
        assert_rejected(&mock, &ptys, instruction, "No active tab");
    }
    mock.teardown(vec![thread]);
}

#[test]
fn start_or_reload_plugin_uses_the_acting_clients_tab_and_detached_first_tab() {
    let (mut mock, ptys, thread) = two_client_screen();
    for (client, expected) in [(SECOND, SECOND_TAB), (UNKNOWN, FIRST_TAB)] {
        let instruction = ScreenInstruction::StartOrReloadPluginPane(plugin(), None, client, None);
        assert!(
            matches!(dispatch(&mock, &ptys, instruction), Some(PtyInstruction::ReloadPlugin { tab_index, .. }) if tab_index == expected)
        );
    }
    for client in [FIRST, SECOND] {
        mock.to_screen
            .send(ScreenInstruction::RemoveClient(client))
            .unwrap();
    }
    // Removing tab zero proves that the detached fallback uses a real tab, not a default id.
    mock.to_screen
        .send(ScreenInstruction::CloseTab {
            tab: TabTarget::Id(FIRST_TAB),
            completion: None,
        })
        .unwrap();
    let instruction = || ScreenInstruction::StartOrReloadPluginPane(plugin(), None, SECOND, None);
    assert!(
        matches!(dispatch(&mock, &ptys, instruction()), Some(PtyInstruction::ReloadPlugin { tab_index, .. }) if tab_index == SECOND_TAB)
    );
    mock.to_screen
        .send(ScreenInstruction::CloseTab {
            tab: TabTarget::Id(SECOND_TAB),
            completion: None,
        })
        .unwrap();
    assert_rejected(&mock, &ptys, instruction(), "No active tab");
    for launch in pane_launches(SECOND, Some(SECOND_TAB), false) {
        assert_rejected(&mock, &ptys, launch, "not found");
    }
    mock.teardown(vec![thread]);
}

#[test]
fn legacy_scheme_alias_cannot_rebind_before_pane_launch() {
    use yinz_types::input::layout::{PluginAlias, RunPlugin, RunPluginLocation};
    let (mut mock, ptys, thread) = two_client_screen();
    let before = [FIRST, SECOND].map(|c| focused_pane(&mock, c));
    let target = before[1].1;
    for tab in [None, Some(SECOND_TAB)] {
        for no_focus in [false, true] {
            let mut requests = pane_launches(SECOND, tab, no_focus);
            requests.push(in_place_launches(SECOND, tab, target).remove(0));
            for mut request in requests {
                let alias = |stale: bool| {
                    RunPluginOrAlias::Alias(PluginAlias {
                        name: "current".into(),
                        run_plugin: stale.then(|| RunPlugin {
                            location: RunPluginLocation::File("old.scm".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                };
                let bind = |request: &mut ScreenInstruction, stale| match request {
                    ScreenInstruction::NewTiledPluginPane(r) => r.run_plugin = alias(stale),
                    ScreenInstruction::NewFloatingPluginPane(r) => r.run_plugin = alias(stale),
                    ScreenInstruction::NewInPlacePluginPane(r) => r.run_plugin = alias(stale),
                    _ => unreachable!(),
                };
                bind(&mut request, true);
                assert_rejected(&mock, &ptys, request.clone(), "old.scm");
                assert_eq!([FIRST, SECOND].map(|c| focused_pane(&mock, c)), before);
                bind(&mut request, false);
                let Some(PtyInstruction::FillPluginCwd(r)) = dispatch(&mock, &ptys, request) else {
                    panic!("missing retry")
                };
                assert_eq!(r.tab_id, SECOND_TAB);
                assert_eq!(
                    r.pane_id_to_replace,
                    r.should_be_open_in_place.then_some(target)
                );
                let RunPluginOrAlias::Alias(alias) = r.run else {
                    panic!("lost alias")
                };
                assert_eq!(
                    alias.run_plugin.unwrap().location,
                    RunPluginLocation::File("/current/plugin.kdl".into())
                );
                if !r.should_be_open_in_place {
                    assert_eq!(r.should_focus_plugin, no_focus.then_some(false));
                }
            }
        }
    }
    mock.teardown(vec![thread]);
}
