use super::*;
use crate::window::picker::Picker;
use yinz_cli::session_picker::{Destination, PickerRow, PickerState};
use yinz_cli::sessions::SessionListing;
use yinz_client::remote_sessions::Discovered;
use yinz_client::session_discovery::Discovery;
use yinz_types::input::native_terminal::RemoteTransport;

/// Hooks of a window that must reach no host and get no signal.
pub(super) const HOOKS: crate::RemoteHooks = crate::RemoteHooks {
    reattach: |_, _, _| panic!("unexpected SSH connection"),
    prepare: |_, _, _, _, _, _| panic!("unexpected SSH connection"),
    exit: crate::RemoteExit {
        publish: |_| panic!("unexpected signal"),
        terminate: |_| panic!("unexpected exit"),
    },
};

fn row(host: &str, name: &str) -> PickerRow {
    PickerRow {
        label: format!("{host} / {name}"),
        destination: Some(if host == "Local" {
            Destination::Local(name.into())
        } else {
            Destination::Remote {
                host: host.into(),
                name: name.into(),
            }
        }),
        listing: SessionListing::Running,
        age: Duration::ZERO,
        current: false,
        status: None,
    }
}

fn picker_app() -> App {
    let mut app = switch_app(CliArgs::default());
    app.args.session_name = None;
    app.connection_geometry.received_frame = false;
    app.attachment = Some(Arc::new(crate::remote::Attachment::default()));
    app.hooks = Some(HOOKS);
    app.settings.opacity = Some(0.8);
    app.settings.background_image = Some("/local.png".into());
    app.settings.remote_background_images = Some([("box".into(), "/box.png".into())].into());
    app
}

#[test]
fn remote_choices_filter_resize_and_cancel_without_connecting() {
    let mut app = picker_app();
    app.opts.remote = Some("box".into());
    let (tx, results) = mpsc::channel();
    let mut blocked = row("box", "stuck");
    blocked.listing = SessionListing::Unresponsive;
    tx.send(Ok(Discovered::Choose(vec![
        row("box", "one"),
        row("box", "two"),
        blocked,
    ])))
    .unwrap();
    app.picker = Some(Picker::Loading {
        host: "box".into(),
        notice: String::new(),
        results,
        deadline: Instant::now(),
    });
    assert_eq!(app.background_image(), Some("/box.png"));
    app.remote_wake(|| panic!("expected a picker"));
    assert_eq!(app.background_image(), Some("/box.png"));
    assert!(!app.first_frame_overdue(Instant::now() + Duration::from_secs(120)));
    for size in [(768, 384), (240, 90)] {
        assert!(!app.switch_overlay(size, (0, 0)).unwrap().rects.is_empty());
    }
    for key in [Key::Character("w".into()), Key::Named(NamedKey::Tab)] {
        app.picker_key(&key, || panic!("unexpected exit")).unwrap();
    }
    let Some(Picker::Choosing { state, .. }) = &app.picker else {
        panic!("missing picker")
    };
    assert_eq!(state.input(), "box / two");
    for _ in 0..state.input().len() {
        app.picker_key(&Key::Named(NamedKey::Backspace), || {
            panic!("unexpected exit")
        })
        .unwrap();
    }
    for key in [NamedKey::End, NamedKey::Enter] {
        app.picker_key(&Key::Named(key), || panic!("unexpected exit"))
            .unwrap();
    }
    assert!(app.picker.is_some() && app.sender.is_none());
    let mut exited = false;
    app.picker_key(&Key::Named(NamedKey::Escape), || exited = true)
        .unwrap();
    assert!(exited && app.connecting.is_none());
}

#[test]
fn picker_filters_complete_key_and_ime_text_without_executing_controls() {
    use winit::event::Ime;
    let mut app = picker_app();
    app.picker = Some(Picker::Choosing {
        state: PickerState::new(vec![row("box", "one"), row("box", "café東京")], "attach"),
        mixed: None,
    });
    app.picker_key(&Key::Character("café".into()), || panic!())
        .unwrap();
    app.event(
        WindowEvent::Ime(Ime::Preedit("とう".into(), None)),
        || panic!(),
    )
    .unwrap();
    app.event(
        WindowEvent::Ime(Ime::Commit("東\n京\r".into())),
        || panic!(),
    )
    .unwrap();
    let Some(Picker::Choosing { state, .. }) = &app.picker else {
        panic!("missing picker")
    };
    assert_eq!(state.input(), "café東京");
    assert_eq!(state.visible_names(), ["box / café東京"]);
}

#[test]
fn closing_local_connection_joins_pending_discovery() {
    use yinz_test_support::{default_timeout, Watched};
    let mut app = picker_app();
    let local = vec![row("Local", "work")];
    let release = Watched::new(false);
    let gate = release.clone();
    let (tx, rx) = mpsc::channel();
    let discovery = Discovery::start_with(vec!["box".into()], move |_, _| {
        tx.send("started").unwrap();
        gate.wait_until("window close", default_timeout(), |ready| {
            ready.then_some(())
        });
        tx.send("finished").unwrap();
        Ok(vec![])
    });
    app.picker = Some(Picker::Choosing {
        state: PickerState::new(discovery.rows(&local), "attach"),
        mixed: Some((discovery, local)),
    });
    assert_eq!(rx.recv_timeout(default_timeout()), Ok("started"));
    app.picker_key(&Key::Named(NamedKey::Enter), || panic!())
        .unwrap();
    app.event(WindowEvent::CloseRequested, || {}).unwrap();
    *release.lock() = true;
    let worker = app.picker_worker.take().expect("local connection worker");
    app.finish_remote(&app.attachment.clone().unwrap(), Some(worker));
    assert_eq!(rx.try_recv(), Ok("finished"));
    assert_eq!(app.cancelled, Some(yinz_client::INTERRUPTED_EXIT_STATUS));
}

#[test]
fn pending_local_connection_can_redraw_and_close_before_a_late_wake() {
    let mut app = picker_app();
    let (tx, results) = mpsc::channel();
    app.picker = Some(Picker::ConnectingLocal(results));
    app.remote_wake(|| panic!("stale discovery wake"));
    assert!(!app.first_frame_overdue(Instant::now() + Duration::from_secs(120)));
    assert!(!app
        .switch_overlay((768, 384), (0, 0))
        .unwrap()
        .rects
        .is_empty());
    let mut exited = false;
    app.event(WindowEvent::CloseRequested, || exited = true)
        .unwrap();
    assert!(exited);
    tx.send(Err(anyhow!("late local error"))).unwrap();
    app.remote_wake(|| {});
    assert_eq!(app.cancelled, Some(yinz_client::INTERRUPTED_EXIT_STATUS));
    assert!(app.sender.is_none() && app.error.is_none() && app.startup_error.is_none());
}

#[test]
fn mixed_discovery_keeps_the_selected_local_session_and_enter_attaches() {
    use interprocess::os::unix::uds_local_socket::Stream;
    use winit::keyboard::KeyCode;
    use yinz_types::data::BareKey;
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let mut app = picker_app();
    app.paths = Arc::new(
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap(),
    );
    std::fs::create_dir_all(app.paths.socket_dir()).unwrap();
    let listener =
        std::os::unix::net::UnixListener::bind(app.paths.socket_dir().join("work")).unwrap();
    let local = vec![row("Local", "one"), row("Local", "work")];
    let (tx, rx) = mpsc::channel();
    let discovery = Discovery::start_notifying(
        vec!["box".into()],
        |host, _| Ok(vec![row(host, "work")]),
        move || tx.send(()).unwrap(),
    );
    app.picker = Some(Picker::Choosing {
        state: PickerState::new(discovery.rows(&local), "attach"),
        mixed: Some((discovery, local)),
    });
    app.picker_key(&Key::Named(NamedKey::ArrowDown), || {
        panic!("unexpected exit")
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    app.remote_wake(|| panic!("unexpected exit"));
    assert_eq!(app.background_image(), Some("/local.png"));
    let Some(Picker::Choosing { state, .. }) = &app.picker else {
        panic!("missing picker")
    };
    assert_eq!(
        state.visible_names(),
        ["Local / one", "Local / work", "box / work"]
    );
    let (wake, wakes) = mpsc::channel();
    app.wake_reader = Arc::new(move |id| wake.send(id).is_ok());
    let physical = PhysicalKey::Code(KeyCode::Enter);
    let press = keyboard::Press::new(Key::Named(NamedKey::Enter), ModifiersState::empty());
    let enter = |app: &mut App, state, repeat| {
        app.dispatch_key(physical, state, false, repeat, &press, Instant::now())
            .unwrap();
    };
    enter(&mut app, ElementState::Pressed, false);
    assert!(matches!(app.picker, Some(Picker::ConnectingLocal(_))));
    assert_eq!(app.background_image(), Some("/local.png"));
    assert!(app.sender.is_none());
    app.event(WindowEvent::Focused(false), || panic!()).unwrap();
    assert_eq!(
        wakes.recv_timeout(yinz_test_support::default_timeout()),
        Ok(REMOTE_WAKE)
    );
    let installed = Instant::now();
    app.remote_wake(|| panic!("unexpected exit"));
    assert!(app.picker.is_none() && app.sender.is_some() && app.updates.is_some());
    assert!(app.connection_geometry.first_frame_deadline >= installed + FIRST_FRAME_TIMEOUT);
    assert_eq!(app.args.session_name.as_deref(), Some("work"));
    let (socket, _) = listener.accept().unwrap();
    let mut peer = yinz_ipc::ipc::IpcReceiverWithContext::<ClientToServerMsg>::new(
        Stream::from(socket).into(),
    );
    peer.set_recv_timeout(Some(yinz_test_support::default_timeout()))
        .unwrap();
    assert!(peer.recv_client_msg().msg().is_some(), "opening handshake");
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((
            ClientToServerMsg::HostTerminalFocusChanged { focused: false },
            _
        ))
    ));
    app.connection_geometry.received_frame = true;
    assert!(app.pane_ready());
    enter(&mut app, ElementState::Pressed, true);
    assert!(app.overlay_consumed_keys.contains(&physical));
    enter(&mut app, ElementState::Released, false);
    assert!(!app.overlay_consumed_keys.contains(&physical));
    enter(&mut app, ElementState::Pressed, false);
    drop(app);
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::Key { key, .. }, _)) if key.bare_key == BareKey::Enter
    ));
    assert!(matches!(
        peer.recv_client_msg().msg(),
        Some((ClientToServerMsg::ClientExited, _))
    ));
}

/// A stub `ssh` in `root` that lists the running sessions `names`, logs each call to
/// `root/calls`, and refuses everything but discovery.
fn listing_ssh(root: &std::path::Path, names: &[&str]) {
    use yinz_runtime::consts::{CLIENT_SERVER_CONTRACT_VERSION, REMOTE_BOOTSTRAP_VERSION, VERSION};
    let sessions: Vec<_> = names
        .iter()
        .map(|name| (name, Duration::ZERO, SessionListing::Running))
        .collect();
    let response = serde_json::json!({
        "yinz_version": VERSION,
        "contract_version": CLIENT_SERVER_CONTRACT_VERSION,
        "bootstrap_version": REMOTE_BOOTSTRAP_VERSION,
        "sessions": sessions,
    });
    yinz_test_support::write_warm_script(
        &root.join("ssh"),
        &format!(
            r#"
echo "$*" >> "$PATH/calls"
case "$*" in
  *"'remote-sessions'"*) echo '{response}' ;;
  *) exit 1 ;;
esac"#
        ),
    );
}

fn path_env(root: &std::path::Path) -> yinz_types::envs::EnvironmentVariables {
    yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), root.to_str().unwrap().into())].into(),
    )
}

/// The value the window captured for its recovery and restart record.
fn captured(app: &App) -> crate::RemoteSettings {
    app.remote_updates.as_ref().unwrap().get().unwrap().clone()
}

/// Hooks to "box" that check the first connection and the reattachment get the quic transport the
/// window configured. The connection then uses the stub `ssh` alone.
const QUIC_HOOKS: crate::RemoteHooks = crate::RemoteHooks {
    reattach: |_, host, settings| {
        assert_eq!(host, "box");
        assert_eq!(settings.transport, RemoteTransport::Quic);
        assert_eq!(settings.quic_keep_alive_ms.millis(), 1250);
        assert_ne!(settings.env, Default::default());
        Arc::new(|_, _, _| panic!("unexpected retry"))
    },
    prepare: |paths, host, target, settings, deadline, cancelled| {
        assert_eq!(host, "box");
        assert_eq!(settings.transport, RemoteTransport::Quic);
        assert_eq!(settings.quic_keep_alive_ms.millis(), 1250);
        yinz_client::remote_sessions::prepare_remote(
            paths.socket_dir(),
            host,
            target,
            None,
            &settings.env,
            deadline,
            cancelled,
        )
    },
    ..HOOKS
};

#[test]
fn explicit_host_discovers_once_and_bootstraps_only_the_chosen_target() {
    use yinz_test_support::default_timeout;

    for (names, expected) in [
        (vec![], "'--new'"),
        (vec!["one"], "'--' 'one'"),
        (vec!["one", "two"], "'--' 'two'"),
    ] {
        let root = tempfile::tempdir().unwrap();
        listing_ssh(root.path(), &names);
        let mut app = picker_app();
        app.opts.remote = Some("box".into());
        app.hooks = Some(QUIC_HOOKS);
        app.inventory_env = Arc::new(path_env(root.path()));
        app.settings.remote_transport = Some(RemoteTransport::Quic);
        app.settings.quic_keep_alive_ms = Some("1250".parse().unwrap());
        let (tx, rx) = mpsc::channel();
        app.wake_reader = Arc::new(move |id| tx.send(id).is_ok());
        app.start_picker(vec![]).unwrap();
        assert_eq!(rx.recv_timeout(default_timeout()), Ok(REMOTE_WAKE));
        app.remote_wake(|| panic!("discovery failed"));
        if names.len() > 1 {
            assert!(app.connecting.is_none());
            for key in [NamedKey::ArrowDown, NamedKey::Enter] {
                app.picker_key(&Key::Named(key), || panic!("unexpected exit"))
                    .unwrap();
            }
        }
        assert!(app.connecting.is_some() && app.remote_participation().participant());
        assert_eq!(
            captured(&app),
            crate::RemoteSettings {
                env: path_env(root.path()),
                transport: RemoteTransport::Quic,
                quic_keep_alive_ms: "1250".parse().unwrap(),
            }
        );
        assert_eq!(rx.recv_timeout(default_timeout()), Ok(REMOTE_WAKE));
        let calls = std::fs::read_to_string(root.path().join("calls")).unwrap();
        assert_eq!(calls.lines().count(), 2, "{calls}");
        assert!(calls.trim_end().ends_with(expected), "{calls}");
        let worker = app.picker_worker.take();
        app.finish_remote(&app.attachment.clone().unwrap(), worker);
    }
}

/// A reload replaces the settings a later pick reads, but not what an attached window captured.
#[test]
fn remote_transport_reload_keeps_the_attached_windows_capture() {
    use yinz_test_support::default_timeout;

    let root = tempfile::tempdir().unwrap();
    listing_ssh(root.path(), &["one"]);
    let config = root.path().join("config.kdl");
    let write = |path: &std::path::Path, transport: &str, ms: u16| {
        std::fs::write(
            &config,
            format!(
                "env {{ PATH {:?}; }}\nterminal {{ system_fonts false; remote_transport {transport:?}; quic_keep_alive_ms {ms}; }}",
                path.to_str().unwrap()
            ),
        )
        .unwrap();
    };
    let mut app = picker_app();
    app.hooks = Some(QUIC_HOOKS);
    app.opts.config = Some(config.clone());
    app.opts.config_dir = Some(root.path().to_owned());
    app.opts.remote = Some("box".into());
    // The session end the reload message arrives from.
    let (sender, _peer) = switch_peer();
    app.sender = Some(sender);
    let reload = |app: &mut App| {
        app.handle_message(ServerToClientMsg::ConfigFileUpdated, || panic!())
            .unwrap();
    };
    write(root.path(), "quic", 1250);
    reload(&mut app);
    let (tx, rx) = mpsc::channel();
    app.wake_reader = Arc::new(move |id| tx.send(id).is_ok());
    app.start_picker(vec![]).unwrap();
    assert_eq!(rx.recv_timeout(default_timeout()), Ok(REMOTE_WAKE));
    app.remote_wake(|| panic!("discovery failed"));
    let launched = crate::RemoteSettings {
        env: path_env(root.path()),
        transport: RemoteTransport::Quic,
        quic_keep_alive_ms: "1250".parse().unwrap(),
    };
    assert_eq!(captured(&app), launched);

    let edited = root.path().join("edited");
    write(&edited, "ssh", 5000);
    reload(&mut app);
    // The window read the edited file, and still keeps what it connected with.
    assert_eq!(app.settings.remote_transport, Some(RemoteTransport::Ssh));
    assert_eq!(*app.inventory_env, path_env(&edited));
    assert_eq!(captured(&app), launched);
    app.endpoint = session::Endpoint::Forwarded(Some("box".into()));
    let target = app.remote_target().unwrap().unwrap();
    assert_eq!(target.transport, RemoteTransport::Quic);
    assert_eq!(target.env, launched.env);
    assert_eq!(target.quic_keep_alive_ms, launched.quic_keep_alive_ms);

    let worker = app.picker_worker.take();
    app.finish_remote(&app.attachment.clone().unwrap(), worker);
}
