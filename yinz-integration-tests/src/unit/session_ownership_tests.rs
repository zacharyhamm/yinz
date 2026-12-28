use super::*;
use crate::TERMINAL_SIZE;
use std::sync::Barrier;
use yinz_ipc::session_ownership::SessionOwnership;

#[test]
fn cli_quit_exits_with_an_event_subscriber_still_connected() {
    let mut session = crate::start_yinz();
    let _terminal = crate::claim_first_terminal_and_wait_for_prompt(&session);
    let events = session.stream_events(&["PaneUpdate"]);
    events.wait_for_event("PaneUpdate");

    // Quit has no CliAction variant; use the same CLI transport with its wire action.
    let (quit, _) = session.spawn_cli_client_with_actions(vec![Action::Quit], None, None);
    session.wait_for_exit();
    assert_eq!(quit.join().expect("quit CLI client panicked"), 0);
    assert!(!crate::test_env::paths()
        .socket_dir()
        .to_path_buf()
        .join(session.session_name())
        .exists());
}

#[test]
fn concurrent_creators_attach_without_reinitializing_panes() {
    test_env::init();
    let _slot = test_env::acquire_concurrency_slot();
    let session_name = test_env::unique_session_name();
    let cli_args = CliArgs {
        config: Some(test_env::write_config(
            &session_name,
            "pane_frame_style \"full\"",
        )),
        data_dir: Some(test_env::init().join("data")),
        ..Default::default()
    };
    let (config, _, options, _, _) = Setup::from_cli_args(&cli_args, &test_env::paths()).unwrap();
    let os = FakeServerOsApi::default();
    let barrier = Arc::new(Barrier::new(2));
    let (returned, returns) = mpsc::channel();
    let mut servers = Vec::new();
    let mut clients = Vec::new();
    for name in ["creator-alpha", "creator-beta"] {
        let server = Arc::new(Mutex::new(None));
        let os = os.clone();
        let server_thread = server.clone();
        let barrier = barrier.clone();
        let returned = returned.clone();
        // Both clients have selected New, but neither server can claim the name yet.
        let spawner = Box::new(move |path| {
            barrier.wait();
            let thread = std::thread::spawn(move || {
                yinz_server::start_server_impl(test_env::paths(), None, Box::new(os), path, false);
                returned.send(()).unwrap();
            });
            *server_thread.lock().unwrap() = Some(thread);
        });
        let (client_os, handle) = FakeClientOsApi::new(TERMINAL_SIZE, Some(spawner));
        let thread = spawn_client_thread(
            client_os,
            cli_args.clone(),
            config.clone(),
            options.clone(),
            ClientInfo::New(
                session_name.clone().into(),
                Some(LayoutInfo::Stringified(format!(
                    "layout {{ pane name=\"{name}\"; }}"
                ))),
                None,
            ),
            None,
        );
        clients.push(TestClient {
            fake_client_handle: handle,
            thread: Some(thread),
        });
        servers.push(server);
    }
    // The losing server returns before any session is shut down.
    returns.recv_timeout(crate::default_timeout()).unwrap();
    let terminal_id = os
        .shared_ptys
        .wait_for("first creator's pane", |ptys| ptys.spawn_queue.pop_front());
    let terminal = FakePtyHandle {
        terminal_id,
        shared_ptys: os.shared_ptys.clone(),
    };
    terminal.output(b"ownership-marker\r\n");
    let mut initialized_layout = None;
    for client in &clients {
        let grid = client.wait_until("both creators share the initialized pane", |grid| {
            grid.contains("ownership-marker")
                && (grid.contains("creator-alpha") || grid.contains("creator-beta"))
        });
        let alpha = grid.contains("creator-alpha");
        assert_ne!(alpha, grid.contains("creator-beta"));
        if let Some(first) = initialized_layout {
            assert_eq!(
                first, alpha,
                "both clients must see the first creation layout"
            );
        }
        initialized_layout = Some(alpha);
    }
    assert!(
        returns.try_recv().is_err(),
        "the winning server must still be running"
    );
    assert!(os.shared_ptys.read(|ptys| ptys.spawn_queue.is_empty()));
    assert_eq!(os.shared_ptys.read(|ptys| ptys.fake_pty_states.len()), 1);
    let socket = crate::test_env::paths()
        .socket_dir()
        .to_path_buf()
        .join(&session_name);
    assert!(SessionOwnership::acquire(&socket).unwrap().is_none());

    let (client_os, handle) = FakeClientOsApi::new(TERMINAL_SIZE, None);
    let thread = spawn_client_thread(
        client_os,
        cli_args,
        config,
        options.clone(),
        ClientInfo::Attach(session_name.into(), options),
        None,
    );
    let reconnect = TestClient {
        fake_client_handle: handle,
        thread: Some(thread),
    };
    reconnect.wait_until("reconnect sees the original pane contents", |grid| {
        grid.contains("ownership-marker")
    });
    reconnect.send_stdin(b"same-pane;");
    terminal.wait_for_stdin("reconnect reaches the original terminal", |bytes| {
        bytes.ends_with(b"same-pane;")
    });
    assert_eq!(
        os.shared_ptys
            .read(|ptys| ptys.fake_pty_states.keys().copied().collect::<Vec<_>>()),
        vec![terminal_id]
    );
    clients[0].fake_client_handle.kill_session();
    for client in &mut clients {
        client.join();
    }
    let mut reconnect = reconnect;
    reconnect.join();
    for server in servers {
        join_server_thread_with_timeout(server.lock().unwrap().take().unwrap()).unwrap();
    }
    assert!(!socket.exists());
    assert!(SessionOwnership::acquire(&socket).unwrap().is_some());
    test_env::assert_no_background_panics();
}

#[test]
fn ansi_force_template_preserves_saved_holds() {
    test_env::init();
    let _slot = test_env::acquire_concurrency_slot();
    let name = test_env::unique_session_name();
    let paths = test_env::paths();
    let logical = paths.session_layout_cache_file(&name.clone().into());
    yinz_runtime::session_checkpoint::write_checkpoint(
        logical.parent().unwrap(),
        "",
        &(
            "layout { pane command=\"/usr/bin/true\" start_suspended=true; }".into(),
            Default::default(),
        ),
    )
    .unwrap();
    let cli = CliArgs {
        config: Some(test_env::write_config(
            &name,
            "load_plugins clear-defaults=true",
        )),
        data_dir: Some(test_env::init().join("data")),
        ..Default::default()
    };
    let (config, _, options, _, _) = Setup::from_cli_args(&cli, &paths).unwrap();
    let os = FakeServerOsApi::default();
    let server = Arc::new(Mutex::new(None));
    let spawner = in_process_server_spawner(os.clone(), &server, None);
    let (client_os, handle) = FakeClientOsApi::new(TERMINAL_SIZE, Some(spawner));
    let thread = spawn_client_thread(
        client_os,
        cli,
        config,
        options,
        ClientInfo::Resurrect(name.into(), logical, true, None),
        None,
    );
    let mut client = TestClient {
        fake_client_handle: handle,
        thread: Some(thread),
    };
    client.wait_until("saved held pane", |grid| grid.contains("Waiting to run"));
    assert!(os.shared_ptys.read(|ptys| ptys.spawn_queue.is_empty()));
    client.send_stdin(b"\r");
    let id = os
        .shared_ptys
        .wait_for("released held pane", |ptys| ptys.spawn_queue.pop_front());
    let terminal = FakePtyHandle {
        terminal_id: id,
        shared_ptys: os.shared_ptys.clone(),
    };
    terminal.output(b"released-marker\r\n");
    client.wait_until("released command output", |grid| {
        grid.contains("released-marker")
    });
    assert!(os.shared_ptys.read(|ptys| ptys.spawn_queue.is_empty()));
    client.fake_client_handle.kill_session();
    client.join();
    join_server_thread_with_timeout(server.lock().unwrap().take().unwrap()).unwrap();
}
