#[cfg(test)]
const CLIENT_1: yinz_types::internal_ids::ClientId = yinz_types::internal_ids::ClientId::new(1);
#[cfg(test)]
const PLUGIN_77: yinz_types::internal_ids::PluginId = yinz_types::internal_ids::PluginId::new(77);

use super::*;
use yinz_runtime::native_media::{
    PORTABLE_FRAME_MEDIA_MIN_BYTES, PORTABLE_FRAME_MEDIA_START_BYTES,
};
use yinz_types::internal_ids::TabId;

#[test]
fn kitty_probe_before_first_layout_reaches_plugins() {
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    // Startup records the client's size before spawning panes. It joins connected_clients
    // only when the first layout lands, which can take longer than the host's probe reply.
    assert!(!screen.connected_clients_contains(&CLIENT_1));
    screen.update_kitty_graphics_support(CLIENT_1, true);
    assert_eq!(
        screen.core.kitty_host_capabilities.borrow().get(&CLIENT_1),
        Some(&true)
    );

    new_tab(&mut screen, 1, TabId::new(0));
    add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(PLUGIN_77), false);
    capture.drain_plugin_updates();
    screen
        .get_active_tab_mut(CLIENT_1)
        .expect("TEST")
        .update_input_modes()
        .expect("TEST");

    assert!(capture
        .drain_plugin_updates()
        .into_iter()
        .any(|(plugin, client, event)| matches!(
            (plugin, client, event),
            (Some(PLUGIN_77), Some(CLIENT_1), Event::ModeUpdate(mode_info))
                if mode_info.capabilities.kitty_graphics
        )));
}

#[test]
fn kitty_query_replies_ok_when_capable_client_connected() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.update_kitty_graphics_support(crate::ClientId::new(1), true);
    assert_eq!(
        screen
            .core
            .kitty_host_capabilities
            .borrow()
            .get(&ClientId::new(1)),
        Some(&true)
    );
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\".to_vec());
    assert_eq!(
        active_pane.terminal_mut().unwrap().drain_messages_to_pty(),
        vec![b"\x1b_Gi=31;OK\x1b\\".to_vec()]
    );
}

#[test]
fn kitty_query_replies_enotsupported_when_no_capable_client() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.update_kitty_graphics_support(crate::ClientId::new(1), false);
    assert_eq!(
        screen
            .core
            .kitty_host_capabilities
            .borrow()
            .get(&ClientId::new(1)),
        Some(&false)
    );
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\".to_vec());
    let replies = active_pane.terminal_mut().unwrap().drain_messages_to_pty();
    assert_eq!(replies.len(), 1);
    let reply = String::from_utf8(replies[0].clone()).unwrap();
    assert!(reply.starts_with("\x1b_Gi=31;ENOTSUPPORTED"));
    assert!(reply.ends_with("\x1b\\"));
}

#[test]
fn kitty_query_is_ignored_when_the_protocol_is_disabled_in_the_config() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen_with_kitty_graphics(size, true, true, false);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.update_kitty_graphics_support(crate::ClientId::new(1), true);
    assert_eq!(
        screen
            .core
            .kitty_host_capabilities
            .borrow()
            .get(&ClientId::new(1)),
        Some(&false),
        "a capable host must still be recorded as incapable when the protocol is disabled"
    );
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\".to_vec());
    assert!(
        active_pane
            .terminal_mut()
            .unwrap()
            .drain_messages_to_pty()
            .is_empty(),
        "a disabled protocol must not reply to queries at all"
    );
}

#[test]
fn kitty_support_recomputed_on_client_detach() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(crate::ClientId::new(2)).expect("TEST");
    screen.update_kitty_graphics_support(crate::ClientId::new(1), false);
    screen.update_kitty_graphics_support(crate::ClientId::new(2), true);
    screen.remove_client(crate::ClientId::new(2)).expect("TEST");
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\".to_vec());
    let replies = active_pane.terminal_mut().unwrap().drain_messages_to_pty();
    assert_eq!(replies.len(), 1);
    let reply = String::from_utf8(replies[0].clone()).unwrap();
    assert!(reply.starts_with("\x1b_Gi=31;ENOTSUPPORTED"));
    assert!(reply.ends_with("\x1b\\"));
}

#[test]
fn plugins_receive_kitty_support_per_client() {
    let size = Size { cols: 80, rows: 20 };
    let (mut screen, capture) = create_new_screen_with_theme_capture(size);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(crate::ClientId::new(2)).expect("TEST");
    add_pane_to_tab(
        &mut screen,
        TabId::new(0),
        PaneId::Plugin(crate::PluginId::new(77)),
        false,
    );
    capture.drain_plugin_updates();

    screen.update_kitty_graphics_support(crate::ClientId::new(1), true);
    screen.update_kitty_graphics_support(crate::ClientId::new(2), false);

    let capabilities: BTreeMap<ClientId, bool> = capture
        .drain_plugin_updates()
        .into_iter()
        .filter_map(
            |(plugin_id, client_id, event)| match (plugin_id, client_id, event) {
                (Some(PLUGIN_77), Some(client_id), Event::ModeUpdate(mode_info)) => {
                    Some((client_id, mode_info.capabilities.kitty_graphics))
                },
                _ => None,
            },
        )
        .collect();
    assert_eq!(
        capabilities,
        BTreeMap::from([(ClientId::new(1), true), (ClientId::new(2), false)])
    );
}

#[test]
fn plugins_receive_kitty_support_after_a_client_id_is_reused() {
    let size = Size { cols: 80, rows: 20 };
    let (mut screen, capture) = create_new_screen_with_theme_capture(size);
    new_tab(&mut screen, 1, TabId::new(0));
    add_pane_to_tab(
        &mut screen,
        TabId::new(0),
        PaneId::Plugin(crate::PluginId::new(77)),
        false,
    );

    screen.update_kitty_graphics_support(crate::ClientId::new(1), true);
    screen.remove_client(crate::ClientId::new(1)).expect("TEST");
    screen.add_client(crate::ClientId::new(1)).expect("TEST");
    capture.drain_plugin_updates();

    screen.update_kitty_graphics_support(crate::ClientId::new(1), true);

    assert!(capture.drain_plugin_updates().into_iter().any(
        |(plugin_id, client_id, event)| matches!(
            (plugin_id, client_id, event),
            (Some(PLUGIN_77), Some(CLIENT_1), Event::ModeUpdate(mode_info))
                if mode_info.capabilities.kitty_graphics
        )
    ));
}

/// The probe reply can outlive its client: the deadline that resolves it fires on the client's
/// own thread, so a `KittyGraphicsSupport` can reach Screen after `RemoveClient`. Recording it
/// would resurrect exactly the per-client entries `remove_client` deletes.
#[test]
fn a_capability_reply_for_a_departed_client_is_ignored() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(crate::ClientId::new(2)).expect("TEST");
    screen.update_kitty_graphics_support(crate::ClientId::new(1), false);
    screen.remove_client(crate::ClientId::new(2)).expect("TEST");

    screen.update_kitty_graphics_support(crate::ClientId::new(2), true);

    assert_eq!(
        screen
            .core
            .kitty_host_capabilities
            .borrow()
            .get(&ClientId::new(2)),
        None,
        "a departed client must not be recorded"
    );
    assert!(
        !screen.core.mode_info.contains_key(&ClientId::new(2)),
        "a departed client must not come back as a phantom in the mode_info map"
    );
    // ...and the aggregate still reflects only the client that is actually here.
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b_Ga=q,i=31,s=1,v=1,t=d,f=24;AAAA\x1b\\".to_vec());
    let replies = active_pane.terminal_mut().unwrap().drain_messages_to_pty();
    assert_eq!(replies.len(), 1);
    let reply = String::from_utf8(replies[0].clone()).unwrap();
    assert!(reply.starts_with("\x1b_Gi=31;ENOTSUPPORTED"), "{reply:?}");
}

/// Client ids are recycled. The kitty capability describes the terminal on the other end, not the
/// id, so a client attaching over a transport that cannot show images must not be told it can by
/// the kitty terminal that held the id before it - which is what put the hall-of-mirrors wand on
/// a mosh client's screen.
#[test]
fn a_reused_client_id_does_not_inherit_the_previous_clients_kitty_capability() {
    let size = Size { cols: 80, rows: 20 };
    let (mut screen, capture) = create_new_screen_with_theme_capture(size);
    new_tab(&mut screen, 1, TabId::new(0));
    add_pane_to_tab(
        &mut screen,
        TabId::new(0),
        PaneId::Plugin(crate::PluginId::new(77)),
        false,
    );

    screen.update_kitty_graphics_support(crate::ClientId::new(1), true);
    screen.remove_client(crate::ClientId::new(1)).expect("TEST");
    screen.add_client(crate::ClientId::new(1)).expect("TEST");
    capture.drain_plugin_updates();

    // What the server enqueues right after `AddClient`, and the point at which a stale entry
    // would be cloned and fanned out to every plugin.
    screen
        .change_mode(InputMode::Normal, None, crate::ClientId::new(1))
        .expect("TEST");

    let reported: Vec<bool> = capture
        .drain_plugin_updates()
        .into_iter()
        .filter_map(
            |(plugin_id, client_id, event)| match (plugin_id, client_id, event) {
                (Some(PLUGIN_77), Some(CLIENT_1), Event::ModeUpdate(mode_info)) => {
                    Some(mode_info.capabilities.kitty_graphics)
                },
                _ => None,
            },
        )
        .collect();
    assert!(!reported.is_empty(), "the new client was told nothing");
    assert!(
        reported.iter().all(|supported| !supported),
        "a recycled id inherited the last holder's capability: {reported:?}"
    );
}

#[test]
fn primary_da_advertises_sixel_when_capable_client_connected() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen
        .update_sixel_support(crate::ClientId::new(1), true)
        .unwrap();
    assert_eq!(
        screen
            .core
            .sixel_host_capabilities
            .borrow()
            .get(&ClientId::new(1)),
        Some(&true)
    );
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[c".to_vec());
    assert_eq!(
        active_pane.terminal_mut().unwrap().drain_messages_to_pty(),
        vec![b"\x1b[?62;4;52c".to_vec()]
    );
}

#[test]
fn primary_da_omits_sixel_when_no_capable_client() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen
        .update_sixel_support(crate::ClientId::new(1), false)
        .unwrap();
    assert_eq!(
        screen
            .core
            .sixel_host_capabilities
            .borrow()
            .get(&ClientId::new(1)),
        Some(&false)
    );
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[c".to_vec());
    assert_eq!(
        active_pane.terminal_mut().unwrap().drain_messages_to_pty(),
        vec![b"\x1b[?62;52c".to_vec()]
    );
}

#[test]
fn sixel_support_recomputed_on_client_detach() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(crate::ClientId::new(2)).expect("TEST");
    screen
        .update_sixel_support(crate::ClientId::new(1), false)
        .unwrap();
    screen
        .update_sixel_support(crate::ClientId::new(2), true)
        .unwrap();
    screen.remove_client(crate::ClientId::new(2)).expect("TEST");
    let active_tab = screen.get_active_tab_mut(crate::ClientId::new(1)).unwrap();
    let active_pane = active_tab
        .get_active_pane_mut(crate::ClientId::new(1))
        .unwrap();
    active_pane
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b[c".to_vec());
    assert_eq!(
        active_pane.terminal_mut().unwrap().drain_messages_to_pty(),
        vec![b"\x1b[?62;52c".to_vec()]
    );
}

fn resize_pty_pixel_dimensions(
    instruction: &PtyWriteInstruction,
) -> Option<(u32, Option<u16>, Option<u16>)> {
    match instruction {
        PtyWriteInstruction::ResizePty(terminal_id, _cols, _rows, width, height) => {
            Some((terminal_id.get(), *width, *height))
        },
        _ => None,
    }
}

/// The terminal ids whose latest `ResizePty` carried pixel dimensions, and those whose latest
/// one did not.
fn terminal_ids_by_pixel_dimensions(
    instructions: &[PtyWriteInstruction],
) -> (HashSet<u32>, HashSet<u32>) {
    let mut latest: HashMap<u32, bool> = HashMap::new();
    for (terminal_id, width, height) in instructions.iter().filter_map(resize_pty_pixel_dimensions)
    {
        latest.insert(terminal_id, width.is_some() && height.is_some());
    }
    let with_pixels = latest
        .iter()
        .filter(|(_, has_pixels)| **has_pixels)
        .map(|(terminal_id, _)| *terminal_id)
        .collect();
    let without_pixels = latest
        .iter()
        .filter(|(_, has_pixels)| !**has_pixels)
        .map(|(terminal_id, _)| *terminal_id)
        .collect();
    (with_pixels, without_pixels)
}

#[test]
fn resizing_a_larger_client_updates_pty_pixels_on_an_unchanged_surface() {
    let size = Size { cols: 80, rows: 20 };
    let (mut screen, capture) = create_new_screen_with_theme_capture(size);
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    let larger_client = ClientId::new(2);
    screen.add_client(larger_client).unwrap();
    screen
        .set_client_size(
            larger_client,
            Size {
                cols: 100,
                rows: 30,
            },
        )
        .unwrap();
    let larger_report = PixelDimensions {
        character_cell_size: Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
        ..Default::default()
    };
    for (client, report) in [
        (larger_client, larger_report),
        (
            CLIENT_1,
            PixelDimensions {
                character_cell_size: Some(SizeInPixels {
                    width: 8,
                    height: 16,
                }),
                ..Default::default()
            },
        ),
    ] {
        assert!(screen.update_pixel_dimensions(client, report));
        screen.resize_pty_all_panes().unwrap();
    }
    let mut sizes = HashMap::new();
    let mut latest_sizes = || {
        while let Ok((instruction, _)) = capture.pty_writer_rx.try_recv() {
            if let PtyWriteInstruction::ResizePty(id, cols, rows, width, height) = instruction {
                sizes.insert(id.get(), (cols, rows, width, height));
            }
        }
        sizes.clone()
    };
    assert_eq!(
        latest_sizes(),
        HashMap::from([
            (1, (80, 20, Some(640), Some(320))),
            (2, (80, 20, Some(640), Some(320))),
        ])
    );

    screen
        .set_client_size(
            larger_client,
            Size {
                cols: 120,
                rows: 40,
            },
        )
        .unwrap();
    screen.resize_to_clients().unwrap();
    assert_eq!(screen.surface_size(), size);
    let expected = HashMap::from([
        (1, (80, 20, Some(800), Some(400))),
        (2, (80, 20, Some(800), Some(400))),
    ]);
    assert_eq!(latest_sizes(), expected);

    assert!(!screen.update_pixel_dimensions(larger_client, larger_report));
    assert_eq!(latest_sizes(), expected);
}

#[test]
pub fn reported_pixel_dimensions_are_applied_to_existing_ptys() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut mock_screen = MockScreen::new(size);
    let pty_writer_receiver = mock_screen.pty_writer_receiver.take().unwrap();
    let screen_thread = mock_screen.run(None, vec![]);
    let received_pty_instructions = Watched::new(vec![]);
    let pty_writer_thread = log_actions_in_thread!(
        received_pty_instructions,
        PtyWriteInstruction::Exit,
        pty_writer_receiver
    );

    // The layout's panes are created - and their ptys sized - before the host has reported
    // its pixel dimensions, so those first resizes carry none.
    let ptys_sized_without_pixels: HashSet<u32> = received_pty_instructions.wait_until(
        "the layout's ptys to be sized without pixel dimensions",
        yinz_test_support::default_timeout(),
        |instructions| {
            let (with_pixels, without_pixels) = terminal_ids_by_pixel_dimensions(instructions);
            assert!(
                with_pixels.is_empty(),
                "no pty can have pixel dimensions before the host reports any: {with_pixels:?}"
            );
            (!without_pixels.is_empty()).then_some(without_pixels)
        },
    );

    let _ = mock_screen
        .to_screen
        .send(ScreenInstruction::TerminalPixelDimensions(
            mock_screen.main_client_id,
            PixelDimensions {
                text_area_grid_size: None,
                character_cell_size: Some(SizeInPixels {
                    height: 21,
                    width: 8,
                }),
                text_area_size: None,
            },
        ));

    received_pty_instructions.wait_until_described(
        "every existing pty to be resized again with the reported pixel dimensions",
        yinz_test_support::default_timeout(),
        |instructions| {
            let (with_pixels, _) = terminal_ids_by_pixel_dimensions(instructions);
            ptys_sized_without_pixels
                .is_subset(&with_pixels)
                .then_some(())
        },
        |instructions| {
            format!(
                "{} pty instruction(s); resizes: {:?}",
                instructions.len(),
                instructions
                    .iter()
                    .filter_map(resize_pty_pixel_dimensions)
                    .collect::<Vec<_>>()
            )
        },
    );
    mock_screen.teardown(vec![pty_writer_thread, screen_thread]);
}

/// The synchronised-output capability is sent as the client attaches, and takes the same route
/// through the server's main loop as `AddClient` does - so it can still be recorded for a client
/// Screen has not caught up with, and must survive the wait rather than be discarded.
#[test]
fn synchronized_output_support_reported_before_the_client_is_added_still_takes_effect() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));

    screen
        .update_synchronized_output_support(ClientId::new(2), true)
        .expect("TEST");
    screen.add_client(ClientId::new(2)).expect("TEST");
    assert_eq!(
        screen
            .core
            .synchronized_output_capabilities
            .borrow()
            .get(&ClientId::new(2)),
        Some(&true),
        "the capability the client sent on its way in has to survive the wait"
    );
}

/// The other half: client ids are recycled, so a departed terminal's answer must not be left for
/// whoever inherits its id.
#[test]
fn synchronized_output_support_does_not_outlive_the_client_that_reported_it() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(ClientId::new(2)).expect("TEST");
    screen
        .update_synchronized_output_support(ClientId::new(2), true)
        .expect("TEST");
    screen.remove_client(ClientId::new(2)).expect("TEST");
    assert_eq!(
        screen
            .core
            .synchronized_output_capabilities
            .borrow()
            .get(&ClientId::new(2)),
        None,
        "the departed terminal's answer must not be left for the next one"
    );
}

/// A watcher reports its own synchronised-output support like any other client, but is never in
/// `connected_clients` - so it is only recorded at all because the write is unguarded, and only
/// dropped because `remove_watcher_client` says so.
#[test]
fn a_watchers_synchronized_output_support_is_recorded_and_dropped_with_the_watcher() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(ClientId::new(1)).expect("TEST");
    screen.add_watcher_client(ClientId::new(2)).expect("TEST");

    screen
        .update_synchronized_output_support(ClientId::new(2), true)
        .expect("TEST");
    assert_eq!(
        screen
            .core
            .synchronized_output_capabilities
            .borrow()
            .get(&ClientId::new(2)),
        Some(&true),
        "a watcher is not in `connected_clients`, and its answer must be kept all the same"
    );

    screen.remove_watcher_client(ClientId::new(2));
    assert_eq!(
        screen
            .core
            .synchronized_output_capabilities
            .borrow()
            .get(&ClientId::new(2)),
        None,
        "and it goes when the watcher does, because ids are recycled"
    );
}

/// The watchers share one byte stream, hidden according to what every one of their hosts can do -
/// so one watcher's late answer changes the frame all of them get.
#[test]
fn a_watcher_reporting_synchronized_output_support_asks_for_a_full_frame() {
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(ClientId::new(1)).expect("TEST");
    screen.add_watcher_client(ClientId::new(2)).expect("TEST");
    screen.add_watcher_client(ClientId::new(3)).expect("TEST");
    for watcher_state in screen.core.watcher_clients.values_mut() {
        watcher_state.clear_force_render();
    }

    screen
        .update_synchronized_output_support(ClientId::new(2), true)
        .expect("TEST");
    assert!(
        screen
            .core
            .watcher_clients
            .values()
            .all(|watcher_state| watcher_state.should_force_render()),
        "every watcher's next frame is decided by this answer, so every watcher is repainted"
    );
}

#[test]
fn late_kitty_capability_repaints_retained_images_for_each_client() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 20 }, true, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(ClientId::new(2)).unwrap();
    *screen.core.character_cell_size.borrow_mut() = Some(SizeInPixels {
        width: 23,
        height: 43,
    });
    let receiver = screen_wired_to_server(&mut screen);
    screen
        .get_active_tab_mut(CLIENT_1)
        .unwrap()
        .get_active_pane_mut(CLIENT_1)
        .unwrap()
        .terminal_mut()
        .unwrap()
        .handle_pty_bytes(b"\x1b_Ga=T,q=2,f=24,s=2,v=2,m=0;////////////////\x1b\\".to_vec());
    screen.render_to_clients().unwrap();
    while receiver.try_recv().is_ok() {}
    for client in [CLIENT_1, ClientId::new(2)] {
        screen.update_kitty_graphics_support(client, true);
        screen.render_to_clients().unwrap();
        let mut output = String::new();
        while let Ok((instruction, _)) = receiver.try_recv() {
            if let ServerInstruction::Render(Some(mut clients)) = instruction {
                output.push_str(&clients.remove(&client).unwrap_or_default());
            }
        }
        assert!(
            output.contains("\x1b_Ga=t,"),
            "no transmission for {client}"
        );
        assert!(output.contains("\x1b_Ga=p,"), "no placement for {client}");
    }
}

#[test]
fn cell_pixel_geometry_is_per_client_and_updates_after_reports_resizes_and_reconnects() {
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    new_tab(&mut screen, 1, TabId::new(0));
    let second = ClientId::new(2);
    screen.add_client(second).unwrap();
    screen
        .set_client_size(
            second,
            Size {
                cols: 100,
                rows: 30,
            },
        )
        .unwrap();
    assert_eq!(screen.cell_pixel_size(CLIENT_1), None);
    assert_eq!(screen.cell_pixel_size(second), None);
    capture.drain_plugin_updates();
    let direct = SizeInPixels {
        width: 9,
        height: 18,
    };
    screen.update_pixel_dimensions(
        CLIENT_1,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(direct),
            text_area_size: None,
        },
    );
    screen.update_pixel_dimensions(
        second,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: Some(SizeInPixels {
                width: 1000,
                height: 600,
            }),
        },
    );
    assert_eq!(screen.cell_pixel_size(CLIENT_1), Some(direct));
    assert_eq!(
        screen.cell_pixel_size(second),
        Some(SizeInPixels {
            width: 10,
            height: 20
        })
    );
    screen
        .set_client_size(second, Size { cols: 50, rows: 20 })
        .unwrap();
    assert_eq!(
        screen.cell_pixel_size(second),
        Some(SizeInPixels {
            width: 10,
            height: 20
        }),
        "a resize cannot pair the new grid with a stale area report"
    );
    screen.update_pixel_dimensions(
        second,
        PixelDimensions {
            text_area_size: Some(SizeInPixels {
                width: 1000,
                height: 600,
            }),
            text_area_grid_size: Some(Size { cols: 50, rows: 20 }),
            character_cell_size: None,
        },
    );
    assert_eq!(
        screen.cell_pixel_size(second),
        Some(SizeInPixels {
            width: 20,
            height: 30
        })
    );
    let events: Vec<_> = capture
        .drain_plugin_updates()
        .into_iter()
        .filter(|(_, _, event)| matches!(event, Event::CellPixelSizeChanged(_)))
        .collect();
    assert_eq!(
        events,
        vec![
            (
                None,
                Some(CLIENT_1),
                Event::CellPixelSizeChanged(Some(direct))
            ),
            (
                None,
                Some(second),
                Event::CellPixelSizeChanged(Some(SizeInPixels {
                    width: 10,
                    height: 20
                }))
            ),
            (
                None,
                Some(second),
                Event::CellPixelSizeChanged(Some(SizeInPixels {
                    width: 20,
                    height: 30
                }))
            ),
        ]
    );
    screen.report_cell_pixel_size(Some(PLUGIN_77), second);
    assert!(capture.drain_plugin_updates().contains(&(
        Some(PLUGIN_77),
        Some(second),
        Event::CellPixelSizeChanged(screen.cell_pixel_size(second))
    )));
    screen.update_pixel_dimensions(
        CLIENT_1,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(SizeInPixels {
                width: 0,
                height: 18,
            }),
            text_area_size: None,
        },
    );
    assert_eq!(screen.cell_pixel_size(CLIENT_1), Some(direct));
    assert!(capture.drain_plugin_updates().is_empty());
    screen.remove_client(second).unwrap();
    screen.add_client(second).unwrap();
    screen
        .set_client_size(
            second,
            Size {
                cols: 100,
                rows: 30,
            },
        )
        .unwrap();
    assert_eq!(screen.cell_pixel_size(second), None);
    assert!(capture.drain_plugin_updates().contains(&(
        None,
        Some(second),
        Event::CellPixelSizeChanged(None)
    )));
}

#[test]
fn cell_pixel_geometry_waits_for_client_size_and_never_invents_dimensions() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 20 }, true, true);
    let client = ClientId::new(9);
    screen.update_pixel_dimensions(
        client,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: None,
            text_area_size: Some(SizeInPixels {
                width: 800,
                height: 400,
            }),
        },
    );
    assert_eq!(screen.cell_pixel_size(client), None);
    screen
        .set_client_size(client, Size { cols: 0, rows: 20 })
        .unwrap();
    assert_eq!(screen.cell_pixel_size(client), None);
    screen
        .set_client_size(client, Size { cols: 80, rows: 20 })
        .unwrap();
    assert_eq!(
        screen.cell_pixel_size(client),
        Some(SizeInPixels {
            width: 10,
            height: 20
        })
    );
    screen
        .set_client_size(
            client,
            Size {
                cols: 801,
                rows: 20,
            },
        )
        .unwrap();
    assert_eq!(
        screen.cell_pixel_size(client),
        Some(SizeInPixels {
            width: 10,
            height: 20
        }),
        "a later grid cannot reinterpret an old report"
    );
    let direct = SizeInPixels {
        width: 12,
        height: 24,
    };
    screen.update_pixel_dimensions(
        client,
        PixelDimensions {
            text_area_grid_size: None,
            character_cell_size: Some(direct),
            text_area_size: None,
        },
    );
    screen
        .set_client_size(
            client,
            Size {
                cols: 100,
                rows: 50,
            },
        )
        .unwrap();
    assert_eq!(screen.cell_pixel_size(client), Some(direct));
}

#[test]
fn paired_pixel_reports_are_independent_of_resize_message_order() {
    for report_first in [true, false] {
        let (mut screen, capture) =
            create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
        new_tab(&mut screen, 1, TabId::new(0));
        screen.update_pixel_dimensions(
            CLIENT_1,
            PixelDimensions {
                text_area_size: Some(SizeInPixels {
                    width: 800,
                    height: 400,
                }),
                text_area_grid_size: Some(Size { cols: 80, rows: 20 }),
                character_cell_size: None,
            },
        );
        capture.drain_plugin_updates();
        let resized = Size {
            cols: 100,
            rows: 30,
        };
        let report = PixelDimensions {
            text_area_size: Some(SizeInPixels {
                width: 1200,
                height: 720,
            }),
            text_area_grid_size: Some(resized),
            character_cell_size: None,
        };
        let cell = SizeInPixels {
            width: 12,
            height: 24,
        };
        if report_first {
            screen.update_pixel_dimensions(CLIENT_1, report);
            assert_eq!(screen.cell_pixel_size(CLIENT_1), Some(cell));
            screen.set_client_size(CLIENT_1, resized).unwrap();
        } else {
            screen.set_client_size(CLIENT_1, resized).unwrap();
            assert_eq!(
                screen.cell_pixel_size(CLIENT_1),
                Some(SizeInPixels {
                    width: 10,
                    height: 20
                })
            );
            assert!(capture.drain_plugin_updates().is_empty());
            screen.update_pixel_dimensions(CLIENT_1, report);
        }
        assert_eq!(screen.cell_pixel_size(CLIENT_1), Some(cell));
        assert_eq!(
            capture.drain_plugin_updates(),
            vec![(
                None,
                Some(CLIENT_1),
                Event::CellPixelSizeChanged(Some(cell))
            )]
        );
        let direct = SizeInPixels {
            width: 11,
            height: 23,
        };
        screen.update_pixel_dimensions(
            CLIENT_1,
            PixelDimensions {
                character_cell_size: Some(direct),
                ..Default::default()
            },
        );
        capture.drain_plugin_updates();
        screen.update_pixel_dimensions(CLIENT_1, report);
        assert_eq!(
            screen.cell_pixel_size(CLIENT_1),
            Some(direct),
            "a direct cell report takes precedence over area division"
        );
        assert!(capture.drain_plugin_updates().is_empty());
    }
}

#[test]
fn geometry_learned_before_registration_is_reported_after_add_client() {
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    new_tab(&mut screen, 1, TabId::new(0));
    capture.drain_plugin_events();
    let arriving = ClientId::new(2);
    let cell = SizeInPixels {
        width: 12,
        height: 24,
    };
    screen.update_pixel_dimensions(
        arriving,
        PixelDimensions {
            character_cell_size: Some(cell),
            ..Default::default()
        },
    );
    assert!(
        capture.drain_plugin_events().is_empty(),
        "pixel reports cannot reach plugins before client registration"
    );
    screen.add_client(arriving).unwrap();
    let events: Vec<_> = capture
        .plugin_rx
        .try_iter()
        .map(|(event, _)| event)
        .collect();
    assert!(matches!(events.first(), Some(PluginInstruction::AddClient(id)) if *id == arriving));
    assert!(events
        .iter()
        .any(|event| matches!(event, PluginInstruction::Update(updates)
        if updates.contains(&(None, Some(arriving), Event::CellPixelSizeChanged(Some(cell)))))));
}

#[test]
fn watcher_geometry_is_cleared_before_its_id_is_reused_by_an_interactive_client() {
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    new_tab(&mut screen, 1, TabId::new(0));
    let reused = ClientId::new(2);
    screen.add_watcher_client(reused).unwrap();
    screen.update_pixel_dimensions(
        reused,
        PixelDimensions {
            character_cell_size: Some(SizeInPixels {
                width: 12,
                height: 24,
            }),
            ..Default::default()
        },
    );
    assert!(screen.cell_pixel_size(reused).is_some());
    screen.remove_watcher_client(reused);
    assert_eq!(screen.cell_pixel_size(reused), None);
    assert!(!screen.core.client_pixel_dimensions.contains_key(&reused));
    capture.drain_plugin_updates();
    screen.add_client(reused).unwrap();
    screen
        .set_client_size(reused, Size { cols: 80, rows: 20 })
        .unwrap();
    assert_eq!(screen.cell_pixel_size(reused), None);
    assert!(capture.drain_plugin_updates().contains(&(
        None,
        Some(reused),
        Event::CellPixelSizeChanged(None)
    )));
}

#[test]
fn terminal_placement_reports_content_geometry_with_known_or_unknown_pixels() {
    use yinz_bus::pty_writer::PtyWriteInstruction;
    let mut screen = create_new_screen(
        Size {
            cols: 121,
            rows: 40,
        },
        true,
        true,
    );
    new_tab(&mut screen, 1, TabId::new(0));
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    let pane = screen.core.tabs[&TabId::new(0)]
        .get_active_pane(CLIENT_1)
        .unwrap();
    let PaneId::Terminal(id) = pane.pid() else {
        panic!("terminal");
    };
    let cols = pane.get_content_columns() as u16;
    let rows = pane.get_content_rows() as u16;
    for cell in [
        None,
        Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
    ] {
        *screen.core.character_cell_size.borrow_mut() = cell;
        let mut pending = HashMap::from([(id, 42)]);
        screen
            .confirm_terminal_placements(&mut pending, &Default::default())
            .unwrap();
        assert!(pending.is_empty());
        let (ack, _) = rx.recv().unwrap();
        let PtyWriteInstruction::TerminalPlaced {
            terminal_id,
            generation,
            placement: Some((size, tab_id)),
        } = ack
        else {
            panic!("expected dimensions");
        };
        assert_eq!((terminal_id, generation, tab_id), (id, 42, TabId::new(0)));
        assert_eq!((size.cols, size.rows), (cols, rows));
        assert_eq!(size.width_in_pixels, cell.map(|_| cols * 10));
        assert_eq!(size.height_in_pixels, cell.map(|_| rows * 20));
    }
}

#[test]
fn collapsed_stack_placement_has_usable_startup_geometry_without_changing_content() {
    use yinz_bus::pty_writer::PtyWriteInstruction;
    let mut screen = create_new_screen(
        Size {
            cols: 121,
            rows: 40,
        },
        true,
        true,
    );
    screen.core.stacked_pane_list.set(false);
    screen.core.pane_frame_style = PaneFrameStyle::Full;
    let tab_id = TabId::new(0);
    screen
        .new_tab(tab_id, (vec![], vec![]), None, Some(CLIENT_1))
        .unwrap();
    screen
        .apply_layout(
            yinz_config::kdl::layout::from_kdl(
                "layout { pane stacked=true { pane; pane; }; }",
                None,
                None,
                None,
            )
            .unwrap()
            .new_tab()
            .0,
            vec![],
            vec![(TerminalId::new(1), None), (TerminalId::new(2), None)],
            vec![],
            HashMap::new(),
            tab_id,
            true,
            CLIENT_1,
            None,
        )
        .unwrap();
    let pane_id = [TerminalId::new(1), TerminalId::new(2)]
        .into_iter()
        .find(|id| {
            screen.core.tabs[&tab_id]
                .get_pane_with_id(PaneId::Terminal(*id))
                .unwrap()
                .get_content_rows()
                == 0
        })
        .expect("a collapsed member with no content rows");
    let cols = screen.core.tabs[&tab_id]
        .get_pane_with_id(PaneId::Terminal(pane_id))
        .unwrap()
        .get_content_columns() as u16;
    let (tx, rx) = channels::unbounded();
    screen.core.bus.senders.to_pty_writer = Some(SenderWithContext::new(tx));
    for cell in [
        None,
        Some(SizeInPixels {
            width: 10,
            height: 20,
        }),
    ] {
        *screen.core.character_cell_size.borrow_mut() = cell;
        let mut pending = HashMap::from([(pane_id, 42)]);
        screen
            .confirm_terminal_placements(&mut pending, &Default::default())
            .unwrap();
        assert!(pending.is_empty());
        let (ack, _) = rx.try_recv().unwrap();
        let PtyWriteInstruction::TerminalPlaced {
            terminal_id,
            generation: 42,
            placement: Some((size, placed_tab)),
        } = ack
        else {
            panic!("expected startup dimensions");
        };
        assert_eq!((terminal_id, placed_tab), (pane_id, tab_id));
        assert_eq!((size.cols, size.rows), (cols, 1));
        assert_eq!(size.width_in_pixels, cell.map(|_| cols * 10));
        assert_eq!(size.height_in_pixels, cell.map(|_| 20));
        assert_eq!(
            screen.core.tabs[&tab_id]
                .get_pane_with_id(PaneId::Terminal(pane_id))
                .unwrap()
                .get_content_rows(),
            0
        );
    }
    screen
        .core
        .tabs
        .get_mut(&tab_id)
        .unwrap()
        .focus_pane_with_id(PaneId::Terminal(pane_id), false, false, CLIENT_1)
        .unwrap();
    assert!(
        screen.core.tabs[&tab_id]
            .get_pane_with_id(PaneId::Terminal(pane_id))
            .unwrap()
            .get_content_rows()
            > 0
    );
}

#[test]
fn cell_pixel_geometry_adjusted_metrics_update_without_grid_changes_for_each_client() {
    for report_first in [true, false] {
        let (mut screen, capture) =
            create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
        new_tab(&mut screen, 1, TabId::new(0));
        let second = ClientId::new(2);
        screen.add_client(second).unwrap();
        screen
            .set_client_size(second, Size { cols: 80, rows: 20 })
            .unwrap();
        for (client, cell) in [
            (
                CLIENT_1,
                SizeInPixels {
                    width: 12,
                    height: 25,
                },
            ),
            (
                second,
                SizeInPixels {
                    width: 16,
                    height: 30,
                },
            ),
        ] {
            for cell in [
                SizeInPixels {
                    width: 8,
                    height: 20,
                },
                cell,
            ] {
                let size = Size { cols: 80, rows: 20 };
                let report = PixelDimensions {
                    character_cell_size: Some(cell),
                    text_area_size: Some(SizeInPixels {
                        width: 80 * cell.width,
                        height: 20 * cell.height,
                    }),
                    text_area_grid_size: Some(size),
                };
                if report_first {
                    screen.update_pixel_dimensions(client, report);
                    screen.set_client_size(client, size).unwrap();
                } else {
                    screen.set_client_size(client, size).unwrap();
                    screen.update_pixel_dimensions(client, report);
                }
                assert_eq!(screen.cell_pixel_size(client), Some(cell));
                assert!(capture.drain_plugin_updates().contains(&(
                    None,
                    Some(client),
                    Event::CellPixelSizeChanged(Some(cell))
                )));
            }
        }
        assert_eq!(
            screen.cell_pixel_size(CLIENT_1),
            Some(SizeInPixels {
                width: 12,
                height: 25
            })
        );
        assert_eq!(
            screen.cell_pixel_size(second),
            Some(SizeInPixels {
                width: 16,
                height: 30
            })
        );
    }
}

#[test]
fn render_negotiation_legacy_toggle_preserves_sequence_until_detach() {
    use yinz_types::render_negotiation::{Decision, Offer, Request};
    let size = Size { cols: 80, rows: 24 };
    let (mut screen, _held, receiver) =
        create_new_screen_with_capture(size, true, true, true, false);
    new_tab(&mut screen, 1, TabId::new(0));
    let client = CLIENT_1;
    screen.legacy_render_support(client, true);
    screen.render_to_clients().unwrap();
    let high = screen.core.native_render_clients[&client].seq;
    assert!(high > 0);
    screen.legacy_render_support(client, false);
    screen.legacy_render_support(client, true);
    screen.render_to_clients().unwrap();
    assert!(receiver.try_iter().any(|(event, _)| {
        matches!(event, ServerInstruction::RenderFrames(frames) if frames.get(&client).is_some_and(|bytes| {
            let view = yinz_types::structured_render::decode(bytes).unwrap();
            view.header().seq == high + 1 && view.header().full_repaint()
        }))
    }));
    screen.legacy_render_support(client, false);
    screen.remove_client(client).unwrap();
    screen.add_client(client).unwrap();
    screen.set_client_size(client, size).unwrap();
    screen.legacy_render_support(client, false);
    screen
        .negotiate_render(client, Request::Offer(Offer::reader(None)))
        .unwrap();
    assert!(receiver.try_iter().any(|(event, _)| matches!(event, ServerInstruction::NativeRenderResult(id, Decision::Selected(_)) if id == client)));
}

#[test]
fn render_negotiation_updates_a_visible_ctrl_wheel_hint_without_pane_grids() {
    use yinz_types::mouse::MouseEvent;
    use yinz_types::render_negotiation::{Offer, Request, CTRL_WHEEL_TEXT_SIZE};

    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 24 });
    let _server = screen_wired_to_server(&mut screen);
    let tab = TabId::new(0);
    new_tab(&mut screen, 1, tab);
    add_pane_to_tab(
        &mut screen,
        tab,
        PaneId::Terminal(TerminalId::new(2)),
        false,
    );
    let focused = screen.core.tabs[&tab].get_active_pane(CLIENT_1).unwrap();
    let inside = Position::new(focused.y() as i32 + 2, focused.x() as u16 + 2);
    screen.handle_mouse_event(MouseEvent::new_buttonless_motion(inside), CLIENT_1);

    let offers_scroll = |screen: &mut Screen| {
        screen.render_to_clients().unwrap();
        let hint = capture
            .drain_plugin_updates()
            .into_iter()
            .find_map(|(_, client, event)| match event {
                Event::HintText(hints) if client == Some(CLIENT_1) => hints.into_values().next(),
                _ => None,
            })
            .expect("the tab bar received a new hint");
        assert!(hint.text.contains("drag borders"), "{}", hint.text);
        hint.text.contains("MouseScroll")
    };
    assert!(offers_scroll(&mut screen));
    let mut offer = Offer::reader(None);
    offer.features |= CTRL_WHEEL_TEXT_SIZE;
    screen
        .negotiate_render(CLIENT_1, Request::Offer(offer))
        .unwrap();
    assert!(!offers_scroll(&mut screen));
    screen
        .negotiate_render(CLIENT_1, Request::Withdraw)
        .unwrap();
    assert!(offers_scroll(&mut screen));
}

#[test]
fn render_negotiation_profiles_survive_reload_withdraw_and_detach() {
    use yinz_types::render_negotiation::{Decision, Offer, Request};
    let size = Size { cols: 80, rows: 24 };
    let (mut screen, _held, receiver) =
        create_new_screen_with_capture(size, true, true, true, false);
    new_tab(&mut screen, 1, TabId::new(0));
    let graphics = CLIENT_1;
    let text = ClientId::new(2);
    let ansi = ClientId::new(3);
    for id in [text, ansi] {
        screen.add_client(id).unwrap();
        screen.set_client_size(id, size).unwrap();
    }
    screen.update_kitty_graphics_support(ansi, true);
    screen.update_kitty_graphics_support(graphics, false);
    let mut limited = Offer::reader(None);
    limited.features = 0;
    screen
        .negotiate_render(text, Request::Offer(limited.clone()))
        .unwrap();
    screen
        .negotiate_render(graphics, Request::Offer(Offer::reader(None)))
        .unwrap();
    screen.render_to_clients().unwrap();
    let mut selected = std::collections::HashSet::new();
    for (event, _) in receiver.try_iter() {
        match event {
            ServerInstruction::NativeRenderResult(id, Decision::Selected(_)) => {
                selected.insert(id);
            },
            ServerInstruction::RenderFrames(frames) => {
                for (id, bytes) in frames {
                    assert!(selected.contains(&id));
                    let frame = yinz_types::structured_render::decode(&bytes).unwrap();
                    assert_eq!(frame.geometry().is_some(), id == graphics);
                }
            },
            _ => {},
        }
    }
    assert_eq!(selected.len(), 2);
    for enabled in [false, true] {
        let mut config = test_screen_config();
        config.support_kitty_graphics_protocol = enabled;
        screen
            .reconfigure(config, Default::default(), graphics)
            .unwrap();
        let caps = screen.core.kitty_host_capabilities.borrow();
        assert_eq!(
            (caps[&graphics], caps[&text], caps[&ansi]),
            (enabled, false, enabled)
        );
    }
    let high = screen.core.native_render_clients[&graphics].seq;
    screen
        .negotiate_render(graphics, Request::Withdraw)
        .unwrap();
    assert!(receiver.try_iter().any(|(event,_)| matches!(event,ServerInstruction::NativeRenderResult(id,Decision::Withdrawn(h)) if id == graphics && h == high)));
    screen.legacy_render_support(graphics, true);
    screen
        .negotiate_render(graphics, Request::Offer(limited))
        .unwrap();
    assert!(!screen.core.native_render_clients.contains_key(&graphics));
    assert!(screen.core.native_render_clients.contains_key(&text));
    assert!(!screen.core.kitty_host_capabilities.borrow()[&graphics]);
    screen.remove_client(graphics).unwrap();
    assert!(!screen.core.retired_native_clients.contains_key(&graphics));
}

#[test]
fn render_negotiation_deferred_image_retry_marks_open_panes_in_any_tab() {
    use yinz_types::render_negotiation::{Offer, Request};
    let size = Size { cols: 80, rows: 24 };
    let (mut screen, _held, receiver) =
        create_new_screen_with_capture(size, true, true, true, false);
    new_tab(&mut screen, 1, TabId::new(0));
    new_tab(&mut screen, 2, TabId::new(1));
    let client = CLIENT_1;
    screen
        .negotiate_render(client, Request::Offer(Offer::reader(None)))
        .unwrap();
    // Every negotiated viewer owns a budget, even without a shared root.
    let state = &screen.core.native_render_clients[&client];
    assert!(state.media_budget().is_some());
    screen.render_to_clients().unwrap();
    receiver.try_iter().for_each(drop);
    let [background, active] = [1, 2].map(|id| PaneId::Terminal(TerminalId::new(id)));
    let should_render = |screen: &mut Screen, pane: PaneId| {
        screen
            .core
            .tab_containing_pane_mut(pane)
            .and_then(|tab| tab.get_pane_with_id_mut(pane))
            .map(|pane| pane.should_render())
    };
    for pane in [background, active] {
        screen
            .core
            .tab_containing_pane_mut(pane)
            .and_then(|tab| tab.get_pane_with_id_mut(pane))
            .unwrap()
            .set_should_render(false);
    }
    // Nothing to retry, or only closed panes: no render is requested.
    assert!(!screen.retry_deferred_panes([]));
    assert!(!screen.retry_deferred_panes([PaneId::Terminal(TerminalId::new(99))]));
    assert_eq!(should_render(&mut screen, background), Some(false));
    // A pane in a tab the viewer is not looking at is still marked in its own tab.
    assert!(screen.retry_deferred_panes([background, PaneId::Terminal(TerminalId::new(99))]));
    assert_eq!(should_render(&mut screen, background), Some(true));
    assert_eq!(should_render(&mut screen, active), Some(false));
    // An ACK that releases nothing retries nothing and sends no frame.
    let seq = screen.core.native_render_clients[&client].seq;
    screen.acknowledge_native_frame(client, seq).unwrap();
    screen
        .acknowledge_native_frame(ClientId::new(9), seq)
        .unwrap();
    assert!(!receiver
        .try_iter()
        .any(|(event, _)| matches!(event, ServerInstruction::RenderFrames(_))));
    assert_eq!(should_render(&mut screen, active), Some(false));
}

#[test]
fn watcher_sixel_change_repaints_and_removal_forgets_the_answer() {
    let mut screen = create_new_screen(Size { cols: 80, rows: 24 }, true, true);
    let watcher = ClientId::new(2);
    let followed = ClientId::new(1);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(followed).unwrap();
    screen.update_sixel_support(followed, false).unwrap();
    screen.add_watcher_client(watcher).unwrap();
    for supported in [true, false, true] {
        screen
            .core
            .watcher_clients
            .get_mut(&watcher)
            .unwrap()
            .clear_force_render();
        screen.update_sixel_support(watcher, supported).unwrap();
        assert!(screen.core.watcher_clients[&watcher].should_force_render());
        assert_eq!(
            screen.core.sixel_host_capabilities.borrow()[&watcher],
            supported
        );
        assert!(!screen.core.sixel_host_capabilities.borrow()[&followed]);
    }
    screen.remove_watcher_client(watcher);
    screen.add_watcher_client(watcher).unwrap();
    assert!(!screen.core.sixel_probe_answers.contains_key(&watcher));
    assert!(!screen
        .core
        .sixel_host_capabilities
        .borrow()
        .contains_key(&watcher));
}

#[test]
fn palette_report_recolors_an_idle_translucent_pane_in_the_next_native_frame() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_types::colors::PaletteColor;
    use yinz_types::data::NewPanePlacement;
    use yinz_types::geometry::FloatingPaneCoordinates;
    use yinz_types::render_negotiation::{Offer, Request};
    use yinz_types::structured_render::{decode, WireCell, WireColor};

    let size = Size { cols: 80, rows: 24 };
    let (mut screen, _held, frames) = create_new_screen_with_capture(size, true, true, true, false);
    new_tab(&mut screen, 1, TabId::new(0));
    screen
        .core
        .bus
        .senders
        .session
        .register_attachment(CLIENT_1);
    let mut config = test_screen_config();
    config.background_opacity = 50;
    config.theme.text_unselected.background = PaletteColor::Rgb((0, 0, 0));
    screen
        .reconfigure(config, Keybinds::default(), CLIENT_1)
        .unwrap();
    let tab = screen.get_active_tab_mut(CLIENT_1).unwrap();
    // Both characters sit under the empty overlay. One uses the default foreground,
    // the other uses register 1, and both have the default background.
    tab.handle_pty_bytes(TerminalId::new(1), b"\x1b[7;30HD\x1b[38;5;1mR".to_vec())
        .unwrap();
    tab.new_pane(
        PaneId::Terminal(TerminalId::new(2)),
        None,
        None,
        false,
        true,
        NewPanePlacement::Overlay(OverlayPlacement {
            background_opacity: Some(50),
            coordinates: Some(FloatingPaneCoordinates {
                x: Some(PercentOrFixed::Fixed(8)),
                y: Some(PercentOrFixed::Fixed(3)),
                width: Some(PercentOrFixed::Fixed(64)),
                height: Some(PercentOrFixed::Fixed(11)),
                borderless: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }),
        Some(CLIENT_1),
        None,
    )
    .unwrap();

    let mut state = EventLoopState::default();
    let mut report = |screen: &mut Screen, report| {
        assert!(process_instruction(screen, &mut state, report)
            .unwrap()
            .is_continue());
    };
    let mut cells = vec![WireCell::BLANK; size.cols * size.rows];
    let mut sample = |screen: &mut Screen| {
        for (event, _) in frames.try_iter() {
            if let ServerInstruction::RenderFrames(frames) = event
                && let Some(bytes) = frames.get(&CLIENT_1)
            {
                let frame = decode(bytes).unwrap();
                frame.apply(&mut cells, size.cols, size.rows);
                screen
                    .acknowledge_native_frame(CLIENT_1, frame.header().seq)
                    .unwrap();
            }
        }
        let pair = cells
            .windows(2)
            .find(|pair| pair[0].character() == 'D' && pair[1].character() == 'R')
            .expect("static text visible through the overlay");
        [pair[0].fg, pair[1].fg, pair[0].bg].map(WireColor::unpack)
    };
    let foreground =
        |color: &str| ScreenInstruction::TerminalForegroundColor(CLIENT_1, color.into());
    let background =
        |color: &str| ScreenInstruction::TerminalBackgroundColor(CLIENT_1, color.into());
    let register =
        |color: &str| ScreenInstruction::TerminalColorRegisters(CLIENT_1, vec![(1, color.into())]);
    let (red, green) = (WireColor::Rgb(100, 0, 0), WireColor::Rgb(0, 100, 0));
    for initial in [
        foreground("rgb:c8/00/00"),
        background("rgb:c8/00/00"),
        register("rgb:c8/00/00"),
    ] {
        report(&mut screen, initial);
    }
    screen
        .negotiate_render(CLIENT_1, Request::Offer(Offer::reader(None)))
        .unwrap();
    screen.render_to_clients().unwrap();
    assert_eq!(sample(&mut screen), [red, red, red]);

    // Only palette reports arrive after the static frame. Service the render job they request.
    let (sender, jobs) = channels::unbounded();
    screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(sender));
    let requested = || {
        drain_background_jobs(&jobs)
            .iter()
            .any(|job| matches!(job, BackgroundJob::RenderToClients))
    };
    for (changed, expected) in [
        (register("rgb:00/c8/00"), [red, green, red]),
        (foreground("rgb:00/c8/00"), [green, green, red]),
        (background("rgb:00/c8/00"), [green, green, green]),
    ] {
        report(&mut screen, changed.clone());
        assert!(requested(), "changed color did not schedule a repaint");
        screen.render_to_clients().unwrap();
        assert_eq!(sample(&mut screen), expected);
        report(&mut screen, changed);
        assert!(!requested(), "an unchanged color scheduled another repaint");
    }
}

#[test]
fn attachment_generation_superseded_reports_cannot_override_shared_colors() {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_types::{colors::PaletteColor, render_negotiation::AttachmentGeneration};
    let (mut screen, _capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 24 });
    new_tab(&mut screen, 1, TabId::new(0));
    let owners = screen.core.bus.senders.session.clone();
    owners.register_attachment(CLIENT_1);
    let old = ClientId::for_attachment(2, AttachmentGeneration([1; 16]));
    let new = ClientId::for_attachment(2, AttachmentGeneration([2; 16]));
    let reports = |owner, color: &str| {
        [
            ScreenInstruction::TerminalForegroundColor(owner, color.into()),
            ScreenInstruction::TerminalBackgroundColor(owner, color.into()),
            ScreenInstruction::TerminalColorRegisters(owner, vec![(17, color.into())]),
        ]
    };
    owners.register_attachment(old);
    let delayed = reports(old, "rgb:aaaa/bbbb/cccc");
    owners.register_attachment(new);
    let mut state = EventLoopState::default();
    for (owner, color, rgb) in [
        (new, "rgb:1111/2222/3333", (17, 34, 51)),
        (CLIENT_1, "rgb:4444/5555/6666", (68, 85, 102)),
    ] {
        for instruction in reports(owner, color).into_iter().chain(delayed.clone()) {
            assert!(process_instruction(&mut screen, &mut state, instruction)
                .unwrap()
                .is_continue());
        }
        let palette = screen.core.terminal_emulator_colors.borrow();
        assert_eq!(palette.fg, PaletteColor::Rgb(rgb));
        assert_eq!(palette.bg, PaletteColor::Rgb(rgb));
        assert_eq!(
            screen.core.terminal_emulator_color_codes.borrow()[&17],
            color
        );
    }
}

/// A zlib-compressed RGBA Kitty upload of a `side`-pixel square, placed at the cursor.
pub(super) fn kitty_rgba_upload(id: u32, side: u32, shade: u8) -> Vec<u8> {
    use base64::Engine;
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder
        .write_all(&[shade, 72, 13, 255].repeat((side * side) as usize))
        .unwrap();
    let payload = base64::engine::general_purpose::STANDARD.encode(encoder.finish().unwrap());
    let mut bytes = Vec::new();
    let parts: Vec<_> = payload.as_bytes().chunks(4096).collect();
    for (index, part) in parts.iter().enumerate() {
        let more = u8::from(index + 1 < parts.len());
        let head = if index == 0 {
            format!("a=T,f=32,s={side},v={side},i={id},o=z,C=1,")
        } else {
            String::new()
        };
        bytes.extend_from_slice(format!("\x1b_G{head}q=2,m={more};").as_bytes());
        bytes.extend_from_slice(part);
        bytes.extend_from_slice(b"\x1b\\");
    }
    bytes
}

/// Chunk (id, offset, length) records, cancels, completed transfer ids and lengths of inline
/// images in `client`'s frames, and the last frame's sequence number.
#[derive(Debug, Default)]
struct Transfers {
    frames: usize,
    inline: Vec<usize>,
    chunks: Vec<(u64, u32, usize)>,
    cancels: Vec<u64>,
    completed: Vec<u64>,
    last: Option<u64>,
}

fn drain_transfers(receiver: &ServerReceiver, client: ClientId) -> Transfers {
    use yinz_types::structured_render::{decode, GraphicsMedium, GraphicsRecord};
    let mut seen = Transfers::default();
    for (event, _) in receiver.try_iter() {
        let ServerInstruction::RenderFrames(frames) = event else {
            continue;
        };
        let Some(bytes) = frames.get(&client) else {
            continue;
        };
        let view = decode(bytes).unwrap();
        seen.frames += 1;
        seen.last = Some(view.header().seq);
        for record in view.graphics() {
            match record {
                GraphicsRecord::TransferChunk {
                    transfer_id,
                    offset,
                    data,
                    ..
                } => seen.chunks.push((transfer_id, offset, data.len())),
                GraphicsRecord::TransferCancel { transfer_id } => seen.cancels.push(transfer_id),
                GraphicsRecord::Residency {
                    medium: GraphicsMedium::Transfer,
                    data,
                    ..
                } => seen
                    .completed
                    .push(u64::from_le_bytes(data.as_slice().try_into().unwrap())),
                GraphicsRecord::Residency { medium, data, .. } => {
                    assert_ne!(
                        medium,
                        GraphicsMedium::SharedFile,
                        "portable frame named a path"
                    );
                    seen.inline.push(data.len());
                },
                _ => {},
            }
        }
    }
    seen
}

/// A forwarded viewer whose frames are sent and acknowledged at times the test sets, so
/// scheduling cannot change its media allowance.
struct PortableViewer {
    screen: Screen,
    receiver: ServerReceiver,
    now: std::time::Instant,
}

impl PortableViewer {
    /// One that has acknowledged its first frame, with its frame window at the smallest size.
    fn new() -> Self {
        use yinz_types::render_negotiation::{Offer, Request, CHUNKED};
        let size = Size { cols: 80, rows: 24 };
        let (mut screen, _held, receiver) =
            create_new_screen_with_capture(size, true, true, true, false);
        new_tab(&mut screen, 1, TabId::new(0));
        *screen.core.character_cell_size.borrow_mut() = Some(SizeInPixels {
            width: 8,
            height: 16,
        });
        screen
            .negotiate_render(CLIENT_1, Request::Offer(Offer::reader(None)))
            .unwrap();
        assert_ne!(
            screen.core.native_render_clients[&CLIENT_1].agreement.media & CHUNKED,
            0
        );
        let mut viewer = Self {
            screen,
            receiver,
            now: std::time::Instant::now(),
        };
        viewer.set_clock();
        let initial = viewer.render().last.unwrap();
        viewer.ack_a_minute_later(initial);
        viewer
    }

    fn set_clock(&mut self) {
        let clients = &mut self.screen.core.native_render_clients;
        clients.get_mut(&CLIENT_1).unwrap().set_test_now(self.now);
    }

    fn print(&mut self, bytes: Vec<u8>) {
        self.screen
            .get_active_tab_mut(CLIENT_1)
            .unwrap()
            .handle_pty_bytes(TerminalId::new(1), bytes)
            .unwrap();
    }

    fn render(&mut self) -> Transfers {
        self.screen.render_to_clients().unwrap();
        drain_transfers(&self.receiver, CLIENT_1)
    }

    /// Late enough to leave the media allowance and the frame window at their floors.
    fn ack_a_minute_later(&mut self, seq: u64) {
        self.now += std::time::Duration::from_secs(60);
        self.set_clock();
        self.screen.acknowledge_native_frame(CLIENT_1, seq).unwrap();
    }

    fn usage(&self) -> (usize, usize) {
        let usage = self.screen.core.native_render_clients[&CLIENT_1].media_usage();
        (usage.entries, usage.bytes)
    }
}

/// The images of `portable_viewer_mid_transfer`. The first is just larger than a new viewer's
/// media allowance. What is left of it, and the second, take two frames at the smallest one.
const FIRST: u32 = 129;
const FIRST_BYTES: usize = (FIRST * FIRST * 4) as usize;
const SECOND: u32 = 80;
const SECOND_BYTES: usize = (SECOND * SECOND * 4) as usize;
/// The first image's bytes in its second frame, and the second image's beside them.
const FIRST_REST: usize = FIRST_BYTES - PORTABLE_FRAME_MEDIA_START_BYTES;
const SECOND_START: usize = PORTABLE_FRAME_MEDIA_MIN_BYTES - FIRST_REST;
const _: () = assert!(
    FIRST_BYTES > PORTABLE_FRAME_MEDIA_START_BYTES
        && FIRST_REST < PORTABLE_FRAME_MEDIA_MIN_BYTES
        && SECOND_BYTES > SECOND_START
        && SECOND_BYTES - SECOND_START <= PORTABLE_FRAME_MEDIA_MIN_BYTES
);

/// A viewer with most of one transfer sent, in a frame it has not acknowledged, and another
/// waiting, unstarted, for that ACK. Returns that frame's sequence number too.
fn portable_viewer_mid_transfer() -> (PortableViewer, u64) {
    let mut viewer = PortableViewer::new();
    // Both images arrive before one render: the frame that starts the first one fills the
    // frame window, so no later frame could register the second as waiting.
    viewer.print(
        [
            b"\x1b[1;1H".to_vec(),
            kitty_rgba_upload(1, FIRST, 1),
            b"\x1b[20;1H".to_vec(),
            kitty_rgba_upload(2, SECOND, 2),
        ]
        .concat(),
    );
    let first = viewer.render();
    assert_eq!(
        first.chunks,
        [(1, 0, PORTABLE_FRAME_MEDIA_START_BYTES)],
        "{first:?}"
    );
    let waiting = viewer.render();
    assert_eq!(waiting.frames, 0, "the window is closed: {waiting:?}");
    assert_eq!(viewer.usage(), (2, FIRST_BYTES + SECOND_BYTES));
    (viewer, first.last.unwrap())
}

/// What the ACK of `portable_viewer_mid_transfer`'s frame opens: the rest of the first image,
/// and the start of the second, with the next id.
fn assert_rest_and_second(sent: &Transfers) {
    let rest = PORTABLE_FRAME_MEDIA_START_BYTES as u32;
    assert_eq!(
        sent.chunks,
        [(1, rest, FIRST_REST), (2, 0, SECOND_START)],
        "{sent:?}"
    );
    assert_eq!(sent.completed, [1]);
}

#[test]
fn render_negotiation_portable_ack_opens_the_window_and_continues_transfers() {
    let (mut viewer, high) = portable_viewer_mid_transfer();
    // A stale ACK opens nothing and renders nothing.
    viewer.ack_a_minute_later(high - 1);
    assert_eq!(viewer.render().frames, 0);
    // The ACK of the chunk frame re-renders the waiting pane, which carries the rest.
    viewer.ack_a_minute_later(high);
    let rest = viewer.render();
    assert_rest_and_second(&rest);
    // The second image completes on the next opened window, and not before.
    assert!(viewer.render().chunks.is_empty());
    viewer.ack_a_minute_later(rest.last.unwrap());
    let last = viewer.render();
    assert_eq!(
        last.chunks,
        [(2, SECOND_START as u32, SECOND_BYTES - SECOND_START)]
    );
    assert_eq!(last.completed, [2]);
    viewer.ack_a_minute_later(last.last.unwrap());
    assert_eq!(viewer.usage(), (0, 0));
}

/// Adds a viewer that is not native, for which the tab keeps rendering.
fn add_healthy_viewer(viewer: &mut PortableViewer) -> ClientId {
    let healthy = ClientId::new(2);
    viewer.screen.add_client(healthy).unwrap();
    healthy
}

/// Renders once. The healthy viewer receives `text`, and the portable one nothing.
#[track_caller]
fn assert_only_healthy_receives(viewer: &mut PortableViewer, healthy: ClientId, text: &str) {
    viewer.screen.render_to_clients().unwrap();
    let mut received = String::new();
    for (event, _) in viewer.receiver.try_iter() {
        match event {
            ServerInstruction::RenderFrames(frames) => assert!(frames.is_empty(), "{text}"),
            ServerInstruction::Render(Some(mut output)) => {
                received.push_str(&output.remove(&healthy).unwrap());
            },
            _ => {},
        }
    }
    assert!(
        received.contains(text),
        "the healthy viewer keeps the tab rendering"
    );
}

/// A healthy viewer keeps the tab rendering while a transfer waits for the ACK of the frame that
/// filled the window. That ACK asks for one repaint, which also continues the transfer.
#[test]
fn render_negotiation_transfer_resumes_with_the_repaint_after_the_window_reopens() {
    let (mut viewer, high) = portable_viewer_mid_transfer();
    let healthy = add_healthy_viewer(&mut viewer);
    for n in 0..5 {
        let text = format!("tick-{n}");
        viewer.print(format!("\x1b[23;1H{text}").into_bytes());
        assert_only_healthy_receives(&mut viewer, healthy, &text);
    }
    let (sender, jobs) = channels::unbounded();
    viewer.screen.core.bus.senders.to_background_jobs = Some(SenderWithContext::new(sender));
    let renders = || {
        drain_background_jobs(&jobs)
            .iter()
            .filter(|job| matches!(job, BackgroundJob::RenderToClients))
            .count()
    };

    viewer.ack_a_minute_later(high);
    assert_eq!(renders(), 1);
    let rest = viewer.render();
    assert_eq!(rest.last, Some(high + 1));
    assert_rest_and_second(&rest);
}

/// A slow viewer beside a healthy one misses the redraws of an image, so the late ACK of the
/// version it received still shrinks its allowance.
#[test]
fn render_negotiation_redraws_beside_a_healthy_viewer_shrink_a_slow_ones_chunks() {
    // 49 KiB, which fits a new viewer's allowance.
    const SIDE: u32 = 112;
    const BYTES: usize = (SIDE * SIDE * 4) as usize;
    let mut viewer = PortableViewer::new();
    let draw = |viewer: &mut PortableViewer, version: u8| {
        let text = format!("version-{version}");
        viewer.print(
            [
                format!("\x1b[23;1H{text}\x1b[1;1H").into_bytes(),
                kitty_rgba_upload(1, SIDE, version),
            ]
            .concat(),
        );
        text
    };
    draw(&mut viewer, 0);
    let first = viewer.render();
    assert_eq!((first.frames, &first.inline[..]), (1, &[BYTES][..]));
    let healthy = add_healthy_viewer(&mut viewer);
    for version in 1..=6 {
        let text = draw(&mut viewer, version);
        assert_only_healthy_receives(&mut viewer, healthy, &text);
    }
    viewer.ack_a_minute_later(first.last.unwrap());
    let next = viewer.render();
    assert_eq!(next.frames, 1);
    assert_eq!(next.chunks, [(1, 0, PORTABLE_FRAME_MEDIA_MIN_BYTES)]);
    assert!(next.inline.is_empty(), "{next:?}");
}

#[test]
fn render_negotiation_withdraw_mid_transfer_releases_leases_on_ack() {
    use yinz_types::render_negotiation::{Decision, Offer, Request};
    let (viewer, _held) = portable_viewer_mid_transfer();
    let PortableViewer {
        mut screen,
        receiver,
        ..
    } = viewer;
    let withdrawn_at = screen.core.native_render_clients[&CLIENT_1].seq;
    screen
        .negotiate_render(CLIENT_1, Request::Withdraw)
        .unwrap();
    assert!(receiver.try_iter().any(|(event, _)| matches!(
        event,
        ServerInstruction::NativeRenderResult(id, Decision::Withdrawn(h)) if id == CLIENT_1 && h == withdrawn_at
    )));
    // The unstarted transfer is released at once; the started one waits for ACK(H).
    let retired = |screen: &Screen| screen.core.retired_native_clients[&CLIENT_1].media_usage();
    assert_eq!(
        (retired(&screen).entries, retired(&screen).bytes),
        (1, FIRST_BYTES)
    );
    // A reattached viewer starts its own transfers under its own budget.
    let next = ClientId::new(2);
    screen.add_client(next).unwrap();
    screen
        .set_client_size(next, Size { cols: 80, rows: 24 })
        .unwrap();
    screen
        .negotiate_render(next, Request::Offer(Offer::reader(None)))
        .unwrap();
    screen.render_to_clients().unwrap();
    let reattached = drain_transfers(&receiver, next);
    assert_eq!(
        reattached.chunks.first().map(|c| (c.0, c.1)),
        Some((1, 0)),
        "{reattached:?}"
    );
    let fresh = |screen: &Screen| screen.core.native_render_clients[&next].media_usage();
    let held = fresh(&screen);
    assert!(held.entries >= 1, "{held:?}");
    screen
        .acknowledge_native_frame(CLIENT_1, withdrawn_at + 1)
        .unwrap();
    assert_eq!(retired(&screen).entries, 1);
    screen
        .acknowledge_native_frame(CLIENT_1, withdrawn_at)
        .unwrap();
    assert_eq!(retired(&screen).entries, 0);
    assert_eq!(
        fresh(&screen),
        held,
        "the old attachment's ACK released the new one's"
    );
    // Withdraw then close releases on removal instead.
    let (viewer, _held) = portable_viewer_mid_transfer();
    let mut screen = viewer.screen;
    screen
        .negotiate_render(CLIENT_1, Request::Withdraw)
        .unwrap();
    let budget = screen.core.retired_native_clients[&CLIENT_1]
        .media_budget()
        .cloned()
        .unwrap();
    assert_eq!(budget.usage().entries, 1);
    screen.remove_client(CLIENT_1).unwrap();
    assert_eq!(budget.usage().entries, 0);
}

/// Native viewers of one session receive row shifts decided for each of them, and nothing about
/// it changes what ANSI clients and watchers receive.
pub(super) mod native_shifts {
    use super::*;
    use yinz_types::render_negotiation::{Offer, Request, SHIFTS};
    use yinz_types::structured_render::{decode, WireCell};

    /// A viewer's cells, rebuilt from its frames the way the native reader applies them.
    #[derive(Default)]
    pub(in crate::screen::screen_tests) struct Rebuilt {
        pub seq: u64,
        pub cols: usize,
        pub rows: usize,
        cells: Vec<WireCell>,
        shifted: bool,
        pub cleared: bool,
    }

    impl Rebuilt {
        pub fn apply(&mut self, bytes: &[u8]) {
            let frame = decode(bytes).unwrap();
            let header = frame.header();
            self.seq = header.seq;
            self.cleared = header.full_repaint() || header.clear();
            if self.cleared {
                self.cols = header.cols as usize;
                self.rows = header.rows as usize;
                self.cells = vec![WireCell::BLANK; self.cols * self.rows];
            }
            let shifts = frame.shifts().entries;
            assert!(
                shifts.is_empty() || !self.cleared,
                "a baseline never shifts"
            );
            self.shifted = !shifts.is_empty();
            for entry in &shifts {
                entry.apply(&mut self.cells, self.cols, self.rows);
            }
            frame.apply(&mut self.cells, self.cols, self.rows);
        }

        pub fn text(&self) -> String {
            self.cells
                .chunks(self.cols.max(1))
                .map(|row| row.iter().map(|cell| cell.character()).collect::<String>() + "\n")
                .collect()
        }
    }

    #[derive(Default)]
    struct Received {
        native: HashMap<ClientId, Rebuilt>,
        ansi: HashMap<ClientId, String>,
    }

    impl Received {
        /// Applies and acknowledges every frame sent since the last drain, as a native viewer
        /// does; returns the ANSI bytes per client.
        fn drain(
            &mut self,
            screen: &mut Screen,
            receiver: &ServerReceiver,
        ) -> HashMap<ClientId, String> {
            let mut ansi: HashMap<ClientId, String> = HashMap::new();
            for (event, _) in receiver.try_iter() {
                match event {
                    ServerInstruction::RenderFrames(frames) => {
                        for (client, bytes) in frames {
                            let viewer = self.native.entry(client).or_default();
                            viewer.apply(&bytes);
                            screen.acknowledge_native_frame(client, viewer.seq).unwrap();
                        }
                    },
                    ServerInstruction::Render(Some(output)) => {
                        for (client, bytes) in output {
                            ansi.entry(client).or_default().push_str(&bytes);
                        }
                    },
                    _ => {},
                }
            }
            for (client, bytes) in &ansi {
                self.ansi.entry(*client).or_default().push_str(bytes);
            }
            ansi
        }

        fn shifted(&self, client: ClientId) -> bool {
            self.native[&client].shifted
        }
    }

    fn native(screen: &mut Screen, client: ClientId, shifts: bool) {
        let mut offer = Offer::reader(None);
        if !shifts {
            offer.features &= !SHIFTS;
        }
        screen
            .negotiate_render(client, Request::Offer(offer))
            .unwrap();
    }

    fn feed(screen: &mut Screen, client: ClientId, bytes: &str) {
        screen
            .get_active_tab_mut(client)
            .unwrap()
            .get_active_pane_mut(client)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(bytes.as_bytes().to_vec());
    }

    fn many_lines(prefix: &str) -> String {
        (0..40).map(|n| format!("\r\n{prefix} {n}")).collect()
    }

    /// Asks every native client for a full repaint and checks it rebuilds the same cells.
    fn assert_matches_a_full_repaint(
        screen: &mut Screen,
        receiver: &ServerReceiver,
        received: &mut Received,
        clients: &[ClientId],
    ) {
        let before: HashMap<ClientId, String> = clients
            .iter()
            .map(|client| (*client, received.native[client].text()))
            .collect();
        for client in clients {
            screen
                .get_active_tab_mut(*client)
                .unwrap()
                .request_client_repaint(*client, true);
        }
        screen.render_to_clients().unwrap();
        received.drain(screen, receiver);
        for client in clients {
            assert!(received.native[client].cleared, "client {client:?}");
            assert_eq!(
                received.native[client].text(),
                before[client],
                "client {client:?} diverged from a full repaint"
            );
        }
    }

    /// Two native clients of different sizes, an ANSI client and a watcher of the first
    /// native client scroll one pane; returns what each received for the scroll.
    fn scroll_scenario(
        shifts: bool,
    ) -> (Received, HashMap<ClientId, String>, Screen, ServerReceiver) {
        let size = Size { cols: 60, rows: 16 };
        let (mut screen, _held, receiver) =
            create_new_screen_with_capture(size, true, true, true, false);
        new_tab(&mut screen, 1, TabId::new(0));
        let (small, large, ansi, watcher) = (
            CLIENT_1,
            ClientId::new(2),
            ClientId::new(3),
            ClientId::new(4),
        );
        screen.set_client_size(small, size).unwrap();
        for (client, size) in [(large, Size { cols: 70, rows: 20 }), (ansi, size)] {
            screen.add_client(client).unwrap();
            screen.set_client_size(client, size).unwrap();
        }
        screen.add_watcher_client(watcher).unwrap();
        screen.set_watcher_size(watcher, size);
        screen.set_followed_client(small).unwrap();
        native(&mut screen, small, shifts);
        native(&mut screen, large, shifts);
        feed(&mut screen, small, &many_lines("line"));
        screen.render_to_clients().unwrap();
        let mut received = Received::default();
        received.drain(&mut screen, &receiver);
        feed(&mut screen, small, "\r\nscrolled");
        screen.render_to_clients().unwrap();
        let scroll_ansi = received.drain(&mut screen, &receiver);
        (received, scroll_ansi, screen, receiver)
    }

    #[test]
    fn native_shift_reaches_native_clients_of_different_sizes_and_leaves_ansi_alone() {
        let (small, large, ansi, watcher) = (
            CLIENT_1,
            ClientId::new(2),
            ClientId::new(3),
            ClientId::new(4),
        );
        let (mut with, with_ansi, mut screen, receiver) = scroll_scenario(true);
        assert!(with.shifted(small));
        assert!(with.shifted(large));
        assert!(with.native[&large].text().contains("scrolled"));
        assert!(with_ansi[&ansi].contains("scrolled"));
        let (without, without_ansi, _held1, _held2) = scroll_scenario(false);
        assert!(!without.shifted(small) && !without.shifted(large));
        // ANSI clients and watchers get the same bytes for the scroll whether native viewers
        // shift or not. (The setup frames can differ by a one-time title update.)
        assert_eq!(with_ansi[&ansi], without_ansi[&ansi]);
        assert!(with_ansi.contains_key(&watcher));
        assert_eq!(with_ansi.get(&watcher), without_ansi.get(&watcher));
        for client in [small, large] {
            assert_eq!(with.native[&client].text(), without.native[&client].text());
        }
        assert_matches_a_full_repaint(&mut screen, &receiver, &mut with, &[small, large]);
    }

    #[test]
    fn native_shift_is_suppressed_under_a_floating_pane_and_a_toast() {
        use crate::screen::Notification;
        use std::time::Instant;
        use yinz_types::animation::Tween;
        use yinz_types::internal_ids::NotificationId;
        let size = Size { cols: 60, rows: 16 };
        let (mut screen, _held, receiver) =
            create_new_screen_with_capture(size, true, true, true, false);
        new_tab(&mut screen, 1, TabId::new(0));
        native(&mut screen, CLIENT_1, true);
        feed(&mut screen, CLIENT_1, &many_lines("line"));
        screen.render_to_clients().unwrap();
        let mut received = Received::default();
        received.drain(&mut screen, &receiver);
        feed(&mut screen, CLIENT_1, "\r\nclear");
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        assert!(received.shifted(CLIENT_1), "nothing covers the pane yet");
        // A toast over the pane.
        let mut notification = Notification::new(
            NotificationId::new(0),
            "build finished".to_owned(),
            None,
            None,
            Instant::now(),
        );
        notification.reveal = Tween::settled(1.0);
        notification.y_offset = Tween::settled(0.0);
        screen.notices.notifications.push(notification);
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        feed(&mut screen, CLIENT_1, "\r\nunder a toast");
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        assert!(!received.shifted(CLIENT_1), "a toast covers the pane");
        screen.notices.notifications.clear();
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        // A floating pane over the pane.
        screen
            .get_active_tab_mut(CLIENT_1)
            .unwrap()
            .new_pane(
                PaneId::Terminal(TerminalId::new(2)),
                None,
                None,
                false,
                true,
                NewPanePlacement::Floating(None),
                Some(CLIENT_1),
                None,
            )
            .unwrap();
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        let tiled = PaneId::Terminal(TerminalId::new(1));
        screen
            .get_active_tab_mut(CLIENT_1)
            .unwrap()
            .get_pane_with_id_mut(tiled)
            .unwrap()
            .terminal_mut()
            .unwrap()
            .handle_pty_bytes(b"\r\nunder a float".to_vec());
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        assert!(!received.shifted(CLIENT_1), "a floating pane cuts the rows");
        assert_matches_a_full_repaint(&mut screen, &receiver, &mut received, &[CLIENT_1]);
    }

    #[test]
    fn native_shift_is_suppressed_under_a_context_menu() {
        let (mut screen, client, _) = super::super::context_menu::screen_with_open_menu((10, 5));
        let receiver = screen_wired_to_server(&mut screen);
        native(&mut screen, client, true);
        feed(&mut screen, client, &many_lines("line"));
        screen.render_to_clients().unwrap();
        let mut received = Received::default();
        received.drain(&mut screen, &receiver);
        feed(&mut screen, client, "\r\nunder a menu");
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        assert!(!received.shifted(client), "an open menu covers the pane");
        assert!(screen.close_context_menu(client));
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        feed(&mut screen, client, "\r\nmenu closed");
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        assert!(received.shifted(client));
        assert_matches_a_full_repaint(&mut screen, &receiver, &mut received, &[client]);
    }

    #[test]
    fn native_shift_survives_a_floating_pane_on_another_tab() {
        let size = Size { cols: 60, rows: 16 };
        let (mut screen, _held, receiver) =
            create_new_screen_with_capture(size, true, true, true, false);
        new_tab(&mut screen, 1, TabId::new(0));
        new_tab(&mut screen, 2, TabId::new(1));
        let (a, b) = (CLIENT_1, ClientId::new(2));
        screen.add_client(b).unwrap();
        screen.set_client_size(b, size).unwrap();
        screen
            .go_to_tab(yinz_types::internal_ids::TabNumber::new(1), a)
            .unwrap();
        screen
            .go_to_tab(yinz_types::internal_ids::TabNumber::new(2), b)
            .unwrap();
        assert_eq!(screen.core.active_tab_ids[&a], TabId::new(0));
        assert_eq!(screen.core.active_tab_ids[&b], TabId::new(1));
        // B's tab renders after A's and has a float over the same cells.
        screen
            .core
            .tabs
            .get_mut(&TabId::new(1))
            .unwrap()
            .new_pane(
                PaneId::Terminal(TerminalId::new(3)),
                None,
                None,
                false,
                true,
                NewPanePlacement::Floating(None),
                Some(b),
                None,
            )
            .unwrap();
        native(&mut screen, a, true);
        native(&mut screen, b, true);
        let tiled = |screen: &mut Screen, tab: usize, pane: u32, bytes: &str| {
            screen
                .core
                .tabs
                .get_mut(&TabId::new(tab))
                .unwrap()
                .get_pane_with_id_mut(PaneId::Terminal(TerminalId::new(pane)))
                .unwrap()
                .terminal_mut()
                .unwrap()
                .handle_pty_bytes(bytes.as_bytes().to_vec());
        };
        tiled(&mut screen, 0, 1, &many_lines("a"));
        tiled(&mut screen, 1, 2, &many_lines("b"));
        screen.render_to_clients().unwrap();
        let mut received = Received::default();
        received.drain(&mut screen, &receiver);
        tiled(&mut screen, 0, 1, "\r\na scrolled");
        tiled(&mut screen, 1, 2, "\r\nb scrolled");
        screen.render_to_clients().unwrap();
        received.drain(&mut screen, &receiver);
        assert!(received.shifted(a), "B's float must not suppress A's shift");
        assert!(!received.shifted(b), "B's float covers its own pane");
        assert!(received.native[&a].text().contains("a scrolled"));
        assert_matches_a_full_repaint(&mut screen, &receiver, &mut received, &[a, b]);
    }
}

/// The documented single-cell-size limitation: one session cell size, set by the client that
/// reported last, scales every recipient's images. Each client's own cell is still tracked.
#[test]
fn native_graphics_single_session_cell_size_scales_every_recipient() {
    use yinz_types::render_negotiation::{Offer, Request};
    use yinz_types::structured_render::{decode, GraphicsRecord};
    let size = Size { cols: 80, rows: 20 };
    let (first, second) = (ClientId::new(1), ClientId::new(3));
    let mut screen = create_non_mirrored_screen(size);
    let receiver = screen_wired_to_server(&mut screen);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(second).expect("TEST");
    screen.set_client_size(second, size).expect("TEST");
    for client in [first, second] {
        screen
            .negotiate_render(client, Request::Offer(Offer::reader(None)))
            .expect("TEST");
    }
    let small = SizeInPixels {
        width: 8,
        height: 16,
    };
    let large = SizeInPixels {
        width: 12,
        height: 24,
    };
    for (client, cell) in [(first, small), (second, large)] {
        screen.update_pixel_dimensions(
            client,
            PixelDimensions {
                text_area_grid_size: None,
                character_cell_size: Some(cell),
                text_area_size: None,
            },
        );
    }
    assert_eq!(*screen.core.character_cell_size.borrow(), Some(large));
    assert_eq!(screen.core.client_cell_pixel_sizes[&first], Some(small));
    assert_eq!(screen.core.client_cell_pixel_sizes[&second], Some(large));
    while receiver.try_recv().is_ok() {}

    // A 32x32 raster fitted to 4 x 2 cells is scaled with the session cell for both clients.
    screen
        .get_active_tab_mut(first)
        .expect("TEST")
        .handle_pty_bytes(
            TerminalId::new(1),
            yinz_terminal::panes::kitty_graphics::test_support::apc_b64(
                "a=T,f=24,s=32,v=32,i=1,c=4,r=2,C=1,q=2",
                &[0x40; 32 * 32 * 3],
            ),
        )
        .expect("TEST");
    screen.render_to_clients().expect("TEST");
    let mut seen = HashMap::new();
    while let Ok((instruction, _)) = receiver.try_recv() {
        if let ServerInstruction::RenderFrames(frames) = instruction {
            for (client, bytes) in frames {
                for record in decode(&bytes).expect("TEST").graphics() {
                    match record {
                        GraphicsRecord::Residency { width, height, .. } => {
                            seen.entry(client).or_insert((None, None)).0 = Some((width, height));
                        },
                        GraphicsRecord::Placement {
                            source_width,
                            source_height,
                            ..
                        } => {
                            seen.entry(client).or_insert((None, None)).1 =
                                Some((source_width, source_height));
                        },
                        _ => {},
                    }
                }
            }
        }
    }
    let scaled = (4 * large.width as u32, 2 * large.height as u32);
    for client in [first, second] {
        assert_eq!(
            seen.get(&client),
            Some(&(Some(scaled), Some(scaled))),
            "client {client} gets the raster and placement of the session cell size"
        );
    }
}

/// Each plugin's `ModeUpdate` carries only the part of the client's top-row cutout in its own
/// first row, in its own columns: a pane below the top row gets none.
#[test]
fn plugins_receive_the_top_row_cutout_in_their_own_columns() {
    use yinz_types::data::CutoutColumns;
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    new_tab(&mut screen, 1, TabId::new(0));
    let plugins = [77, 78, 79].map(crate::PluginId::new);
    for plugin in plugins {
        add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(plugin), false);
    }
    let cutout = CutoutColumns {
        start: 30,
        end: 50,
        rows: 1,
    };
    let expected: BTreeMap<_, _> = {
        let tab = screen.get_active_tab(CLIENT_1).expect("TEST");
        plugins
            .iter()
            .map(|plugin| {
                let pane = tab.get_pane_with_id(PaneId::Plugin(*plugin)).expect("TEST");
                let own = (pane.get_content_y() == 0)
                    .then(|| cutout.within(pane.get_content_x(), pane.get_content_columns()))
                    .flatten();
                (*plugin, own)
            })
            .collect()
    };
    // The split layout must put a plugin in the top row and one below it.
    assert!(expected.values().any(Option::is_some), "{expected:?}");
    assert!(expected.values().any(Option::is_none), "{expected:?}");
    let received = |capture: &ThemeCapture| -> BTreeMap<_, _> {
        capture
            .drain_plugin_updates()
            .into_iter()
            .filter_map(|(plugin, client, event)| match (plugin, client, event) {
                (Some(plugin), Some(CLIENT_1), Event::ModeUpdate(mode_info)) => {
                    Some((plugin, mode_info.top_cutout))
                },
                _ => None,
            })
            .collect()
    };
    capture.drain_plugin_updates();

    screen
        .update_top_row_cutout(CLIENT_1, Some(cutout))
        .expect("TEST");
    assert_eq!(received(&capture), expected);
    // An unchanged report sends nothing.
    screen
        .update_top_row_cutout(CLIENT_1, Some(cutout))
        .expect("TEST");
    assert!(received(&capture).is_empty());
    // A mode change keeps the cutout, and a direct broadcast translates it the same way.
    screen
        .change_mode(InputMode::Locked, None, CLIENT_1)
        .expect("TEST");
    assert_eq!(received(&capture), expected);
    let mode_info = screen.core.mode_info.get(&CLIENT_1).cloned().expect("TEST");
    assert_eq!(mode_info.top_cutout, Some(cutout));
    screen
        .broadcast_mode_update(mode_info, Some(CLIENT_1))
        .expect("TEST");
    assert_eq!(received(&capture), expected);

    screen.update_top_row_cutout(CLIENT_1, None).expect("TEST");
    assert_eq!(
        received(&capture),
        plugins.iter().map(|plugin| (*plugin, None)).collect()
    );

    // One row above the tab, then several above this plugin, leave one covered row.
    let tab = screen.get_active_tab_mut(CLIENT_1).unwrap();
    let (plugin, x, y) = plugins
        .into_iter()
        .find_map(|plugin| {
            let pane = tab.get_pane_with_id(PaneId::Plugin(plugin))?;
            (pane.get_content_y() > 0).then_some((
                plugin,
                pane.get_content_x(),
                pane.get_content_y(),
            ))
        })
        .unwrap();
    tab.sync_top_cutouts(CLIENT_1, (0, 1)).unwrap();
    screen
        .update_top_row_cutout(
            CLIENT_1,
            Some(CutoutColumns {
                start: x,
                end: x + 1,
                rows: y + 2,
            }),
        )
        .unwrap();
    assert_eq!(
        received(&capture)[&plugin],
        Some(CutoutColumns {
            start: 0,
            end: 1,
            rows: 1
        })
    );

    // A late report for a client that is not attached leaves no `ModeInfo` behind for a
    // later client that reuses its id.
    let departed = ClientId::new(42);
    screen
        .update_top_row_cutout(departed, Some(cutout))
        .expect("TEST");
    assert!(!screen.core.mode_info.contains_key(&departed));
}

/// Only a `ModeUpdate` carries the cutout, so a frame that moved a pane under it sends one: a
/// smaller viewer centres the tab in the client's terminal, and its departure grows the panes.
#[test]
fn plugins_hear_a_top_row_cutout_again_when_the_tab_moves_under_it() {
    use yinz_types::data::CutoutColumns;
    let full = Size {
        cols: 100,
        rows: 20,
    };
    let (mut screen, capture) = create_new_screen_with_theme_capture(full);
    let _server = screen_wired_to_server(&mut screen);
    new_tab(&mut screen, 1, TabId::new(0));
    let plugins = [77, 78, 79].map(crate::PluginId::new);
    for plugin in plugins {
        add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(plugin), false);
    }
    let other = ClientId::new(2);
    screen.add_client(other).expect("TEST");
    let cutout = CutoutColumns {
        start: 60,
        end: 95,
        rows: 1,
    };
    let expected = |screen: &Screen, dx: usize| -> BTreeMap<_, _> {
        let tab = screen.get_active_tab(CLIENT_1).expect("TEST");
        plugins
            .iter()
            .map(|plugin| {
                let pane = tab.get_pane_with_id(PaneId::Plugin(*plugin)).expect("TEST");
                let own = (pane.get_content_y() == 0)
                    .then(|| cutout.within(dx + pane.get_content_x(), pane.get_content_columns()))
                    .flatten();
                (*plugin, own)
            })
            .collect()
    };
    let received = |capture: &ThemeCapture| -> BTreeMap<_, _> {
        capture
            .drain_plugin_updates()
            .into_iter()
            .filter_map(|(plugin, client, event)| match (plugin, client, event) {
                (Some(plugin), Some(CLIENT_1), Event::ModeUpdate(mode_info)) => {
                    Some((plugin, mode_info.top_cutout))
                },
                _ => None,
            })
            .collect()
    };
    let nothing: BTreeMap<_, _> = plugins.iter().map(|plugin| (*plugin, None)).collect();

    // The other viewer's 80 columns sit 10 columns into this client's terminal.
    screen
        .set_client_size(other, Size { cols: 80, rows: 20 })
        .expect("TEST");
    screen.render_to_clients().expect("TEST");
    screen
        .update_top_row_cutout(CLIENT_1, Some(cutout))
        .expect("TEST");
    let centred = expected(&screen, 10);
    assert_ne!(centred, nothing, "a plugin must sit under the cutout");
    assert_eq!(received(&capture), centred);
    // A frame that moves nothing sends nothing.
    screen.render_to_clients().expect("TEST");
    assert!(received(&capture).is_empty());

    // A shorter viewer leaves a blank row at the top of this client's terminal.
    screen
        .set_client_size(other, Size { cols: 80, rows: 16 })
        .expect("TEST");
    screen.render_to_clients().expect("TEST");
    assert_eq!(received(&capture), nothing);

    // Alone again, this client's panes fill its terminal.
    screen.remove_client(other).expect("TEST");
    screen.render_to_clients().expect("TEST");
    let alone = expected(&screen, 0);
    assert_ne!(alone, centred);
    assert_eq!(received(&capture), alone);
}

/// A native window reports its cutout only after its first frame, so a client that attaches beside
/// a notch has the plain hint of its focused pane before its plugins are told the cutout.
#[test]
fn a_client_that_attaches_beside_a_cutout_gets_the_short_hint_of_its_pane() {
    use yinz_types::data::CutoutColumns;
    let size = Size { cols: 80, rows: 20 };
    let pane = PaneId::Terminal(TerminalId::new(1));
    for (suspended, expected) in [(true, "<ENTER> resume"), (false, "<ENTER> re-run")] {
        let (mut screen, capture) = create_new_screen_with_theme_capture(size);
        let _server = screen_wired_to_server(&mut screen);
        new_tab(&mut screen, 1, TabId::new(0));
        add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(PLUGIN_77), false);
        let client = ClientId::new(2);
        screen.add_client(client).unwrap();
        screen.set_client_size(client, size).unwrap();
        let tab = screen.get_active_tab_mut(client).unwrap();
        tab.focus_pane_with_id(pane, false, false, client).unwrap();
        if suspended {
            tab.set_pane_suspended(pane, true).unwrap();
        } else {
            tab.hold_pane(pane, Some(1), false, Default::default());
        }
        let plugin = tab.get_pane_with_id(PaneId::Plugin(PLUGIN_77)).unwrap();
        assert_eq!(plugin.get_content_y(), 0);
        let cutout = CutoutColumns {
            start: plugin.get_content_x() + 2,
            end: plugin.get_content_x() + 6,
            rows: 1,
        };
        // What the client's plugin is told: whether it has a cutout, and the shortest hint.
        let told = |screen: &mut Screen| -> (Option<bool>, Option<String>) {
            screen.render_to_clients().unwrap();
            let mut told = (None, None);
            for (plugin, to, event) in capture.drain_plugin_updates() {
                if to != Some(client) || plugin.is_some_and(|plugin| plugin != PLUGIN_77) {
                    continue;
                }
                match event {
                    Event::ModeUpdate(mode) => told.0 = Some(mode.top_cutout.is_some()),
                    Event::HintText(hint) => {
                        told.1 = hint.into_values().next().map(|hint| hint.text);
                    },
                    _ => {},
                }
            }
            told
        };
        // The plugin subscribes to hints after the client's first frame.
        told(&mut screen);
        for tab in screen.core.tabs.values_mut() {
            tab.clear_hint_text_cache();
        }
        let (_, plain) = told(&mut screen);
        let plain = plain.unwrap();
        assert!(
            plain.starts_with(" [ ") && plain.ends_with(expected),
            "{plain}"
        );

        screen.update_top_row_cutout(client, Some(cutout)).unwrap();
        assert_eq!(told(&mut screen), (Some(true), Some(expected.to_owned())));
        assert_eq!(told(&mut screen), (None, None), "it is told once");
    }
}

#[test]
fn cutout_columns_translate_into_a_pane_or_miss_it() {
    use yinz_types::data::CutoutColumns;
    let cutout = CutoutColumns {
        start: 30,
        end: 50,
        rows: 1,
    };
    assert_eq!(cutout.within(0, 80), Some(cutout));
    assert_eq!(
        cutout.within(40, 40),
        Some(CutoutColumns {
            start: 0,
            end: 10,
            rows: 1
        })
    );
    assert_eq!(
        cutout.within(20, 20),
        Some(CutoutColumns {
            start: 10,
            end: 20,
            rows: 1
        })
    );
    assert_eq!(cutout.within(0, 30), None);
    assert_eq!(cutout.within(50, 30), None);
    // Rows that hide nothing are the same in every pane.
    let tall = CutoutColumns::tall(3);
    for (x, cols) in [(0, 80), (40, 40), (0, 0)] {
        assert_eq!(tall.within(x, cols), Some(tall));
    }
}

#[test]
fn keyboard_capability_reaches_only_its_clients_plugins_and_leaves_with_the_client() {
    let (mut screen, capture) = create_new_screen_with_theme_capture(Size { cols: 80, rows: 20 });
    let other = ClientId::new(2);
    // Before the first layout, like the graphics answer.
    screen.set_keyboard_capability(CLIENT_1, true);
    new_tab(&mut screen, 1, TabId::new(0));
    screen.add_client(other).expect("TEST");
    add_pane_to_tab(&mut screen, TabId::new(0), PaneId::Plugin(PLUGIN_77), false);
    let modes = |capture: &ThemeCapture| -> BTreeMap<ClientId, Option<bool>> {
        capture
            .drain_plugin_updates()
            .into_iter()
            .filter_map(|update| match update {
                (Some(PLUGIN_77), Some(client), Event::ModeUpdate(mode)) => {
                    Some((client, mode.capabilities.kitty_keyboard))
                },
                _ => None,
            })
            .collect()
    };
    capture.drain_plugin_updates();
    screen
        .get_active_tab_mut(CLIENT_1)
        .expect("TEST")
        .update_input_modes()
        .expect("TEST");
    assert_eq!(
        modes(&capture),
        BTreeMap::from([(CLIENT_1, Some(true)), (other, None)])
    );
    screen.set_keyboard_capability(other, false);
    assert_eq!(
        modes(&capture),
        BTreeMap::from([(CLIENT_1, Some(true)), (other, Some(false))])
    );
    // The screen stores the server's decision and does not derive it from the render profile.
    screen.legacy_render_support(CLIENT_1, true);
    screen.legacy_render_support(CLIENT_1, false);
    let capabilities = screen.core.mode_info[&CLIENT_1].capabilities;
    assert_eq!(capabilities.kitty_keyboard, Some(true));

    screen.remove_client(other).expect("TEST");
    screen.set_keyboard_capability(other, true);
    assert!(!screen.core.mode_info.contains_key(&other));
}

#[test]
fn render_compression_requires_a_known_quic_forward() {
    use yinz_types::render_negotiation::{Offer, Request, QUIC_ZSTD};
    for (ssh, quic, selected) in [
        (None, None, false),
        (Some(false), Some(true), false),
        (Some(true), None, false),
        (Some(true), Some(false), false),
        (Some(true), Some(true), true),
    ] {
        let size = Size { cols: 80, rows: 24 };
        let (mut screen, _held, _receiver) =
            create_new_screen_with_capture(size, true, true, true, false);
        new_tab(&mut screen, 1, TabId::new(0));
        screen.set_client_connection(CLIENT_1, ssh, quic);
        let mut offer = Offer::reader(None);
        offer.features |= QUIC_ZSTD;
        screen
            .negotiate_render(CLIENT_1, Request::Offer(offer))
            .unwrap();
        assert_eq!(
            screen.core.native_render_clients[&CLIENT_1]
                .agreement
                .features
                & QUIC_ZSTD
                != 0,
            selected
        );
    }
}
