use super::*;
use crate::update::native_attachment::{TestEvent, ATTEMPT_LIFETIME};
use interprocess::{local_socket::Stream, TryClone};
use std::{
    fs,
    io::Read,
    os::fd::{AsFd, AsRawFd},
    process::Stdio,
    sync::Mutex,
    time::Instant,
};
use yinz_bus::native_update::{Request, WriteResult};
use yinz_ipc::ipc::{ClientToServerMsg, IpcReceiverWithContext, IpcRecv, IpcSenderWithContext};
use yinz_server_os::ProvisionalWriterEvent;
use yinz_test_support::Watched;
use yinz_types::{
    data::LayoutInfo,
    internal_ids::TabNumber,
    pane_size::Size,
    session_migration::{MigrationPreparation, SessionMigrationInventory, SessionMigrationMap},
    session_update::{Command, Inventory},
    update_client::{
        NativeBaselineHeader, NativeControl, NativeControlKind, NativeGrant, NativeMeasurement,
        NativeProjectionRefusal, NativeProjectionRefusalReason,
    },
};

#[path = "../../../src/unit/real_fixture.rs"]
mod real_fixture;

const WAIT: Duration = Duration::from_secs(45);
const SIZE: Size = Size { cols: 80, rows: 24 };
const MARKER: &str = "MIGRATED-BASELINE";

pub(super) struct Peer {
    pub(super) reader: IpcReceiverWithContext<ServerToClientMsg>,
    writer: IpcSenderWithContext<ClientToServerMsg>,
}

impl Peer {
    pub(super) fn wait_for_listener(path: &Path) -> Self {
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
    pub(super) fn send(&mut self, message: ClientToServerMsg) {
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

    #[track_caller]
    fn expect_eof(&mut self) {
        assert!(self
            .reader
            .recv_server_msg_until(Instant::now() + WAIT)
            .is_eof());
    }

    #[track_caller]
    pub(super) fn request(&mut self, operation: &str, command: Command) -> serde_json::Value {
        self.request_result(operation, command)
            .unwrap_or_else(|error| panic!("update request: {error}"))
    }

    #[track_caller]
    fn request_result(
        &mut self,
        operation: &str,
        command: Command,
    ) -> Result<serde_json::Value, String> {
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
                    return response.result;
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    panic!("{description} ended the update connection: {exit_reason:?}");
                },
                IpcRecv::Msg(_, _) => {},
                _ => panic!("update reply did not arrive for {description}"),
            }
        }
    }

    pub(super) fn wait_for_render(&mut self, marker: &str) {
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
        self.send(Self::opening(grant));
    }

    fn opening(grant: &NativeGrant) -> ClientToServerMsg {
        ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: Size { cols: 7, rows: 5 },
                native_update: Some(grant.revision),
                native_resume: Some(grant.claim.clone()),
                update_resume: Some((grant.operation.clone(), grant.source_client)),
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        }
    }

    fn control(&mut self, grant: &NativeGrant, control: NativeControlKind) {
        self.send(ClientToServerMsg::NativeUpdateControl(NativeControl {
            grant: grant.clone(),
            control,
        }));
    }

    fn expect_refusal(&mut self) {
        assert!(matches!(
            self.receive(),
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Error(_)
            }
        ));
        self.expect_eof();
    }

    /// An ordinary socket is refused before attachment: Exit is the first message
    /// that names the attachment, and nothing renders.
    ///
    /// The router acknowledges every ordinary opening with UnblockInputThread
    /// only after it dispatches the opening to the main loop
    /// (`client_router.rs`, the end of each route iteration), while the main
    /// loop refuses and removes the client on its own thread. The
    /// acknowledgement can therefore reach the socket before or after Exit,
    /// but never after removal, because removal drops the client's writer
    /// queue. A real client stops reading at Exit, so a trailing
    /// acknowledgement is harmless.
    #[track_caller]
    fn expect_ordinary_refusal(&mut self) {
        let deadline = Instant::now() + WAIT;
        loop {
            match self.reader.recv_server_msg_until(deadline) {
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    assert!(
                        matches!(exit_reason, ExitReason::Error(_)),
                        "{exit_reason:?}"
                    );
                    break;
                },
                // The router's acknowledgement raced ahead of the refusal.
                IpcRecv::Msg(ServerToClientMsg::UnblockInputThread, _) => {},
                IpcRecv::Msg(message, _) => panic!(
                    "refused attachment received {} before Exit",
                    <&str>::from(&message)
                ),
                _ => panic!("refused attachment received no Exit"),
            }
        }
        loop {
            match self.reader.recv_server_msg_until(deadline) {
                IpcRecv::Eof => break,
                // Removing the client sends its own disconnect reason.
                IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) => {},
                // The router's acknowledgement lost the race to the refusal.
                IpcRecv::Msg(ServerToClientMsg::UnblockInputThread, _) => {},
                IpcRecv::Msg(message, _) => panic!(
                    "refused attachment received {} after Exit",
                    <&str>::from(&message)
                ),
                IpcRecv::Malformed => panic!("malformed after Exit"),
                IpcRecv::Idle => panic!("refused attachment stayed open"),
            }
        }
    }

    fn admitted(endpoint: &Path, grant: &NativeGrant) -> Self {
        let mut peer = Self::connect(endpoint);
        peer.expect_grant(grant);
        peer
    }

    fn expect_grant(&mut self, grant: &NativeGrant) {
        self.open(grant);
        assert_eq!(
            self.receive(),
            ServerToClientMsg::NativeUpdateGrant(grant.clone())
        );
    }

    fn measure(&mut self, grant: &NativeGrant, revision: u64) {
        self.control(
            grant,
            NativeControlKind::Measure(NativeMeasurement {
                revision,
                cols: 30,
                rows: 10,
                window_pixels: None,
                cell_pixels: None,
            }),
        );
    }

    fn baseline(&mut self) -> NativeBaselineHeader {
        let ServerToClientMsg::NativeUpdateBaseline { header, frame } = self.receive() else {
            panic!("expected a provisional baseline");
        };
        let decoded = yinz_types::structured_render::decode(&frame).unwrap();
        assert_eq!(decoded.header().seq, 1);
        header
    }

    fn ack(&mut self, header: &NativeBaselineHeader) {
        self.control(
            &header.grant,
            NativeControlKind::Ack {
                measurement: header.measurement.revision,
                sequence: header.sequence,
                receipt: header.receipt,
            },
        );
    }
}

#[test]
fn ordinary_refusal_accepts_either_order_of_exit_and_unblock() {
    use interprocess::os::unix::uds_local_socket;
    for trailing in [false, true] {
        let (server, client) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut peer = Peer::from_stream(uds_local_socket::Stream::from(client).into());
        let mut writer = IpcSenderWithContext::<ServerToClientMsg>::new(
            uds_local_socket::Stream::from(server).into(),
        );
        let mut replies = [
            ServerToClientMsg::UnblockInputThread,
            ServerToClientMsg::Exit {
                exit_reason: ExitReason::Error("attachment refused".into()),
            },
        ];
        if trailing {
            replies.reverse();
        }
        for reply in replies {
            writer.send_server_msg(reply).unwrap();
        }
        drop(writer);
        peer.expect_ordinary_refusal();
    }
}

struct Gate<E> {
    matches: Box<dyn Fn(&E) -> bool + Send>,
    entered: channels::Sender<()>,
    resume: channels::Receiver<()>,
}

struct Barrier {
    entered: channels::Receiver<()>,
    _resume: channels::Sender<()>,
}

impl Barrier {
    fn wait(&self) {
        self.entered
            .recv_timeout(WAIT)
            .expect("reach fixture barrier");
    }
}

struct Probe<E> {
    events: Watched<Vec<E>>,
    gate: Mutex<Option<Gate<E>>>,
}

impl<E> Default for Probe<E> {
    fn default() -> Self {
        Self {
            events: Watched::new(Vec::new()),
            gate: Mutex::default(),
        }
    }
}

impl<E> Probe<E> {
    fn hold(&self, matches: impl Fn(&E) -> bool + Send + 'static) -> Barrier {
        let (enter, entered) = channels::bounded(1);
        let (resume, release) = channels::bounded(1);
        let old = self.gate.lock().unwrap().replace(Gate {
            matches: Box::new(matches),
            entered: enter,
            resume: release,
        });
        assert!(old.is_none(), "only one barrier per worker");
        Barrier {
            entered,
            _resume: resume,
        }
    }

    fn record(&self, event: E) {
        let gate = {
            let mut gate = self.gate.lock().unwrap();
            if gate.as_ref().is_some_and(|gate| (gate.matches)(&event)) {
                gate.take()
            } else {
                None
            }
        };
        self.events.lock().push(event);
        if let Some(gate) = gate {
            let _ = gate.entered.try_send(());
            assert_ne!(
                gate.resume.recv_timeout(WAIT),
                Err(channels::RecvTimeoutError::Timeout)
            );
        }
    }

    fn wait_for<T>(&self, what: &str, select: impl Fn(&E) -> Option<T>) -> T {
        self.events
            .wait_until(what, WAIT, |events| events.iter().find_map(&select))
    }
}

pub(super) struct Endpoints(pub(super) Vec<PathBuf>);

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

const ABANDONED_ENV: &str = "YINZ_TEST_ABANDONED_NATIVE_UPDATE";

/// What an abandoned scenario had started: its directories and processes.
#[derive(serde::Serialize, serde::Deserialize)]
struct Abandoned {
    directories: Vec<PathBuf>,
    server: u32,
    supervisors: Vec<u32>,
}

fn report_and_wait(
    report: &Path,
    fixture: &real_fixture::RealFixture,
    paths: &RuntimePaths,
    server: u32,
) -> ! {
    let sockets = fs::read_dir(paths.socket_dir().join("pty")).unwrap();
    let supervisors = sockets
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "sock")
        })
        .map(|path| {
            yinz_process::pty_host::client::query(&path)
                .unwrap()
                .host_pid
        })
        .map(|pid| serde_json::from_value(serde_json::to_value(pid).unwrap()).unwrap())
        .collect();
    let abandoned = Abandoned {
        directories: vec![fixture.path().to_owned(), fixture.socket_dir().to_owned()],
        server,
        supervisors,
    };
    let written = report.with_extension("new");
    fs::write(&written, serde_json::to_vec(&abandoned).unwrap()).unwrap();
    fs::rename(written, report).unwrap();
    loop {
        thread::park();
    }
}

/// Nextest ends a test that takes too long with these signals to its process group.
#[test]
fn killed_native_update_test_leaves_no_process_or_directory() {
    use nix::sys::signal::{killpg, Signal};
    use std::os::unix::process::CommandExt;
    if std::env::var_os(ABANDONED_ENV).is_some() {
        verify_native_admission(Scenario::Forward);
        unreachable!("the scenario waits to be killed");
    }
    let directory = tempfile::tempdir().unwrap();
    let report = directory.path().join("abandoned");
    let mut owner = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "native_update_tests::killed_native_update_test_leaves_no_process_or_directory",
            "--nocapture",
        ])
        .env(ABANDONED_ENV, &report)
        .process_group(0)
        .spawn()
        .unwrap();
    let observed = |what: &str, probe: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + WAIT;
        while !probe() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::park_timeout(Duration::from_millis(10));
        }
    };
    observed("the scenario to start", &mut || {
        assert!(owner.try_wait().unwrap().is_none(), "the scenario ended");
        report.exists()
    });
    let abandoned: Abandoned = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    assert!(!abandoned.supervisors.is_empty());
    let group = nix::unistd::Pid::from_raw(owner.id().try_into().unwrap());
    for signal in [Signal::SIGTERM, Signal::SIGKILL] {
        // The first one can already have ended the whole group.
        let _ = killpg(group, signal);
    }
    owner.wait().unwrap();
    let mut processes = abandoned.supervisors;
    processes.push(abandoned.server);
    observed("the scenario's processes to exit", &mut || {
        processes
            .iter()
            .all(|pid| yinz_process::liveness::has_exited(*pid).unwrap())
    });
    observed("the scenario's directories to be removed", &mut || {
        !abandoned.directories.iter().any(|path| path.exists())
    });
}

/// Run scenarios with a server log that is printed when one fails.
fn with_failure_log(scenarios: &[Scenario]) {
    let log_root = tempfile::tempdir().unwrap();
    let log_paths =
        RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(log_root.path())).unwrap();
    yinz_runtime::logging::configure_logger(&log_paths).expect("configure test logger");
    let _failure_log = FailureLog(log_paths.log_file().to_path_buf());
    for scenario in scenarios {
        verify_native_admission(*scenario);
    }
}

#[test]
fn native_update_provisional_destination_ipc() {
    with_failure_log(&[
        Scenario::Forward,
        Scenario::InheritedLock,
        Scenario::Recovery,
        Scenario::PrepareAbort,
        Scenario::Rename,
        Scenario::FailedRename,
        Scenario::Promotion(Retirement::AfterSupersession(Revocation::Prepare)),
    ]);
}

// Session retirement between readiness observed (V1) and consume authorized (V2), and between
// V2 and activate authorized (V3), for both triggers. Each needs its own migration: the
// migration's single receipt epoch is revoked for good.
#[test]
fn native_update_rename_between_readiness_and_consume_refuses_consume() {
    with_failure_log(&[Scenario::Promotion(Retirement::BeforeConsume(
        Revocation::Rename,
    ))]);
}

#[test]
fn native_update_prepare_between_readiness_and_consume_refuses_consume() {
    with_failure_log(&[Scenario::Promotion(Retirement::BeforeConsume(
        Revocation::Prepare,
    ))]);
}

#[test]
fn native_update_rename_between_consume_and_activate_refuses_activate() {
    with_failure_log(&[Scenario::Promotion(Retirement::BeforeActivate(
        Revocation::Rename,
    ))]);
}

#[test]
fn native_update_prepare_between_consume_and_activate_refuses_activate() {
    with_failure_log(&[Scenario::Promotion(Retirement::BeforeActivate(
        Revocation::Prepare,
    ))]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Forward,
    InheritedLock,
    Recovery,
    PrepareAbort,
    Rename,
    FailedRename,
    Promotion(Retirement),
}

/// How Screen revokes the destination's receipt epoch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Revocation {
    /// A migration preparation, even one that aborts, without moving the socket.
    Prepare,
    /// A session rename, which also moves the socket to `renamed`.
    Rename,
}

/// When a promoted successor's session retires.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Retirement {
    /// After consume was authorized and a newer grant superseded the successor.
    AfterSupersession(Revocation),
    /// After readiness was observed (V1), before consume was authorized (V2).
    BeforeConsume(Revocation),
    /// After consume was authorized (V2), before activate (V3).
    BeforeActivate(Revocation),
}

impl Retirement {
    fn revocation(self) -> Revocation {
        match self {
            Self::AfterSupersession(revocation)
            | Self::BeforeConsume(revocation)
            | Self::BeforeActivate(revocation) => revocation,
        }
    }
}

fn verify_native_admission(scenario: Scenario) {
    use serde_json::json;
    use yinz_bus::thread_bus::native_update_test_observer::{observe, Sent};
    use yinz_types::structured_render::{decode, WireCell};

    // Keep the checkpoint syncs off disk and the guard's trees outside the test run,
    // which can be removed while the guard is still stopping a killed test's daemon.
    let fixture = real_fixture::RealFixture::in_memory("y332-");
    let root = fixture.path().to_owned();
    let paths = Arc::new(
        RuntimePaths::resolve(&yinz_runtime::PathInputs {
            socket_dir: Some(fixture.socket_dir().to_owned()),
            ..yinz_runtime::PathInputs::for_root(&root)
        })
        .unwrap(),
    );
    for path in [
        paths.socket_dir(),
        paths.data_dir(),
        root.join("home").as_path(),
        root.join("tmp").as_path(),
    ] {
        yinz_runtime::shared::ensure_secure_dir(path).unwrap();
    }
    yinz_runtime::builtin_generation::install(paths.data_dir()).unwrap();
    let operation = uuid::Uuid::new_v4().to_string();
    let dir = paths.data_dir().join("updates").join(&operation);
    yinz_runtime::shared::ensure_secure_dir(&dir).unwrap();
    let endpoint = paths.socket_dir().join("main");
    let replacement = paths.socket_dir().join("next");
    let private = if scenario == Scenario::Recovery {
        paths.socket_dir().join("recovery")
    } else {
        replacement.clone()
    };
    let retired = paths.socket_dir().join("retired");
    let renamed = paths.socket_dir().join("renamed");
    let displaced = paths.socket_dir().join("displaced");
    let _cleanup = Endpoints(vec![
        endpoint.clone(),
        private.clone(),
        retired,
        renamed.clone(),
        displaced.clone(),
    ]);
    let script = root.join("pane");
    let begin = root.join("pane-begin");
    let finish = root.join("pane-finish");
    let reset = root.join("pane-reset");
    for signal in [&begin, &finish, &reset] {
        nix::unistd::mkfifo(signal, nix::sys::stat::Mode::S_IRWXU).unwrap();
    }
    yinz_test_support::write_warm_script(
        &script,
        r#"#!/bin/sh
tty > "$0-$1.tty"
printf '%s\n' "$1"
if [ "$1" = MIGRATED-BASELINE ]; then
        if [ "$2" = inherited ]; then
            read -r signal < "$0-finish"
            printf '\033[HRETRY-TEXT\033[K\033[?2026l'
        fi
    read -r signal < "$0-begin"
    printf '\033[?2026h\033[HUNFINISHED'
    read -r signal < "$0-finish"
    printf '\033[?2026l'
    read -r signal < "$0-reset"
    printf '\033cRESET-TEXT\033[?2026h\033[HREWRITING'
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
    let mut server = std::process::Command::new(worker);
    fixture.inherit(&mut server);
    let status = server
        .arg("--server")
        .arg(&endpoint)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("SHELL", "/bin/sh")
        .env("TERM", "xterm-256color")
        .env("YINZ_SOCKET_DIR", fixture.socket_dir())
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
        "layout {{ tab name=\"captured\" focus=true {{ pane command=\"{0}\" {{ args \"{MARKER}\" \"{1}\"; }}; }}; tab name=\"active\" {{ pane command=\"{0}\" {{ args \"ACTIVE-CLIENT\"; }}; }}; }}",
        script.display(),
        if scenario == Scenario::InheritedLock { "inherited" } else { "unlocked" },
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
    let source = ClientId::new(
        u32::try_from(
            original.request(&operation, Command::Identity)["requesting_client"]
                .as_u64()
                .unwrap(),
        )
        .unwrap(),
    );
    let second_source = (scenario == Scenario::PrepareAbort).then(|| {
        let mut second = Peer::connect(&endpoint);
        second.send(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: SIZE,
                ..Default::default()
            },
            tab_number_to_focus: Some(TabNumber::new(1)),
            pane_to_focus: None,
        });
        second.wait_for_render(MARKER);
        let id = second.request(&operation, Command::Identity);
        (
            ClientId::new(u32::try_from(id["requesting_client"].as_u64().unwrap()).unwrap()),
            second,
        )
    });
    let source_inv: Inventory =
        serde_json::from_value(original.request(&operation, Command::Inventory)).unwrap();
    if let Some(report) = std::env::var_os(ABANDONED_ENV) {
        report_and_wait(Path::new(&report), &fixture, &paths, source_inv.server_pid);
    }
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
    if scenario == Scenario::InheritedLock {
        // Use the private snapshot's supported inherited lock state with its
        // optional completed text absent, leaving adoption and ownership real.
        let mut saved = yinz_bus::migration::load_snapshot(&snapshot, &operation).unwrap();
        let (_, pane) = saved
            .tabs
            .iter_mut()
            .flat_map(|tab| &mut tab.terminal_states)
            .find(|(id, _)| Some(*id) == focus.pane_id)
            .unwrap();
        let grid = pane["grid"].as_object_mut().unwrap();
        assert_eq!(grid["lock_renders"], json!(false));
        grid.insert("lock_renders".into(), json!(true));
        grid.remove("completed_text");
        yinz_bus::migration::save_snapshot(&snapshot, &saved).unwrap();
    }
    if scenario == Scenario::Recovery {
        original.request(
            &operation,
            Command::RenameSession {
                name: "retired".into(),
            },
        );
        // Recreate the released source without running its ordinary shutdown.
        let pid = nix::unistd::Pid::from_raw(i32::try_from(source_inv.server_pid).unwrap());
        nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            match original.reader.recv_server_msg_until(deadline) {
                IpcRecv::Msg(_, _) => {}, // Already queued ordinary output can precede EOF.
                IpcRecv::Eof => break,
                _ => panic!("the original source transport survived process death"),
            }
        }
    }
    let (tap, instructions) = channels::bounded(1);
    let writer = Arc::new(Probe::default());
    let server = Arc::new(Probe::default());
    let screen = Arc::new(Probe::default());
    let effects = Watched::new(Vec::new());
    let target_thread = {
        let paths = paths.clone();
        let private = private.clone();
        let writer = writer.clone();
        let effects = effects.clone();
        thread::spawn(move || {
            let os = yinz_server_os::get_server_os_input().unwrap();
            assert!(os.observe_provisional_writer(move |event| writer.record(event)));
            assert!(os.observe_pty_resizes(move || effects.lock().push("PTY resize")));
            run_server(paths, None, Box::new(os), private, false, None, Some(tap))
        })
    };
    let TestServerView {
        server: tx,
        inbox,
        native_observer,
        owners: attachments,
        session,
    } = instructions.recv_timeout(WAIT).unwrap();
    let observed_server = server.clone();
    assert!(native_observer
        .set(Box::new(move |event| observed_server.record(event)))
        .is_ok());
    let request_issue = |source| {
        let (reply, issued) = channels::bounded(1);
        tx.send(ServerInstruction::NativeUpdate(Request::Issue {
            operation: operation.clone(),
            source,
            reply,
        }))
        .unwrap();
        issued
    };
    let issue_for = |source| request_issue(source).recv_timeout(WAIT).unwrap();
    let issue = || issue_for(source);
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
        "format": 1, "operation": operation, "source_socket": endpoint, "replacement_socket": replacement,
        "source": source_inv, "replacement_identity": identity, "migration": frozen, "handoff_committed": false,
    });
    if scenario == Scenario::Recovery {
        // A recreated source is a distinct owner from both the frozen source
        // and the previous replacement. Keep the rollback decision durable.
        role["replacement_identity"]["server_instance"] = json!(uuid::Uuid::new_v4().to_string());
        role["recovery_source_identity"] = identity.clone();
        target.request(
            &operation,
            Command::RestoreClients {
                clients: source_inv.clients.clone(),
            },
        );
    }
    if matches!(scenario, Scenario::Promotion(_)) {
        // As the coordinator does, before Finish: the frozen originals' saved state.
        target.request(
            &operation,
            Command::RestoreClients {
                clients: source_inv.clients.clone(),
            },
        );
    }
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
        {
            let screen = screen.clone();
            Arc::new(move |revision| screen.record(revision))
        },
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
    if scenario != Scenario::Recovery {
        original.request(
            &operation,
            Command::RenameSession {
                name: "retired".into(),
            },
        );
    }
    target.request(
        &operation,
        Command::RenameSession {
            name: "main".to_owned(),
        },
    );
    if scenario == Scenario::Recovery {
        role["source_restored"] = json!(true);
        save_role(&role);
        target.request(&operation, Command::FinishMigration);
        let mut restored = Peer::connect(&endpoint);
        restored.send(ClientToServerMsg::AttachClient {
            cli_assets: CliAssets {
                terminal_window_size: SIZE,
                update_resume: Some((operation.clone(), source)),
                ..Default::default()
            },
            tab_number_to_focus: None,
            pane_to_focus: None,
        });
        restored.wait_for_render(MARKER);
        assert!(
            issue()
                .unwrap_err()
                .contains("does not identify this forward destination"),
            "the live receipt must be refused by the journal role verifier"
        );
        let mut unissued = Peer::connect(&endpoint);
        unissued.open(&NativeGrant {
            revision: yinz_types::update_client::NATIVE_RESUME_REVISION,
            operation,
            source_client: source,
            claim: yinz_types::update_client::NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation: 1,
                destination: serde_json::from_value(identity).unwrap(),
            },
        });
        unissued.expect_refusal();
        yinz_ipc::ipc::kill_session_with_completion(&endpoint).unwrap();
        target_thread.join().unwrap();
        return;
    }
    role["handoff_committed"] = json!(true);
    save_role(&role);

    let senders = session.read().unwrap().as_ref().unwrap().senders.clone();
    if scenario == Scenario::InheritedLock {
        target.request(&operation, Command::FinishMigration);
        synchronized.wait_until(
            "restored inherited lock without completed text",
            WAIT,
            |events| events.contains(&(true, false)).then_some(()),
        );
    } else {
        let fail_plugin_resume = observe(&senders, |sent| {
            if let Sent::Plugin(PluginInstruction::ResumeAfterUpdate { reply, .. }) = sent {
                reply
                    .send(Err("fixture plugin readiness failure".into()))
                    .unwrap();
            }
        })
        .unwrap();
        assert_eq!(
            target.request_result(&operation, Command::FinishMigration),
            Err("fixture plugin readiness failure".into())
        );
        drop(fail_plugin_resume);
        assert!(
            issue().is_err(),
            "failed Finish must leave no eligible receipt"
        );
        target.request(&operation, Command::FinishMigration);
        trigger_pane(&begin);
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
    }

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
    if let Scenario::Promotion(retirement) = scenario {
        trigger_pane(&finish);
        synchronized.wait_until("adopted synchronized output unlock", WAIT, |events| {
            events.iter().any(|(locked, _)| !locked).then_some(())
        });
        verify_native_promotion(
            &endpoint,
            &operation,
            source,
            (mapped_tab, mapped_pane),
            || issue().unwrap(),
            &mut target,
            &before,
            &attachments,
            retirement,
            &|target: &mut Peer| match retirement.revocation() {
                // A migration preparation revokes the receipt epoch permanently, even
                // when it aborts, without moving the session's socket.
                Revocation::Prepare => {
                    let next = uuid::Uuid::new_v4().to_string();
                    yinz_bus::migration::prepare_update(&senders, &next, active_id, WAIT).unwrap();
                    yinz_bus::migration::abort_session(&senders, &next, WAIT).unwrap();
                },
                // An ordinary rename: Screen revokes the receipt before it moves the socket.
                Revocation::Rename => {
                    target.send(ClientToServerMsg::Action {
                        action: yinz_types::input::actions::Action::RenameSession {
                            name: "renamed".into(),
                        },
                        terminal_id: None,
                        client_id: None,
                        is_cli_client: false,
                    });
                    let deadline = Instant::now() + WAIT;
                    while !renamed.exists() || endpoint.exists() {
                        assert!(Instant::now() < deadline, "the session never moved");
                        thread::park_timeout(Duration::from_millis(10));
                    }
                },
            },
        );
        // The retired session keeps its ordinary attachments.
        active.write_to_pane("after-promotion");
        active.wait_for_render("ECHO:ACTIVE-CLIENT:after-promotion");
        yinz_ipc::ipc::kill_session_with_completion(match retirement.revocation() {
            Revocation::Prepare => &endpoint,
            Revocation::Rename => &renamed,
        })
        .unwrap();
        target_thread.join().unwrap();
        return;
    }
    if let Some((second_source, _original_connection)) = second_source {
        let next_operation = uuid::Uuid::new_v4().to_string();
        let grant = issue().unwrap();
        let held = hold_grant_written(&writer, &grant);
        let mut queued = Peer::admitted(&endpoint, &grant);
        held.wait();
        queued.measure(&grant, 100);
        queued_header(&server, 100);

        let second_grant = issue_for(second_source).unwrap();
        let mut projected = Peer::admitted(&endpoint, &second_grant);
        let awaiting_publish =
            server.hold(|event| matches!(event, TestEvent::ProjectionReady(101)));
        projected.measure(&second_grant, 101);
        awaiting_publish.wait();
        let preparation =
            yinz_bus::migration::prepare_update(&senders, &next_operation, active_id, WAIT);
        preparation.unwrap();
        yinz_bus::migration::abort_session(&senders, &next_operation, WAIT).unwrap();
        queued.expect_eof();
        projected.expect_eof();
        drop(awaiting_publish);
        drop(held);
        assert!(
            issue().is_err(),
            "an aborted preparation cannot restore the revoked epoch"
        );
        assert!(!server.events.lock().iter().any(|event| matches!(
            event, TestEvent::Queued(header) if header.measurement.revision == 101
        )));
        active.write_to_pane("after-abort");
        active.wait_for_render("ECHO:ACTIVE-CLIENT:after-abort");
        yinz_ipc::ipc::kill_session_with_completion(&endpoint).unwrap();
        target_thread.join().unwrap();
        return;
    }
    if matches!(scenario, Scenario::Rename | Scenario::FailedRename) {
        let grant = issue().unwrap();
        let mut renamed_peer = Peer::admitted(&endpoint, &grant);
        let failed = scenario == Scenario::FailedRename;
        if failed {
            // Leave existing connections open, but make the socket move fail
            // after Screen moves the checkpoint and revokes the receipt.
            fs::rename(&endpoint, &displaced).unwrap();
        }
        active.send(ClientToServerMsg::Action {
            action: yinz_types::input::actions::Action::RenameSession {
                name: "renamed".into(),
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        });
        renamed_peer.expect_eof();
        if failed {
            let deadline = Instant::now() + WAIT;
            loop {
                match active.reader.recv_server_msg_until(deadline) {
                    IpcRecv::Msg(ServerToClientMsg::LogError { lines }, _) => {
                        assert!(lines.iter().any(|line| line.contains("rename IPC socket")));
                        break;
                    },
                    IpcRecv::Msg(_, _) => {},
                    _ => panic!("ordinary client did not receive the rename error"),
                }
            }
            fs::rename(&displaced, &endpoint).unwrap();
            active.write_to_pane("after-failed-rename");
            active.wait_for_render("ECHO:ACTIVE-CLIENT:after-failed-rename");
        }
        assert!(
            issue().is_err(),
            "renaming must revoke the published endpoint receipt"
        );
        yinz_ipc::ipc::kill_session_with_completion(if failed { &endpoint } else { &renamed })
            .unwrap();
        target_thread.join().unwrap();
        return;
    }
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
    active.send(ClientToServerMsg::TerminalPixelDimensions {
        pixel_dimensions: yinz_ipc::ipc::PixelDimensions {
            character_cell_size: Some(yinz_types::pane_size::SizeInPixels {
                width: 11,
                height: 21,
            }),
            ..Default::default()
        },
    });
    active.write_to_pane("before");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:before");
    // Input echo takes a separate route to Screen. Check the kernel extent after
    // the OS resize observer signals that a backend call has returned.
    let extent = effects.wait_until(
        "the active PTY pixel extent to be applied",
        WAIT,
        |events| {
            let (rows, cols, width, height) = tty_extent();
            (events.contains(&"PTY resize")
                && rows > 0
                && cols > 0
                && width == cols * 11
                && height == rows * 21)
                .then_some((rows, cols, width, height))
        },
    );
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
    effects.lock().clear();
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
            _ => return,
        };
        observed.lock().push(kind);
    })
    .unwrap();
    if scenario == Scenario::InheritedLock {
        let grant = issue().unwrap();
        let held_writer = hold_grant_written(&writer, &grant);
        let mut peer = Peer::admitted(&endpoint, &grant);
        held_writer.wait();
        let held_projection = screen.hold(|revision| *revision == 1);
        peer.measure(&grant, 1);
        held_projection.wait();
        peer.measure(&grant, 2);
        server.wait_for("Server accepted the newer measurement", |event| {
            matches!(event, TestEvent::Measured(2)).then_some(())
        });
        drop(held_projection);
        let expected = NativeProjectionRefusal {
            grant: grant.clone(),
            measurement: 2,
            reason: NativeProjectionRefusalReason::PaneTextUnavailable,
        };
        assert_eq!(queued_refusal(&server, &grant), expected);
        peer.measure(&grant, 3);
        peer.control(
            &grant,
            NativeControlKind::Ack {
                measurement: 2,
                sequence: 1,
                receipt: uuid::Uuid::nil(),
            },
        );
        server.wait_for("measurement after terminal enqueue ignored", |event| {
            matches!(event, TestEvent::IgnoredClosingControl(NativeControlKind::Measure(measurement)) if measurement.revision == 3)
                .then_some(())
        });
        server.wait_for("ACK after terminal enqueue ignored", |event| {
            matches!(
                event,
                TestEvent::IgnoredClosingControl(NativeControlKind::Ack { measurement: 2, .. })
            )
            .then_some(())
        });
        drop(held_writer);
        assert_eq!(
            peer.receive(),
            ServerToClientMsg::NativeUpdateProjectionRefused(expected)
        );
        peer.expect_eof();
        assert!(!screen.events.lock().contains(&3));
        assert!(!server.events.lock().iter().any(|event| matches!(
            event,
            TestEvent::Queued(_) | TestEvent::Written(..) | TestEvent::Ack(..)
        )));
        let mut replay = Peer::connect(&endpoint);
        replay.open(&grant);
        replay.expect_refusal();

        let cancelled = issue().unwrap();
        let held_writer = hold_grant_written(&writer, &cancelled);
        let mut queued = Peer::admitted(&endpoint, &cancelled);
        held_writer.wait();
        queued.measure(&cancelled, 4);
        assert_eq!(queued_refusal(&server, &cancelled).measurement, 4);
        queued.control(&cancelled, NativeControlKind::Cancel);
        queued.expect_eof();
        drop(held_writer);

        trigger_pane(&finish);
        synchronized.wait_until("adopted PTY unlocked inherited output", WAIT, |events| {
            events.contains(&(false, false)).then_some(())
        });
        let retry = issue().unwrap();
        assert!(retry.claim.generation > cancelled.claim.generation);
        let mut peer = Peer::admitted(&endpoint, &retry);
        peer.measure(&cancelled, 99);
        tx.send(ServerInstruction::NativeUpdate(Request::Cancel {
            grant: cancelled,
        }))
        .unwrap();
        let measurement = NativeMeasurement {
            revision: 5,
            cols: 37,
            rows: 12,
            window_pixels: Some([296, 216]),
            cell_pixels: Some([8, 18]),
        };
        peer.control(&retry, NativeControlKind::Measure(measurement));
        let ServerToClientMsg::NativeUpdateBaseline { header, frame } = peer.receive() else {
            panic!("expected a fresh baseline after inherited output unlocked");
        };
        assert_eq!(header.grant, retry);
        assert_eq!(header.measurement, measurement);
        assert_eq!((header.tab, header.pane), (mapped_tab, mapped_pane));
        let frame = decode(&frame).unwrap();
        assert_eq!(
            (frame.header().cols, frame.header().rows, frame.header().seq),
            (37, 12, 1)
        );
        assert!(frame
            .geometry()
            .unwrap()
            .panes
            .iter()
            .any(|pane| pane.focused()));
        let mut cells = vec![WireCell::BLANK; 37 * 12];
        frame.apply(&mut cells, 37, 12);
        let text: String = cells.iter().map(WireCell::character).collect();
        assert!(text.contains("RETRY-TEXT"), "{text:?}");
        peer.ack(&header);
        server.wait_for("fresh grant accepted its own baseline ACK", |event| {
            matches!(
                event,
                TestEvent::Ack(5, _, true) | TestEvent::Written(5, true)
            )
            .then_some(())
        });
        drop(peer);
        active.write_to_pane("after-projection-refusal");
        active.wait_for_render("ECHO:ACTIVE-CLIENT:after-projection-refusal");
        let (response_channel, fence) = channels::bounded(1);
        senders
            .send_to_screen(ScreenInstruction::ListNotifications { response_channel })
            .unwrap();
        fence.recv_timeout(WAIT).unwrap();
        assert!(
            effects.lock().is_empty(),
            "provisional refusal emitted ordinary work"
        );
        assert_eq!(tty_extent(), extent);
        assert_eq!(attachments.watched_source(), Some(active_id));
        assert_eq!(
            target.request(&operation, Command::Inventory)["clients"],
            before["clients"]
        );
        assert_eq!(
            fs::read_to_string(root.join("pane-input")).unwrap(),
            "before\nafter-projection-refusal\n"
        );
        yinz_ipc::ipc::kill_session_with_completion(&endpoint).unwrap();
        target_thread.join().unwrap();
        return;
    }
    let incumbent = issue().unwrap();
    let mut incumbent_peer = Peer::admitted(&endpoint, &incumbent);
    let before_proof = server.hold(|event| matches!(event, TestEvent::BeforeJournalProof));
    let delayed_issue = request_issue(source);
    before_proof.wait();
    active.write_to_pane("during-journal-proof");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:during-journal-proof");
    assert!(delayed_issue
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap_err()
        .contains("expired"));
    let reaped_proof = server.hold(|event| matches!(event, TestEvent::JournalProofReaped));
    drop(before_proof);
    reaped_proof.wait();
    drop(reaped_proof);
    incumbent_peer.measure(&incumbent, 90);
    assert_eq!(incumbent_peer.baseline().grant, incumbent);

    let before_proof = server.hold(|event| matches!(event, TestEvent::BeforeJournalProof));
    let dropped_issue = request_issue(source);
    before_proof.wait();
    drop(dropped_issue);
    let reaped_proof = server.hold(|event| matches!(event, TestEvent::JournalProofReaped));
    drop(before_proof);
    reaped_proof.wait();
    drop(reaped_proof);
    incumbent_peer.measure(&incumbent, 91);
    assert_eq!(incumbent_peer.baseline().grant, incumbent);

    let before_proof = server.hold(|event| matches!(event, TestEvent::BeforeJournalProof));
    let superseded_issue = request_issue(source);
    before_proof.wait();
    let current_issue = request_issue(source);
    assert!(superseded_issue
        .recv_timeout(WAIT)
        .unwrap()
        .unwrap_err()
        .contains("superseded"));
    drop(before_proof);
    let first = current_issue.recv_timeout(WAIT).unwrap().unwrap();
    assert_eq!(first.claim.generation, incumbent.claim.generation + 1);
    incumbent_peer.expect_eof();
    let grant = issue().unwrap();
    assert!(grant.claim.generation > first.claim.generation);
    let refuse = |claim: &NativeGrant| {
        let mut peer = Peer::connect(&endpoint);
        peer.open(claim);
        peer.expect_refusal();
    };
    refuse(&first);
    verify_native_opening_fence(&endpoint, &grant);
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
    wrong.claim.destination.server_instance = uuid::Uuid::new_v4().to_string();
    refuse(&wrong);
    wrong = grant.clone();
    wrong.operation = uuid::Uuid::new_v4().to_string();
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
    peer.send(ClientToServerMsg::TerminalResize {
        new_size: Size { cols: 3, rows: 3 },
    });
    peer.send(ClientToServerMsg::Text(
        "post-grant-input-must-be-ignored\n".into(),
    ));
    peer.write_to_pane("post-grant-action-must-be-ignored");
    peer.send(ClientToServerMsg::AttachWatcherClient {
        terminal_size: SIZE,
    });
    peer.send(ClientToServerMsg::ForwardedReplyFromHost {
        token: 1,
        reply_bytes: b"provisional-reply".to_vec(),
    });
    for (revision, cols, rows, marker) in [
        (1, 30, 10, MARKER),
        (2, 43, 12, "UNFINISHED"),
        (3, 43, 12, "RESET-TEXT"),
    ] {
        if revision == 2 {
            trigger_pane(&finish);
            synchronized.wait_until("adopted synchronized output unlock", WAIT, |events| {
                events.iter().any(|(locked, _)| !locked).then_some(())
            });
        }
        if revision == 3 {
            trigger_pane(&reset);
            synchronized.wait_until(
                "fresh synchronized output lock after reset",
                WAIT,
                |events| {
                    matches!(events.as_slice(), [(true, _), (false, _), (true, _)]).then_some(())
                },
            );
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
        assert!(text.contains(marker), "{text:?}");
        for other in [MARKER, "UNFINISHED", "RESET-TEXT", "REWRITING"] {
            if other != marker {
                assert!(!text.contains(other), "{text:?}");
            }
        }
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
    trigger_pane(&finish);
    synchronized.wait_until("post-reset synchronized output unlock", WAIT, |events| {
        matches!(
            events.as_slice(),
            [(true, _), (false, _), (true, _), (false, _)]
        )
        .then_some(())
    });
    active.write_to_pane("after");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:after");
    assert_eq!(tty_extent(), extent);
    assert_eq!(attachments.watched_source(), Some(active_id));
    assert_eq!(
        fs::read_to_string(root.join("pane-input")).unwrap(),
        "before\nduring-journal-proof\nafter\n"
    );
    assert_eq!(
        target.request(&operation, Command::Inventory)["clients"],
        before["clients"]
    );
    tx.send(ServerInstruction::NativeUpdate(Request::Cancel { grant }))
        .unwrap();
    peer.expect_eof();
    for (revision, cols, rows) in [(4, 65536, 1), (5, 1, 65536)] {
        let retry = issue().unwrap();
        let mut unchecked = Peer::admitted(&endpoint, &retry);
        unchecked.control(
            &retry,
            NativeControlKind::Measure(NativeMeasurement {
                revision,
                cols,
                rows,
                window_pixels: None,
                cell_pixels: None,
            }),
        );
        unchecked.expect_eof();
        assert!(
            !screen.events.lock().contains(&revision),
            "invalid viewport reached Screen projection"
        );
    }

    verify_writer_races(
        &endpoint,
        || issue().unwrap(),
        &tx,
        &inbox,
        &server,
        &writer,
        &screen,
        &mut active,
        active_id,
    );

    // After the grant is flushed, a peer that never measures has no pending
    // write. Wait for EOF before issuing anything that could wake Server.
    let before_issue = Instant::now();
    let idle = issue().unwrap();
    let mut idle_peer = Peer::admitted(&endpoint, &idle);
    idle_peer.expect_eof();
    assert!(before_issue.elapsed() >= ATTEMPT_LIFETIME);
    refuse(&idle);

    let retry = issue().unwrap();
    assert!(retry.claim.generation > idle.claim.generation);
    let mut retried = Peer::admitted(&endpoint, &retry);
    retried.measure(&retry, 33);
    let header = retried.baseline();
    assert_eq!(header.grant, retry);
    assert_eq!(header.measurement.revision, 33);
    retried.ack(&header);
    server.wait_for("retry after idle expiry accepted its ACK", |event| {
        matches!(
            event,
            TestEvent::Ack(33, _, true) | TestEvent::Written(33, true)
        )
        .then_some(())
    });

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
    let hold_bulk_writer = hold_grant_written(&writer, &grant);
    let mut bulk = Peer::admitted(&endpoint, &grant);
    hold_bulk_writer.wait();
    bulk.measure(&grant, 110);
    queued_header(&server, 110);
    let (reply, targets) = channels::bounded(1);
    tx.send(ServerInstruction::GetDisconnectTargets(active_id, reply))
        .unwrap();
    let targets = targets.recv_timeout(WAIT).unwrap();
    assert_eq!(targets, vec![bootstrap]);
    tx.send(ServerInstruction::DisconnectAllClientsExcept(active_id))
        .unwrap();
    bulk.expect_eof();
    drop(hold_bulk_writer);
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
    verify_ordinary_opening_recovery(&endpoint);

    let grant = issue().unwrap();
    let (mut shutdown_peer, mut raw) = peer_with_raw_stream(&endpoint, &grant);
    let hold_shutdown_writer =
        writer.hold(|event| matches!(event, ProvisionalWriterEvent::PrefixWritten));
    shutdown_peer.measure(&grant, 111);
    hold_shutdown_writer.wait();
    read_baseline_prefix(&mut raw);
    yinz_ipc::ipc::kill_session_with_completion(&endpoint).unwrap();
    assert_eq!(
        raw.read(&mut [0]).unwrap(),
        0,
        "shutdown appended bytes to a partial baseline"
    );
    let drained = writer.wait_for(
        "ordinary drain finished while the provisional writer was held",
        |event| match event {
            ProvisionalWriterEvent::ShutdownDrain(drained) => Some(*drained),
            _ => None,
        },
    );
    assert!(
        drained,
        "the partial provisional write held the ordinary shutdown drain"
    );
    drop(hold_shutdown_writer);
    target_thread.join().unwrap();
}

/// Attach with native rendering, as a window does, and return the first frame's text
/// and focused-pane state. The frame is acknowledged only when `acknowledge` is set.
fn attach_native(peer: &mut Peer, assets: CliAssets) -> (String, bool, u64) {
    use yinz_types::render_negotiation::{Decision, Offer, Request as Negotiation};
    use yinz_types::structured_render::{decode, WireCell};
    peer.send(ClientToServerMsg::AttachClient {
        cli_assets: assets,
        tab_number_to_focus: None,
        pane_to_focus: None,
    });
    let deadline = Instant::now() + WAIT;
    loop {
        match peer.reader.recv_native_server_msg(Some(deadline)) {
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => peer.send(
                ClientToServerMsg::NativeRenderRequest(Negotiation::Offer(Offer::reader(None))),
            ),
            IpcRecv::Msg(ServerToClientMsg::NativeRenderResult(decision), _) => {
                assert!(matches!(decision, Decision::Selected(_)), "{decision:?}");
            },
            IpcRecv::Msg(ServerToClientMsg::RenderFrame { frame }, _) => {
                let frame = decode(&frame).unwrap();
                let (cols, rows) = (
                    usize::from(frame.header().cols),
                    usize::from(frame.header().rows),
                );
                let mut cells = vec![WireCell::default(); cols * rows];
                frame.apply(&mut cells, cols, rows);
                let text = cells
                    .iter()
                    .filter_map(|cell| char::from_u32(cell.ch))
                    .collect();
                let focused = frame
                    .geometry()
                    .is_some_and(|geometry| geometry.panes.iter().any(|pane| pane.focused()));
                return (text, focused, frame.header().seq);
            },
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                panic!("promotion refused: {exit_reason:?}")
            },
            IpcRecv::Msg(..) => {},
            _ => panic!("the promoted attachment did not render"),
        }
    }
}

fn resumed_clients(inventory: &serde_json::Value) -> Vec<serde_json::Value> {
    inventory["clients"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|client| !client["resumed"].is_null())
        .cloned()
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "the scenario's live fixtures, passed through once"
)]
fn verify_native_promotion(
    endpoint: &Path,
    operation: &str,
    source: ClientId,
    mapped: (yinz_types::internal_ids::TabId, yinz_types::pane_id::PaneId),
    issue: impl Fn() -> NativeGrant,
    target: &mut Peer,
    before: &serde_json::Value,
    attachments: &envs::SessionState,
    retirement: Retirement,
    retire: &dyn Fn(&mut Peer),
) {
    use yinz_client::update::native_attach::{Progress, ProvisionalAttachment};
    use yinz_types::update_client::NativePromotion;
    let mut inventory = |operation: &str| target.request(operation, Command::Inventory);
    let refused =
        |assets: CliAssets, first: bool, inventory: &mut dyn FnMut(&str) -> serde_json::Value| {
            let mut peer = Peer::connect(endpoint);
            peer.send(if first {
                ClientToServerMsg::FirstClientConnected { cli_assets: assets }
            } else {
                ClientToServerMsg::AttachClient {
                    cli_assets: assets,
                    tab_number_to_focus: None,
                    pane_to_focus: None,
                }
            });
            peer.expect_ordinary_refusal();
            assert_eq!(inventory(operation)["clients"], before["clients"]);
        };
    let original = (operation.to_owned(), source);
    let grant = issue();
    // Once the destination issued a claim, the original's restored state needs a ticket.
    refused(
        CliAssets {
            terminal_window_size: SIZE,
            update_resume: Some(original.clone()),
            ..Default::default()
        },
        false,
        &mut inventory,
    );
    let forged = NativePromotion {
        grant: grant.clone(),
        measurement: 1,
        sequence: 1,
        receipt: uuid::Uuid::new_v4(),
    };
    let ticketed = |ticket: NativePromotion| CliAssets {
        terminal_window_size: SIZE,
        update_resume: Some(original.clone()),
        native_promotion: Some(ticket),
        ..Default::default()
    };
    refused(ticketed(forged.clone()), false, &mut inventory);
    refused(ticketed(forged), true, &mut inventory);

    let deadline = Instant::now() + WAIT;
    let (mut driver, mut receiver) = ProvisionalAttachment::open(
        yinz_ipc::consts::ipc_connect(endpoint).unwrap(),
        grant.clone(),
        CliAssets {
            terminal_window_size: Size { cols: 30, rows: 10 },
            ..Default::default()
        },
        deadline,
    )
    .unwrap();
    let (stale, _) = driver
        .first_baseline(&mut receiver, deadline, || {
            (30, 10, Some([240, 180]), Some([8, 18]))
        })
        .unwrap();
    assert_eq!((stale.tab, stale.pane), mapped);
    driver
        .measure(31, 10, Some([248, 180]), Some([8, 18]))
        .unwrap()
        .unwrap();
    let (header, frame) = loop {
        match driver
            .observe(receiver.recv_server_msg_until(deadline))
            .unwrap()
        {
            Progress::Baseline { header, frame } => break (header, frame),
            Progress::Ignored => {},
            Progress::Granted => panic!("duplicate grant"),
        }
    };
    assert_eq!(header.measurement.revision, 2);
    assert_eq!((header.tab, header.pane), mapped);
    let baseline = yinz_types::structured_render::decode(&frame).unwrap();
    assert_eq!((baseline.header().cols, baseline.header().rows), (31, 10));
    // Neither a superseded baseline nor a mismatched original promotes, and neither
    // spends the attempt.
    refused(
        ticketed(NativePromotion::acknowledging(&stale)),
        false,
        &mut inventory,
    );
    let mut mismatched = ticketed(NativePromotion::acknowledging(&header));
    mismatched.update_resume = Some((operation.to_owned(), ClientId::new(source.get() + 1)));
    refused(mismatched, false, &mut inventory);

    let ticket = driver.acknowledge(&header).unwrap();
    // Sent at once: the ticket itself carries the acknowledgement, so the order in
    // which the ACK and this opening reach the server loop cannot refuse it.
    let mut promoted = Peer::connect(endpoint);
    let (text, focused, seq) = attach_native(
        &mut promoted,
        driver
            .promotion_assets(CliAssets {
                terminal_window_size: Size { cols: 31, rows: 10 },
                ..Default::default()
            })
            .unwrap(),
    );
    assert!(text.contains("UNFINISHED"), "{text:?}");
    assert!(!text.contains("ACTIVE-CLIENT"), "{text:?}");
    assert!(focused, "the mapped pane is focused");
    assert!(
        receiver.recv_server_msg_until(deadline).is_eof(),
        "promotion retires the provisional socket"
    );
    driver.release();
    assert!(
        resumed_clients(&inventory(operation)).is_empty(),
        "resumed before the window acknowledged a frame"
    );
    promoted.send(ClientToServerMsg::RenderFrameAck { seq });
    let identity = promoted.request(operation, Command::Identity);
    let public_id = u32::try_from(identity["requesting_client"].as_u64().unwrap()).unwrap();
    let promoted_id = attachments
        .resolve_client(ClientId::new(public_id))
        .unwrap();
    let resumed = loop {
        let resumed = resumed_clients(&inventory(operation));
        if !resumed.is_empty() {
            break resumed;
        }
        assert!(
            Instant::now() < deadline,
            "promotion was never reported resumed"
        );
        thread::park_timeout(Duration::from_millis(10));
    };
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0]["id"], serde_json::to_value(promoted_id).unwrap());
    assert_eq!(
        resumed[0]["resumed"],
        serde_json::to_value(&original).unwrap()
    );
    let after = inventory(operation);
    refused_after(endpoint, ticketed(ticket));
    refused_after(
        endpoint,
        CliAssets {
            terminal_window_size: SIZE,
            update_resume: Some(original),
            ..Default::default()
        },
    );
    assert_eq!(inventory(operation)["clients"], after["clients"]);
    verify_native_transitions(
        endpoint,
        operation,
        source,
        &grant,
        &mut promoted,
        promoted_id,
        target,
        retirement,
        retire,
    );
    promoted.send(ClientToServerMsg::ClientExited);
}

/// The decision a promoted successor gets for one transition (#257).
fn transition(
    peer: &mut Peer,
    grant: &NativeGrant,
    transition: yinz_types::update_client::NativeTransition,
) -> Result<(), yinz_types::update_client::NativeTransitionRefusal> {
    peer.send(ClientToServerMsg::NativeTransition(
        yinz_types::update_client::NativeTransitionRequest {
            grant: grant.clone(),
            transition,
        },
    ));
    let deadline = Instant::now() + WAIT;
    loop {
        match peer.reader.recv_native_server_msg(Some(deadline)) {
            IpcRecv::Msg(ServerToClientMsg::NativeTransitionDecision(decision), _) => {
                assert_eq!(decision.transition, transition);
                return decision.result;
            },
            IpcRecv::Msg(..) => {},
            _ => panic!("no decision for {transition:?}"),
        }
    }
}

/// The server's validity points for a promoted successor: readiness observed, consume
/// authorized, activate authorized, each refused with a typed reason once the successor is
/// detached, superseded or retired. Native participants are reported as such.
#[expect(
    clippy::too_many_arguments,
    reason = "the scenario's live fixtures, passed through once"
)]
fn verify_native_transitions(
    endpoint: &Path,
    operation: &str,
    source: ClientId,
    grant: &NativeGrant,
    promoted: &mut Peer,
    promoted_id: ClientId,
    target: &mut Peer,
    retirement: Retirement,
    retire: &dyn Fn(&mut Peer),
) {
    use yinz_types::update_client::{NativeTransition as T, NativeTransitionRefusal as R};
    // native_participant_*: the promotion carried the participant revision and source-update
    // support, which reach the inventory as an ordinary attachment's assets do (#259).
    let inventory = target.request(operation, Command::Inventory);
    let entry = inventory["clients"]
        .as_array()
        .unwrap()
        .iter()
        .find(|client| client["id"] == serde_json::to_value(promoted_id).unwrap())
        .cloned()
        .unwrap();
    assert_eq!(entry["supports_update"], true, "{entry}");
    assert_eq!(entry["native_update"], true, "{entry}");
    assert_eq!(entry["supports_source_update"], true, "{entry}");
    // native_remote_*: this promotion was local, so it is not a remote participant; a remote
    // window's participant opening is reported as one (#260).
    assert_eq!(entry["native_remote"], false, "{entry}");
    let mut remote = Peer::connect(endpoint);
    attach_native(
        &mut remote,
        CliAssets {
            terminal_window_size: SIZE,
            native_participant: Some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION),
            native_remote: true,
            supports_source_update: true,
            ..Default::default()
        },
    );
    let inventory = target.request(operation, Command::Inventory);
    let remotes: Vec<_> = inventory["clients"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|client| client["native_remote"] == true)
        .cloned()
        .collect();
    assert_eq!(remotes.len(), 1, "{inventory}");
    assert_eq!(remotes[0]["native_update"], true, "{inventory}");
    assert_eq!(remotes[0]["supports_source_update"], true, "{inventory}");
    remote.send(ClientToServerMsg::ClientExited);
    // native_transition_*: activation needs an authorized consume first.
    assert_eq!(transition(promoted, grant, T::Activate), Err(R::Stage));
    let mut other = grant.clone();
    other.claim.attempt = uuid::Uuid::new_v4();
    assert_eq!(transition(promoted, &other, T::Consume), Err(R::Mismatch));
    // An ordinary attachment never promoted from this grant is not a successor.
    let mut plain = Peer::connect(endpoint);
    attach_native(
        &mut plain,
        CliAssets {
            terminal_window_size: SIZE,
            ..Default::default()
        },
    );
    assert_eq!(transition(&mut plain, grant, T::Consume), Err(R::Detached));
    plain.send(ClientToServerMsg::ClientExited);
    let no_grant_follows = |target: &mut Peer| {
        assert!(
            target
                .request_result(operation, Command::NativeGrant { client: source })
                .is_err(),
            "no grant can follow a revoked epoch"
        );
    };
    match retirement {
        Retirement::AfterSupersession(_) => {},
        Retirement::BeforeConsume(_) => {
            // Readiness was observed (V1); the session retires before consume (V2). The
            // stale consume is refused, so the record stays whole for a newer attempt from
            // another destination.
            retire(target);
            assert_eq!(transition(promoted, grant, T::Consume), Err(R::Retired));
            assert_eq!(
                transition(promoted, grant, T::Activate),
                Err(R::Stage),
                "nothing was consumed, so there is nothing to activate"
            );
            assert_eq!(transition(promoted, grant, T::Consume), Err(R::Retired));
            no_grant_follows(target);
            return;
        },
        Retirement::BeforeActivate(_) => {
            // Consume was authorized (V2); the session retires before activate (V3). The
            // lease is never activated, so it returns to released for a claimant within grace.
            assert_eq!(transition(promoted, grant, T::Consume), Ok(()));
            retire(target);
            assert_eq!(transition(promoted, grant, T::Activate), Err(R::Retired));
            assert_eq!(
                transition(promoted, grant, T::Consume),
                Err(R::Retired),
                "a replay is refused once the epoch is revoked"
            );
            no_grant_follows(target);
            return;
        },
    }
    assert_eq!(transition(promoted, grant, T::Consume), Ok(()));
    assert_eq!(
        transition(promoted, grant, T::Consume),
        Ok(()),
        "a replayed decision is idempotent while the epoch lives"
    );
    // native_grant_*: the coordinator's grant for the same original supersedes this one.
    let newer: NativeGrant =
        serde_json::from_value(target.request(operation, Command::NativeGrant { client: source }))
            .unwrap();
    assert!(newer.claim.generation > grant.claim.generation);
    assert_eq!(transition(promoted, grant, T::Activate), Err(R::Superseded));
    // Retirement revokes the epoch for good: every later decision and grant is refused.
    retire(target);
    assert_eq!(transition(promoted, grant, T::Activate), Err(R::Retired));
    assert_eq!(transition(promoted, grant, T::Consume), Err(R::Retired));
    no_grant_follows(target);
}

/// A replayed ticket or a ticketless reattach after promotion is refused.
fn refused_after(endpoint: &Path, assets: CliAssets) {
    let mut peer = Peer::connect(endpoint);
    peer.send(ClientToServerMsg::AttachClient {
        cli_assets: assets,
        tab_number_to_focus: None,
        pane_to_focus: None,
    });
    peer.expect_ordinary_refusal();
}

fn encode_opening(message: ClientToServerMsg, owner: Option<Vec<u8>>) -> Vec<u8> {
    use prost::Message;
    use yinz_ipc::client_server_contract::client_server_contract::ClientToServerMsg as Wire;
    let mut wire = Wire::try_from(message).unwrap();
    wire.attachment_generation = owner;
    wire.encode_to_vec()
}

fn ordinary_opening() -> ClientToServerMsg {
    ClientToServerMsg::AttachClient {
        cli_assets: CliAssets {
            terminal_window_size: SIZE,
            ..Default::default()
        },
        tab_number_to_focus: Some(TabNumber::new(2)),
        pane_to_focus: None,
    }
}

fn pipeline_openings(endpoint: &Path, first: &[u8], second: &[u8]) -> Peer {
    use std::io::Write;
    let mut stream = yinz_ipc::consts::ipc_connect(endpoint).unwrap();
    let mut packet = Vec::new();
    for frame in [first, second] {
        packet.extend(u32::try_from(frame.len()).unwrap().to_le_bytes());
        packet.extend_from_slice(frame);
    }
    stream.write_all(&packet).unwrap();
    Peer::from_stream(stream)
}

fn verify_native_opening_fence(endpoint: &Path, grant: &NativeGrant) {
    let ordinary = encode_opening(ordinary_opening(), None);
    let native = encode_opening(Peer::opening(grant), None);
    for bad_opening in [
        vec![0x42, 2, 0x0a, 8],                         // truncated assets
        vec![0x02, 0, 0x42, 5, 0x0a, 3, 0xd2, 1, 0],    // field zero before a claim marker
        [&[0x0c][..], &native].concat(),                // stray EndGroup before a complete claim
        [&[0x73, 0x02, 0, 0x74][..], &native].concat(), // invalid field inside a bounded group
        [&ordinary[..], &native].concat(),
        [&native[..], &ordinary].concat(),
        encode_opening(Peer::opening(grant), Some(vec![])),
        encode_opening(Peer::opening(grant), Some(vec![0; 16])),
    ] {
        pipeline_openings(endpoint, &bad_opening, &ordinary).expect_refusal();
    }
}

fn verify_ordinary_opening_recovery(endpoint: &Path) {
    let opening = encode_opening(ordinary_opening(), None);
    let malformed = [&[0x0c, 0x73, 0x02, 0, 0x74][..], &opening].concat();
    let mut ordinary = pipeline_openings(endpoint, &malformed, &opening);
    let deadline = Instant::now() + WAIT;
    loop {
        match ordinary.reader.recv_server_msg_until(deadline) {
            IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => break,
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                panic!("ordinary opening was refused: {exit_reason:?}");
            },
            IpcRecv::Msg(_, _) => {},
            _ => panic!("ordinary opening did not receive Connected"),
        }
    }
    ordinary.wait_for_render("ACTIVE-CLIENT");
    ordinary.write_to_pane("fresh-ordinary-attachment");
    ordinary.wait_for_render("ECHO:ACTIVE-CLIENT:fresh-ordinary-attachment");
}

fn queued_header(server: &Probe<TestEvent>, revision: u64) -> NativeBaselineHeader {
    server.wait_for(
        "Server queued the correlated baseline",
        |event| match event {
            TestEvent::Queued(header) if header.measurement.revision == revision => {
                Some(header.clone())
            },
            _ => None,
        },
    )
}

fn queued_refusal(server: &Probe<TestEvent>, grant: &NativeGrant) -> NativeProjectionRefusal {
    server.wait_for(
        "Server queued the exact terminal refusal",
        |event| match event {
            TestEvent::RefusalQueued(refusal) if &refusal.grant == grant => Some(refusal.clone()),
            _ => None,
        },
    )
}

fn peer_with_raw_stream(endpoint: &Path, grant: &NativeGrant) -> (Peer, Stream) {
    use yinz_ipc::ipc::IpcStream;
    let raw = yinz_ipc::consts::ipc_connect(endpoint).unwrap();
    raw.set_read_timeout(Some(WAIT)).unwrap();
    let mut peer = Peer::from_stream(raw.try_clone().unwrap());
    peer.expect_grant(grant);
    (peer, raw)
}

fn read_baseline_prefix(raw: &mut Stream) {
    let mut prefix = [0; 4];
    raw.read_exact(&mut prefix).unwrap();
    assert!(u32::from_le_bytes(prefix) > 0);
}

fn hold_grant_written(writer: &Probe<ProvisionalWriterEvent>, grant: &NativeGrant) -> Barrier {
    let grant = grant.clone();
    writer.hold(move |event| {
        matches!(event, ProvisionalWriterEvent::GrantWritten(written) if *written == grant)
    })
}

fn verify_writer_races(
    endpoint: &Path,
    issue: impl Fn() -> NativeGrant,
    tx: &SenderWithContext<ServerInstruction>,
    inbox: &channels::Sender<(ServerInstruction, yinz_types::diagnostics::ErrorContext)>,
    server: &Probe<TestEvent>,
    writer: &Probe<ProvisionalWriterEvent>,
    screen: &Probe<u64>,
    active: &mut Peer,
    active_id: ClientId,
) {
    let grant = issue();
    let held_writer = hold_grant_written(writer, &grant);
    let mut peer = Peer::admitted(endpoint, &grant);
    held_writer.wait();
    peer.measure(&grant, 10);
    queued_header(server, 10);
    let cancel = server.hold(|event| matches!(event, TestEvent::BeforeCancel));
    tx.send(ServerInstruction::NativeUpdate(Request::Cancel { grant }))
        .unwrap();
    cancel.wait();
    let capacity = inbox.capacity().unwrap();
    let (reply, fence) = channels::bounded(capacity);
    while inbox
        .try_send((
            ServerInstruction::GetDisconnectTargets(active_id, reply.clone()),
            Default::default(),
        ))
        .is_ok()
    {}
    assert_eq!(inbox.len(), capacity);
    drop(cancel);
    peer.expect_eof();
    fence.recv_timeout(WAIT).unwrap();
    active.write_to_pane("after-full-inbox-cancel");
    active.wait_for_render("ECHO:ACTIVE-CLIENT:after-full-inbox-cancel");
    drop(held_writer);

    let grant = issue();
    let held_writer = hold_grant_written(writer, &grant);
    let mut peer = Peer::admitted(endpoint, &grant);
    held_writer.wait();
    peer.measure(&grant, 20);
    let stale = queued_header(server, 20);
    peer.measure(&grant, 21);
    server.wait_for("new measurement superseded the queued write", |event| {
        matches!(event, TestEvent::Measured(21)).then_some(())
    });
    peer.ack(&stale);
    server.wait_for("stale receipt ignored", |event| {
        matches!(event, TestEvent::Ack(20, false, false)).then_some(())
    });
    drop(held_writer);
    writer.wait_for("superseded before write", |event| {
        matches!(
            event,
            ProvisionalWriterEvent::BeforeCompletion(WriteResult::SupersededBeforeWrite)
        )
        .then_some(())
    });
    let header = peer.baseline();
    assert_eq!(
        header.measurement.revision, 21,
        "older baseline reached the socket"
    );
    server.wait_for("full write with no ACK", |event| {
        matches!(event, TestEvent::Written(21, false)).then_some(())
    });
    peer.ack(&header);
    server.wait_for("ACK after the write completed", |event| {
        matches!(event, TestEvent::Ack(21, false, true)).then_some(())
    });

    let hold_projection = screen.hold(|revision| *revision == 22);
    peer.measure(&grant, 22);
    hold_projection.wait();
    peer.measure(&grant, 23);
    server.wait_for(
        "new measurement superseded the projected baseline",
        |event| matches!(event, TestEvent::Measured(23)).then_some(()),
    );
    let hold_completion = writer.hold(|event| {
        matches!(
            event,
            ProvisionalWriterEvent::BeforeCompletion(WriteResult::Written)
        )
    });
    drop(hold_projection);
    let header = peer.baseline();
    assert_eq!(
        header.measurement.revision, 23,
        "obsolete projection reached the socket"
    );
    hold_completion.wait();
    peer.ack(&header);
    server.wait_for("early ACK latched without readiness", |event| {
        matches!(event, TestEvent::Ack(23, true, false)).then_some(())
    });
    drop(hold_completion);
    server.wait_for("write completion applied the latched ACK", |event| {
        matches!(event, TestEvent::Written(23, true)).then_some(())
    });

    let failed = issue();
    peer.expect_eof();
    let (mut peer, mut raw) = peer_with_raw_stream(endpoint, &failed);
    let hold_prefix = writer.hold(|event| matches!(event, ProvisionalWriterEvent::PrefixWritten));
    peer.measure(&failed, 30);
    let header = queued_header(server, 30);
    hold_prefix.wait();
    read_baseline_prefix(&mut raw);
    peer.ack(&header);
    server.wait_for("ACK for the partial envelope stayed pending", |event| {
        matches!(event, TestEvent::Ack(30, true, false)).then_some(())
    });
    peer.measure(&failed, 31);
    server.wait_for("new measurement during the partial write", |event| {
        matches!(event, TestEvent::Measured(31)).then_some(())
    });
    let Stream::UdSocket(socket) = &raw;
    nix::sys::socket::shutdown(socket.as_fd().as_raw_fd(), nix::sys::socket::Shutdown::Read)
        .unwrap();
    drop(hold_prefix);
    writer.wait_for("transport failure after a stale partial write", |event| {
        matches!(
            event,
            ProvisionalWriterEvent::BeforeCompletion(WriteResult::Failed)
        )
        .then_some(())
    });
    let retry = issue();
    let mut peer = Peer::admitted(endpoint, &retry);
    peer.ack(&header);
    peer.measure(&retry, 32);
    let header = peer.baseline();
    assert_eq!(header.grant, retry);
    assert_eq!(header.measurement.revision, 32);
    server.wait_for("replacement wrote its own baseline", |event| {
        matches!(event, TestEvent::Written(32, false)).then_some(())
    });
    peer.ack(&header);
    server.wait_for("replacement accepted its own ACK", |event| {
        matches!(event, TestEvent::Ack(32, false, true)).then_some(())
    });
}
