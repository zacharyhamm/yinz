//! The real coordinator restarting native participant windows (#257).
//!
//! A scripted native window stands in for the graphical client, whose App-level restart and
//! admission have their own tests in yinz-native-terminal. It attaches over real IPC with the
//! native participant revision, serves participant requests through the production client
//! helpers, answers the two restart phases, and starts a successor that opens the
//! destination's provisional socket, applies and acknowledges the baseline and promotes, as
//! the graphical successor does. Every server and the coordinator are production code.
use super::*;
use anyhow::{Context, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex,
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
    /// The launch, with the grant the window received for it.
    Launched(NativeGrant),
    Promoted,
}

/// Failures of the test's own threads. The coordinator only sees their effect, a readiness
/// that never arrives, so each one is recorded with its cause for the test to check.
#[derive(Clone, Default)]
struct Failures(Arc<Mutex<Vec<String>>>);

impl Failures {
    /// Run `work` on a named thread, recording its error or panic.
    fn spawn(&self, name: &str, work: impl FnOnce() -> Result<()> + Send + 'static) {
        let failures = self.clone();
        let thread = name.to_owned();
        let spawned = std::thread::Builder::new()
            .name(thread.clone())
            .spawn(move || {
                let failure = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                    Ok(Ok(())) => return,
                    Ok(Err(error)) => format!("{thread}: {error:#}"),
                    Err(panic) => format!(
                        "{thread} panicked: {}",
                        panic
                            .downcast_ref::<String>()
                            .map(String::as_str)
                            .or_else(|| panic.downcast_ref::<&str>().copied())
                            .unwrap_or("non-string panic")
                    ),
                };
                eprintln!("native fixture failure: {failure}");
                failures.record(failure);
            });
        if let Err(error) = spawned {
            self.record(format!("start {name}: {error}"));
        }
    }

    fn record(&self, failure: String) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(failure);
    }

    fn list(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct Window {
    receiver: IpcReceiverWithContext<ServerToClientMsg>,
    sender: IpcSenderWithContext<ClientToServerMsg>,
    /// How the server ended the attachment, once it did.
    ended: Option<String>,
}

impl Window {
    fn attach(socket: &Path, assets: CliAssets) -> Result<Self> {
        let stream = yinz_ipc::consts::ipc_connect(socket)
            .with_context(|| format!("connect to {}", socket.display()))?;
        let receiver = IpcReceiverWithContext::new(stream);
        let mut sender = receiver.get_sender().context("window sender")?;
        sender
            .send_client_msg(ClientToServerMsg::AttachClient {
                cli_assets: assets,
                tab_number_to_focus: None,
                pane_to_focus: None,
            })
            .context("send AttachClient")?;
        Ok(Self {
            receiver,
            sender,
            ended: None,
        })
    }

    fn send(&mut self, message: ClientToServerMsg) -> bool {
        self.sender.send_client_msg(message).is_ok()
    }

    fn reply(&mut self, token: String, result: Result<ClientReply, String>) -> bool {
        self.send(ClientToServerMsg::UpdateReply(
            yinz_types::update_client::Reply { token, result },
        ))
    }

    /// The next message for the window's own loop, after the attachment's rendering chores;
    /// a native frame comes back once acknowledged. `None` once the server ends the
    /// attachment or the test stops.
    fn next(&mut self, stop: &AtomicBool) -> Result<Option<ServerToClientMsg>> {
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
                        .context("decode a native render frame")?
                        .header()
                        .seq;
                    self.send(ClientToServerMsg::RenderFrameAck { seq });
                    return Ok(Some(ServerToClientMsg::RenderFrame { frame }));
                },
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => {
                    self.ended = Some(format!("exit: {exit_reason}"));
                    return Ok(None);
                },
                IpcRecv::Eof => {
                    self.ended = Some("end of stream".into());
                    return Ok(None);
                },
                IpcRecv::Msg(message, _) => return Ok(Some(message)),
                _ => {},
            }
        }
        Ok(None)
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
    failures: Failures,
}

impl Scripted {
    fn spawn(self: &Arc<Self>, plan: Plan) {
        let this = self.clone();
        self.failures
            .spawn(&format!("scripted window ({plan:?})"), move || {
                this.run(plan)
            });
    }

    fn run(self: Arc<Self>, plan: Plan) -> Result<()> {
        let mut window = Window::attach(&self.socket, participant_assets())?;
        let mut updates = yinz_client::update::Updates::new(Some(self.data.clone()));
        updates.set_test_executable(self.binary.clone());
        let mut destination = self.socket.clone();
        while let Some(message) = window.next(&self.stop)? {
            let ServerToClientMsg::UpdateRequest(request) = message else {
                continue;
            };
            match request.request {
                ClientRequest::Restart {
                    native: Some(native),
                    operation,
                    source_client,
                    target,
                    ..
                } => {
                    let session = target.name.context("a restart names its session")?;
                    destination.set_file_name(session.as_str());
                    if plan == Plan::RefusePrepare {
                        window.reply(
                            request.token,
                            Err("unsupported-executable: scripted probe refusal".into()),
                        );
                        // The refusing window reconnects to the replacement as a participant.
                        self.spawn(Plan::Succeed);
                        continue;
                    }
                    let record = match native.record.clone() {
                        Some(record) => record,
                        None => self.write_record(&operation, source_client)?,
                    };
                    let _ = self.events.send(Event::Prepared {
                        named: native.record,
                        record: record.clone(),
                    });
                    window.reply(request.token, Ok(ClientReply::NativePrepared { record }));
                },
                ClientRequest::NativeLaunch { grant, .. } => {
                    window.reply(request.token, Ok(ClientReply::Restarting));
                    let _ = self.events.send(Event::Launched(grant.clone()));
                    window.send(ClientToServerMsg::ClientExited);
                    if plan == Plan::FailExec {
                        self.spawn(Plan::Succeed);
                    } else {
                        self.spawn_successor(grant, destination);
                    }
                    return Ok(());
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
                        .context("answer a participant request")?;
                },
            }
        }
        Ok(())
    }

    fn write_record(&self, operation: &str, original: ClientId) -> Result<PathBuf> {
        use yinz_client::update::resume::{BoundRecord, ExecutableIdentity, Executables};
        let image = ExecutableIdentity::of_path(&self.binary)?;
        Ok(BoundRecord::create_in(
            &self.records,
            uuid::Uuid::parse_str(operation)?,
            original,
            Executables {
                forward: image,
                rollback: image,
            },
            &serde_json::json!({ "scripted": true }),
        )?
        .hand_off())
    }

    fn spawn_successor(self: &Arc<Self>, grant: NativeGrant, socket: PathBuf) {
        let this = self.clone();
        self.failures
            .spawn("scripted successor", move || this.successor(grant, &socket));
    }

    /// Present the grant, apply and acknowledge the baseline, promote, and answer readiness.
    fn successor(self: Arc<Self>, grant: NativeGrant, socket: &Path) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        let (mut driver, mut receiver) = ProvisionalAttachment::open(
            yinz_ipc::consts::ipc_connect(socket).context("connect the provisional socket")?,
            grant.clone(),
            CliAssets {
                terminal_window_size: SIZE,
                ..Default::default()
            },
            deadline,
        )
        .context("open the provisional attachment")?;
        let (header, _) = driver
            .first_baseline(&mut receiver, deadline, || {
                (80, 24, Some([640, 432]), Some([8, 18]))
            })
            .context("apply the first baseline")?;
        driver
            .acknowledge(&header)
            .context("acknowledge the baseline")?;
        let assets = driver
            .promotion_assets(CliAssets {
                terminal_window_size: SIZE,
                ..Default::default()
            })
            .context("promotion assets")?;
        anyhow::ensure!(
            assets.native_participant == Some(NATIVE_PARTICIPANT_REVISION),
            "the promoted successor is not a native participant"
        );
        let mut window = Window::attach(socket, assets).context("promotion attach")?;
        let mut provisional = Some(driver);
        let mut answered = false;
        while let Some(message) = window.next(&self.stop)? {
            // As the production successor does (`finish_reopen`), release the provisional
            // socket only after the promoted attachment's first frame. Earlier messages prove
            // nothing: the router sends `UnblockInputThread` once it has forwarded the opening,
            // before the server loop checks the ticket. A provisional EOF that the server loop
            // sees first retires the attempt, and the promotion is refused.
            let rendered = matches!(
                message,
                ServerToClientMsg::Render { .. } | ServerToClientMsg::RenderFrame { .. }
            );
            if rendered && let Some(driver) = provisional.take() {
                driver.release();
                let _ = self.events.send(Event::Promoted);
            }
            if let ServerToClientMsg::UpdateRequest(request) = message {
                let result = match request.request {
                    ClientRequest::Ready {
                        operation,
                        source_client,
                    } if operation == grant.operation && source_client == grant.source_client => {
                        answered = true;
                        Ok(ClientReply::Resumed {
                            operation,
                            source_client,
                        })
                    },
                    other => Err(format!("the successor does not answer {other:?}")),
                };
                anyhow::ensure!(
                    window.reply(request.token, result),
                    "send the successor's reply"
                );
            }
        }
        // The successor stays attached to the replacement until the test ends.
        anyhow::ensure!(
            self.stop.load(Ordering::Relaxed),
            "the successor's attachment ended ({}; promoted: {}, answered Ready: {answered})",
            window.ended.as_deref().unwrap_or("unknown"),
            provisional.is_none()
        );
        Ok(())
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
    /// The release the coordinator worker installs, when not [`fixture_release`].
    pinned: Option<crate::update::Release>,
    /// What the worker's refusal before publication must name, and whether it runs from
    /// discovery (#259).
    refusal: Option<(String, bool)>,
    /// Whether the native participant advertises source updates: the production window does
    /// (#259); the scripted window plays a #257-era image, which does not.
    source_update: bool,
    /// The production window, when it is the participant.
    participant: Option<std::rc::Rc<yinz_native_terminal::restart_fixture::NativeParticipant>>,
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
            failures: Failures::default(),
        });
        scripted.spawn(plan);
        let mut source = Peer::connect(&fixture.socket());
        let native = wait_for_native(&mut source, &operation, false, |_| true);
        fixture.prepare(&operation);
        let release = fixture_release();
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
            pinned: None,
            refusal: None,
            source_update: false,
            participant: None,
            _first: first,
        };
        scenario.write_request(None, false);
        scenario
    }

    fn release(&self) -> crate::update::Release {
        self.pinned.clone().unwrap_or_else(fixture_release)
    }

    fn write_request(
        &self,
        resume: Option<(ClientId, ClientId)>,
        expect_recovery: bool,
    ) -> PathBuf {
        let path = self.fixture.root.path().join("coordinator.json");
        let release = self.release();
        fs::write(
            &path,
            serde_json::to_vec(&CoordinatorFixture {
                socket: self.fixture.socket(),
                data: self.fixture.data.clone(),
                operation: self.operation.clone(),
                release: release.clone(),
                stale_clients: false,
                expect_recovery,
                resume,
                recovery_error: self.recovery_error.clone(),
                // A source update reports its own build; the prerelease label may differ from
                // it (#258).
                build_version: if release.source.is_some() {
                    None
                } else {
                    channel_release(yinz_types::session_update::ReleaseChannel::Prerelease)
                        .build_version
                },
                refusal: self.refusal.as_ref().map(|(text, _)| text.clone()),
                discover: self.refusal.as_ref().is_some_and(|(_, discover)| *discover),
                client_answer_timeout: None,
            })
            .unwrap(),
        )
        .unwrap();
        path
    }

    /// Every failure of the test's own threads and the production window's restart failures,
    /// each list from its start.
    fn fixture_failures(&self) -> (Vec<String>, Vec<String>) {
        let mut threads = self.scripted.failures.list();
        let mut restarts = Vec::new();
        if let Some(participant) = &self.participant {
            threads.extend(
                participant
                    .failure()
                    .map(|stopped| format!("native window stopped: {stopped}")),
            );
            restarts = participant.restart_failures();
        }
        (threads, restarts)
    }

    /// The coordinator's state with the fixture failures that explain a missing readiness.
    fn diagnostics(&self, log_path: &Path) -> String {
        let (threads, restarts) = self.fixture_failures();
        format!(
            "{}\nfixture thread failures: {threads:?}\nnative window restart failures: {restarts:?}",
            coordinator_diagnostics(&self.fixture, &self.operation, log_path)
        )
    }

    /// Assert that none of the test's threads failed and the production window refused,
    /// abandoned or failed no restart beyond the `expected` ones.
    fn assert_healthy(&self, expected: usize) {
        let (threads, restarts) = self.fixture_failures();
        assert!(threads.is_empty(), "fixture thread failures: {threads:?}");
        assert_eq!(
            restarts.len(),
            expected,
            "native window restart failures: {restarts:?}"
        );
    }

    /// Run the coordinator worker, the production coordinator in an isolated environment.
    /// A fixture failure ends it at once: without it the coordinator would wait out its
    /// readiness timeout and report only a missing acknowledgement. Unless the run expects
    /// recovery, a new restart failure of the production window ends it too.
    fn coordinate(&self, resume: Option<(ClientId, ClientId)>, expect_recovery: bool) {
        let (threads_before, restarts_before) = self.fixture_failures();
        let request = self.write_request(resume, expect_recovery);
        run_coordinator(
            &self.fixture,
            &request,
            &|| {
                let (threads, restarts) = self.fixture_failures();
                threads.len() > threads_before.len()
                    || (!expect_recovery && restarts.len() > restarts_before.len())
            },
            &|log_path| self.diagnostics(log_path),
        );
    }

    fn journal(&self) -> crate::live_update::journal::Journal {
        update_journal(&self.fixture, &self.operation)
    }

    fn event(&self) -> Event {
        self.events
            .recv_timeout(TIMEOUT)
            .expect("scripted window event")
    }

    /// Every replacement client resumed for the native original.
    fn resumed(&self) -> Vec<ClientId> {
        let mut replacement = Peer::connect(&self.fixture.socket());
        replacement
            .inventory(&self.operation)
            .clients
            .into_iter()
            .filter(|client| {
                client
                    .resumed
                    .as_ref()
                    .is_some_and(|(op, id)| *op == self.operation && *id == self.native)
            })
            .map(|client| client.id)
            .collect()
    }

    /// Complete kept the launched original's record, recoverable for `--resume-client`.
    fn assert_recoverable(&self, record: &Path) {
        assert!(
            yinz_client::update::resume::record_recoverable(
                record,
                uuid::Uuid::parse_str(&self.operation).unwrap(),
                self.native,
            )
            .unwrap(),
            "Complete keeps the launched original's recoverable record"
        );
    }

    /// The replacement's native participant that is not a promoted successor.
    fn reconnected(&self) -> ClientId {
        let mut replacement = Peer::connect(&self.fixture.socket());
        // Client IDs are allocated independently by each server and can coincide.
        let expected = self.journal().replacement.expect("recorded replacement");
        assert_eq!(
            replacement.inventory(&self.operation).server_instance,
            expected.server_instance
        );
        wait_for_native(
            &mut replacement,
            &self.operation,
            self.source_update,
            |client| client.resumed.is_none(),
        )
    }
}

/// Run the coordinator worker for `request` in the fixture's isolated environment and require
/// that it exits successfully. It is killed as soon as `failed` reports a fixture failure, or
/// after four minutes; `diagnostics` explains either.
pub(super) fn run_coordinator(
    fixture: &Fixture,
    request: &Path,
    failed: &dyn Fn() -> bool,
    diagnostics: &dyn Fn(&Path) -> String,
) {
    finish_coordinator(
        spawn_coordinator(fixture, request),
        fixture,
        failed,
        diagnostics,
    );
}

/// Start the coordinator worker for `request` in the fixture's isolated environment.
pub(super) fn spawn_coordinator(fixture: &Fixture, request: &Path) -> Child {
    let log_path = fixture.root.path().join("coordinator.log");
    let log = File::create(&log_path).unwrap();
    let environment = fixture.command();
    let mut command = Command::new(std::env::current_exe().unwrap());
    fixture.root.inherit(&mut command);
    command.env_clear();
    for (name, value) in environment.get_envs() {
        if let Some(value) = value {
            command.env(name, value);
        }
    }
    command
        .current_dir(environment.get_current_dir().unwrap())
        .env("YINZ_TEST_UPDATE_COORDINATOR", request)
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
        .unwrap()
}

/// Wait for a coordinator worker as [`run_coordinator`] does.
pub(super) fn finish_coordinator(
    mut child: Child,
    fixture: &Fixture,
    failed: &dyn Fn() -> bool,
    diagnostics: &dyn Fn(&Path) -> String,
) {
    let log_path = fixture.root.path().join("coordinator.log");
    let deadline = Instant::now() + Duration::from_secs(240);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        let failed = failed();
        if failed || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "coordinator {}: {}",
                if failed {
                    "stopped after a fixture failure"
                } else {
                    "timed out"
                },
                diagnostics(&log_path)
            );
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    assert!(status.success(), "coordinator: {}", diagnostics(&log_path));
}

/// The fixture session's journal for `operation`, as the coordinator last saved it.
pub(super) fn update_journal(
    fixture: &Fixture,
    operation: &str,
) -> crate::live_update::journal::Journal {
    let path = fixture
        .data
        .join("updates")
        .join(operation)
        .join("journal.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Pin `release` as the participant receipt of the installation `executable` in `data`, as a
/// finished Prepare leaves it.
pub(super) fn write_receipt(
    data: &Path,
    executable: &Path,
    operation: &str,
    release: &crate::update::Release,
) {
    use sha2::{Digest, Sha256};
    let receipts = data.join("updates").join(operation).join("participants");
    fs::create_dir_all(&receipts).unwrap();
    let executable = executable.canonicalize().unwrap();
    let key = crate::update::hex(&Sha256::digest(executable.as_os_str().as_encoded_bytes()));
    fs::write(
        receipts.join(format!("{key}.json")),
        serde_json::to_vec(release).unwrap(),
    )
    .unwrap();
}

/// A fixture update's release on one channel: this worktree's executable under a label of that
/// channel's kind (#258).
pub(super) struct ChannelRelease {
    pub release: crate::update::Release,
    /// The version the staged build reports, when the label is not that version. The
    /// coordinator worker pins it for the comparisons with actual running and installed
    /// versions; every label decision still reads the label.
    pub build_version: Option<String>,
}

/// The release a fixture update installs on `channel`, labelled from this build's version so
/// that the label's kind always matches the channel across version bumps: a prerelease
/// channel uses the build's own version when it is a prerelease (otherwise
/// `MAJOR.MINOR.PATCH-alpha.0`); a stable channel uses `MAJOR.MINOR.PATCH`.
pub(super) fn channel_release(
    channel: yinz_types::session_update::ReleaseChannel,
) -> ChannelRelease {
    use yinz_types::session_update::ReleaseChannel;
    let build = crate::update::version(yinz_runtime::consts::VERSION).unwrap();
    let core = semver::Version::new(build.major, build.minor, build.patch);
    let label = match channel {
        ReleaseChannel::Prerelease if !build.pre.is_empty() => build.clone(),
        ReleaseChannel::Prerelease => semver::Version {
            pre: semver::Prerelease::new("alpha.0").unwrap(),
            ..core
        },
        ReleaseChannel::Stable => core,
    };
    assert_eq!(
        label.pre.is_empty(),
        channel == ReleaseChannel::Stable,
        "the label {label} must exercise the {channel:?} channel's gates"
    );
    ChannelRelease {
        release: crate::update::Release {
            channel,
            source: None,
            tag_name: label.to_string(),
            assets: vec![],
        },
        build_version: (label != build).then(|| build.to_string()),
    }
}

/// The prerelease every fixture client installs unless a case picks a channel.
pub(super) fn fixture_release() -> crate::update::Release {
    channel_release(yinz_types::session_update::ReleaseChannel::Prerelease).release
}

/// Wait for a native participant that `accept` takes and require its update advertisement: a
/// window built with #259 advertises source updates, a #257-era one does not.
pub(super) fn wait_for_native(
    peer: &mut Peer,
    operation: &str,
    source_update: bool,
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
            assert_eq!(
                client.supports_source_update, source_update,
                "the native participant's source-update advertisement: {client:?}"
            );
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
    assert!(matches!(scenario.event(), Event::Launched(_)));
    assert!(matches!(scenario.event(), Event::Promoted));
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(!journal.restart_required.contains(&scenario.native));
    assert_eq!(journal.native_record(scenario.native), Some(record.clone()));
    // The scripted successor never claims or retires the record, exactly the state a
    // relinquished successor leaves: Complete keeps it for `--resume-client` (#428).
    scenario.assert_recoverable(&record);
    scenario.assert_healthy(0);
}

/// The replacement serves the session under the name it was given while the update was staged,
/// and the window restarts there.
#[test]
fn native_window_is_replaced_in_a_session_renamed_while_its_update_is_staged() {
    let scenario = Scenario::start(Plan::Succeed);
    let request = scenario.write_request(None, false);
    let mut coordinator = spawn_coordinator(&scenario.fixture, &request);
    while_staging(&scenario.fixture, &mut coordinator, || {
        scenario
            .fixture
            .success(&["--session", SESSION, "action", "rename-session", "renamed"]);
    });
    finish_coordinator(
        coordinator,
        &scenario.fixture,
        &|| !scenario.fixture_failures().0.is_empty(),
        &|log_path| scenario.diagnostics(log_path),
    );
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    // The scripted successor never retires its record, so the window can still be recovered. Its
    // notice names the session as it is called now.
    let output = scenario
        .fixture
        .command()
        .args(["update", "--resume-client"])
        .arg(scenario.native.to_string())
        .args(["--client", "999", "--session", "renamed"])
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("selected replacement client is no longer attached"),
        "{output:?}"
    );
    scenario.assert_healthy(0);
}

#[test]
fn native_coordinator_refusal_continues_into_recovery_required() {
    let mut scenario = Scenario::start(Plan::RefusePrepare);
    // `yinz update` names the refusing window and its reason, not only generic readiness.
    scenario.recovery_error = Some(format!("native client {}: ", scenario.native.get()));
    scenario.coordinate(None, true);
    let log = fs::read_to_string(scenario.fixture.root.path().join("coordinator.log")).unwrap();
    let failure = log
        .lines()
        .skip_while(|line| !line.contains("coordinator stage: recovery required"))
        .take_while(|line| !line.contains("coordinator stage: complete"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        failure.contains("Native windows refused the restart")
            && failure.contains(&format!("native client {}: ", scenario.native.get()))
            && failure.contains("unsupported-executable"),
        "{failure}"
    );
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
    scenario.assert_healthy(0);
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
    assert!(matches!(scenario.event(), Event::Launched(_)));
    assert!(matches!(scenario.event(), Event::Promoted));
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    scenario.assert_recoverable(&record);
    scenario.assert_healthy(0);
}

/// The first successor reached readiness, so the update completed, but it never retired its
/// record (#428). An explicit recovery through a fresh participant window names the kept
/// record, gets a newer grant from the replacement and waits for a resumed client other than
/// the stale successor. Only launcher- and coordinator-side facts are asserted, so this holds
/// for the scripted successor and for a real one.
#[test]
fn native_coordinator_resume_client_after_complete_issues_a_newer_grant() {
    let scenario = Scenario::start(Plan::Succeed);
    scenario.coordinate(None, false);
    let Event::Prepared { record, .. } = scenario.event() else {
        panic!("expected the prepare phase first");
    };
    let Event::Launched(first) = scenario.event() else {
        panic!("expected the first launch");
    };
    assert!(matches!(scenario.event(), Event::Promoted));
    let errors = scenario.journal().errors.len();
    let stale = scenario.resumed();
    assert_eq!(stale.len(), 1, "the first successor is resumed");
    scenario.scripted.spawn(Plan::Succeed);
    let current = scenario.reconnected();
    scenario.coordinate(Some((scenario.native, current)), false);
    let Event::Prepared { named, .. } = scenario.event() else {
        panic!("expected the recovery's prepare phase");
    };
    assert_eq!(
        named,
        Some(record.clone()),
        "the recovery names the kept record"
    );
    let Event::Launched(recovery) = scenario.event() else {
        panic!("expected the recovery's launch");
    };
    assert!(
        recovery.claim.generation > first.claim.generation,
        "the recovery presents a newer grant: {recovery:?} after {first:?}"
    );
    assert!(matches!(scenario.event(), Event::Promoted));
    let resumed = scenario.resumed();
    assert!(
        resumed.iter().any(|id| !stale.contains(id)),
        "a client other than the stale successor resumed: {resumed:?}"
    );
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert_eq!(journal.errors.len(), errors, "{:?}", journal.errors);
    scenario.assert_healthy(0);
}

/// Once a successor retired the record, `--resume-client` reports success without a launch.
#[test]
fn native_coordinator_resume_client_after_retire_is_a_no_op() {
    let scenario = Scenario::start(Plan::Succeed);
    scenario.coordinate(None, false);
    let Event::Prepared { record, .. } = scenario.event() else {
        panic!("expected the prepare phase first");
    };
    assert!(matches!(scenario.event(), Event::Launched(_)));
    assert!(matches!(scenario.event(), Event::Promoted));
    // The scripted successor holds no claim, so this leaves a successor's retired state.
    assert!(yinz_client::update::resume::discard_unclaimed(&record)
        .unwrap()
        .complete());
    scenario.coordinate(Some((scenario.native, scenario.native)), false);
    assert!(
        scenario.events.try_recv().is_err(),
        "no prepare or launch follows a retired record"
    );
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    scenario.assert_healthy(0);
}

#[test]
fn native_coordinator_failed_exec_then_retry() {
    let scenario = Scenario::start(Plan::FailExec);
    scenario.coordinate(None, true);
    let Event::Prepared { record, .. } = scenario.event() else {
        panic!("expected the prepare phase");
    };
    assert!(matches!(scenario.event(), Event::Launched(_)));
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
    assert!(matches!(scenario.event(), Event::Launched(_)));
    assert!(matches!(scenario.event(), Event::Promoted));
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    scenario.assert_healthy(0);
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
    participant: std::rc::Rc<yinz_native_terminal::restart_fixture::NativeParticipant>,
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
        let mut participant = yinz_native_terminal::restart_fixture::NativeParticipant::attach(
            paths,
            opts,
            SESSION,
            fixture.binary.clone(),
            failures,
        )
        .unwrap();
        let launches = participant.launches.take().unwrap();
        let participant = std::rc::Rc::new(participant);
        let (events, receive) = mpsc::channel();
        let scripted = Arc::new(Scripted {
            socket: fixture.socket(),
            binary: fixture.binary.clone(),
            data: fixture.data.clone(),
            records: root.join("records"),
            events,
            stop: Arc::new(AtomicBool::new(false)),
            failures: Failures::default(),
        });
        let mut source = Peer::connect(&fixture.socket());
        let native = wait_for_native(&mut source, &operation, true, |_| true);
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
            pinned: None,
            refusal: None,
            source_update: true,
            participant: Some(participant.clone()),
            _first: first,
        };
        fs::write(
            receipts.join(format!("{key}.json")),
            serde_json::to_vec(&scenario.release()).unwrap(),
        )
        .unwrap();
        scenario.write_request(None, false);
        let launched = Self::forward_launches(&scenario.scripted, launches);
        Self {
            scenario,
            participant,
            launched,
        }
    }

    /// Hand every successful launch's grant to a scripted successor, as the exec'd image
    /// would present it, and report what each launch named.
    fn forward_launches(
        scripted: &Arc<Scripted>,
        launches: mpsc::Receiver<yinz_native_terminal::restart_fixture::Launch>,
    ) -> mpsc::Receiver<Launched> {
        let (send, launched) = mpsc::channel();
        let forwarder = scripted.clone();
        scripted.failures.spawn("launch forwarder", move || {
            while let Ok(launch) = launches.recv() {
                if !launch.failed {
                    forwarder.spawn_successor(launch.grant.clone(), forwarder.socket.clone());
                }
                let record = fs::read(&launch.record)
                    .with_context(|| format!("read the launched record {:?}", launch.record))?;
                let envelope: serde_json::Value =
                    serde_json::from_slice(&record).context("decode the launched record")?;
                let target = envelope["state"]["target"]["name"].clone();
                if send.send(Launched { launch, target }).is_err() {
                    break;
                }
            }
            Ok(())
        });
        launched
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
    scenario.assert_healthy(0);
    let journal = scenario.journal();
    assert_eq!(journal.phase, crate::live_update::journal::Phase::Complete);
    assert!(journal.restarted_clients.contains(&scenario.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    assert_eq!(
        journal.native_record(scenario.native),
        Some(launched.launch.record.clone())
    );
    #[cfg(target_os = "linux")]
    assert!(
        !scenario
            .fixture
            .socket()
            .with_file_name(yinz_runtime::session_socket::APP_SOCKET_DIR)
            .try_exists()
            .unwrap(),
        "the parked window must not leave an app watcher that recreates the socket directory"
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
    // The injected exec failure is the window's only restart failure.
    scenario.assert_healthy(1);
    let restarts = production.participant.restart_failures();
    assert!(restarts[0].contains("(injected)"), "{restarts:?}");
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
    scenario.assert_healthy(1);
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
        let (path, location) = super::plugin_recovery::install_repair(fixture);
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
    fs::write(
        plugin.borrow().as_path(),
        super::plugin_recovery::repair_manifest("fail:UPDATE_PLUGIN_REPAIR_REQUIRED"),
    )
    .unwrap();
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
    scenario.reconnected();
    assert!(record.exists(), "the held record is kept for a recovery");
    assert!(
        production.launched.try_recv().is_err(),
        "no launch follows a failed grant"
    );
    // The hold expiry is the window's only restart failure.
    scenario.assert_healthy(1);
    let restarts = production.participant.restart_failures();
    assert!(restarts[0].contains("hold limit"), "{restarts:?}");
}

/// A source release for this host whose artifact was never built. The participant gates under
/// test refuse before any artifact is read or transferred, so no archive exists anywhere (#259).
fn unbuilt_source_release() -> crate::update::Release {
    let target = crate::update::target(std::env::consts::OS, std::env::consts::ARCH).unwrap();
    crate::update::Release {
        channel: Default::default(),
        source: Some(crate::update::SourceRelease {
            commit: "a".repeat(40),
            artifacts: vec![yinz_types::update_client::SourceArtifact {
                target: target.into(),
                size: 1,
                sha256: "b".repeat(64),
                binary_sha256: "c".repeat(64),
            }],
        }),
        tag_name: yinz_runtime::consts::VERSION.into(),
        assets: vec![],
    }
}

/// An installation's executable: its inode and SHA-256.
fn installed_image(executable: &Path) -> (u64, String) {
    use std::os::unix::fs::MetadataExt;
    (
        fs::metadata(executable).unwrap().ino(),
        crate::live_update::artifacts::digest_file(executable).unwrap(),
    )
}

/// A #257-era native window (native participant, no source-update advertisement) attached when
/// a source update starts is refused before anything is staged or published. From discovery,
/// the source build's participant gate refuses it before the build and the journal ends Failed.
/// Through `execute_release`, its own gate refuses before preparation begins. Either way the
/// window is never asked to restart, no installation or artifact changes, and the session, its
/// clients and its pane processes are untouched.
fn older_native_window_refused_before_publication(discover: bool) {
    let mut scenario = Scenario::start(Plan::Succeed);
    let native = scenario.native;
    let reason = if discover {
        format!("client {native} must be upgraded before a source update")
    } else {
        format!("client {native} does not support source updates; no installation was published")
    };
    let release = unbuilt_source_release();
    let target = release.source.as_ref().unwrap().artifacts[0].target.clone();
    scenario.pinned = Some(release);
    scenario.refusal = Some((reason, discover));
    let executable = scenario.fixture.binary.clone();
    let before = installed_image(&executable);
    let pane: i32 = fs::read_to_string(scenario.fixture.root.path().join("first-input.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let clients: Vec<ClientId> = Peer::connect(&scenario.fixture.socket())
        .inventory(&scenario.operation)
        .clients
        .into_iter()
        .map(|client| client.id)
        .collect();
    assert!(clients.contains(&native), "{clients:?}");

    scenario.coordinate(None, false);

    let journal = scenario.journal();
    let expected = if discover {
        crate::live_update::journal::Phase::Failed
    } else {
        crate::live_update::journal::Phase::Discover
    };
    assert_eq!(journal.phase, expected, "{journal:?}");
    assert!(journal.source_build, "{journal:?}");
    assert!(
        journal.release.is_none() && journal.participants.is_empty(),
        "preparation never began: {journal:?}"
    );
    assert!(journal.restart_attempted.is_empty() && journal.restarted_clients.is_empty());
    let directory = scenario
        .fixture
        .data
        .join("updates")
        .join(&scenario.operation);
    assert!(
        !directory.join("source").join("launch.json").exists(),
        "no source build was launched"
    );
    assert!(
        !crate::live_update::artifacts::archive_path(
            &scenario.fixture.data,
            &scenario.operation,
            &target
        )
        .unwrap()
        .exists(),
        "no source artifact was staged or transferred"
    );
    assert_eq!(
        installed_image(&executable),
        before,
        "the shared installation is unchanged"
    );
    assert!(
        scenario.events.try_recv().is_err(),
        "the window was never asked to restart"
    );
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pane), None)
        .expect("the pane process survives");
    let after: Vec<ClientId> = Peer::connect(&scenario.fixture.socket())
        .inventory(&scenario.operation)
        .clients
        .into_iter()
        .map(|client| client.id)
        .collect();
    assert_eq!(after, clients, "the session keeps every client");
    scenario.assert_healthy(0);
}

#[test]
fn source_update_refuses_an_older_native_window_before_its_build() {
    older_native_window_refused_before_publication(true);
}

#[test]
fn source_update_refuses_an_older_native_window_before_preparation() {
    older_native_window_refused_before_publication(false);
}
