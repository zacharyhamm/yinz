//! The real coordinator restarting native participant windows (#257).
//!
//! A scripted native window stands in for the graphical client, whose App-level restart and
//! admission have their own tests in yinz-native-terminal. It attaches over real IPC with the
//! native participant revision, serves participant requests through the production client
//! helpers, answers the two restart phases, and starts a successor that opens the
//! destination's provisional socket, applies and acknowledges the baseline and promotes, as
//! the graphical successor does. Every server and the coordinator are production code.
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use yinz_client::update::native_attach::ProvisionalAttachment;
use yinz_types::input::cli_assets::CliAssets;
use yinz_types::update_client::{NativeGrant, NATIVE_PARTICIPANT_REVISION};

const SIZE: yinz_types::pane_size::Size = yinz_types::pane_size::Size { cols: 80, rows: 24 };

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Plan {
    Succeed,
    /// Refuse the prepare phase, as a window whose probe failed does, then reconnect.
    RefusePrepare,
    /// Reply Restarting, then fail the exec: reconnect as a participant.
    FailExec,
}

#[derive(Debug)]
enum Event {
    Prepared {
        named: Option<PathBuf>,
        record: PathBuf,
    },
    Launched,
    Promoted,
}

struct Window {
    receiver: IpcReceiverWithContext<ServerToClientMsg>,
    sender: IpcSenderWithContext<ClientToServerMsg>,
}

impl Window {
    fn attach(socket: &Path, assets: CliAssets) -> Self {
        let receiver = IpcReceiverWithContext::new(yinz_ipc::consts::ipc_connect(socket).unwrap());
        let mut sender = receiver.get_sender().unwrap();
        sender
            .send_client_msg(ClientToServerMsg::AttachClient {
                cli_assets: assets,
                tab_number_to_focus: None,
                pane_to_focus: None,
            })
            .unwrap();
        Self { receiver, sender }
    }

    fn send(&mut self, message: ClientToServerMsg) -> bool {
        self.sender.send_client_msg(message).is_ok()
    }

    fn reply(&mut self, token: String, result: Result<ClientReply, String>) -> bool {
        self.send(ClientToServerMsg::UpdateReply(
            yinz_types::update_client::Reply { token, result },
        ))
    }

    /// The next message for the window's own loop, after the attachment's rendering chores.
    fn next(&mut self, stop: &AtomicBool) -> Option<ServerToClientMsg> {
        use yinz_types::render_negotiation::{Offer, Request as Negotiation};
        while !stop.load(Ordering::Relaxed) {
            let deadline = Instant::now() + Duration::from_millis(100);
            match self.receiver.recv_native_server_msg(Some(deadline)) {
                IpcRecv::Msg(ServerToClientMsg::Connected { .. }, _) => {
                    self.send(ClientToServerMsg::NativeRenderRequest(Negotiation::Offer(
                        Offer::reader(None),
                    )));
                },
                IpcRecv::Msg(ServerToClientMsg::RenderFrame { frame }, _) => {
                    let seq = yinz_types::structured_render::decode(&frame)
                        .unwrap()
                        .header()
                        .seq;
                    self.send(ClientToServerMsg::RenderFrameAck { seq });
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { .. }, _) | IpcRecv::Eof => return None,
                IpcRecv::Msg(message, _) => return Some(message),
                _ => {},
            }
        }
        None
    }
}

fn participant_assets() -> CliAssets {
    CliAssets {
        terminal_window_size: SIZE,
        native_participant: Some(NATIVE_PARTICIPANT_REVISION),
        retains_source_on_switch: true,
        ..Default::default()
    }
}

/// A scripted native participant window and every window it reconnects or launches.
struct Scripted {
    socket: PathBuf,
    binary: PathBuf,
    data: PathBuf,
    records: PathBuf,
    events: mpsc::Sender<Event>,
    stop: Arc<AtomicBool>,
}

impl Scripted {
    fn spawn(self: &Arc<Self>, plan: Plan) -> std::thread::JoinHandle<()> {
        let this = self.clone();
        std::thread::spawn(move || this.run(plan))
    }

    fn run(self: Arc<Self>, plan: Plan) {
        let mut window = Window::attach(&self.socket, participant_assets());
        let mut updates = yinz_client::update::Updates::new(Some(self.data.clone()));
        updates.set_test_executable(self.binary.clone());
        while let Some(message) = window.next(&self.stop) {
            let ServerToClientMsg::UpdateRequest(request) = message else {
                continue;
            };
            match request.request {
                ClientRequest::Restart {
                    native: Some(native),
                    operation,
                    source_client,
                    ..
                } => {
                    if plan == Plan::RefusePrepare {
                        window.reply(
                            request.token,
                            Err("unsupported-executable: scripted probe refusal".into()),
                        );
                        // The refusing window reconnects to the replacement as a participant.
                        self.spawn(Plan::Succeed);
                        continue;
                    }
                    let record = native
                        .record
                        .clone()
                        .unwrap_or_else(|| self.write_record(&operation, source_client));
                    let _ = self.events.send(Event::Prepared {
                        named: native.record,
                        record: record.clone(),
                    });
                    window.reply(request.token, Ok(ClientReply::NativePrepared { record }));
                },
                ClientRequest::NativeLaunch { grant, .. } => {
                    window.reply(request.token, Ok(ClientReply::Restarting));
                    let _ = self.events.send(Event::Launched);
                    window.send(ClientToServerMsg::ClientExited);
                    if plan == Plan::FailExec {
                        self.spawn(Plan::Succeed);
                    } else {
                        let this = self.clone();
                        std::thread::spawn(move || this.successor(grant));
                    }
                    return;
                },
                request_body => {
                    let request = yinz_types::update_client::Request {
                        token: request.token,
                        request: request_body,
                    };
                    updates
                        .reply_to(1, request, |reply| {
                            anyhow::ensure!(window.send(ClientToServerMsg::UpdateReply(reply)));
                            Ok(())
                        })
                        .unwrap();
                },
            }
        }
    }

    fn write_record(&self, operation: &str, original: ClientId) -> PathBuf {
        use yinz_client::update::resume::{BoundRecord, ExecutableIdentity, Executables};
        let image = ExecutableIdentity::of_path(&self.binary).unwrap();
        BoundRecord::create_in(
            &self.records,
            uuid::Uuid::parse_str(operation).unwrap(),
            original,
            Executables {
                forward: image,
                rollback: image,
            },
            &serde_json::json!({ "scripted": true }),
        )
        .unwrap()
        .hand_off()
    }

    /// Present the grant, apply and acknowledge the baseline, promote, and answer readiness.
    fn successor(self: Arc<Self>, grant: NativeGrant) {
        let deadline = Instant::now() + TIMEOUT;
        let (mut driver, mut receiver) = ProvisionalAttachment::open(
            yinz_ipc::consts::ipc_connect(&self.socket).unwrap(),
            grant.clone(),
            CliAssets {
                terminal_window_size: SIZE,
                ..Default::default()
            },
            deadline,
        )
        .unwrap();
        let (header, _) = driver
            .first_baseline(&mut receiver, deadline, || {
                (80, 24, Some([640, 432]), Some([8, 18]))
            })
            .unwrap();
        driver.acknowledge(&header).unwrap();
        let assets = driver
            .promotion_assets(CliAssets {
                terminal_window_size: SIZE,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(assets.native_participant, Some(NATIVE_PARTICIPANT_REVISION));
        let mut window = Window::attach(&self.socket, assets);
        let mut provisional = Some(driver);
        while let Some(message) = window.next(&self.stop) {
            if let Some(driver) = provisional.take() {
                driver.release();
                let _ = self.events.send(Event::Promoted);
            }
            if let ServerToClientMsg::UpdateRequest(request) = message {
                let result = match request.request {
                    ClientRequest::Ready {
                        operation,
                        source_client,
                    } if operation == grant.operation && source_client == grant.source_client => {
                        Ok(ClientReply::Resumed {
                            operation,
                            source_client,
                        })
                    },
                    other => Err(format!("the successor does not answer {other:?}")),
                };
                window.reply(request.token, result);
            }
        }
    }
}

struct Scenario {
    fixture: Fixture,
    operation: String,
    scripted: Arc<Scripted>,
    events: mpsc::Receiver<Event>,
    native: ClientId,
    /// What the worker's recovery error must name, when not `--resume-client`.
    recovery_error: Option<String>,
    _first: Attached,
}

impl Drop for Scenario {
    fn drop(&mut self) {
        self.scripted.stop.store(true, Ordering::Relaxed);
    }
}

impl Scenario {
    /// One ordinary terminal client and one scripted native window, with the worktree's
    /// executable staged as the prerelease every client installs.
    fn start(plan: Plan) -> Self {
        use sha2::{Digest, Sha256};
        let fixture = Fixture::new();
        // Panes must sit in transferable pty hosts for the session to migrate.
        fs::write(
            fixture.root.path().join("config.kdl"),
            "detachable_panes true\nmirror_session false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\n",
        )
        .unwrap();
        fixture.start();
        let first = Attached::start(&fixture);
        first.wait_for("READY-first");
        let operation = uuid::Uuid::new_v4().to_string();
        let records = fixture.root.path().join("records");
        yinz_runtime::shared::ensure_secure_dir(&records).unwrap();
        let (events, receive) = mpsc::channel();
        let scripted = Arc::new(Scripted {
            socket: fixture.socket(),
            binary: fixture.binary.clone(),
            data: fixture.data.clone(),
            records,
            events,
            stop: Arc::new(AtomicBool::new(false)),
        });
        scripted.spawn(plan);
        let mut source = Peer::connect(&fixture.socket());
        let native = wait_for_native(&mut source, &operation, |_| true);
        fixture.prepare(&operation);
        let release = crate::update::Release {
            channel: yinz_types::session_update::ReleaseChannel::Prerelease,
            source: None,
            tag_name: yinz_runtime::consts::VERSION.into(),
            assets: vec![],
        };
        let receipts = fixture
            .data
            .join("updates")
            .join(&operation)
            .join("participants");
        fs::create_dir_all(&receipts).unwrap();
        let executable = fixture.binary.canonicalize().unwrap();
        let key = crate::update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
        fs::write(
            receipts.join(format!("{key}.json")),
            serde_json::to_vec(&release).unwrap(),
        )
        .unwrap();
        let scenario = Self {
            fixture,
            operation,
            scripted,
            events: receive,
            native,
            recovery_error: None,
            _first: first,
        };
        scenario.write_request(None, false);
        scenario
    }

    fn release(&self) -> crate::update::Release {
        crate::update::Release {
            channel: yinz_types::session_update::ReleaseChannel::Prerelease,
            source: None,
            tag_name: yinz_runtime::consts::VERSION.into(),
            assets: vec![],
        }
    }

    fn write_request(
        &self,
        resume: Option<(ClientId, ClientId)>,
        expect_recovery: bool,
    ) -> PathBuf {
        let path = self.fixture.root.path().join("coordinator.json");
        fs::write(
            &path,
            serde_json::to_vec(&CoordinatorFixture {
                socket: self.fixture.socket(),
                data: self.fixture.data.clone(),
                operation: self.operation.clone(),
                release: self.release(),
                stale_clients: false,
                expect_recovery,
                resume,
                recovery_error: self.recovery_error.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        path
    }

    /// Run the coordinator worker, the production coordinator in an isolated environment.
    fn coordinate(&self, resume: Option<(ClientId, ClientId)>, expect_recovery: bool) {
        let request = self.write_request(resume, expect_recovery);
        let log_path = self.fixture.root.path().join("coordinator.log");
        let log = File::create(&log_path).unwrap();
        let environment = self.fixture.command();
        let mut command = Command::new(std::env::current_exe().unwrap());
        self.fixture.root.inherit(&mut command);
        command.env_clear();
        for (name, value) in environment.get_envs() {
            if let Some(value) = value {
                command.env(name, value);
            }
        }
        let mut child = command
            .current_dir(environment.get_current_dir().unwrap())
            .env("YINZ_TEST_UPDATE_COORDINATOR", &request)
            .args([
                "--exact",
                "live_update::tests::client_update_real::coordinator_test_worker",
                "--ignored",
                "--nocapture",
            ])
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(240);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "coordinator timed out: {}",
                    coordinator_diagnostics(&self.fixture, &self.operation, &log_path)
                );
            }
            std::thread::park_timeout(Duration::from_millis(10));
        };
        assert!(
            status.success(),
            "coordinator: {}",
            coordinator_diagnostics(&self.fixture, &self.operation, &log_path)
        );
    }

    fn journal(&self) -> crate::live_update::journal::Journal {
        let path = self
            .fixture
            .data
            .join("updates")
            .join(&self.operation)
            .join("journal.json");
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn event(&self) -> Event {
        self.events
            .recv_timeout(TIMEOUT)
            .expect("scripted window event")
    }

    /// The replacement's native participant that is not a promoted successor.
    fn reconnected(&self) -> ClientId {
        let mut replacement = Peer::connect(&self.fixture.socket());
        wait_for_native(&mut replacement, &self.operation, |client| {
            client.resumed.is_none()
        })
    }
}

fn wait_for_native(
    peer: &mut Peer,
    operation: &str,
    accept: impl Fn(&yinz_types::session_update::Client) -> bool,
) -> ClientId {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(client) = peer
            .inventory(operation)
            .clients
            .into_iter()
            .find(|client| client.native_update && accept(client))
        {
            assert!(
                client.supports_update,
                "a native participant supports update"
            );
            assert!(!client.supports_source_update);
            return client.id;
        }
        assert!(Instant::now() < deadline, "no native participant attached");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

#[test]
fn full_update_coordinator_replaces_native_window() {
    let scenario = Scenario::start(Plan::Succeed);
    scenario.coordinate(None, false);
    let Event::Prepared { named, record } = scenario.event() else {
        panic!("expected the prepare phase first");
    };
    assert_eq!(named, None, "the first restart names no record");
    assert!(matches!(scenario.event(), Event::Launched));
    assert!(matches!(scenario.event(), Event::Promoted));
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(!journal.restart_required.contains(&scenario.native));
    assert_eq!(journal.native_record(scenario.native), Some(record.clone()));
    assert!(
        !record.parent().unwrap().exists(),
        "Complete discards the unclaimed record"
    );
}

#[test]
fn native_coordinator_refusal_continues_into_recovery_required() {
    let scenario = Scenario::start(Plan::RefusePrepare);
    scenario.coordinate(None, true);
    let journal = scenario.journal();
    assert_eq!(
        journal.phase,
        crate::live_update::journal::Phase::RecoveryRequired
    );
    assert!(journal.restart_required.contains(&scenario.native));
    assert!(journal.restart_attempted.contains(&scenario.native));
    assert!(
        journal
            .errors
            .iter()
            .any(|error| error.contains("unsupported-executable")),
        "{:?}",
        journal.errors
    );
    // The ordinary client still restarted: the refusal did not abort the loop.
    assert_eq!(journal.restarted_clients.len(), 1, "{journal:?}");
    assert!(!journal.restarted_clients.contains(&scenario.native));
    // The refusing window reconnected to the replacement as a participant.
    scenario.reconnected();
}

#[test]
fn native_coordinator_resume_client_recovers_a_native_window() {
    let scenario = Scenario::start(Plan::RefusePrepare);
    scenario.coordinate(None, true);
    let current = scenario.reconnected();
    scenario.coordinate(Some((scenario.native, current)), false);
    let Event::Prepared { named, record } = scenario.event() else {
        panic!("expected the recovery's prepare phase");
    };
    assert_eq!(named, None, "the refused restart recorded no record");
    assert!(matches!(scenario.event(), Event::Launched));
    assert!(matches!(scenario.event(), Event::Promoted));
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    assert!(!record.parent().unwrap().exists());
}

#[test]
fn native_coordinator_failed_exec_then_retry() {
    let scenario = Scenario::start(Plan::FailExec);
    scenario.coordinate(None, true);
    let Event::Prepared { record, .. } = scenario.event() else {
        panic!("expected the prepare phase");
    };
    assert!(matches!(scenario.event(), Event::Launched));
    let journal = scenario.journal();
    assert_eq!(
        journal.phase,
        crate::live_update::journal::Phase::RecoveryRequired
    );
    assert!(journal.restart_required.contains(&scenario.native));
    assert_eq!(journal.native_record(scenario.native), Some(record.clone()));
    let mut replacement = Peer::connect(&scenario.fixture.socket());
    assert!(
        !replacement
            .inventory(&scenario.operation)
            .clients
            .iter()
            .any(|client| client.resumed.is_some()
                && client.resumed.as_ref().map(|(_, id)| *id) == Some(scenario.native)),
        "a failed exec never reports readiness"
    );
    let current = scenario.reconnected();
    scenario.coordinate(Some((scenario.native, current)), false);
    let Event::Prepared {
        named,
        record: reused,
    } = scenario.event()
    else {
        panic!("expected the retry's prepare phase");
    };
    assert_eq!(
        named,
        Some(record.clone()),
        "the retry names the journal's record for reuse"
    );
    assert_eq!(reused, record);
    assert!(matches!(scenario.event(), Event::Launched));
    assert!(matches!(scenario.event(), Event::Promoted));
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
}

/// What the production window's exec seam handed over, with the bound state's target.
struct Launched {
    launch: yinz_native_terminal::restart_fixture::Launch,
    target: serde_json::Value,
}

/// The production native window, surface-free, under the real coordinator. Its successor is
/// the scripted one: an in-process successor would run the test binary, never the pinned
/// installation, and the entry refuses that image.
struct Production {
    scenario: Scenario,
    participant: yinz_native_terminal::restart_fixture::NativeParticipant,
    launched: mpsc::Receiver<Launched>,
}

impl Production {
    /// One ordinary terminal client and the production window, whose first `failures` execs
    /// fail with the retryable `exec-failed`.
    fn start(failures: usize) -> Self {
        Self::start_with(failures, |fixture| {
            fs::write(
                fixture.root.path().join("config.kdl"),
                "detachable_panes true\nmirror_session false\nload_plugins clear-defaults=true\ndefault_mode \"locked\"\n",
            )
            .unwrap();
        })
    }

    fn start_with(failures: usize, configure: impl FnOnce(&Fixture)) -> Self {
        use sha2::{Digest, Sha256};
        let fixture = Fixture::new();
        configure(&fixture);
        fixture.start();
        let first = Attached::start(&fixture);
        first.wait_for("READY-first");
        let operation = uuid::Uuid::new_v4().to_string();
        let root = fixture.root.path();
        let mut inputs = yinz_runtime::PathInputs::for_root(root);
        inputs.socket_dir = Some(fixture.root.socket_dir().to_owned());
        let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
        let opts = yinz_cli::args::CliArgs {
            config: Some(root.join("config.kdl")),
            config_dir: Some(root.join("config")),
            data_dir: Some(fixture.data.clone()),
            ..Default::default()
        };
        let participant = yinz_native_terminal::restart_fixture::NativeParticipant::attach(
            paths,
            opts,
            SESSION,
            fixture.binary.clone(),
            failures,
        )
        .unwrap();
        let (events, receive) = mpsc::channel();
        let scripted = Arc::new(Scripted {
            socket: fixture.socket(),
            binary: fixture.binary.clone(),
            data: fixture.data.clone(),
            records: root.join("records"),
            events,
            stop: Arc::new(AtomicBool::new(false)),
        });
        let mut source = Peer::connect(&fixture.socket());
        let native = wait_for_native(&mut source, &operation, |_| true);
        fixture.prepare(&operation);
        let receipts = fixture
            .data
            .join("updates")
            .join(&operation)
            .join("participants");
        fs::create_dir_all(&receipts).unwrap();
        let executable = fixture.binary.canonicalize().unwrap();
        let key = crate::update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
        let scenario = Scenario {
            fixture,
            operation,
            scripted,
            events: receive,
            native,
            recovery_error: None,
            _first: first,
        };
        fs::write(
            receipts.join(format!("{key}.json")),
            serde_json::to_vec(&scenario.release()).unwrap(),
        )
        .unwrap();
        scenario.write_request(None, false);
        let mut production = Self {
            scenario,
            participant,
            launched: mpsc::channel().1,
        };
        production.forward_launches();
        production
    }

    /// Hand every successful launch's grant to a scripted successor, as the exec'd image
    /// would present it, and report what each launch named.
    fn forward_launches(&mut self) {
        let (send, launched) = mpsc::channel();
        let participant_launches = self.participant.launches.take().unwrap();
        let scripted = self.scenario.scripted.clone();
        std::thread::spawn(move || {
            while let Ok(launch) = participant_launches.recv() {
                let envelope: serde_json::Value =
                    serde_json::from_slice(&fs::read(&launch.record).unwrap()).unwrap();
                let target = envelope["state"]["target"]["name"].clone();
                if !launch.failed {
                    let scripted = scripted.clone();
                    let grant = launch.grant.clone();
                    std::thread::spawn(move || scripted.successor(grant));
                }
                if send.send(Launched { launch, target }).is_err() {
                    break;
                }
            }
        });
        self.launched = launched;
    }

    fn launch(&self) -> Launched {
        self.launched
            .recv_timeout(TIMEOUT)
            .expect("the production window launched")
    }
}

#[test]
fn full_update_coordinator_restarts_the_production_native_window() {
    let production = Production::start(0);
    let scenario = &production.scenario;
    scenario.coordinate(None, false);
    let launched = production.launch();
    assert!(!launched.launch.failed);
    assert_eq!(
        launched.target, SESSION,
        "the bound state reopens the replacement's name, never the retired source"
    );
    assert_eq!(
        launched.launch.executable,
        yinz_client::update::resume::ExecutableIdentity::of_path(&scenario.fixture.binary).unwrap(),
        "the window pins the prepared installation"
    );
    assert!(matches!(scenario.event(), Event::Promoted));
    assert_eq!(production.participant.failure(), None);
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    assert_eq!(
        journal.native_record(scenario.native),
        Some(launched.launch.record.clone())
    );
}

#[test]
fn native_coordinator_production_window_failed_exec_then_retry() {
    let production = Production::start(1);
    let scenario = &production.scenario;
    scenario.coordinate(None, true);
    let failed = production.launch();
    assert!(
        failed.launch.failed,
        "the first exec fails with exec-failed"
    );
    assert_eq!(failed.target, SESSION);
    let journal = scenario.journal();
    assert_eq!(
        journal.phase,
        crate::live_update::journal::Phase::RecoveryRequired
    );
    assert!(journal.restart_required.contains(&scenario.native));
    assert_eq!(
        journal.native_record(scenario.native),
        Some(failed.launch.record.clone())
    );
    assert!(
        failed.launch.record.exists(),
        "exec-failed keeps the record for a newer attempt"
    );
    // The window reconnected to the replacement as a participant, a valid CURRENT.
    let current = scenario.reconnected();
    assert_ne!(current, scenario.native);
    scenario.coordinate(Some((scenario.native, current)), false);
    let retried = production.launch();
    assert!(!retried.launch.failed);
    assert_eq!(
        retried.launch.record, failed.launch.record,
        "the retry reuses the kept record"
    );
    assert!(
        retried.launch.grant.claim.attempt != failed.launch.grant.claim.attempt,
        "the retry presents a newer grant"
    );
    assert_ne!(
        retried.launch.entry, failed.launch.entry,
        "the retry authorizes a newer attempt"
    );
    assert!(matches!(scenario.event(), Event::Promoted));
    assert_eq!(production.participant.failure(), None);
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
}

/// RP257-9: Finish fails after the handoff (a plugin that no longer loads), so the replacement
/// has no native receipt and no grant can follow the window's prepare. The window holds its
/// prepared state, then reconnects to the replacement as a participant, never staying on the
/// retired source, and keeps its record for a later recovery.
#[test]
fn native_coordinator_production_window_hold_expiry_after_failed_finish() {
    let plugin = std::cell::RefCell::new(PathBuf::new());
    let mut production = Production::start_with(0, |fixture| {
        let path = fixture.root.path().join("repair-fixture.scm");
        fs::write(
            &path,
            "(define (load config) (yinz-log \"SOURCE_PLUGIN_READY\"))",
        )
        .unwrap();
        let location = url::Url::from_file_path(&path).unwrap().to_string();
        fs::write(
            fixture.root.path().join("config.kdl"),
            format!(
                "detachable_panes true\nmirror_session false\ndefault_mode \"locked\"\n\
                 plugins {{ repair-fixture location={location:?}; }}\n\
                 load_plugins clear-defaults=true {{ repair-fixture; }}\n"
            ),
        )
        .unwrap();
        *plugin.borrow_mut() = path;
    });
    super::plugin_recovery::wait_for_plugin_log(
        &production.scenario.fixture,
        "SOURCE_PLUGIN_READY",
    );
    // Only the replacement reads the changed file, so Finish fails after the handoff commits.
    fs::write(plugin.borrow().as_path(), super::plugin_recovery::BROKEN).unwrap();
    production.scenario.recovery_error = Some("UPDATE_PLUGIN_REPAIR_REQUIRED".into());
    let scenario = &production.scenario;
    scenario.coordinate(None, true);
    let journal = scenario.journal();
    assert_eq!(
        journal.phase,
        crate::live_update::journal::Phase::RecoveryRequired
    );
    assert!(journal.restart_required.contains(&scenario.native));
    assert!(
        journal.errors.iter().any(|error| error.contains(&format!(
            "Native client {} refused restart",
            scenario.native
        ))),
        "the grant failure is recorded: {:?}",
        journal.errors
    );
    let record = journal
        .native_record(scenario.native)
        .expect("the prepare phase recorded the window's record");
    // The hold limit ends the prepared state: the window reconnects to the replacement.
    let current = scenario.reconnected();
    assert_ne!(current, scenario.native);
    assert!(record.exists(), "the held record is kept for a recovery");
    assert!(
        production.launched.try_recv().is_err(),
        "no launch follows a failed grant"
    );
    assert_eq!(production.participant.failure(), None);
}
