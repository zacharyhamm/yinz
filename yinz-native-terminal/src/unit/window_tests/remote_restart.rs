//! A `yinz terminal --remote` window as an in-place update participant (#260), over a relayed
//! stub forward: its opening, its restart record, the forward's release around the exec, its
//! reconnect after a failed restart (beside a healthy source, or retried with recovery's
//! backoff once the forward is gone), a loss while the restart is held, and recovery while the
//! source is retired.
use super::*;
use crate::prepared_tests::{stub_ssh, Fixture, Mode};
use crate::window::restart::{
    detach_limit, FailedRestart, FORWARD_RELEASE_LIMIT, LAUNCH_LIMIT, PREPARE_LIMIT,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use yinz_client::update::resume::{AttemptTicket, BoundRecord, NativeInputError, PinnedExecutable};
use yinz_types::data::ClientId;
use yinz_types::update_client::{
    self, ClientReply, ClientRequest, NativeClaim, NativeGrant, ParticipantRequest, Reply,
    NATIVE_RESUME_REVISION,
};

const ORIGINAL: ClientId = ClientId::new(7);

/// The settings the window's launch read.
fn launch_settings() -> crate::remote::RemoteSettings {
    crate::remote::RemoteSettings {
        env: yinz_types::envs::EnvironmentVariables::from_data(
            [("SSH_AUTH_SOCK".into(), "/launch/agent.sock".into())].into(),
        ),
        transport: yinz_types::input::native_terminal::RemoteTransport::Quic,
        quic_keep_alive_ms: "2000".parse().unwrap(),
    }
}

/// A prepared installation that answers the native and remote-target support probes and the
/// participant helpers.
pub(super) fn installation(dir: &Path) -> PathBuf {
    let path = dir.join("yinz");
    write_installation(&path, true);
    path
}

/// Write the installation at `path`. Without `remote`, it is an older image that answers the
/// native probe but not the remote-target probe.
pub(super) fn write_installation(path: &Path, remote: bool) {
    let support = yinz_client::update::resume::support_report(true).unwrap();
    let target = if remote {
        let report = yinz_client::update::resume::remote_target_support_report(true).unwrap();
        format!(
            r#"if [ "$1" = "{}" ]; then printf '%s\n' '{report}'; exit 0; fi"#,
            update_client::NATIVE_REMOTE_TARGET_SUPPORT_ARG
        )
    } else {
        String::new()
    };
    yinz_test_support::write_warm_script(
        path,
        &format!(
            r#"
if [ "$1" = "{publisher}" ]; then printf '%s\n' '{publisher_report}'; exit 0; fi
if [ "$1" = "{input}" ] && [ -e "{refusal}" ]; then exit 3; fi
if [ "$1" = "{input}" ]; then printf '%s\n' '{support}'; exit 0; fi
{target}
input=$(cat)
case "$input" in
    *'"Inventory"'*) printf '{{"Ok":{{"capabilities":{{}},"value":"parked"}}}}\n' ;;
    *'"Status"'*) printf '{{"Ok":"status"}}\n' ;;
    *'"Publish"'*) printf '{{"Ok":"publish"}}\n' ;;
    *) exit 2 ;;
esac
"#,
            input = update_client::NATIVE_INPUT_SUPPORT_ARG,
            refusal = path.with_extension("refuse").display(),
            publisher = update_client::NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG,
            publisher_report = yinz_client::update::resume::publisher_support_report(true).unwrap(),
        ),
    );
}

pub(super) fn refuse_exec(
    _: &BoundRecord,
    _: &PinnedExecutable,
    _: &AttemptTicket,
    _: &NativeGrant,
) -> anyhow::Error {
    anyhow::Error::new(NativeInputError::ExecFailed(nix::libc::ENOEXEC))
        .context("exec pinned native resume executable")
}

/// Whether the gate was open when [`exec_after_teardown`] ran.
static TORN_DOWN: AtomicBool = AtomicBool::new(false);
static EXEC_WAITED: AtomicBool = AtomicBool::new(false);

fn exec_after_teardown(
    record: &BoundRecord,
    image: &PinnedExecutable,
    ticket: &AttemptTicket,
    grant: &NativeGrant,
) -> anyhow::Error {
    EXEC_WAITED.store(TORN_DOWN.load(Ordering::Acquire), Ordering::Release);
    refuse_exec(record, image, ticket, grant)
}

/// When [`timed_exec`] ran.
static EXECUTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

fn timed_exec(
    record: &BoundRecord,
    image: &PinnedExecutable,
    ticket: &AttemptTicket,
    grant: &NativeGrant,
) -> anyhow::Error {
    EXECUTED.get_or_init(Instant::now);
    refuse_exec(record, image, ticket, grant)
}

/// An exec the kernel denies, as on a `noexec` mount: its reason reads `Permission denied`.
fn deny_exec(
    _: &BoundRecord,
    _: &PinnedExecutable,
    _: &AttemptTicket,
    _: &NativeGrant,
) -> anyhow::Error {
    anyhow::Error::new(NativeInputError::ExecFailed(nix::libc::EACCES))
        .context("exec pinned native resume executable")
}

/// A participating remote window with a published installation.
struct Participant {
    test: String,
    window: RemoteWindow,
    replacements: Replacements,
    _dir: tempfile::TempDir,
    executable: PathBuf,
    operation: String,
}

impl Participant {
    fn attach(test: &str) -> Self {
        let replacements = Replacements::default();
        let (mut window, assets) =
            RemoteWindow::attach_participant(test, &replacements, launch_settings());
        assert_eq!(
            assets.native_participant,
            Some(update_client::NATIVE_PARTICIPANT_REVISION)
        );
        assert!(assets.supports_source_update && assets.native_remote);
        assert!(assets.supports_session_requests);
        let dir = tempfile::tempdir().unwrap();
        let executable = installation(dir.path());
        window
            .app
            .updates
            .as_mut()
            .expect("a remote CLI window serves updates")
            .set_test_executable(executable.clone());
        let mut participant = Self {
            test: test.to_owned(),
            window,
            replacements,
            _dir: dir,
            executable,
            operation: uuid::Uuid::new_v4().to_string(),
        };
        participant.publish();
        participant
    }

    fn peer(&mut self) -> &mut RemotePeer {
        self.window.peer.as_mut().expect("the session end is open")
    }

    fn send(&mut self, token: &str, request: ClientRequest) {
        self.window
            .app
            .handle_message(
                ServerToClientMsg::UpdateRequest(update_client::Request {
                    token: token.into(),
                    request,
                }),
                || panic!("unexpected exit"),
            )
            .unwrap();
    }

    fn reply(&mut self) -> Reply {
        loop {
            match self.peer().recv() {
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

    fn restart(&self) -> ClientRequest {
        ClientRequest::Restart {
            native: Some(update_client::NativeRestart { record: None }),
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            executable: self.executable.clone(),
            target: SessionConnection {
                name: Some("work".into()),
                ..Default::default()
            },
        }
    }

    /// Phase 1 until the window holds its prepared restart; returns the record.
    fn prepare(&mut self) -> PathBuf {
        self.send("restart", self.restart());
        let end = Instant::now() + PREPARE_LIMIT + Duration::from_secs(5);
        while self
            .window
            .app
            .restart
            .as_ref()
            .is_some_and(|restart| !restart.held())
        {
            assert!(Instant::now() < end, "the restart never prepared");
            self.window.app.restart_tick(Instant::now());
            std::thread::park_timeout(Duration::from_millis(2));
        }
        let reply = self.reply();
        assert_eq!(reply.token, "restart");
        match reply.result {
            Ok(ClientReply::NativePrepared { record }) => record,
            other => panic!("expected NativePrepared, got {other:?}"),
        }
    }

    /// Replace the published installation with an older image that refuses the remote target,
    /// so the restart is refused before exec while the forward is healthy.
    fn refuse_remote_target(&self) {
        write_installation(&self.executable, false);
    }

    /// Phase 1 until the window gave up its restart, which it refused before exec.
    fn refuse_restart(&mut self) {
        self.send("restart", self.restart());
        let end = Instant::now() + PREPARE_LIMIT + Duration::from_secs(5);
        while self.window.app.restart.is_some() {
            assert!(Instant::now() < end, "the restart never ended");
            self.window.app.restart_tick(Instant::now());
            std::thread::park_timeout(Duration::from_millis(2));
        }
    }

    /// The refused window stays attached to its source through a healthy forward, so the
    /// coordinator sees a refusing client, while its reconnect to the restart target on its own
    /// host is staged beside it.
    fn beside_source(&self) -> &FailedRestart {
        let app = &self.window.app;
        assert!(app.restart.is_none() && app.startup_error.is_none());
        assert!(
            app.sender.is_some() && app.prepared.is_some() && !app.recovering(),
            "the window stays attached to its source"
        );
        assert!(
            !self.window.fixture.reaped(),
            "the source's forward is still running"
        );
        assert!(app.updates.is_some());
        let pending = app.pending_switch.as_ref().expect("a staged reconnect");
        assert!(pending.attempt.is_some() && pending.restart.is_none());
        assert_eq!(pending.destination, "work");
        app.reconnecting_beside_source()
            .expect("the reconnect carries the failed restart")
    }

    fn launch(&self) -> ClientRequest {
        ClientRequest::NativeLaunch {
            operation: self.operation.clone(),
            source_client: ORIGINAL,
            grant: NativeGrant {
                revision: NATIVE_RESUME_REVISION,
                operation: self.operation.clone(),
                source_client: ORIGINAL,
                claim: NativeClaim {
                    attempt: uuid::Uuid::new_v4(),
                    generation: 1,
                    destination: yinz_types::session_update::ServerIdentity {
                        server_pid: 1,
                        server_instance: "remote-restart-destination".into(),
                    },
                },
            },
        }
    }

    /// The window recovers to the restart target on its own host, still a participant and
    /// carrying the failed restart.
    fn reconnecting(&self) -> &FailedRestart {
        let app = &self.window.app;
        assert!(app.restart.is_none());
        assert!(
            app.recovering(),
            "a remote window reconnects through recovery"
        );
        assert!(app.startup_error.is_none());
        assert_eq!(app.args.session_name.as_deref(), Some("work"));
        assert!(
            app.updates.is_some(),
            "the window stays an update participant"
        );
        app.restart_recovery
            .as_ref()
            .expect("the recovery carries the failed restart")
    }

    /// Run the attempt that is due now and wait for its refusal by the default replacement
    /// forward, a transient `Connection refused`. Returns when the next attempt is due.
    fn refused_attempt(&mut self) -> Instant {
        self.window.tick(Instant::now());
        assert!(
            self.window.app.pending_switch.is_some(),
            "the first reconnect attempt is due at once"
        );
        self.window
            .pump("the refused attempt", |app| app.pending_switch.is_none());
        self.reconnecting();
        self.window
            .app
            .recovery
            .as_ref()
            .and_then(|recovery| recovery.reconnecting.as_ref()?.next_retry)
            .expect("a refused attempt schedules the next with backoff")
    }

    /// A transient refusal, then a reconnect after the backoff that lands on the restart
    /// target as a participant. Returns the notice the reconnected window shows and the
    /// replacement forward, whose session end the caller keeps.
    fn reconnect_after_refusal(&mut self) -> (String, Fixture, RemotePeer) {
        let expected = self.reconnecting().notice();
        let next = self.refused_attempt();
        self.reconnect_at(next, expected)
    }

    /// The attempt due at `next` lands on the restart target as a participant and shows
    /// `expected`, after one refused attempt.
    fn reconnect_at(&mut self, next: Instant, expected: String) -> (String, Fixture, RemotePeer) {
        let (replacement, prepared) = Fixture::start(&self.test, Mode::Relay);
        self.replacements.push(Ok(prepared));
        self.window.tick(next);
        let mut peer = RemotePeer::new(replacement.accept_peer());
        let assets = peer.opened_assets(&self.window.app.paints);
        assert_eq!(
            assets.native_participant,
            Some(update_client::NATIVE_PARTICIPANT_REVISION),
            "the reconnect opens as a participant"
        );
        assert!(assets.supports_session_requests);
        assert_eq!(assets.over_ssh, Some(true));
        peer.send(advertisement(Some(
            yinz_types::render_negotiation::REVISION,
        )));
        self.window.pump("the replacement's offer", |app| {
            app.pending_switch
                .as_ref()
                .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
        });
        peer.select();
        peer.send(destination_frame());
        self.window
            .pump("the reconnect's adoption", |app| !app.recovering());
        let app = &self.window.app;
        assert_eq!(
            *self.replacements.names.lock().unwrap(),
            ["work", "work"],
            "each attempt reattaches the restart target on the window's host"
        );
        assert!(app.startup_error.is_none() && app.restart_recovery.is_none());
        assert!(
            app.updates.is_some(),
            "the reconnected window stays a participant"
        );
        let notice = app
            .switch_notice
            .clone()
            .expect("the failed restart's notice");
        assert_eq!(notice, expected);
        (notice, replacement, peer)
    }

    /// The reconnect stopped on a permanent failure, so the window shows the host-aware way
    /// back.
    fn reconnect_failed(&mut self) -> String {
        self.window
            .pump("the reconnect's failure", |app| app.startup_error.is_some());
        assert_eq!(
            *self.replacements.names.lock().unwrap(),
            ["work"],
            "the reconnect reattaches the restart target on the window's host"
        );
        assert!(self.window.app.recovery.is_none());
        self.window.app.startup_error.clone().unwrap()
    }
}

/// The bound record's state.
pub(super) fn recorded_state(record: &Path) -> serde_json::Value {
    let envelope: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    envelope["state"].clone()
}

/// The update replies a session end read, by token, and the end itself.
pub(super) type SessionEnd = (
    Vec<(String, std::result::Result<ClientReply, String>)>,
    RemotePeer,
);

/// Read what the window writes through the forward until it detaches, then, when `close`, close
/// the session end as a server does once the client exited. Returns the update reply tokens
/// and whether the detach came after them.
pub(super) fn session_end(
    mut peer: RemotePeer,
    close: bool,
) -> std::thread::JoinHandle<SessionEnd> {
    std::thread::spawn(move || {
        let mut replies = Vec::new();
        loop {
            match peer.recv() {
                ClientToServerMsg::UpdateReply(reply) => replies.push((reply.token, reply.result)),
                ClientToServerMsg::ClientExited => break,
                _ => {},
            }
        }
        if close {
            peer.raw.shutdown(std::net::Shutdown::Both).unwrap();
        }
        (replies, peer)
    })
}

/// A child that an earlier recovery is still ending would be a zombie of the new image.
#[test]
fn remote_native_restart_execs_after_earlier_teardowns() {
    const TEST: &str =
        "window::tests::remote_restart::remote_native_restart_execs_after_earlier_teardowns";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    participant.prepare();
    let (earlier, prepared) = Fixture::start(TEST, Mode::Relay);
    let gate = TeardownGate::install(&mut participant.window.app);
    participant.window.app.tear_down(prepared);
    gate.wait("the teardown to start", |(started, _)| *started == 1);
    assert!(earlier.alive());

    participant.window.app.exec = exec_after_teardown;
    let launch = participant.launch();
    let session = session_end(participant.window.peer.take().unwrap(), true);
    let opener = std::thread::spawn(move || {
        // The window has detached for the exec by the time the session end returns.
        let end = session.join().unwrap();
        TORN_DOWN.store(true, Ordering::Release);
        gate.open();
        end
    });
    participant.send("launch", launch);
    assert!(EXEC_WAITED.load(Ordering::Acquire));
    assert!(earlier.reaped() && !earlier.socket().exists());
    drop(opener.join().unwrap());
    participant.window.finish();
}

#[test]
fn remote_native_restart_records_its_host_and_releases_the_forward_after_the_reply() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_records_its_host_and_releases_the_forward_after_the_reply";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    let record = participant.prepare();
    let state = recorded_state(&record);
    assert_eq!(state["target"]["name"], "work");
    assert_eq!(state["remote"]["revision"], 1);
    assert_eq!(state["remote"]["host"], "host");
    assert_eq!(
        serde_json::from_value::<yinz_types::envs::EnvironmentVariables>(
            state["remote"]["env"].clone()
        )
        .unwrap(),
        launch_settings().env,
        "the successor reattaches with the launch's SSH environment"
    );
    assert_eq!(state["remote"]["transport"], "quic");
    participant.window.app.exec = timed_exec;
    let launch = participant.launch();
    let session = session_end(participant.window.peer.take().unwrap(), true);
    let closing = std::thread::spawn(move || (session.join().unwrap(), Instant::now()));
    participant.send("launch", launch);
    let ((replies, _peer), closed) = closing.join().unwrap();
    assert_eq!(
        replies,
        [("launch".to_owned(), Ok(ClientReply::Restarting))],
        "Restarting reached the session through the forward before the detach"
    );
    // Not from the launch, which first syncs the record to a disk that may be busy.
    let elapsed = EXECUTED.get().unwrap().saturating_duration_since(closed);
    assert!(
        elapsed < FORWARD_RELEASE_LIMIT / 2,
        "the window ended its forward once the session closed, after {elapsed:?}"
    );
    assert!(participant.window.app.prepared.is_none());
    assert!(
        participant.window.fixture.reaped(),
        "the forward's ssh was ended before the exec"
    );
    // The exec failed: the window reconnects to its own host, never a local session, and a
    // transient refusal only delays it.
    let (notice, replacement, peer) = participant.reconnect_after_refusal();
    for expected in [
        "This window was not updated and still runs the previous version.",
        "`ssh host 'yinz update --resume-client 7 --client CURRENT --session work'`",
        "`ssh host 'yinz --session work action list-clients'`",
        "exec-failed",
    ] {
        assert!(notice.contains(expected), "{notice:?} lacks {expected:?}");
    }
    participant.window.finish();
    drop(peer);
    assert!(replacement.reaped());
}

#[test]
fn remote_native_restart_releases_the_forward_within_its_bound_when_the_session_stays_open() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_releases_the_forward_within_its_bound_when_the_session_stays_open";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    participant.prepare();
    participant.window.app.exec = refuse_exec;
    let launch = participant.launch();
    let session = session_end(participant.window.peer.take().unwrap(), false);
    let started = Instant::now();
    participant.send("launch", launch);
    let elapsed = started.elapsed();
    let (replies, _peer) = session.join().unwrap();
    assert_eq!(
        replies,
        [("launch".to_owned(), Ok(ClientReply::Restarting))]
    );
    assert!(
        elapsed >= FORWARD_RELEASE_LIMIT && elapsed < LAUNCH_LIMIT + Duration::from_secs(1),
        "the window waited out its release bound, no longer: {elapsed:?}"
    );
    assert!(participant.window.fixture.reaped());
    participant.reconnecting();
    participant.window.finish();
}

/// Whatever came before it, the detach gets some time, and a tunnel's helper gets its own.
#[test]
fn remote_native_restart_shares_the_launch_limit_with_the_helpers_close() {
    let received = Instant::now();
    let launch = received + LAUNCH_LIMIT;
    let left = |spent: u64| {
        let now = received + Duration::from_millis(spent);
        (detach_limit(now, launch) - now).as_millis()
    };
    assert_eq!(left(0), 3500);
    // After an authorization that took its whole limit.
    assert_eq!(left(2000), 1500);
    // After a clipboard lease release that took most of the rest, all of it, or more.
    assert_eq!([left(3500), left(5000), left(7000)], [1000; 3]);
}

/// With a limit in the past, the detach would not be sent and the forward would end at once.
#[test]
fn remote_native_restart_still_detaches_when_the_launch_limit_has_passed() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_still_detaches_when_the_launch_limit_has_passed";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    let app = &mut participant.window.app;
    app.send_update_reply("launch".into(), Ok(ClientReply::Restarting))
        .unwrap();
    let started = Instant::now();
    app.release_source(detach_limit(started, started));
    let elapsed = started.elapsed();
    let session = session_end(participant.window.peer.take().unwrap(), false);
    let (replies, _peer) = session.join().unwrap();
    assert_eq!(
        replies,
        [("launch".to_owned(), Ok(ClientReply::Restarting))]
    );
    assert!(
        (Duration::from_secs(1)..FORWARD_RELEASE_LIMIT).contains(&elapsed),
        "{elapsed:?}"
    );
    assert!(participant.window.fixture.reaped());
    participant.window.finish();
}

#[test]
fn remote_native_restart_denied_exec_still_reconnects() {
    const TEST: &str =
        "window::tests::remote_restart::remote_native_restart_denied_exec_still_reconnects";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    participant.prepare();
    participant.window.app.exec = deny_exec;
    let launch = participant.launch();
    let session = session_end(participant.window.peer.take().unwrap(), true);
    participant.send("launch", launch);
    session.join().unwrap();
    // The reason names an OS `Permission denied`, which is no SSH failure: recovery still tries.
    assert!(
        participant
            .reconnecting()
            .notice()
            .contains("Permission denied (os error 13)"),
        "{}",
        participant.reconnecting().notice()
    );
    let (notice, replacement, peer) = participant.reconnect_after_refusal();
    assert!(notice.contains("exec-failed"), "{notice}");
    participant.window.finish();
    drop(peer);
    assert!(replacement.reaped());
}

#[test]
fn remote_native_restart_refused_before_exec_stays_attached_until_the_reconnect_lands() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_refused_before_exec_stays_attached_until_the_reconnect_lands";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    participant.refuse_remote_target();
    let (replacement, prepared) = Fixture::start(TEST, Mode::Relay);
    participant.replacements.push(Ok(prepared));
    participant.refuse_restart();
    let reply = participant.reply();
    assert_eq!(reply.token, "restart");
    let reason = reply
        .result
        .expect_err("the older image refuses the restart");
    assert!(reason.starts_with("unsupported-remote-target"), "{reason}");
    let expected = participant.beside_source().notice();
    participant
        .window
        .press(Key::Named(NamedKey::Escape), ModifiersState::empty(), false);
    assert!(
        participant
            .window
            .app
            .reconnecting_beside_source()
            .is_some(),
        "Esc cannot cancel the window's way off the retired source"
    );
    let mut peer = RemotePeer::new(replacement.accept_peer());
    let assets = peer.opened_assets(&participant.window.app.paints);
    assert_eq!(
        assets.native_participant,
        Some(update_client::NATIVE_PARTICIPANT_REVISION),
        "the reconnect opens as a participant"
    );
    assert!(assets.supports_session_requests);
    peer.send(advertisement(Some(
        yinz_types::render_negotiation::REVISION,
    )));
    participant.window.pump("the replacement's offer", |app| {
        app.pending_switch
            .as_ref()
            .is_some_and(|pending| matches!(pending.handshake, session::Handshake::Offered(..)))
    });
    assert!(
        participant
            .window
            .app
            .reconnecting_beside_source()
            .is_some(),
        "the offer leaves the source attached"
    );
    // The source's session end reads until the detach and then closes, as a session does,
    // which the adoption waits for before it releases the source's forward.
    let source = session_end(participant.window.peer.take().unwrap(), true);
    let (observed, closed) = mpsc::channel();
    crate::window::restart::OBSERVE_CLOSE.set(Some(observed));
    peer.select();
    peer.send(destination_frame());
    participant.window.pump("the reconnect's adoption", |app| {
        app.pending_switch.is_none()
    });
    // Only the adoption detached the source, after its refusal was sent, and the detach
    // reached the session before the forward ended.
    let (replies, _source) = source.join().unwrap();
    // Dropping the sender can also deliver ClientExited. Adoption has to wait
    // for the session's close or the release deadline before ending the forward.
    assert!(
        closed.try_recv().is_ok(),
        "adoption skipped the departure wait"
    );
    assert!(replies.is_empty(), "unexpected replies {replies:?}");
    let app = &participant.window.app;
    assert_eq!(*participant.replacements.names.lock().unwrap(), ["work"]);
    assert!(app.startup_error.is_none() && app.restart_recovery.is_none());
    assert!(!app.recovering() && app.updates.is_some());
    assert_eq!(app.switch_notice.as_deref(), Some(expected.as_str()));
    assert!(
        participant.window.fixture.reaped(),
        "the source's forward ended with the adoption"
    );
    participant.window.finish();
    drop(peer);
    assert!(replacement.reaped());
}

#[test]
fn remote_native_restart_refused_before_exec_leaves_its_source_gracefully_and_retries() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_refused_before_exec_leaves_its_source_gracefully_and_retries";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    participant.refuse_remote_target();
    // The first reconnect attempt is refused, a transient failure.
    let session = session_end(participant.window.peer.take().unwrap(), true);
    participant.refuse_restart();
    let expected = participant.beside_source().notice();
    participant
        .window
        .pump("the refused attempt", |app| app.pending_switch.is_none());
    let (replies, _peer) = session.join().unwrap();
    assert_eq!(replies.len(), 1, "{replies:?}");
    let (token, result) = &replies[0];
    assert_eq!(token, "restart");
    assert!(
        result
            .as_ref()
            .is_err_and(|reason| reason.starts_with("unsupported-remote-target")),
        "the refusal reached the session before the detach: {result:?}"
    );
    assert!(
        participant.window.fixture.reaped(),
        "the source's forward was released once the session closed"
    );
    assert_eq!(participant.reconnecting().notice(), expected);
    let next = participant
        .window
        .app
        .recovery
        .as_ref()
        .and_then(|recovery| recovery.reconnecting.as_ref()?.next_retry)
        .expect("the next attempt waits out its backoff");
    let (notice, replacement, peer) = participant.reconnect_at(next, expected);
    assert!(notice.contains("unsupported-remote-target"), "{notice}");
    participant.window.finish();
    drop(peer);
    assert!(replacement.reaped());
}

#[test]
fn remote_native_restart_lost_while_held_keeps_the_record_and_reconnects_to_the_target() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_lost_while_held_keeps_the_record_and_reconnects_to_the_target";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    let record = participant.prepare();
    // The forward drops while the coordinator obtains the grant.
    drop(participant.window.peer.take());
    participant
        .window
        .pump("the loss during the restart", |app| {
            app.restart.is_none() && app.recovering()
        });
    participant.reconnecting();
    assert!(
        record.exists(),
        "the prepared record stays for a newer attempt"
    );
    // The outage outlasts the first attempt; the next one, after its backoff, reconnects.
    let (notice, replacement, peer) = participant.reconnect_after_refusal();
    assert!(
        notice.contains("the attachment was lost during the native restart"),
        "{notice}"
    );
    assert!(record.exists());
    participant.window.finish();
    drop(peer);
    assert!(replacement.reaped());
}

/// Both are due once the window is back: why it was not updated, and the switch the loss dropped.
#[test]
fn remote_native_restart_lost_with_a_switch_staged_explains_both() {
    use crate::window::local_entry_test::route;
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_lost_with_a_switch_staged_explains_both";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    let (_root, paths) = own_paths();
    participant.window.app.paths = paths;
    participant.prepare();
    let app = &mut participant.window.app;
    app.hooks = Some(route::HOOKS);
    let (release, held) = mpsc::channel::<()>();
    route::prepare_with(app, move |_, _, _, _| {
        let _ = held.recv();
        Err(anyhow!("cancelled"))
    });
    app.handle_message(
        ServerToClientMsg::SwitchSession {
            connect_to_session: SessionConnection {
                name: Some("other".into()),
                ..Default::default()
            },
        },
        || panic!("the request ended the window"),
    )
    .unwrap();
    assert!(app.pending_switch.is_some());
    drop(participant.window.peer.take());
    participant
        .window
        .pump("the loss during the restart", |app| {
            app.restart.is_none() && app.recovering()
        });
    drop(release);
    let expected = format!(
        "{}\nCould not switch to host / other. Esc dismisses.\nThe connection to the current \
         session was lost while the switch was opening.",
        participant.reconnecting().notice()
    );
    let next = participant.refused_attempt();
    let (_, replacement, peer) = participant.reconnect_at(next, expected);
    participant.window.finish();
    drop(peer);
    assert!(replacement.reaped());
}

#[test]
fn remote_native_restart_reconnect_stops_with_the_host_guidance_on_a_permanent_failure() {
    const TEST: &str = "window::tests::remote_restart::remote_native_restart_reconnect_stops_with_the_host_guidance_on_a_permanent_failure";
    if stub_ssh() {
        return;
    }
    let mut participant = Participant::attach(TEST);
    participant.prepare();
    drop(participant.window.peer.take());
    participant
        .window
        .pump("the loss during the restart", |app| {
            app.restart.is_none() && app.recovering()
        });
    participant.reconnecting();
    participant
        .replacements
        .push(Err(anyhow!("Host key verification failed.")));
    participant.window.tick(Instant::now());
    let text = participant.reconnect_failed();
    for expected in [
        "could not reconnect to host / work.",
        "Reattach with `yinz terminal --remote host -- work`.",
        "`ssh host 'yinz update --resume-client 7 --client CURRENT --session work'`",
        "`ssh host 'yinz --session work action list-clients'`",
        "the attachment was lost during the native restart",
        "Host key verification failed.",
    ] {
        assert!(text.contains(expected), "{text:?} lacks {expected:?}");
    }
    participant.window.finish();
}

#[test]
fn remote_participant_recovery_after_retirement_reattaches_the_replacement_name() {
    const TEST: &str = "window::tests::remote_restart::remote_participant_recovery_after_retirement_reattaches_the_replacement_name";
    if stub_ssh() {
        return;
    }
    for participates in [true, false] {
        let replacements = Replacements::default();
        let mut window = if participates {
            RemoteWindow::attach_participant(TEST, &replacements, launch_settings()).0
        } else {
            RemoteWindow::attach(TEST, true, &replacements)
        };
        assert_eq!(window.app.updates.is_some(), participates);
        // The coordinator retired the source; the replacement holds "work" until it reconnects
        // clients. The forward drops before the window's NativeRestart arrives.
        let retired = format!(".retired-{}", uuid::Uuid::new_v4());
        window
            .app
            .handle_message(
                ServerToClientMsg::RenamedSession {
                    name: retired.clone().into(),
                },
                || panic!("unexpected exit"),
            )
            .unwrap();
        window.lose();
        window.tick(Instant::now() + Duration::from_secs(120));
        window.pump("the attempt's refusal", |app| app.pending_switch.is_none());
        let expected = if participates { "work" } else { &retired };
        assert_eq!(
            *replacements.names.lock().unwrap(),
            [expected],
            "participates: {participates}"
        );
        window.finish();
    }
}

/// The arguments the remote `yinz` receives when the user runs `command`: a stub `ssh` hands
/// the remote shell its arguments joined by spaces, as ssh does, and a stub `yinz` prints its
/// arguments one per line. Anything else the remote shell ran prints too.
fn run_on_host(command: &str) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    yinz_test_support::write_warm_script(&dir.path().join("ssh"), r#"shift; exec /bin/sh -c "$*""#);
    yinz_test_support::write_warm_script(&dir.path().join("yinz"), r#"printf '%s\n' "$@""#);
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{command}: {output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The command quoted in `text` after `before`, up to the next backtick.
fn quoted_after<'a>(text: &'a str, before: &str) -> &'a str {
    let start = text
        .find(before)
        .unwrap_or_else(|| panic!("{text:?} lacks {before:?}"));
    let rest = &text[start + before.len()..];
    &rest[..rest.find('`').unwrap()]
}

#[test]
fn remote_failed_restart_guidance_runs_on_the_session_host() {
    // A space and a shell metacharacter, which the remote shell must not split or run.
    const NAME: &str = "my work;echo injected";
    let target = SessionConnection {
        name: Some(NAME.into()),
        ..Default::default()
    };
    let remote = FailedRestart::new(
        ORIGINAL,
        &target,
        "exec-failed: no".into(),
        &session::Endpoint::Forwarded(Some("box".into())),
        &CliArgs::default(),
    );
    let notice = remote.notice();
    assert!(
        notice.contains(
            "Recover with `ssh box 'yinz update --resume-client 7 --client CURRENT --session \
             '\\''my work;echo injected'\\'''`, where CURRENT is this window's ID in `ssh box \
             'yinz --session '\\''my work;echo injected'\\'' action list-clients'`."
        ),
        "{notice}"
    );
    let recover = [
        "update",
        "--resume-client",
        "7",
        "--client",
        "CURRENT",
        "--session",
        NAME,
    ];
    let list = ["--session", NAME, "action", "list-clients"];
    assert_eq!(
        run_on_host(quoted_after(&notice, "Recover with `")),
        recover
    );
    assert_eq!(
        run_on_host(quoted_after(&notice, "this window's ID in `")),
        list
    );
    let failed = remote.reconnect_failed_text(&anyhow!("refused"), Path::new("/log"));
    assert!(
        failed.contains("Reattach with `yinz terminal --remote box -- 'my work;echo injected'`."),
        "{failed}"
    );
    assert_eq!(
        run_on_host(quoted_after(&failed, "Then recover with `")),
        recover
    );
    assert_eq!(
        run_on_host(quoted_after(&failed, "reopened window's ID in `")),
        list
    );
    // A remote successor's fallback gives the same guidance.
    let fallback = crate::window::successor::fallback_notice(NAME, Some(ORIGINAL), Some("box"));
    assert_eq!(
        run_on_host(quoted_after(&fallback, "Recover the update with `")),
        recover
    );
    assert_eq!(
        run_on_host(quoted_after(&fallback, "this window's ID in `")),
        list
    );
    let target = SessionConnection {
        name: Some("my work".into()),
        ..Default::default()
    };
    // A local window's guidance is unchanged.
    let local = FailedRestart::new(
        ORIGINAL,
        &target,
        "exec-failed: no".into(),
        &session::Endpoint::Local,
        &CliArgs::default(),
    );
    assert!(local.notice().contains(
        "Recover with `yinz update --resume-client 7 --client CURRENT --session 'my work'`, \
         where CURRENT is this window's ID in `yinz action list-clients`."
    ));
    assert!(local
        .reconnect_failed_text(&anyhow!("refused"), Path::new("/log"))
        .contains("Reattach with `yinz terminal -- 'my work'`."));
}

#[test]
fn remote_duration_limited_window_declines_updates() {
    const TEST: &str =
        "window::tests::remote_restart::remote_duration_limited_window_declines_updates";
    if stub_ssh() {
        return;
    }
    let replacements = Replacements::default();
    let (window, assets) = RemoteWindow::attach_configured(TEST, true, &replacements, |app| {
        app.remote_updates = Some(Arc::new(std::sync::OnceLock::from(launch_settings())));
        app.args.duration_secs = Some(60);
    });
    assert!(assets.native_participant.is_none());
    assert!(!assets.supports_source_update && !assets.native_remote);
    assert!(!assets.supports_session_requests);
    assert!(window.app.updates.is_none());
    window.finish();
}

#[test]
fn signal_during_recovery_release_with_parked_tunnel() {
    super::session_commit::restart_overlap(super::session_commit::Overlap::Recovery);
}

#[test]
fn signal_during_native_launch_with_staged_bookmark() {
    super::session_commit::restart_overlap(super::session_commit::Overlap::Staged);
}

#[test]
fn signal_during_native_launch_record_wait() {
    super::session_commit::restart_overlap(super::session_commit::Overlap::Holder);
}

#[cfg(target_os = "linux")]
#[test]
fn signal_during_native_launch_publisher_release() {
    super::session_commit::restart_overlap(super::session_commit::Overlap::Publisher);
}

#[test]
fn remote_native_restart_launch_with_staged_bookmark_ordering() {
    super::session_commit::restart_overlap(super::session_commit::Overlap::Ordering);
}

#[test]
fn remote_native_restart_cancel_during_recovery_release() {
    super::session_commit::restart_overlap(super::session_commit::Overlap::Cancel);
}
