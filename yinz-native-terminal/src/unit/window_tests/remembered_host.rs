//! A window saves its SSH host for the session lists once it has presented a session frame.
use super::*;
use crate::prepared_tests::{stub_ssh, Fixture, Mode};
use crate::window::local_entry_test::route;
use mpsc::{RecvTimeoutError, TryRecvError};
use yinz_types::session_destination::Destination;

/// What the session lists read.
fn hosts(paths: &yinz_runtime::RuntimePaths) -> Vec<String> {
    yinz_client::session_discovery::remembered_hosts(paths, &Destination::Local)
}

/// Wait until the write this window started has ended.
fn wait_for_write(app: &App) {
    let write = app.host_saves.get("host").expect("no write was started");
    assert_eq!(
        write.recv_timeout(yinz_test_support::default_timeout()),
        Err(RecvTimeoutError::Disconnected),
        "the write did not end"
    );
}

/// Hold the host list's lock, as another process saving a host does, until the file drops.
fn lock_hosts(paths: &yinz_runtime::RuntimePaths) -> std::fs::File {
    std::fs::create_dir_all(paths.cache_dir()).unwrap();
    let lock = std::fs::File::create(paths.cache_dir().join(".remote-hosts.lock")).unwrap();
    lock.lock().unwrap();
    lock
}

/// A window on `endpoint` that has received a frame and not presented it, with its peer.
fn attached(
    paths: &Arc<yinz_runtime::RuntimePaths>,
    endpoint: session::Endpoint,
) -> (
    App,
    yinz_ipc::ipc::IpcReceiverWithContext<ClientToServerMsg>,
) {
    let mut app = switch_app(CliArgs::default());
    app.paths = paths.clone();
    app.endpoint = endpoint;
    let (sender, peer) = switch_peer();
    app.sender = Some(sender);
    (app, peer)
}

fn named_forward() -> session::Endpoint {
    session::Endpoint::Forwarded(Some("host".into()))
}

fn present(app: &mut App) {
    app.frame_presented(Instant::now(), false, None).unwrap();
}

#[test]
fn a_remote_window_remembers_its_host_once_its_frame_is_presented() {
    const TEST: &str = "window::tests::remembered_host::a_remote_window_remembers_its_host_once_its_frame_is_presented";
    if stub_ssh() {
        return;
    }
    let (_root, paths) = own_paths();
    let (mut window, _) =
        RemoteWindow::attach_configured(TEST, true, &Replacements::default(), |app| {
            app.paths = paths.clone();
            app.splash = splash::Splash::configured(&Config::default(), &Options::default());
            app.awaiting_live_presentation = true;
        });
    assert!(window.app.connection_geometry.received_frame);
    assert!(window.app.host_saves.is_empty(), "saved on receipt");
    window
        .app
        .frame_presented(Instant::now(), true, None)
        .unwrap();
    assert!(window.app.host_saves.is_empty(), "saved on the splash");
    assert!(hosts(&paths).is_empty());

    window.app.splash = None;
    present(&mut window.app);
    wait_for_write(&window.app);
    assert_eq!(hosts(&paths), ["host"]);

    let worker = window.worker.take();
    window.app.finish_remote(&window.attachment, worker);
    assert!(
        window.app.host_saves.is_empty(),
        "the closing window did not wait for its write"
    );
    assert_eq!(hosts(&paths), ["host"]);
}

#[test]
fn a_connection_that_fails_before_it_is_presented_remembers_nothing() {
    const TEST: &str = "window::tests::remembered_host::a_connection_that_fails_before_it_is_presented_remembers_nothing";
    if stub_ssh() {
        return;
    }
    let (_root, paths) = own_paths();
    let (mut app, attachment, worker, wakes) =
        connecting_app(true, Box::new(|_, _| Err(anyhow!("Permission denied"))));
    app.paths = paths.clone();
    assert_eq!(
        wakes.recv_timeout(yinz_test_support::default_timeout()),
        Ok(REMOTE_WAKE)
    );
    app.remote_wake(|| panic!("the error window stays open"));
    assert!(app.startup_error.is_some());
    let notice = app.switch_overlay((768, 384), (0, 0));
    assert!(notice.is_some());
    app.frame_presented(Instant::now(), false, notice.as_ref())
        .unwrap();
    assert!(app.host_saves.is_empty(), "saved a failed connection");
    app.finish_remote(&attachment, Some(worker));

    // A frame arrives, and the forward is lost before the window presents it.
    let replacements = Replacements::default();
    let (mut window, _) = RemoteWindow::attach_configured(TEST, true, &replacements, |app| {
        app.paths = paths.clone();
    });
    window.lose();
    let notice = window.overlay();
    assert!(notice.is_some());
    window
        .app
        .frame_presented(Instant::now(), false, notice.as_ref())
        .unwrap();
    assert!(window.app.connection_geometry.received_frame);
    assert!(window.app.host_saves.is_empty(), "saved a lost frame");

    let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
    replacements.push(Ok(prepared));
    window.tick(Instant::now());
    let mut peer = RemotePeer::new(replacement.accept_peer());
    peer.opened(&window.app.paints);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    window.pump("the replacement's offer", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
    });
    peer.select();
    peer.send(destination_frame());
    window.pump("the replacement's adoption", |app| !app.recovering());
    assert!(window.app.host_saves.is_empty(), "saved on adoption");
    assert!(hosts(&paths).is_empty());
    present(&mut window.app);
    wait_for_write(&window.app);
    assert_eq!(hosts(&paths), ["host"]);
    window.finish();
}

#[test]
fn only_an_unbounded_window_on_a_named_host_remembers_it() {
    let (_root, paths) = own_paths();
    let label = session::Endpoint::Forwarded(Some("build host".into()));
    let unchanged: fn(&mut App) = |_| {};
    let limited: fn(&mut App) = |app| app.args.duration_secs = Some(60);
    let waiting: fn(&mut App) = |app| app.connection_geometry.received_frame = false;
    let detached: fn(&mut App) = |app| app.sender = None;
    for (window, endpoint, change) in [
        ("local", session::Endpoint::Local, unchanged),
        (
            "unnamed forward",
            session::Endpoint::Forwarded(None),
            unchanged,
        ),
        ("free-text label", label, unchanged),
        ("duration limit", named_forward(), limited),
        ("no frame yet", named_forward(), waiting),
        ("no attachment", named_forward(), detached),
    ] {
        let (mut app, _peer) = attached(&paths, endpoint);
        change(&mut app);
        present(&mut app);
        assert!(app.host_saves.is_empty(), "{window}");
    }
    assert!(hosts(&paths).is_empty());

    // The same window with nothing changed does save its host.
    let (mut app, _peer) = attached(&paths, named_forward());
    present(&mut app);
    wait_for_write(&app);
    assert_eq!(hosts(&paths), ["host"]);
}

#[test]
fn a_locked_host_list_blocks_neither_the_window_nor_its_close() {
    let (_root, paths) = own_paths();
    let lock = lock_hosts(&paths);
    let (mut app, _peer) = attached(&paths, named_forward());
    // On the window thread, the write would hang here.
    present(&mut app);
    let write = app.host_saves.get("host").unwrap();
    assert_eq!(write.try_recv(), Err(TryRecvError::Empty));

    // Switching while the first write is blocked must still start the second save.
    app.endpoint = session::Endpoint::Forwarded(Some("other".into()));
    present(&mut app);
    assert_eq!(app.host_saves["other"].try_recv(), Err(TryRecvError::Empty));

    let closing = Instant::now();
    let warnings = logged_during(log::Level::Warn, || app.finish_remembering_host());
    assert!(closing.elapsed() >= REMEMBER_HOST_LIMIT);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(app.host_saves.is_empty());
    assert!(hosts(&paths).is_empty());

    // The window stopped listening to its worker, so the list itself shows the write.
    drop(lock);
    let limit = Instant::now() + yinz_test_support::default_timeout();
    while hosts(&paths) != ["host", "other"] {
        assert!(Instant::now() < limit, "the released write saved no host");
        std::thread::park_timeout(Duration::from_millis(1));
    }
}

#[test]
fn a_failed_write_is_logged_once_and_changes_nothing_else() {
    let (_root, paths) = own_paths();
    let list = paths.cache_dir().join("remote-hosts.json");
    std::fs::create_dir_all(paths.cache_dir()).unwrap();
    std::fs::write(&list, "broken").unwrap();
    let (mut app, _peer) = attached(&paths, named_forward());
    present(&mut app);
    wait_for_write(&app);

    // A second write would wait for this lock.
    let lock = lock_hosts(&paths);
    present(&mut app);
    let write = app.host_saves.get("host").unwrap();
    assert_eq!(write.try_recv(), Err(TryRecvError::Disconnected));
    drop(lock);
    assert!(app.sender.is_some() && app.pane_ready());
    assert!(app.error.is_none() && app.startup_error.is_none() && !app.exit_requested);
    assert_eq!(std::fs::read_to_string(&list).unwrap(), "broken");

    // What the worker logged, on a thread whose log the test can read.
    let errors = errors_logged_during(|| save_host(paths.cache_dir(), "host"));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("remember the SSH host host")
            && errors[0].contains("decode remembered SSH hosts"),
        "{errors:?}"
    );
}

/// Every entry that can show a remote session waits for the save, not only winit's `exiting`. The
/// driver releases nothing, and a locked list cannot be saved early.
#[test]
fn every_remote_route_waits_for_its_host_to_be_saved() {
    type Launch = fn(Arc<yinz_runtime::RuntimePaths>) -> Result<()>;
    if yinz_test_support::reexec_test() {
        return;
    }
    let remote: Launch = |paths| remote_switch::launch_remote(paths).map(drop);
    let picker: Launch = |paths| remote_switch::launch_picker(paths).map(drop);
    let successor: Launch = |paths| {
        let mut state = route::resume_state();
        state.grant = None;
        state.remote = Some(crate::resume::RemoteResumeTarget::new(
            "host".into(),
            Default::default(),
        ));
        let records = tempfile::tempdir().unwrap();
        let bound = route::bound_route(records.path(), &state);
        crate::admit_native_input_with(paths, bound.input, route::HOOKS).map(drop)
    };
    for (name, launch) in [
        ("remote", remote),
        ("picker", picker),
        ("successor", successor),
    ] {
        let (_root, paths) = own_paths();
        let lock = lock_hosts(&paths);
        let (report, reported) = mpsc::channel();
        let warnings = logged_during(log::Level::Warn, || {
            route::enter(
                || launch(paths.clone()),
                move |app, _| {
                    let (sender, peer) = switch_peer();
                    app.sender = Some(sender);
                    app.endpoint = named_forward();
                    app.connection_geometry.received_frame = true;
                    present(app);
                    let write = app.host_saves.get("host").expect("no save was started");
                    assert_eq!(write.try_recv(), Err(TryRecvError::Empty));
                    report.send((peer, Instant::now())).unwrap();
                },
            )
            .unwrap();
        });
        let (_peer, returned) = reported.try_recv().unwrap();
        let waited = returned.elapsed();
        let unsaved = warnings
            .iter()
            .filter(|line| line.contains("closing before the SSH host was saved"))
            .count();
        assert_eq!(unsaved, 1, "{name}: {warnings:?}");
        assert!(waited >= REMEMBER_HOST_LIMIT, "{name}: {waited:?}");
        assert!(hosts(&paths).is_empty(), "{name}");

        drop(lock);
        let limit = Instant::now() + yinz_test_support::default_timeout();
        while hosts(&paths) != ["host"] {
            assert!(Instant::now() < limit, "{name}: the save never ended");
            std::thread::park_timeout(Duration::from_millis(1));
        }
    }
}
