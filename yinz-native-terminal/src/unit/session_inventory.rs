//! Wire requests on an active, portable graphical attachment. A rename behind
//! each request is an in-order receive barrier, including for one-way cancel.
use super::super::live_forward::ForwardedWindow;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use yinz_types::session_destination::*;

struct Peer {
    window: ForwardedWindow,
    peer: RemotePeer,
    socket: std::os::unix::net::UnixStream,
    sequence: usize,
    root: tempfile::TempDir,
}

impl Peer {
    fn open(host: Option<&str>) -> Self {
        use interprocess::os::unix::uds_local_socket::Stream;
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config.kdl");
        std::fs::write(&config, "terminal { system_fonts false; }\n").unwrap();
        let (stream, server) = std::os::unix::net::UnixStream::pair().unwrap();
        let socket = stream.try_clone().unwrap();
        let mut window = ForwardedWindow::start(
            CliArgs {
                config: Some(config),
                ..Default::default()
            },
            TerminalArgs {
                rows: Some(2),
                cols: Some(18),
                ..Default::default()
            },
            Stream::from(stream).into(),
            host.map(str::to_owned),
            "source".into(),
            &Default::default(),
        )
        .unwrap();
        window.app.paths = Arc::new(
            yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
                .unwrap(),
        );
        // No SSH in this fixture can leave the test directory.
        window.app.inventory_env = Arc::new(yinz_types::envs::EnvironmentVariables::from_data(
            [("PATH".into(), root.path().display().to_string())].into(),
        ));
        let mut peer = RemotePeer::new(server);
        let ClientToServerMsg::AttachClient { cli_assets, .. } = peer.recv() else {
            panic!("missing opening")
        };
        assert!(cli_assets.supports_session_requests && cli_assets.supports_remote_session_listing);
        assert!(
            cli_assets.supports_session_requests && cli_assets.supports_reserved_local_bookmark
        );
        peer.send(advertisement(Some(
            yinz_types::render_negotiation::REVISION,
        )));
        window
            .pump_until("native offer", yinz_test_support::default_timeout(), |w| {
                matches!(w.app.handshake, session::Handshake::Offered(..))
            })
            .unwrap();
        peer.select();
        let mut fixture = Self {
            window,
            peer,
            root,
            socket,
            sequence: 0,
        };
        fixture.frame(1, 'A');
        fixture
    }

    fn frame(&mut self, seq: u64, ch: char) {
        use yinz_types::structured_render::{FrameBuilder, WireCell};
        let mut frame = FrameBuilder::new(18, 2, seq);
        frame.set_full_repaint(true);
        frame.push_row(
            0,
            0,
            &[WireCell {
                ch: ch as u32,
                ..WireCell::BLANK
            }],
        );
        self.peer.send(ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        });
        self.window
            .pump_until(
                "new frame content",
                yinz_test_support::default_timeout(),
                |w| w.shows(&ch.to_string()),
            )
            .unwrap();
        loop {
            match self.peer.recv() {
                ClientToServerMsg::RenderFrameAck { seq: ack } => {
                    assert_eq!(ack, seq);
                    break;
                },
                ClientToServerMsg::SessionReply(reply) => panic!("unsolicited reply {reply:?}"),
                _ => {},
            }
        }
    }

    fn responsive(&mut self) {
        self.window.key("k").unwrap();
        loop {
            match self.peer.recv() {
                ClientToServerMsg::Key { .. } => break,
                ClientToServerMsg::SessionReply(reply) => panic!("unsolicited reply {reply:?}"),
                _ => {},
            }
        }
        self.frame(2, 'B');
    }

    fn send(&mut self, token: &str, request: ClientRequest) {
        self.peer.send(ServerToClientMsg::SessionRequest(Request {
            token: token.into(),
            request,
        }));
        self.sequence += 1;
        let barrier = format!("barrier-{}", self.sequence);
        self.peer.send(ServerToClientMsg::RenamedSession {
            name: barrier.as_str().into(),
        });
        self.window
            .pump_until(
                "request processed",
                yinz_test_support::default_timeout(),
                |w| w.session_name() == Some(&barrier),
            )
            .unwrap();
    }

    fn request(&mut self, request: ClientRequest) -> Result<ClientReply, String> {
        let token = format!("token-{}", self.sequence);
        self.send(&token, request);
        loop {
            match self.peer.recv() {
                ClientToServerMsg::SessionReply(reply) => {
                    assert_eq!(reply.token, token);
                    return reply.result;
                },
                ClientToServerMsg::TerminalPixelDimensions { .. }
                | ClientToServerMsg::TerminalResize { .. } => {},
                message => panic!("unexpected request reply {message:?}"),
            }
        }
    }

    fn poll(&mut self, id: &str) -> Inventory {
        let ClientReply::Inventory(inv) =
            self.request(ClientRequest::Inventory(id.into())).unwrap()
        else {
            panic!("inventory")
        };
        inv
    }
}

#[test]
fn native_session_inventory_dispatch_correlates_polls_and_controls() {
    for (label, machine) in [
        (None, Destination::CurrentServer),
        (Some("-invalid"), Destination::CurrentServer),
        (
            Some("source-alias"),
            Destination::Remote("source-alias".into()),
        ),
    ] {
        let mut peer = Peer::open(label);
        let listing = ClientRequest::Switch(SwitchRequest::ListRemote {
            id: "listing".into(),
            host: "box".into(),
        });
        assert!(
            matches!(peer.request(listing), Ok(ClientReply::RemoteSessions { id, host, entries })
            if id == "listing" && host == "box" && entries[0].status == LOADING)
        );
        peer.request(ClientRequest::Switch(SwitchRequest::Cancel(
            "listing".into(),
        )))
        .unwrap();
        let inventory = peer.poll("id");
        assert!(!inventory.supports_remote_session_listing);
        assert!(!inventory.supports_reserved_local_bookmark);
        assert_eq!(inventory.current_machine, machine);
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        loop {
            let inventory = peer.poll("id");
            if inventory
                .entries
                .iter()
                .all(|entry| entry.status != "loading…")
            {
                assert!(inventory
                    .entries
                    .iter()
                    .any(|entry| entry.destination == Destination::Local
                        && entry.status == "no live sessions"));
                if matches!(machine, Destination::Remote(_)) {
                    assert!(inventory.entries.iter().any(
                        |entry| entry.destination == machine && entry.status.contains("failed")
                    ));
                }
                break;
            }
            assert!(Instant::now() < deadline);
        }
        let prepare = |saved| SwitchRequest::Prepare {
            id: "id".into(),
            target: SwitchTarget {
                destination: Destination::CurrentServer,
                name: "other".into(),
                saved,
            },
        };
        let unreachable = if matches!(machine, Destination::Remote(_)) {
            "without a way to reach SSH hosts"
        } else {
            "does not know the SSH host"
        };
        for (operation, reason) in [
            (SwitchRequest::Status("id".into()), "no longer pending"),
            (SwitchRequest::Commit("id".into()), "no longer pending"),
            (prepare(true), unreachable),
            (prepare(false), unreachable),
        ] {
            let refusal = peer.request(ClientRequest::Switch(operation)).unwrap_err();
            assert!(refusal.contains(reason), "{refusal}");
        }
        for id in ["stale", "id"] {
            assert_eq!(
                peer.request(ClientRequest::Switch(SwitchRequest::Cancel(id.into())))
                    .unwrap(),
                ClientReply::Complete
            );
        }
        peer.poll("id");
        peer.send("", ClientRequest::CancelAll);
        assert_eq!(
            peer.request(ClientRequest::CancelAll).unwrap(),
            ClientReply::Complete
        );
        peer.responsive();
    }
}

fn held_scan(
    peer: &mut Peer,
    name: &'static str,
    fail: bool,
) -> (Receiver<()>, mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (entered, starts) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let count = Arc::new(AtomicUsize::new(0));
    let scans = count.clone();
    peer.window.app.requests.hooks.local = Some(Arc::new(move |_| {
        if scans.fetch_add(1, Ordering::SeqCst) == 0 {
            entered.send(()).unwrap();
            gate.lock()
                .unwrap()
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            anyhow::ensure!(!fail, "retired query failed");
        }
        Ok(vec![yinz_cli::session_picker::PickerRow {
            label: name.into(),
            destination: Some(yinz_cli::session_picker::Destination::Local(name.into())),
            status: None,
            current: false,
            age: Duration::ZERO,
            listing: yinz_cli::sessions::SessionListing::Running,
        }])
    }));
    (starts, release, count)
}

fn wait_for_retirement(peer: &mut Peer) {
    loop {
        let id = peer.window.next_inventory_test_wake();
        if id == INVENTORY_WAKE {
            return;
        }
        peer.window
            .app
            .dispatch_user_event(id, || panic!("retirement exited"));
    }
}

fn advance_inventory(peer: &mut Peer) {
    peer.window
        .app
        .dispatch_user_event(INVENTORY_WAKE, || panic!("retirement exited"));
}

fn finish_scan(peer: &mut Peer) {
    wait_for_retirement(peer);
    advance_inventory(peer);
}

fn assert_local_row(inventory: Inventory, machine: &Destination, name: Option<&str>) {
    assert_eq!(&inventory.current_machine, machine);
    let rows: Vec<_> = inventory
        .entries
        .iter()
        .filter(|row| row.destination == Destination::Local)
        .collect();
    assert_eq!(rows.len(), 1, "{inventory:?}");
    assert_eq!(rows[0].name.as_deref(), name);
    assert_eq!(
        rows[0].status,
        if name.is_some() {
            "Running"
        } else {
            "loading…"
        }
    );
}

#[test]
fn native_session_inventory_dispatch_reports_oversized_ssh_on_its_host() {
    let mut peer = Peer::open(Some("large"));
    let response = peer.root.path().join("response");
    std::fs::File::create(&response)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    yinz_test_support::write_warm_script(
        &peer.root.path().join("ssh"),
        &format!("exec /bin/cat '{}'", response.display()),
    );
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    let rows = loop {
        let rows = peer.poll("size").entries;
        if rows.iter().all(|row| row.status != "loading…") {
            break rows;
        }
        assert!(
            Instant::now() < deadline,
            "SSH size error was not published"
        );
    };
    assert!(rows
        .iter()
        .any(|row| row.destination == Destination::Remote("large".into())
            && row.status.contains("4 MiB")));
    assert!(rows
        .iter()
        .any(|row| row.destination == Destination::Local && row.status == "no live sessions"));
}

#[test]
fn native_session_inventory_replacement_stale_cancel_preserves_the_original_result() {
    let mut peer = Peer::open(None);
    let (started, release, scans) = held_scan(&mut peer, "retired", false);
    peer.poll("live");
    started
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    assert_eq!(
        peer.request(ClientRequest::Switch(SwitchRequest::Cancel("stale".into())))
            .unwrap(),
        ClientReply::Complete
    );
    release.send(()).unwrap();
    finish_scan(&mut peer);
    assert_local_row(
        peer.poll("live"),
        &Destination::CurrentServer,
        Some("retired"),
    );
    assert_eq!(scans.load(Ordering::SeqCst), 1);
}

#[test]
fn native_session_inventory_replacement_one_way_cancel_retires_live_and_queued_work() {
    for queued in [false, true] {
        let mut peer = Peer::open(None);
        let (started, release, scans) = held_scan(&mut peer, "retired", false);
        peer.poll("held");
        started
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        if queued {
            peer.poll("queued");
        }
        peer.send("", ClientRequest::CancelAll);
        release.send(()).unwrap();
        finish_scan(&mut peer);
        assert!(peer.window.app.requests.is_idle());
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        peer.responsive(); // An unsolicited reply here precedes the key.
    }
}

#[test]
fn native_session_inventory_replacement_coalesces_until_the_held_worker_retires() {
    for fail in [false, true] {
        let mut peer = Peer::open(None);
        let (starts, release, scans) = held_scan(&mut peer, "retired", fail);
        peer.poll("reused");
        starts
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        for id in 0..20 {
            peer.poll(&id.to_string());
        }
        peer.request(ClientRequest::Switch(SwitchRequest::Cancel("19".into())))
            .unwrap();
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        let (new_start, finish, replacements) = held_scan(&mut peer, "replacement", false);
        peer.poll("reused");
        peer.responsive();
        release.send(()).unwrap();
        // Poll after retirement but before its wake can start a new publisher.
        wait_for_retirement(&mut peer);
        assert_local_row(peer.poll("reused"), &Destination::CurrentServer, None);
        advance_inventory(&mut peer);
        new_start
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert_local_row(peer.poll("reused"), &Destination::CurrentServer, None);
        finish.send(()).unwrap();
        finish_scan(&mut peer);
        assert_local_row(
            peer.poll("reused"),
            &Destination::CurrentServer,
            Some("replacement"),
        );
        assert_eq!(scans.load(Ordering::SeqCst), 1);
        assert_eq!(replacements.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn native_session_inventory_partial_start_keeps_capacity_until_host_and_socket_workers_join() {
    for socket in [false, true] {
        let mut peer = Peer::open(Some("fixture"));
        let (release, gate) = mpsc::channel();
        let gate = Arc::new(Mutex::new(gate));
        let (failing, failure) = mpsc::channel();
        let starts = Arc::new(AtomicUsize::new(0));
        let scans = starts.clone();
        let (entered, first) = mpsc::channel();
        let first = Mutex::new(first);
        let host_failure = failing.clone();
        if !socket {
            peer.window.app.requests.hooks.before_host = Some(Arc::new(move |index| {
                if index == 1 {
                    first
                        .lock()
                        .unwrap()
                        .recv_timeout(yinz_test_support::default_timeout())
                        .unwrap();
                    host_failure.send(()).unwrap();
                    return Err(std::io::Error::other("injected host startup failure"));
                }
                Ok(())
            }));
        }
        peer.window.app.requests.hooks.local = Some(Arc::new(move |_| {
            scans.fetch_add(1, Ordering::SeqCst);
            if socket {
                let (arrived, ready) = mpsc::channel();
                yinz_session::sessions::probe_sweep_for_test(
                    |_| {
                        arrived.send(()).unwrap();
                        gate.lock()
                            .unwrap()
                            .recv_timeout(yinz_test_support::default_timeout())
                            .unwrap();
                        Ok(yinz_ipc::probe::SessionProbe::Absent)
                    },
                    |index| {
                        if index == 1 {
                            ready
                                .recv_timeout(yinz_test_support::default_timeout())
                                .unwrap();
                            failing.send(()).unwrap();
                            return Err(std::io::Error::other("injected socket startup failure"));
                        }
                        Ok(())
                    },
                )
                .map_err(std::io::Error::from)?;
            } else {
                entered.send(()).unwrap();
                gate.lock()
                    .unwrap()
                    .recv_timeout(yinz_test_support::default_timeout())
                    .unwrap();
            }
            Ok(vec![])
        }));
        peer.poll("same");
        failure
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        for id in 0..12 {
            peer.poll(&id.to_string());
        }
        peer.request(ClientRequest::CancelAll).unwrap();
        peer.window.app.requests.hooks = Default::default();
        let (new_start, finish, replacements) = held_scan(&mut peer, "replacement", false);
        peer.poll("same");
        peer.responsive();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(replacements.load(Ordering::SeqCst), 0);
        release.send(()).unwrap();
        wait_for_retirement(&mut peer);
        let machine = Destination::Remote("fixture".into());
        assert_local_row(peer.poll("same"), &machine, None);
        advance_inventory(&mut peer);
        new_start
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert_local_row(peer.poll("same"), &machine, None);
        finish.send(()).unwrap();
        finish_scan(&mut peer);
        assert_local_row(peer.poll("same"), &machine, Some("replacement"));
        assert_eq!(replacements.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn native_session_inventory_reply_policy_refuses_large_snapshots_and_restores_normal_writes() {
    for timeout in [None, Some(yinz_client::remote_recovery::WRITE_TIMEOUT)] {
        let mut peer = Peer::open(None);
        let refusals = Arc::new(AtomicUsize::new(0));
        let observed = refusals.clone();
        peer.window.app.requests.hooks.encoder = Some(Arc::new(move |outcome| match outcome {
            Ok(ClientReply::Inventory(inv)) => {
                assert!(serde_json::to_vec(inv).unwrap().len() <= 256 * 1024)
            },
            Err(message) => {
                assert!(message.len() < 128);
                observed.fetch_add(1, Ordering::SeqCst);
            },
            _ => {},
        }));
        peer.window.app.write_timeout = timeout;
        peer.socket.set_write_timeout(timeout).unwrap();
        let host = "a".repeat(256 * 1024);
        peer.window.app.inventory_source =
            crate::window::session_requests::Source::new(Destination::Remote(host));
        for _ in 0..2 {
            let error = peer
                .request(ClientRequest::Inventory("loading".into()))
                .unwrap_err();
            assert!(error.contains("256 KiB"), "{error}");
            assert_eq!(peer.socket.write_timeout().unwrap(), timeout);
        }
        peer.window.app.inventory_source =
            crate::window::session_requests::Source::new(Destination::Local);
        peer.window.app.requests.hooks.local = Some(Arc::new(|_| {
            use yinz_cli::session_picker::{Destination as Pick, PickerRow};
            Ok(vec![PickerRow {
                label: "long".into(),
                destination: Some(Pick::Local("\\".repeat(160 * 1024).into())),
                status: None,
                current: false,
                age: Duration::ZERO,
                listing: yinz_cli::sessions::SessionListing::Running,
            }])
        }));
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        while peer
            .request(ClientRequest::Inventory("result".into()))
            .is_ok()
        {
            assert!(Instant::now() < deadline);
        }
        assert!(peer
            .request(ClientRequest::Inventory("result".into()))
            .unwrap_err()
            .contains("256 KiB"));
        assert_eq!(peer.socket.write_timeout().unwrap(), timeout);
        peer.request(ClientRequest::CancelAll).unwrap();
        assert_eq!(peer.socket.write_timeout().unwrap(), timeout);
        assert!(refusals.load(Ordering::SeqCst) >= 4);
        peer.responsive();
    }
}

#[test]
fn native_session_inventory_reply_policy_stalled_source_expires() {
    let mut app = switch_app(Default::default());
    let (sender, _unread) = stalled_sender();
    app.sender = Some(sender);
    app.write_timeout = Some(Duration::from_millis(100));
    let start = Instant::now();
    let error = app
        .handle_message(
            ServerToClientMsg::SessionRequest(Request {
                token: "stalled".into(),
                request: ClientRequest::CancelAll,
            }),
            || {},
        )
        .unwrap_err();
    assert!(connection_lost(&error), "{error:#}");
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn native_session_inventory_shutdown_drains_the_child_with_local_scan_still_held() {
    use nix::{
        errno::Errno,
        sys::wait::{waitpid, WaitPidFlag},
        unistd::Pid,
    };
    if yinz_test_support::reexec_test() {
        return;
    }
    for signal in [true, false] {
        let mut peer = Peer::open(Some("fixture"));
        let (started, release, _) = held_scan(&mut peer, "retired", false);
        let pidfile = peer.root.path().join("pid");
        yinz_test_support::write_warm_script(
            &peer.root.path().join("ssh"),
            &format!("echo $$ > '{}'\nexec /bin/sleep 120", pidfile.display()),
        );
        peer.poll("held");
        started
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        let pid = loop {
            if let Some(pid) = std::fs::read_to_string(&pidfile)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                break Pid::from_raw(pid);
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };
        let shutdown = peer.window.app.requests.shutdown.clone();
        if signal {
            shutdown.drain(true);
        } else {
            drop(peer);
        }
        assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
        release.send(()).unwrap();
    }
}

#[test]
fn native_session_inventory_dispatch_uses_the_last_successful_environment_reload() {
    let mut peer = Peer::open(Some("mixed"));
    let sockets = peer.window.app.paths.socket_dir();
    std::fs::create_dir_all(sockets.parent().unwrap()).unwrap();
    std::fs::write(sockets, b"not a directory").unwrap();
    let local_error = format!(
        "could not scan local session sockets: {}",
        std::io::Error::from(std::io::ErrorKind::NotADirectory)
    );
    let cache = peer.window.app.paths.cache_dir();
    for alias in ["unavailable", "empty", "failed"] {
        yinz_runtime::remote_hosts::remember(cache, alias).unwrap();
    }
    let directory = peer.root.path().to_owned();
    let root = directory.as_path();
    yinz_test_support::write_warm_script(
        &root.join("ssh"),
        r#"
for arg do
    if [ "$next" = host ]; then host=$arg; break; fi
    if [ "$arg" = -- ]; then next=host; fi
done
exec /bin/cat "$INPUT/$host"
"#,
    );
    let config = root.join("config.kdl");
    let write_response = |directory: &std::path::Path, host, sessions| {
        let body = serde_json::json!({ "yinz_version":"test", "contract_version":yinz_runtime::consts::CLIENT_SERVER_CONTRACT_VERSION,
            "bootstrap_version":yinz_runtime::consts::REMOTE_BOOTSTRAP_VERSION,"sessions":sessions });
        std::fs::write(directory.join(host), body.to_string()).unwrap();
    };
    for (step, name) in [("first", "one"), ("broken", "one"), ("second", "two")] {
        if step == "broken" {
            std::fs::write(&config, "env { broken").unwrap();
        } else {
            let input = root.join(step);
            std::fs::create_dir(&input).unwrap();
            write_response(&input, "empty", vec![]);
            let mut denied = vec![serde_json::json!(["hidden", Duration::ZERO, "Denied"]); 2100];
            write_response(&input, "unavailable", denied.clone());
            denied.push(serde_json::json!([name, Duration::ZERO, "Running"]));
            write_response(&input, "mixed", denied);
            std::fs::write(
                &config,
                format!(
                    "terminal {{ system_fonts false; }}\nenv {{\n PATH {:?}\n INPUT {:?}\n}}\n",
                    root, input
                ),
            )
            .unwrap();
        }
        peer.peer.send(ServerToClientMsg::ConfigFileUpdated);
        let end = Instant::now() + yinz_test_support::default_timeout();
        loop {
            let inv = peer.poll(step);
            if inv.entries.iter().any(|e| {
                e.destination == Destination::Remote("mixed".into())
                    && e.name.as_deref() == Some(name)
            }) && inv.entries.iter().all(|e| e.status != "loading…")
            {
                for (machine, status) in [
                    (Destination::Remote("empty".into()), "no live sessions"),
                    (
                        Destination::Remote("unavailable".into()),
                        "sessions are unresponsive or inaccessible",
                    ),
                    (Destination::Local, local_error.as_str()),
                ] {
                    assert!(
                        inv.entries.iter().any(|e| e.destination == machine
                            && e.name.is_none()
                            && e.status == status),
                        "{machine:?}: {inv:?}"
                    );
                }
                assert!(inv
                    .entries
                    .iter()
                    .any(|e| e.destination == Destination::Remote("failed".into())
                        && e.status.contains("check SSH")));
                assert_eq!(inv.entries.len(), 5);
                break;
            }
            assert!(Instant::now() < end, "{inv:?}");
        }
    }
}

#[test]
fn native_session_inventory_replacement_survives_promotion_with_the_same_discovery_id() {
    for recovering in [false, true] {
        for fail in [false, true] {
            let mut peer = Peer::open(None);
            let (entered, release, starts) = held_scan(&mut peer, "retired", fail);
            peer.poll("same-id");
            entered
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();

            let now = Instant::now();
            let (sender, mut destination) = switch_peer();
            let app = &mut peer.window.app;
            let (id, events, machine) = if recovering {
                let (id, events) = stage_test_recovery(app, sender, now);
                (id, events, Destination::Remote("fixture".into()))
            } else {
                let events = stage_test_switch(app, 7, now, Ok(("destination".into(), sender)));
                (7, events, Destination::Local)
            };
            events.send(Ok(destination_frame())).unwrap();
            app.receive_switch(id, now).unwrap();
            assert_eq!(app.connection_id, id);
            let (new_start, finish, replacements) = held_scan(&mut peer, "replacement", false);
            let mut poll = |peer: &mut Peer, token: &str| {
                events
                    .send(Ok(ServerToClientMsg::SessionRequest(Request {
                        token: token.into(),
                        request: ClientRequest::Inventory("same-id".into()),
                    })))
                    .unwrap();
                peer.window
                    .app
                    .dispatch_user_event(id, || panic!("destination exited"));
                loop {
                    if let ClientToServerMsg::SessionReply(reply) =
                        destination.recv_client_msg().msg().unwrap().0
                    {
                        assert_eq!(reply.token, token);
                        let ClientReply::Inventory(inv) = reply.result.unwrap() else {
                            panic!("inventory")
                        };
                        break inv;
                    }
                }
            };
            assert_local_row(poll(&mut peer, "new"), &machine, None);
            loop {
                match peer.peer.recv() {
                    ClientToServerMsg::ClientExited => break,
                    ClientToServerMsg::SessionReply(reply) => {
                        panic!("reply on old sender: {reply:?}")
                    },
                    _ => {},
                }
            }
            release.send(()).unwrap();
            wait_for_retirement(&mut peer);
            peer.window
                .app
                .dispatch_user_event(0, || panic!("stale reader ended new session"));
            assert_local_row(poll(&mut peer, "retired"), &machine, None);
            advance_inventory(&mut peer);
            new_start
                .recv_timeout(yinz_test_support::default_timeout())
                .unwrap();
            assert_local_row(poll(&mut peer, "held"), &machine, None);
            finish.send(()).unwrap();
            finish_scan(&mut peer);
            assert_local_row(poll(&mut peer, "ready"), &machine, Some("replacement"));
            assert_eq!(starts.load(Ordering::SeqCst), 1);
            assert_eq!(replacements.load(Ordering::SeqCst), 1);
        }
    }
}

#[test]
fn native_session_inventory_reply_policy_exact_payload_boundary() {
    use yinz_cli::session_picker::{Destination as Pick, PickerRow};
    let mut peer = Peer::open(None);
    const LIMIT: usize = 256 * 1024;
    let bookmark = Bookmark {
        destination: Destination::Local,
        name: "here".into(),
        slot: 3,
    };
    let dir = peer.window.app.paths.data_dir();
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("session-bookmarks.json"),
        serde_json::to_vec(&[&bookmark]).unwrap(),
    )
    .unwrap();
    let row = |name: &str| Entry {
        destination: Destination::Local,
        name: Some(name.into()),
        status: "Running".into(),
        current: false,
        saved: false,
    };
    let mut template = Inventory {
        current_machine: Destination::CurrentServer,
        bookmarks: Vec::new(),
        current_server_only: false,
        supports_remote_session_listing: false,
        supports_reserved_local_bookmark: false,
        entries: vec![row("here"), row("")],
    };
    let base = serde_json::to_vec(&template).unwrap().len();
    template.bookmarks.push(bookmark);
    let decorated = serde_json::to_vec(&template).unwrap().len();
    for size in [
        LIMIT - decorated,
        LIMIT + 1 - decorated,
        LIMIT - base,
        LIMIT + 1 - base,
        8,
    ] {
        let name = "x".repeat(size);
        let mut expected = template.clone();
        expected.entries[1] = row(&name);
        if decorated + size > LIMIT {
            expected.bookmarks.clear();
        }
        peer.window.app.requests.hooks.local = Some(Arc::new(move |_| {
            Ok(["here", &name]
                .into_iter()
                .map(|name| PickerRow {
                    label: "boundary".into(),
                    destination: Some(Pick::Local(name.into())),
                    status: None,
                    current: false,
                    age: Duration::ZERO,
                    listing: yinz_cli::sessions::SessionListing::Running,
                })
                .collect())
        }));
        // Read the reply concurrently. A boundary-sized valid frame can exceed
        // a socketpair's send buffer, just as it can on a live attachment.
        let token = size.to_string();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        loop {
            peer.peer.send(ServerToClientMsg::SessionRequest(Request {
                token: token.clone(),
                request: ClientRequest::Inventory(token.clone()),
            }));
            let seq = peer.sequence;
            peer.sequence += 1;
            let barrier = format!("barrier-{seq}");
            peer.peer.send(ServerToClientMsg::RenamedSession {
                name: barrier.as_str().into(),
            });
            let reply = std::thread::scope(|scope| {
                let remote = &mut peer.peer;
                let receive = scope.spawn(|| loop {
                    if let ClientToServerMsg::SessionReply(reply) = remote.recv() {
                        break reply;
                    }
                });
                peer.window
                    .pump_until(
                        "boundary reply",
                        yinz_test_support::default_timeout(),
                        |w| w.session_name() == Some(&barrier),
                    )
                    .unwrap();
                receive.join().unwrap()
            });
            assert_eq!(reply.token, token);
            match reply.result {
                Ok(ClientReply::Inventory(inv)) if inv.entries[0].status == "loading…" => {
                    assert!(Instant::now() < deadline)
                },
                Ok(ClientReply::Inventory(inv)) => {
                    assert!(serde_json::to_vec(&inv).unwrap().len() <= LIMIT);
                    assert_eq!(inv, expected);
                    break;
                },
                Err(error) => {
                    assert_eq!(base + size, LIMIT + 1);
                    assert!(error.contains("256 KiB"));
                    break;
                },
                other => panic!("unexpected reply: {other:?}"),
            }
        }
    }
    peer.responsive();
}

/// Exercise the signal grace fallback in an isolated process. The App never
/// pumps the posted wake. Only the termination callback can pass this test.
#[test]
fn native_session_inventory_shutdown_signal_grace_observes_reap_before_process_exit() {
    use nix::{
        sys::{
            signal::{kill, Signal},
            wait::{waitpid, WaitPidFlag},
        },
        unistd::Pid,
    };
    use std::sync::OnceLock;
    static CHILD: OnceLock<(Pid, std::path::PathBuf)> = OnceLock::new();
    static WRITE_INTERRUPTED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    fn terminate(status: i32) -> ! {
        let (pid, path) = CHILD.get().unwrap();
        let log = std::fs::read_to_string(path).unwrap();
        let pid = *pid;
        let cancelled = format!("bootstrap ssh pid={pid} cleanup cause=cancellation");
        let waited = format!("bootstrap ssh pid={pid} reaped cause=cancellation");
        // Use an unsuccessful process exit for a failed observer. The parent
        // requires successful exit from this exact callback.
        let ok = status == 143
            && WRITE_INTERRUPTED.load(Ordering::Acquire)
            && waitpid(pid, Some(WaitPidFlag::WNOHANG)) == Err(nix::errno::Errno::ECHILD)
            && log
                .split_once(&cancelled)
                .is_some_and(|(_, after)| after.contains(&waited));
        std::process::exit(if ok { 0 } else { 1 });
    }
    if yinz_test_support::reexec_test() {
        return;
    }
    let mut peer = Peer::open(Some("fixture"));
    let mut attachment = crate::remote::Attachment::default();
    attachment.shutdown = peer.window.app.requests.shutdown.clone();
    let attachment = Arc::new(attachment);
    assert!(attachment.attach());
    let _signals = crate::remote::graphical_signals(
        attachment,
        crate::remote::RemoteExit {
            publish: |_| {},
            terminate,
        },
        Box::new(|| {}),
    )
    .unwrap();
    yinz_runtime::logging::configure_logger(&peer.window.app.paths).expect("configure test logger");
    let (started, _release, _) = held_scan(&mut peer, "retired", false);
    let pidfile = peer.root.path().join("pid");
    yinz_test_support::write_warm_script(
        &peer.root.path().join("ssh"),
        &format!("echo $$ > '{}'\nexec /bin/sleep 120", pidfile.display()),
    );
    peer.poll("held");
    started
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    let pid = loop {
        if let Some(pid) = std::fs::read_to_string(&pidfile)
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            break Pid::from_raw(pid);
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    };
    CHILD
        .set((pid, peer.window.app.paths.log_file().to_path_buf()))
        .unwrap();
    assert_eq!(peer.socket.write_timeout().unwrap(), None);
    fill_send_buffer(&peer.socket);
    let sender = peer.window.app.sender.as_ref().unwrap().0.clone();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // The key writer holds the sender lock while the peer has no room
            // for even one byte. Only the registered socket interrupt releases it.
            let deadline = Instant::now() + yinz_test_support::default_timeout();
            while sender.try_lock().is_ok() {
                assert!(Instant::now() < deadline, "key did not reach its sender");
                std::thread::yield_now();
            }
            kill(Pid::this(), Signal::SIGTERM).unwrap();
        });
        let error = peer.window.key("k").unwrap_err();
        assert!(connection_lost(&error), "{error:#}");
        WRITE_INTERRUPTED.store(true, Ordering::Release);
    });
    let (_hold, never) = mpsc::channel::<()>();
    let _ = never.recv_timeout(Duration::from_secs(12));
    panic!("the signal watcher failed to terminate independently of the graphical loop");
}

#[test]
fn native_session_inventory_partial_start_reports_a_live_failure_after_join() {
    for unwind in [false, true] {
        let mut peer = Peer::open(Some("fixture"));
        let (started, release, _) = held_scan(&mut peer, "retired", false);
        let started = Mutex::new(started);
        let (failed, at_failure) = mpsc::channel();
        peer.window.app.requests.hooks.before_host = Some(Arc::new(move |index| {
            if index == 1 {
                started
                    .lock()
                    .unwrap()
                    .recv_timeout(yinz_test_support::default_timeout())
                    .unwrap();
                failed.send(()).unwrap();
                assert!(!unwind, "injected partial startup unwind");
                return Err(std::io::Error::other("injected host startup error"));
            }
            Ok(())
        }));
        peer.poll("failed");
        at_failure
            .recv_timeout(yinz_test_support::default_timeout())
            .unwrap();
        assert!(peer
            .poll("failed")
            .entries
            .iter()
            .all(|entry| entry.status == "loading…"));
        release.send(()).unwrap();
        let end = Instant::now() + yinz_test_support::default_timeout();
        loop {
            if let Err(message) = peer.request(ClientRequest::Inventory("failed".into())) {
                assert!(
                    message.contains(if unwind {
                        "panicked"
                    } else {
                        "injected host startup error"
                    }),
                    "{message}"
                );
                break;
            }
            assert!(Instant::now() < end);
        }
    }
}

#[test]
fn native_session_inventory_replacement_recovery_retires_queued_work_before_it_can_start() {
    let mut peer = Peer::open(Some("fixture"));
    let (entered, release, scans) = held_scan(&mut peer, "retired", true);
    peer.poll("reused");
    entered
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    peer.poll("queued");
    peer.window.app.recovery = Some(Recovery::new(
        "fixture".into(),
        Replacements::default().reattach(),
    ));
    peer.window
        .app
        .lose_connection("lost test forward".into(), Instant::now());
    assert!(peer.window.app.recovering());
    // A staged recovery and the original reader can both have pending wakes
    // while the old query retires. Neither is an active session request.
    peer.window
        .app
        .dispatch_user_event(0, || panic!("retired source wake requested exit"));
    let (sender, mut destination) = switch_peer();
    let now = Instant::now();
    let events = stage_test_switch(
        &mut peer.window.app,
        7,
        now,
        Ok(("replacement".into(), sender)),
    );
    peer.window.app.receive_switch(7, now).unwrap();
    events.send(Ok(destination_frame())).unwrap();
    peer.window.app.receive_switch(7, now).unwrap();
    let send = |request, token: &str| {
        events
            .send(Ok(ServerToClientMsg::SessionRequest(Request {
                token: token.into(),
                request,
            })))
            .unwrap()
    };
    send(ClientRequest::Inventory("reused".into()), "new");
    peer.window
        .app
        .dispatch_user_event(7, || panic!("replacement exited"));
    send(
        ClientRequest::Switch(SwitchRequest::Cancel("reused".into())),
        "cancel",
    );
    peer.window
        .app
        .dispatch_user_event(7, || panic!("cancel exited"));
    for token in ["new", "cancel"] {
        loop {
            if let ClientToServerMsg::SessionReply(reply) =
                destination.recv_client_msg().msg().unwrap().0
            {
                assert_eq!(reply.token, token);
                break;
            }
        }
    }
    release.send(()).unwrap();
    loop {
        let id = peer.window.next_inventory_test_wake();
        peer.window
            .app
            .dispatch_user_event(id, || panic!("retirement exited"));
        if id == INVENTORY_WAKE {
            break;
        }
    }
    assert_eq!(scans.load(Ordering::SeqCst), 1);
}
