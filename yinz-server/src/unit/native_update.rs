use super::*;
use interprocess::local_socket::Stream;
use std::{fs, process::Stdio, time::Instant};
use yinz_bus::native_update::Request;
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv, IpcSenderWithContext};
use yinz_types::{
    data::LayoutInfo,
    internal_ids::TabNumber,
    pane_size::Size,
    session_migration::{MigrationPreparation, SessionMigrationInventory, SessionMigrationMap},
    session_update::{Command, Inventory},
    update_client::{NativeControl, NativeControlKind, NativeGrant, NativeMeasurement},
};

const WAIT: Duration = Duration::from_secs(45);
const SIZE: Size = Size { cols: 80, rows: 24 };
const MARKER: &str = "MIGRATED-BASELINE";

struct Peer {
    reader: IpcReceiverWithContext<ServerToClientMsg>,
    writer: IpcSenderWithContext<ClientToServerMsg>,
}

impl Peer {
    fn wait_for_listener(path: &Path) -> Self {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match yinz_ipc::consts::ipc_connect(path) {
                Ok(stream) => break stream,
                Err(error) => {
                    assert!(Instant::now() < deadline, "endpoint {path:?}: {error}");
                    thread::park_timeout(Duration::from_millis(10));
                },
            }
        };
        Self::from_stream(stream)
    }

    fn connect(path: &Path) -> Self {
        Self::from_stream(yinz_ipc::consts::ipc_connect(path).unwrap())
    }

    fn from_stream(stream: Stream) -> Self {
        let reader = IpcReceiverWithContext::new(stream);
        let writer = reader.get_sender().unwrap();
        Self { reader, writer }
    }

    #[track_caller]
    fn send(&mut self, message: ClientToServerMsg) {
        let variant: &'static str = (&message).into();
        if let Err(error) = self.writer.send_client_msg(message) {
            panic!("send {variant}: {error:#}");
        }
    }

    fn receive(&mut self) -> ServerToClientMsg {
        match self.reader.recv_server_msg_until(Instant::now() + WAIT) {
            IpcRecv::Msg(message, _) => message,
            _ => panic!("provisional IPC message did not arrive"),
        }
    }

    fn expect_eof(&mut self) {
        assert!(self
            .reader
            .recv_server_msg_until(Instant::now() + WAIT)
            .is_eof());
    }

    #[track_caller]
    fn request(&mut self, operation: &str, command: Command) -> serde_json::Value {
        let token = uuid::Uuid::new_v4().to_string();
        let description = format!("{command:?}");
        self.send(ClientToServerMsg::SessionUpdate(
            yinz_types::session_update::Request {
                token: token.clone(),
                operation: operation.to_owned(),
                command,
            },
        ));
        let deadline = Instant::now() + WAIT;
        loop {
            match self.reader.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::SessionUpdateReply(response), _)
                    if response.token == token =>
                {
                    return response
                        .result
                        .unwrap_or_else(|error| panic!("update request: {error}"));
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    panic!("{description} ended the update connection: {exit_reason:?}");
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("update reply did not arrive for {description}"),
            }
        }
    }

    fn wait_for_render(&mut self, marker: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            match self.reader.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::Render { content }, _)
                    if content.contains(marker) =>
                {
                    return
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("ordinary attachment did not render {marker}"),
            }
        }
    }

    #[track_caller]
    fn write_to_pane(&mut self, input: &str) {
        self.send(ClientToServerMsg::Action {
            action: yinz_types::input::actions::Action::Write {
                key_with_modifier: None,
                bytes: format!("{input}\n").into_bytes(),
                is_kitty_keyboard_protocol: false,
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        });
    }

    fn open(&mut self, grant: &NativeGrant) {
        self.send(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: Size { cols: 7, rows: 5 },
                native_update: Some(grant.revision),
                native_resume: Some(grant.claim.clone()),
                update_resume: Some((grant.operation.clone(), grant.source_client)),
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        });
    }

    fn control(&mut self, grant: &NativeGrant, control: NativeControlKind) {
        self.send(ClientToServerMsg::NativeUpdateControl(NativeControl {
            grant: grant.clone(),
            control,
        }));
    }
}

struct Endpoints(Vec<PathBuf>);

impl Drop for Endpoints {
    fn drop(&mut self) {
        for endpoint in &self.0 {
            if endpoint.exists() {
                let _ = yinz_ipc::ipc::kill_session_with_completion(endpoint);
            }
        }
    }
}

struct FailureLog(PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if thread::panicking()
            && let Ok(log) = fs::read_to_string(&self.0)
        {
            let mut lines: Vec<_> = log.lines().rev().take(80).collect();
            lines.reverse();
            eprintln!("{}", lines.join("\n"));
        }
    }
}

fn trigger_pane(path: &Path) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let deadline = Instant::now() + WAIT;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        {
            Ok(mut pipe) => {
                pipe.write_all(b"go\n").unwrap();
                return;
            },
            Err(error)
                if error.raw_os_error() == Some(libc::ENXIO) && Instant::now() < deadline =>
            {
                thread::park_timeout(Duration::from_millis(10));
            },
            Err(error) => panic!("signal pane through {path:?}: {error}"),
        }
    }
}

#[test]
fn native_update_provisional_destination_ipc() {
    use serde_json::json;
    use yinz_types::structured_render::{decode, WireCell};

    let root = tempfile::Builder::new().prefix("y332-").tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let paths =
        Arc::new(RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(&root)).unwrap());
    yinz_runtime::logging::configure_logger(&paths);
    let _failure_log = FailureLog(paths.log_file().to_path_buf());
    for path in [
        paths.socket_dir(),
        paths.data_dir(),
        root.join("home").as_path(),
        root.join("tmp").as_path(),
    ] {
        yinz_runtime::shared::ensure_secure_dir(path).unwrap();
    }
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), paths.data_dir()).unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let dir = paths.data_dir().join("updates").join(&operation);
    yinz_runtime::shared::ensure_secure_dir(&dir).unwrap();
    let endpoint = paths.socket_dir().join("main");
    let private = paths.socket_dir().join("next");
    let retired = paths.socket_dir().join("retired");
    let renamed = paths.socket_dir().join("renamed");
    let _cleanup = Endpoints(vec![
        endpoint.clone(),
        private.clone(),
        retired,
        renamed.clone(),
    ]);
    let script = root.join("pane");
    let begin = root.join("pane-begin");
    let finish = root.join("pane-finish");
    for signal in [&begin, &finish] {
        nix::unistd::mkfifo(signal, nix::sys::stat::Mode::S_IRWXU).unwrap();
    }
    yinz_test_support::write_warm_script(
        &script,
        r#"#!/bin/sh
tty > "$0-$1.tty"
printf '%s\n' "$1"
if [ "$1" = MIGRATED-BASELINE ]; then
    read -r signal < "$0-begin"
    printf '\033[?2026h\033[HUNFINISHED'
    read -r signal < "$0-finish"
    printf '\033[?2026l'
fi
while IFS= read -r line; do
    printf '%s\n' "$line" >> "$0-input"
    printf 'ECHO:%s:%s\n' "$1" "$line"
done
"#,
    );
    let worker = std::env::var_os("YINZ_TEST_WORKER_GENERATION").expect("run through cargo x test");
    let status = std::process::Command::new(worker)
        .arg("--server")
        .arg(&endpoint)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("SHELL", "/bin/sh")
        .env("TERM", "xterm-256color")
        .env("YINZ_SOCKET_DIR", root.join("run"))
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env("XDG_CACHE_HOME", root.join("xdg-cache"))
        .current_dir(&root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "start independent migration source");

    let mut original = Peer::wait_for_listener(&endpoint);
    let config_path = root.join("config.kdl");
    fs::write(
        &config_path,
        "load_plugins clear-defaults=true\ndefault_mode \"locked\"\n",
    )
    .unwrap();
    let layout = format!(
        "layout {{ tab name=\"captured\" focus=true {{ pane command=\"{0}\" {{ args \"{MARKER}\"; }}; }}; tab name=\"active\" {{ pane command=\"{0}\" {{ args \"ACTIVE-CLIENT\"; }}; }}; }}",
        script.display(),
    );
    let assets = CliAssets {
        config_file_path: Some(config_path),
        data_dir: Some(paths.data_dir().to_owned()),
        cwd: Some(root.clone()),
        terminal_window_size: SIZE,
        layout: Some(LayoutInfo::Stringified(layout)),
        ..Default::default()
    };
    original.send(ClientToServerMsg::FirstClientConnected {
        cli_assets: assets.clone(),
    });
    original.wait_for_render(MARKER);
    let source_inv: Inventory =
        serde_json::from_value(original.request(&operation, Command::Inventory)).unwrap();
    let source = source_inv.clients[0].id;
    let prepare_deadline = Instant::now() + WAIT;
    loop {
        let preparation: MigrationPreparation =
            serde_json::from_value(original.request(&operation, Command::PrepareUpdate)).unwrap();
        if matches!(preparation, MigrationPreparation::Ready(_)) {
            break;
        }
        assert!(Instant::now() < prepare_deadline, "{preparation:?}");
        thread::park_timeout(Duration::from_millis(10));
    }
    let snapshot = dir.join("snapshot.json");
    let release = original.request(
        &operation,
        Command::ReleaseMigration {
            snapshot: snapshot.clone(),
            forward_agent_reports: false,
            destination_pane_metadata: true,
        },
    );
    let frozen: SessionMigrationInventory =
        serde_json::from_value(release["inventory"].clone()).unwrap();
    let focus = frozen
        .clients
        .iter()
        .find(|focus| focus.client_id == source)
        .unwrap();
    let (tap, instructions) = channels::bounded(1);
    let target_thread = {
        let paths = paths.clone();
        let private = private.clone();
        thread::spawn(move || {
            run_server(
                paths,
                None,
                Box::new(yinz_server_os::get_server_os_input().unwrap()),
                private,
                false,
                None,
                Some(tap),
            )
        })
    };
    let TestServerView {
        server: tx,
        owners: attachments,
        session,
    } = instructions.recv_timeout(WAIT).unwrap();
    let issue = || {
        let (reply, issued) = channels::bounded(1);
        tx.send(ServerInstruction::NativeUpdate(Request::Issue {
            operation: operation.clone(),
            source,
            reply,
        }))
        .unwrap();
        issued.recv_timeout(WAIT).unwrap()
    };
    let mut target = Peer::connect(&private);
    let identity = target.request(&operation, Command::Identity);
    target.send(ClientToServerMsg::FirstClientConnected {
        cli_assets: CliAssets {
            layout: None,
            update_target: Some(operation.clone()),
            update_source_session: Some("main".into()),
            update_configuration: Some(source_inv.configuration.as_str().unwrap().to_owned()),
            update_layout: source_inv.assets.update_layout.clone(),
            update_themes: source_inv.themes.clone(),
            ..assets
        },
    });
    target.request(&operation, Command::Inventory);
    assert!(
        issue().is_err(),
        "no receipt exists before adoption and Finish"
    );
    let journal = dir.join("journal.json");
    let mut role = json!({
        "format": 1, "operation": operation, "source_socket": endpoint, "replacement_socket": private,
        "source": source_inv, "replacement_identity": identity, "migration": frozen, "handoff_committed": false,
    });
    let save_role = |role: &serde_json::Value| {
        let staged = dir.join("staged.json");
        fs::write(&staged, serde_json::to_vec(role).unwrap()).unwrap();
        fs::rename(staged, &journal).unwrap();
    };
    save_role(&role);
    let synchronized = yinz_test_support::Watched::new(Vec::new());
    let observations = synchronized.clone();
    let bootstrap_id = u32::try_from(identity["requesting_client"].as_u64().unwrap()).unwrap();
    let bootstrap = attachments
        .resolve_client(ClientId::new(bootstrap_id))
        .unwrap();
    let _clock = yinz_screen::native_update_test_clock::install(
        operation.clone(),
        3 * WAIT,
        bootstrap,
        Arc::new(move |locked, painted| observations.lock().push((locked, painted))),
    );
    let map: SessionMigrationMap =
        serde_json::from_value(target.request(&operation, Command::AdoptMigration { snapshot }))
            .unwrap();
    assert!(issue().is_err());
    let mapped_tab = map
        .tabs
        .iter()
        .find(|(from, _)| Some(*from) == focus.tab_id)
        .unwrap()
        .1;
    let mapped_pane = map
        .panes
        .iter()
        .find(|(from, _)| Some(*from) == focus.pane_id)
        .unwrap()
        .1;
    role["mapping"] = json!(map);
    original.request(
        &operation,
        Command::RenameSession {
            name: "retired".to_owned(),
        },
    );
    target.request(
        &operation,
        Command::RenameSession {
            name: "main".to_owned(),
        },
    );
    role["handoff_committed"] = json!(true);
    save_role(&role);
    trigger_pane(&begin);
    target.request(&operation, Command::FinishMigration);
    let painted =
        synchronized.wait_until("first adopted synchronized output lock", WAIT, |events| {
            events
                .iter()
                .find_map(|(locked, painted)| locked.then_some(*painted))
        });
    assert!(
        !painted,
        "the restored grid must capture text before its first paint"
    );
    role["handoff_committed"] = json!(false);
    save_role(&role);
    assert!(
        issue().is_err(),
        "an uncommitted journal cannot authorize a claim"
    );
    role["handoff_committed"] = json!(true);
    role["replacement_identity"]["server_instance"] = json!("another-incarnation");
    save_role(&role);
    assert!(issue().is_err());
    role["replacement_identity"] = identity;
    fs::remove_file(&journal).unwrap();
    assert!(issue().is_err());
    save_role(&role);

    let mut active = Peer::connect(&endpoint);
    active.send(ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            terminal_window_size: SIZE,
            ..Default::default()
        },
        tab_number_to_focus: Some(TabNumber::new(2)),
        pane_to_focus: None,
    });
    active.wait_for_render("ACTIVE-CLIENT");
    let before = target.request(&operation, Command::Inventory);
    let active_identity = active.request(&operation, Command::Identity);
    let public_id = u32::try_from(active_identity["requesting_client"].as_u64().unwrap()).unwrap();
    let active_id = attachments
        .resolve_client(ClientId::new(public_id))
        .unwrap();
    let tty_extent = || {
        use std::os::fd::AsRawFd;
        let tty = fs::read_to_string(root.join("pane-ACTIVE-CLIENT.tty")).unwrap();
        let tty = fs::File::open(tty.trim()).unwrap();
        let mut extent = libc::winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the descriptor is an open terminal and the ioctl writes one winsize.
        assert_eq!(
            unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut extent) },
            0
        );
        (
            extent.ws_row,
            extent.ws_col,
            extent.ws_xpixel,
            extent.ws_ypixel,
        )
    };
    let extent = tty_extent();
    assert!(extent.0 > 0 && extent.1 > 0);
    active.write_to_pane("before");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:before");
    use yinz_bus::thread_bus::native_update_test_observer::{observe, Sent};
    let senders = session.read().unwrap().as_ref().unwrap().senders.clone();
    senders
        .send_to_screen(ScreenInstruction::SetFollowedClient(active_id))
        .unwrap();
    let mut watcher = Peer::connect(&endpoint);
    watcher.send(ClientToServerMsg::AttachWatcherClient {
        terminal_size: SIZE,
    });
    watcher.wait_for_render("ACTIVE-CLIENT");
    let (response_channel, fence) = channels::bounded(1);
    senders
        .send_to_screen(ScreenInstruction::ListNotifications { response_channel })
        .unwrap();
    fence.recv_timeout(WAIT).unwrap();
    assert_eq!(attachments.watched_source(), Some(active_id));
    let effects = yinz_test_support::Watched::new(Vec::new());
    let observed = effects.clone();
    let _tap = observe(&senders, move |sent| {
        let kind = match sent {
            Sent::Screen(ScreenInstruction::AddClient(..)) => "screen attachment",
            Sent::Screen(ScreenInstruction::RemoveClient(..)) => "screen departure",
            Sent::Screen(ScreenInstruction::ForwardedReplyFromHost { .. }) => "host reply",
            Sent::Screen(
                ScreenInstruction::RecomputeTabSize(..)
                | ScreenInstruction::TerminalPixelDimensions(..)
                | ScreenInstruction::WatcherTerminalResize(..),
            ) => "screen resize",
            Sent::Plugin(
                PluginInstruction::ReserveClient(..) | PluginInstruction::AddClient(..),
            ) => "plugin attachment",
            Sent::Plugin(PluginInstruction::RemoveClient(..)) => "plugin departure",
            Sent::Plugin(PluginInstruction::CliPipesDisconnected(..)) => "CLI pipe cleanup",
            _ => return,
        };
        observed.lock().push(kind);
    })
    .unwrap();
    let first = issue().unwrap();
    let grant = issue().unwrap();
    assert!(grant.claim.generation > first.claim.generation);
    let refuse = |claim: &NativeGrant| {
        let mut peer = Peer::connect(&endpoint);
        peer.open(claim);
        assert!(matches!(
            peer.receive(),
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Error(_)
            }
        ));
        peer.expect_eof();
    };
    refuse(&first);
    {
        use std::io::Write;
        let mut stream = yinz_ipc::consts::ipc_connect(&endpoint).unwrap();
        // One write pipelines a truncated assets arm and an ordinary 2×2 attach.
        let packet = [
            4, 0, 0, 0, 0x42, 2, 0x0a, 8, 10, 0, 0, 0, 0x42, 8, 0x0a, 6, 0x32, 4, 0x08, 2, 0x10, 2,
        ];
        stream.write_all(&packet).unwrap();
        let mut peer = Peer::from_stream(stream);
        assert!(matches!(
            peer.receive(),
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Error(_)
            }
        ));
        peer.expect_eof();
    }
    let mut wrong = grant.clone();
    wrong.claim.attempt = uuid::Uuid::new_v4();
    refuse(&wrong);
    wrong = grant.clone();
    wrong.claim.generation += 1;
    refuse(&wrong);
    wrong = grant.clone();
    wrong.claim.destination.server_pid += 1;
    refuse(&wrong);
    wrong = grant.clone();
    wrong.source_client = ClientId::new(source.get() + 1);
    refuse(&wrong);

    let abandoned = {
        let mut peer = Peer::connect(&endpoint);
        peer.open(&grant);
        assert_eq!(
            peer.receive(),
            ServerToClientMsg::NativeUpdateGrant(grant.clone())
        );
        refuse(&grant);
        peer
    };
    drop(abandoned);
    refuse(&grant);
    let grant = issue().unwrap();
    let mut peer = Peer::connect(&endpoint);
    peer.open(&grant);
    peer.send(ClientToServerMsg::TerminalResize {
        new_size: Size { cols: 2, rows: 2 },
    });
    peer.send(ClientToServerMsg::Text(
        "provisional-input-must-be-ignored\n".into(),
    ));
    assert_eq!(
        peer.receive(),
        ServerToClientMsg::NativeUpdateGrant(grant.clone())
    );
    for (revision, cols, rows) in [(1, 30, 10), (2, 43, 12), (3, 43, 12)] {
        if revision == 2 {
            trigger_pane(&finish);
            synchronized.wait_until("adopted synchronized output unlock", WAIT, |events| {
                events.iter().any(|(locked, _)| !locked).then_some(())
            });
        }
        if revision == 3 {
            peer.control(
                &grant,
                NativeControlKind::Measure(NativeMeasurement {
                    revision: 1,
                    cols: 1,
                    rows: 65536,
                    window_pixels: None,
                    cell_pixels: None,
                }),
            );
        }
        let measurement = NativeMeasurement {
            revision,
            cols,
            rows,
            window_pixels: Some([cols * 8, rows * 18]),
            cell_pixels: Some([8, 18]),
        };
        peer.control(&grant, NativeControlKind::Measure(measurement));
        let ServerToClientMsg::NativeUpdateBaseline { header, frame } = peer.receive() else {
            panic!("expected an independent baseline")
        };
        assert_eq!(
            (
                header.grant.clone(),
                header.measurement,
                header.tab,
                header.pane
            ),
            (grant.clone(), measurement, mapped_tab, mapped_pane)
        );
        let frame = decode(&frame).unwrap();
        assert_eq!(
            (
                u32::from(frame.header().cols),
                u32::from(frame.header().rows),
                frame.header().seq
            ),
            (cols, rows, 1)
        );
        assert!(frame
            .geometry()
            .unwrap()
            .panes
            .iter()
            .any(|pane| pane.focused()));
        let mut cells = vec![WireCell::default(); (cols * rows) as usize];
        frame.apply(&mut cells, cols as usize, rows as usize);
        let text: String = cells
            .iter()
            .filter_map(|cell| char::from_u32(cell.ch))
            .collect();
        assert_eq!(text.contains(MARKER), revision == 1, "{text:?}");
        assert_eq!(text.contains("UNFINISHED"), revision >= 2, "{text:?}");
        assert!(!frame.cursor().visible);
        peer.control(
            &grant,
            NativeControlKind::Ack {
                measurement: revision,
                sequence: header.sequence,
                receipt: header.receipt,
            },
        );
    }
    active.write_to_pane("after");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:after");
    assert_eq!(tty_extent(), extent);
    assert_eq!(attachments.watched_source(), Some(active_id));
    assert_eq!(
        fs::read_to_string(root.join("pane-input")).unwrap(),
        "before\nafter\n"
    );
    assert_eq!(
        target.request(&operation, Command::Inventory)["clients"],
        before["clients"]
    );
    tx.send(ServerInstruction::NativeUpdate(Request::Cancel { grant }))
        .unwrap();
    peer.expect_eof();
    let retry = issue().unwrap();
    let mut unchecked = Peer::connect(&endpoint);
    unchecked.open(&retry);
    assert_eq!(
        unchecked.receive(),
        ServerToClientMsg::NativeUpdateGrant(retry.clone())
    );
    unchecked.control(
        &retry,
        NativeControlKind::Measure(NativeMeasurement {
            revision: 1,
            cols: 65536,
            rows: 1,
            window_pixels: None,
            cell_pixels: None,
        }),
    );
    unchecked.expect_eof();
    let (response_channel, fence) = channels::bounded(1);
    senders
        .send_to_screen(ScreenInstruction::ListNotifications { response_channel })
        .unwrap();
    fence.recv_timeout(WAIT).unwrap();
    assert_eq!(
        *effects.lock(),
        Vec::<&str>::new(),
        "provisional transport emitted ordinary work"
    );

    let grant = issue().unwrap();
    let mut bulk = Peer::connect(&endpoint);
    bulk.open(&grant);
    assert_eq!(bulk.receive(), ServerToClientMsg::NativeUpdateGrant(grant));
    let (reply, targets) = channels::bounded(1);
    tx.send(ServerInstruction::GetDisconnectTargets(active_id, reply))
        .unwrap();
    let targets = targets.recv_timeout(WAIT).unwrap();
    assert_eq!(targets, vec![bootstrap]);
    tx.send(ServerInstruction::DisconnectAllClientsExcept(active_id))
        .unwrap();
    bulk.expect_eof();
    let (reply, fence) = channels::bounded(1);
    tx.send(ServerInstruction::GetDisconnectTargets(active_id, reply))
        .unwrap();
    assert!(fence.recv_timeout(WAIT).unwrap().is_empty());
    assert!(
        attachments.owns_attachment(active_id),
        "lost active socket {active_id:?}"
    );
    active.write_to_pane("after-bulk");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:after-bulk");
    effects.wait_until(
        "ordinary bootstrap's Screen and plugin departure",
        WAIT,
        |effects| {
            (effects.contains(&"screen departure") && effects.contains(&"plugin departure"))
                .then_some(())
        },
    );

    let grant = issue().unwrap();
    let mut renamed_peer = Peer::connect(&endpoint);
    renamed_peer.open(&grant);
    assert_eq!(
        renamed_peer.receive(),
        ServerToClientMsg::NativeUpdateGrant(grant)
    );
    active.send(ClientToServerMsg::Action {
        action: yinz_types::input::actions::Action::RenameSession {
            name: "renamed".into(),
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: false,
    });
    renamed_peer.expect_eof();
    assert!(
        issue().is_err(),
        "renaming must revoke the published endpoint receipt"
    );
    yinz_ipc::ipc::kill_session_with_completion(&renamed).unwrap();
    target_thread.join().unwrap();
}
