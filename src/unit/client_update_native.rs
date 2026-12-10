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
