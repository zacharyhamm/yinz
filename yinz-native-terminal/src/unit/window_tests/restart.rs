//! The source window's two-phase native restart at App level, against a fake server peer and
//! a warm-script stand-in for the prepared installation (#257).
use super::*;
use interprocess::os::unix::uds_local_socket::Stream as UdsStream;
use std::os::unix::net::UnixStream;
use yinz_client::update::resume::NativeInputError;
use yinz_ipc::ipc::{IpcReceiverWithContext, IpcSenderWithContext};
use yinz_types::update_client::{NativeClaim, ParticipantRequest, Reply};

const ORIGINAL: ClientId = ClientId::new(7);

struct Fixture {
    _dir: yinz_test_support::SyncedFixture,
    executable: PathBuf,
    operation: String,
    app: App,
    peer: IpcReceiverWithContext<ClientToServerMsg>,
    target: SessionConnection,
}

/// A prepared installation that answers the native support probe and participant helpers.
fn installation(dir: &Path) -> PathBuf {
    let path = dir.join("yinz");
    let report = yinz_client::update::resume::support_report(true).unwrap();
    yinz_test_support::write_warm_script(
        &path,
        &format!(
            r#"
if [ "$1" = "{arg}" ]; then printf '%s\n' '{report}'; exit 0; fi
input=$(cat)
case "$input" in
    *'"Publish"'*) printf '{{"Ok":"publish"}}\n' ;;
    *) exit 2 ;;
esac
"#,
            arg = yinz_types::update_client::NATIVE_INPUT_SUPPORT_ARG,
        ),
    );
    path
}

fn window() -> App {
    let mut config = Config::default();
    config.terminal.system_fonts = Some(false);
    let mut app = App::new(
        crate::testing::paths(),
        TerminalArgs {
            session_name: Some("local".into()),
            rows: Some(2),
            cols: Some(18),
            ..Default::default()
        },
        CliArgs::default(),
        (config, Options::default()),
        Arc::new(|_| true),
        Clipboard::in_memory,
    )
    .unwrap();
    // No surface ever presents here, so nothing waits for the splash's live presentation.
    app.splash = None;
    app.awaiting_live_presentation = false;
    app.last_measured_geometry = Some(Geometry {
        cell: SizeInPixels {
            width: 8,
            height: 18,
        },
        grid: Size { cols: 18, rows: 2 },
    });
    app
}

/// Attach `app` locally as a CLI window and apply a first frame.
fn attach(app: &mut App, executable: &Path) -> IpcReceiverWithContext<ClientToServerMsg> {
    let (local, remote) = UnixStream::pair().unwrap();
    let sender = IpcSenderWithContext::new(UdsStream::from(local).into());
    let peer = IpcReceiverWithContext::new(UdsStream::from(remote).into());
    peer.set_recv_timeout(Some(Duration::from_secs(5))).unwrap();
    app.open_connection(
        Some(session::Connection {
            receiver: sender.get_receiver().unwrap(),
            sender: Arc::new(Mutex::new(sender)),
            endpoint: session::Endpoint::Local,
            name: "local".into(),
            write_timeout: None,
            indexed: false,
            named_startup: false,
        }),
        Host::YinzCli,
    )
    .unwrap();
    app.updates
        .as_mut()
        .unwrap()
        .set_test_executable(executable.to_owned());
    // The session already answered the capture opening's selection.
    app.handshake = session::Handshake::Selected(Default::default(), None);
    let mut frame = yinz_types::structured_render::FrameBuilder::new(18, 2, 1);
    frame.set_full_repaint(true);
    app.handle_message(
        ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        },
        || panic!("unexpected exit"),
    )
    .unwrap();
    app.connection_geometry
        .received_frame
        .then_some(())
        .expect("the first frame was applied");
    peer
}

fn target() -> SessionConnection {
    SessionConnection {
        name: Some("local".into()),
        ..Default::default()
    }
}

/// In memory where the host allows it: every restart record syncs several files, and one test makes
/// nine records in turn.
fn fixture() -> Fixture {
    let dir = yinz_test_support::SyncedFixture::new().unwrap();
    let executable = installation(dir.path());
    let mut app = window();
    // A failed restart reconnects to "local", which must not be the session of another test.
    let inputs = yinz_runtime::PathInputs::for_root(dir.path());
    app.paths = Arc::new(yinz_runtime::RuntimePaths::resolve(&inputs).unwrap());
    let peer = attach(&mut app, &executable);
    let mut fixture = Fixture {
        _dir: dir,
        executable,
        operation: uuid::Uuid::new_v4().to_string(),
        app,
        peer,
        target: target(),
    };
    fixture.publish();
    fixture
}

impl Fixture {
    fn send(&mut self, token: &str, request: ClientRequest) {
        self.app
            .handle_message(
                ServerToClientMsg::UpdateRequest(update_client::Request {
                    token: token.into(),
                    request,
                }),
                || panic!("unexpected exit"),
            )
            .unwrap();
    }

    /// The next update reply, skipping acknowledgements and focus reports.
    fn reply(&mut self) -> Reply {
        loop {
            match self
                .peer
                .recv_client_msg()
                .msg()
                .expect("native IPC reply")
                .0
            {
                ClientToServerMsg::UpdateReply(reply) => return reply,
                ClientToServerMsg::RenderFrameAck { .. }
                | ClientToServerMsg::HostTerminalFocusChanged { .. } => {},
                other => panic!("unexpected message {other:?}"),
            }
        }
    }

    fn request(&mut self, token: &str, request: ClientRequest) -> Reply {
        self.send(token, request);
        self.reply()
    }

    fn publish(&mut self) {
        let publish = ParticipantRequest::Publish {
            operation: self.operation.clone(),
        };
        let first = self.request("publish", ClientRequest::Participant(publish));
        assert_eq!(first.result, Ok(ClientReply::Pending));
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let polled = self.request(
                "publish-poll",
                ClientRequest::Poll {
                    token: "publish".into(),
                },
            );
            if polled.result != Ok(ClientReply::Pending) {
                assert!(polled.result.is_ok(), "{polled:?}");
                return;
            }
            assert!(Instant::now() < end, "publication never finished");
            std::thread::park_timeout(Duration::from_millis(5));
        }
    }

    fn restart(&self, record: Option<PathBuf>) -> ClientRequest {
        ClientRequest::Restart {
            native: Some(update_client::NativeRestart { record }),
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            executable: self.executable.clone(),
            target: self.target.clone(),
        }
    }

    /// Phase 1: drive the restart until the window answers it.
    fn prepare(&mut self, record: Option<PathBuf>) -> std::result::Result<ClientReply, String> {
        self.send("restart", self.restart(record));
        let end = Instant::now() + PREPARE_LIMIT + Duration::from_secs(5);
        while self
            .app
            .restart
            .as_ref()
            .is_some_and(|restart| !restart.held())
        {
            assert!(Instant::now() < end, "the restart never prepared");
            self.app.restart_tick(Instant::now());
            std::thread::park_timeout(Duration::from_millis(2));
        }
        let reply = self.reply();
        assert_eq!(reply.token, "restart");
        reply.result
    }

    fn prepared_record(&mut self) -> PathBuf {
        match self.prepare(None) {
            Ok(ClientReply::NativePrepared { record }) => record,
            other => panic!("expected NativePrepared, got {other:?}"),
        }
    }

    fn grant(&self, generation: u32) -> NativeGrant {
        NativeGrant {
            revision: NATIVE_RESUME_REVISION,
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            claim: NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation,
                destination: yinz_types::session_update::ServerIdentity {
                    server_pid: 1,
                    server_instance: "restart-test-destination".into(),
                },
            },
        }
    }

    fn launch(&mut self, grant: NativeGrant) -> std::result::Result<ClientReply, String> {
        let launch = ClientRequest::NativeLaunch {
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            grant,
        };
        self.request("launch", launch).result
    }

    /// The window detached from the retired source.
    fn detached(&mut self) {
        loop {
            match self.peer.recv_client_msg().msg() {
                Some((ClientToServerMsg::ClientExited, _)) => break,
                Some(_) => {},
                None => panic!("the window never detached"),
            }
        }
        assert!(self.app.sender.is_none() && self.app.messages.is_none());
    }

    /// Every failure stages a reconnect to the restart target as a participant, never
    /// staying on the retired source. The reconnect carries the failed restart, so Esc cannot
    /// cancel it and its overlay never offers to.
    fn reconnecting(&self) {
        assert!(self.app.restart.is_none());
        let pending = self
            .app
            .pending_switch
            .as_ref()
            .expect("the window stages its reconnect to the restart target");
        assert_eq!(pending.destination, "local");
        let failed = pending
            .restart
            .as_ref()
            .expect("the reconnect carries the failed restart");
        assert!(
            failed.overlay.starts_with("This window was not updated.")
                && !failed.overlay.contains("Esc"),
            "{}",
            failed.overlay
        );
        assert!(self.app.switch_notice.is_none());
        assert_eq!(
            session::Participation::of(&self.app.opening_handshake(&self.app.endpoint)),
            session::Participation::Participant,
            "the reconnect opening advertises native participation"
        );
    }

    /// Esc leaves the failed restart's reconnect staged.
    fn escape_keeps_reconnect(&mut self) {
        let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
        self.app.key_pressed(&escape, false).unwrap();
        self.reconnecting();
    }

    /// After a failed exec: an exec refusal, then the detach, with the reconnect staged.
    fn failed_exec(&mut self) {
        self.prepared_record();
        self.app.exec = refuse_exec;
        assert_eq!(self.launch(self.grant(1)), Ok(ClientReply::Restarting));
        self.detached();
        self.reconnecting();
    }

    /// Poll the staged reconnect until `done`.
    fn reconnect_until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let id = self.app.pending_switch.as_ref().unwrap().id;
        let limit = Instant::now() + yinz_test_support::default_timeout();
        while !done(&self.app) {
            assert!(Instant::now() < limit, "timed out waiting for {what}");
            self.app.receive_switch(id, Instant::now()).unwrap();
            std::thread::park_timeout(Duration::from_millis(2));
        }
    }

    /// The window shows the way back instead of dropping input.
    fn assert_reconnect_failed(&self, cause: &str) {
        assert!(self.app.pending_switch.is_none());
        assert!(self.app.sender.is_none() && self.app.messages.is_none());
        assert!(matches!(self.app.error_screen, ErrorScreen::ConnectionLost));
        let text = self.app.startup_error.as_deref().expect("an error window");
        for expected in [
            "This window was not updated and could not reconnect to local.",
            "Press Esc or close this window to exit.",
            "`yinz terminal -- local`",
            "`yinz update --resume-client 7 --client CURRENT --session local`",
            "exec-failed",
            cause,
        ] {
            assert!(text.contains(expected), "{text:?} lacks {expected:?}");
        }
        assert!(
            self.app.error.is_some(),
            "the run fails after the window closes"
        );
    }
}

fn reconnect_peer() -> (AttachedSender, IpcReceiverWithContext<ClientToServerMsg>) {
    let (local, remote) = UnixStream::pair().unwrap();
    let sender = IpcSenderWithContext::new(UdsStream::from(local).into());
    let peer = IpcReceiverWithContext::new(UdsStream::from(remote).into());
    peer.set_recv_timeout(Some(Duration::from_secs(5))).unwrap();
    (AttachedSender::new(Arc::new(Mutex::new(sender))), peer)
}

fn refuse_exec(
    _: &BoundRecord,
    _: &PinnedExecutable,
    _: &AttemptTicket,
    _: &NativeGrant,
) -> anyhow::Error {
    anyhow::Error::new(NativeInputError::ExecFailed(nix::libc::ENOEXEC))
        .context("exec pinned native resume executable")
}

fn mismatch_exec(
    _: &BoundRecord,
    _: &PinnedExecutable,
    _: &AttemptTicket,
    _: &NativeGrant,
) -> anyhow::Error {
    anyhow::Error::new(NativeInputError::IdentityMismatch).context("refuse native resume exec")
}

fn attempt_exists(record: &Path) -> bool {
    std::fs::read_dir(record.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| entry.file_name().to_string_lossy().contains("attempt"))
}

#[test]
fn native_restart_failed_exec_keeps_record_and_reconnects_as_participant() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    assert!(record.exists(), "phase 1 writes the bound record");
    assert!(!attempt_exists(&record), "no attempt exists before a grant");
    fixture.app.exec = refuse_exec;
    assert_eq!(
        fixture.launch(fixture.grant(1)),
        Ok(ClientReply::Restarting)
    );
    fixture.detached();
    assert!(
        attempt_exists(&record),
        "the launch authorized a forward attempt"
    );
    assert_eq!(
        fixture.app.native_record.as_ref().map(BoundRecord::path),
        Some(record.clone()),
        "exec-failed keeps the record for a newer attempt"
    );
    assert!(record.exists());
    fixture.reconnecting();
}

#[test]
fn native_restart_non_retryable_exec_failure_discards_record() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    fixture.app.exec = mismatch_exec;
    assert_eq!(
        fixture.launch(fixture.grant(1)),
        Ok(ClientReply::Restarting)
    );
    fixture.detached();
    assert!(fixture.app.native_record.is_none());
    assert!(!record.exists(), "identity-mismatch discards the record");
    fixture.reconnecting();
}

#[test]
fn native_restart_retry_reuses_the_kept_record_with_a_newer_attempt() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    fixture.app.exec = refuse_exec;
    assert_eq!(
        fixture.launch(fixture.grant(1)),
        Ok(ClientReply::Restarting)
    );
    fixture.detached();
    // The reconnected window: a fresh local attachment of the same session.
    fixture.app.pending_switch = None;
    fixture.app.switch_notice = None;
    let executable = fixture.executable.clone();
    fixture.peer = attach(&mut fixture.app, &executable);
    fixture.publish();
    assert_eq!(
        fixture.prepare(Some(record.clone())),
        Ok(ClientReply::NativePrepared {
            record: record.clone()
        }),
        "a retry names the journal's record and reuses it"
    );
    assert_eq!(
        fixture.launch(fixture.grant(2)),
        Ok(ClientReply::Restarting)
    );
    fixture.detached();
    assert_eq!(
        fixture.app.native_record.as_ref().map(BoundRecord::path),
        Some(record)
    );
}

#[test]
fn native_restart_hold_limit_cancels_keeps_record_and_reconnects() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    fixture.app.restart.as_mut().unwrap().expire();
    fixture.app.restart_tick(Instant::now());
    assert_eq!(
        fixture.app.native_record.as_ref().map(BoundRecord::path),
        Some(record.clone()),
        "a launch that never came keeps the record for a retry"
    );
    assert!(record.exists() && !attempt_exists(&record));
    fixture.reconnecting();
    // A late launch is refused: nothing is prepared any more.
    assert!(fixture.launch(fixture.grant(1)).is_err());
}

#[test]
fn native_restart_mismatched_launch_keeps_the_prepared_state() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    let mut other = fixture.grant(1);
    other.source_client = ClientId::new(ORIGINAL.get() + 1);
    assert!(fixture
        .launch(other)
        .unwrap_err()
        .contains("does not match"));
    let mut stale = fixture.grant(1);
    stale.operation = uuid::Uuid::new_v4().to_string();
    assert!(fixture
        .launch(stale)
        .unwrap_err()
        .contains("does not match"));
    assert!(fixture.app.restart.as_ref().is_some_and(Restart::held));
    assert!(
        !attempt_exists(&record),
        "a refused launch authorizes nothing"
    );
    assert!(fixture.app.sender.is_some(), "the window stays attached");
}

#[test]
fn native_restart_launch_limit_refuses_before_replying() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    // A superseded holder that never releases its claim outlasts the launch's unclaimed wait.
    let _holder = nix::fcntl::Flock::lock(
        std::fs::File::open(&record).unwrap(),
        nix::fcntl::FlockArg::LockExclusive,
    )
    .unwrap();
    let refused = fixture.launch(fixture.grant(2)).unwrap_err();
    assert!(refused.starts_with("busy"), "{refused}");
    assert_eq!(
        fixture.app.native_record.as_ref().map(BoundRecord::path),
        Some(record),
        "busy keeps the record"
    );
    fixture.reconnecting();
}

#[test]
fn native_restart_refuses_invalid_requests_up_front() {
    let mut fixture = fixture();
    let refused = |fixture: &mut Fixture, request: ClientRequest, expected: &str| {
        let reply = fixture.request("invalid", request);
        let error = reply.result.unwrap_err();
        assert!(error.contains(expected), "{error:?} lacks {expected:?}");
        assert!(fixture.app.restart.is_none() && fixture.app.capture_pending.is_none());
    };
    let mut request = fixture.restart(None);
    if let ClientRequest::Restart { operation, .. } = &mut request {
        *operation = uuid::Uuid::new_v4().to_string();
    }
    refused(&mut fixture, request, "acknowledged publication");
    let mut request = fixture.restart(None);
    if let ClientRequest::Restart { target, .. } = &mut request {
        target.name = Some("elsewhere".into());
    }
    refused(&mut fixture, request, "not this window's session");
    let mut request = fixture.restart(None);
    if let ClientRequest::Restart { executable, .. } = &mut request {
        *executable = "/usr/bin/true".into();
    }
    refused(&mut fixture, request, "prepared installation");
    // An ANSI restart keeps its old refusal.
    let mut request = fixture.restart(None);
    if let ClientRequest::Restart { native, .. } = &mut request {
        *native = None;
    }
    refused(&mut fixture, request, "restart readiness");
    // A launch without a prepared restart.
    let launch = ClientRequest::NativeLaunch {
        operation: fixture.operation.clone(),
        source_client: ORIGINAL,
        grant: fixture.grant(1),
    };
    refused(&mut fixture, launch, "no prepared native restart");
    // Readiness belongs to a promoted successor only.
    let ready = ClientRequest::Ready {
        operation: fixture.operation.clone(),
        source_client: ORIGINAL,
    };
    refused(&mut fixture, ready, "restart readiness");
    // One restart at a time.
    fixture.send("first", fixture.restart(None));
    assert!(fixture.app.restart.is_some());
    let second = fixture.restart(None);
    let error = fixture.request("second", second).result.unwrap_err();
    assert!(error.contains("already in progress"), "{error}");
    assert!(
        fixture.app.sender.is_some(),
        "refusals keep the window attached"
    );
}

#[test]
fn native_restart_updates_disabled_windows_refuse_before_dispatch() {
    let dir = yinz_test_support::SyncedFixture::new().unwrap();
    let executable = installation(dir.path());
    let mut app = window();
    let peer = attach(&mut app, &executable);
    app.updates = None;
    let mut fixture = Fixture {
        _dir: dir,
        executable,
        operation: uuid::Uuid::new_v4().to_string(),
        app,
        peer,
        target: target(),
    };
    let request = fixture.restart(None);
    let reply = fixture.request("disabled", request);
    assert_eq!(
        reply.result.unwrap_err(),
        "update participation is disabled for this attachment"
    );
    assert!(fixture.app.restart.is_none());
}

#[test]
fn native_restart_closing_the_window_discards_an_unclaimed_record() {
    let mut fixture = fixture();
    let record = fixture.prepared_record();
    fixture.app.discard_native_record();
    assert!(fixture.app.restart.is_none());
    assert!(!record.exists(), "closing discards the held record");
}

impl Fixture {
    /// The coordinator retires the source before it restarts clients; Screen tells every
    /// attached client the new name.
    fn rename(&mut self, name: &str) {
        self.app
            .handle_message(
                ServerToClientMsg::RenamedSession { name: name.into() },
                || panic!("unexpected exit"),
            )
            .unwrap();
        assert_eq!(self.app.args.session_name.as_deref(), Some(name));
    }
}

/// The state's session target in a bound record.
fn recorded_target(record: &Path) -> serde_json::Value {
    let envelope: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    envelope["state"]["target"]["name"].clone()
}

#[test]
fn native_restart_after_source_retirement_targets_the_replacement_name() {
    let mut fixture = fixture();
    let retired = format!(".retired-{}", fixture.operation);
    fixture.rename(&retired);
    // The retired source itself is never a target: commit kills it.
    let mut request = fixture.restart(None);
    if let ClientRequest::Restart { target, .. } = &mut request {
        target.name = Some(retired.clone().into());
    }
    let error = fixture.request("retired", request).result.unwrap_err();
    assert!(error.contains("not this window's session"), "{error}");
    // The coordinator names the original session, which the replacement now holds.
    let record = fixture.prepared_record();
    assert_eq!(
        recorded_target(&record),
        "local",
        "the bound state reopens the replacement, never the retired source"
    );
    fixture.app.exec = refuse_exec;
    assert_eq!(
        fixture.launch(fixture.grant(1)),
        Ok(ClientReply::Restarting)
    );
    fixture.detached();
    fixture.reconnecting();
}

#[test]
fn native_restart_refuses_the_pre_rename_name_unless_retired_for_this_operation() {
    let mut fixture = fixture();
    // Another operation's retirement, or an ordinary rename, does not make the old name this
    // window's session.
    fixture.rename(&format!(".retired-{}", uuid::Uuid::new_v4()));
    let error = fixture
        .request("other-operation", fixture.restart(None))
        .result
        .unwrap_err();
    assert!(error.contains("not this window's session"), "{error}");
    fixture.rename("renamed");
    let error = fixture
        .request("user-rename", fixture.restart(None))
        .result
        .unwrap_err();
    assert!(error.contains("not this window's session"), "{error}");
    assert!(fixture.app.restart.is_none() && fixture.app.sender.is_some());
}

#[test]
fn native_restart_failed_exec_reconnect_ignores_esc() {
    let mut fixture = fixture();
    fixture.failed_exec();
    fixture.escape_keeps_reconnect();
    // Input has nowhere to go until the reconnect lands, and the overlay says so.
    let failed = fixture.app.pending_switch.as_ref().unwrap();
    let overlay = &failed.restart.as_ref().unwrap().overlay;
    assert!(
        overlay.contains("input resumes when it appears"),
        "{overlay}"
    );
}

#[test]
fn native_restart_hold_limit_reconnect_ignores_esc() {
    let mut fixture = fixture();
    fixture.prepared_record();
    fixture.app.restart.as_mut().unwrap().expire();
    fixture.app.restart_tick(Instant::now());
    // Still attached to the source that commit retires: Esc must not leave it there.
    assert!(fixture.app.sender.is_some());
    fixture.escape_keeps_reconnect();
}

#[test]
fn native_restart_failed_reconnect_opens_an_error_window() {
    let mut fixture = fixture();
    fixture.failed_exec();
    fixture.app.pending_failed(
        anyhow!("replacement refused the attachment"),
        Instant::now(),
    );
    fixture.assert_reconnect_failed("replacement refused the attachment");
}

#[test]
fn native_restart_expired_reconnect_opens_an_error_window() {
    let mut fixture = fixture();
    fixture.failed_exec();
    assert!(fixture
        .app
        .expire_pending(Instant::now() + FIRST_FRAME_TIMEOUT + Duration::from_secs(1)));
    fixture.assert_reconnect_failed("timed out waiting for destination");
}

/// Nothing was switched here, and the update is what failed. The log still tells the reasons apart.
#[test]
fn native_restart_reconnect_that_the_session_ends_names_no_switch() {
    for exit_reason in [
        ExitReason::Normal,
        ExitReason::NormalDetached,
        ExitReason::KickedByHost,
    ] {
        let mut fixture = fixture();
        fixture.failed_exec();
        // Stand in for the replacement: the staged reconnect opens this peer.
        let (destination, _destination_peer) = reconnect_peer();
        let (opening_tx, opening) = mpsc::channel();
        opening_tx.send(Ok(("local".into(), destination))).unwrap();
        let (events, messages) = reader_queue();
        let pending = fixture.app.pending_switch.as_mut().unwrap();
        pending.opening = Some(opening);
        pending.messages = messages;
        let reason = format!("{exit_reason:?}");
        events
            .send(Ok(ServerToClientMsg::Exit { exit_reason }))
            .unwrap();
        let warnings = crate::window::tests::logged_during(log::Level::Warn, || {
            fixture.reconnect_until("the error window", |app| app.startup_error.is_some());
        });

        let said = "The reconnect failed: the session closed the connection before the window \
                    could use it\n";
        fixture.assert_reconnect_failed(said);
        let text = fixture.app.startup_error.as_deref().unwrap();
        assert!(!text.contains("switch"), "{text}");
        let logged = format!("the session closed a connection that the window opened: {reason}");
        assert_eq!(
            warnings.iter().filter(|line| **line == logged).count(),
            1,
            "{warnings:?}"
        );
    }
}

/// The replacement has ended meanwhile. A server started in its place, or one that restores the
/// checkpoint, would be another session.
#[test]
fn native_restart_reconnect_to_an_ended_target_creates_nothing() {
    let mut fixture = fixture();
    let paths = fixture.app.paths.clone();
    let saved = paths.session_layout_cache_file(&"local".into());
    std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
    std::fs::write(&saved, "layout { pane; }\n").unwrap();
    fixture.failed_exec();
    fixture.reconnect_until("the error window", |app| app.startup_error.is_some());
    fixture.assert_reconnect_failed("could not connect to session \"local\"");
    assert!(!paths.socket_dir().join("local").exists());
}

/// The coordinator asked for the tab and pane that the window showed, and the session still takes
/// it for one that can be updated.
#[test]
fn native_restart_reconnect_attaches_at_the_targets_tab_and_pane() {
    let mut fixture = fixture();
    let (tab, pane) = (
        Some(yinz_types::internal_ids::TabNumber::new(3)),
        Some(yinz_types::data::PaneId::Terminal(
            yinz_types::internal_ids::TerminalId::new(5),
        )),
    );
    fixture.target.tab_position = tab;
    fixture.target.pane_id = pane;
    let socket = fixture.app.paths.socket_dir().join("local");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let (attach, attached) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut peer =
            IpcReceiverWithContext::<ClientToServerMsg>::new(UdsStream::from(stream).into());
        let opening = peer.recv_client_msg().msg().map(|(message, _)| message);
        // The window keeps the connection until the test ends.
        let _ = attach.send((opening, peer));
    });
    fixture.failed_exec();
    let (opening, _peer) = attached
        .recv_timeout(yinz_test_support::default_timeout())
        .unwrap();
    let Some(ClientToServerMsg::AttachClient {
        cli_assets,
        tab_number_to_focus,
        pane_to_focus,
    }) = opening
    else {
        panic!("expected an attachment, got {opening:?}");
    };
    assert_eq!((tab_number_to_focus, pane_to_focus), (tab, pane));
    assert!(cli_assets.native_participant.is_some() && cli_assets.supports_source_update);
    assert!(cli_assets.supports_session_requests);
}

#[test]
fn native_restart_completed_reconnect_accepts_input_and_explains_recovery() {
    let mut fixture = fixture();
    fixture.failed_exec();
    // Stand in for the replacement: the staged reconnect opens this peer.
    let (destination, mut destination_peer) = reconnect_peer();
    let (opening_tx, opening) = mpsc::channel();
    opening_tx.send(Ok(("local".into(), destination))).unwrap();
    let (events, messages) = reader_queue();
    let pending = fixture.app.pending_switch.as_mut().unwrap();
    let id = pending.id;
    pending.handshake = session::Handshake::Selected(Default::default(), None);
    pending.opening = Some(opening);
    pending.messages = messages;
    fixture.app.receive_switch(id, Instant::now()).unwrap();
    let mut frame = yinz_types::structured_render::FrameBuilder::new(18, 2, 3);
    frame.set_full_repaint(true);
    events
        .send(Ok(ServerToClientMsg::RenderFrame {
            frame: frame.finish(),
        }))
        .unwrap();
    fixture.app.receive_switch(id, Instant::now()).unwrap();
    assert!(fixture.app.pending_switch.is_none(), "the reconnect landed");
    assert_eq!(fixture.app.connection_id, id);
    assert!(fixture.app.sender.is_some() && fixture.app.messages.is_some());
    let notice = fixture
        .app
        .switch_notice
        .clone()
        .expect("a recovery notice");
    for expected in [
        "This window was not updated and still runs the previous version. Esc dismisses.",
        "`yinz update --resume-client 7 --client CURRENT --session local`",
        "`yinz action list-clients`",
        "exec-failed",
    ] {
        assert!(notice.contains(expected), "{notice:?} lacks {expected:?}");
    }
    // Esc dismisses the notice like any other switch notice.
    let escape = keyboard::Press::new(Key::Named(NamedKey::Escape), ModifiersState::empty());
    fixture.app.key_pressed(&escape, false).unwrap();
    assert!(fixture.app.switch_notice.is_none());
    // The window accepts input on its new attachment.
    let key = keyboard::Press::new(Key::Character("x".into()), ModifiersState::empty());
    fixture.app.key_pressed(&key, false).unwrap();
    loop {
        match destination_peer.recv_client_msg().msg() {
            Some((ClientToServerMsg::Key { key, .. }, _)) => {
                assert_eq!(key.bare_key, yinz_types::data::BareKey::Char('x'));
                break;
            },
            Some(_) => {},
            None => panic!("input never reached the replacement"),
        }
    }
}

/// The staged session asked this window's helper for work. Its job goes with the switch, and not
/// only when the reconnect finds the switch still there.
#[test]
fn native_restart_launch_retires_the_staged_switch_updates() {
    use crate::window::tests::{begin_test_switch, switch_peer};
    let mut fixture = fixture();
    fixture.prepared_record();
    let (opened, staged) = begin_test_switch(&mut fixture.app, Some("peer"), Instant::now());
    let (sender, mut peer) = switch_peer();
    opened.send(Ok(("peer".into(), sender))).unwrap();
    let id = fixture.app.pending_switch.as_ref().unwrap().id;
    let mut request = |app: &mut App, token: &str, request| {
        staged
            .send(Ok(ServerToClientMsg::UpdateRequest(
                update_client::Request {
                    token: token.into(),
                    request,
                },
            )))
            .unwrap();
        app.receive_switch(id, Instant::now()).unwrap();
        match peer.recv_client_msg().msg().expect("a reply").0 {
            ClientToServerMsg::UpdateReply(reply) => reply.result,
            other => panic!("unexpected message {other:?}"),
        }
    };
    let poll = || ClientRequest::Poll {
        token: "job".into(),
    };
    let publish = ParticipantRequest::Publish {
        operation: fixture.operation.clone(),
    };
    assert_eq!(
        request(&mut fixture.app, "job", ClientRequest::Participant(publish)),
        Ok(ClientReply::Pending)
    );
    let end = Instant::now() + yinz_test_support::default_timeout();
    let finished = loop {
        let polled = request(&mut fixture.app, "poll", poll());
        if polled != Ok(ClientReply::Pending) {
            break polled;
        }
        assert!(Instant::now() < end, "the staged job never finished");
        std::thread::park_timeout(Duration::from_millis(5));
    };
    assert!(finished.is_ok(), "{finished:?}");
    let asked = |app: &mut App| {
        let mut answer = None;
        app.updates
            .as_mut()
            .unwrap()
            .reply_to(
                id,
                update_client::Request {
                    token: "after".into(),
                    request: poll(),
                },
                |reply| {
                    answer = Some(reply.result);
                    Ok(())
                },
            )
            .unwrap();
        answer.unwrap()
    };
    assert_eq!(asked(&mut fixture.app), finished);

    fixture.app.exec = refuse_exec;
    assert_eq!(
        fixture.launch(fixture.grant(1)),
        Ok(ClientReply::Restarting)
    );
    fixture.detached();
    let error = asked(&mut fixture.app).unwrap_err();
    assert!(error.contains("unknown update request token"), "{error}");
    fixture.reconnecting();
}

/// The new image could not reap the `ssh` of a switch the old one had staged.
#[test]
fn native_restart_exec_finds_a_staged_ssh_switch_released() {
    use crate::prepared_tests::{stub_ssh, Fixture as Forward, Mode};
    use crate::window::local_entry_test::route;
    const TEST: &str =
        "window::restart::tests::native_restart_exec_finds_a_staged_ssh_switch_released";
    thread_local! {
        static FORWARD: RefCell<Option<Forward>> = const { RefCell::new(None) };
    }
    fn exec(
        record: &BoundRecord,
        executable: &PinnedExecutable,
        ticket: &AttemptTicket,
        grant: &NativeGrant,
    ) -> anyhow::Error {
        let forward = FORWARD.take().expect("exec ran once");
        assert!(forward.reaped() && !forward.socket().exists());
        refuse_exec(record, executable, ticket, grant)
    }
    if stub_ssh() {
        return;
    }
    let mut fixture = fixture();
    fixture.prepared_record();
    let (forward, prepared) = Forward::start(TEST, Mode::Relay);
    fixture.app.hooks = Some(route::HOOKS);
    route::stage_remote(&mut fixture.app, route::forward_after(prepared, || {}));
    let _peer = forward.accept_peer();
    assert!(forward.alive());
    FORWARD.set(Some(forward));
    fixture.app.exec = exec;
    assert_eq!(
        fixture.launch(fixture.grant(1)),
        Ok(ClientReply::Restarting)
    );
    assert!(FORWARD.take().is_none(), "the exec was never reached");
    fixture.detached();
    fixture.reconnecting();
}

#[test]
fn native_restart_checks_named_record_before_reuse() {
    use yinz_client::update::resume::{
        native_input::{BACKUP_FILE, MARKER_FILE},
        open_input, record_recoverable,
    };
    for case in [
        "present",
        "consumed",
        "pin",
        "operation",
        "client",
        "missing",
        "invalid",
        "backup",
        "directory",
    ] {
        let mut fixture = fixture();
        let mut state = crate::window::local_entry_test::route::resume_state();
        let id = uuid::Uuid::parse_str(&fixture.operation).unwrap();
        state.operation = if case == "operation" {
            uuid::Uuid::new_v4()
        } else {
            id
        };
        state.source_client = if case == "client" {
            ClientId::new(8)
        } else {
            ORIGINAL
        };
        state.target = fixture.target.clone();
        state.grant = None;
        let root = fixture.app.paths.tmp_dir();
        yinz_runtime::shared::ensure_secure_dir(root).unwrap();
        let rollback = ExecutableIdentity::current().unwrap();
        let forward = if case == "pin" {
            rollback
        } else {
            ExecutableIdentity::of_path(&fixture.executable).unwrap()
        };
        let mut record = state
            .write_bound_in(root, Executables { forward, rollback })
            .unwrap();
        let path = record.path();
        let dir = path.parent().unwrap();
        if case != "present" {
            let ticket = record
                .authorize(Direction::Rollback, &fixture.grant(1).claim)
                .unwrap();
            let _released = open_input(&path, &ticket)
                .unwrap()
                .consume()
                .unwrap()
                .relinquish();
        }
        match case {
            "missing" => std::fs::remove_file(dir.join(MARKER_FILE)).unwrap(),
            "invalid" => std::fs::write(dir.join(MARKER_FILE), b"invalid").unwrap(),
            "backup" => std::fs::remove_file(dir.join(BACKUP_FILE)).unwrap(),
            "directory" => std::fs::remove_dir_all(dir).unwrap(),
            _ => {},
        }
        let contents = || {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), std::fs::read(entry.path()).unwrap())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = contents();
        let Ok(ClientReply::NativePrepared { record: actual }) =
            fixture.prepare(Some(path.clone()))
        else {
            panic!("not prepared for {case}")
        };
        assert_eq!(
            actual == path,
            matches!(case, "present" | "consumed"),
            "{case}"
        );
        assert!(record_recoverable(&actual, id, ORIGINAL).unwrap());
        assert_eq!(contents(), before, "{case}");
        fixture.app.discard_native_record();
        drop(record);
        assert!(!actual.parent().unwrap().exists());
    }
}
