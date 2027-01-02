use super::*;
use crate::plugins::PluginInstruction;
use crate::thread_bus::ThreadSenders;
use std::collections::HashMap;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::diagnostics::ErrorContext;
use yinz_types::internal_ids::ClientId;

/// A session whose screen and plugin channels are the given ones, and whose sends fail loudly.
fn session_with(
    to_screen: SenderWithContext<ScreenInstruction>,
    to_plugin: SenderWithContext<PluginInstruction>,
) -> SessionMetaData {
    let senders = ThreadSenders {
        context: Some(crate::test_context()),
        to_screen: Some(to_screen),
        to_plugin: Some(to_plugin),
        ..Default::default()
    };
    SessionMetaData {
        final_save: Default::default(),
        senders,
        data_access: std::sync::Arc::new(yinz_storage::data_access::DataAccess::sqlite(
            std::path::Path::new("/unused"),
        )),
        default_shell: None,
        current_input_modes: HashMap::new(),
        session_configuration: Default::default(),
        effective_layout: Default::default(),
        key_passthrough_clients: HashMap::new(),
        locked_escapes: HashMap::new(),
        input_layers: Default::default(),
        command_palette_restore_modes: HashMap::new(),
        pending_mouse_updates: Vec::new(),
        keyboards: HashMap::new(),
        screen_thread: None,
        pty_thread: None,
        plugin_thread: None,
        web_server: None,
        pty_writer_thread: None,
        background_jobs_thread: None,
        config_file_path: None,
        config_dir: None,
        shutdown: Default::default(),
    }
}

#[test]
fn detaching_a_client_after_the_screen_and_plugin_threads_exited_does_not_panic() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let session_data = Arc::new(RwLock::new(Some(session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    ))));
    drop(screen_rx);
    drop(plugin_rx);

    let ran = with_session(&session_data, |session| {
        session.detach_client(ClientId::new(1))
    })
    .unwrap();

    assert_eq!(
        ran,
        Some(()),
        "the session was there, the sends just failed"
    );
}

#[test]
fn detaching_a_client_before_the_session_exists_is_a_no_op() {
    let session_data: Arc<RwLock<Option<SessionMetaData>>> = Arc::new(RwLock::new(None));

    let ran = with_session(&session_data, |session| {
        session.detach_client(ClientId::new(1))
    })
    .unwrap();

    assert_eq!(ran, None);
}

#[test]
fn mouse_updates_reach_every_interactive_client_with_a_full_server_queue() {
    // Allocate the live attachments first: delivery matches the attachment generation, so the
    // queued updates must name the identities the session actually handed out.
    let state = Arc::new(RwLock::new(SessionState::new()));
    let clients: Vec<(ClientId, bool)> = (1..=64)
        .map(|id| {
            let mut state = state.write().unwrap();
            let client = state.new_client().unwrap();
            state.interactive_clients.insert(client);
            assert_eq!(client.get(), id);
            assert!(client.generation().is_some());
            (client, id % 2 == 0)
        })
        .collect();
    let (screen_tx, _screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let (server_tx, server_rx) = channels::bounded(50);
    for _ in 0..50 {
        server_tx
            .send((
                ServerInstruction::ConnStatus(clients[0].0),
                ErrorContext::default(),
            ))
            .unwrap();
    }
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.to_server = Some(SenderWithContext::new(server_tx));
    session.senders.sink_missing();
    let (done_tx, done_rx) = channels::bounded(1);
    let changes: Vec<(ClientId, Config)> = clients
        .iter()
        .map(|&(client, enabled)| {
            let mut config = Config::default();
            config.options.mouse_mode = Some(enabled);
            (client, config)
        })
        .collect();
    let propagation = std::thread::spawn(move || {
        session.propagate_configuration_changes(changes, false);
        done_tx.send(()).unwrap();
        session
    });
    if let Err(error) = done_rx.recv_timeout(Duration::from_secs(10)) {
        // Release a regressed self-send before joining so failure cannot strand a test thread.
        drop(server_rx);
        propagation.join().unwrap();
        panic!("configuration propagation blocked on its own full queue: {error}");
    }
    let session = propagation.join().unwrap();
    let session = Arc::new(RwLock::new(Some(session)));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    flush_pending_mouse_updates(&mut os, &state, &session).unwrap();
    flush_pending_mouse_updates(&mut os, &state, &session).unwrap();
    let messages = capture.server_to_client_messages.lock();
    assert_eq!(messages.len(), 64);
    for (client, enabled) in &clients {
        assert!(matches!(
            messages[client].as_slice(),
            [ServerToClientMsg::SetMouseMode { enabled: sent }] if sent == enabled
        ));
    }
    assert!(
        with_session(&session, |session| session.pending_mouse_updates.is_empty())
            .unwrap()
            .unwrap()
    );
    assert_eq!(server_rx.len(), 50);
}

#[test]
fn terminal_notifications_exclude_noninteractive_clients_even_with_configuration_entries() {
    let (screen_tx, _screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let mut state = SessionState::new();
    let interactive = state.new_client().unwrap();
    let cli = state.new_client().unwrap();
    let watcher = state.new_client().unwrap();
    let detached = state.new_client().unwrap();
    let also_detached = state.new_client().unwrap();
    state
        .interactive_clients
        .extend([interactive, watcher, detached, also_detached]);
    state.convert_client_to_watcher(watcher);
    state.remove_client(detached);
    state.remove_client(also_detached);

    for client in [interactive, cli, watcher, detached, also_detached] {
        session
            .session_configuration
            .set_client_runtime_configuration(client, Config::default());
    }
    let mut config = Config::default();
    config.options.mouse_mode = Some(false);
    let changes = session.session_configuration.change_saved_config(config);
    assert_eq!(changes.len(), 5);
    session.propagate_configuration_changes(changes, true);
    assert_eq!(state.interactive_client_ids(), vec![interactive]);
    let session = Arc::new(RwLock::new(Some(session)));
    let state = Arc::new(RwLock::new(state));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());

    flush_pending_mouse_updates(&mut os, &state, &session).unwrap();

    assert_eq!(
        *capture.server_to_client_messages.lock(),
        HashMap::from([(
            interactive,
            vec![ServerToClientMsg::SetMouseMode { enabled: false }]
        )])
    );
    assert!(
        with_session(&session, |session| session.pending_mouse_updates.is_empty())
            .unwrap()
            .unwrap()
    );
}

#[test]
fn failed_mouse_delivery_removes_the_client_without_holding_session_locks() {
    let (screen_tx, _screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    let mut state = SessionState::new();
    let failed = state.new_client().unwrap();
    let connected = state.new_client().unwrap();
    state.interactive_clients.extend([failed, connected]);
    session.pending_mouse_updates = vec![(failed, true), (connected, false)];
    let session = Arc::new(RwLock::new(Some(session)));
    let state = Arc::new(RwLock::new(state));
    let capture = crate::capturing_os::CapturingOs {
        fail_client: Some(failed),
        ..Default::default()
    };
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let (done, finished) = channels::bounded(1);
    let flushing = {
        let state = state.clone();
        std::thread::spawn(move || {
            flush_pending_mouse_updates(&mut os, &state, &session).unwrap();
            done.send(()).unwrap();
        })
    };
    finished
        .recv_timeout(Duration::from_secs(10))
        .expect("mouse delivery deadlocked");
    flushing.join().unwrap();
    assert_eq!(
        state.read().unwrap().interactive_client_ids(),
        vec![connected]
    );
    assert_eq!(
        *capture.server_to_client_messages.lock(),
        HashMap::from([(
            connected,
            vec![ServerToClientMsg::SetMouseMode { enabled: false }]
        )])
    );
}

#[test]
fn detach_client_tells_both_threads_once() {
    let (screen_tx, screen_rx) = channels::unbounded::<(ScreenInstruction, ErrorContext)>();
    let (plugin_tx, plugin_rx) = channels::unbounded::<(PluginInstruction, ErrorContext)>();
    let session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );

    session.detach_client(ClientId::new(7));

    let screen: Vec<_> = screen_rx.try_iter().map(|(i, _)| i).collect();
    let plugin: Vec<_> = plugin_rx.try_iter().map(|(i, _)| i).collect();
    assert!(
        matches!(screen.as_slice(), [ScreenInstruction::RemoveClient(id)] if *id == ClientId::new(7)),
        "screen got {screen:?}"
    );
    assert!(
        matches!(plugin.as_slice(), [PluginInstruction::RemoveClient(id)] if *id == ClientId::new(7)),
        "plugins got {plugin:?}"
    );
}

#[test]
fn removal_queues_screen_cleanup_before_plugin_cleanup() {
    let (screen_tx, screen_rx) = channels::unbounded();
    // Pause cleanup at the plugin queue, after the screen has been notified.
    let (plugin_tx, plugin_rx) = channels::bounded(0);
    let session = Arc::new(RwLock::new(Some(session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    ))));
    let state = Arc::new(RwLock::new(SessionState::new()));
    let old = state.write().unwrap().new_client().unwrap();
    let removing_state = state.clone();
    let removing_session = session.clone();
    let removing = std::thread::spawn(move || {
        let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
        remove_client_and_flush_forwards(old, &mut os, &removing_state, &removing_session).unwrap();
    });
    let cleanup = screen_rx.recv_timeout(Duration::from_secs(2));
    // Always release the sender before asserting, including on a regression.
    let plugin_cleanup = plugin_rx.recv_timeout(Duration::from_secs(2));
    drop(plugin_rx);
    removing.join().unwrap();
    assert!(matches!(cleanup.unwrap().0, ScreenInstruction::RemoveClient(id) if id == old));
    assert!(matches!(plugin_cleanup.unwrap().0, PluginInstruction::RemoveClient(id) if id == old));
}

#[test]
fn a_repeat_removal_leaves_newer_connections_alone() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let session = Arc::new(RwLock::new(None));
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
    let old = state.write().unwrap().new_client().unwrap();
    // A send failure removes the connection before its router queues RemoveClient.
    remove_client_and_flush_forwards(old, &mut os, &state, &session).unwrap();
    let attached = state.write().unwrap().new_client().unwrap();
    assert_ne!(attached, old);
    // The router's own removal follows.
    remove_client_and_flush_forwards(old, &mut os, &state, &session).unwrap();
    assert!(state.read().unwrap().client_ids().contains(&attached));
}

#[test]
fn disconnect_forgets_only_the_clients_cli_pipes() {
    let (screen_tx, _screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let session = Arc::new(RwLock::new(Some(session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    ))));
    let state = Arc::new(RwLock::new(SessionState::new()));
    let (disconnected, other) = {
        let mut state = state.write().unwrap();
        let disconnected = state.new_client().unwrap();
        let other = state.new_client().unwrap();
        state.associate_pipe_with_client("owned".into(), disconnected);
        state.associate_pipe_with_client("other".into(), other);
        (disconnected, other)
    };
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
    remove_client_and_flush_forwards(disconnected, &mut os, &state, &session).unwrap();
    let cleanup: Vec<_> = plugin_rx
        .try_iter()
        .map(|(instruction, _)| instruction)
        .collect();
    assert!(
        matches!(cleanup.as_slice(), [PluginInstruction::RemoveClient(id)] if *id == disconnected),
        "{cleanup:?}"
    );
    assert_eq!(
        state.read().unwrap().pipes,
        HashMap::from([("other".into(), other)])
    );
    remove_client_and_flush_forwards(disconnected, &mut os, &state, &session).unwrap();
    assert_eq!(
        state.read().unwrap().pipes,
        HashMap::from([("other".into(), other)])
    );
}

/// A client that leaves takes its passthrough, mode and configuration with it. A plugin unload
/// re-pushes configuration to every client the session still has one for, and a client left in
/// that list was sent a mouse mode it could no longer receive.
#[test]
fn a_departed_client_leaves_no_state_behind() {
    let (screen_tx, _screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let (departed, attached) = {
        let mut state = state.write().unwrap();
        let clients = (state.new_client().unwrap(), state.new_client().unwrap());
        state.interactive_clients.extend([clients.0, clients.1]);
        clients
    };
    for (client, pane) in [(departed, 1), (attached, 2)] {
        session
            .session_configuration
            .set_client_runtime_configuration(client, Config::default());
        session
            .current_input_modes
            .insert(client, InputMode::Locked);
        session.key_passthrough_clients.insert(
            client,
            PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(pane)),
        );
    }
    let session = Arc::new(RwLock::new(Some(session)));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    remove_client_and_flush_forwards(departed, &mut os, &state, &session).unwrap();
    let cli = state.write().unwrap().new_client().unwrap();
    assert_ne!(
        cli, departed,
        "a new connection must not reuse a departed client's id"
    );
    with_session(&session, |session| {
        assert!(!session.key_passthrough_clients.contains_key(&departed));
        assert!(!session.current_input_modes.contains_key(&departed));
        let configured: Vec<_> = session
            .session_configuration
            .runtime_config
            .keys()
            .copied()
            .collect();
        assert_eq!(configured, vec![attached]);
        assert!(session.key_passthrough_clients.contains_key(&attached));
        assert!(session.current_input_modes.contains_key(&attached));
    })
    .unwrap()
    .unwrap();

    // What the server does with the `RebindKeys` every plugin unload sends.
    with_session_mut(&session, |session| {
        let changes = session
            .session_configuration
            .register_plugin_default_keybinds(PluginId::new(8), Keybinds::default());
        session.propagate_configuration_changes(changes, false);
    })
    .unwrap();
    flush_pending_mouse_updates(&mut os, &state, &session).unwrap();

    let messages = capture.server_to_client_messages.lock();
    for gone_or_cli in [departed, cli] {
        assert!(
            messages.get(&gone_or_cli).is_none_or(Vec::is_empty),
            "client {gone_or_cli} was sent {:?}",
            messages.get(&gone_or_cli)
        );
    }
    assert!(matches!(
        messages.get(&attached).map(Vec::as_slice),
        Some([ServerToClientMsg::SetMouseMode { .. }])
    ));
}

/// A plugin keeps the id of the client that loaded it, and an instruction can be queued before its
/// client leaves and handled after, so a `RebindKeys`, `Reconfigure`, `ChangeMode` or
/// `KeyPassthroughChanged` can name a client that has gone. Handling one put that client's state
/// back for good. A runtime-only change from it is dropped while another client is attached:
/// applied to the session, it would replace that client's settings with the saved config's.
#[test]
fn late_instructions_for_a_departed_client_leave_nothing_behind() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let (departed, attached) = {
        let mut state = state.write().unwrap();
        let departed = state.new_client().unwrap();
        state.attach_interactive(departed, false);
        state.next_client_id = Some(departed.get());
        let attached = state.new_client().unwrap();
        state.attach_interactive(attached, false);
        assert!(state.disconnect_targets(departed).is_empty());
        assert!(state.disconnect_targets(attached).is_empty());
        (departed, attached)
    };
    for client in [departed, attached] {
        session
            .session_configuration
            .set_client_runtime_configuration(client, Config::default());
    }
    let session = Arc::new(RwLock::new(Some(session)));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    remove_client_and_flush_forwards(departed, &mut os, &state, &session).unwrap();
    let cli = state.write().unwrap().new_client().unwrap();
    while screen_rx.try_recv().is_ok() {}

    // What the arms do with a plugin's requests for each client.
    for (client, pane) in [(departed, 1), (attached, 2)] {
        rebind_client_keys(
            client,
            vec![(
                InputMode::Normal,
                "Ctrl g".parse::<KeyWithModifier>().unwrap(),
                vec![Action::NoOp],
            )],
            vec![],
            false,
            &state,
            &session,
        )
        .unwrap();
        reconfigure_client(
            client,
            "mouse_mode false".to_owned(),
            false,
            &state,
            &session,
        )
        .unwrap();
        change_client_mode(client, InputMode::Pane, None, &state, &session).unwrap();
        change_key_passthrough(
            client,
            PaneId::Terminal(yinz_types::internal_ids::TerminalId::new(pane)),
            true,
            None,
            true,
            &state,
            &session,
        )
        .unwrap();
    }
    flush_pending_mouse_updates(&mut os, &state, &session).unwrap();

    let messages = capture.server_to_client_messages.lock();
    for gone_or_cli in [departed, cli] {
        assert!(
            messages.get(&gone_or_cli).is_none_or(Vec::is_empty),
            "client {gone_or_cli} was sent {:?}",
            messages.get(&gone_or_cli)
        );
    }
    assert_eq!(
        messages.get(&attached).and_then(|sent| sent.last()),
        Some(&ServerToClientMsg::SetMouseMode { enabled: false })
    );
    drop(messages);
    with_session(&session, |session| {
        assert!(!session.current_input_modes.contains_key(&departed));
        assert!(!session.key_passthrough_clients.contains_key(&departed));
        let configured: Vec<_> = session
            .session_configuration
            .runtime_config
            .keys()
            .copied()
            .collect();
        assert_eq!(configured, vec![attached]);
        assert_eq!(
            session.current_input_modes.get(&attached),
            Some(&InputMode::Pane)
        );
        assert!(session.key_passthrough_clients.contains_key(&attached));
    })
    .unwrap()
    .unwrap();
    while let Ok((instruction, _)) = screen_rx.try_recv() {
        match instruction {
            ScreenInstruction::ChangeMode(_, _, client, _)
            | ScreenInstruction::Reconfigure {
                client_id: client, ..
            } if client == departed || client == cli || client == ClientId::NONE => {
                panic!("the screen heard a change for client {client}: {instruction:?}")
            },
            _ => {},
        }
    }
}

/// `yinz action switch-mode` with nobody attached has no client to switch, and says so instead
/// of reporting success.
#[test]
fn a_mode_change_for_a_client_that_is_not_attached_fails() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let session = Arc::new(RwLock::new(Some(session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    ))));
    let state = Arc::new(RwLock::new(SessionState::new()));
    let cli = state.write().unwrap().new_client().unwrap();
    let (completion_tx, mut completion_rx) = tokio::sync::oneshot::channel();
    change_client_mode(
        cli,
        InputMode::Locked,
        Some(yinz_bus::route::NotificationEnd::new(completion_tx)),
        &state,
        &session,
    )
    .unwrap();
    let result = completion_rx
        .try_recv()
        .expect("the request was not completed");
    assert_eq!(
        result.error_message.as_deref(),
        Some("No attached client to switch mode for")
    );
    assert!(screen_rx.try_recv().is_err(), "no mode was changed");
    with_session(&session, |session| {
        assert!(session.current_input_modes.is_empty())
    })
    .unwrap()
    .unwrap();
}

/// With nobody attached there is no client's settings to replace, so a departed client's
/// runtime-only change still reaches the session-wide state the threads keep.
#[test]
fn a_departed_clients_runtime_change_reaches_the_session_with_no_client_attached() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let departed = {
        let mut state = state.write().unwrap();
        let client = state.new_client().unwrap();
        state.interactive_clients.insert(client);
        client
    };
    session
        .session_configuration
        .set_client_runtime_configuration(departed, Config::default());
    let session = Arc::new(RwLock::new(Some(session)));
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
    remove_client_and_flush_forwards(departed, &mut os, &state, &session).unwrap();
    while screen_rx.try_recv().is_ok() {}
    while plugin_rx.try_recv().is_ok() {}

    reconfigure_client(
        departed,
        "mouse_mode false".to_owned(),
        false,
        &state,
        &session,
    )
    .unwrap();

    assert!(screen_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::Reconfigure { client_id, .. } if client_id == ClientId::NONE
    )));
    assert!(plugin_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::Reconfigure { client_id, .. } if client_id == ClientId::NONE
    )));
    with_session(&session, |session| {
        assert!(session.session_configuration.runtime_config.is_empty());
    })
    .unwrap()
    .unwrap();
}

/// A departed client's key rebinding is a runtime change like any other: with nobody attached it
/// reaches the session-wide state the threads keep, as `reconfigure_client`'s does.
#[test]
fn a_departed_clients_unsaved_rebind_reaches_the_session_with_no_client_attached() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let departed = {
        let mut state = state.write().unwrap();
        let client = state.new_client().unwrap();
        state.interactive_clients.insert(client);
        client
    };
    session
        .session_configuration
        .set_client_runtime_configuration(departed, Config::default());
    let session = Arc::new(RwLock::new(Some(session)));
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
    remove_client_and_flush_forwards(departed, &mut os, &state, &session).unwrap();
    while screen_rx.try_recv().is_ok() {}
    while plugin_rx.try_recv().is_ok() {}

    let key = "Ctrl g".parse::<KeyWithModifier>().unwrap();
    rebind_client_keys(
        departed,
        vec![(InputMode::Normal, key.clone(), vec![Action::NoOp])],
        vec![],
        false,
        &state,
        &session,
    )
    .unwrap();

    let rebound = |keybinds: &Keybinds| {
        keybinds
            .0
            .get(&InputMode::Normal)
            .and_then(|bindings| bindings.get(&key))
            == Some(&vec![Action::NoOp])
    };
    assert!(screen_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::Reconfigure { client_id, ref keybinds, .. }
            if client_id == ClientId::NONE && rebound(keybinds)
    )));
    assert!(plugin_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::Reconfigure { client_id, keybinds: Some(ref keybinds), .. }
            if client_id == ClientId::NONE && rebound(keybinds)
    )));
    with_session(&session, |session| {
        assert!(session.session_configuration.runtime_config.is_empty());
    })
    .unwrap()
    .unwrap();
}

/// A departed client's save that fails while another client is attached changes nothing: no
/// thread hears of it, and the session's configuration, background plugins included, stays as
/// the attached client is running it. The plugins hear that the write failed.
#[test]
fn a_departed_clients_failed_save_changes_nothing_while_another_client_is_attached() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    // A config directory that is a file: the managed fragment's folder cannot be made in it.
    let temp = tempfile::tempdir().unwrap();
    let not_a_directory = temp.path().join("config");
    std::fs::write(&not_a_directory, "").unwrap();
    session.config_dir = Some(not_a_directory);
    let state = Arc::new(RwLock::new(SessionState::new()));
    let (departed, attached) = {
        let mut state = state.write().unwrap();
        let clients = (state.new_client().unwrap(), state.new_client().unwrap());
        state.interactive_clients.extend([clients.0, clients.1]);
        clients
    };
    for client in [departed, attached] {
        session
            .session_configuration
            .set_client_runtime_configuration(client, Config::default());
    }
    let session = Arc::new(RwLock::new(Some(session)));
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
    remove_client_and_flush_forwards(departed, &mut os, &state, &session).unwrap();
    while screen_rx.try_recv().is_ok() {}
    while plugin_rx.try_recv().is_ok() {}
    let running = |session: &Arc<RwLock<Option<SessionMetaData>>>| {
        with_session(session, |session| {
            session
                .session_configuration
                .get_client_configuration(&attached)
        })
        .unwrap()
        .unwrap()
    };
    let before = running(&session);

    let saved = reconfigure_client(
        departed,
        "mouse_mode false\nload_plugins { \"yinz:compact-bar\"; }".to_owned(),
        true,
        &state,
        &session,
    );

    assert!(saved.is_err(), "the fragment could not be written");
    for (instruction, _) in screen_rx.try_iter() {
        assert!(
            !matches!(instruction, ScreenInstruction::Reconfigure { .. }),
            "the screen heard an unsaved change: {instruction:?}"
        );
    }
    let mut reported = false;
    for (instruction, _) in plugin_rx.try_iter() {
        match instruction {
            PluginInstruction::FailedToWriteConfigToDisk { .. } => reported = true,
            PluginInstruction::Reconfigure { .. }
            | PluginInstruction::ReconcileBackgroundPlugins { .. } => {
                panic!("the plugins heard an unsaved change: {instruction:?}")
            },
            _ => {},
        }
    }
    assert!(reported, "the plugins were not told the write failed");
    assert_eq!(running(&session), before);
    with_session(&session, |session| {
        let configured: Vec<_> = session
            .session_configuration
            .runtime_config
            .keys()
            .copied()
            .collect();
        assert_eq!(configured, vec![attached]);
    })
    .unwrap()
    .unwrap();
}

/// A saved config written while no client is attached still reaches the threads, which keep the
/// session's hooks, aliases and background plugins.
#[test]
fn a_saved_config_reaches_the_threads_with_no_client_attached() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let detached = {
        let mut state = state.write().unwrap();
        let client = state.new_client().unwrap();
        state.interactive_clients.insert(client);
        client
    };
    session
        .session_configuration
        .set_client_runtime_configuration(detached, Config::default());
    let session = Arc::new(RwLock::new(Some(session)));
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
    remove_client_and_flush_forwards(detached, &mut os, &state, &session).unwrap();
    while screen_rx.try_recv().is_ok() {}
    while plugin_rx.try_recv().is_ok() {}

    let mut config = Config::default();
    config.options.mouse_mode = Some(false);
    let changes = with_session_mut(&session, |session| {
        session
            .session_configuration
            .change_saved_config(config.clone())
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        changes.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![ClientId::NONE]
    );
    with_session_mut(&session, |session| {
        session.propagate_configuration_changes(changes, true)
    })
    .unwrap();
    assert!(screen_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::Reconfigure { client_id, .. } if client_id == ClientId::NONE
    )));
    assert!(plugin_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::Reconfigure { client_id, .. } if client_id == ClientId::NONE
    )));

    let unchanged = with_session_mut(&session, |session| {
        session.session_configuration.change_saved_config(config)
    })
    .unwrap()
    .unwrap();
    assert!(unchanged.is_empty(), "an unchanged config is no change");
}

#[test]
fn saved_reload_does_not_use_the_last_departing_client_as_thread_state() {
    for saved_shell in ["/bin/sh", "/bin/zsh"] {
        let (screen_tx, screen_rx) = channels::unbounded();
        let (plugin_tx, plugin_rx) = channels::unbounded();
        let (pty_tx, pty_rx) = channels::unbounded();
        let mut session = session_with(
            SenderWithContext::new(screen_tx),
            SenderWithContext::new(plugin_tx),
        );
        session.senders.to_pty = Some(SenderWithContext::new(pty_tx));
        let mut saved = Config::default();
        saved.options.default_shell = Some(saved_shell.into());
        session.session_configuration.set_saved_configuration(saved);
        for (id, shell) in [(1, "/bin/zsh"), (2, "/bin/bash")] {
            let client = ClientId::new(id);
            let mut runtime = Config::default();
            runtime.options.default_shell = Some(shell.into());
            session
                .session_configuration
                .set_client_runtime_configuration(client, runtime.clone());
            session.propagate_configuration_changes(vec![(client, runtime)], false);
        }
        for id in [2, 1] {
            session
                .session_configuration
                .remove_client(ClientId::new(id));
        }
        assert!(matches!(
            &session.default_shell,
            Some(TerminalAction::RunCommand(shell)) if shell.command == Path::new("/bin/bash")
        ));
        while screen_rx.try_recv().is_ok() {}
        while plugin_rx.try_recv().is_ok() {}
        while pty_rx.try_recv().is_ok() {}

        let mut reloaded = Config::default();
        reloaded.options.default_shell = Some("/bin/zsh".into());
        let changes = session
            .session_configuration
            .change_saved_config(reloaded.clone());
        assert_eq!(changes, vec![(ClientId::NONE, reloaded.clone())]);
        assert!(session
            .session_configuration
            .detached_runtime_config
            .is_none());
        session.propagate_configuration_changes(changes, true);

        let screen: Vec<_> = screen_rx.try_iter().map(|(message, _)| message).collect();
        assert!(matches!(
            screen.as_slice(),
            [ScreenInstruction::Reconfigure {
                client_id: ClientId::NONE,
                ..
            }]
        ));
        let plugin: Vec<_> = plugin_rx.try_iter().map(|(message, _)| message).collect();
        assert!(plugin.iter().any(|message| matches!(
            message,
            PluginInstruction::Reconfigure {
                client_id: ClientId::NONE,
                default_shell: Some(TerminalAction::RunCommand(shell)),
                ..
            } if shell.command == Path::new("/bin/zsh")
        )));
        let pty: Vec<_> = pty_rx.try_iter().map(|(message, _)| message).collect();
        assert!(matches!(
            pty.as_slice(),
            [PtyInstruction::Reconfigure {
                client_id: ClientId::NONE,
                ..
            }]
        ));
        assert!(matches!(
            &session.default_shell,
            Some(TerminalAction::RunCommand(shell)) if shell.command == Path::new("/bin/zsh")
        ));

        let unchanged = session.session_configuration.change_saved_config(reloaded);
        assert!(unchanged.is_empty());
        session.propagate_configuration_changes(unchanged, true);
        assert!(screen_rx.try_recv().is_err());
        assert!(plugin_rx.try_recv().is_err());
        assert!(pty_rx.try_recv().is_err());
    }
}

/// A connection can pick up per-client state before it identifies itself as a watcher.
#[test]
fn removing_a_watcher_forgets_its_state() {
    let (screen_tx, _screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    session.senders.sink_missing();
    let state = Arc::new(RwLock::new(SessionState::new()));
    let watcher = state.write().unwrap().new_client().unwrap();
    session
        .session_configuration
        .set_client_runtime_configuration(watcher, Config::default());
    session
        .current_input_modes
        .insert(watcher, InputMode::Locked);
    session.pending_mouse_updates.push((watcher, true));
    state.write().unwrap().convert_client_to_watcher(watcher);
    let session = Arc::new(RwLock::new(Some(session)));
    let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());

    remove_watcher_client(watcher, &mut os, &state, &session).unwrap();

    assert!(!state.read().unwrap().is_watcher(&watcher));
    with_session(&session, |session| {
        assert!(session.session_configuration.runtime_config.is_empty());
        assert!(session.current_input_modes.is_empty());
        assert!(session.pending_mouse_updates.is_empty());
    })
    .unwrap()
    .unwrap();
    assert!(plugin_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::RemoveClient(id) if id == watcher
    )));
}

#[test]
fn router_spawn_failure_retires_the_registered_client() {
    let state = Arc::new(RwLock::new(SessionState::new()));
    let client_id = state.write().unwrap().new_client().unwrap();
    let session = Arc::new(RwLock::new(None));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let connections = Arc::new(AtomicUsize::new(1));
    let slot = ConnectionSlot(connections.clone());
    let unstarted_router = move || drop(slot);
    // A failed Builder::spawn drops its closure before returning the error.
    drop(unstarted_router);
    router_spawn_failed(
        std::io::Error::from_raw_os_error(nix::libc::EAGAIN),
        client_id,
        &mut os,
        &state,
        &session,
    );
    assert_eq!(&*capture.removed_clients.lock(), &[client_id]);
    assert!(state.read().unwrap().client_ids().is_empty());
    assert_eq!(connections.load(Ordering::SeqCst), 0);
    assert_ne!(state.write().unwrap().new_client(), Some(client_id));
}

/// A detached session and the client attaching to it, set up as `AttachClient` leaves them before
/// the screen answers: the client already counts as interactive and has a configuration and mode.
struct AttachingClient {
    session: Arc<RwLock<Option<SessionMetaData>>>,
    state: Arc<RwLock<SessionState>>,
    client: ClientId,
    screen_rx: channels::Receiver<(ScreenInstruction, ErrorContext)>,
    plugin_rx: channels::Receiver<(PluginInstruction, ErrorContext)>,
}

fn detached_session_with_attaching_client() -> AttachingClient {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, plugin_rx) = channels::unbounded();
    let mut session = session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    );
    let state = Arc::new(RwLock::new(SessionState::new()));
    let attaching = {
        let mut state = state.write().unwrap();
        let attaching = state.new_client().unwrap();
        state.attach_interactive(attaching, true);
        attaching
    };
    session
        .session_configuration
        .set_client_runtime_configuration(attaching, Config::default());
    session
        .current_input_modes
        .insert(attaching, InputMode::Normal);
    AttachingClient {
        session: Arc::new(RwLock::new(Some(session))),
        state,
        client: attaching,
        screen_rx,
        plugin_rx,
    }
}

/// The screen can reject an attachment after `AttachClient` counted the client as interactive.
/// Removing it then left a detached session with no interactive client, and the server shut the
/// whole session down as if its last client had quit.
#[test]
fn a_rejected_attachment_to_a_detached_session_leaves_the_session_running() {
    let AttachingClient {
        session,
        state,
        client: attaching,
        screen_rx,
        plugin_rx,
    } = detached_session_with_attaching_client();
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());

    let ends_session = retire_departing_client(
        attaching,
        Departure::AttachFailed,
        &mut os,
        &state,
        &session,
    )
    .unwrap();

    assert!(!ends_session, "a rejected attachment ended the session");
    assert!(matches!(
        capture
            .server_to_client_messages
            .lock()
            .get(&attaching)
            .map(Vec::as_slice),
        Some([ServerToClientMsg::Exit {
            exit_reason: ExitReason::Error(_)
        }])
    ));
    assert_eq!(&*capture.removed_clients.lock(), &[attaching]);
    {
        let state = state.read().unwrap();
        assert!(!state.is_interactive(&attaching));
        assert!(!state.supports_session_requests(&attaching));
        assert!(state.client_ids().is_empty());
    }
    with_session(&session, |session| {
        assert!(!session.current_input_modes.contains_key(&attaching));
        assert!(session.session_configuration.runtime_config.is_empty());
    })
    .unwrap()
    .expect("the session is still there");
    assert!(screen_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        ScreenInstruction::RemoveClient(id) if id == attaching
    )));
    assert!(plugin_rx.try_iter().any(|(instruction, _)| matches!(
        instruction,
        PluginInstruction::RemoveClient(id) if id == attaching
    )));
}

#[test]
fn the_last_interactive_client_quitting_still_ends_the_session() {
    let AttachingClient {
        session,
        state,
        client,
        ..
    } = detached_session_with_attaching_client();
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());

    assert!(retire_departing_client(client, Departure::Quit, &mut os, &state, &session).unwrap());
    assert!(matches!(
        capture
            .server_to_client_messages
            .lock()
            .get(&client)
            .map(Vec::as_slice),
        Some([ServerToClientMsg::Exit {
            exit_reason: ExitReason::SessionEnded
        }])
    ));
}

/// A window closes the apps of a session that ended, so only the client that ends it may hear so.
#[test]
fn app_pane_windows_hear_of_an_end_only_when_the_session_ends() {
    for watches in [false, true] {
        let AttachingClient {
            session,
            state,
            client,
            ..
        } = detached_session_with_attaching_client();
        {
            let mut state = state.write().unwrap();
            if watches {
                state.convert_client_to_watcher(client);
            } else {
                let other = state.new_client().unwrap();
                state.attach_interactive(other, false);
            }
        }
        let capture = crate::capturing_os::CapturingOs::default();
        let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());

        assert!(
            !retire_departing_client(client, Departure::Quit, &mut os, &state, &session).unwrap()
        );
        assert!(matches!(
            capture
                .server_to_client_messages
                .lock()
                .get(&client)
                .map(Vec::as_slice),
            Some([ServerToClientMsg::Exit {
                exit_reason: ExitReason::Normal
            }])
        ));
    }
}

#[test]
fn a_rejected_attachment_leaves_other_attached_clients_alone() {
    let AttachingClient {
        session,
        state,
        client: attaching,
        ..
    } = detached_session_with_attaching_client();
    let attached = {
        let mut state = state.write().unwrap();
        let attached = state.new_client().unwrap();
        state.attach_interactive(attached, false);
        attached
    };
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());

    assert!(!retire_departing_client(
        attaching,
        Departure::AttachFailed,
        &mut os,
        &state,
        &session
    )
    .unwrap());
    assert!(state.read().unwrap().is_interactive(&attached));
    assert!(capture
        .server_to_client_messages
        .lock()
        .get(&attached)
        .is_none());
    assert_eq!(&*capture.removed_clients.lock(), &[attaching]);
}

#[test]
fn native_switch_retains_source_until_client_exits() {
    let AttachingClient {
        session,
        state,
        client,
        ..
    } = detached_session_with_attaching_client();
    state.write().unwrap().update_client_assets.insert(
        client,
        CliAssets {
            retains_source_on_switch: true,
            ..Default::default()
        },
    );
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let target = yinz_types::data::SessionConnection {
        name: Some("destination".into()),
        ..Default::default()
    };
    handoff_session_switch(client, target.clone(), &mut os, &state, &session).unwrap();
    assert!(matches!(
        capture.server_to_client_messages.lock().get(&client).unwrap().last(),
        Some(ServerToClientMsg::SwitchSession { connect_to_session }) if *connect_to_session == target
    ));
    assert!(state.read().unwrap().is_interactive(&client));
    assert!(capture.removed_clients.lock().is_empty());
    // The router translates ClientExited into normal attachment removal.
    remove_client_and_flush_forwards(client, &mut os, &state, &session).unwrap();
    assert!(!state.read().unwrap().is_interactive(&client));
    assert_eq!(&*capture.removed_clients.lock(), &[client]);

    let AttachingClient {
        session,
        state,
        client,
        ..
    } = detached_session_with_attaching_client();
    state.write().unwrap().update_client_assets.insert(
        client,
        CliAssets {
            retains_source_on_switch: true,
            ..Default::default()
        },
    );
    let capture = crate::capturing_os::CapturingOs {
        fail_client: Some(client),
        ..Default::default()
    };
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    handoff_session_switch(client, target, &mut os, &state, &session).unwrap();
    assert!(!state.read().unwrap().is_interactive(&client));
    assert_eq!(&*capture.removed_clients.lock(), &[client]);
}

#[test]
fn switching_to_the_current_session_after_a_rename_keeps_the_source() {
    let AttachingClient {
        session,
        state,
        client,
        ..
    } = detached_session_with_attaching_client();
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    let target = yinz_types::data::SessionConnection {
        name: Some("renamed".into()),
        ..Default::default()
    };
    state.read().unwrap().attachments.set("renamed".into());
    handoff_session_switch(client, target, &mut os, &state, &session).unwrap();
    assert!(capture.server_to_client_messages.lock().is_empty());
    assert!(state.read().unwrap().is_interactive(&client));
    assert!(capture.removed_clients.lock().is_empty());
}

#[test]
fn ordinary_switch_retires_source_on_handoff() {
    let AttachingClient {
        session,
        state,
        client,
        ..
    } = detached_session_with_attaching_client();
    state
        .write()
        .unwrap()
        .update_client_assets
        .insert(client, CliAssets::default());
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    handoff_session_switch(client, Default::default(), &mut os, &state, &session).unwrap();
    assert!(matches!(
        capture
            .server_to_client_messages
            .lock()
            .get(&client)
            .unwrap()
            .last(),
        Some(ServerToClientMsg::SwitchSession { .. })
    ));
    assert!(!state.read().unwrap().is_interactive(&client));
    assert_eq!(&*capture.removed_clients.lock(), &[client]);
}

#[test]
fn native_refusal_prefix_route() {
    let (screen_tx, screen_rx) = channels::unbounded();
    let (plugin_tx, _plugin_rx) = channels::unbounded();
    let data = Arc::new(RwLock::new(Some(session_with(
        SenderWithContext::new(screen_tx),
        SenderWithContext::new(plugin_tx),
    ))));
    let state = Arc::new(RwLock::new(SessionState::new()));
    let os = crate::capturing_os::CapturingOs::default();
    let now = std::time::Instant::now();
    let mut drains = HashMap::new();
    let (client, other) = {
        let mut s = state.write().unwrap();
        let c = s.new_client().unwrap();
        let o = s.new_client().unwrap();
        s.attach_interactive(c, true);
        s.attach_interactive(o, true);
        s.set_last_active_client(c);
        (c, o)
    };
    *os.refused.lock() = Some((client, 9, now));
    observe_native_refusal(client, &os, &state, &data, &mut drains).unwrap();
    observe_native_refusal(client, &os, &state, &data, &mut drains).unwrap();
    assert!(
        matches!(screen_rx.try_recv().unwrap().0,ScreenInstruction::SealNativePrefix(id,9) if id == client)
    );
    assert!(screen_rx.try_recv().is_err());
    // A plugin switch queued before refusal must leave this headless client able to ACK.
    let mut transport: Box<dyn ServerOsApi> = Box::new(os.clone());
    handoff_session_switch(client, Default::default(), &mut transport, &state, &data).unwrap();
    assert!(os.removed_clients.lock().is_empty());
    assert!(os.server_to_client_messages.lock().is_empty());
    assert!(screen_rx.try_recv().is_err());
    assert!(state.read().unwrap().clients.contains(&client));
    assert_eq!(state.read().unwrap().pick_forward_target(), Some(other));
    state.write().unwrap().remove_client(other);
    assert!(!state.read().unwrap().has_interactive_clients());
    let later = now + Duration::from_secs(29);
    *os.refused.lock() = Some((client, 8, later));
    observe_native_refusal(client, &os, &state, &data, &mut drains).unwrap();
    assert!(matches!(
        screen_rx.try_recv().unwrap().0,
        ScreenInstruction::SealNativePrefix(_, 8)
    ));
    assert_eq!(
        native_drain_deadline(&mut drains, &os, now + Duration::from_secs(31)),
        Some(later + Duration::from_secs(30))
    );
    assert_eq!(
        native_drain_deadline(&mut drains, &os, later + Duration::from_secs(30)),
        None
    );
    assert!(drains.is_empty());
    assert!(os.refused.lock().is_none());
}

/// The saved layout records the focus of the clients the screen knows, so the screen must hear
/// of the save before it hears that the last of them has gone.
#[test]
fn the_final_save_is_asked_for_before_the_last_client_is_removed() {
    for (departure, other_client, saves) in [
        (Departure::Quit, false, true),
        (Departure::Quit, true, false),
        (Departure::AttachFailed, false, false),
    ] {
        let AttachingClient {
            session,
            state,
            client,
            screen_rx,
            ..
        } = detached_session_with_attaching_client();
        with_session_mut(&session, |session| session.final_save.enabled = true).unwrap();
        if other_client {
            let mut state = state.write().unwrap();
            let other = state.new_client().unwrap();
            state.attach_interactive(other, true);
        }
        let mut os: Box<dyn ServerOsApi> = Box::new(crate::capturing_os::CapturingOs::default());
        let ends = retire_departing_client(client, departure, &mut os, &state, &session).unwrap();
        assert_eq!(ends, saves);
        let received: Vec<&'static str> = screen_rx
            .try_iter()
            .map(|(instruction, _)| (&instruction).into())
            .filter(|name| ["SaveEndingSession", "RemoveClient"].contains(name))
            .collect();
        let expected: &[_] = if saves {
            &["SaveEndingSession", "RemoveClient"]
        } else {
            &["RemoveClient"]
        };
        assert_eq!(received, expected);
    }
}

#[test]
fn only_clients_that_can_read_it_are_asked_for_pixel_mouse_motion() {
    use yinz_types::pointer::WantedMotion;
    let mut state = SessionState::new();
    let [able, older, gone] = [(); 3].map(|()| state.new_client().unwrap());
    state.interactive_clients.extend([able, older, gone]);
    state.set_pixel_motion_support(able, true);
    state.set_pixel_motion_support(older, false);
    state.set_pixel_motion_support(gone, true);
    state.remove_client(gone);
    assert_eq!(state.pixel_motion_clients, [able].into());
    let state = Arc::new(RwLock::new(state));
    let capture = crate::capturing_os::CapturingOs::default();
    let mut os: Box<dyn ServerOsApi> = Box::new(capture.clone());
    for client in [able, older, gone] {
        for wanted in [WantedMotion::Pixels, WantedMotion::PerCell] {
            publish_screen_output(
                ServerInstruction::SetPixelMotion(client, wanted),
                &mut os,
                &state,
                &Arc::new(RwLock::new(None)),
                &mut HashMap::new(),
            )
            .unwrap();
        }
    }
    assert_eq!(
        *capture.server_to_client_messages.lock(),
        HashMap::from([(
            able,
            [WantedMotion::Pixels, WantedMotion::PerCell]
                .map(ServerToClientMsg::SetPixelMotion)
                .to_vec()
        )])
    );
}
