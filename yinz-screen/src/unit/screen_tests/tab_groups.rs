use super::*;
use crate::screen::pending_events::PendingEvents;
use crate::PluginId;
use yinz_types::internal_ids::TabNumber;
use yinz_types::{input::actions::Action, tab_bar::TabGroupInfo};

const CLIENT: ClientId = ClientId::new(1);

pub(super) fn tab_with_bar(
    screen: &mut Screen,
    index: u32,
    height: usize,
    alias: bool,
) -> TiledPaneLayout {
    let plugin = RunPlugin {
        location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("tab-bar")),
        ..Default::default()
    };
    let run = if alias {
        RunPluginOrAlias::Alias(PluginAlias {
            name: "tabs".into(),
            run_plugin: Some(plugin),
            ..Default::default()
        })
    } else {
        RunPluginOrAlias::RunPlugin(plugin)
    };
    let layout = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                run: Some(Run::Plugin(run.clone())),
                split_size: Some(yinz_types::geometry::SplitSize::Fixed(height)),
                borderless: Some(true),
                ..Default::default()
            },
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    let id = TabId::new(index as usize);
    screen
        .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen
        .apply_layout(
            layout.clone(),
            vec![],
            vec![(TerminalId::new(index + 1), None)],
            vec![],
            HashMap::from([(run, vec![PluginId::new(index + 1)])]),
            id,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    screen
        .core
        .tabs
        .get_mut(&id)
        .unwrap()
        .set_pane_selectable(PaneId::Plugin(PluginId::new(index + 1)), false);
    layout
}

fn assert_bar_height(screen: &Screen, index: u32, height: usize) {
    let tab = &screen.core.tabs[&TabId::new(index as usize)];
    let bar = tab
        .get_pane_with_id(PaneId::Plugin(PluginId::new(index + 1)))
        .unwrap();
    assert_eq!(bar.position_and_size().rows.as_usize(), height);
    let terminal = tab
        .get_pane_with_id(PaneId::Terminal(TerminalId::new(index + 1)))
        .unwrap();
    assert_eq!(terminal.position_and_size().y, height);
    assert_eq!(terminal.position_and_size().rows.as_usize(), 24 - height);
    assert_eq!(tab.get_viewport().y, height);
    assert_eq!(tab.get_viewport().rows, 24 - height);
}

#[test]
fn tab_bar_height_follows_group_count_and_preserves_explicit_layout_heights() {
    for alias in [false, true] {
        for configured in [1, 2, 3] {
            let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
            let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
            screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
            let layout = tab_with_bar(&mut screen, 0, configured, alias);
            tab_with_bar(&mut screen, 1, configured, alias);
            screen.sync_tab_bar_rows().unwrap();
            let collapsed = if configured == 2 { 1 } else { configured };
            for index in 0..2 {
                assert_bar_height(&screen, index, collapsed);
            }
            screen.restore_tab_group(
                TabId::new(1),
                &TiledPaneLayout {
                    tab_group: Some(TabGroupInfo {
                        id: 1,
                        name: "Other".into(),
                    }),
                    ..Default::default()
                },
            );
            screen.sync_tab_bar_rows().unwrap();
            for index in 0..2 {
                assert_bar_height(&screen, index, configured);
            }
            screen.close_tab_by_id(TabId::new(1)).unwrap();
            screen.sync_tab_bar_rows().unwrap();
            assert_bar_height(&screen, 0, collapsed);
            let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
            tab.unset_fullscreen();
            tab.override_layout(
                layout,
                vec![],
                None,
                None,
                vec![],
                vec![],
                HashMap::new(),
                true,
                true,
                CLIENT,
                None,
            )
            .unwrap();
            screen.sync_tab_bar_rows().unwrap();
            assert_bar_height(&screen, 0, collapsed);
        }
    }
}

#[test]
fn tab_bar_height_changes_preserve_fullscreen() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    for count in [2, 1] {
        let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
        tab.toggle_pane_no_ui_fullscreen(PaneId::Terminal(TerminalId::new(1)));
        assert!(tab.is_fullscreen_active());
        tab.set_tab_group_count(count).unwrap();
        assert!(tab.is_fullscreen_active());
        assert!(tab.fullscreen_covers_ui());
        tab.unset_fullscreen();
        assert_bar_height(&screen, 0, count);
    }
}

#[test]
fn tab_bar_expansion_keeps_valid_geometry_when_the_screen_is_too_short() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    let tab = screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.resize_whole_tab(Size { cols: 80, rows: 2 }).unwrap();
    tab.set_tab_group_count(2).unwrap();
    let bar = tab
        .get_pane_with_id(PaneId::Plugin(PluginId::new(1)))
        .unwrap();
    assert_eq!(bar.position_and_size().rows.as_usize(), 1);
    let terminal = tab
        .get_pane_with_id(PaneId::Terminal(TerminalId::new(1)))
        .unwrap();
    assert_eq!(terminal.position_and_size().y, 1);
    assert_eq!(terminal.position_and_size().rows.as_usize(), 1);
    let instructions = receiver.len();
    tab.set_tab_group_count(2).unwrap();
    assert_eq!(
        receiver.len(),
        instructions,
        "a refused expansion must not cause a resize loop"
    );
    tab.resize_whole_tab(Size { cols: 80, rows: 24 }).unwrap();
    assert_bar_height(&screen, 0, 2);

    // The same goes for a cutout that crosses more rows than there are.
    let _server = screen_wired_to_server(&mut screen);
    let short = Size { cols: 80, rows: 3 };
    screen.set_client_size(CLIENT, short).unwrap();
    screen
        .update_top_row_cutout(
            CLIENT,
            Some(yinz_types::data::CutoutColumns {
                start: 30,
                end: 50,
                rows: 4,
            }),
        )
        .unwrap();
    screen.render_to_clients().unwrap();
    while receiver.try_recv().is_ok() {}
    screen.render_to_clients().unwrap();
    let resized = std::iter::from_fn(|| receiver.try_recv().ok())
        .any(|(instruction, _)| matches!(instruction, PluginInstruction::Resize(..)));
    assert!(
        !resized,
        "a refused height must not be tried on every frame"
    );
}

#[test]
fn collapsed_tab_bar_restores_its_configured_height_and_expands_after_restore() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 2, false);
    screen.sync_tab_bar_rows().unwrap();
    assert_bar_height(&screen, 0, 1);
    let (raw, _) = yinz_session::session_serialization::serialize_session_layout(
        screen.get_layout_metadata(None, None).into(),
    )
    .unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None)
        .unwrap()
        .tabs
        .remove(0)
        .1;
    assert_eq!(
        layout.children[0].split_size,
        Some(yinz_types::geometry::SplitSize::Fixed(2))
    );
    let run = match layout.children[0].run.clone().unwrap() {
        Run::Plugin(run) => run,
        _ => panic!("tab bar plugin"),
    };
    let mut restored = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    restored.core.bus.senders.to_plugin = screen.core.bus.senders.to_plugin.clone();
    restored
        .new_tab(TabId::new(0), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    restored.restore_tab_group(TabId::new(0), &layout);
    restored
        .apply_layout(
            layout,
            vec![],
            vec![(TerminalId::new(1), None)],
            vec![],
            HashMap::from([(run, vec![PluginId::new(1)])]),
            TabId::new(0),
            true,
            CLIENT,
            None,
        )
        .unwrap();
    restored.sync_tab_bar_rows().unwrap();
    restored
        .core
        .tabs
        .get_mut(&TabId::new(0))
        .unwrap()
        .set_pane_selectable(PaneId::Plugin(PluginId::new(1)), false);
    assert_bar_height(&restored, 0, 1);
    new_tab(&mut restored, 2, TabId::new(1));
    restored.restore_tab_group(
        TabId::new(1),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 1,
                name: "Other".into(),
            }),
            ..Default::default()
        },
    );
    restored.sync_tab_bar_rows().unwrap();
    assert_bar_height(&restored, 0, 2);
}

/// The builtin tab bar covers the rows a viewer's cutout crosses, whatever its layout says, and
/// goes back once the cutout is gone.
#[test]
fn tab_bar_height_follows_the_rows_of_a_viewers_cutout() {
    use yinz_types::data::CutoutColumns;
    let cutout = |rows| {
        Some(CutoutColumns {
            start: 30,
            end: 50,
            rows,
        })
    };
    let bar_rows = |screen: &Screen| {
        let tab = &screen.core.tabs[&TabId::new(0)];
        let bar = tab.get_pane_with_id(PaneId::Plugin(PluginId::new(1)));
        bar.unwrap().position_and_size().rows.as_usize()
    };
    for configured in [1, 2, 3] {
        let size = Size { cols: 80, rows: 24 };
        let mut screen = create_non_mirrored_screen(size);
        let (sender, receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        let _server = screen_wired_to_server(&mut screen);
        tab_with_bar(&mut screen, 0, configured, false);
        screen.render_to_clients().unwrap();
        let usual = if configured == 2 { 1 } else { configured };
        assert_bar_height(&screen, 0, usual);
        for rows in [1, 2, 4, 2] {
            screen.update_top_row_cutout(CLIENT, cutout(rows)).unwrap();
            screen.render_to_clients().unwrap();
            assert_bar_height(&screen, 0, usual.max(rows));
            assert_eq!(
                screen.core.tabs[&TabId::new(0)].plugin_top_cutout(PluginId::new(1), CLIENT),
                cutout(rows)
            );
        }

        // A saved layout keeps the configured height.
        let (raw, _) = yinz_session::session_serialization::serialize_session_layout(
            screen.get_layout_metadata(None, None).into(),
        )
        .unwrap();
        let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None)
            .unwrap()
            .tabs
            .remove(0)
            .1;
        assert_eq!(
            layout.children[0].split_size,
            Some(yinz_types::geometry::SplitSize::Fixed(configured))
        );

        // A viewer without a cutout shares the taller bar. One with a shorter terminal leaves
        // blank rows above the tab in the first one's, so nothing is behind the notch.
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        screen.set_client_size(other, size).unwrap();
        screen.update_top_row_cutout(other, None).unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(bar_rows(&screen), usual.max(2));
        screen.update_top_row_cutout(CLIENT, cutout(3)).unwrap();
        screen
            .set_client_size(other, Size { cols: 80, rows: 22 })
            .unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(bar_rows(&screen), usual.max(2));
        assert_eq!(
            screen.core.tabs[&TabId::new(0)].plugin_top_cutout(PluginId::new(1), CLIENT),
            cutout(2)
        );
        screen.update_top_row_cutout(CLIENT, cutout(2)).unwrap();
        let shorter = Size { cols: 80, rows: 18 };
        screen.set_client_size(other, shorter).unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(bar_rows(&screen), usual);
        screen.remove_client(other).unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(bar_rows(&screen), usual.max(2));

        // Frames that change nothing resize nothing.
        while receiver.try_recv().is_ok() {}
        screen.render_to_clients().unwrap();
        let resized = std::iter::from_fn(|| receiver.try_recv().ok())
            .any(|(instruction, _)| matches!(instruction, PluginInstruction::Resize(..)));
        assert!(!resized);

        screen.update_top_row_cutout(CLIENT, None).unwrap();
        screen.render_to_clients().unwrap();
        assert_bar_height(&screen, 0, usual);
    }
}

#[test]
fn cutout_resize_publishes_panes_and_refreshes_the_terminal_subscription() {
    let (mut screen, messages) =
        create_new_screen_with_message_capture(Size { cols: 80, rows: 24 });
    let (sender, plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let _server = screen_wired_to_server(&mut screen);
    tab_with_bar(&mut screen, 0, 1, false);
    screen
        .update_top_row_cutout(
            CLIENT,
            Some(yinz_types::data::CutoutColumns {
                start: 30,
                end: 50,
                rows: 3,
            }),
        )
        .unwrap();
    screen.render_to_clients().unwrap();
    // Growing the viewport brings two rows of scrollback back into view.
    screen
        .handle_pty_bytes(
            TerminalId::new(1),
            b"line\r\n".repeat(24),
            &mut Default::default(),
        )
        .unwrap();
    let subscriber = ClientId::new(100);
    screen.subscribe_to_pane_renders(
        subscriber,
        vec![PaneId::Terminal(TerminalId::new(1))],
        None,
        false,
    );
    screen.core.cli_event_subscribers_present = true;
    let updates = || {
        plugins
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                PluginInstruction::Update(events) => Some(events),
                _ => None,
            })
            .flatten()
            .filter_map(|(_, _, event)| match event {
                Event::PaneUpdate(manifest) => Some(manifest),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    updates();
    assert!(!screen.subscriber_snapshots_pending());
    screen.update_top_row_cutout(CLIENT, None).unwrap();
    screen.render_to_clients().unwrap();
    assert_bar_height(&screen, 0, 1);
    let manifests = updates();
    assert_eq!(manifests.len(), 1);
    let panes = &manifests[0].panes[&TabPosition::new(0)];
    assert!(panes.iter().any(|p| p.geometry.outer.rows.get() == 23));
    assert!(matches!(
        messages.lock().unwrap()[&subscriber].last(),
        Some(ServerToClientMsg::PaneRenderUpdate { is_initial: false, viewport, .. })
            if viewport.len() == 23
    ));
    screen.render_to_clients().unwrap();
    assert!(updates().is_empty());
}

/// The bar's height changes without a new size, so it must leave the focus where it is, even if the
/// layout names a pane to focus. A new tab gets the height before its first frame.
#[test]
fn tab_bar_height_changes_for_a_cutout_keep_the_focused_pane() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let _server = screen_wired_to_server(&mut screen);
    let cutout = |rows| {
        Some(yinz_types::data::CutoutColumns {
            start: 30,
            end: 50,
            rows,
        })
    };
    let second = |index: u32| PaneId::Terminal(TerminalId::new(index * 10 + 2));
    let open = |screen: &mut Screen, index: u32| {
        let run = RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("tab-bar")),
            ..Default::default()
        });
        let layout = TiledPaneLayout {
            children: vec![
                TiledPaneLayout {
                    run: Some(Run::Plugin(run.clone())),
                    split_size: Some(yinz_types::geometry::SplitSize::Fixed(1)),
                    borderless: Some(true),
                    ..Default::default()
                },
                TiledPaneLayout {
                    focus: Some(true),
                    ..Default::default()
                },
                TiledPaneLayout::default(),
            ],
            ..Default::default()
        };
        let id = TabId::new(index as usize);
        screen
            .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        let terminals = [1, 2].map(|pane| (TerminalId::new(index * 10 + pane), None));
        screen
            .apply_layout(
                layout,
                vec![],
                terminals.to_vec(),
                vec![],
                HashMap::from([(run, vec![PluginId::new(index)])]),
                id,
                true,
                CLIENT,
                None,
            )
            .unwrap();
        let tab = screen.core.tabs.get_mut(&id).unwrap();
        tab.set_pane_selectable(PaneId::Plugin(PluginId::new(index)), false);
        tab.focus_pane_with_id(second(index), false, false, CLIENT)
            .unwrap();
    };
    let state = |screen: &Screen, index: u32| {
        let tab = &screen.core.tabs[&TabId::new(index as usize)];
        let bar = tab.get_pane_with_id(PaneId::Plugin(PluginId::new(index)));
        let rows = bar.unwrap().position_and_size().rows.as_usize();
        (rows, tab.get_active_pane_id(CLIENT).unwrap())
    };
    open(&mut screen, 1);
    screen.render_to_clients().unwrap();
    assert_eq!(state(&screen, 1), (1, second(1)));
    for rows in [2, 3] {
        screen.update_top_row_cutout(CLIENT, cutout(rows)).unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(state(&screen, 1), (rows, second(1)));
    }

    open(&mut screen, 2);
    assert_eq!(state(&screen, 2), (3, second(2)), "before the first frame");
    screen.render_to_clients().unwrap();
    assert_eq!(state(&screen, 2), (3, second(2)));

    // A window that attaches again, and turns out to have no cutout, then has one.
    screen.remove_client(CLIENT).unwrap();
    screen.add_client(CLIENT).unwrap();
    screen
        .set_client_size(CLIENT, Size { cols: 80, rows: 24 })
        .unwrap();
    for (cutout, rows) in [(None, 1), (cutout(3), 3)] {
        screen.update_top_row_cutout(CLIENT, cutout).unwrap();
        screen.render_to_clients().unwrap();
        assert_eq!(state(&screen, 2), (rows, second(2)));
    }
}

/// A window reports its cutout only after its first frame. The bar keeps its rows until then, so that
/// programs are not resized twice, but not for a client that has no cutout to report.
#[test]
fn attaching_again_beside_a_cutout_resizes_no_program() {
    use yinz_types::render_negotiation::{Offer, Request, DISPLAY_CUTOUT_ROWS};
    let size = Size { cols: 80, rows: 24 };
    let cutout = Some(yinz_types::data::CutoutColumns {
        start: 30,
        end: 50,
        rows: 3,
    });
    let mut screen = create_non_mirrored_screen(size);
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let (sender, ptys): ChannelWithContext<PtyWriteInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(sender));
    let _server = screen_wired_to_server(&mut screen);
    tab_with_bar(&mut screen, 0, 1, false);
    screen.update_top_row_cutout(CLIENT, cutout).unwrap();
    screen.render_to_clients().unwrap();
    assert_bar_height(&screen, 0, 3);
    let resized = || {
        std::iter::from_fn(|| ptys.try_recv().ok())
            .filter_map(|(instruction, _)| match instruction {
                PtyWriteInstruction::ResizePty(_, _, rows, ..) => Some(usize::from(rows)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(resized().last(), Some(&21));

    let attach = |screen: &mut Screen, client: ClientId| {
        screen.add_client(client).unwrap();
        screen.set_client_size(client, size).unwrap();
        screen.render_to_clients().unwrap();
        assert_bar_height(screen, 0, 3);
    };
    let mut client = CLIENT;
    for id in 2..6 {
        screen.remove_client(client).unwrap();
        client = ClientId::new(id);
        attach(&mut screen, client);
        assert!(resized().iter().all(|rows| *rows == 21), "{id}");
        assert!(screen.cutout_deadline().is_some());
        match id {
            2 => screen.update_top_row_cutout(client, cutout).unwrap(),
            3 => screen.update_top_row_cutout(client, None).unwrap(),
            4 => {
                let mut offer = Offer::reader(None);
                offer.features &= !DISPLAY_CUTOUT_ROWS;
                screen
                    .negotiate_render(client, Request::Offer(offer))
                    .unwrap();
            },
            _ => {
                let now = std::time::Instant::now();
                screen.expire_cutout_waits(now).unwrap();
                assert!(screen.cutout_deadline().is_some(), "too early");
                screen
                    .expire_cutout_waits(now + std::time::Duration::from_secs(2))
                    .unwrap();
            },
        }
        assert!(screen.cutout_deadline().is_none(), "{id}");
        screen.render_to_clients().unwrap();
        let (height, programs) = if id == 2 { (3, 21) } else { (1, 23) };
        assert_bar_height(&screen, 0, height);
        // The layout's steps are batched, so a program sees only the last size.
        assert!(
            resized().last().is_none_or(|rows| *rows == programs),
            "{id}"
        );
        screen.update_top_row_cutout(client, cutout).unwrap();
        screen.render_to_clients().unwrap();
        resized();
    }

    // A session without a cutout has nothing to wait for.
    screen.update_top_row_cutout(client, None).unwrap();
    screen.render_to_clients().unwrap();
    screen.remove_client(client).unwrap();
    screen.add_client(CLIENT).unwrap();
    assert!(screen.cutout_deadline().is_none());
}

/// The first time a client comes to a tab, its bar already has its height, its plugin has heard of
/// the cutout, and frames wait until the plugin has drawn something.
#[test]
fn a_tab_seen_for_the_first_time_is_ready_before_its_first_frame() {
    let size = Size { cols: 80, rows: 24 };
    let mut screen = create_non_mirrored_screen(size);
    let (sender, plugins): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let (sender, ptys): ChannelWithContext<PtyWriteInstruction> = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(sender));
    let _server = screen_wired_to_server(&mut screen);
    let draw = |screen: &mut Screen, plugin: u32, frame: &str| {
        let asset =
            PluginRenderAsset::new(PluginId::new(plugin), CLIENT, frame.as_bytes().to_vec());
        screen.handle_plugin_render_assets(vec![asset]).unwrap();
    };
    let awaited = |screen: &Screen| {
        let blocker = &screen.core.render_blocker;
        blocker
            .blocking_plugins
            .keys()
            .map(|&(plugin, _)| plugin)
            .collect::<Vec<_>>()
    };
    for index in 0..2 {
        tab_with_bar(&mut screen, index, 1, false);
        draw(&mut screen, index + 1, "tabs");
        screen.render_to_clients().unwrap();
    }

    // To a client that attaches again, every tab but the one it lands on is new.
    screen.remove_client(CLIENT).unwrap();
    screen.add_client(CLIENT).unwrap();
    screen.set_client_size(CLIENT, size).unwrap();
    draw(&mut screen, 2, "tabs");
    screen.render_to_clients().unwrap();
    let cutout = Some(yinz_types::data::CutoutColumns {
        start: 30,
        end: 50,
        rows: 3,
    });
    screen.update_top_row_cutout(CLIENT, cutout).unwrap();
    assert_bar_height(&screen, 0, 3);
    screen.render_to_clients().unwrap();
    assert_bar_height(&screen, 1, 3);
    while ptys.try_recv().is_ok() {}
    while plugins.try_recv().is_ok() {}

    let go_to = |screen: &mut Screen, index: usize| {
        let position = screen.core.tabs[&TabId::new(index)].position();
        screen
            .switch_active_tab(position, None, true, CLIENT)
            .unwrap();
    };
    go_to(&mut screen, 0);
    assert_bar_height(&screen, 0, 3);
    assert_eq!(awaited(&screen), [PluginId::new(1)]);
    let told = std::iter::from_fn(|| plugins.try_recv().ok())
        .filter_map(|(instruction, _)| match instruction {
            PluginInstruction::Update(updates) => Some(updates),
            _ => None,
        })
        .flatten()
        .filter_map(|(plugin, _, event)| match event {
            Event::ModeUpdate(mode) if plugin == Some(PluginId::new(1)) => Some(mode.top_cutout),
            _ => None,
        })
        .last();
    assert_eq!(told, Some(cutout));
    draw(&mut screen, 1, "");
    assert_eq!(awaited(&screen), [PluginId::new(1)], "an empty frame");
    draw(&mut screen, 1, "tabs");
    assert!(awaited(&screen).is_empty());
    screen.render_to_clients().unwrap();
    let resized = std::iter::from_fn(|| ptys.try_recv().ok())
        .any(|(instruction, _)| matches!(instruction, PtyWriteInstruction::ResizePty(..)));
    assert!(!resized, "the tab's program was resized in view");

    // Tabs the client has seen are shown at once.
    for index in [1, 0] {
        go_to(&mut screen, index);
        assert!(awaited(&screen).is_empty(), "{index}");
    }
}

#[test]
fn mirrored_viewers_wait_for_their_own_first_plugin_frame() {
    let other = ClientId::new(2);
    let plugin = PluginId::new(1);
    for (first, second) in [(CLIENT, other), (other, CLIENT)] {
        let size = Size { cols: 80, rows: 24 };
        let mut screen = create_new_screen(size, false, false);
        let (sender, _plugins) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
        tab_with_bar(&mut screen, 0, 1, false);
        new_tab(&mut screen, 2, TabId::new(1));
        screen.add_client(other).unwrap();
        screen.set_client_size(other, size).unwrap();
        screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
        assert_eq!(screen.core.render_blocker.blocking_plugins.len(), 2);
        for viewer in [first, second] {
            let frame = PluginRenderAsset::new(plugin, viewer, b"tabs".to_vec());
            screen.handle_plugin_render_assets(vec![frame]).unwrap();
            let waits = &screen.core.render_blocker.blocking_plugins;
            assert!(!waits.contains_key(&(plugin, viewer)));
            assert_eq!(waits.contains_key(&(plugin, second)), viewer == first);
        }
    }
}

#[test]
fn blank_plugin_first_frame_wait_expires_once_per_viewer() {
    use std::time::Duration;
    let size = Size { cols: 80, rows: 24 };
    let mut screen = create_new_screen(size, false, false);
    let (sender, _plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 1, false);
    new_tab(&mut screen, 2, TabId::new(1));
    let plugin = PluginId::new(1);
    let visit = |screen: &mut Screen| {
        screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
        screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    };
    visit(&mut screen);
    let start = screen.core.render_blocker.blocking_plugins[&(plugin, CLIENT)];
    let blank = PluginRenderAsset::new(plugin, CLIENT, vec![]);
    screen.handle_plugin_render_assets(vec![blank]).unwrap();
    visit(&mut screen);
    let blocker = &mut screen.core.render_blocker;
    assert!(!blocker.can_render_at(start + Duration::from_millis(99)));
    assert!(blocker.can_render_at(start + Duration::from_millis(100)));
    visit(&mut screen);
    assert!(screen.core.render_blocker.blocking_plugins.is_empty());

    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.set_client_size(other, size).unwrap();
    visit(&mut screen);
    assert_eq!(screen.core.render_blocker.blocking_plugins.len(), 1);
    screen.remove_client(CLIENT).unwrap();
    assert!(screen.core.render_blocker.expired.is_empty());
    assert!(screen
        .core
        .render_blocker
        .blocking_plugins
        .contains_key(&(plugin, other)));
    screen.close_tab_by_id(TabId::new(0)).unwrap();
    assert!(screen.core.render_blocker.blocking_plugins.is_empty());
}

/// The plugins of a tab opened in the background hear of no tabs, so their first frames are blank.
/// Those must not hold the frames of the tab in view.
#[test]
fn a_blank_frame_in_a_tab_out_of_sight_ends_its_wait() {
    let size = Size { cols: 80, rows: 24 };
    let mut screen = create_non_mirrored_screen(size);
    let (sender, _plugins) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    tab_with_bar(&mut screen, 0, 1, false);
    tab_with_bar(&mut screen, 1, 1, false);
    let wait = (PluginId::new(1), CLIENT);
    let blank = |screen: &mut Screen| {
        let frame = PluginRenderAsset::new(wait.0, wait.1, vec![]);
        screen.handle_plugin_render_assets(vec![frame]).unwrap();
    };
    // As a layout does for each plugin it loads, also in a tab that takes no focus.
    let blocker = &mut screen.core.render_blocker;
    blocker.register_blocking_plugin(wait.0, wait.1);
    blank(&mut screen);
    let waits = |screen: &Screen| {
        let blocker = &screen.core.render_blocker;
        (
            blocker.blocking_plugins.contains_key(&wait),
            blocker.expired.contains(&wait),
        )
    };
    assert_eq!(waits(&screen), (false, false));

    // The client still gets the bar with its first sight of the tab.
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    blank(&mut screen);
    assert_eq!(waits(&screen), (true, false));
}

/// Floating layouts have focus hints of their own.
#[test]
fn tab_bar_height_changes_for_a_cutout_keep_the_focused_floating_pane() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let _server = screen_wired_to_server(&mut screen);
    let run = RunPluginOrAlias::RunPlugin(RunPlugin {
        location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("tab-bar")),
        ..Default::default()
    });
    let layout = TiledPaneLayout {
        children: vec![
            TiledPaneLayout {
                run: Some(Run::Plugin(run.clone())),
                split_size: Some(yinz_types::geometry::SplitSize::Fixed(1)),
                borderless: Some(true),
                ..Default::default()
            },
            TiledPaneLayout::default(),
        ],
        ..Default::default()
    };
    let hinted = vec![
        FloatingPaneLayout {
            focus: Some(true),
            ..Default::default()
        },
        FloatingPaneLayout::default(),
    ];
    let id = TabId::new(0);
    screen
        .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    let floating = [11, 12].map(|pane| (TerminalId::new(pane), None));
    screen
        .apply_layout(
            layout,
            hinted,
            vec![(TerminalId::new(1), None)],
            floating.to_vec(),
            HashMap::from([(run, vec![PluginId::new(1)])]),
            id,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    let bar = PaneId::Plugin(PluginId::new(1));
    let focused = PaneId::Terminal(TerminalId::new(12));
    let tab = screen.core.tabs.get_mut(&id).unwrap();
    tab.set_pane_selectable(bar, false);
    tab.focus_pane_with_id(focused, true, false, CLIENT)
        .unwrap();
    for rows in [2, 3] {
        let cutout = yinz_types::data::CutoutColumns {
            start: 30,
            end: 50,
            rows,
        };
        screen.update_top_row_cutout(CLIENT, Some(cutout)).unwrap();
        screen.render_to_clients().unwrap();
        let tab = &screen.core.tabs[&id];
        let height = tab.get_pane_with_id(bar).unwrap().position_and_size().rows;
        assert_eq!(height.as_usize(), rows);
        assert_eq!(tab.get_active_pane_id(CLIENT), Some(focused));
    }
}

fn grouped_screen() -> Screen {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    for (id, group) in [(0, 0), (1, 1), (2, 0), (3, 1)] {
        let tab = TabId::new(id);
        new_tab(&mut screen, id as u32 + 1, tab);
        screen.restore_tab_group(
            tab,
            &TiledPaneLayout {
                tab_group: Some(TabGroupInfo {
                    id: group,
                    name: format!("Group {group}"),
                }),
                group_focused: true,
                ..Default::default()
            },
        );
    }
    screen
}

#[test]
fn web_agents_snapshot_tracks_moves_renames_and_project_group_names() {
    use super::agent_control::{web_agents_reference, web_agents_snapshot};
    use yinz_types::agent::{AgentInfo, AgentSource, AgentState};

    let mut screen = grouped_screen();
    let pane = PaneId::Terminal(TerminalId::new(4));
    for id in [1, 3, 4] {
        screen.with_pane(PaneId::Terminal(TerminalId::new(id)), |pane| {
            pane.terminal_mut().unwrap().set_agent_info(Some(AgentInfo {
                kind: "codex".into(),
                state: AgentState::Idle,
                source: AgentSource::Reported,
                detail: None,
                waiting_on: None,
                wait_reason: None,
                wait_needs_a_person: false,
                cwd: None,
                session_id: Some(format!("conversation-{id}")),
                run_id: None,
            }));
        });
    }
    screen.core.pane_projects.insert(
        PaneId::Terminal(TerminalId::new(3)),
        "Shared Project".into(),
    );
    screen
        .update_pane_metadata(pane, "swamp.issue".into(), Some("moving".into()))
        .unwrap();
    let before = web_agents_snapshot(&mut screen);
    assert_eq!(before.len(), 3);
    for row in &before {
        assert_eq!(
            row.tab_group,
            Some(if row.pane.id == pane {
                TabGroupInfo {
                    id: 1,
                    name: "Group 1".into(),
                }
            } else {
                TabGroupInfo {
                    id: 0,
                    name: "Shared Project".into(),
                }
            })
        );
    }
    let agent = before.iter().find(|row| row.pane.id == pane).unwrap();
    assert_eq!(agent.pane.metadata["swamp.issue"], "moving");
    let reference = web_agents_reference(agent);
    screen
        .tab_group_action(
            Action::RenameTabGroup {
                id: 1,
                name: "Release".into(),
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    let renamed = web_agents_snapshot(&mut screen);
    let row = renamed.iter().find(|row| row.matches(&reference)).unwrap();
    assert_eq!(
        row.tab_group,
        Some(TabGroupInfo {
            id: 1,
            name: "Release".into()
        })
    );
    screen.core.default_mode_info.tab_groups = Some(false);
    let disabled = web_agents_snapshot(&mut screen);
    assert_eq!(
        disabled
            .iter()
            .find(|row| row.matches(&reference))
            .unwrap()
            .tab_group,
        row.tab_group
    );
    screen.core.default_mode_info.tab_groups = Some(true);
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
    screen
        .tab_group_action(
            Action::MovePaneToPreviousTabGroup,
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    screen.settle_tabs().unwrap();
    let moved = web_agents_snapshot(&mut screen);
    assert_eq!(moved.len(), 3);
    assert_eq!(
        moved
            .iter()
            .find(|row| row.matches(&reference))
            .unwrap()
            .pane
            .metadata["swamp.issue"],
        "moving"
    );
    assert!(moved.iter().all(|row| row.tab_group
        == Some(TabGroupInfo {
            id: 0,
            name: "Shared Project".into(),
        })));
}

#[test]
fn warped_tabs_carry_their_groups_displayed_name() {
    for project in [None, Some("工程")] {
        let mut screen = grouped_screen();
        if let Some(project) = project {
            screen
                .core
                .pane_projects
                .insert(PaneId::Terminal(TerminalId::new(1)), project.to_owned());
        }
        let (_, _, prepared) = screen
            .check_tab_can_be_warped(Some(TabId::new(0)), CLIENT)
            .unwrap();
        assert_eq!(
            prepared.tiled_layout.tab_group,
            Some(TabGroupInfo {
                id: 0,
                name: project.unwrap_or("Group 0").to_owned(),
            })
        );
        assert!(!prepared.tiled_layout.group_focused);
    }
}

#[test]
fn warped_groups_stay_together_when_project_labels_change() {
    for existing in [false, true] {
        let mut source = grouped_screen();
        for (terminal, project) in [(1, "alpha"), (3, "beta")] {
            source
                .core
                .pane_projects
                .insert(PaneId::Terminal(TerminalId::new(terminal)), project.into());
        }
        let mut destination = grouped_screen();
        if existing {
            destination.core.tab_groups.get_mut(&1).unwrap().name = "alpha + beta".into();
        }
        let mut arrivals = vec![];
        for (tab, project) in [(0, "alpha"), (2, "beta")] {
            let tab = TabId::new(tab);
            let (_, _, prepared) = source.check_tab_can_be_warped(Some(tab), CLIENT).unwrap();
            assert_eq!(
                prepared.tiled_layout.tab_group.as_ref().unwrap().name,
                if arrivals.is_empty() {
                    "alpha + beta"
                } else {
                    "beta"
                }
            );
            let payload = source
                .take_released_tab_for_warp(None, tab, vec![], prepared)
                .unwrap();
            assert_eq!(
                payload.source_instance_id,
                Some(source.core.instance_id.to_string())
            );
            let arrived = adopt_grouped_tab(&mut destination, *payload);
            let terminal = destination.core.tabs[&arrived].get_all_pane_ids()[0];
            destination
                .core
                .pane_projects
                .insert(terminal, project.into());
            arrivals.push(arrived);
            assert_eq!(
                destination
                    .tab_group_name(destination.core.tab_group_ids[&arrivals[0]])
                    .as_deref(),
                Some(if arrivals.len() == 1 {
                    "alpha"
                } else {
                    "alpha + beta"
                })
            );
        }
        let group = destination.core.tab_group_ids[&arrivals[0]];
        assert_eq!(destination.core.tab_group_ids[&arrivals[1]], group);
        assert_eq!(group, if existing { 1 } else { 2 });
    }
}

#[test]
fn warped_group_identity_includes_the_source_instance_and_expires_with_the_group() {
    let source = grouped_screen();
    let other_source = grouped_screen();
    assert_ne!(source.core.instance_id, other_source.core.instance_id);
    let source = source.core.instance_id.to_string();
    let other_source = other_source.core.instance_id.to_string();
    let payload = |instance: &str, id, name: &str| yinz_types::data::WarpedTab {
        source_instance_id: Some(instance.into()),
        tiled_layout: TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id,
                name: name.into(),
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut destination = grouped_screen();
    for (instance, id, name, expected) in [
        (&source, 0, "first", 2),
        (&source, 1, "second", 3),
        (&other_source, 0, "other", 4),
        (&source, 0, "Group 1", 2),
        (&source, 1, "other", 3),
        (&other_source, 0, "first", 4),
    ] {
        let tab = adopt_grouped_tab(&mut destination, payload(instance, id, name));
        assert_eq!(destination.core.tab_group_ids[&tab], expected);
    }
    assert_eq!(destination.warp.warped_tab_groups.len(), 3);
    for tab in destination.group_tabs(2) {
        destination.close_tab_by_id(tab).unwrap();
    }
    assert_eq!(destination.warp.warped_tab_groups.len(), 2);
    assert!(!destination
        .warp
        .warped_tab_groups
        .contains_key(&(source.clone(), 0)));
    let tab = adopt_grouped_tab(&mut destination, payload(&source, 0, "Group 1"));
    assert_eq!(destination.core.tab_group_ids[&tab], 1);
    let remapped = adopt_grouped_tab(&mut destination, payload(&source, 9, "temporary"));
    let prior = destination.core.tab_group_ids[&remapped];
    let layout = TiledPaneLayout {
        tab_group: Some(TabGroupInfo {
            id: 1,
            name: "Group 1".into(),
        }),
        ..Default::default()
    };
    destination.restore_tab_group(remapped, &layout);
    assert!(destination.core.tabs.contains_key(&remapped));
    assert!(!destination.core.tab_groups.contains_key(&prior));
    let next = adopt_grouped_tab(&mut destination, payload(&source, 9, "second"));
    assert_eq!(destination.core.tab_group_ids[&next], 3);
    assert_eq!(destination.warp.warped_tab_groups[&(other_source, 0)], 4);
}

fn adopt_grouped_tab(screen: &mut Screen, payload: yinz_types::data::WarpedTab) -> TabId {
    let (to_plugin, receiver) = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    let tab = screen.get_new_tab_id();
    screen
        .place_adopted_tab(
            payload,
            crate::pty::AdoptedTabPanes {
                tiled: vec![],
                floating: vec![],
            },
            CLIENT,
            false,
            None,
            None,
            None,
        )
        .unwrap();
    let layout = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            PluginInstruction::NewTab(_, _, layout, _, _, _, _, _, _, _) => layout,
            _ => None,
        })
        .unwrap();
    keep_draining(receiver);
    screen
        .apply_layout(
            layout,
            vec![],
            vec![(TerminalId::new(tab.get() as u32 + 10), None)],
            vec![],
            HashMap::new(),
            tab,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    tab
}

#[test]
fn adopted_tabs_match_group_labels_using_destination_ids() {
    for (name, project, duplicate, expected_group) in [
        (Some("Group 1"), false, false, 1),
        (Some("Incoming"), false, false, 2),
        (Some("工程"), true, false, 1),
        (Some("Group 1"), false, true, 0),
        (Some("group 1"), false, false, 2),
        (Some("Default"), false, false, 0),
        (None, false, false, 1),
    ] {
        let mut screen = grouped_screen();
        screen.core.tab_groups.get_mut(&0).unwrap().name = if duplicate {
            "Group 1".into()
        } else {
            "Default".into()
        };
        if project {
            screen
                .core
                .pane_projects
                .insert(PaneId::Terminal(TerminalId::new(2)), "工程".into());
        }
        let saved_name = screen
            .core
            .tab_groups
            .get(&expected_group)
            .map(|g| g.name.clone());
        let preferred = screen
            .core
            .tab_groups
            .get(&expected_group)
            .and_then(|g| g.preferred);
        let (to_plugin, receiver) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        let tab = screen.get_new_tab_id();
        screen
            .place_adopted_tab(
                yinz_types::data::WarpedTab {
                    tiled_layout: TiledPaneLayout {
                        tab_group: name.map(|name| TabGroupInfo {
                            id: 0,
                            name: name.to_owned(),
                        }),
                        group_focused: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                crate::pty::AdoptedTabPanes {
                    tiled: vec![],
                    floating: vec![],
                },
                CLIENT,
                false,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(screen.core.tab_group_ids[&tab], expected_group, "{name:?}");
        assert!(screen.warp.warped_tab_groups.is_empty());
        assert_eq!(
            screen.core.tab_groups[&expected_group].name,
            saved_name.unwrap_or_else(|| name.unwrap().to_owned()),
        );
        assert_eq!(screen.core.tab_groups[&expected_group].preferred, preferred);
        let layout = receiver
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::NewTab(_, _, layout, _, _, _, _, _, _, _) => layout,
                _ => None,
            })
            .unwrap();
        assert_eq!(
            layout.tab_group.as_ref().map(|g| g.id),
            name.map(|_| expected_group)
        );
        assert!(!layout.group_focused);
        assert_eq!(
            screen.core.next_tab_group_id,
            if expected_group == 2 { 3 } else { 2 }
        );
    }
}

#[test]
fn rolled_back_tabs_restore_group_identity_and_existing_names() {
    for (duplicate, project, pruned) in [
        (true, false, false),
        (false, true, false),
        (true, false, true),
        (false, true, true),
    ] {
        let mut screen = grouped_screen();
        if duplicate {
            screen.core.tab_groups.get_mut(&0).unwrap().name = "Group 1".into();
        }
        if project {
            for (terminal, name) in [(2, "departing"), (4, "remaining")] {
                screen
                    .core
                    .pane_projects
                    .insert(PaneId::Terminal(TerminalId::new(terminal)), name.to_owned());
            }
        }
        if pruned {
            screen.close_tab_by_id(TabId::new(3)).unwrap();
        }
        let (_, _, prepared) = screen
            .check_tab_can_be_warped(Some(TabId::new(1)), CLIENT)
            .unwrap();
        let group = prepared.tiled_layout.tab_group.clone().unwrap();
        assert_eq!(group.id, 1);
        assert_eq!(
            group.name,
            if project && pruned {
                "departing"
            } else if project {
                "departing + remaining"
            } else {
                "Group 1"
            }
        );
        screen.empty_and_close_tab(TabId::new(1));
        assert_eq!(screen.core.tab_groups.contains_key(&1), !pruned);
        if project && !pruned {
            assert_eq!(screen.tab_group_name(1).as_deref(), Some("remaining"));
        }
        let preferred = screen
            .core
            .tab_groups
            .get(&1)
            .and_then(|group| group.preferred);
        let (to_plugin, receiver) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
        let restored = screen.get_new_tab_id();
        let source = (screen.core.instance_id.to_string(), group.id);
        screen.warp.warped_tab_groups.insert(source.clone(), 0);
        screen
            .place_adopted_tab(
                yinz_types::data::WarpedTab {
                    source_instance_id: Some(source.0.clone()),
                    tiled_layout: prepared.tiled_layout,
                    ..Default::default()
                },
                crate::pty::AdoptedTabPanes {
                    tiled: vec![],
                    floating: vec![],
                },
                CLIENT,
                true,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(screen.core.tab_group_ids[&restored], group.id);
        assert_eq!(screen.warp.warped_tab_groups[&source], 0);
        let expected_name = if pruned {
            group.name.as_str()
        } else {
            "Group 1"
        };
        assert_eq!(screen.core.tab_groups[&1].name, expected_name);
        assert_eq!(screen.core.tab_groups[&1].preferred, preferred);
        assert_eq!(screen.core.tab_group_ids[&TabId::new(0)], 0);
        if !pruned {
            assert_eq!(screen.core.tab_group_ids[&TabId::new(3)], group.id);
        }
        assert_eq!(screen.core.next_tab_group_id, 2);
        let layout = receiver
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                PluginInstruction::NewTab(_, _, layout, _, _, _, _, _, _, _) => layout,
                _ => None,
            })
            .unwrap();
        assert_eq!(
            layout.tab_group,
            Some(TabGroupInfo {
                id: 1,
                name: expected_name.into()
            })
        );
        assert!(!layout.group_focused);
    }
}

#[test]
fn group_names_follow_distinct_projects_in_tab_order() {
    let mut screen = grouped_screen();
    screen.core.pane_projects = [(1, "x"), (3, "y"), (2, "z"), (4, "z")]
        .into_iter()
        .map(|(id, name)| (PaneId::Terminal(TerminalId::new(id)), name.to_owned()))
        .collect();
    screen
        .get_tab_by_id_mut(TabId::new(0))
        .unwrap()
        .rename_by_user("notes".into());
    assert_eq!(screen.tab_group_info(TabId::new(0)).unwrap().name, "x + y");
    assert_eq!(screen.tab_group_name(1).unwrap(), "z");
    screen.move_group_tab(TabId::new(0), true).unwrap();
    assert_eq!(screen.tab_group_name(0).unwrap(), "y + x");
    screen.close_tab_by_id(TabId::new(2)).unwrap();
    assert_eq!(screen.tab_group_name(0).unwrap(), "x");
    screen
        .core
        .pane_projects
        .remove(&PaneId::Terminal(TerminalId::new(1)));
    assert_eq!(screen.tab_group_name(0).unwrap(), "Group 0");
}

#[test]
fn default_group_uses_projects_and_falls_back_when_none_are_known() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    assert_eq!(screen.tab_group_name(0).unwrap(), "Default");
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "x".into());
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(99)), "unrelated".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "x");
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "\n\r".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "Default");
}

#[test]
fn group_names_include_each_project_within_a_tab_without_branch_labels() {
    let mut screen = grouped_screen();
    screen
        .get_tab_by_id_mut(TabId::new(0))
        .unwrap()
        .horizontal_split(
            PaneId::Terminal(TerminalId::new(9)),
            None,
            None,
            CLIENT,
            None,
            None,
        )
        .unwrap();
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "x".into());
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(9)), "y".into());
    screen
        .core
        .tab_projects
        .insert(TabId::new(0), "x:main + y:topic".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "x + y");
}

#[test]
fn group_navigation_uses_local_order_and_remembers_tabs() {
    let mut screen = grouped_screen();
    screen.switch_tab_next(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    screen.switch_tab_prev(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
    screen
        .tab_group_action(
            Action::GoToTabInGroup {
                index: TabNumber::new(1),
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(0));
    screen.toggle_tab(CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
    screen
        .tab_group_action(
            Action::GoToNextTabGroup,
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    assert_eq!(
        screen.group_for_client(Some(CLIENT)),
        0,
        "explicit positions remain session-wide"
    );
}

#[test]
fn group_navigation_defers_stable_targets_until_tabs_load() {
    for closed in [None, Some(TabId::new(1)), Some(TabId::new(4))] {
        let mut screen = grouped_screen();
        let target = TabId::new(4);
        screen
            .new_tab(target, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        let mut pending = PendingEvents::default();
        screen
            .tab_group_action(
                Action::GoToTabInGroup {
                    index: TabNumber::new(3),
                },
                CLIENT,
                None,
                &mut pending.tab_switches,
            )
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
        assert_eq!(pending.tab_switches.queued(), [(target, CLIENT)]);
        if let Some(closed) = closed {
            screen.close_tab_by_id(closed).unwrap();
        }
        if closed != Some(target) {
            screen
                .apply_layout(
                    TiledPaneLayout::default(),
                    vec![],
                    vec![(TerminalId::new(9), None)],
                    vec![],
                    HashMap::new(),
                    target,
                    false,
                    CLIENT,
                    None,
                )
                .unwrap();
            assert!(!screen.core.tabs[&target].is_pending());
            if closed.is_some() {
                assert_eq!(screen.core.tabs[&target].position(), TabPosition::new(3));
            }
        }
        assert!(!screen.has_pending_tabs());
        screen.apply_deferred_navigation(&mut pending).unwrap();
        assert!(pending.tab_switches.queued().is_empty());
        assert_eq!(
            screen.core.active_tab_ids[&CLIENT],
            if closed == Some(target) {
                TabId::new(3)
            } else {
                target
            }
        );
    }
}

#[test]
fn the_last_group_navigation_request_wins_even_when_its_target_repeats() {
    for (last, expected) in [(1, 1), (2, 3)] {
        let mut screen = grouped_screen();
        let loading = TabId::new(4);
        screen
            .new_tab(loading, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        let mut pending = PendingEvents::default();
        for index in [1, 2, last] {
            screen
                .tab_group_action(
                    Action::GoToTabInGroup {
                        index: TabNumber::new(index),
                    },
                    CLIENT,
                    None,
                    &mut pending.tab_switches,
                )
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
        }
        assert_eq!(pending.tab_switches.queued().len(), 2);
        assert_eq!(
            pending.tab_switches.queued().last(),
            Some(&(TabId::new(expected), CLIENT))
        );
        screen.close_tab_by_id(loading).unwrap();
        screen.apply_deferred_navigation(&mut pending).unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(expected));
    }
}

#[test]
fn group_navigation_to_loaded_tab_waits_for_other_pending_tabs() {
    let mut screen = grouped_screen();
    screen
        .new_tab(TabId::new(4), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    let mut pending = PendingEvents::default();
    screen
        .tab_group_action(
            Action::GoToTabInGroup {
                index: TabNumber::new(1),
            },
            CLIENT,
            None,
            &mut pending.tab_switches,
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    assert_eq!(pending.tab_switches.queued(), [(TabId::new(1), CLIENT)]);
}

#[test]
fn closing_the_group_with_the_last_pending_tab_releases_navigation_once() {
    use super::paneless_plugins::{answer, completion, Harness};
    use crate::screen::thread_main::{process_instruction, EventLoopState};

    let mut harness = Harness::new();
    let mut state = EventLoopState::default();
    let first = TabId::new(0);
    let second = TabId::new(1);
    new_tab(&mut harness.screen, 2, second);
    harness.screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
    let group_action = |action| ScreenInstruction::TabGroup(action, CLIENT, None);
    let mut dispatch = |screen: &mut Screen, instruction| {
        assert!(process_instruction(screen, &mut state, instruction)
            .unwrap()
            .is_continue());
    };
    dispatch(&mut harness.screen, group_action(Action::NewTabGroup));
    let (loading, completion_tx) = harness
        .plugin_instructions()
        .into_iter()
        .find_map(|op| match op {
            PluginInstruction::NewTab(.., tab, _, _, _, _, end) => Some((tab, end)),
            _ => None,
        })
        .unwrap();
    let screen = &mut harness.screen;
    let id = screen.core.tab_group_ids[&loading];
    let (done, mut result) = completion();
    let switch = group_action(Action::GoToTabInGroup {
        index: TabNumber::new(2),
    });
    let move_first = ScreenInstruction::MoveTab {
        tab: TabTarget::Id(first),
        direction: Direction::Right,
        completion: Some(done),
    };
    dispatch(screen, switch);
    dispatch(screen, move_first);
    assert_eq!(screen.core.active_tab_ids[&CLIENT], first);
    assert_eq!(screen.navigation_tabs(first), [first, second]);
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));

    dispatch(screen, group_action(Action::CloseTabGroup { id }));
    let assert_navigation = |screen: &Screen| {
        assert!(!screen.has_pending_tabs());
        assert_eq!(screen.core.tabs.len(), 2);
        assert_eq!(screen.core.active_tab_ids[&CLIENT], second);
        assert_eq!(screen.navigation_tabs(first), [second, first]);
    };
    assert_navigation(screen);
    assert_eq!(answer(result).error_message, None);

    let late_layout = ApplyLayoutRequest {
        layout: TiledPaneLayout::default(),
        floating_panes_layout: vec![],
        new_pane_pids: vec![(TerminalId::new(3), None)],
        new_floating_pane_pids: vec![],
        adopted_terminals: vec![],
        new_plugin_ids: HashMap::new(),
        tab_id: loading,
        should_change_focus_to_new_tab: true,
        client_id: CLIENT,
        completion_tx,
        blocking_terminal: None,
    };
    dispatch(
        screen,
        ScreenInstruction::ApplyLayout(Box::new(late_layout)),
    );
    assert_navigation(screen);
}

#[test]
fn new_group_tab_captures_membership_before_layout_arrives() {
    let mut screen = grouped_screen();
    let (tx, rx): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    screen
        .tab_group_action(Action::NewTabGroup, CLIENT, None, &mut Default::default())
        .unwrap();
    let tab = screen.core.tabs.keys().next_back().copied().unwrap();
    let group = screen.core.tab_group_ids[&tab];
    assert_eq!(screen.core.tab_groups[&group].name, "Group 2");
    assert!(screen.core.tabs[&tab].is_pending());
    assert!(rx
        .try_iter()
        .any(|(i, _)| matches!(i, PluginInstruction::NewTab(..))));
    screen
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    screen
        .apply_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(TerminalId::new(9), None)],
            vec![],
            HashMap::new(),
            tab,
            true,
            CLIENT,
            None,
        )
        .unwrap();
    assert_eq!(screen.core.tab_group_ids[&tab], group);
    let next = screen.get_new_tab_id();
    new_tab(&mut screen, 10, next);
    assert_eq!(screen.core.tab_group_ids[&next], group);
}

#[test]
fn closing_tabs_removes_only_empty_groups_and_relocates_focus() {
    let mut screen = grouped_screen();
    screen.close_tab_by_id(TabId::new(3)).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    assert_eq!(screen.core.tab_groups.len(), 2);
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    assert_eq!(screen.group_for_client(Some(CLIENT)), 0);
    assert_eq!(screen.core.tab_groups.len(), 1);
    assert!(!screen.core.tab_groups.contains_key(&1));
    assert!(screen
        .tab_group_action(
            Action::RenameTabGroup {
                id: 1,
                name: "Gone".into()
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .is_err());
}

#[test]
fn closing_group_syncs_scroll_mode_for_every_relocated_client() {
    for destination_scrolled in [false, true] {
        let mut screen = grouped_screen();
        let other = ClientId::new(2);
        screen.add_client(other).unwrap();
        screen.go_to_tab(TabNumber::new(2), other).unwrap();
        for id in if destination_scrolled { [0, 2] } else { [1, 3] } {
            let pane = screen
                .core
                .tabs
                .get_mut(&TabId::new(id))
                .unwrap()
                .get_pane_with_id_mut(PaneId::Terminal(TerminalId::new(id as u32 + 1)))
                .unwrap();
            pane.terminal_mut()
                .unwrap()
                .handle_pty_bytes(b"scrollback\r\n".repeat(100));
            pane.terminal_mut().unwrap().scroll_up(5);
        }
        let (before, after) = if destination_scrolled {
            (InputMode::Normal, InputMode::Scroll)
        } else {
            (InputMode::Scroll, InputMode::Normal)
        };
        for client in [CLIENT, other] {
            screen.change_mode(before, None, client).unwrap();
            assert_eq!(
                screen.active_pane_is_scrolled(client),
                !destination_scrolled
            );
        }
        let receiver = screen_wired_to_server(&mut screen);
        screen
            .tab_group_action(
                Action::CloseTabGroup { id: 1 },
                CLIENT,
                None,
                &mut Default::default(),
            )
            .unwrap();
        let modes: HashMap<_, _> = receiver
            .try_iter()
            .filter_map(|(instruction, _)| match instruction {
                ServerInstruction::ChangeMode(client, mode, _) => Some((client, mode)),
                _ => None,
            })
            .collect();
        assert_eq!(modes, HashMap::from([(CLIENT, after), (other, after)]));
        for client in [CLIENT, other] {
            assert_eq!(screen.group_for_client(Some(client)), 0);
            assert_eq!(screen.active_pane_is_scrolled(client), destination_scrolled);
        }
    }
}

#[test]
fn closing_tab_skips_unusable_group_history_and_preferences() {
    for pending in [false, true] {
        for remembered_by in ["history", "preferred", "position"] {
            for fallback_group in [false, true] {
                let mut screen = grouped_screen();
                let source = TabId::new(4);
                new_tab(&mut screen, 5, source);
                if fallback_group {
                    screen.restore_tab_group(
                        source,
                        &TiledPaneLayout {
                            tab_group: Some(TabGroupInfo {
                                id: 2,
                                name: "Closing".into(),
                            }),
                            ..Default::default()
                        },
                    );
                }
                let unusable = TabId::new(1);
                screen
                    .core
                    .tabs
                    .get_mut(&unusable)
                    .unwrap()
                    .suppress_pane(PaneId::Terminal(TerminalId::new(2)), None);
                if pending {
                    screen.close_tab_by_id(unusable).unwrap();
                    screen
                        .new_tab(unusable, (vec![], vec![]), None, Some(CLIENT))
                        .unwrap();
                    screen.core.tab_group_ids.insert(unusable, 1);
                    // Keep the unusable tab first in group order even after recreating it.
                    screen
                        .core
                        .tabs
                        .get_mut(&unusable)
                        .unwrap()
                        .set_position(TabPosition::new(1));
                    screen
                        .core
                        .tabs
                        .get_mut(&TabId::new(2))
                        .unwrap()
                        .set_position(TabPosition::new(2));
                    screen
                        .core
                        .tabs
                        .get_mut(&TabId::new(3))
                        .unwrap()
                        .set_position(TabPosition::new(3));
                    screen
                        .core
                        .tabs
                        .get_mut(&source)
                        .unwrap()
                        .set_position(TabPosition::new(4));
                }
                screen.core.tab_history.insert(
                    CLIENT,
                    if remembered_by == "history" {
                        vec![unusable]
                    } else {
                        vec![]
                    },
                );
                screen.core.tab_groups.get_mut(&1).unwrap().preferred =
                    (remembered_by == "preferred").then_some(unusable);
                screen.close_tab_by_id(source).unwrap();
                assert_eq!(
                    screen.core.active_tab_ids[&CLIENT],
                    TabId::new(3),
                    "pending={pending}, remembered_by={remembered_by}, fallback={fallback_group}"
                );
                assert_eq!(
                    screen.get_active_pane_id(&CLIENT),
                    Some(PaneId::Terminal(TerminalId::new(4)))
                );
            }
        }
    }
}

#[test]
fn group_navigation_recovers_hidden_preferred_terminal() {
    for action in [Action::SwitchTabGroup { id: 0 }, Action::GoToNextTabGroup] {
        let mut screen = grouped_screen();
        let hidden = PaneId::Terminal(TerminalId::new(3));
        screen
            .core
            .tabs
            .get_mut(&TabId::new(2))
            .unwrap()
            .suppress_pane(hidden, None);
        assert!(!screen.core.tabs[&TabId::new(2)].has_selectable_panes());
        let metadata = screen.get_layout_metadata(None, None);
        let (raw, _) =
            yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
        let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
        assert!(layout.tabs[2].1.group_focused);
        screen
            .tab_group_action(action, CLIENT, None, &mut Default::default())
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(hidden));
        assert!(screen.core.tabs[&TabId::new(2)].has_selectable_panes());
    }
}

#[test]
fn palette_moves_stay_in_source_group_and_wrap_in_both_directions() {
    for direction in [Direction::Left, Direction::Right] {
        for source in [0, 2, 4] {
            let mut screen = grouped_screen();
            screen.go_to_tab(TabNumber::new(1), CLIENT).unwrap();
            new_tab(&mut screen, 5, TabId::new(4));
            let source = TabId::new(source);
            let destination = match (source.get(), direction) {
                (0, Direction::Left) | (2, Direction::Right) => TabId::new(4),
                (0, Direction::Right) | (4, Direction::Left) => TabId::new(2),
                _ => TabId::new(0),
            };
            let pane = PaneId::Terminal(TerminalId::new(source.get() as u32 + 1));
            // Palette actions retain their source even if the client has since changed groups.
            screen.go_to_tab(TabNumber::new(2), CLIENT).unwrap();
            screen
                .move_command_palette_pane(pane, source, Some(direction), CLIENT)
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], destination);
            assert_eq!(screen.core.tab_group_ids[&destination], 0);
            assert!(screen.core.tabs[&destination].has_pane_with_pid(&pane));
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        }
    }
}

#[test]
fn palette_move_from_singleton_group_reports_no_other_tab() {
    for direction in [Direction::Left, Direction::Right] {
        let mut screen = grouped_screen();
        screen.close_tab_by_id(TabId::new(1)).unwrap();
        let source = TabId::new(3);
        let pane = PaneId::Terminal(TerminalId::new(4));
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
        screen
            .move_command_palette_pane(pane, source, Some(direction), CLIENT)
            .unwrap();
        assert_eq!(screen.core.tabs.len(), 3);
        assert_eq!(screen.core.active_tab_ids[&CLIENT], source);
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        assert!(rx.try_iter().any(|(instruction, _)| matches!(
            instruction,
            ScreenInstruction::Notify(message, ..) if message == "Pane was not moved: no other tab"
        )));
    }
}

#[test]
fn closing_a_tab_keeps_group_history_ready_for_toggle() {
    let mut screen = grouped_screen();
    new_tab(&mut screen, 5, TabId::new(4));
    screen.close_tab_by_id(TabId::new(4)).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    assert_eq!(screen.core.tab_groups[&1].preferred, Some(TabId::new(3)));
    assert!(!screen.core.tab_history[&CLIENT].contains(&TabId::new(4)));
    screen.toggle_tab(CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
}

#[test]
fn group_close_and_reorder_preserve_other_groups() {
    let mut screen = grouped_screen();
    screen.move_active_tab_to_left(CLIENT).unwrap();
    assert_eq!(
        screen.core.tabs[&TabId::new(0)].position(),
        TabPosition::new(0)
    );
    assert_eq!(
        screen.core.tabs[&TabId::new(2)].position(),
        TabPosition::new(2)
    );
    assert_eq!(
        screen.core.tabs[&TabId::new(3)].position(),
        TabPosition::new(1)
    );
    screen
        .tab_group_action(
            Action::CloseTabGroup { id: 1 },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.tabs.len(), 2);
    assert!(screen.core.tabs.contains_key(&TabId::new(0)));
    assert!(screen.core.tabs.contains_key(&TabId::new(2)));
}

#[test]
fn closing_last_group_confirms_before_removing_its_guarding_plugin() {
    for destination in ["none", "pending", "nonselectable", "loaded"] {
        let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
        let (plugin_tx, _plugin_rx) = channels::unbounded();
        screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(plugin_tx));
        new_tab(&mut screen, 1, TabId::new(0));
        new_tab(&mut screen, 2, TabId::new(1));
        let plugin = PluginId::new(42);
        add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(plugin), false);
        screen.set_quit_notice(plugin, Some("agent is still working".into()), true);
        if destination != "none" {
            let other = TabId::new(2);
            if destination == "pending" {
                screen.new_tab(other, (vec![], vec![]), None, None).unwrap();
            } else {
                new_tab(&mut screen, 3, other);
                if destination == "nonselectable" {
                    screen
                        .core
                        .tabs
                        .get_mut(&other)
                        .unwrap()
                        .suppress_pane(PaneId::Terminal(TerminalId::new(3)), None);
                }
            }
            screen.restore_tab_group(
                other,
                &TiledPaneLayout {
                    tab_group: Some(TabGroupInfo {
                        id: 1,
                        name: "Other".into(),
                    }),
                    ..Default::default()
                },
            );
        }
        let acting_client = ClientId::new(2);
        screen.add_client(acting_client).unwrap();
        let before = screen.core.tab_group_ids.clone();
        let (tx, rx) = channels::unbounded();
        screen.core.bus.senders.to_screen = Some(SenderWithContext::new(tx));
        let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
        screen
            .tab_group_action(
                Action::CloseTabGroup { id: 0 },
                acting_client,
                Some(crate::NotificationEnd::new(completion_tx)),
                &mut Default::default(),
            )
            .unwrap();
        let launch = rx
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ScreenInstruction::LaunchPlugin(request) => {
                    let LaunchPluginRequest {
                        run_plugin: plugin,
                        client_id: client,
                        completion_tx: completion,
                        ..
                    } = *request;
                    Some((plugin, client, completion))
                },
                _ => None,
            });
        if destination == "loaded" {
            assert!(launch.is_none());
            assert_eq!(screen.core.tabs.len(), 1);
            assert!(screen.core.tabs.contains_key(&TabId::new(2)));
            assert!(!screen.quit_is_guarded());
        } else {
            let (plugin, client, completion) = launch.expect(destination);
            assert_eq!(client, acting_client);
            let RunPluginOrAlias::RunPlugin(plugin) = plugin else {
                panic!("expected quit confirmation plugin");
            };
            assert_eq!(
                plugin.configuration.inner()["notice"],
                "agent is still working"
            );
            assert_eq!(plugin.configuration.inner()["reason"], "last_pane");
            assert!(completion.is_some());
            assert!(completion_rx.try_recv().is_err());
            drop(completion);
            assert!(completion_rx.try_recv().is_ok());
            assert_eq!(screen.core.tab_group_ids, before, "{destination}");
            assert!(screen.core.tabs[&TabId::new(0)]
                .has_pane_with_pid(&PaneId::Plugin(PluginId::new(42))));
            assert!(screen.quit_is_guarded());
            assert!(screen.core.deferred_tab_closes.is_empty());
        }
    }
}

#[test]
fn closing_last_unguarded_group_closes_every_tab() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    screen
        .tab_group_action(
            Action::CloseTabGroup { id: 0 },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert!(screen.core.tabs.is_empty());
    assert!(screen.core.tab_groups.is_empty());
}

#[test]
fn group_focus_is_per_client() {
    let mut screen = grouped_screen();
    let other = ClientId::new(2);
    screen.add_client(other).unwrap();
    screen.go_to_tab(TabNumber::new(1), other).unwrap();
    assert_eq!(screen.group_for_client(Some(other)), 0);
    assert_eq!(screen.group_for_client(Some(CLIENT)), 1);
    screen
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(2));
    assert_eq!(screen.core.active_tab_ids[&other], TabId::new(0));
}

#[test]
fn saved_groups_round_trip_names_order_membership_and_preferred_tabs() {
    let mut screen = grouped_screen();
    screen
        .tab_group_action(
            Action::RenameTabGroup {
                id: 0,
                name: "工程".into(),
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(1)), "project".into());
    assert_eq!(screen.tab_group_name(0).unwrap(), "project");
    let metadata = screen.get_layout_metadata(None, None);
    let (raw, _) =
        yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
    assert_eq!(
        layout
            .tabs
            .iter()
            .map(|(_, layout, _)| layout.tab_group.as_ref().unwrap().id)
            .collect::<Vec<_>>(),
        vec![0, 1, 0, 1]
    );
    assert_eq!(layout.tabs[0].1.tab_group.as_ref().unwrap().name, "工程");
    assert!(layout.tabs[2].1.group_focused);
    assert!(layout.tabs[3].1.group_focused);
    assert!(!layout.tabs[0].1.group_focused);
    let mut restored = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    for (index, (_, layout, _)) in layout.tabs.iter().enumerate() {
        let id = TabId::new(index);
        restored
            .new_tab(id, (vec![], vec![]), None, Some(CLIENT))
            .unwrap();
        restored.restore_tab_group(id, layout);
    }
    assert_eq!(restored.core.tab_groups[&0].name, "工程");
    assert_eq!(restored.core.tab_groups[&1].preferred, Some(TabId::new(3)));
    assert_eq!(restored.core.next_tab_group_id, 2);
    for (index, (_, layout, _)) in layout.tabs.into_iter().enumerate() {
        restored
            .apply_layout(
                layout,
                vec![],
                vec![(TerminalId::new(index as u32 + 10), None)],
                vec![],
                HashMap::new(),
                TabId::new(index),
                index == 3,
                CLIENT,
                None,
            )
            .unwrap();
    }
    restored
        .tab_group_action(
            Action::SwitchTabGroup { id: 0 },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(restored.core.active_tab_ids[&CLIENT], TabId::new(2));
}

#[test]
fn last_pane_exit_removes_group_but_pending_tabs_keep_it_alive() {
    let mut screen = grouped_screen();
    for id in [1, 3] {
        screen
            .core
            .tabs
            .get_mut(&TabId::new(id))
            .unwrap()
            .close_pane(
                PaneId::Terminal(TerminalId::new(id as u32 + 1)),
                false,
                None,
            );
    }
    screen.settle_tabs().unwrap();
    assert!(!screen.core.tab_groups.contains_key(&1));
    let pending = screen.get_new_tab_id();
    screen
        .new_tab(pending, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen.close_tab_by_id(TabId::new(0)).unwrap();
    screen.close_tab_by_id(TabId::new(2)).unwrap();
    assert!(screen.core.tab_groups.contains_key(&0));
    assert!(screen.core.tabs[&pending].is_pending());
}

#[test]
fn move_pane_between_groups_follows_both_directions_and_wraps() {
    for (action, source, destination) in [
        (Action::MovePaneToNextTabGroup, 0, 1),
        (Action::MovePaneToPreviousTabGroup, 0, 3),
        (Action::MovePaneToNextTabGroup, 3, 2),
        (Action::MovePaneToPreviousTabGroup, 1, 2),
    ] {
        for floating in [false, true] {
            let mut screen = grouped_screen();
            screen.restore_tab_group(
                TabId::new(3),
                &TiledPaneLayout {
                    tab_group: Some(TabGroupInfo {
                        id: 2,
                        name: "Third".into(),
                    }),
                    ..Default::default()
                },
            );
            screen
                .switch_active_tab(TabPosition::new(source), None, true, CLIENT)
                .unwrap();
            let pane = PaneId::Terminal(TerminalId::new(42));
            add_pane_to_tab(&mut screen, TabId::new(source), pane, floating);
            screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .focus_pane_with_id(pane, false, false, CLIENT)
                .unwrap();
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
            screen
                .tab_group_action(action.clone(), CLIENT, None, &mut Default::default())
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(destination));
            assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
            assert_eq!(
                screen.core.tabs[&TabId::new(destination)].pane_id_is_floating(&pane),
                floating
            );
            assert!(!screen.core.tabs[&TabId::new(source)].has_pane_with_pid(&pane));
        }
    }
}

#[test]
fn move_pane_between_groups_syncs_scroll_mode_with_final_focus() {
    for action in [
        Action::MovePaneToNextTabGroup,
        Action::MovePaneToPreviousTabGroup,
    ] {
        for source_scrolled in [false, true] {
            for mode in [InputMode::Normal, InputMode::Scroll, InputMode::Tab] {
                let mut screen = grouped_screen();
                let source = TabId::new(3);
                let destination = TabId::new(2);
                let moved = PaneId::Terminal(TerminalId::new(4));
                let resident = PaneId::Terminal(TerminalId::new(3));
                for (tab, pane, scrolled) in [
                    (source, moved, source_scrolled),
                    (destination, resident, !source_scrolled),
                ] {
                    let pane = screen
                        .core
                        .tabs
                        .get_mut(&tab)
                        .unwrap()
                        .get_pane_with_id_mut(pane)
                        .unwrap();
                    pane.terminal_mut()
                        .unwrap()
                        .handle_pty_bytes(b"scrollback\r\n".repeat(100));
                    if scrolled {
                        pane.terminal_mut().unwrap().scroll_up(5);
                    }
                }
                screen.change_mode(mode, None, CLIENT).unwrap();
                assert_eq!(screen.get_active_pane_id(&CLIENT), Some(moved));
                let receiver = screen_wired_to_server(&mut screen);
                screen
                    .tab_group_action(action.clone(), CLIENT, None, &mut Default::default())
                    .unwrap();

                assert_eq!(screen.core.active_tab_ids[&CLIENT], destination);
                assert_eq!(screen.get_active_pane_id(&CLIENT), Some(moved));
                for (pane, scrolled) in [(moved, source_scrolled), (resident, !source_scrolled)] {
                    assert_eq!(
                        screen.core.tabs[&destination]
                            .get_pane_with_id(pane)
                            .unwrap()
                            .terminal()
                            .unwrap()
                            .scroll_position()
                            .0,
                        if scrolled { 5 } else { 0 },
                    );
                }
                let expected_mode = if mode == InputMode::Tab {
                    mode
                } else if source_scrolled {
                    InputMode::Scroll
                } else {
                    InputMode::Normal
                };
                let changes: Vec<_> = receiver
                    .try_iter()
                    .filter_map(|(instruction, _)| match instruction {
                        ServerInstruction::ChangeMode(client, mode, _) => Some((client, mode)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    changes,
                    if mode == expected_mode {
                        vec![]
                    } else {
                        vec![(CLIENT, expected_mode)]
                    },
                    "action {action:?}, source scrolled {source_scrolled}, initial mode {mode:?}",
                );
                // Apply the queued server response only after checking for intermediate-focus changes.
                for (client, mode) in changes {
                    screen.change_mode(mode, None, client).unwrap();
                }
                assert_eq!(screen.core.mode_info[&CLIENT].mode, expected_mode);
                assert_eq!(screen.active_pane_is_scrolled(CLIENT), source_scrolled);
            }
        }
    }
}

#[test]
fn move_pane_to_group_uses_history_then_preferred_then_first_loaded_tab() {
    for (history, preferred, expected) in [(true, true, 0), (false, true, 2), (false, false, 0)] {
        let mut screen = grouped_screen();
        screen
            .core
            .tab_history
            .insert(CLIENT, if history { vec![TabId::new(0)] } else { vec![] });
        screen.core.tab_groups.get_mut(&0).unwrap().preferred = preferred.then_some(TabId::new(2));
        let pane = screen.get_active_pane_id(&CLIENT).unwrap();
        screen
            .tab_group_action(
                Action::MovePaneToNextTabGroup,
                CLIENT,
                None,
                &mut Default::default(),
            )
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(expected));
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        screen.settle_tabs().unwrap();
        assert!(
            !screen.core.tabs.contains_key(&TabId::new(3)),
            "empty source tab is cleaned up"
        );
        assert_eq!(screen.core.tabs.len(), 3, "no replacement tab");
    }
}

#[test]
fn move_pane_to_group_skips_pending_groups() {
    let mut screen = grouped_screen();
    screen.restore_tab_group(
        TabId::new(3),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 2,
                name: "Third".into(),
            }),
            ..Default::default()
        },
    );
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    screen
        .new_tab(TabId::new(4), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen.restore_tab_group(
        TabId::new(4),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 1,
                name: "Pending".into(),
            }),
            ..Default::default()
        },
    );
    screen
        .switch_active_tab(TabPosition::new(0), None, true, CLIENT)
        .unwrap();
    let pane = screen.get_active_pane_id(&CLIENT).unwrap();
    screen
        .tab_group_action(
            Action::MovePaneToNextTabGroup,
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
}

#[test]
fn move_pane_to_group_without_destination_or_room_preserves_pane_and_focus() {
    for no_other_group in [true, false] {
        let mut screen = grouped_screen();
        let source = TabId::new(3);
        if no_other_group {
            for group in screen.core.tab_group_ids.values_mut() {
                *group = 1;
            }
            screen.prune_tab_groups();
        } else {
            screen
                .core
                .tabs
                .get_mut(&TabId::new(2))
                .unwrap()
                .resize_whole_tab(Size { cols: 4, rows: 2 })
                .unwrap();
        }
        let pane = screen.get_active_pane_id(&CLIENT).unwrap();
        let (sender, errors) = channels::unbounded();
        screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(sender));
        screen
            .tab_group_action(
                Action::MovePaneToNextTabGroup,
                CLIENT,
                None,
                &mut Default::default(),
            )
            .unwrap();
        assert!(errors.try_iter().any(|(job, _)| matches!(job,
            BackgroundJob::DisplayPaneError(None, panes, message)
                if panes == vec![pane] && message == if no_other_group {
                    "No other tab groups to add pane to!"
                } else { "Could not move pane to tab group!" }
        )));
        assert_eq!(screen.core.active_tab_ids[&CLIENT], source);
        assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
        assert!(screen.core.tabs[&source].has_pane_with_pid(&pane));
        assert_eq!(screen.core.tabs.len(), 4);
    }
}

#[test]
fn moving_last_pane_out_of_group_removes_group_without_replacement() {
    let mut screen = grouped_screen();
    screen.close_tab_by_id(TabId::new(1)).unwrap();
    let pane = screen.get_active_pane_id(&CLIENT).unwrap();
    screen
        .tab_group_action(
            Action::MovePaneToPreviousTabGroup,
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    screen.settle_tabs().unwrap();
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(pane));
    assert_eq!(screen.core.tabs.len(), 2);
    assert_eq!(screen.core.tab_groups.len(), 1);
    assert!(screen.core.tab_groups.contains_key(&0));
}

#[test]
fn cli_group_lookup_uses_display_names_and_lowest_id() {
    let mut screen = grouped_screen();
    for id in [0, 1] {
        screen
            .tab_group_action(
                Action::RenameTabGroup {
                    id,
                    name: "duplicate".into(),
                },
                CLIENT,
                None,
                &mut Default::default(),
            )
            .unwrap();
    }
    screen
        .tab_group_action(
            Action::GoToTabGroupName {
                name: "duplicate".into(),
                create: true,
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.group_for_client(Some(CLIENT)), 0);
    assert_eq!(screen.core.tab_groups.len(), 2);
    screen
        .core
        .pane_projects
        .insert(PaneId::Terminal(TerminalId::new(2)), "project".into());
    screen
        .tab_group_action(
            Action::GoToTabGroupName {
                name: "project".into(),
                create: false,
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.group_for_client(Some(CLIENT)), 1);
    screen
        .tab_group_action(
            Action::RenameCurrentTabGroup {
                name: "clean\n\rname".into(),
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.tab_groups[&1].name, "cleanname");
    assert_eq!(screen.tab_group_name(1).as_deref(), Some("project"));
}

#[test]
fn cli_group_errors_reach_completion() {
    for action in [
        Action::SwitchTabGroup { id: 99 },
        Action::RenameTabGroup {
            id: 99,
            name: "missing".into(),
        },
        Action::CloseTabGroup { id: 99 },
        Action::GoToTabGroupName {
            name: "missing".into(),
            create: false,
        },
    ] {
        let mut screen = grouped_screen();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        assert!(screen
            .tab_group_action(
                action,
                CLIENT,
                Some(crate::NotificationEnd::new(tx)),
                &mut Default::default(),
            )
            .is_err());
        assert!(rx.try_recv().unwrap().error_message.is_some());
    }
}

#[test]
fn cli_group_creation_waits_for_layout_and_reports_group_id() {
    let mut screen = grouped_screen();
    let (tx, rx): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(tx));
    let (done, mut result) = tokio::sync::oneshot::channel();
    screen
        .tab_group_action(
            Action::NewNamedTabGroup {
                name: Some("named\n".into()),
            },
            CLIENT,
            Some(crate::NotificationEnd::new(done)),
            &mut Default::default(),
        )
        .unwrap();
    assert!(matches!(
        result.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    let (tab, completion) = rx
        .try_iter()
        .find_map(|(instruction, _)| {
            if let PluginInstruction::NewTab(_, _, _, _, tab, _, _, _, _, completion) = instruction
            {
                Some((tab, completion))
            } else {
                None
            }
        })
        .unwrap();
    let group = screen.core.tab_group_ids[&tab];
    assert_eq!(screen.core.tab_groups[&group].name, "named");
    screen
        .land_layout(
            TiledPaneLayout::default(),
            vec![],
            vec![(TerminalId::new(9), None)],
            vec![],
            vec![],
            HashMap::new(),
            tab,
            true,
            CLIENT,
            completion,
            None,
            &mut crate::screen::thread_main::PendingEvents::default(),
        )
        .unwrap();
    let result = result.try_recv().unwrap();
    assert_eq!(result.stdout_message, Some(group.to_string()));
    assert_eq!(result.error_message, None);
}

#[test]
fn disabled_groups_use_all_tabs_and_preserve_assignments() {
    let mut screen = grouped_screen();
    let original = screen.core.tab_group_ids.clone();
    let mut config = ScreenConfig::from_config(&Config::default());
    config.tab_groups = false;
    screen
        .reconfigure(config.clone(), Keybinds::default(), CLIENT)
        .unwrap();
    screen.switch_tab_next(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(0));
    screen.switch_tab_prev(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen
        .tab_group_action(
            Action::GoToTabInGroup {
                index: TabNumber::new(2),
            },
            CLIENT,
            None,
            &mut Default::default(),
        )
        .unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
    screen.toggle_tab(CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen.move_active_tab_to_left(CLIENT).unwrap();
    assert_eq!(
        screen.core.tabs[&TabId::new(3)].position(),
        TabPosition::new(2)
    );
    for action in [
        Action::NewTabGroup,
        Action::GoToNextTabGroup,
        Action::CloseCurrentTabGroup,
        Action::RenameCurrentTabGroup {
            name: "ignored".into(),
        },
        Action::MovePaneToNextTabGroup,
    ] {
        screen
            .tab_group_action(action, CLIENT, None, &mut Default::default())
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
        assert_eq!(screen.core.tab_group_ids, original);
        assert_eq!(screen.core.tabs.len(), 4);
    }
    assert_eq!(screen.core.tab_groups[&1].name, "Group 1");
    config.tab_groups = true;
    screen
        .reconfigure(config, Keybinds::default(), CLIENT)
        .unwrap();
    assert_eq!(screen.core.tab_group_ids, original);
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(3));
    screen.switch_tab_next(None, true, CLIENT).unwrap();
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(1));
}

#[test]
fn disabled_group_bar_serialization_retains_two_row_layout() {
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver) = yinz_runtime::channels::unbounded();
    screen
        .core
        .bus
        .senders
        .replace_to_plugin(SenderWithContext::new(sender));
    screen.core.default_mode_info.tab_groups = Some(false);
    let layout = yinz_config::kdl::layout::from_kdl(
        r#"layout { tab {
        pane size=2 borderless=true { plugin location="yinz:tab-bar"; }
        pane
    }; }"#,
        None,
        None,
        None,
    )
    .unwrap()
    .tabs
    .remove(0)
    .1;
    let plugin = match layout.children[0].run.as_ref().unwrap() {
        Run::Plugin(plugin) => plugin.clone(),
        _ => unreachable!(),
    };
    screen
        .new_tab(TabId::new(0), (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    screen
        .apply_layout(
            layout,
            vec![],
            vec![(TerminalId::new(1), None)],
            vec![],
            HashMap::from([(plugin, vec![PluginId::new(1)])]),
            TabId::new(0),
            true,
            CLIENT,
            None,
        )
        .unwrap();
    assert_eq!(screen.core.tabs[&TabId::new(0)].get_viewport().y, 1);
    let metadata = screen.get_layout_metadata(None, None);
    let (raw, _) =
        yinz_session::session_serialization::serialize_session_layout(metadata.into()).unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&raw, None, None, None).unwrap();
    assert_eq!(
        layout.tabs[0].1.children[0].split_size,
        Some(yinz_types::geometry::SplitSize::Fixed(2)),
        "{raw}"
    );
}

/// A tall bar without a notch has rows but no columns. The window adds the row for the groups, so it
/// has to hear of them whatever the bar's height is.
#[test]
fn tall_rows_without_a_notch_size_the_bar_and_groups_are_known_at_any_height() {
    use yinz_types::data::CutoutColumns;
    let mut screen = create_non_mirrored_screen(Size { cols: 80, rows: 24 });
    let (sender, _receiver): ChannelWithContext<PluginInstruction> = channels::unbounded();
    screen.core.bus.senders.to_plugin = Some(SenderWithContext::new(sender));
    let _server = screen_wired_to_server(&mut screen);
    tab_with_bar(&mut screen, 0, 1, false);
    tab_with_bar(&mut screen, 1, 1, false);
    let bar = PluginId::new(2);
    let show_every_height = |screen: &mut Screen, group_row: bool| {
        for rows in [0, 2, 3, 1, 0] {
            let cutout = (rows > 0).then(|| CutoutColumns::tall(rows));
            screen.update_top_row_cutout(CLIENT, cutout).unwrap();
            screen.render_to_clients().unwrap();
            assert_bar_height(screen, 1, rows.max(1));
            let tab = &screen.core.tabs[&TabId::new(1)];
            assert_eq!(tab.plugin_top_cutout(bar, CLIENT), cutout);
            assert_eq!(tab.shows_tab_groups(), group_row, "{rows}");
        }
    };
    show_every_height(&mut screen, false);
    screen.restore_tab_group(
        TabId::new(1),
        &TiledPaneLayout {
            tab_group: Some(TabGroupInfo {
                id: 1,
                name: "Other".into(),
            }),
            ..Default::default()
        },
    );
    screen.sync_tab_bar_rows().unwrap();
    show_every_height(&mut screen, true);
    let tab = screen.core.tabs.get_mut(&TabId::new(1)).unwrap();
    tab.update_tab_groups(false).unwrap();
    show_every_height(&mut screen, false);
}

#[test]
fn navigation_metadata_uses_group_order_across_equal_label_reorder() {
    use yinz_types::render_negotiation as caps;
    let mut screen = grouped_screen();
    let mut offer = caps::Offer::reader(None);
    offer.features |= caps::NAVIGATION | caps::PANE_GRIDS;
    let state = yinz_terminal::output::NativeRenderState::negotiated(
        offer.select(None).unwrap(),
        None,
        None,
    );
    let snapshot = |screen: &Screen| screen.navigation_frame(CLIENT, &state).unwrap().snapshot;
    for tab in screen.core.tabs.values_mut() {
        tab.set_name("same".into());
    }
    let before = snapshot(&screen);
    assert_eq!(before.order.len(), 2);
    assert_eq!(before.active, before.order[1]);
    let a = TabId::new(1);
    let b = TabId::new(3);
    let first = screen.core.tabs[&a].position();
    let last = screen.core.tabs[&b].position();
    screen.core.tabs.get_mut(&a).unwrap().set_position(last);
    screen.core.tabs.get_mut(&b).unwrap().set_position(first);
    let after = snapshot(&screen);
    assert_eq!(before.active, after.active);
    assert_eq!(
        after.order,
        before.order.into_iter().rev().collect::<Vec<_>>()
    );
}
