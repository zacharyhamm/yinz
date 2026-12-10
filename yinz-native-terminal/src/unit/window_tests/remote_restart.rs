//! A `yinz terminal --remote` window as an in-place update participant (#260), over a relayed
//! stub forward: its opening, its restart record, the forward's release around the exec, its
//! reconnect after a failed restart, a loss while the restart is held, and recovery while the
//! source is retired.
use super::*;
use crate::prepared_tests::stub_ssh;
use crate::window::restart::{FailedRestart, FORWARD_RELEASE_LIMIT, PREPARE_LIMIT};
use std::path::{Path, PathBuf};
use yinz_client::update::resume::{AttemptTicket, BoundRecord, NativeInputError, PinnedExecutable};
use yinz_types::data::ClientId;
use yinz_types::update_client::{
    self, ClientReply, ClientRequest, NativeClaim, NativeGrant, ParticipantRequest, Reply,
    NATIVE_RESUME_REVISION,
};

const ORIGINAL: ClientId = ClientId::new(7);

/// The SSH environment the window's launch read.
fn launch_env() -> yinz_types::envs::EnvironmentVariables {
    yinz_types::envs::EnvironmentVariables::from_data(
        [("SSH_AUTH_SOCK".into(), "/launch/agent.sock".into())].into(),
    )
}

/// A prepared installation that answers the native and remote-target support probes and the
/// participant helpers.
fn installation(dir: &Path) -> PathBuf {
    let path = dir.join("yinz");
    let support = yinz_client::update::resume::support_report(true).unwrap();
    let remote = yinz_client::update::resume::remote_target_support_report(true).unwrap();
    yinz_test_support::write_warm_script(
        &path,
        &format!(
            r#"
if [ "$1" = "{input}" ]; then printf '%s\n' '{support}'; exit 0; fi
if [ "$1" = "{target}" ]; then printf '%s\n' '{remote}'; exit 0; fi
input=$(cat)
case "$input" in
    *'"Publish"'*) printf '{{"Ok":"publish"}}\n' ;;
    *) exit 2 ;;
esac
"#,
            input = update_client::NATIVE_INPUT_SUPPORT_ARG,
            target = update_client::NATIVE_REMOTE_TARGET_SUPPORT_ARG,
        ),
    );
    path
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

/// A participating remote window with a published installation.
struct Participant {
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
            RemoteWindow::attach_participant(test, &replacements, launch_env());
        assert_eq!(
            assets.native_participant,
            Some(update_client::NATIVE_PARTICIPANT_REVISION)
        );
        assert!(assets.supports_source_update && assets.native_remote);
        let dir = tempfile::tempdir().unwrap();
        let executable = installation(dir.path());
        window
            .app
            .updates
            .as_mut()
            .expect("a remote CLI window serves updates")
            .set_test_executable(executable.clone());
        let mut participant = Self {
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

    /// The staged reconnect to the restart target, carrying the failed restart.
    fn reconnecting(&self) -> &FailedRestart {
        assert!(self.window.app.restart.is_none());
        let pending = self
            .window
            .app
            .pending_switch
            .as_ref()
            .expect("the window stages its reconnect to the restart target");
        assert_eq!(pending.destination, "work");
        assert!(
            pending.attempt.is_some(),
            "a remote window reconnects through a fresh forward"
        );
        pending
            .restart
            .as_ref()
            .expect("the reconnect carries the failed restart")
    }

    /// The reconnect's forward was refused, so the window shows the host-aware way back.
    fn reconnect_failed(&mut self) -> String {
        self.window
            .pump("the reconnect's failure", |app| app.startup_error.is_some());
        assert_eq!(
            *self.replacements.names.lock().unwrap(),
            ["work"],
            "the reconnect reattaches the restart target on the window's host"
        );
        self.window.app.startup_error.clone().unwrap()
    }
}

/// The bound record's state.
fn recorded_state(record: &Path) -> serde_json::Value {
    let envelope: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    envelope["state"].clone()
}

/// The update replies a session end read, by token, and the end itself.
type SessionEnd = (
    Vec<(String, std::result::Result<ClientReply, String>)>,
    RemotePeer,
);

/// Read what the window writes through the forward until it detaches, then, when `close`, close
/// the session end as a server does once the client exited. Returns the update reply tokens
/// and whether the detach came after them.
fn session_end(mut peer: RemotePeer, close: bool) -> std::thread::JoinHandle<SessionEnd> {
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
        launch_env(),
        "the successor reattaches with the launch's SSH environment"
    );
    participant.window.app.exec = refuse_exec;
    let launch = participant.launch();
    let session = session_end(participant.window.peer.take().unwrap(), true);
    let started = Instant::now();
    participant.send("launch", launch);
    let elapsed = started.elapsed();
    let (replies, _peer) = session.join().unwrap();
    assert_eq!(
        replies,
        [("launch".to_owned(), Ok(ClientReply::Restarting))],
        "Restarting reached the session through the forward before the detach"
    );
    assert!(
        elapsed < FORWARD_RELEASE_LIMIT,
        "the window ended its forward once the session closed, after {elapsed:?}"
    );
    assert!(participant.window.app.prepared.is_none());
    assert!(
        participant.window.fixture.reaped(),
        "the forward's ssh was ended before the exec"
    );
    // The exec failed: the window reconnects to its own host, never a local session.
    let overlay = participant.reconnecting().overlay.clone();
    assert!(
        overlay.starts_with("This window was not updated. Reconnecting to host / work;"),
        "{overlay}"
    );
    let text = participant.reconnect_failed();
    for expected in [
        "could not reconnect to host / work.",
        "Reattach with `yinz terminal --remote host -- work`.",
        "`ssh host yinz update --resume-client 7 --client CURRENT --session work`",
        "`ssh host yinz --session work action list-clients`",
        "exec-failed",
    ] {
        assert!(text.contains(expected), "{text:?} lacks {expected:?}");
    }
    participant.window.finish();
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
        elapsed >= FORWARD_RELEASE_LIMIT
            && elapsed < LAUNCH_LIMIT_FOR_TESTS + Duration::from_secs(1),
        "the window waited out its release bound, no longer: {elapsed:?}"
    );
    assert!(participant.window.fixture.reaped());
    participant.reconnecting();
    participant.window.finish();
}

const LAUNCH_LIMIT_FOR_TESTS: Duration = crate::window::restart::LAUNCH_LIMIT;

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
            app.restart.is_none() && app.pending_switch.is_some()
        });
    participant.reconnecting();
    assert!(
        record.exists(),
        "the prepared record stays for a newer attempt"
    );
    let text = participant.reconnect_failed();
    assert!(
        text.contains("the attachment was lost during the native restart"),
        "{text}"
    );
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
            RemoteWindow::attach_participant(TEST, &replacements, launch_env()).0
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

#[test]
fn remote_failed_restart_guidance_runs_on_the_session_host() {
    let target = SessionConnection {
        name: Some("my work".into()),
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
            "Recover with `ssh box yinz update --resume-client 7 --client CURRENT --session \
             'my work'`, where CURRENT is this window's ID in `ssh box yinz --session 'my work' \
             action list-clients`."
        ),
        "{notice}"
    );
    let failed = remote.reconnect_failed_text(&anyhow!("refused"), Path::new("/log"));
    assert!(
        failed.contains("Reattach with `yinz terminal --remote box -- 'my work'`."),
        "{failed}"
    );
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
        app.remote_updates = Some(Arc::new(std::sync::OnceLock::from(launch_env())));
        app.args.duration_secs = Some(60);
    });
    assert!(assets.native_participant.is_none());
    assert!(!assets.supports_source_update && !assets.native_remote);
    assert!(window.app.updates.is_none());
    window.finish();
}
